"""Deterministic shutdown-straggler hazard regression tests (late-completion audit).

Covers the three hazards the late-worker/shutdown audit confirmed by evidence,
each with event-based synchronization (no scheduler-timing sleeps for race
ordering):

1. A blocking worker dispatched through the shared loop's default executor
   (asyncio.to_thread) keeps running after the bounded drain abandons it and
   the loop closes; the teardown task drain resolves its awaiting task as
   cancelled (so no late result is ever delivered to a waiter),
   the manager refuses a replacement session while the retiring worker lives,
   and a restart becomes possible again once the straggler exits.

2. A secondary-reconnect worker sitting BETWEEN two attempts observed no stop
   signal until the container reached reconnect's own stop() -- after the
   backend teardown had begun -- and could issue a fresh connect against a
   closed backend.  BluetoothManager.begin_shutdown() now forwards into
   SecondaryReconnectionManager.begin_shutdown() at the very start of
   Application.shutdown(), closing that between-attempts window.

3. GATT poke sequences spawned by the ASHA streaming trigger are independent
   daemon threads; a RUNNING poke cannot be recalled, but after
   begin_shutdown() no further repetition (and no new sequence) may start.
   With ASHA.PERSIST_ON_EXIT=true the ASHA subprocess survives stop(), so
   without this gate the sequences keep issuing real remote writes during
   teardown.

4. Application.shutdown() is a check-then-act teardown: concurrent callers
   must elect exactly one owner.

Every blocked worker is released in a cleanup (LIFO before manager stops), so
no test leaves a straggler behind for the interpreter's finalization join.
"""
import asyncio
import os
import threading
import time
import unittest
from concurrent.futures import CancelledError as FutCancelledError
from types import SimpleNamespace
from unittest.mock import Mock, patch


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *args):
        self.records.append((level, msg % args if args else msg))

    def debug(self, msg, *args, exc_info=False):
        self._rec("DEBUG", msg, *args)

    def warning(self, msg, *args, exc_info=False):
        self._rec("WARNING", msg, *args)

    def info(self, msg, *args):
        self._rec("INFO", msg, *args)

    def error(self, msg, *args, exc_info=False):
        self._rec("ERROR", msg, *args)

    def reconn(self, msg, *args):
        self._rec("RECONN", msg, *args)

    def gatt(self, msg, *args):
        self._rec("GATT", msg, *args)

    def find(self, needle):
        return [m for _, m in self.records if needle in m]


class TestLateLoopWorkerLifecycle(unittest.TestCase):
    """Hazard 1: to_thread straggler outlives drain abandon + loop close."""

    def test_straggler_runs_to_completion_without_delivery_and_gates_restart(self):
        from asha_manager.core.async_loop import AsyncEventLoopManager

        logger = _Logger()
        # executor_join_timeout (0.5) > join_timeout (0.2): stop() gives up
        # joining while the abandoned drain is still winding down, so the
        # retiring worker is retained and a replacement session is refused.
        mgr = AsyncEventLoopManager(logger, join_timeout=0.2,
                                    executor_join_timeout=0.5)
        mgr.start()
        self.addCleanup(mgr.stop)

        started = threading.Event()
        release = threading.Event()
        completed = []

        def job():
            started.set()
            # Interruptible hold: the awaiting coroutine may be abandoned,
            # but this worker keeps running exactly as production does.
            release.wait(timeout=10.0)
            completed.append(True)
            return "late-result"

        fut = mgr.run_coroutine_threadsafe(asyncio.to_thread(job))
        self.assertTrue(started.wait(5.0),
                        "the blocking job must have started on the executor")

        # stop(): the bounded drain abandons the straggler, the loop closes.
        t0 = time.monotonic()
        stop_ok = mgr.stop()
        self.assertLess(time.monotonic() - t0, 2.0,
                        "stop() must be bounded by join_timeout, not by the straggler")
        self.assertFalse(stop_ok,
                         "the loop thread is still winding down the abandoned drain")
        self.assertIsNone(mgr.loop)
        self.assertFalse(mgr.is_available())

        # Session B cannot start while the retiring worker is alive.
        self.assertFalse(
            mgr.start(),
            "a replacement session must be refused while the retiring "
            "worker is still stopping")

        # Wait for the executor drain to expire (the straggler is still
        # blocked, so that drain cannot complete), then for the task drain
        # to cancel the awaiting coroutine and the loop thread to close
        # the loop.  stop() detached the public handle (thread is None);
        # the actual owner is retained in _retiring until a later start()
        # clears it.
        retiring_worker = mgr._retiring[1]
        self.assertIsNotNone(retiring_worker)
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and retiring_worker.is_alive():
            time.sleep(0.01)
        self.assertFalse(retiring_worker.is_alive(),
                         "the abandoned drain must expire at the configured "
                         "bound and the loop thread must exit")

        # NOW release the straggler: the FUNCTION runs to completion after
        # the loop closed (cancelling the awaiting coroutine never stopped
        # the thread), but its result can never be delivered: the awaiting
        # task was already resolved as cancelled by the teardown task drain.
        release.set()
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and not completed:
            time.sleep(0.01)
        self.assertEqual(completed, [True],
                         "the blocking function itself must run to completion; "
                         "cancellation of the awaiting coroutine does not stop it")
        # The teardown drain resolved the awaiting task as cancelled, so
        # the chained future carries no late result to anyone; the
        # function's completion (completed.append above) happened only in
        # its own thread.
        self.assertTrue(fut.cancelled(),
                        "the teardown task drain must resolve the straggler "
                        "as cancelled instead of leaving it pending forever")
        with self.assertRaises(FutCancelledError):
            # concurrent.futures.CancelledError, exactly what
            # _run_inflight_attempt's handler list covers.
            fut.result(timeout=0.5)

        # The retiring worker eventually exits (drain abandoned at 0.5 s),
        # after which a replacement session becomes possible again.
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and mgr.thread is not None \
                and mgr.thread.is_alive():
            time.sleep(0.01)
        self.assertTrue(mgr.start(),
                        "restart must work once the straggler exited")
        self.addCleanup(mgr.stop)


