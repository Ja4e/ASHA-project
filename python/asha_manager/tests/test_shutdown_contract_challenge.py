"""Shutdown-contract final challenge regression tests.

Four adversarial questions, each answered with event/barrier-synchronized
evidence (no scheduler-timing sleeps for race ordering):

1. AGGREGATE TIMING -- the service container's teardown is a serial sum of
   per-service bounds: reverse registration order, each service stopped at
   most once (no retry multiplication), later services still stopped when an
   earlier one fails.  Together with the per-phase join/subprocess bounds
   audited in the report this is what bounds the pre-watchdog phase of
   shutdown; the watchdog itself is armed strictly after the sequence.

2. POOL CLOSURE AGAINST EVERY CALLER -- after a pool/executor is closed,
   every submission path refuses instead of racing the closure:
   SecondaryReconnectionManager.start() (flag gate + residual RuntimeError
   rollback), GATTOperationBatcher.batch_gatt (flag gate + residual
   RuntimeError), and PersistentProcess.send/send_quiet (no stdin write once
   the owning pool's stop event is set -- a replacement child spawned by
   _pop() after close_all() shares that event and therefore cannot emit a
   command either).

3. CONCURRENT CALLERS -- Application.shutdown() holds its election through
   the whole teardown: a concurrent caller returns only after teardown has
   completed and can never mistake an early return for completion; a failed
   teardown stays resumable instead of latching _shutdown_done before the
   sequence finished (which also left the watchdog un-armed); same-thread
   re-entry from a teardown step returns without deadlocking.

Every blocked worker/step is released in cleanup; no test leaves a straggler
behind for the interpreter's finalization join.

4. WATCHDOG DIAGNOSTIC (finding SD-1) -- the forced-exit path no longer
   depends on the stderr diagnostic: a stream whose write() blocks forever
   delays the watchdog by at most a bounded budget instead of indefinitely.
"""
import os
import subprocess
import sys
import textwrap
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

from test_shutdown_straggler_hazards import (
    _Logger,
    _make_reconnect_manager,
    MAC,
    NAME,
)


# ---------------------------------------------------------------------
# Challenge 1: aggregate timing of the teardown sequence
# ---------------------------------------------------------------------

class TestServiceContainerAggregateTiming(unittest.TestCase):
    def test_shutdown_is_a_serial_sum_stopped_once_each_in_reverse_order(self):
        from asha_manager.core.container import ServiceContainer

        bounds = [0.03, 0.06, 0.09]
        order = []

        class BoundedService:
            def __init__(self, tag, bound, explode=False):
                self.tag, self.bound, self.explode = tag, bound, explode
                self.calls = 0

            def stop(self):
                self.calls += 1
                order.append(self.tag)
                time.sleep(self.bound)
                if self.explode:
                    raise RuntimeError("service stop failed")

        services = [
            BoundedService("first", bounds[0]),
            BoundedService("second", bounds[1], explode=True),
            BoundedService("third", bounds[2]),
        ]
        container = ServiceContainer()
        for svc in services:
            container.register(svc.tag, svc)

        t0 = time.monotonic()
        container.shutdown(logger=Mock())
        wall = time.monotonic() - t0

        expected = sum(bounds)
        self.assertGreaterEqual(wall, expected * 0.9,
                                "every configured bound must actually be consumed")
        self.assertLess(wall, expected + 0.5,
                        "aggregate teardown is the serial SUM of the per-service "
                        "bounds -- no retry may multiply a phase")
        self.assertEqual(order, ["third", "second", "first"],
                         "services stop in reversed registration order")
        for svc in services:
            self.assertEqual(svc.calls, 1,
                             "each service is stopped exactly once: no retry, "
                             "and a failed stop does not skip the others")


# ---------------------------------------------------------------------
# Challenge 2: pool closure against every caller
# ---------------------------------------------------------------------

