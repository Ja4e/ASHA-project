"""Deterministic tests for ASHA.RESTART_SINK_ON_STREAMING_TRANSITION.

Feature contract (all synchronization is condition/event-based; no sleeps):

* Default disabled: a reported PAUSED -> STREAMING transition changes
  nothing -- no restart request, no new log lines.
* Enabled: the resume right after the FIRST PAUSED report of a sink
  process never triggers (startup grace); every later reported
  PAUSED -> STREAMING transition schedules exactly one restart of the
  managed sink through the existing lifecycle owner (AshaRestart ->
  AshaMonitor.restart() via the existing event-bus subscriber), never a
  direct kill/spawn from the reader thread.
* STREAMING -> PAUSED, STREAMING -> STREAMING, repeated PAUSED reports,
  unrelated output containing the word STREAMING, packet-loss counters
  and scanner rediscovery never trigger.
* Duplicate reports while a request is pending coalesce; a request can
  never launch a replacement after begin_shutdown(); stale output from a
  terminated process generation cannot affect the replacement's tracking.
* The old process is terminated and reaped before the replacement starts
  (the existing AshaMonitor.restart() + AshaProcessManager contract,
  pinned here with a recording fake), and the replacement is started by
  the SAME process manager with no override arguments (the configured
  executable/arguments/environment/working directory are derived by
  AshaProcessManager from its own captured settings, whose construction
  is owned by bootstrap and covered by the process-manager and
  configurability suites).
"""
import os
import subprocess
import threading
import time
import unittest
from types import SimpleNamespace

from asha_manager.core.events import AshaRestart

import test_gatt_trigger_session as fixture
from test_configuration_rewiring import bootstrap_settings, config

PID = 4242


def _session(monitor, pid=PID):
    """Initialize the per-generation tracker exactly as _read_output does."""
    monitor._sink_restart_state = {
        "pid": pid,
        "first_paused_seen": False,
        "startup_consumed": False,
        "last": None,
    }
    monitor._sink_restart_pending = False


def _evt(state):
    return {"type": "state_change", "new_state": state}


class _PublishRecorder:
    """Event-bus stand-in: records publications, optionally dispatches
    AshaRestart to a handler on its own thread (the production subscriber
    runs monitor.restart() off the reader thread)."""

    def __init__(self, restart_handler=None):
        self.events = []
        self.lock = threading.Lock()
        self.restart_handler = restart_handler
        self.errors = []
        self.threads = []

    def publish(self, event):
        with self.lock:
            self.events.append(event)
        if isinstance(event, AshaRestart) and self.restart_handler:
            def run():
                try:
                    self.restart_handler(event)
                except Exception as exc:  # surfaced by the assertions
                    self.errors.append(exc)
            t = threading.Thread(target=run,
                                 name="asha-restart-dispatch")
            with self.lock:
                self.threads.append(t)
            t.start()

    def join_dispatch(self, timeout=10.0):
        """Wait for every dispatched restart to finish (teardown barrier)."""
        with self.lock:
            threads = list(self.threads)
        for t in threads:
            t.join(timeout=timeout)

    def restarts(self):
        with self.lock:
            return [e for e in self.events if isinstance(e, AshaRestart)]


class _RecordingProcessManager:
    """Fake AshaProcessManager: records terminate/start order.  start()
    refuses to run before terminate() completed (the reap-before-spawn
    contract) and with any override arguments (the replacement must come
    from the same manager's own captured configuration)."""

    def __init__(self, replacement_handle=None, start_result="ok"):
        self.calls = []
        self.terminated = threading.Event()
        self.lock = threading.Lock()
        self._replacement_handle = replacement_handle
        self._start_result = start_result

    def terminate(self, pid, proc, master_fd, is_pty, wake_write_fd=None):
        with self.lock:
            self.calls.append(("terminate", pid))
        # The real manager closes the session fds in terminate()'s finally
        # (close_session_fds); emulate that so a terminated generation's fd
        # cannot be selected on after termination.
        if isinstance(master_fd, int):
            try:
                os.close(master_fd)
            except OSError:
                pass
        self.terminated.set()

    def start(self, *args, **kwargs):
        if not self.terminated.wait(timeout=5.0):
            with self.lock:
                self.calls.append(("VIOLATION: start before terminate",))
            return None
        if args or kwargs:
            with self.lock:
                self.calls.append(("VIOLATION: start called with overrides",
                                   args, kwargs))
            return None
        with self.lock:
            self.calls.append(("start",))
        if self._start_result == "ok":
            return self._replacement_handle
        return None  # replacement startup failure