# ---------------------------------------------------------------------
# Hazard 2: reconnect between-attempts window during terminal shutdown
# ---------------------------------------------------------------------

def _reconnect_settings(total_timeout=5.0):
    from asha_manager.config.settings import SecondaryReconnectSettings
    return SecondaryReconnectSettings(
        mode="incremental",
        initial_delay=0.01,
        max_delay=1.0,
        max_attempts=3,
        backoff_multiplier=1.5,
        retry_attempts=2,
        apply_gatt_on_reconnect=False,
        partial_restart_clear_devices=True,
        partial_restart_clear_processed=True,
        volume_sec_value="0xff",
        volume_sec_id="2a01",
        pool_max_workers=1,
        enable_async_loop=False,
        use_dbus=False,
        bt_cmd=["bluetoothctl"],
        retry_delay=0.01,
        bt_connect_marker="Connection successful",
        bt_already_connected_marker="already connected",
        bt_verify_cmd="info",
        bt_connected_marker="Connected: yes",
        total_timeout=total_timeout,
        async_timeout_buffer=0.2,
    )


MAC = "0A:0B:0C:0D:0E:1D"
NAME = "AudioStream Adapter"


def _make_reconnect_manager(logger, async_manager=None):
    from asha_manager.bluetooth.reconnect import SecondaryReconnectionManager

    device_manager = SimpleNamespace(
        reserve_slot=lambda mac, dtype: True,
        is_connected=lambda mac: False,
        release_slot=lambda mac: None,
    )
    mgr = SecondaryReconnectionManager(
        _reconnect_settings(),
        logger,
        runtime=None,
        event_bus=SimpleNamespace(publish=lambda e: None),
        backend=object(),  # use_dbus=False -> backend never consulted
        async_manager=async_manager,
    )
    mgr.set_device_manager(device_manager)
    return mgr