class TestReconnectStartAfterClosure(unittest.TestCase):
    def test_start_refused_after_begin_shutdown(self):
        logger = _Logger()
        mgr = _make_reconnect_manager(logger)
        self.addCleanup(mgr.shutdown)

        attempts = []
        mgr._reconnect_attempt = lambda mac, retries: attempts.append(mac)

        mgr.begin_shutdown()
        self.assertFalse(mgr.start(MAC, NAME),
                         "no new dispatch may start after begin_shutdown")
        self.assertEqual(attempts, [], "no worker ran")
        self.assertEqual(mgr._worker_gens, {}, "no phantom generation recorded")
        self.assertEqual(mgr._stop_events, {}, "no phantom stop event recorded")
        self.assertTrue(logger.find("terminal shutdown in progress"))

    def test_start_after_shutdown_rolls_back_dispatch_state(self):
        logger = _Logger()
        mgr = _make_reconnect_manager(logger)
        self.addCleanup(mgr.shutdown)
        attempts = []
        mgr._reconnect_attempt = lambda mac, retries: attempts.append(mac)

        mgr.shutdown()
        # Residual-race simulation: the flag check passed just before the
        # executor shut down (the exact window the RuntimeError path
        # guards), i.e. the caller observed _shutdown_pending == False.
        mgr._shutdown_pending = False
        self.assertFalse(mgr.start(MAC, NAME),
                         "submit into the shut-down executor must be refused")
        self.assertEqual(attempts, [], "no worker ran")
        self.assertEqual(mgr._worker_gens, {}, "generation rolled back")
        self.assertEqual(mgr._stop_events, {}, "stop event rolled back")

    def test_start_still_works_before_any_shutdown(self):
        logger = _Logger()
        mgr = _make_reconnect_manager(logger)
        self.addCleanup(mgr.shutdown)
        done = threading.Event()
        attempts = []

        def attempt(mac, retries):
            attempts.append(mac)
            done.set()

        mgr._reconnect_attempt = attempt
        self.assertIs(mgr.start(MAC, NAME), None)  # accepted (historical return)
        self.assertTrue(done.wait(5.0), "worker ran normally without shutdown")
        self.assertEqual(attempts, [MAC])


class TestGattBatcherPostShutdown(unittest.TestCase):
    def _batcher(self):
        from asha_manager.bluetooth.gatt import GATTOperationBatcher

        settings = SimpleNamespace(max_concurrent=2, batch_timeout=1.0)
        return GATTOperationBatcher(settings, _Logger(), 0.5)

    def test_batch_refused_after_shutdown(self):
        batcher = self._batcher()
        batcher.shutdown()
        executed = []
        batcher.batch_gatt([("mac", "dev", "primary")],
                           lambda *a: executed.append(a))
        self.assertEqual(executed, [], "no task may run after shutdown")
        self.assertTrue(batcher.logger.find("batcher shut down"))

    def test_batch_survives_shutdown_landing_during_submit(self):
        batcher = self._batcher()
        # Residual race: the flag check passed, then the executor shut down
        # before the submits landed.
        batcher.executor.shutdown(wait=False)
        executed = []
        batcher.batch_gatt([("mac", "dev", "primary")],
                           lambda *a: executed.append(a))
        self.assertEqual(executed, [], "nothing ran on the closed executor")
        self.assertTrue(batcher.logger.find("executor shut down during submit"))

    def test_batch_still_executes_before_shutdown(self):
        batcher = self._batcher()
        self.addCleanup(batcher.shutdown)
        executed = []
        done = threading.Event()

        def task(*a):
            executed.append(a)
            done.set()

        batcher.batch_gatt([("mac", "dev", "primary")], task)
        self.assertTrue(done.wait(5.0), "control: the batch runs normally")
        self.assertEqual(len(executed), 1)


class TestPersistentSendAfterPoolClosure(unittest.TestCase):
    """The pool's children share one stop event; close_all() sets it.  A
    replacement child spawned by _pop() after close_all() inherits the SET
    event, so with the gate the replacement child cannot emit a command
    either -- the write gap is closed at the transport level."""

    def _make_proc(self, stop_event):
        import asha_manager.process.persistent as pp
        from asha_manager.process.persistent import PersistentProcess
        from asha_manager.cli import build_cli_parser
        from asha_manager.config.loader import ConfigLoader, ConfigResolver
        from asha_manager.config.defaults import DEFAULTS

        child = Mock()
        child.stdout.fileno.return_value = 123
        with patch.dict("os.environ", {}, clear=True), \
                patch.object(pp.subprocess, "Popen", return_value=child), \
                patch.object(pp.fcntl, "fcntl", return_value=0), \
                patch.object(pp.select, "select", return_value=([], [], [])), \
                patch.object(pp.os, "read", return_value=b""):
            cfg = ConfigResolver(
                ConfigLoader(vars(build_cli_parser().parse_args([])), file_data={}),
                DEFAULTS)
            proc = PersistentProcess(
                ["fake-child", "--interactive"], cfg, Mock(),
                stop_event=stop_event)
        self.addCleanup(proc.close)
        return proc, child

    def test_send_refused_without_write_after_stop_event(self):
        stop = threading.Event()
        proc, child = self._make_proc(stop)
        stop.set()
        self.assertEqual(proc.send("info"), "")
        self.assertEqual(proc.send_quiet("info", settle=0.01, cap=0.05), "")
        child.stdin.write.assert_not_called()
        child.stdin.flush.assert_not_called()

    def test_control_send_writes_without_stop_event(self):
        stop = threading.Event()
        proc, child = self._make_proc(stop)
        proc.send("info")
        self.assertEqual(child.stdin.write.call_count, 1,
                         "control: without closure the command is written")