class SinkRestartUnitTests(unittest.TestCase):
    """Handler-level decisions, driven exactly as the reader dispatches."""

    def _monitor(self, enabled=True):
        monitor, logger = fixture._make_monitor()
        monitor._restart_sink_on_streaming = bool(enabled)
        # The min-pause gate defaults to 30.0 (the registered default); the
        # unit harness pins 0.0 so every case below keeps the historical
        # any-transition semantics.  The gate itself has dedicated tests.
        monitor._restart_sink_min_pause = 0.0
        monitor.event_bus = _PublishRecorder()
        _session(monitor)
        return monitor, logger

    def test_default_disabled_is_silent_and_never_requests(self):
        monitor, logger = self._monitor(enabled=False)
        for state in ("PAUSED", "STREAMING", "PAUSED", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertEqual([r for r in logger.records if "SINK-RESTART" in r[1]],
                         [], "disabled feature must not log anything")

    def test_first_paused_and_startup_resume_are_ignored(self):
        monitor, logger = self._monitor()
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertTrue(logger.find(
            "[SINK-RESTART] new=STREAMING ignored: startup resume"))
        self.assertTrue(monitor._sink_restart_state["first_paused_seen"])
        self.assertTrue(monitor._sink_restart_state["startup_consumed"])

    def test_later_qualifying_transition_triggers_exactly_once(self):
        monitor, logger = self._monitor()
        for state in ("PAUSED", "STREAMING", "STREAMING", "PAUSED"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(len(monitor.event_bus.restarts()), 1)
        self.assertTrue(monitor._sink_restart_pending)
        self.assertTrue(logger.find(
            "[SINK-RESTART] PAUSED -> STREAMING reported by sink"))

    def test_streaming_to_paused_never_triggers(self):
        monitor, _ = self._monitor()
        for state in ("PAUSED", "STREAMING", "PAUSED"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])

    def test_streaming_to_streaming_never_triggers(self):
        monitor, _ = self._monitor()
        for state in ("PAUSED", "STREAMING", "STREAMING", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])

    def test_repeated_paused_reports_are_one_observation(self):
        monitor, _ = self._monitor()
        # The first PAUSED (repeated) arms the grace exactly once; its
        # resume is consumed; a later full cycle triggers once.
        for state in ("PAUSED", "PAUSED", "PAUSED", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(len(monitor.event_bus.restarts()), 1)

    def test_unrelated_streaming_words_produce_no_state_events(self):
        monitor, _ = self._monitor()
        lines = [
            b"Ring Occupancy: 2 High: 4 Ring Dropped: 1 Total: 1 "
            b"Adapter Dropped: 1 Total: 4 Silence: 0 Total: 22 Rssi: 0, 0\n",
            b"INFO: left AshaStatus: 0\n",
            b"scanner discovered known device: already STREAMING\n",
        ]
        for line in lines:
            events = [e for e in monitor.parser.feed(line)
                      if e["type"] == "state_change" and
                      e.get("new_state") == "STREAMING"]
            self.assertEqual(events, [], line)
            monitor._handle_state_change_sink_restart(
                {"type": "state_change", "new_state": "NONE"}, PID)
        self.assertEqual(monitor.event_bus.restarts(), [])

    def test_duplicate_transition_coalesces_into_one_request(self):
        monitor, logger = self._monitor()
        # Startup grace, then a qualifying transition (request pending):
        for state in ("PAUSED", "STREAMING", "PAUSED", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(len(monitor.event_bus.restarts()), 1)
        # A further PAUSED -> STREAMING reported while the request is still
        # pending coalesces into the running restart instead of piling up:
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(len(monitor.event_bus.restarts()), 1)
        self.assertTrue(logger.find("[SINK-RESTART] new=STREAMING coalesced"))

    def test_restart_in_progress_is_ignored(self):
        monitor, logger = self._monitor()
        for state in ("PAUSED", "STREAMING", "PAUSED"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        monitor._restarting = True
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertTrue(logger.find("ignored: restart already in progress"))
        monitor._restarting = False

    def test_shutdown_begun_is_suppressed(self):
        monitor, logger = self._monitor()
        for state in ("PAUSED", "STREAMING", "PAUSED"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        monitor._process_exit_pending = True
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertTrue(logger.find("suppressed: application shutdown"))

    def test_restart_refuses_after_begin_shutdown(self):
        monitor, logger = self._monitor()
        monitor._process_exit_pending = True
        monitor._sink_restart_pending = True
        monitor.restart()
        self.assertFalse(monitor._restarting)
        self.assertTrue(logger.find("ASHA_RESTART_SUPPRESSED"))

    def test_restart_consumes_pending_request(self):
        monitor, _ = self._monitor()
        monitor._sink_restart_pending = True
        monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [], primary_count=lambda: 0,
            clear_all=lambda: None)
        monitor.restart()  # no handle: completes without a replacement
        self.assertFalse(monitor._sink_restart_pending)

    def test_stale_generation_output_is_ignored(self):
        monitor, logger = self._monitor()
        _session(monitor, pid=111)
        # Reports arriving under a different (terminated) generation pid:
        for state in ("PAUSED", "STREAMING", "PAUSED", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), pid=222)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertTrue(logger.find("stale state report"))
        # The replacement's tracking state was not touched.
        self.assertEqual(monitor._sink_restart_state["last"], None)

    def test_sink_not_running_is_suppressed_without_consuming(self):
        monitor, logger = self._monitor()
        monitor._asha_is_running = lambda: False
        for state in ("PAUSED", "STREAMING", "PAUSED", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertFalse(monitor._sink_restart_pending)
        self.assertTrue(logger.find("suppressed: ASHA subprocess not running"))


def _patch_env(key, value):
    import unittest.mock
    return unittest.mock.patch.dict("os.environ", {key: value})


class SinkRestartMinPauseTests(unittest.TestCase):
    """ASHA.RESTART_SINK_MIN_PAUSE_SECONDS: a reported PAUSED -> STREAMING
    transition only schedules the restart when the pause held at least this
    long.  Short pauses are stream flapping and never restart the sink."""

    def _monitor(self, min_pause):
        monitor, logger = fixture._make_monitor()
        monitor._restart_sink_on_streaming = True
        monitor._restart_sink_min_pause = float(min_pause)
        monitor.event_bus = _PublishRecorder()
        _session(monitor)
        return monitor, logger

    def _qualify(self, monitor):
        # Startup grace consumed, then the pause under test begins.
        for state in ("PAUSED", "STREAMING"):
            monitor._handle_state_change_sink_restart(_evt(state), PID)
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)

    def test_short_pause_is_ignored_and_the_next_long_pause_triggers(self):
        monitor, logger = self._monitor(30.0)
        self._qualify(monitor)
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertTrue(logger.find(
            "[SINK-RESTART] new=STREAMING ignored: pause lasted"))
        self.assertTrue(logger.find(
            "ASHA.RESTART_SINK_MIN_PAUSE_SECONDS"))
        self.assertFalse(monitor._sink_restart_pending)
        # A pause that held the minimum (timestamp back-dated deterministically)
        # triggers exactly once.
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)
        monitor._sink_restart_state["paused_at"] = \
            time.monotonic() - 45.0
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(len(monitor.event_bus.restarts()), 1)
        self.assertTrue(monitor._sink_restart_pending)

    def test_pause_holding_the_minimum_triggers(self):
        monitor, logger = self._monitor(30.0)
        self._qualify(monitor)
        monitor._sink_restart_state["paused_at"] = time.monotonic() - 30.0
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(len(monitor.event_bus.restarts()), 1)
        self.assertTrue(logger.find(
            "[SINK-RESTART] PAUSED -> STREAMING reported by sink"))

    def test_repeated_paused_reports_do_not_reset_the_pause_clock(self):
        monitor, _ = self._monitor(0.3)
        self._qualify(monitor)
        time.sleep(0.15)                      # 0.15s into the pause
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)
        time.sleep(0.2)                       # 0.35s since the FIRST report
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        # The clock started at the FIRST PAUSED report: 0.35s >= 0.3s.  A
        # clock reset by the duplicate report would measure only 0.2s.
        self.assertEqual(len(monitor.event_bus.restarts()), 1)

    def test_startup_resume_stays_exempt_from_the_gate(self):
        monitor, logger = self._monitor(30.0)
        # The raw startup sequence (first PAUSED -> immediate resume) is
        # consumed as the startup transition regardless of the minimum.
        monitor._handle_state_change_sink_restart(_evt("PAUSED"), PID)
        monitor._handle_state_change_sink_restart(_evt("STREAMING"), PID)
        self.assertEqual(monitor.event_bus.restarts(), [])
        self.assertTrue(logger.find(
            "[SINK-RESTART] new=STREAMING ignored: startup resume"))
        self.assertFalse(logger.find("pause lasted"))


