import asyncio
import threading
import time
from concurrent.futures import CancelledError as FutCancelledError
from concurrent.futures import ThreadPoolExecutor
from concurrent.futures import TimeoutError as FutTimeoutError

from ..config.settings import ConnectionDispatchSettings, ReconnectAttemptSettings, SecondaryReconnectSettings, ConnectionVerificationSettings, ReconnectBackoffSettings, DfuFilterSettings, ReconnectOperationSettings, ConnectionOutcomeSettings, ConnectionWorkerSettings
from ..core.async_loop import AsyncEventLoopManager, AsyncLoopUnavailable
from ..core.events import DeviceConnected, DeviceReconnected
from ..process import cached_cmd
# Shared pure outcome classifier (marker matching only).  Reconnect
# passes no not-available marker and mac=None, so it consumes neither
# the NOT_AVAILABLE nor the CONNECTED_EVENT category -- both fall
# through to the retry branch exactly as before the refactor.  Its
# routing (success -> text verify; timeout/InProgress -> poll) is also
# unchanged; see tests/test_connect_outcome_matrix.py.
from .connector import (
    OUTCOME_CLIENT_TIMEOUT,
    OUTCOME_IN_PROGRESS,
    OUTCOME_SUCCESS_MARKER,
    _classify_connect_outcome,
)
# Shared effective-volume core, owned by its neutral module since the
# architecture remediation (gatt_manager/reconnect must not import the
# whole connector for one pure policy function).
from .volume_selection import _effective_volume

# Module-level alias: tests (and callers) patch this name to substitute the
# thread hop.  requires-python >= 3.10, so asyncio.to_thread always exists.
_asyncio_to_thread = asyncio.to_thread