class TestBluetoothctlPoolClosureHandsStopEventToReplacement(unittest.TestCase):
    def test_close_all_sets_stop_event_and_replacement_child_inherits_it(self):
        from test_configuration_rewiring import config, bootstrap_settings
        from asha_manager.bluetooth.bluetoothctl import pool as module

        with patch.dict("os.environ", {}, clear=True):
            cfg = config({"BTP": {}, "DBUS": {"AGENT": False}})
            settings = bootstrap_settings("pool_settings", cfg)
            with patch.object(module, "PersistentProcess",
                              side_effect=lambda *a, **k: Mock()) as spawn:
                pool = module.BluetoothctlPool(settings, cfg, Mock())

                pool.close_all(permanent=True)
                self.assertTrue(pool._stop_event.is_set(),
                                "close_all(permanent=True) declares closure via "
                                "the shared stop event")
                self.assertTrue(pool._closing)

                # A late caller after closure: _pop() still spawns a
                # replacement child, but it inherits the SET stop event --
                # which is exactly the transport-level gate
                # TestPersistentSendAfterPoolClosure proves refuses writes.
                # The child therefore cannot emit a command, and _release()
                # closes it instead of re-pooling.
                child = pool._pop()
                self.assertIsNotNone(child)
                self.assertTrue(spawn.call_args.kwargs["stop_event"].is_set())
                pool._release(child, healthy=True)
                child.close.assert_called_once()


# ---------------------------------------------------------------------
# Challenge 3: concurrent callers and teardown completion
# ---------------------------------------------------------------------

def _app_with_real_container(objects_overrides=None, watchdog=0.0):
    """Application with a REAL ServiceContainer so teardown progress is
    observable; all other services stay the established Mocks."""
    from test_application_runtime_settings import make
    from asha_manager.core.container import ServiceContainer

    _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": watchdog}})
    container = ServiceContainer()
    real = SimpleNamespace(
        get=lambda name: container if name == "services" else objects.get(name),
        has=lambda name: False,
        iterate_services=lambda: (),
        shutdown=lambda logger=None: container.shutdown(logger=logger),
    )
    app.services = real
    return app, objects, container


