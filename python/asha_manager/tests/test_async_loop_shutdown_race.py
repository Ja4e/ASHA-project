#!/usr/bin/env python3
"""Regression tests for the async event loop shutdown race.

BluetoothConnector._connect_via_bluetoothctl used to dereference
`self._async_manager.loop` directly:

    asyncio.run_coroutine_threadsafe(
        asyncio.wait_for(_attempt(), ...), self._async_manager.loop
    ).result(...)

AsyncEventLoopManager.stop() sets `self.loop = None` at the end of
teardown.  A connection worker still in flight -- the scanner's connect
pool is shut down with wait=False, so running workers are not waited for
-- could read that None and hand it to asyncio, producing

    'NoneType' object has no attribute 'call_soon_threadsafe'

The manager's own run_coroutine_threadsafe() was no safer: it read
self.loop twice (once for the None check, once to pass to asyncio), so
stop() landing between the two reads produced the same crash.

A second, worse variant: if the worker won the None race but the loop was
already stopping, the coroutine was scheduled onto a loop that would
never run it, and the worker blocked in .result() for
APP.CONNECT_ATTEMPT_TIMEOUT + APP.CONNECT_ASYNC_TIMEOUT_BUFFER
(default 27-47 s) -- past the 15 s shutdown watchdog, which then forces
os._exit(1).
"""
import asyncio
import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.core.async_loop import AsyncEventLoopManager, AsyncLoopUnavailable


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a, **k):
        try:
            self.records.append((level, str(msg) % a if a else str(msg)))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec("debug", msg, *a)

    def info(self, msg, *a, **k):
        self._rec("info", msg, *a)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a)

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a)

    def dev(self, msg, *a, **k):
        self._rec("dev", msg, *a)

    def text(self, level):
        return " | ".join(m for lvl, m in self.records if lvl == level)

    def all_text(self):
        return " | ".join(m for _, m in self.records)


async def _noop():
    return True


_RELEASE_HOLD = threading.Event()
_CONNECT_HOLD = threading.Event()


def _blocking_hold(started):
    """Occupies the loop's default executor until released."""
    started.set()
    _RELEASE_HOLD.wait(timeout=30)