class SinkRestartConfigRouteTests(unittest.TestCase):
    """Configuration routes: registry default, file, ENV and CLI."""

    def test_registry_default_is_false(self):
        from asha_manager.config.catalog import configuration_options
        opt = {o.key: o for o in configuration_options()}[
            "ASHA.RESTART_SINK_ON_STREAMING_TRANSITION"]
        self.assertIs(opt.default, False)
        self.assertEqual(opt.cli_flag,
                         "--asha-restart-sink-on-streaming-transition")
        self.assertEqual(opt.env_name,
                         "ASHA_ASHA_RESTART_SINK_ON_STREAMING_TRANSITION")

    def test_bootstrap_carrier_default_is_false(self):
        settings = bootstrap_settings("asha_monitor_settings", config())
        self.assertIs(settings.restart_sink_on_streaming_transition, False)

    def test_config_file_route(self):
        cfg = config({"ASHA": {"RESTART_SINK_ON_STREAMING_TRANSITION": True}})
        settings = bootstrap_settings("asha_monitor_settings", cfg)
        self.assertIs(settings.restart_sink_on_streaming_transition, True)

    def test_environment_route(self):
        with _patch_env("ASHA_ASHA_RESTART_SINK_ON_STREAMING_TRANSITION",
                        "true"):
            cfg = config()
            self.assertIs(
                cfg.get("ASHA.RESTART_SINK_ON_STREAMING_TRANSITION", bool,
                        None),
                True)
            settings = bootstrap_settings("asha_monitor_settings", cfg)
        self.assertIs(settings.restart_sink_on_streaming_transition, True)

    def test_cli_route(self):
        from asha_manager.cli import build_cli_parser
        parser = build_cli_parser()
        args = parser.parse_args(
            ["--asha-restart-sink-on-streaming-transition"])
        self.assertIs(getattr(args, "asha_restart_sink_on_streaming_transition"),
                      True)
        args = parser.parse_args(
            ["--no-asha-restart-sink-on-streaming-transition"])
        self.assertIs(getattr(args, "asha_restart_sink_on_streaming_transition"),
                      False)
        cfg = config(argv=["--asha-restart-sink-on-streaming-transition"])
        settings = bootstrap_settings("asha_monitor_settings", cfg)
        self.assertIs(settings.restart_sink_on_streaming_transition, True)

    def test_invalid_type_is_rejected_at_capture(self):
        # The flag is a validated AshaRecoveryEventSettings member: a
        # non-boolean carrier value must fail monitor construction (the
        # shared parametrized profile tests cover the full matrix; this
        # pins the monitor path for this feature).
        from unittest.mock import patch
        bad = fixture._monitor_settings()
        object.__setattr__(bad, "restart_sink_on_streaming_transition", "yes")
        with patch.object(fixture, "_monitor_settings", return_value=bad):
            with self.assertRaises(ValueError):
                fixture._make_monitor()

    def test_min_pause_registry_default_is_30(self):
        from asha_manager.config.catalog import configuration_options
        opt = {o.key: o for o in configuration_options()}[
            "ASHA.RESTART_SINK_MIN_PAUSE_SECONDS"]
        self.assertEqual(opt.default, 30.0)
        self.assertEqual(opt.cli_flag,
                         "--asha-restart-sink-min-pause-seconds")
        self.assertEqual(opt.env_name,
                         "ASHA_ASHA_RESTART_SINK_MIN_PAUSE_SECONDS")

    def test_min_pause_bootstrap_carrier_default(self):
        settings = bootstrap_settings("asha_monitor_settings", config())
        self.assertEqual(settings.restart_sink_min_pause_seconds, 30.0)

    def test_min_pause_config_file_route(self):
        cfg = config({"ASHA": {"RESTART_SINK_MIN_PAUSE_SECONDS": 12.0}})
        settings = bootstrap_settings("asha_monitor_settings", cfg)
        self.assertEqual(settings.restart_sink_min_pause_seconds, 12.0)

    def test_min_pause_environment_route(self):
        with _patch_env("ASHA_ASHA_RESTART_SINK_MIN_PAUSE_SECONDS", "12.0"):
            cfg = config()
            self.assertEqual(
                cfg.get("ASHA.RESTART_SINK_MIN_PAUSE_SECONDS", float, None),
                12.0)
            settings = bootstrap_settings("asha_monitor_settings", cfg)
        self.assertEqual(settings.restart_sink_min_pause_seconds, 12.0)

    def test_min_pause_cli_route(self):
        from asha_manager.cli import build_cli_parser
        parser = build_cli_parser()
        args = parser.parse_args(
            ["--asha-restart-sink-min-pause-seconds", "45"])
        # The parser stores the raw tier value; the settings profile
        # validates/floats it (same contract as WORKER_JOIN_TIMEOUT).
        self.assertEqual(
            float(getattr(args, "asha_restart_sink_min_pause_seconds")), 45.0)
        cfg = config(argv=["--asha-restart-sink-min-pause-seconds", "45"])
        settings = bootstrap_settings("asha_monitor_settings", cfg)
        self.assertEqual(settings.restart_sink_min_pause_seconds, 45.0)

    def test_min_pause_invalid_type_is_rejected_at_capture(self):
        from unittest.mock import patch
        bad = fixture._monitor_settings()
        object.__setattr__(bad, "restart_sink_min_pause_seconds", "soon")
        with patch.object(fixture, "_monitor_settings", return_value=bad):
            with self.assertRaises(ValueError):
                fixture._make_monitor()