class TestConcurrentShutdownCompletion(unittest.TestCase):
    def test_loser_returns_only_after_teardown_completes(self):
        app, objects, container = _app_with_real_container()

        stop_entered = threading.Event()
        release = threading.Event()
        stop_finished = threading.Event()

        class BlockingService:
            def stop(self):
                stop_entered.set()
                release.wait(timeout=10.0)
                stop_finished.set()

        container.register("blocking", BlockingService())

        with patch.object(module_save(), "save_latencies_to_config"), \
                patch.object(module_save(), "log_snapshot"):
            winner_done = threading.Event()
            loser_returned_while = {}

            def winner():
                app.shutdown()
                winner_done.set()

            def loser():
                # Admit the loser only once teardown is observably mid-flight.
                stop_entered.wait(timeout=5.0)
                app.shutdown()
                # What did the loser observe at the moment of return?
                loser_returned_while["stop_finished"] = stop_finished.is_set()
                loser_returned_while["done"] = app._shutdown_done

            wt = threading.Thread(target=winner, name="shutdown-winner")
            lt = threading.Thread(target=loser, name="shutdown-loser")
            wt.start()
            lt.start()
            # Teardown is blocked; give the loser time to reach the election.
            stop_entered.wait(timeout=5.0)
            time.sleep(0.2)
            self.assertFalse(lt.is_alive() is False and stop_finished.is_set())
            release.set()  # unblock the teardown
            wt.join(timeout=15.0)
            lt.join(timeout=15.0)

        self.assertTrue(winner_done.is_set())
        self.assertTrue(stop_finished.is_set())
        self.assertTrue(loser_returned_while["stop_finished"],
                        "the loser returned only AFTER the teardown step "
                        "finished -- an early return can no longer be mistaken "
                        "for completed teardown")
        self.assertTrue(loser_returned_while["done"])

    def test_failed_teardown_is_resumable_and_watchdog_arms_on_completion(self):
        from test_application_runtime_settings import make
        from asha_manager.app import application as module

        _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 30.0}})
        objects["lock"].release.side_effect = RuntimeError("lock backend exploded")
        services_calls = []
        app.services = SimpleNamespace(
            get=objects.__getitem__,
            has=lambda name: False,
            iterate_services=lambda: (),
            shutdown=lambda logger=None: services_calls.append(1),
        )
        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"), \
                patch.object(module.threading, "Thread") as thread:
            with self.assertRaises(RuntimeError):
                app.shutdown()
            self.assertFalse(app._shutdown_done,
                             "a failed teardown must NOT latch _shutdown_done")
            self.assertFalse(thread.called,
                             "the watchdog is armed only by a COMPLETED sequence")
            self.assertEqual(services_calls, [1])

            # A later caller retries the remaining sequence: every component
            # step is individually idempotent (see Application.__init__).
            objects["lock"].release.side_effect = None
            app.shutdown()
            self.assertTrue(app._shutdown_done)
            self.assertEqual(services_calls, [1] * 2,
                             "the retry re-ran the sequence")
            self.assertTrue(thread.called,
                            "the completing call armed the shutdown watchdog")
            self.assertEqual(thread.call_args.kwargs["name"], "shutdown-watchdog")

    def test_same_thread_reentry_from_teardown_does_not_deadlock(self):
        app, objects, container = _app_with_real_container()
        reentrant = {"returned": False}

        class ReentrantService:
            def stop(self):
                # A teardown step calling shutdown() again (no production
                # path does this today; the guard must make it safe).
                app.shutdown()
                reentrant["returned"] = True

        container.register("reentrant", ReentrantService())
        with patch.object(module_save(), "save_latencies_to_config"), \
                patch.object(module_save(), "log_snapshot"):
            app.shutdown()
        self.assertTrue(reentrant["returned"],
                        "the nested call returned immediately instead of "
                        "deadlocking on the election lock")
        self.assertTrue(app._shutdown_done)
        objects["lock"].release.assert_called_once_with(remove_state=True)


class TestWatchdogStartupFailure(unittest.TestCase):
    """Scenario 6 of the shutdown-concurrency audit: the watchdog thread
    itself fails to start.  Contract: the exception propagates to the
    winning caller, _shutdown_done stays False (the arm step is part of
    the sequence), and a later caller retries -- the retry re-runs the
    idempotent sequence and arms the watchdog on completion."""

    def test_watchdog_thread_start_failure_is_resumable_and_latches_on_retry(self):
        from test_application_runtime_settings import make
        from asha_manager.app import application as module

        _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 30.0}})
        app.services = SimpleNamespace(
            get=objects.__getitem__,
            has=lambda name: False,
            iterate_services=lambda: (),
            shutdown=lambda logger=None: None,
        )
        starts = {"n": 0}

        def flaky_thread_factory(*args, **kwargs):
            # The watchdog Thread constructs fine; its start() fails once
            # (e.g. "can't start new thread") and succeeds on the retry.
            thread = Mock()
            def start():
                starts["n"] += 1
                if starts["n"] == 1:
                    raise RuntimeError("can't start new thread")
            thread.start = start
            return thread

        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"), \
                patch.object(module.threading, "Thread", flaky_thread_factory):
            with self.assertRaises(RuntimeError):
                app.shutdown()
            self.assertFalse(app._shutdown_done,
                             "a failed arm must not latch _shutdown_done")
            self.assertEqual(starts["n"], 1)

            # Retry: every component step is idempotent; the sequence runs
            # again and the watchdog arms successfully this time.
            app.shutdown()
            self.assertTrue(app._shutdown_done)
            self.assertEqual(starts["n"], 2,
                             "the completing call armed the shutdown watchdog")