class TestAsyncEventLoopManagerGuards(unittest.TestCase):
    """The loop manager must never hand a None/closed loop to asyncio."""

    def test_submit_after_stop_raises_instead_of_attribute_error(self):
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        mgr.start()
        mgr.stop()
        self.assertIsNone(mgr.loop)
        with self.assertRaises(AsyncLoopUnavailable):
            mgr.run_coroutine_threadsafe(_noop())

    def test_submit_before_start_raises_unavailable(self):
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        with self.assertRaises(AsyncLoopUnavailable):
            mgr.run_coroutine_threadsafe(_noop())

    def test_unavailable_is_a_runtimeerror(self):
        """Preserves the previous contract for any existing caller."""
        self.assertTrue(issubclass(AsyncLoopUnavailable, RuntimeError))

    def test_rejected_coroutine_is_closed_not_leaked(self):
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        coro = _noop()
        with self.assertRaises(AsyncLoopUnavailable):
            mgr.run_coroutine_threadsafe(coro)
        # A coroutine that was closed cannot be awaited again; if it had
        # merely been dropped, Python would emit
        # "coroutine ... was never awaited" at collection time.
        with self.assertRaises(RuntimeError):
            coro.send(None)

    def test_submission_during_startup_window_is_accepted(self):
        """start() publishes self.loop before run_forever() begins.

        A submission in that window is legitimate and must not be
        rejected, which is why the guard does not test is_running().
        """
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        loop = asyncio.new_event_loop()
        mgr.loop = loop  # published, but no thread running it yet
        try:
            self.assertFalse(loop.is_running())
            future = mgr.run_coroutine_threadsafe(_noop())
            # Now start running it, as start() would.
            t = threading.Thread(target=loop.run_forever, daemon=True)
            t.start()
            self.assertTrue(future.result(timeout=5))
        finally:
            loop.call_soon_threadsafe(loop.stop)
            time.sleep(0.1)
            if not loop.is_closed():
                loop.close()
            mgr.loop = None
            mgr.thread = None

    def test_stopping_flag_refuses_before_loop_is_cleared(self):
        """The window stop() opens before self.loop becomes None.

        A loop that is stopping is neither None nor closed for most of
        stop(), so loop-state checks alone cannot cover it.
        """
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        mgr.start()
        try:
            self.assertTrue(mgr.is_available())
            mgr._stopping = True  # exactly what stop() sets first
            self.assertFalse(mgr.is_available())
            self.assertIsNotNone(mgr.loop)
            self.assertFalse(mgr.loop.is_closed())
            with self.assertRaises(AsyncLoopUnavailable):
                mgr.run_coroutine_threadsafe(_noop())
        finally:
            mgr.stop()

    def test_loop_thread_survives_stop_timing_out(self):
        """stop() nulls self.loop once its join timeout expires.

        The loop thread must still be able to finish its own teardown.
        Before the fix _run()'s finally re-read self.loop and raised
        "'NoneType' object has no attribute 'close'", killing the thread
        and leaving the loop unclosed.
        """

        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=0.2)
        mgr.start()
        loop = mgr.loop

        # Occupy the default executor so shutdown_default_executor()
        # outlives stop()'s join timeout.
        started = threading.Event()

        async def hold():
            await asyncio.to_thread(_blocking_hold, started)

        asyncio.run_coroutine_threadsafe(hold(), loop)
        self.assertTrue(started.wait(timeout=5))

        exceptions = []
        def hook(args):
            exceptions.append(args.exc_type.__name__)
        old_hook = threading.excepthook
        threading.excepthook = hook
        try:
            thread = mgr.thread
            mgr.stop()                      # join times out, self.loop -> None
            self.assertIsNone(mgr.loop)
            _RELEASE_HOLD.set()             # let the executor job finish
            if thread:
                thread.join(timeout=10)
            time.sleep(0.2)
        finally:
            threading.excepthook = old_hook
            _RELEASE_HOLD.clear()

        self.assertEqual(exceptions, [],
                         "loop thread died during teardown: %r" % (exceptions,))
        self.assertTrue(loop.is_closed(), "event loop was leaked unclosed")

    def test_cancellation_before_executor_dispatch_leaves_drain_silent(self):
        """Cancellation winning the pre-dispatch race leaves no straggler.

        _run_inflight_attempt registers a connect attempt as in flight
        before the coroutine's first step, so begin_shutdown() can cancel
        an attempt that never reached its asyncio.to_thread submission --
        or while its queued default-executor job is still cancellable.
        Then no executor work survives, shutdown_default_executor()
        completes instantly, and the abandonment warning must stay
        silent: nothing was abandoned.

        This is the mirror of
        TestConnectorShutdownRace
        .test_stop_completes_promptly_with_bounded_executor_drain (which
        now guarantees its straggler is running before asserting the
        warning) and pins the exact branch the field observed on a loaded
        CPython 3.14 full-suite runner as
        "'APP.ASYNC_EXECUTOR_JOIN_TIMEOUT' not found in ''" -- correct
        production behaviour the drain test may not assert
        unconditionally.
        """
        import concurrent.futures

        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=2.0,
                                    executor_join_timeout=0.5)
        self.addCleanup(_RELEASE_HOLD.set)  # harmless unless the probe fires
        self.addCleanup(mgr.stop)
        mgr.start()
        loop = mgr.loop

        probe = threading.Event()

        async def attempt():
            # Pre-dispatch window far wider than any scheduling jitter:
            # the cancellation below always lands here, so the executor
            # submission after it is provably never reached.  Mirrors the
            # real shape of _attempt(), which awaits inside wait_for()
            # before its own to_thread submission.
            await asyncio.sleep(30)
            probe.set()
            await asyncio.to_thread(_blocking_hold, probe)

        future = mgr.run_coroutine_threadsafe(attempt())
        future.cancel()  # exactly what begin_shutdown() does to in-flight attempts
        with self.assertRaises(concurrent.futures.CancelledError):
            future.result(timeout=5)
        self.assertFalse(
            probe.is_set(),
            "attempt reached the executor despite pre-dispatch cancellation")

        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        self.assertLess(time.monotonic() - t0, 5.0)
        self.assertTrue(loop.is_closed(), "event loop was leaked unclosed")
        self.assertNotIn("APP.ASYNC_EXECUTOR_JOIN_TIMEOUT",
                         logger.text("warning"))

    def test_restart_clears_stopping_flag(self):
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        mgr.start()
        mgr.stop()
        mgr.start()
        try:
            self.assertTrue(mgr.is_available())
            self.assertTrue(mgr.run_coroutine_threadsafe(_noop()).result(timeout=5))
        finally:
            mgr.stop()

    def test_concurrent_stop_never_raises_attribute_error(self):
        """Hammer the exact race: submit while stop() runs.

        Before the fix this reliably produced
        'NoneType' object has no attribute 'call_soon_threadsafe'.
        """
        errors = []
        for _ in range(40):
            mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
            mgr.start()
            barrier = threading.Barrier(2)

            def submitter():
                barrier.wait()
                for _ in range(20):
                    try:
                        mgr.run_coroutine_threadsafe(_noop())
                    except AsyncLoopUnavailable:
                        pass  # the expected, handled outcome
                    except AttributeError as e:
                        errors.append(e)
                        return
                    except RuntimeError:
                        pass

            def stopper():
                barrier.wait()
                mgr.stop()

            threads = [threading.Thread(target=submitter),
                       threading.Thread(target=stopper)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=10)
            mgr.stop()
        self.assertEqual(
            errors, [],
            "submission raced stop() and dereferenced a None loop: %r" % (errors[:1],))