class SinkRestartIntegrationTests(unittest.TestCase):
    """Real reader thread + real parser + recording process manager."""

    def setUp(self):
        self.r_fd, self.w_fd = os.pipe()
        self.r2_fd, self.w2_fd = os.pipe()
        self.live_pid = os.getpid()  # always alive for the os.kill probe
        self.replacement_handle = (self.live_pid, SimpleNamespace(),
                                   self.r2_fd, False)
        self.manager = _RecordingProcessManager(
            replacement_handle=self.replacement_handle)
        self.monitor, self.logger = fixture._make_monitor()
        self.monitor._restart_sink_on_streaming = True
        self.monitor._restart_sink_min_pause = 0.0
        self.publish = _PublishRecorder(
            restart_handler=lambda e: self.monitor.restart())
        self.monitor.event_bus = self.publish
        self.runtime = SimpleNamespace(
            asha_started=False, asha_handle=None,
            asha_lock=threading.RLock(), get_latencies=lambda: (30, 30))
        self.monitor.runtime = self.runtime
        self.monitor._context = SimpleNamespace(
            runtime=self.runtime, event_bus=self.publish, mode_override=None)
        self.monitor._asha_is_running = lambda: True
        self.monitor._asha_proc = self.manager
        # restart() consults the device registry before respawning:
        self.monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [], primary_count=lambda: 1,
            clear_all=lambda: None)
        self.runtime.asha_handle = (self.live_pid, SimpleNamespace(),
                                    self.r_fd, False)

    def tearDown(self):
        # Freeze the lifecycle first: any lingering restart-dispatch thread
        # must not spawn further readers while this test is tearing down.
        self.monitor.begin_shutdown()
        # Wait for every dispatched restart() to fully complete BEFORE
        # stopping readers/closing fds, so no reader can be spawned after
        # (or select on) the descriptors this test closes.
        self.publish.join_dispatch()
        for _ in range(5):
            self.monitor._reader_stop.set()
            if self.monitor._wake_w is not None:
                try:
                    os.write(self.monitor._wake_w, b"\x00")
                except OSError:
                    pass
            t = self.monitor._reader_thread
            if t is None:
                break
            if t is not threading.current_thread():
                t.join(timeout=5.0)
            if self.monitor._reader_thread is t:
                break
        for fd in (self.w_fd, self.r_fd, self.w2_fd, self.r2_fd):
            try:
                os.close(fd)
            except OSError:
                pass
        if self.monitor._wake_r is not None:
            self.monitor._close_wake_pipe()

    def _start_reader(self):
        self.monitor.start()
        self.assertIsNotNone(self.monitor._reader_thread)
        # The reader resets the per-generation tracker before its read loop:
        self.assertTrue(self._wait_for(
            lambda: self.monitor._sink_restart_state is not None),
            "reader session did not initialize the generation tracker")
        return self.monitor._sink_restart_state

    def _write(self, fd, lines):
        os.write(fd, lines.encode())

    def _wait_for(self, predicate, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return True
            time.sleep(0.01)
        return False

    def _wait_for_generation(self, state_obj):
        """Wait until the reader session replaced the tracker object
        (a new reader session == a new process generation)."""
        return self._wait_for(
            lambda: self.monitor._sink_restart_state is not None and
            self.monitor._sink_restart_state is not state_obj)

    def test_full_lifecycle_reap_then_replace_then_loop_guard(self):
        # Generation 1: startup sequence must not trigger...
        state1 = self._start_reader()
        self._write(self.w_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: state1["last"] == "STREAMING" and
            state1["startup_consumed"]),
            "generation-1 startup sequence was not consumed")
        self.assertEqual(self.manager.calls, [])
        # External stop, then the qualifying resume:
        self._write(self.w_fd,
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: len(self.manager.calls) >= 2),
            "terminate+start did not happen")
        self.assertEqual(self.manager.calls[:2],
                         [("terminate", self.live_pid), ("start",)],
                         "old process must be terminated (and reaped) before "
                         "the replacement starts")
        self.assertEqual(len(self.publish.restarts()), 1)
        self.assertTrue(self.logger.find(
            "[SINK-RESTART] PAUSED -> STREAMING reported by sink"))
        self.assertTrue(self.manager.terminated.is_set())
        # restart() installed the replacement handle and started a new reader.
        self.assertIs(self.runtime.asha_handle[2], self.r2_fd)
        # The replacement reader registers itself asynchronously: wait for it
        # instead of sampling the attribute once (it is briefly None between
        # the old reader deregistering and the new one registering).
        self.assertTrue(self._wait_for(lambda: self.monitor._reader_thread is not None),
                        "replacement reader never registered")
        # Generation 2 (replacement): wait for its fresh tracker, then its
        # full startup sequence must NOT trigger another restart.
        self.assertTrue(self._wait_for_generation(state1))
        state2 = self.monitor._sink_restart_state
        self._write(self.w2_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: state2["last"] == "STREAMING"),
            "generation-2 startup sequence was not consumed")
        self.assertEqual(len(self.manager.calls), 2,
                         "replacement startup must not cause a restart loop")
        self.assertEqual(len(self.publish.restarts()), 1)
        # A later genuine stall->resume on the replacement still recovers.
        self._write(self.w2_fd,
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(lambda: len(self.manager.calls) >= 4))
        self.assertEqual(self.manager.calls[2:4],
                         [("terminate", self.live_pid), ("start",)])
        self.assertEqual(len(self.publish.restarts()), 2)
        self.assertEqual(self.publish.errors, [])

    def test_reader_exit_on_requested_stop_never_touches_session_state(self):
        """Lifecycle-ownership race contract: a reader that exits because
        _reader_stop was set by a lifecycle owner must leave
        runtime.asha_handle/asha_started untouched -- the owner
        (stop()/restart()) reads, terminates and clears the session
        itself.

        Pre-fix, the reader's exit-path cleanup cleared the session
        whenever it was still registered at exit (restart() clears the
        reader's registration only AFTER joining it, so the reader is
        always still registered on a restart-requested exit).  A clear
        landing between restart()'s handle read and its replacement
        start made restart() log ASHA_RESTART_NO_SESSION, skip
        terminate and spawn a spurious replacement with the old sink
        still alive (orphaned audio transport); a clear landing after
        the replacement start nulled the replacement's own handle.
        Scheduling-sensitive under load (intermittent 5s-wait timeouts
        in this file on CPython 3.14, rarely on 3.12).
        """
        self._start_reader()
        handle = self.runtime.asha_handle
        self.runtime.asha_started = True
        # Request the stop exactly the way restart() does: stop flag
        # FIRST, then the wake write so a reader blocked in select()
        # returns immediately.  The owner's handle read/terminate/clear
        # would follow under asha_lock (here: the assertions below take
        # its place, so the reader must leave the session state alone).
        # Capture the thread BEFORE waking it: once woken, the reader may exit
        # and deregister itself (_reader_thread -> None) before this thread
        # gets to read the attribute, which made this test flaky under load.
        t = self.monitor._reader_thread
        self.monitor._reader_stop.set()
        os.write(self.monitor._wake_w, b"\x00")
        t.join(timeout=5.0)
        self.assertFalse(t.is_alive(),
                         "reader did not exit on a requested stop")
        self.assertIs(self.runtime.asha_handle, handle,
                      "reader exit on a REQUESTED stop must not clear the "
                      "session handle -- stop()/restart() own that state")
        self.assertTrue(self.runtime.asha_started,
                        "reader exit on a REQUESTED stop must not clear "
                        "asha_started -- stop()/restart() own that state")

    def test_replacement_startup_failure_is_contained(self):
        self.manager._start_result = "fail"
        self._start_reader()
        self._write(self.w_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n"
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: any(c[0] == "start" for c in self.manager.calls)),
            "replacement start did not happen")
        self.assertTrue(self._wait_for(
            lambda: self.runtime.asha_started is False and
            self.monitor._reader_thread is None))
        self.assertEqual(self.publish.errors, [],
                         "startup failure must not escape the dispatch")
        self.assertEqual(self.manager.calls,
                         [("terminate", self.live_pid), ("start",)])
        self.assertFalse(self.runtime.asha_started)
        self.assertIsNone(self.runtime.asha_handle)

    def test_disabled_feature_leaves_lifecycle_untouched(self):
        self.monitor._restart_sink_on_streaming = False
        self._start_reader()
        # The trailing stats line is the consumption barrier: the reader
        # publishes AshaStats regardless of this feature, so seeing it proves
        # every preceding line was parsed with the feature disabled.
        self._write(self.w_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n"
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n"
                    "Ring Occupancy: 2 High: 4 Ring Dropped: 1 Total: 1 "
                    "Adapter Dropped: 1 Total: 4 Silence: 0 Total: 22 "
                    "Rssi: 0, 0\n")
        from asha_manager.core.events import AshaStats
        self.assertTrue(self._wait_for(
            lambda: any(isinstance(e, AshaStats) for e in
                        self.publish.events)),
            "reader did not consume the written lines")
        self.assertEqual(self.manager.calls, [])
        self.assertEqual(self.publish.restarts(), [])