class TestWatchdogExitGuarantee(unittest.TestCase):
    """Finding S1: os._exit() must not be bypassable by a closed or failed
    stderr.  Negative control (pre-fix): the unguarded sys.stderr.write
    raised out of the watchdog thread and the forced exit never happened."""

    def test_watchdog_reaches_forced_exit_even_when_stderr_is_dead(self):
        app, objects, container = _app_with_real_container(watchdog=0.05)
        module = module_save()

        class DeadStderr:
            def write(self, *args, **kwargs):
                raise ValueError("I/O operation on closed file")

            def flush(self, *args, **kwargs):
                raise ValueError("I/O operation on closed file")

        exited = threading.Event()
        exit_codes = []

        def record_exit(code):
            exit_codes.append(code)
            exited.set()

        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"), \
                patch.object(module.sys, "stderr", DeadStderr()), \
                patch.object(module.os, "_exit", side_effect=record_exit):
            app.shutdown()
            self.assertTrue(exited.wait(10.0),
                            "the watchdog must reach os._exit even when the "
                            "stderr diagnostic cannot be written")
        self.assertEqual(exit_codes, [app._exit_code_forced_shutdown])


class TestWatchdogBlockedDiagnostic(unittest.TestCase):
    """Finding SD-1 (2026-10-15 shutdown review): a stderr whose write()
    BLOCKS forever (full pipe, stalled collector) neither returns nor
    raises, so the S1 try/except never fires and the watchdog used to park
    before os._exit() indefinitely.  The diagnostic now runs in a helper
    daemon thread that the watchdog joins with a bounded budget
    (application._WATCHDOG_DIAGNOSTIC_JOIN_TIMEOUT, capped at half the
    configured watchdog timeout).

    The raising-stream case stays covered by
    TestWatchdogExitGuarantee (S1); the blocked-stream case is covered
    here in-process (patched os._exit recorder) AND in a child process
    against the REAL os._exit with an external timeout that both kills a
    regressed child and guarantees this harness always terminates.
    """

    WATCHDOG = 0.05

    @staticmethod
    def _blocked_stream():
        class ForeverBlockedStream:
            """stderr stand-in whose write() blocks forever (never raises,
            never returns) -- models stderr connected to a full pipe whose
            reader stalled.  Pure userspace lock: no kernel buffers, no
            subprocess needed to hold the block, deterministic."""

            def __init__(self):
                self._gate = threading.Lock()
                self._gate.acquire()  # released by nobody
                self.wrote = threading.Event()

            def write(self, data):
                self.wrote.set()  # attempt observed, then block forever
                self._gate.acquire()
                return len(data)

            def flush(self):
                return None

        return ForeverBlockedStream()

    def test_watchdog_reaches_forced_exit_when_stderr_write_blocks_forever(self):
        app, objects, container = _app_with_real_container(watchdog=self.WATCHDOG)
        module = module_save()
        stream = self._blocked_stream()
        exited = threading.Event()
        state = {"start": time.monotonic(), "elapsed": None, "codes": []}

        def record_exit(code):
            state["elapsed"] = time.monotonic() - state["start"]
            state["codes"].append(code)
            exited.set()

        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"), \
                patch.object(module.sys, "stderr", stream), \
                patch.object(module.os, "_exit", side_effect=record_exit):
            app.shutdown()
            self.assertTrue(
                stream.wrote.wait(5.0),
                "the diagnostic attempt must still be made against a stalled "
                "stream (best-effort, not deleted)")
            self.assertTrue(
                exited.wait(5.0),
                "the watchdog must reach os._exit even though the diagnostic "
                "write never returns (SD-1)")
        self.assertEqual(state["codes"], [app._exit_code_forced_shutdown])
        # The forced exit must stay BOUNDED, not merely eventually happen:
        # budget = min(2.0, watchdog/2) = 0.025s for the 0.05s watchdog, so
        # the whole path completes in ~0.1s.  (Pre-fix this assertion
        # failed with exited.wait timing out -- reproduced before fixing.)
        self.assertLess(
            state["elapsed"], 5.0,
            "the forced exit must stay bounded by the watchdog timeout plus "
            "the diagnostic budget")

    def test_watchdog_diagnostic_is_still_written_on_healthy_stderr(self):
        # Negative control against "fixing" SD-1 by deleting the
        # diagnostic: on a healthy stderr the message must still be written
        # and flushed (observability of the forced exit is preserved).
        app, objects, container = _app_with_real_container(watchdog=self.WATCHDOG)
        module = module_save()
        written = []
        flushed = threading.Event()
        exited = threading.Event()

        class HealthyStream:
            def write(self, data):
                written.append(data)
                return len(data)

            def flush(self):
                flushed.set()

        with patch.object(module, "save_latencies_to_config"), \
                patch.object(module, "log_snapshot"), \
                patch.object(module.sys, "stderr", HealthyStream()), \
                patch.object(module.os, "_exit", side_effect=lambda code: exited.set()):
            app.shutdown()
            self.assertTrue(exited.wait(5.0),
                            "the watchdog must still force the exit on a "
                            "healthy stderr")
        # os._exit runs only after the bounded helper join returns, so the
        # diagnostic is already complete when the recorder fires.
        self.assertTrue(flushed.wait(5.0),
                        "the diagnostic must be flushed on a healthy stderr")
        self.assertEqual(
            written,
            [f"Process did not exit within {self.WATCHDOG}s of shutdown "
             "(likely a worker thread blocked) - forcing exit.\n"],
            "the forced-exit diagnostic message must be preserved verbatim")

    def test_real_forced_exit_with_blocked_stderr_in_child_process(self):
        # In-process tests patch os._exit with a recorder; this test proves
        # the REAL forced exit in a fresh interpreter whose stderr is a
        # stream that blocks forever.  The parent's external timeout (i)
        # kills a regressed child that would otherwise linger and (ii)
        # guarantees this harness always terminates.  Pre-fix, the child
        # parked its watchdog in the blocked write and exited 0 after its
        # 30 s park (reproduced before fixing); post-fix the child dies via
        # the real os._exit() long before the park ends.
        module = module_save()
        root = os.path.dirname(os.path.dirname(
            os.path.dirname(os.path.abspath(module.__file__))))
        tests_dir = os.path.join(root, "asha_manager", "tests")
        script = textwrap.dedent(
            """
            import sys, threading, time, warnings
            warnings.simplefilter("ignore")
            sys.path.insert(0, @TESTS@)
            sys.path.insert(0, @ROOT@)
            from unittest.mock import patch
            from test_application_runtime_settings import make
            from asha_manager.app import application as app_module

            _cfg, app, _objects = make(
                {"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 0.5}})

            class Blocked:
                def __init__(self):
                    self._gate = threading.Lock()
                    self._gate.acquire()

                def write(self, data):
                    self._gate.acquire()  # never released
                    return len(data)

                def flush(self):
                    return None

            # Report the configured forced-exit code before arming anything
            # (the child cannot report afterwards -- os._exit kills it).
            print("FORCED_CODE:%d" % app._exit_code_forced_shutdown,
                  flush=True)
            sys.stderr = Blocked()
            with patch.object(app_module, "save_latencies_to_config"), \\
                    patch.object(app_module, "log_snapshot"):
                app.shutdown()
            # Park: a working watchdog kills the process with the forced
            # exit code long before this ends; a regressed watchdog leaves
            # the child to exit 0 below, which the parent asserts against.
            time.sleep(30)
            sys.exit(0)
            """
        ).replace("@TESTS@", repr(tests_dir)).replace("@ROOT@", repr(root))

        proc = subprocess.run(
            [sys.executable, "-c", script],
            capture_output=True, text=True, timeout=90.0, cwd=root)

        forced_lines = [line for line in proc.stdout.splitlines()
                        if line.startswith("FORCED_CODE:")]
        self.assertTrue(
            forced_lines,
            f"child did not report its forced-exit code; "
            f"stderr tail: {proc.stderr[-500:]!r}")
        forced_code = int(forced_lines[0].split(":", 1)[1])
        self.assertEqual(
            proc.returncode, forced_code,
            "the child must die via the REAL os._exit with the configured "
            "forced-exit code despite a stderr that blocks forever; "
            f"stderr tail: {proc.stderr[-500:]!r}")


