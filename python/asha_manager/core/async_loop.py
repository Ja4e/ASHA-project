import asyncio
import threading

from ..logger import LazyLogger
from ..config.settings import AsyncLoopSettings, ThreadSettings


class AsyncLoopUnavailable(RuntimeError):
    """Raised when a coroutine cannot be scheduled on the shared loop.

    Subclasses RuntimeError so the previous contract of
    run_coroutine_threadsafe() -- which raised a bare RuntimeError when
    the loop had not been started -- still holds for existing callers.

    Callers should treat this as "the work did not start and never will",
    not as a failure of the work itself: it means the loop has not been
    started yet, or is being/has been torn down.
    """


class AsyncEventLoopManager:
    __slots__ = ("_thread_settings", "_logger", "loop", "thread", "_join_timeout", "_stopping", "_settings", "_lifecycle_lock", "_retiring")

    def __init__(self, logger: LazyLogger | None = None, join_timeout: float | None = None,
                 thread_settings=None, executor_join_timeout: float | None = None,
                 task_cancel_drain_timeout: float | None = None):
        self._thread_settings = ThreadSettings.capture(thread_settings)
        if join_timeout is None:
            join_timeout = AsyncLoopSettings().join_timeout
        if executor_join_timeout is None:
            executor_join_timeout = AsyncLoopSettings().executor_join_timeout
        if task_cancel_drain_timeout is None:
            task_cancel_drain_timeout = AsyncLoopSettings().task_cancel_drain_timeout
        self._settings = AsyncLoopSettings(join_timeout, executor_join_timeout,
                                           task_cancel_drain_timeout)
        self._lifecycle_lock = threading.Lock()
        self._retiring = None
        self.loop: asyncio.AbstractEventLoop | None = None
        self.thread: threading.Thread | None = None
        self._logger = logger
        self._join_timeout = self._settings.join_timeout
        # Set at the very top of stop(), before the loop is stopped,
        # joined, closed or cleared.  This is what closes the window in
        # which a worker thread could schedule work onto a loop that is
        # already on its way out -- work that would then either never run
        # (the caller blocks on .result() until its own timeout) or blow
        # up on a closed/None loop.  Checking loop state alone cannot
        # cover this: a loop that is stopping is neither None nor closed
        # for most of stop().
        self._stopping = False

    def start(self):
        with self._lifecycle_lock:
            if self.loop is not None:
                return False
            if self._retiring is not None:
                _, worker = self._retiring
                if worker is not None and worker.is_alive():
                    if self._logger:
                        self._logger.warning("Async restart refused: previous worker is still stopping")
                    return False
                self._retiring = None
            loop = asyncio.new_event_loop()
            self.loop = loop
            self._stopping = False
            try:
                worker = threading.Thread(target=self._run, args=(loop,),
                                          daemon=self._thread_settings.use_daemon_threads, name="async-loop")
                self.thread = worker
                worker.start()
            except Exception:
                self._stopping = True
                self.loop = None
                self.thread = None
                loop.close()
                raise
        if self._logger:
            self._logger.debug("Async event loop started")
        return True

    def _run(self, loop=None):
        # A worker owns its loop even if stop detaches the public handle
        # before this target starts executing. Optional argument preserves
        # useful direct test/minimal invocation of the worker method.
        loop = self.loop if loop is None else loop
        if loop is None:
            return
        asyncio.set_event_loop(loop)
        try:
            loop.run_forever()
        finally:
            self._drain_default_executor(loop)
            self._drain_pending_tasks(loop)
            loop.close()

    def _drain_default_executor(self, loop):
        """Bounded default-executor drain; loop teardown must not hang.

        Cancelling a coroutine that awaits asyncio.to_thread(...) does not stop
        the blocking function: it keeps running in a default-executor thread
        that no public API can interrupt. shutdown_default_executor() waits for
        those threads, so without a bound the loop thread outlives stop()'s
        APP.ASYNC_LOOP_JOIN_TIMEOUT ("remains owned") and close() is deferred
        until the straggler finishes -- the loop subsystem never terminates
        promptly. APP.ASYNC_EXECUTOR_JOIN_TIMEOUT bounds the wait: after it
        expires the drain is abandoned, the loop is closed anyway (close()
        itself never waits: it shuts the executor down with wait=False), and
        the abandoned thread still runs to completion -- interpreter exit joins
        it exactly as before, and production remains capped by the shutdown
        watchdog. 0 skips the drain entirely.

        asyncio.wait_for is used uniformly (instead of the native timeout
        parameter added in 3.12) so there is one code path on every supported
        Python; on expiry wait_for cancels the drain coroutine, the internal
        helper thread keeps joining in the background, and close() cleans up.
        """
        timeout = self._settings.executor_join_timeout
        if timeout <= 0:
            return
        try:
            loop.run_until_complete(
                asyncio.wait_for(loop.shutdown_default_executor(), timeout))
        except asyncio.TimeoutError:
            if self._logger is not None:
                self._logger.warning(
                    "Default executor still busy after APP.ASYNC_EXECUTOR_JOIN_TIMEOUT=%s; "
                    "abandoning the drain (a background thread outlives the loop)", timeout)
        except Exception:
            # Preserves the old contract: teardown must never kill the loop
            # thread (see test_loop_thread_survives_stop_timing_out).
            pass

    def _drain_pending_tasks(self, loop):
        """Finish the tasks run_forever() left behind, before close().

        run_forever() exits the instant loop.stop() fires.  A task whose
        cancellation was only requested -- begin_shutdown() cancelled the
        concurrent future, which scheduled task.cancel() via
        call_soon_threadsafe -- can still be pending here: its wakeup (the
        __step that would raise CancelledError inside the coroutine) was
        queued behind loop.stop in the callback FIFO and never ran.
        Closing the loop strands such a task pending forever, and its later
        collection logs

            Task was destroyed but it is pending!

        from Task.__del__ at an unpredictable time (observed from
        BluetoothConnector._connect_via_bluetoothctl.<locals>._guarded_attempt
        after test_async_loop_shutdown_race.py).

        The drain cancels every still-pending task and re-runs the loop,
        bounded by APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT, so the queued
        cancellation steps execute and the tasks end deterministically as
        cancelled.  A task awaiting an abandoned default-executor job needs
        no executor progress: cancelling its awaited future raises
        CancelledError at the await directly (the blocking function keeps
        running in its thread exactly as before).  Tasks that finished
        during the executor drain are retrieved here so their exceptions
        are never reported as unretrieved.  0 skips the drain entirely.

        Tasks still pending after the bound are genuinely unfinishable
        (they shield an await or swallow CancelledError).  Their
        destroy-pending log is suppressed -- the warning would otherwise
        fire from an unpredictable GC point -- and the detachment is
        logged here instead, once, with the count.
        """
        timeout = self._settings.task_cancel_drain_timeout
        if timeout <= 0:
            return
        try:
            pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
            if not pending:
                return
            for task in pending:
                task.cancel()
            done, stuck = loop.run_until_complete(
                asyncio.wait(pending, timeout=timeout))
            for task in done:
                # Retrieve exceptions so no "exception was never retrieved"
                # warning can fire after the loop is gone.  A cancelled task
                # has none to retrieve (exception() would re-raise).
                if not task.cancelled():
                    task.exception()
            for task in stuck:
                try:
                    task._log_destroy_pending = False
                except Exception:  # pragma: no cover - attribute is stdlib-stable
                    pass
            if stuck and self._logger is not None:
                self._logger.warning(
                    "Async event loop teardown: %d task(s) still pending after "
                    "APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT=%s; detaching them "
                    "(destroy-pending warnings suppressed)", len(stuck), timeout)
        except Exception:
            # Same contract as the executor drain: teardown must never kill
            # the loop thread (see test_loop_thread_survives_stop_timing_out).
            pass

    def stop(self):
        with self._lifecycle_lock:
            self._stopping = True
            if self.loop is not None:
                loop, worker = self.loop, self.thread
                # Preserve the public unavailability contract while retaining
                # the actual owner until its worker has finished.
                self._retiring = (loop, worker)
                self.loop = None
                self.thread = None
                if not loop.is_closed():
                    try:
                        loop.call_soon_threadsafe(loop.stop)
                    except RuntimeError:
                        if not loop.is_closed():
                            raise
                        # Worker completed closure after the preceding check.

            retiring = self._retiring
        if retiring is None:
            return True
        loop, worker = retiring
        if worker is threading.current_thread():
            return False
        # No lifecycle lock during join: the retiring worker may self-stop.
        if worker is not None and worker.is_alive():
            worker.join(timeout=self._settings.join_timeout)
        alive = worker is not None and worker.is_alive()
        if alive:
            if self._logger:
                self._logger.warning("Async event loop thread did not stop within timeout; remains owned")
            return False
        with self._lifecycle_lock:
            if self._retiring is retiring:
                self._retiring = None
        if self._logger:
            self._logger.debug("Async event loop stopped")
        return True

    def is_available(self) -> bool:
        """Best-effort check that a submission would currently be accepted.

        Advisory only: the answer can be stale the moment it is returned.
        Callers must still handle AsyncLoopUnavailable from
        run_coroutine_threadsafe(), which performs the check atomically.
        """
        loop = self.loop
        return not self._stopping and loop is not None and not loop.is_closed()

    def run_coroutine_threadsafe(self, coro):
        """Schedule a coroutine on the loop from another thread.

        Reads self.loop exactly once into a local.  The previous
        implementation read it twice -- once for the None check and again
        to pass to asyncio.run_coroutine_threadsafe -- so a concurrent
        stop() landing between the two reads passed None straight through
        to asyncio, producing

            'NoneType' object has no attribute 'call_soon_threadsafe'

        Binding the snapshot first makes stop() setting self.loop = None
        unable to affect a submission already past this point.

        Raises AsyncLoopUnavailable (a RuntimeError) when the loop is not
        usable.  The coroutine object is closed in that case so it does
        not leak as an un-awaited coroutine.
        """
        with self._lifecycle_lock:
            loop = self.loop  # single atomic read; stop() cannot affect this local
            # Deliberately NOT gated on loop.is_running(): start() publishes
            # self.loop before the loop thread reaches run_forever(), so a
            # submission during that window is legitimate and asyncio handles
            # it correctly by queueing the callback.
            if self._stopping or loop is None or loop.is_closed():
                coro.close()
                raise AsyncLoopUnavailable(
                    "Async event loop is not available (not started or shutting down)"
                )
            try:
                return asyncio.run_coroutine_threadsafe(coro, loop)
            except RuntimeError as e:
                # Residual window: the loop closed between the check above and
                # this call.  Narrow by design -- only RuntimeError, only
                # around the scheduling call, and re-raised as the same
                # unavailability signal rather than swallowed.
                coro.close()
                raise AsyncLoopUnavailable(
                    f"Async event loop became unavailable during submission: {e}"
                ) from e

    def cleanup(self):
        self.stop()