class _SyncPublishRecorder(_PublishRecorder):
    """Event-bus-faithful recorder.

    The real EventBus (core/event_bus.py) invokes subscribers SYNCHRONOUSLY
    on the publisher's thread -- exactly the topology of the real-hardware
    22:33 incident, where the reader's AshaRestart publish ran the FULL
    restart() ON the reader thread.  This recorder reproduces that topology;
    the plain _PublishRecorder above models the (wrong) off-thread assumption
    the original feature tests were built on.
    """

    def publish(self, event):
        with self.lock:
            self.events.append(event)
        if isinstance(event, AshaRestart) and self.restart_handler:
            try:
                self.restart_handler(event)
            except Exception as exc:  # surfaced by the assertions
                self.errors.append(exc)


class _RecordingStreamControl:
    """Engine stand-in recording the reader-session hooks it receives."""

    def __init__(self):
        self.events = []
        self.lock = threading.Lock()

    def on_reader_session_started(self):
        with self.lock:
            self.events.append('session-started')

    def on_stream_state(self, state):
        with self.lock:
            self.events.append(('state', state))

    def on_reader_session_stopped(self):
        with self.lock:
            self.events.append('session-stopped')

    def session_starts(self):
        with self.lock:
            return self.events.count('session-started')

    def stopped_count(self):
        with self.lock:
            return self.events.count('session-stopped')