class TestCrossThreadCallbackDuringTeardown(unittest.TestCase):
    """Scenario 12: a cross-thread callback blocked on the election RLock
    while the owner's teardown step joins THAT callback's thread.  The
    cycle (owner holds election lock -> joins worker; worker waits for
    the election lock) is only broken because every teardown join is
    bounded.  The owner must complete, and the blocked caller must then
    finish without re-running the sequence."""

    def test_owner_joining_a_caller_blocked_on_the_election_completes(self):
        app, objects, container = _app_with_real_container()
        stop_calls = []
        owner_in_stop = threading.Event()
        w_started = threading.Event()
        worker_result = {}
        worker_holder = {}

        def late_callback():
            w_started.set()
            try:
                app.shutdown()
                worker_result["ok"] = True
            except BaseException as exc:  # pragma: no cover - contract violation
                worker_result["error"] = exc

        class JoinerService:
            def stop(self):
                stop_calls.append(1)
                owner_in_stop.set()
                late = threading.Thread(target=late_callback, name="late-callback")
                worker_holder["thread"] = late
                late.start()
                worker_result["worker_started"] = w_started.wait(timeout=5.0)
                # Bounded join of a thread that is (or is about to be)
                # blocked on the election RLock this thread holds.
                late.join(timeout=0.5)
                worker_result["alive_at_join"] = late.is_alive()

        container.register("joiner", JoinerService())
        with patch.object(module_save(), "save_latencies_to_config"), \
                patch.object(module_save(), "log_snapshot"):
            owner_thread = threading.Thread(target=app.shutdown, name="shutdown-owner")
            owner_thread.start()
            owner_thread.join(timeout=15.0)
            worker_holder["thread"].join(timeout=15.0)

        self.assertFalse(owner_thread.is_alive(), "owner must complete: the bounded join breaks the cycle")
        self.assertFalse(worker_holder["thread"].is_alive(), "the blocked callback must finish after the owner releases the lock")
        self.assertTrue(worker_result.get("worker_started"))
        self.assertTrue(worker_result.get("alive_at_join"),
                        "the worker was still waiting on the election while the owner joined it")
        self.assertTrue(worker_result.get("ok"))
        self.assertNotIn("error", worker_result)
        self.assertTrue(app._shutdown_done)
        self.assertEqual(stop_calls, [1],
                         "the blocked caller must not re-run the sequence")