class TestReconnectBeginShutdownWindow(unittest.TestCase):
    def test_begin_shutdown_prevents_new_attempts_mid_worker(self):
        logger = _Logger()
        mgr = _make_reconnect_manager(logger)
        self.addCleanup(mgr.shutdown)

        attempt_started = threading.Event()
        release = threading.Event()
        attempts = []

        def recorded_attempt(mac, retries):
            attempts.append(mac)
            if len(attempts) == 1:
                attempt_started.set()
                # The worker is mid-attempt when terminal shutdown lands.
                release.wait(timeout=10.0)
            return False

        mgr._reconnect_attempt = recorded_attempt
        mgr.start(MAC, NAME)
        self.assertTrue(attempt_started.wait(5.0),
                        "the first reconnect attempt must have started")

        # The early hook (forwarded from BluetoothManager.begin_shutdown()
        # at the START of Application.shutdown(), long before the container
        # reaches reconnect's own stop()): the between-attempts window closes
        # here, not after the backend teardown.
        mgr.begin_shutdown()
        release.set()

        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline and not logger.find("Giving up"):
            time.sleep(0.01)
        self.assertTrue(logger.find("Giving up"),
                        "the worker must exit its attempt loop after begin_shutdown")
        self.assertEqual(len(attempts), 1,
                         "no NEW attempt may start after begin_shutdown "
                         "(attempt log: %d)" % len(attempts))

    def test_worker_would_retry_without_shutdown_signal(self):
        """Control: the same loop retries when nobody declares shutdown --
        proving the assertion above can detect the hazard it guards."""
        logger = _Logger()
        mgr = _make_reconnect_manager(logger)
        self.addCleanup(mgr.shutdown)

        attempts = []

        def recorded_attempt(mac, retries):
            attempts.append(mac)
            return False

        mgr._reconnect_attempt = recorded_attempt
        mgr.start(MAC, NAME)

        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and not logger.find("Giving up"):
            time.sleep(0.01)
        self.assertTrue(logger.find("Giving up"),
                        "the bounded worker loop must terminate on its own")
        self.assertEqual(len(attempts), _reconnect_settings().max_attempts,
                         "without a shutdown signal the worker retries "
                         "max_attempts times (got %d)" % len(attempts))

    def test_begin_shutdown_is_idempotent_and_keeps_workers_joinable(self):
        logger = _Logger()
        mgr = _make_reconnect_manager(logger)
        self.addCleanup(mgr.shutdown)
        mgr._reconnect_attempt = lambda mac, retries: False
        mgr.start(MAC, NAME)
        mgr.begin_shutdown()
        mgr.begin_shutdown()  # second call must be a no-op, not an error
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline and not logger.find("Giving up"):
            time.sleep(0.01)
        self.assertTrue(logger.find("Giving up"))


class TestBluetoothManagerReconnectForward(unittest.TestCase):
    def test_begin_shutdown_forwards_to_reconnect_manager(self):
        from asha_manager.bluetooth.manager import BluetoothManager

        mgr = BluetoothManager.__new__(BluetoothManager)
        mgr.logger = _Logger()
        mgr.controller_recovery = None
        mgr.removal_policy = None
        mgr.stream_control = None
        mgr.connector = Mock()
        mgr.asha_monitor = Mock()
        mgr._reconnect_manager = Mock()
        mgr.begin_shutdown()
        mgr._reconnect_manager.begin_shutdown.assert_called_once_with()
        mgr.connector.begin_shutdown.assert_called_once_with()
        mgr.asha_monitor.begin_shutdown.assert_called_once_with()

    def test_forward_failure_does_not_block_other_teardown_signals(self):
        from asha_manager.bluetooth.manager import BluetoothManager

        mgr = BluetoothManager.__new__(BluetoothManager)
        mgr.logger = _Logger()
        mgr.controller_recovery = None
        mgr.removal_policy = None
        mgr.stream_control = None
        mgr.connector = Mock()
        mgr.asha_monitor = Mock()
        mgr._reconnect_manager = Mock()
        mgr._reconnect_manager.begin_shutdown.side_effect = RuntimeError("boom")
        mgr.begin_shutdown()  # must not raise
        mgr.connector.begin_shutdown.assert_called_once_with()
        mgr.asha_monitor.begin_shutdown.assert_called_once_with()
        self.assertTrue(mgr.logger.find("Reconnect begin_shutdown forward failed"))


# ---------------------------------------------------------------------
# Hazard 3: GATT poke sequences during process-terminal shutdown
# ---------------------------------------------------------------------