class _SyncKillProcessManager(_RecordingProcessManager):
    """Recording manager whose terminate() also kills a REAL child.

    Mirrors the real AshaProcessManager.terminate contract (signal, wait for
    death, close session fds) closely enough that the terminated generation's
    pid is genuinely dead when restart() returns -- which is what arms the
    false-death hazard in the old reader's liveness probe.
    """

    def terminate(self, pid, proc, master_fd, is_pty, wake_write_fd=None):
        if getattr(proc, 'pid', None) == pid:
            try:
                proc.kill()
                proc.wait(timeout=5.0)
            except Exception:
                pass
        super().terminate(pid, proc, master_fd, is_pty, wake_write_fd)


class SinkRestartSyncDispatchTests(unittest.TestCase):
    """The event bus runs subscribers on the PUBLISHER's thread.

    Real-hardware 22:33 incident regression: the reader thread published
    AshaRestart, the subscriber (BluetoothManager's
    ``lambda e: self.asha_monitor.restart()``) therefore ran the FULL
    restart() ON the reader thread, and when that returned the OLD reader
    resumed its loop -- its generation terminated, _reader_stop cleared again
    by the replacement's start() -- probed the dead pid, classified the
    deliberate termination as an unexpected death and published AshaDied,
    which took the whole application down ("Reconnect is disabled -
    exiting.").  These tests pin the corrected contract:

    * a superseded reader session exits QUIETLY (no AshaDied, no follow-up
      AshaRestart, no "died unexpectedly" log);
    * the old process is still terminated and reaped before the replacement
      starts (unchanged reap-before-spawn contract);
    * the superseded reader's exit does not discard the replacement's
      stream-control engine session.
    """

    def setUp(self):
        self.r_fd, self.w_fd = os.pipe()
        self.r2_fd, self.w2_fd = os.pipe()
        # A REAL child process: its pid is genuinely alive for the reader's
        # liveness probe until the fake terminate kills it, reproducing the
        # production ProcessLookupError path exactly.
        self.child = subprocess.Popen(
            ['sleep', '120'], stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL)
        self.replacement_handle = (os.getpid(), SimpleNamespace(),
                                   self.r2_fd, False)
        self.manager = _SyncKillProcessManager(
            replacement_handle=self.replacement_handle)
        self.monitor, self.logger = fixture._make_monitor()
        self.monitor._restart_sink_on_streaming = True
        self.monitor._restart_sink_min_pause = 0.0
        self.monitor._restart_on_critical = True  # production default
        self.engine_events = _RecordingStreamControl()
        self.monitor.set_stream_control(self.engine_events)
        self.publish = _SyncPublishRecorder(
            restart_handler=lambda e: self.monitor.restart())
        self.monitor.event_bus = self.publish
        self.runtime = SimpleNamespace(
            asha_started=False, asha_handle=None,
            asha_lock=threading.RLock(), get_latencies=lambda: (30, 30))
        self.monitor.runtime = self.runtime
        self.monitor._context = SimpleNamespace(
            runtime=self.runtime, event_bus=self.publish, mode_override=None)
        self.monitor._asha_is_running = lambda: True
        self.monitor._asha_proc = self.manager
        self.monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [], primary_count=lambda: 1,
            clear_all=lambda: None)
        self.runtime.asha_handle = (self.child.pid, self.child,
                                    self.r_fd, False)
        self.old_reader = None

    def tearDown(self):
        self.monitor.begin_shutdown()
        for _ in range(5):
            self.monitor._reader_stop.set()
            if self.monitor._wake_w is not None:
                try:
                    os.write(self.monitor._wake_w, b"\x00")
                except OSError:
                    pass
            t = self.monitor._reader_thread
            if t is None:
                break
            if t is not threading.current_thread():
                t.join(timeout=5.0)
            if self.monitor._reader_thread is t:
                break
        for proc in (getattr(self, 'child', None),):
            if proc is not None and proc.poll() is None:
                proc.kill()
                try:
                    proc.wait(timeout=5.0)
                except Exception:
                    pass
        for fd in (self.w_fd, self.r_fd, self.w2_fd, self.r2_fd):
            try:
                os.close(fd)
            except OSError:
                pass
        if self.monitor._wake_r is not None:
            self.monitor._close_wake_pipe()

    def _start_reader(self):
        self.monitor.start()
        self.assertIsNotNone(self.monitor._reader_thread)
        self.old_reader = self.monitor._reader_thread
        self.assertTrue(self._wait_for(
            lambda: self.monitor._sink_restart_state is not None),
            "reader session did not initialize the generation tracker")
        return self.monitor._sink_restart_state

    def _write(self, fd, lines):
        os.write(fd, lines.encode())

    def _wait_for(self, predicate, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return True
            time.sleep(0.01)
        return False

    def test_sync_restart_dispatch_never_publishes_false_death(self):
        state1 = self._start_reader()
        # Generation 1: startup sequence consumed (no trigger)...
        self._write(self.w_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: state1["last"] == "STREAMING" and
            state1["startup_consumed"]))
        # ...then the qualifying stall -> resume transition.  The publish
        # dispatches restart() INLINE on the reader thread.
        self._write(self.w_fd,
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: len(self.manager.calls) >= 2),
            "terminate+start did not happen")
        self.assertEqual(self.manager.calls[:2],
                         [("terminate", self.child.pid), ("start",)],
                         "old process must be terminated (and reaped) before "
                         "the replacement starts")
        # The old reader must have exited QUIETLY: no false death.
        self.assertTrue(self._wait_for(lambda: not self.old_reader.is_alive()),
                        "superseded reader did not exit")
        died = [e for e in self.publish.events
                if type(e).__name__ == "AshaDied"]
        self.assertEqual(died, [],
                         "a deliberate restart termination must never "
                         "publish AshaDied")
        self.assertEqual(self.publish.errors, [])
        # Exactly ONE restart was published: the feature's own trigger.  The
        # death path (AshaDied -> AshaRestart with RESTART_ON_CRITICAL=true)
        # must never add a second one.
        self.assertEqual(len(self.publish.restarts()), 1)
        self.assertFalse(self.logger.find(
            "ASHA process died unexpectedly - scheduling restart"))
        # The incident's smoking gun is now observable instead of silent.
        self.assertTrue(self.logger.find(
            "ASHA_RESTART_BEGIN reader_thread_dispatch=True"))
        self.assertTrue(self.logger.find(
            "ASHA_READER_SESSION_SUPERSEDED pid=%s" % self.child.pid))
        self.assertTrue(self.logger.find("ASHA_RESTART_TERMINATING"))
        self.assertTrue(self.logger.find("ASHA_RESTART_REAPED"))
        # The replacement is live with its own reader session and tracker.
        self.assertIs(self.runtime.asha_handle[2], self.r2_fd)
        self.assertIsNot(self.monitor._reader_thread, self.old_reader)
        self.assertTrue(self._wait_for(
            lambda: self.monitor._sink_restart_state is not None and
            self.monitor._sink_restart_state is not state1))
        state2 = self.monitor._sink_restart_state
        self.assertEqual(state2["pid"], os.getpid())
        # Generation 2's own startup sequence must not cause a restart loop.
        self._write(self.w2_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: state2["last"] == "STREAMING"))
        self.assertEqual(len(self.manager.calls), 2,
                         "replacement startup must not cause a restart loop")

    def test_superseded_reader_leaves_replacement_engine_session_intact(self):
        state1 = self._start_reader()
        self._write(self.w_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n"
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n")
        self.assertTrue(self._wait_for(
            lambda: len(self.manager.calls) >= 2))
        self.assertTrue(self._wait_for(
            lambda: self.monitor._sink_restart_state is not None and
            self.monitor._sink_restart_state is not state1))
        # The replacement's reader session has started; wait until the
        # superseded reader finished its exit path.
        self.assertTrue(self._wait_for(lambda: not self.old_reader.is_alive()))
        # Both generations called session-started; the SUPERSEDED reader's
        # exit must not have stopped the replacement's engine session.
        self.assertEqual(self.engine_events.session_starts(), 2)
        self.assertEqual(self.engine_events.stopped_count(), 0,
                         "a superseded reader must not discard the "
                         "replacement's stream-control session")
        # And both generations' transitions reached the engine.
        states = [e[1] for e in self.engine_events.events
                  if isinstance(e, tuple)]
        self.assertEqual(states, ['PAUSED', 'STREAMING', 'PAUSED', 'STREAMING'])

    def test_disabled_feature_sync_dispatch_is_inert(self):
        self.monitor._restart_sink_on_streaming = False
        self._start_reader()
        self._write(self.w_fd,
                    "on_change_state old: CONNECTING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n"
                    "on_change_state old: STREAMING  new: PAUSED\n"
                    "on_change_state old: PAUSED  new: STREAMING\n"
                    "Ring Occupancy: 2 High: 4 Ring Dropped: 1 Total: 1 "
                    "Adapter Dropped: 1 Total: 4 Silence: 0 Total: 22 "
                    "Rssi: 0, 0\n")
        from asha_manager.core.events import AshaStats
        self.assertTrue(self._wait_for(
            lambda: any(isinstance(e, AshaStats) for e in
                        self.publish.events)))
        self.assertEqual(self.manager.calls, [])
        self.assertEqual(self.publish.restarts(), [])
        self.assertEqual(self.publish.errors, [])


if __name__ == "__main__":
    unittest.main()