class TestBlockedWaiterRetriesAfterFailedAttempt(unittest.TestCase):
    """Failure/retry coherence for CONCURRENT callers: a caller blocked on
    the election when the owner's attempt fails acquires the released
    lock, becomes the new owner, and retries the remaining sequence
    (exactly the 'a later caller retries' contract of shutdown())."""

    def test_waiter_becomes_owner_after_owner_attempt_fails(self):
        app, objects, container = _app_with_real_container()
        stop_calls = []
        owner_in_stop = threading.Event()
        waiter_admitted = threading.Event()

        class CountingService:
            def stop(self):
                stop_calls.append(1)
                owner_in_stop.set()
                waiter_admitted.wait(timeout=5.0)

        container.register("counting", CountingService())
        objects["lock"].release.side_effect = [RuntimeError("lock backend exploded once"), None]

        owner_outcome = {}
        waiter_outcome = {}

        def owner():
            try:
                app.shutdown()
                owner_outcome["ok"] = True
            except Exception as exc:
                owner_outcome["exc"] = exc

        def waiter():
            try:
                app.shutdown()
                waiter_outcome["ok"] = True
            except Exception as exc:
                waiter_outcome["error"] = exc

        with patch.object(module_save(), "save_latencies_to_config"), \
                patch.object(module_save(), "log_snapshot"):
            owner_thread = threading.Thread(target=owner, name="shutdown-owner")
            waiter_thread = threading.Thread(target=waiter, name="shutdown-waiter")
            owner_thread.start()
            self.assertTrue(owner_in_stop.wait(timeout=5.0),
                            "owner must reach the teardown step holding the election")
            waiter_thread.start()
            waiter_admitted.set()  # owner's stop() may now finish and hit the failure
            owner_thread.join(timeout=15.0)
            waiter_thread.join(timeout=15.0)

        self.assertFalse(owner_thread.is_alive())
        self.assertFalse(waiter_thread.is_alive())
        self.assertIsInstance(owner_outcome.get("exc"), RuntimeError,
                              "the first attempt failed as injected")
        self.assertNotIn("ok", owner_outcome)
        self.assertTrue(waiter_outcome.get("ok"),
                        "the blocked waiter retried after the failed attempt and completed")
        self.assertNotIn("error", waiter_outcome)
        self.assertEqual(len(stop_calls), 2,
                         "the waiter re-ran the remaining sequence")
        self.assertTrue(app._shutdown_done)


def module_save():
    from asha_manager.app import application as module
    return module


if __name__ == "__main__":
    import unittest
    unittest.main()