class SecondaryReconnectionManager:
    def __init__(
        self,
        settings: SecondaryReconnectSettings,
        logger,
        runtime,
        event_bus,
        backend,
        async_manager: AsyncEventLoopManager = None,
        cmd_settings=None,
        pair_gate=None,
    ):
        self._dispatch_settings = ConnectionDispatchSettings.capture(settings)
        self._worker_settings = ConnectionWorkerSettings.capture(settings)
        self._outcome_settings = ConnectionOutcomeSettings.capture(settings)
        self._operation_settings = ReconnectOperationSettings.capture(settings)
        self._dfu_profile = DfuFilterSettings.capture(settings)
        self._backoff = ReconnectBackoffSettings.capture(settings)
        self._verification = ConnectionVerificationSettings.from_settings(settings)
        # Validated before the executor exists.
        self._attempt_settings = ReconnectAttemptSettings.capture(settings)
        self.settings = settings
        self.logger = logger
        self.runtime = runtime
        self.event_bus = event_bus
        self.backend = backend
        # BT.PAIR_BEFORE_CONNECT gate; None (minimal wiring or the registered
        # default) preserves the reconnect path's connect-first behavior.
        self.pair_gate = pair_gate
        self._stop_events: dict = {}
        self._lock = threading.Lock()
        # Track per-MAC generation so old workers don't clobber new ones.
        self._worker_gens: dict[str, int] = {}
        self.executor = ThreadPoolExecutor(max_workers=self._worker_settings.pool_max_workers)
        self._volume_sec_value = self._attempt_settings.volume_sec_value
        self._volume_sec_id = self._attempt_settings.volume_sec_id
        self.device_manager = None
        self._loudness = False
        self._use_async = self._dispatch_settings.enable_async_loop
        self._async_manager = async_manager if self._use_async else None
        self._bt_cmd = list(self._verification.argv)
        # bluetoothctl connect verb (BTP.CONNECT_CMD via settings.bt_connect_cmd).
        self._connect_cmd = self._attempt_settings.connect_cmd
        self._use_dbus = self._attempt_settings.use_dbus
        self._retry_delay = self._attempt_settings.retry_delay
        self._lost_device_names: dict = {}
        self._lost_device_names_lock = threading.Lock()
        self._cmd_settings = cmd_settings
        # In-flight cross-thread futures from the async bluetoothctl
        # reconnect path, keyed by mac.lower().  stop_all() cancels them
        # so a worker blocked in future.result() returns promptly at
        # shutdown: without this, the worker waits out
        # RECONN.TOTAL_TIMEOUT + RECONN.ASYNC_TIMEOUT_BUFFER (default
        # 30.0 + 5.0) on a loop that the shutdown sequence has already
        # stopped -- a future that can then never resolve, well past the
        # shutdown watchdog, forcing os._exit(1).  stop_all() is invoked
        # by the service container BEFORE AsyncEventLoopManager.stop()
        # (registration order: reconnect after async_manager, shutdown is
        # reversed) and by _partial_restart while the loop is alive, so
        # the cancellation can actually be delivered in both paths.
        self._inflight_futs: dict = {}
        self._inflight_futs_lock = threading.Lock()
        # Process-terminal barrier set by begin_shutdown() (and by the
        # service-container stop(), which is terminal-only): once set,
        # start() refuses to dispatch new workers.  Closes the residual
        # window in which a DeviceDisconnected/AshaRemoveDevice event
        # landing between begin_shutdown() and this manager's own stop()
        # would submit a FRESH worker whose stop event nobody had set yet
        # -- the same class of hazard the begin_shutdown forward closed
        # for workers that already existed.  Never cleared: this is a
        # process-terminal signal, and partial restarts never call
        # begin_shutdown()/stop().
        self._shutdown_pending = False

    def set_device_manager(self, dm):
        self.device_manager = dm

    def set_loudness(self, loudness: bool):
        self._loudness = loudness

    def start(self, mac: str, name: str):
        if self._shutdown_pending:
            # Terminal shutdown already declared: no new dispatch may start.
            if self.logger:
                self.logger.debug("Secondary reconnect refused for %s: terminal shutdown in progress", mac)
            return False
        if self._dfu_profile.rejects(name):
            if self.logger:
                self.logger.debug("Secondary reconnect rejected by DFU policy: %s (%r)", mac, name)
            return False
        with self._lost_device_names_lock:
            self._lost_device_names[mac] = name
        with self._lock:
            if mac in self._stop_events:
                self._stop_events[mac].set()
            stop = threading.Event()
            self._stop_events[mac] = stop
            self._worker_gens[mac] = self._worker_gens.get(mac, 0) + 1
            gen = self._worker_gens[mac]
        try:
            self.executor.submit(self._worker, mac, name, stop, gen)
        except RuntimeError:
            # Residual race: the executor was shut down between the
            # _shutdown_pending check and this submit.  Roll back the
            # dispatch bookkeeping so no phantom stop event / generation
            # survives, and report the refusal -- the work did not start
            # and never will (same contract as AsyncLoopUnavailable).
            with self._lock:
                if self._worker_gens.get(mac) == gen:
                    self._worker_gens.pop(mac, None)
                    self._stop_events.pop(mac, None)
            if self.logger:
                self.logger.debug(
                    "Secondary reconnect refused for %s: reconnect executor already shut down", mac)
            return False

    def cancel(self, mac: str):
        with self._lock:
            evt = self._stop_events.get(mac)
            if evt:
                evt.set()

    # The stop event of the worker running on THIS thread.  stop_all() clears the
    # per-mac map, so an attempt that is already running cannot look its event up
    # there; the D-Bus retry loop below waits on this one instead.
    _tls = threading.local()

    def _worker(self, mac: str, name: str, stop: threading.Event, gen: int):
        self._tls.stop = stop
        try:
            self._run_worker(mac, name, stop, gen)
        finally:
            self._tls.stop = None

    def _run_worker(self, mac: str, name: str, stop: threading.Event, gen: int):
        policy = self._backoff
        max_attempts = policy.max_attempts
        delay = policy.initial_delay
        retries = policy.retry_attempts
        attempts = 0

        if self.device_manager and not self.device_manager.reserve_slot(mac, "secondary"):
            if self.logger:
                self.logger.debug("Secondary reconnection skipped: no slot available")
            with self._lost_device_names_lock:
                self._lost_device_names.pop(mac, None)
            with self._lock:
                if self._worker_gens.get(mac) == gen:
                    self._stop_events.pop(mac, None)
                    self._worker_gens.pop(mac, None)
            return

        try:
            while not stop.is_set() and attempts < max_attempts:
                if stop.wait(delay):
                    break
                if self._reconnect_attempt(mac, retries):
                    # A newer start() supersedes this worker the
                    # moment it bumps _worker_gens[mac].  A stale success
                    # must not register the device, write GATT volume,
                    # publish events, mutate volume bookkeeping, or consume
                    # the newer generation's slot reservation -- the newer
                    # worker owns the outcome now.  The check runs under
                    # _lock, the same lock start() bumps the generation
                    # under, so the read cannot straddle a supersession;
                    # the finally below is ownership-gated as well, so the
                    # early return cannot release the newer reservation.
                    with self._lock:
                        if self._worker_gens.get(mac) != gen:
                            self.logger.debug(
                                "Suppressing stale reconnect success for %s: "
                                "superseded by generation %s",
                                mac, self._worker_gens.get(mac))
                            return
                    if self.device_manager:
                        self.device_manager.add(mac, name, "secondary", self._volume_sec_value, reserved=True)
                        vol = self._get_effective_volume(mac)
                        if self._operation_settings.apply_gatt_on_reconnect:
                            try:
                                if self.backend.write_characteristic(mac, self._volume_sec_id, vol):
                                    self.device_manager.set_vol(mac, vol)
                                    self.logger.gatt(
                                        "Applied GATT volume to reconnected secondary %s (volume=%s)", mac, vol
                                    )
                            except Exception as e:
                                self.logger.error("Error applying GATT volume on reconnect: %s", e, exc_info=True)
                    self.logger.reconn("Reconnected %s", mac)
                    self.event_bus.publish(DeviceReconnected(mac=mac))
                    self.event_bus.publish(DeviceConnected(mac=mac))
                    return
                attempts += 1
                delay = policy.next_delay(delay, attempts)
            self.logger.reconn("Giving up reconnection to %s after %d attempts", mac, attempts)
        except Exception:
            if self.logger:
                self.logger.error(
                    "Unhandled error in reconnect worker for %s (%s)", mac, name,
                    exc_info=True)
        finally:
            with self._lock:
                # The slot release is conditional on still owning
                # the generation.  release_slot itself is generation-blind
                # (device_manager.py pops _pending_macs[mac]), so an
                # unguarded release here would delete the reservation of a
                # newer worker still in flight -- reachable today via the
                # give-up path.  Holding _lock across the ownership check
                # and the release makes the pair atomic against start()'s
                # generation bump (same lock); when this worker IS stale,
                # it leaves both the reservation and the dict entries to
                # the newer generation.  Lock order _lock ->
                # DeviceManager._lock; no reverse edge exists.
                if self._worker_gens.get(mac) == gen:
                    if self.device_manager and not self.device_manager.is_connected(mac):
                        self.device_manager.release_slot(mac)
                    # Only clean up dict entries if we are still the current generation.
                    self._stop_events.pop(mac, None)
                    self._worker_gens.pop(mac, None)
            with self._lost_device_names_lock:
                if self._lost_device_names.get(mac) == name:
                    self._lost_device_names.pop(mac, None)

    def _reconnect_attempt(self, mac: str, retries: int) -> bool:
        # BT.PAIR_BEFORE_CONNECT: the secondary reconnection worker is a
        # normal connection path and cannot bypass the prerequisite. The gate
        # is evaluated once per attempt (not per inner retry); a refused gate
        # ends the attempt with no Connect issued, exactly like the
        # connector's gated path.
        gate = getattr(self, 'pair_gate', None)
        if gate is not None and not gate.gate(mac):
            self.logger.info(
                "Reconnect to %s withheld: pair-before-connect did not "
                "establish a paired/bonded state", mac)
            return False
        if self._use_dbus and hasattr(self.backend, "_proxy"):
            return self._reconnect_via_dbus(mac, retries)
        else:
            return self._reconnect_via_bluetoothctl(mac, retries)

    def _reconnect_via_dbus(self, mac: str, retries: int) -> bool:
        stop = getattr(self._tls, "stop", None)
        for _ in range(retries):
            if stop is not None and stop.is_set():
                return False            # cancelled: no further connect attempts
            if self.backend.connect(mac) and self.backend.is_connected(mac):
                return True
            # Wait out the retry delay on the stop event so cancel()/stop_all() end
            # this attempt at once instead of after retries x APP.RETRY_DELAY
            # (which could outlast the shutdown watchdog).
            if stop is not None:
                if stop.wait(self._retry_delay):
                    return False
            else:
                time.sleep(self._retry_delay)
        return False

    def _reconnect_via_bluetoothctl(self, mac: str, retries: int) -> bool:
        connect_marker = self._outcome_settings.bt_connect_marker
        already_connected_marker = self._outcome_settings.bt_already_connected_marker
        verify_cmd = self._verification.verify_cmd
        connected_marker = self._verification.connected_marker
        in_progress_marker = self._outcome_settings.bt_in_progress_marker
        total_timeout = self._operation_settings.total_timeout
        # Guard against division by zero if retries configured as 0
        retries_safe = retries if retries > 0 else 1
        per_try_timeout = total_timeout / retries_safe if retries_safe else total_timeout

        if self._use_async and self._async_manager:

            async def _verify_once():
                try:
                    info = await asyncio.wait_for(
                        _asyncio_to_thread(
                            cached_cmd,
                            self._verification.command(mac),
                            ttl=0,
                            cmd_settings=self._cmd_settings,
                        ),
                        timeout=per_try_timeout,
                    )
                except asyncio.TimeoutError:
                    return False
                return self._verification.is_connected(info)

            async def _poll_verify_until(deadline):
                # Same reasoning as BluetoothConnector._connect_via_
                # bluetoothctl: an ambiguous connect outcome (our own
                # timeout, or BlueZ's InProgress) may mean the daemon is
                # still processing a Connect() we already triggered.
                # Poll for the real outcome, within the SAME per-try
                # budget a blind retry would have used, instead of
                # blindly re-issuing `connect`.
                while True:
                    if await _verify_once():
                        return True
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return False
                    await asyncio.sleep(min(self._retry_delay, remaining))

            async def _attempt():
                for _ in range(retries):
                    iteration_deadline = time.monotonic() + per_try_timeout
                    try:
                        out = await asyncio.wait_for(
                            _asyncio_to_thread(
                                cached_cmd,
                                self._bt_cmd + [self._connect_cmd, mac],
                                ttl=0,
                                cmd_settings=self._cmd_settings,
                            ),
                            timeout=per_try_timeout,
                        )
                    except asyncio.TimeoutError:
                        out = None
                    # Shared pure classification; routing unchanged.
                    # mac=None and no not-available marker: CONNECTED_EVENT
                    # and NOT_AVAILABLE can never be returned here, so a
                    # [CHG] Connected event or a missing Device1 object
                    # still falls through to the retry branch exactly as
                    # before the refactor.
                    outcome = _classify_connect_outcome(
                        out,
                        connect_marker=connect_marker,
                        already_connected_marker=already_connected_marker,
                        in_progress_marker=in_progress_marker,
                    )
                    if outcome == OUTCOME_SUCCESS_MARKER:
                        if await _verify_once():
                            return True
                        await asyncio.sleep(self._retry_delay)
                        continue
                    if outcome in (OUTCOME_CLIENT_TIMEOUT, OUTCOME_IN_PROGRESS):
                        if await _poll_verify_until(iteration_deadline):
                            return True
                        continue
                    await asyncio.sleep(self._retry_delay)
                return False

            # Same lifecycle race as BluetoothConnector._connect_via_
            # bluetoothctl: reading self._async_manager.loop directly can
            # pick up the None that stop() has just written, producing
            # "'NoneType' object has no attribute 'call_soon_threadsafe'".
            # Route through the manager's guarded API, which snapshots and
            # validates the loop atomically and closes the coroutine if it
            # declines the submission.
            # _attempt() is invoked inside the wrapper so a declined
            # submission cannot leave it as an un-awaited coroutine.
            async def _guarded_attempt():
                return await asyncio.wait_for(_attempt(), timeout=total_timeout)

            coro = _guarded_attempt()
            try:
                future = self._async_manager.run_coroutine_threadsafe(coro)
            except AsyncLoopUnavailable as e:
                self.logger.warning(
                    "Async event loop unavailable; abandoning reconnection attempt to %s (%s)",
                    mac, e)
                return False
            # Track the cross-thread future so stop_all() can cancel it
            # during shutdown (see _inflight_futs in __init__).  A set
            # per mac: two generations of the same mac can overlap
            # briefly when start() replaces a worker that is still
            # unwinding its result() wait.
            mac_key = (mac or "").lower()
            with self._inflight_futs_lock:
                self._inflight_futs.setdefault(mac_key, set()).add(future)
            try:
                return future.result(
                    timeout=total_timeout + self._operation_settings.async_timeout_buffer)
            except (FutTimeoutError, asyncio.TimeoutError):
                self.logger.error("Reconnection attempt to %s timed out", mac)
                # The caller gives up here, so stop the attempt as well: a coroutine
                # that outlived its own deadline would otherwise keep running on
                # the shared loop while the next retry starts another one.  A no-op
                # when it has already finished.
                future.cancel()
                return False
            except (FutCancelledError, asyncio.CancelledError):
                # asyncio.CancelledError derives from BaseException on
                # 3.8+, so the handler below would not catch it.
                self.logger.debug("Reconnection attempt to %s cancelled", mac)
                return False
            except Exception as e:
                self.logger.error("Reconnection attempt to %s failed: %s", mac, e, exc_info=True)
                return False
            finally:
                with self._inflight_futs_lock:
                    fut_set = self._inflight_futs.get(mac_key)
                    if fut_set is not None:
                        fut_set.discard(future)
                        if not fut_set:
                            self._inflight_futs.pop(mac_key, None)
        else:
            for _ in range(retries):
                iteration_deadline = time.monotonic() + per_try_timeout
                out = cached_cmd(
                    self._bt_cmd + [self._connect_cmd, mac],
                    ttl=0,
                    timeout=per_try_timeout,
                    cmd_settings=self._cmd_settings,
                )
                # Shared pure classification; routing unchanged (see
                # the async branch above for the not-available/event note).
                outcome = _classify_connect_outcome(
                    out,
                    connect_marker=connect_marker,
                    already_connected_marker=already_connected_marker,
                    in_progress_marker=in_progress_marker,
                )
                if outcome == OUTCOME_SUCCESS_MARKER:
                    info = cached_cmd(
                        self._verification.command(mac),
                        ttl=0,
                        timeout=per_try_timeout,
                        cmd_settings=self._cmd_settings,
                    )
                    if self._verification.is_connected(info):
                        return True
                    time.sleep(self._retry_delay)
                    continue
                if outcome in (OUTCOME_CLIENT_TIMEOUT, OUTCOME_IN_PROGRESS):
                    if self._poll_verify_sync(mac, verify_cmd, connected_marker, per_try_timeout, iteration_deadline):
                        return True
                    continue
                time.sleep(self._retry_delay)
            return False

    def _poll_verify_sync(self, mac, verify_cmd, connected_marker, per_try_timeout, deadline):
        # Retain legacy helper arguments, but do not let them replace the
        # validated construction snapshot during an in-flight operation.
        while True:
            info = cached_cmd(
                self._verification.command(mac),
                ttl=0,
                timeout=per_try_timeout,
                cmd_settings=self._cmd_settings,
            )
            if self._verification.is_connected(info):
                return True
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return False
            time.sleep(min(self._retry_delay, remaining))

    def _get_effective_volume(self, mac: str) -> str:
        # The reconnect-specific device_manager guard is preserved
        # here (not in the shared helper) because it is semantically
        # required: this manager's device_manager starts as None and is
        # wired later via set_device_manager().  Guard-first is
        # order-equivalent with the earlier loudness-first order -- with a
        # falsy device_manager both orders return the secondary value,
        # and with a present device_manager the helper's loudness
        # short-circuit produces the same secondary value.
        if not self.device_manager:
            return self._volume_sec_value
        # dtype is constant "secondary" on the reconnect path, so the
        # helper's primary_value branch is provably unreachable;
        # primary_value=None fails loudly if that ever changes.
        return _effective_volume(
            mac, "secondary",
            primary_value=None,
            secondary_value=self._volume_sec_value,
            loudness=self._loudness,
            device_manager=self.device_manager)

    def begin_shutdown(self):
        """Signal a process-terminal application shutdown to this manager.

        Same effect as stop_all() (stop events set for every worker,
        in-flight cross-thread futures cancelled while the shared loop can
        still deliver the cancellation), but called EARLY: from
        BluetoothManager.begin_shutdown() at the very start of
        Application.shutdown(), not from this service's own stop() at the
        END of the container traversal.

        Why the earlier hook exists (shutdown-window audit): the container
        stops bluetooth BEFORE reconnect (reversed registration order), so
        without this forward a worker sitting BETWEEN two reconnect
        attempts observed no stop signal while the backend teardown had
        already begun -- it could issue a fresh `bluetoothctl connect`
        subprocess, and on success a GATT volume write, against a backend
        whose pool/processes were being closed (the bluetoothctl pool
        would even spawn a replacement child for a late caller). Setting
        the events here closes that between-attempts window: the current
        bounded attempt still finishes (a running subprocess cannot be
        un-spawned), but no NEW attempt starts once terminal shutdown has
        been declared.  Also latches _shutdown_pending so a
        DeviceDisconnected/AshaRemoveDevice event landing after this call
        cannot dispatch a fresh worker into the teardown window.
        Idempotent; the later stop() calls this state again (set() on an
        already-set event is a no-op).
        """
        with self._lock:
            self._shutdown_pending = True
        self.stop_all()

    def stop_all(self):
        with self._lock:
            for evt in self._stop_events.values():
                evt.set()
            self._stop_events.clear()
            self._worker_gens.clear()
        # Cancel in-flight cross-thread futures while the shared async
        # loop can still deliver the cancellation (both stop_all callers
        # run before AsyncEventLoopManager.stop(): the service container
        # stops services in reversed registration order, and the partial
        # restart path calls stop_all() directly).  A worker blocked in
        # future.result() wakes with CancelledError and exits via its
        # normal stop-event path instead of waiting out the full
        # total_timeout + async_timeout_buffer budget on a loop that is
        # about to (or already did) stop.  Each worker removes its own
        # entry in its finally block; cancelling here does not clear the
        # map so a worker already unwinding still finds its set.
        with self._inflight_futs_lock:
            pending = [fut for fut_set in self._inflight_futs.values()
                       for fut in fut_set]
        for fut in pending:
            try:
                fut.cancel()
            except Exception:
                pass

    def shutdown(self):
        # Terminal-only in production (service-container stop).  Latch the
        # same barrier begin_shutdown() sets, so start() refuses even when
        # this manager is stopped without the early forward (embeddings,
        # tests).
        with self._lock:
            self._shutdown_pending = True
        self.stop_all()
        # cancel_futures was added in Python 3.9; the fallback for older
        # versions is unreachable under requires-python >= 3.10 and is
        # kept as is.  Without cancel_futures, queued reconnect workers run
        # after shutdown completes and can hit already-stopped services
        # (e.g. the async event loop), producing misleading errors long
        # after "Application shutdown complete" has logged.
        try:
            self.executor.shutdown(wait=False, cancel_futures=True)
        except TypeError:
            self.executor.shutdown(wait=False)

    def stop(self):
        self.shutdown()