class TestGattSequenceProcessTerminal(unittest.TestCase):
    def _monitor(self, flip_on_first_poke):
        from asha_manager.bluetooth import asha_monitor as am

        mon = am.AshaMonitor.__new__(am.AshaMonitor)
        mon.logger = _Logger()
        mon.event_bus = SimpleNamespace(publish=lambda e: None)
        mon._gatt_settings = SimpleNamespace(
            frequency_int=3,
            trigger_duration=0.0,
            trigger_mode="constant",
            volume_id="00e4ca9e-ab14-41e4-8823-f9e70c7e91df",
            volume_sec_id="00e4ca9e-ab14-41e4-8823-f9e70c7e91df",
            volume_value="0x10",
            volume_sec_value="0x10",
            allow=True,
            script_template=None,
            bluetoothctl_timeout=5.0,
            bluetoothctl_cmd=["bluetoothctl"],
            fail_markers=None,
            fail_log_excerpt_chars=120,
        )
        mon._volume_retry = None
        mon._gatt_operation_context = threading.local()
        # A live pid: os.kill(pid, 0) on our own pid always succeeds, so
        # _asha_is_running() is True exactly as with PERSIST_ON_EXIT=true.
        mon.runtime = SimpleNamespace(
            asha_lock=threading.RLock(),
            asha_started=True,
            asha_handle=(os.getpid(), None, None, None),
        )
        mon._process_exit_pending = False

        calls = []

        def fake_run(cmd, input=None, capture_output=False, text=False,
                     timeout=None, **kwargs):
            calls.append((list(cmd), input))
            if flip_on_first_poke and len(calls) == 1:
                # begin_shutdown() lands while the first poke runs.
                mon._process_exit_pending = True
            return SimpleNamespace(returncode=0, stdout="Writing succeeded",
                                   stderr="")

        return mon, calls, fake_run

    def test_running_poke_completes_but_no_further_repetition_starts(self):
        mon, calls, fake_run = self._monitor(flip_on_first_poke=True)
        with patch("asha_manager.bluetooth.asha_monitor.subprocess.run",
                   side_effect=fake_run):
            # Synchronous invocation of the sequence body: the exact method
            # the gatt-seq-<mac> thread runs.
            mon._run_device_sequence_locked(MAC, NAME, "primary")
        self.assertEqual(len(calls), 1,
                         "the in-flight poke finished (it cannot be recalled), "
                         "but repetitions 2 and 3 must be skipped once "
                         "begin_shutdown() has been observed")

    def test_full_sequence_runs_without_shutdown(self):
        mon, calls, fake_run = self._monitor(flip_on_first_poke=False)
        with patch("asha_manager.bluetooth.asha_monitor.subprocess.run",
                   side_effect=fake_run):
            mon._run_device_sequence_locked(MAC, NAME, "primary")
        self.assertEqual(len(calls), 3,
                         "control: without the terminal flag the configured "
                         "frequency drives the repetitions")

    def test_no_new_sequence_starts_after_begin_shutdown(self):
        mon, calls, fake_run = self._monitor(flip_on_first_poke=False)
        mon.device_manager = Mock()
        mon._process_exit_pending = True
        with patch("asha_manager.bluetooth.asha_monitor.subprocess.run",
                   side_effect=fake_run):
            spawned = mon.fire_gatt_for_all_devices()
        self.assertEqual(spawned, 0)
        mon.device_manager.list_connected.assert_not_called()
        self.assertEqual(calls, [])

    def test_burned_one_shot_is_rearmed_when_trigger_produces_no_pokes(self):
        """The existing post-check re-arm must keep holding when the new
        shutdown gate is what produced zero pokes."""
        mon, calls, fake_run = self._monitor(flip_on_first_poke=False)
        mon.device_manager = SimpleNamespace(
            list_connected=lambda: [(MAC, NAME, "primary")])
        mon._gatt_lock = threading.Lock()
        mon._clean_state = False
        mon.gatt_triggered = False
        mon._process_exit_pending = True
        with patch("asha_manager.bluetooth.asha_monitor.subprocess.run",
                   side_effect=fake_run), \
                patch.object(mon, "event_bus"):
            mon._handle_state_change_gatt({"new_state": "STREAMING"})
        self.assertFalse(mon.gatt_triggered,
                         "a suppressed trigger must NOT burn the one-shot")
        self.assertTrue(mon.logger.find("re-armed"),
                        "the post-check re-arm must fire for the new "
                        "suppression reason, got: %r" % (mon.logger.records,))


# ---------------------------------------------------------------------
# Hazard 4: concurrent Application.shutdown callers
# ---------------------------------------------------------------------

class TestConcurrentShutdownElection(unittest.TestCase):
    def test_concurrent_callers_elect_exactly_one_owner(self):
        from test_application_runtime_settings import make
        from asha_manager.app import application as module

        _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 0}})
        # No Thread patch here: SHUTDOWN_WATCHDOG_TIMEOUT=0 disarms the
        # watchdog (application never constructs its thread), and patching
        # module.threading.Thread would Mock the GLOBAL threading module --
        # including this test's own real caller threads.
        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"):
            barrier = threading.Barrier(2)
            results = []

            def caller():
                barrier.wait(timeout=5.0)
                app.shutdown()
                results.append(1)

            threads = [threading.Thread(target=caller) for _ in range(2)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=10.0)
            self.assertEqual(len(results), 2, "both callers must return")
            app.services.shutdown.assert_called_once()
            objects["lock"].release.assert_called_once_with(remove_state=True)

    def test_repeated_shutdown_after_completion_is_a_noop(self):
        from test_application_runtime_settings import make
        from asha_manager.app import application as module

        _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 0}})
        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"):
            app.shutdown()
            app.shutdown()
            app.shutdown()
        app.services.shutdown.assert_called_once()
        objects["lock"].release.assert_called_once_with(remove_state=True)


if __name__ == "__main__":
    unittest.main()