# ---------------------------------------------------------------------
# Connector-level behaviour
# ---------------------------------------------------------------------

def _make_connector(async_manager, logger, connect_output="Connection successful",
                    info_output="Connected: yes", connect_delay=0.0):
    """Build a BluetoothConnector wired to fakes, with the async path on."""
    from types import SimpleNamespace
    import re

    # A previous test's cleanup may have released the hold; every connector
    # starts with the hold down so connect_delay actually blocks again.
    _CONNECT_HOLD.clear()

    from asha_manager.bluetooth import connector as connector_mod
    from asha_manager.config.settings import BluetoothConnectorSettings

    settings = BluetoothConnectorSettings(
        allow_mac_replacement=False,
        max_concurrent_connect_attempts=2,
        connect_max_retries=1,
        retry_delay=0.01,
        connect_attempt_timeout=5.0,
        use_dbus=False,
        enable_async_loop=True,
        bt_cmd=["bluetoothctl"],
        remove_on_timeout=False,
        pair_trust_all=False,
        disable_discoverable_mode="none",
        pre_connect_delay=0.0,
        reconnect_secondary_enabled=False,
        gatt_volume_sec_id="0000",
        bt_connect_marker="Connection successful",
        bt_already_connected_marker="already connected",
        bt_verify_cmd="info",
        bt_connected_marker="Connected: yes",
        semaphore_timeout=2.0,
        async_timeout_buffer=1.0,
    )

    context = SimpleNamespace(
        runtime=SimpleNamespace(asha_started=False, asha_lock=threading.RLock(),
                                request_restart=lambda: None),
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
        re_mac=re.compile(r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"),
        volume_value="0xff",
        volume_sec_value="0xff",
        loudness=False,
        reconnect=False,
        primary_devices=["Aid"],
        secondary_devices=[],
        blacklist=[],
    )

    calls = []

    def fake_cmd(cmd, ttl=None, timeout=None, cmd_settings=None):
        args = [str(c) for c in cmd]
        calls.append(args)
        if connect_delay:
            # Interruptible hold, not a plain sleep: cancelling the awaiting
            # coroutine does not stop a running executor job, so every test
            # that blocks cached_cmd must release _CONNECT_HOLD in a cleanup
            # or the interpreter exit joins the straggler for the full delay
            # (the process outlived a passing test by ~30 s before this was
            # event-based).
            _CONNECT_HOLD.wait(connect_delay)
        if len(args) > 1 and args[1] == "connect":
            return connect_output
        if len(args) > 1 and args[1] == "info":
            return info_output
        return ""

    connector_mod.cached_cmd = fake_cmd

    conn = connector_mod.BluetoothConnector(
        context,
        backend=SimpleNamespace(remove=lambda mac: None, disconnect=lambda mac: None),
        device_manager=SimpleNamespace(),
        connection_delay=SimpleNamespace(is_active=lambda: False),
        asha_process=SimpleNamespace(),
        packet_loss=SimpleNamespace(),
        reconnect_manager=SimpleNamespace(),
        settings=settings,
        logger=logger,
        async_manager=async_manager,
        post_connect_executor=None,
    )
    return conn, calls


class TestConnectorShutdownRace(unittest.TestCase):
    """_connect_via_bluetoothctl must survive the loop disappearing."""

    def setUp(self):
        # cached_cmd is monkeypatched at module level by _make_connector;
        # restore it so other tests are unaffected.
        from asha_manager.bluetooth import connector as connector_mod
        from asha_manager.process import cached_cmd as real_cached_cmd
        self._connector_mod = connector_mod
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.logger = _Logger()

    def _connector(self, **kw):
        executor_join_timeout = kw.pop("executor_join_timeout", None)
        manager_kwargs = {}
        if executor_join_timeout is not None:
            manager_kwargs["executor_join_timeout"] = executor_join_timeout
        self._mgr_logger = _Logger()
        mgr = AsyncEventLoopManager(self._mgr_logger, join_timeout=2.0,
                                    **manager_kwargs)
        self.addCleanup(mgr.stop)
        if kw.get("connect_delay"):
            # Cleanup runs before mgr.stop (LIFO): release the executor
            # straggler first so the final stop is not the unbounded wait.
            self.addCleanup(_CONNECT_HOLD.set)
        conn, calls = _make_connector(mgr, self.logger, **kw)
        self.addCleanup(conn.close)
        return mgr, conn, calls

    def test_normal_connection_still_works(self):
        """Requirement 3: preserve behaviour when the manager is alive."""
        mgr, conn, calls = self._connector()
        mgr.start()
        self.assertTrue(conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01"))
        self.assertTrue(any(a[1] == "connect" for a in calls))

    def test_failed_connection_still_reports_false(self):
        mgr, conn, calls = self._connector(info_output="Connected: no")
        mgr.start()
        self.assertFalse(conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01"))

    def test_connect_after_loop_stopped_returns_false_not_attribute_error(self):
        """The reported crash, as a test.

        Before the fix this raised
        'NoneType' object has no attribute 'call_soon_threadsafe'
        out of _connect_via_bluetoothctl.
        """
        mgr, conn, _ = self._connector()
        mgr.start()
        mgr.stop()  # loop is now None, worker still thinks it can connect
        result = conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01")
        self.assertFalse(result)
        self.assertNotIn("call_soon_threadsafe", self.logger.all_text())
        self.assertIn("Async event loop unavailable", self.logger.text("warning"))

    def test_connect_after_begin_shutdown_does_not_schedule(self):
        """Requirement 1: close the window at the source."""
        mgr, conn, calls = self._connector()
        mgr.start()
        conn.begin_shutdown()
        self.assertFalse(conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01"))
        self.assertEqual(calls, [], "no command should run once shutdown has begun")
        self.assertIn("shutdown in progress", self.logger.text("debug"))

    def test_inflight_attempt_is_cancelled_by_begin_shutdown(self):
        """Requirement 4: an in-flight worker must not block teardown.

        Without cancellation the worker waits out connect_attempt_timeout
        + async_timeout_buffer on a loop that will never run its
        coroutine.  Here that is 6 s; in production it is 27-47 s, past
        the 15 s shutdown watchdog.
        """
        mgr, conn, _ = self._connector(connect_delay=30.0)
        mgr.start()

        result = {}

        def worker():
            t0 = time.monotonic()
            result["value"] = conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01")
            result["elapsed"] = time.monotonic() - t0

        t = threading.Thread(target=worker, daemon=True)
        t.start()
        # Let the attempt get scheduled and start running.
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not conn._inflight_futures:
            time.sleep(0.01)
        self.assertTrue(conn._inflight_futures, "attempt was never tracked as in-flight")

        conn.begin_shutdown()  # as Application.shutdown() does
        t.join(timeout=10)

        self.assertFalse(t.is_alive(), "worker did not return after begin_shutdown()")
        self.assertIs(result.get("value"), False)
        self.assertLess(
            result["elapsed"], 6.0,
            "worker waited out its own timeout instead of being cancelled")
        self.assertEqual(conn._inflight_futures, set(), "in-flight future not untracked")

    def test_inflight_tracking_is_cleaned_up_on_success(self):
        mgr, conn, _ = self._connector()
        mgr.start()
        conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01")
        self.assertEqual(conn._inflight_futures, set())

    def test_stop_completes_promptly_with_bounded_executor_drain(self):
        """Requirement 5: the event-loop subsystem itself must terminate.

        begin_shutdown() returns the waiting worker promptly, but the blocking
        cached_cmd it dispatched through asyncio.to_thread keeps running in
        the loop's default executor; no public API can interrupt a running
        executor job.  Without a bounded drain, _run() then waits for that
        thread inside shutdown_default_executor(), stop() cannot join the
        loop thread within APP.ASYNC_LOOP_JOIN_TIMEOUT ("remains owned"),
        and close() is deferred for the whole straggler duration (30 s
        here; the interpreter exit also joined it).  With
        APP.ASYNC_EXECUTOR_JOIN_TIMEOUT set, stop() must succeed and the
        loop must be closed even though the straggler is still blocked.
        """
        mgr, conn, calls = self._connector(connect_delay=30.0,
                                           executor_join_timeout=0.5)
        mgr.start()
        loop = mgr.loop  # stop() detaches the public handle

        t = threading.Thread(target=conn._connect_via_bluetoothctl,
                             args=("AA:BB:CC:DD:EE:01",), daemon=True)
        t.start()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not conn._inflight_futures:
            time.sleep(0.01)
        self.assertTrue(conn._inflight_futures, "attempt was never tracked as in-flight")

        # _inflight_futures is registered in _run_inflight_attempt BEFORE the
        # attempt coroutine's first step, so it does not yet prove the
        # blocking cached_cmd is running inside the loop's default executor.
        # If begin_shutdown() wins the pre-dispatch race -- cancelling the
        # attempt before its asyncio.to_thread submission, or while its job
        # is still queued (a queued executor job IS cancellable) -- then no
        # straggler exists: shutdown_default_executor() completes instantly,
        # nothing is abandoned, and the warning below is CORRECTLY silent.
        # Observed in the field on a loaded CPython 3.14 full-suite runner
        # as "'APP.ASYNC_EXECUTOR_JOIN_TIMEOUT' not found in ''" and
        # reproduced here at 113/640 under 8x CPU oversubscription (every
        # failure had calls==[] and no drain error).  fake_cmd records the
        # call before it blocks on _CONNECT_HOLD, so a non-empty calls list
        # guarantees the straggler is running in the executor and makes the
        # drain assertions below deterministic.  The mirror contract --
        # pre-dispatch cancellation leaves the drain silent -- is pinned by
        # TestAsyncEventLoopManagerGuards
        # .test_cancellation_before_executor_dispatch_leaves_drain_silent.
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not calls:
            time.sleep(0.01)
        self.assertTrue(calls, "no cached_cmd job reached the default executor")

        conn.begin_shutdown()  # as Application.shutdown() does
        t.join(timeout=10)
        self.assertFalse(t.is_alive(), "worker did not return after begin_shutdown()")

        # The executor straggler is still blocked on _CONNECT_HOLD here.
        t0 = time.monotonic()
        self.assertTrue(mgr.stop(),
                        "loop thread outlived stop()'s join timeout: the "
                        "default-executor drain was not bounded")
        elapsed = time.monotonic() - t0
        self.assertLess(
            elapsed, 5.0,
            "stop() waited out the 30 s straggler instead of abandoning "
            "the drain after APP.ASYNC_EXECUTOR_JOIN_TIMEOUT")
        self.assertIsNone(mgr.loop)
        self.assertTrue(loop.is_closed(), "event loop was leaked unclosed")
        self.assertIn("APP.ASYNC_EXECUTOR_JOIN_TIMEOUT",
                      self._mgr_logger.text("warning"),
                      "the abandoned drain must be logged with its setting")

    def test_worker_racing_stop_never_raises_attribute_error(self):
        """Full race: connection workers running while the loop stops."""
        mgr, conn, _ = self._connector(connect_delay=0.05)
        mgr.start()
        failures = []

        def worker(i):
            try:
                conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:%02d" % (i % 90 + 1))
            except BaseException as e:  # noqa: BLE001 - the test asserts on this
                failures.append(e)

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(8)]
        for t in threads:
            t.start()
        time.sleep(0.05)
        mgr.stop()
        for t in threads:
            t.join(timeout=15)

        self.assertEqual(
            [type(e).__name__ for e in failures], [],
            "worker raised during loop teardown: %r" % (failures[:1],))
        self.assertNotIn("call_soon_threadsafe", self.logger.all_text())

    def test_rejected_submission_leaks_no_coroutine(self):
        """A declined submission must not leave an un-awaited coroutine.

        The warning is emitted from the coroutine's finaliser, so force a
        collection and watch for it.
        """
        import gc
        import warnings

        mgr, conn, _ = self._connector()
        mgr.start()
        mgr.stop()
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            self.assertFalse(conn._connect_via_bluetoothctl("AA:BB:CC:DD:EE:01"))
            gc.collect()
        leaked = [str(w.message) for w in caught
                  if "never awaited" in str(w.message)]
        self.assertEqual(leaked, [], "un-awaited coroutine leaked on rejection")

    def test_begin_shutdown_is_idempotent(self):
        mgr, conn, _ = self._connector()
        mgr.start()
        conn.begin_shutdown()
        conn.begin_shutdown()
        self.assertTrue(conn._shutdown_pending)

    def test_zero_executor_join_timeout_skips_the_drain(self):
        """APP.ASYNC_EXECUTOR_JOIN_TIMEOUT=0 disables the drain entirely.

        The loop thread must close its loop without waiting for the
        straggler even once, and stop() must still succeed.
        """
        mgr, conn, calls = self._connector(connect_delay=30.0,
                                           executor_join_timeout=0)
        mgr.start()
        loop = mgr.loop

        t = threading.Thread(target=conn._connect_via_bluetoothctl,
                             args=("AA:BB:CC:DD:EE:02",), daemon=True)
        t.start()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not conn._inflight_futures:
            time.sleep(0.01)
        self.assertTrue(conn._inflight_futures)
        # Same precondition as
        # test_stop_completes_promptly_with_bounded_executor_drain: without
        # a running straggler this test would pass vacuously (nothing for
        # the skip to apply to).
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not calls:
            time.sleep(0.01)
        self.assertTrue(calls, "no cached_cmd job reached the default executor")

        conn.begin_shutdown()
        t.join(timeout=10)
        self.assertFalse(t.is_alive())

        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        elapsed = time.monotonic() - t0
        self.assertLess(elapsed, 5.0)
        self.assertTrue(loop.is_closed())
        # 0 means "skip the drain": the abandonment warning must NOT fire.
        self.assertNotIn("APP.ASYNC_EXECUTOR_JOIN_TIMEOUT",
                         self._mgr_logger.text("warning"))


class TestNoRawLoopDereference(unittest.TestCase):
    """Static guard: nothing may reach into the manager's loop attribute."""

    def test_no_module_dereferences_async_manager_loop(self):
        import asha_manager
        root = os.path.dirname(os.path.abspath(asha_manager.__file__))
        offenders = []
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in ("tests", "__pycache__")]
            for name in filenames:
                if not name.endswith(".py"):
                    continue
                path = os.path.join(dirpath, name)
                with open(path) as f:
                    for lineno, line in enumerate(f, 1):
                        stripped = line.strip()
                        if stripped.startswith("#"):
                            continue
                        if "_async_manager.loop" in line:
                            offenders.append(f"{os.path.relpath(path, root)}:{lineno}")
        self.assertEqual(
            offenders, [],
            "use AsyncEventLoopManager.run_coroutine_threadsafe() instead of "
            "reading .loop directly: %r" % (offenders,))


if __name__ == "__main__":
    unittest.main(verbosity=2)
