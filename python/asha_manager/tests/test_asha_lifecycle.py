#!/usr/bin/env python3
"""Regression tests for the ASHA subprocess / reader-thread lifecycle and
the explicit PERSIST_ON_EXIT lifecycle mode.

Real-hardware context: the asha_pipewire_sink output reader thread was
consuming the real C++ subprocess output continuously but was not
represented as a tracked application resource, and application shutdown
signaled the child without draining its final graceful-shutdown output.
ASHA.PERSIST_ON_EXIT makes the historical "sink survives the Python
application" behavior explicit and configurable (default false, confirmed by
the user), while pinning down that the Python reader NEVER
leaks in either mode.

Pinned contracts:

* PERSIST_ON_EXIT=true  + process-terminal shutdown:
    child survives INTENTIONALLY (never signaled), Python reader exits
    and joins, Python-owned PTY/fds released, session recorded as
    detached (visible in lifecycle_info / snapshots).
* PERSIST_ON_EXIT=false (or any stop() without begin_shutdown, e.g.
  partial restarts):
    SIGINT (the C++ sink's graceful path) -> final output drained by the
    reader to EOF -> bounded SIGTERM/SIGKILL escalation for a stuck
    child -> reader joined -> fds closed -> process reaped -> state
    cleared.
* The reader is tracked (lifecycle_info / snapshot "asha_reader"),
  consumes real subprocess output (raw lines, Ring Occupancy stats,
  on_change_state transitions), never duplicates, and never survives
  shutdown by being daemonized.
* Repeated start/stop cycles accumulate neither readers nor children.
"""
import os
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.config.settings import ProcessSettings
from asha_manager.core.event_bus import EventBus
from asha_manager.core.snapshot import build_snapshot, format_snapshot
from asha_manager.process.asha import AshaProcessManager
from test_configuration_rewiring import force_fields

MAC = "0A:0B:0C:0D:0E:10"
NAME = "My Hearing Device"

# A stand-in for the C++ sink: prints the real ready marker, then loops
# emitting the same shapes the real binary emits (Ring Occupancy stats,
# on_change_state state transitions, unknown internal lines), and on
# SIGINT performs the REAL sink's graceful shutdown output and exits.
COOPERATIVE_SCRIPT = r"""
import signal, sys, time

stopping = False

def _on_int(sig, frm):
    global stopping
    stopping = True
    print("Stopping...", flush=True)
    print("Stopping asynchronous buffer thread", flush=True)
    print("Requesting Stream Stop", flush=True)
    print("left Sending ACP stop", flush=True)
    sys.exit(0)

signal.signal(signal.SIGINT, _on_int)

print("Properties read callback", flush=True)
i = 0
while not stopping:
    print("Ring Occupancy: %d High: 10 Ring Dropped: 0 Total: 0 "
          "Adapter Dropped: 0 Total: 0 Silence: 0 Total: 0" % i, flush=True)
    print("on_change_state", flush=True)
    print("STREAMING", flush=True)
    print("totally-unknown-c++-internal-line-%d" % i, flush=True)
    i += 1
    time.sleep(0.05)
"""

# A stand-in that ignores SIGINT and SIGTERM (forces the bounded
# SIGKILL escalation) and blocks forever otherwise.
STUCK_SCRIPT = r"""
import signal, time
signal.signal(signal.SIGINT, signal.SIG_IGN)
signal.signal(signal.SIGTERM, signal.SIG_IGN)
print("Properties read callback", flush=True)
while True:
    time.sleep(0.1)
"""

# The REAL 02:18 incident shape: the sink starts fine, then prints one
# line matching the default CRIT_PATTERN ("Timeout was reached" -- a
# GATT ReadValue timeout against an aid that was not connected YET)
# and KEEPS RUNNING.  This is the child the critical path must kill
# (it used to be orphaned: alive, unreapable, PTY master leaked).
CRIT_SCRIPT = r"""
import time
print("Properties read callback", flush=True)
time.sleep(0.2)
print("Error calling ReadValue(6333651e-c481-4a3e-9169-7c902aad37bb): "
      "Timeout was reached", flush=True)
while True:
    time.sleep(0.1)
"""

# Arms the reader's timeout_qs watchdog (ready event) and then goes
# quiet-event-wise: unknown lines do NOT reset the timer, so with a
# small timeout_qs the timeout path fires while the child is alive.
# The sleep between the two marker lines matters: start()'s readiness
# wait consumes the FIRST chunk (the "Properties read callback"
# marker), and if the "Connection Ready Callback Set" line arrived in
# the same chunk the parser would never see the "ready" event that
# arms the watchdog.
TIMEOUT_SCRIPT = r"""
import time
print("Properties read callback", flush=True)
time.sleep(0.3)
print("Connection Ready Callback Set", flush=True)
i = 0
while True:
    print("totally-unknown-c++-internal-line-%d" % i, flush=True)
    i += 1
    time.sleep(0.05)
"""


class _Logger:
    def __init__(self):
        self.records = []
        self._lock = threading.Lock()

    def _rec(self, level, msg, *a, **k):
        try:
            text = msg % a if a else msg
        except Exception:
            text = str(msg)
        with self._lock:
            self.records.append((level, text))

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

    def asha(self, msg, *a, **k):
        self._rec("info", msg, *a)

    def find(self, needle):
        with self._lock:
            return [m for lvl, m in self.records if needle in m]

    def debug_text(self):
        with self._lock:
            return "\n".join(m for lvl, m in self.records if lvl == "debug")

    def all_text(self):
        with self._lock:
            return "\n".join(m for _, m in self.records)


def _wait_for(predicate, timeout=6.0, interval=0.02):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return predicate()


def _settings(tmpdir, **over):
    base = dict(
        startup_delay=0.0, startup_ready_marker="Properties read callback",
        startup_ready_timeout=5.0, terminate_grace=0.5, terminate_poll=0.05,
        select_timeout=0.05, read_buf_size=4096, args=[], extra_args=[],
        terminate_signal="SIGTERM", force_kill_signal="SIGKILL",
        kill_settle_delay=0.1, critical_restart=True, restart_on_critical=True,
        timeout_teardown=True, auto_build=False, auto_setcap=False,
        cmake_args=[], make_args=[], setcap_cmd=[], wrapper_cmd=[],
        use_pty=True, use_process_group=True, close_fds=True,
        cleanup_signal="SIGTERM", proc_name="fake_asha_lc",
        clone_dir=tmpdir, build_subdir=".", executable_name="fake_asha_lc",
        repo_url="", expected_commit="", verify_commit=False,
        kill_existing_deadline=1.0, kill_poll_interval=0.05, kill_retry_count=3,
        terminate_wait_timeout=0.5, post_sigkill_wait_timeout=1.0,
    )
    base.update(over)
    return ProcessSettings(**base)


def _monitor_settings(**over):
    from asha_manager.config.settings import AshaMonitorSettings
    base = dict(
        critical_restart=True, restart_on_critical=True, timeout_teardown=True,
        timeout_qs=30.0, suppress_restart_during_partial=True,
        parser_line_delim="\n", parser_decode_errors="ignore",
        parser_remove_marker="Removing bluetooth device",
        parser_ring_marker="Ring Occupancy:",
        parser_ready_marker="Properties read callback",
        parser_state_marker="on_change_state",
        parser_paused_marker="PAUSED", parser_streaming_marker="STREAMING",
        re_ring_pattern="", re_remove_pattern="", re_crit_pattern="",
        re_ready_pattern="", parser_max_buf_size=65536,
        reader_join_timeout=3.0, select_timeout=0.05, read_buf_size=4096,
        lifecycle_join_timeout=5.0, drain_timeout=8.0,
    )
    base.update(over)
    return AshaMonitorSettings(**base)


class _LifecycleEnv:
    """Boots a REAL fake-ASHA subprocess via the real AshaProcessManager,
    wires a real AshaMonitor + EventBus over it, and cleans everything
    up (child killed in tearDown even when a test leaves it running)."""

    def __init__(self, script, persist_on_exit, tmpdir, logger,
                 bus=None, settings_over=None, monitor_over=None):
        self.logger = logger
        exe = os.path.join(tmpdir, "fake_asha_lc")
        with open(exe, "w") as f:
            f.write("#!" + sys.executable + "\n" + script)
        os.chmod(exe, 0o755)
        self.settings = _settings(tmpdir, **(settings_over or {}))
        force_fields(self.settings, persist_on_exit=persist_on_exit)
        self.mgr = AshaProcessManager(self.settings, logger)
        self.bus = bus if bus is not None else EventBus(logger)
        self.runtime = SimpleNamespace(
            asha_handle=None, asha_started=False,
            asha_lock=threading.RLock(), devices={},
            get_latencies=lambda: (0, 0), set_latencies=lambda *a: None,
            upsert_device=lambda *a, **k: None, remove_device=lambda *a: None,
        )
        context = SimpleNamespace(
            runtime=self.runtime, event_bus=self.bus, mode_override=None)
        from asha_manager.bluetooth.asha_monitor import AshaMonitor
        self.monitor = AshaMonitor(
            _monitor_settings(**(monitor_over or {})),
            context, self.mgr, None,  # packet_loss
            SimpleNamespace(disconnect=lambda mac: None),  # backend
            SimpleNamespace(  # device_manager
                list_connected=lambda: [], clear_all=lambda: None,
                primary_count=lambda: 1, secondary_count=lambda: 0),
            logger, reconnect=False,
        )
        self.events = []
        self.bus.subscribe("AshaDied", lambda e: self.events.append(("AshaDied", e)))
        self.bus.subscribe("AshaRestart", lambda e: self.events.append(("AshaRestart", e)))
        self.bus.subscribe("AshaStats", lambda e: self.events.append(("AshaStats", e)))
        self.bus.subscribe("GattTrigger", lambda e: self.events.append(("GattTrigger", e)))
        self._pids = []

    def start_child(self):
        result = self.mgr.start()
        assert result is not None, "fake ASHA subprocess failed to start"
        pid, proc, fd, is_pty = result
        self._pids.append(pid)
        with self.runtime.asha_lock:
            self.runtime.asha_handle = (pid, proc, fd, is_pty)
            self.runtime.asha_started = True
        return pid, proc, fd, is_pty

    def start_reader(self):
        self.monitor.start()

    def cleanup(self):
        self.monitor.stop()
        for pid in self._pids:
            try:
                os.kill(pid, 9)
            except ProcessLookupError:
                pass
            except Exception:
                pass


class TestPersistOnExitConfig(unittest.TestCase):
    """ASHA.PERSIST_ON_EXIT parsing: default, explicit true/false, env
    override, and invalid values falling back to the default."""

    def _resolver(self, file_data=None, env=None):
        from asha_manager.config.loader import ConfigLoader, ConfigResolver
        from asha_manager.config.defaults import DEFAULTS
        old = {}
        for k, v in (env or {}).items():
            old[k] = os.environ.get(k)
            os.environ[k] = v
        try:
            loader = ConfigLoader({}, file_data=file_data or {})
            resolver = ConfigResolver(loader, DEFAULTS)
            # Resolve NOW, inside the env window: ConfigLoader reads
            # os.environ at call time, not at construction.
            value = resolver.get(
                "ASHA.PERSIST_ON_EXIT", bool, True, cli_key="asha_persist_on_exit")
            return resolver, value
        finally:
            for k, v in old.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

    def _get(self, file_data=None, env=None):
        return self._resolver(file_data, env)[1]

    def test_default_is_false(self):
        """Decision: the default is false (graceful shutdown),
        in the registry and when a manager has no settings carrier.  This
        replaces a skipped test that asserted true while the question was
        parked."""
        self.assertIs(self._get(), False)
        self.assertIs(self._settings_defaults_flag(), False)
        from asha_manager.bluetooth.asha_monitor import AshaMonitor
        self.assertIs(AshaMonitor._capture_persist_on_exit(SimpleNamespace()), False)

    def _settings_defaults_flag(self):
        from asha_manager.config.defaults import DEFAULTS
        return bool(DEFAULTS["ASHA"]["PERSIST_ON_EXIT"])

    def test_explicit_true_parsed(self):
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": True}}), True)
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": "true"}}), True)
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": "yes"}}), True)

    def test_explicit_false_parsed(self):
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": False}}), False)
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": "false"}}), False)
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": "no"}}), False)
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": 0}}), False)

    def test_env_override(self):
        # Project env convention: prefix ASHA_ + dotted key -> the default
        # env key for ASHA.PERSIST_ON_EXIT is ASHA_ASHA_PERSIST_ON_EXIT.
        self.assertIs(
            self._get(env={"ASHA_ASHA_PERSIST_ON_EXIT": "false"}), False)
        self.assertIs(
            self._get(env={"ASHA_ASHA_PERSIST_ON_EXIT": "true"}), True)

    def test_invalid_value_falls_back_to_inline_default(self):
        """Project convention: un-coercible values fall back to the
        INLINE default (ConfigResolver._coerce failure), not DEFAULTS."""
        self.assertIs(self._get(file_data={"ASHA": {"PERSIST_ON_EXIT": "maybe"}}), True)

    def test_missing_value_falls_back_to_defaults_false(self):
        """Missing file value -> DEFAULTS["ASHA"]["PERSIST_ON_EXIT"]
        (False) wins before the inline fallback; the fallback literal
        must therefore match DEFAULTS (single source of truth)."""
        self.assertIs(self._get(file_data={"ASHA": {}}), False)

    def test_shutdown_signal_and_grace_defaults(self):
        from asha_manager.config.defaults import DEFAULTS
        self.assertEqual(DEFAULTS["ASHA"]["SHUTDOWN_SIGNAL"], "SIGINT")
        self.assertEqual(DEFAULTS["ASHA"]["SHUTDOWN_GRACE_TIMEOUT"], 5.0)
        resolver, _ = self._resolver()
        self.assertEqual(resolver.get("ASHA.SHUTDOWN_SIGNAL", str, "SIGINT"), "SIGINT")
        self.assertEqual(resolver.get("ASHA.SHUTDOWN_GRACE_TIMEOUT", float, 5.0), 5.0)


class TestAshaReaderTracking(unittest.TestCase):
    """The reader is a tracked application resource, not an anonymous
    background thread."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def _env(self, persist=True):
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist, self._tmp.name, logger)
        self.addCleanup(env.cleanup)
        return env, logger

    def test_reader_creation_and_start_are_registered(self):
        env, logger = self._env()
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()

        self.assertIsNotNone(env.monitor._reader_thread)
        t = env.monitor._reader_thread
        self.assertEqual(t.name, "asha-reader")
        self.assertTrue(t.is_alive())
        self.assertTrue(logger.find("ASHA_READER_CREATED pid=%d" % pid))
        self.assertTrue(logger.find("ASHA_READER_STARTED thread=asha-reader#"))

        info = env.monitor.lifecycle_info()
        self.assertTrue(info["reader_present"])
        self.assertTrue(info["reader_alive"])
        self.assertEqual(info["reader_name"], "asha-reader")
        self.assertEqual(info["reader_ident"], t.ident)
        self.assertEqual(info["associated_pid"], pid)
        self.assertFalse(info["reader_stop_requested"])

    def test_duplicate_reader_refused(self):
        env, logger = self._env()
        env.start_child()
        env.start_reader()
        first = env.monitor._reader_thread
        env.monitor.start()  # redundant
        self.assertIs(env.monitor._reader_thread, first,
                      "a second reader must never be created for one session")
        env.monitor.start()
        self.assertIs(env.monitor._reader_thread, first)

    def test_reader_appears_in_snapshot_while_alive(self):
        env, logger = self._env()
        env.start_child()
        env.start_reader()
        snap = build_snapshot("lc-test", asha_monitor=env.monitor)
        r = snap.get("asha_reader")
        self.assertIsNotNone(r)
        self.assertTrue(r["reader_alive"])
        self.assertEqual(r["reader_name"], "asha-reader")
        formatted = format_snapshot(snap)
        self.assertIn("asha reader: present=True alive=True", formatted)

    def test_reader_consumes_raw_output(self):
        """Requirement: reader consumes continuous stdout; unknown C++
        output lines are preserved verbatim at DEBUG."""
        env, logger = self._env()
        env.start_child()
        env.start_reader()
        self.assertTrue(_wait_for(
            lambda: logger.find("[SINK-OUTPUT] totally-unknown-c++-internal-line-0")))
        self.assertTrue(_wait_for(
            lambda: len(logger.find("[SINK-OUTPUT] totally-unknown-c++-internal-line")) >= 3),
            "reader must keep consuming the live stream, not just the first chunk")

    def test_reader_consumes_ring_occupancy_and_state_changes(self):
        env, _ = self._env()
        env.start_child()
        env.start_reader()
        self.assertTrue(_wait_for(
            lambda: any(k == "AshaStats" for k, _ in env.events)),
            "Ring Occupancy lines must surface as AshaStats events")
        self.assertTrue(_wait_for(
            lambda: any(k == "GattTrigger" for k, _ in env.events)),
            "on_change_state/STREAMING lines must surface as GattTrigger events")
        stats_count = sum(1 for k, _ in env.events if k == "AshaStats")
        self.assertTrue(_wait_for(lambda: sum(
            1 for k, _ in env.events if k == "AshaStats") > stats_count),
            "Ring Occupancy must CONTINUE to be consumed over the session")

    def test_reader_exit_after_subprocess_death_publishes_events(self):
        """Existing behavior preserved: an UNEXPECTED child death (no
        shutdown requested) still publishes AshaDied/AshaRestart."""
        env, logger = self._env()
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()
        os.kill(pid, 9)
        proc.wait(timeout=5)
        self.assertTrue(_wait_for(
            lambda: any(k == "AshaDied" for k, _ in env.events), timeout=6.0),
            "unexpected death must still trigger the restart path")
        self.assertTrue(
            _wait_for(lambda: env.monitor._reader_thread is None, timeout=6.0))
        self.assertTrue(logger.find("ASHA_READER_EXITED"))


class TestPersistentModeShutdown(unittest.TestCase):
    """PERSIST_ON_EXIT=true + begin_shutdown(): the subprocess survives
    INTENTIONALLY; the Python reader does not."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def test_persist_mode_detaches_child_and_stops_reader(self):
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=True,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()
        self.assertTrue(env.monitor.lifecycle_info()["reader_alive"])

        env.monitor.begin_shutdown()
        env.monitor.stop()

        # Child intentionally survives -- never signaled.
        self.assertIsNone(proc.poll(), "persistent mode must NOT terminate the child")
        self.assertTrue(logger.find("ASHA_PERSISTING_ON_EXIT pid=%d" % pid))
        self.assertTrue(logger.find("ASHA_PROCESS_DETACHED pid=%d" % pid))
        self.assertFalse(logger.find("ASHA_SIGINT_SENT"))
        self.assertFalse(logger.find("ASHA_FORCE_KILL"))

        # Reader stopped, joined, and gone.
        self.assertIsNone(env.monitor._reader_thread)
        info = env.monitor.lifecycle_info()
        self.assertFalse(info["reader_present"])
        self.assertTrue(info["reader_joined"])
        self.assertTrue(info["detached"])
        self.assertEqual(info["detached_pid"], pid)

        # Python-owned PTY master released (fstat must fail on a closed fd).
        with self.assertRaises(OSError, msg="PTY master must be closed in persistent mode"):
            os.fstat(fd)

        # No reader thread remains anywhere.
        readers = [t for t in threading.enumerate() if t.name == "asha-reader"]
        self.assertEqual(readers, [])
        self.assertTrue(logger.find("ASHA_RESOURCES_CLEARED mode=persistent"))

    def test_persist_mode_not_applied_without_begin_shutdown(self):
        """stop() WITHOUT begin_shutdown (partial restart semantics)
        keeps the historical full teardown: the child IS terminated."""
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=True,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()

        env.monitor.stop()  # no begin_shutdown() -> graceful teardown

        self.assertIsNotNone(proc.poll(), "non-process-terminal stop must terminate the child")
        self.assertFalse(env.monitor.lifecycle_info()["detached"])
        self.assertTrue(logger.find("ASHA_RESOURCES_CLEARED mode=graceful"))


class TestGracefulModeShutdown(unittest.TestCase):
    """PERSIST_ON_EXIT=false: graceful signal, drained final output,
    reader joined, process reaped, resources cleared."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def _env(self, **over):
        logger = _Logger()
        env = _LifecycleEnv(
            COOPERATIVE_SCRIPT, persist_on_exit=False,
            tmpdir=self._tmp.name, logger=logger,
            settings_over=over.pop("settings_over", {}))
        self.addCleanup(env.cleanup)
        return env, logger

    def test_graceful_shutdown_signals_drains_joins_reaps(self):
        logger = _Logger()
        env = self._env()[0] if False else None
        # (explicit construction to keep settings readable)
        env = _LifecycleEnv(
            COOPERATIVE_SCRIPT, persist_on_exit=False,
            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()
        self.assertTrue(_wait_for(
            lambda: logger.find("[SINK-OUTPUT] totally-unknown-c++-internal-line-0")))

        env.monitor.begin_shutdown()
        t0 = time.monotonic()
        env.monitor.stop()
        elapsed = time.monotonic() - t0

        # Child received the graceful SIGINT path and exited well within
        # the grace window (no escalation).
        self.assertIsNotNone(proc.poll(), "child must be terminated in graceful mode")
        self.assertLess(elapsed, 4.0)
        self.assertTrue(logger.find("ASHA_SHUTDOWN_REQUESTED pid=%d" % pid))
        self.assertTrue(logger.find("ASHA_SIGINT_SENT pid=%d signal=SIGINT" % pid))
        self.assertFalse(logger.find("ASHA_ESCALATION"),
                         "a cooperative child must not need escalation")
        self.assertTrue(logger.find("ASHA_PROCESS_EXITED pid=%d" % pid))

        # Final C++ shutdown output was consumed and logged (drain).
        self.assertTrue(logger.find("[SINK-OUTPUT] Stopping..."))
        self.assertTrue(logger.find("[SINK-OUTPUT] Stopping asynchronous buffer thread"))
        self.assertTrue(logger.find("[SINK-OUTPUT] Requesting Stream Stop"))
        self.assertTrue(logger.find("[SINK-OUTPUT] left Sending ACP stop"))
        self.assertTrue(logger.find("ASHA_READER_DRAIN_START"))
        self.assertTrue(logger.find("ASHA_READER_DRAIN_DONE"))
        self.assertTrue(logger.find("ASHA_READER_STOP_REQUESTED"))
        self.assertTrue(logger.find("ASHA_READER_JOINED"))
        self.assertTrue(logger.find("ASHA_READER_EXITED"))

        # Reader gone, process reaped (returncode set), fds released.
        self.assertIsNone(env.monitor._reader_thread)
        readers = [t for t in threading.enumerate() if t.name == "asha-reader"]
        self.assertEqual(readers, [])
        self.assertIsNotNone(proc.returncode, "process must be reaped")
        info = env.monitor.lifecycle_info()
        self.assertFalse(info["detached"])
        self.assertTrue(logger.find("ASHA_RESOURCES_CLEARED mode=graceful pid=%d" % pid))
        with self.assertRaises(OSError, msg="PTY master must be closed in graceful mode"):
            os.fstat(fd)
        # No death events may fire for a coordinated shutdown.
        self.assertFalse([k for k, _ in env.events if k == "AshaDied"])

    def test_graceful_shutdown_without_reader(self):
        """No reader was ever started: shutdown still terminates and
        reaps the child cleanly (stop() owns the lifecycle)."""
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=False,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()

        env.monitor.begin_shutdown()
        env.monitor.stop()

        self.assertIsNotNone(proc.poll())
        self.assertTrue(logger.find("ASHA_PROCESS_EXITED pid=%d" % pid))

    def test_stuck_child_gets_bounded_sigkill_escalation(self):
        """A child that ignores SIGINT and SIGTERM gets the bounded
        FORCE_KILL fallback -- bounded, logged, and the reader still
        finishes deterministically."""
        logger = _Logger()
        env = _LifecycleEnv(
            STUCK_SCRIPT, persist_on_exit=False,
            tmpdir=self._tmp.name, logger=logger,
            settings_over=dict(shutdown_grace_timeout=0.5,
                               terminate_wait_timeout=0.5,
                               post_sigkill_wait_timeout=2.0))
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()

        env.monitor.begin_shutdown()
        t0 = time.monotonic()
        env.monitor.stop()
        elapsed = time.monotonic() - t0

        self.assertIsNotNone(proc.poll(), "SIGKILL fallback must reap a stuck child")
        self.assertLess(elapsed, 8.0, "escalation must be bounded")
        self.assertTrue(logger.find("ASHA_SIGINT_SENT"))
        self.assertTrue(logger.find("ASHA_ESCALATION pid=%d signal=SIGTERM" % pid))
        self.assertTrue(logger.find("ASHA_FORCE_KILL pid=%d signal=SIGKILL" % pid))
        self.assertIsNone(env.monitor._reader_thread)
        readers = [t for t in threading.enumerate() if t.name == "asha-reader"]
        self.assertEqual(readers, [])
        self.assertTrue(logger.find("ASHA_PROCESS_EXITED pid=%d" % pid))
        with self.assertRaises(OSError):
            os.fstat(fd)


class TestCriticalKillsSession(unittest.TestCase):
    """Real-hardware 02:18 incident: one CRIT_PATTERN line from the
    sink ("Timeout was reached" -- a GATT ReadValue timeout against the
    aid that was not connected YET) triggered the critical path, which
    DROPPED asha_handle without killing the child.  Result: an orphaned
    live sink, a leaked PTY master, zero log output explaining any of
    it, and -- because the teardown also emptied the device manager --
    a system that could never recover.

    Pinned contracts:
    * the critical path KILLS (and reaps) the session it is abandoning;
    * the runtime state is cleared atomically with taking the handle;
    * AshaRestart is still published (restart-on-critical semantics);
    * AshaDied is NOT (critical is not a detected death);
    * the whole thing is observable at DEBUG.
    """

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def _env(self):
        logger = _Logger()
        env = _LifecycleEnv(CRIT_SCRIPT, persist_on_exit=False,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        return env, logger

    def test_critical_kills_reaps_and_clears(self):
        env, logger = self._env()
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()

        # The critical line must surface as AshaRestart (restart-on-
        # critical) and must NOT surface as AshaDied.
        self.assertTrue(_wait_for(
            lambda: any(k == "AshaRestart" for k, _ in env.events), timeout=6.0),
            "critical must still publish AshaRestart")
        self.assertFalse([k for k, _ in env.events if k == "AshaDied"],
                         "the critical path is not a detected death")

        # The child was ALIVE until the kill (it only printed one
        # critical line and kept running): it must now be dead AND
        # reaped -- the old code left it running forever.
        self.assertTrue(
            _wait_for(lambda: proc.poll() is not None, timeout=6.0),
            "critical must terminate the child, not orphan it")

        # Session state cleared atomically with the kill.
        with env.runtime.asha_lock:
            self.assertIsNone(env.runtime.asha_handle)
            self.assertFalse(env.runtime.asha_started)

        # The Python-owned PTY master was released (old code leaked it).
        self.assertTrue(
            _wait_for(lambda: _fd_is_closed(fd), timeout=4.0),
            "PTY master must be closed when the session is killed")

        # Observability: the incident must explain itself in the log.
        self.assertTrue(logger.find("ASHA_CRITICAL"))
        self.assertTrue(logger.find("ASHA_SESSION_KILL pid=%d reason=critical" % pid))
        self.assertTrue(logger.find("ASHA_READER_EXITED"))
        # Reader deregistered itself.
        self.assertIsNone(env.monitor._reader_thread)

    def test_critical_teardown_releases_processed_set(self):
        """The recovery lever: teardown hands the torn-down macs back to
        the scanner (release_processed) so rediscovery can re-dispatch
        them and post-connect can start ASHA again.  Without this the
        processed set (PROCESSED_TTL=0) locks them out FOREVER."""
        env, logger = self._env()
        env.start_child()

        released = []
        disconnected = []
        cleared = []
        env.monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [(MAC, NAME, "primary")],
            clear_all=lambda: cleared.append(True),
            primary_count=lambda: 1, secondary_count=lambda: 0,
        )
        env.monitor.backend = SimpleNamespace(
            disconnect=lambda mac: disconnected.append(mac))
        env.monitor.set_scanner(SimpleNamespace(
            release_processed=lambda mac: released.append(mac)))

        env.start_reader()
        self.assertTrue(_wait_for(
            lambda: any(k == "AshaRestart" for k, _ in env.events), timeout=6.0))

        self.assertEqual(disconnected, [MAC], "torn-down device must be disconnected")
        self.assertTrue(cleared, "device manager must be cleared")
        self.assertEqual(released, [MAC],
                         "torn-down mac must be released from the processed set")
        self.assertTrue(logger.find("ASHA_TEARDOWN_DEVICES count=1"))

    def test_critical_without_scanner_wiring_is_safe(self):
        """_scanner stays None in minimal/test wiring: teardown must not
        raise (the release lever is simply unavailable)."""
        env, logger = self._env()
        env.start_child()
        env.monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [(MAC, NAME, "primary")],
            clear_all=lambda: None,
            primary_count=lambda: 1, secondary_count=lambda: 0,
        )
        env.start_reader()
        self.assertTrue(_wait_for(
            lambda: any(k == "AshaRestart" for k, _ in env.events), timeout=6.0))
        self.assertIsNone(env.monitor._reader_thread)


class TestDeathPathReapsSession(unittest.TestCase):
    """An unexpected child death used to leave the Popen object to be
    garbage-collected without wait(): a zombie process table entry plus
    a leaked PTY master fd.  The death path must reap what it buried."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def test_unexpected_death_is_reaped_and_logged(self):
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=False,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()
        self.assertTrue(_wait_for(
            lambda: logger.find("[SINK-OUTPUT] totally-unknown-c++-internal-line-0")))

        os.kill(pid, 9)
        self.assertTrue(_wait_for(
            lambda: any(k == "AshaDied" for k, _ in env.events), timeout=6.0),
            "unexpected death must still publish AshaDied")

        # THE pin: the READER reaped the dead child -- the test never
        # calls proc.wait() itself.
        self.assertTrue(
            _wait_for(lambda: proc.poll() is not None, timeout=6.0),
            "the death path must reap the zombie, not drop the handle")
        self.assertTrue(logger.find("ASHA_SESSION_KILL pid=%d reason=process-death" % pid))
        with env.runtime.asha_lock:
            self.assertIsNone(env.runtime.asha_handle)
            self.assertFalse(env.runtime.asha_started)
        self.assertTrue(
            _wait_for(lambda: _fd_is_closed(fd), timeout=4.0),
            "PTY master must be closed when the session is reaped")


class TestTimeoutKillsSession(unittest.TestCase):
    """The timeout_qs watchdog fires while the sink is usually STILL
    ALIVE (unresponsive, but alive).  Dropping the handle orphaned a
    live child holding the PipeWire sink; the path must kill first."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def test_timeout_kills_reaps_and_publishes_restart(self):
        logger = _Logger()
        env = _LifecycleEnv(
            TIMEOUT_SCRIPT, persist_on_exit=False,
            tmpdir=self._tmp.name, logger=logger,
            monitor_over=dict(timeout_qs=0.5, timeout_teardown=False))
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()

        self.assertTrue(_wait_for(
            lambda: any(k == "AshaRestart" for k, _ in env.events), timeout=8.0),
            "timeout path must publish AshaRestart")
        self.assertTrue(
            _wait_for(lambda: proc.poll() is not None, timeout=6.0),
            "timeout path must terminate the live child, not orphan it")
        self.assertFalse([k for k, _ in env.events if k == "AshaDied"],
                         "the timeout path is not a detected death")
        self.assertTrue(logger.find("ASHA Timeout_qs exceeded"))
        self.assertTrue(logger.find("ASHA_SESSION_KILL pid=%d reason=timeout" % pid))
        self.assertTrue(
            _wait_for(lambda: _fd_is_closed(fd), timeout=4.0),
            "PTY master must be closed when the session is killed")
        with env.runtime.asha_lock:
            self.assertIsNone(env.runtime.asha_handle)
            self.assertFalse(env.runtime.asha_started)


def _fd_is_closed(fd):
    """True once os.fstat(fd) fails.  Poll-friendly fd-closed probe:
    the reader thread performs the close, so the test must wait for it
    instead of asserting synchronously."""
    try:
        os.fstat(fd)
        return False
    except OSError:
        return True


class TestNoResourceAccumulation(unittest.TestCase):
    """Repeated ASHA start/stop cycles accumulate neither reader threads
    nor child processes."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def test_repeated_cycles_do_not_accumulate(self):
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=False,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)

        procs = []
        for cycle in range(3):
            pid, proc, fd, is_pty = env.start_child()
            procs.append(proc)
            env.start_reader()
            self.assertTrue(_wait_for(
                lambda: logger.find("[SINK-OUTPUT] Properties read callback")),
                "cycle %d: reader must be live" % cycle)
            readers = [t for t in threading.enumerate() if t.name == "asha-reader"]
            self.assertEqual(len(readers), 1,
                             "exactly ONE reader may exist per cycle (got %d)" % len(readers))
            env.monitor.stop()
            for p in procs:
                self.assertIsNotNone(p.poll(),
                                     "previous children must all be reaped")
            readers = [t for t in threading.enumerate() if t.name == "asha-reader"]
            self.assertEqual(readers, [],
                             "no reader thread may remain after cycle %d" % cycle)
            # Reset handle so the next cycle can start cleanly.
            with env.runtime.asha_lock:
                env.runtime.asha_handle = None
                env.runtime.asha_started = False

        self.assertEqual(
            len(logger.find("ASHA_READER_STARTED")),
            3, "exactly one reader per cycle")
        self.assertEqual(
            len(logger.find("ASHA_READER_JOINED")), 3)
        self.assertEqual(
            len(logger.find("ASHA_RESOURCES_CLEARED mode=graceful")), 3)


class TestLifecycleEventsSequence(unittest.TestCase):
    """The documented lifecycle event sequence is observable at DEBUG."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def test_process_created_and_started_events(self):
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=False,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        text = logger.debug_text()
        self.assertIn("[SINK-LIFECYCLE] ASHA_PROCESS_CREATED pid=%d" % pid, text)
        self.assertIn("[SINK-LIFECYCLE] ASHA_PROCESS_STARTED pid=%d" % pid, text)

    def test_persist_sequence_order(self):
        logger = _Logger()
        env = _LifecycleEnv(COOPERATIVE_SCRIPT, persist_on_exit=True,
                            tmpdir=self._tmp.name, logger=logger)
        self.addCleanup(env.cleanup)
        pid, proc, fd, is_pty = env.start_child()
        env.start_reader()
        env.monitor.begin_shutdown()
        env.monitor.stop()

        text = logger.debug_text()
        # Documented persistent-mode sequence (user contract):
        #   ASHA_PERSISTING_ON_EXIT
        #   -> ASHA_READER_STOP_REQUESTED
        #   -> ASHA_READER_EXITED
        #   -> ASHA_READER_JOINED
        #   -> ASHA_PROCESS_DETACHED
        #   -> ASHA_RESOURCES_CLEARED
        # (ASHA_BEGIN_SHUTDOWN precedes them; the SIGINT event must NOT
        # appear anywhere.)
        markers = [
            "ASHA_PERSISTING_ON_EXIT",
            "ASHA_READER_STOP_REQUESTED",
            "ASHA_READER_EXITED",
            "ASHA_READER_JOINED",
            "ASHA_PROCESS_DETACHED",
            "ASHA_RESOURCES_CLEARED mode=persistent",
        ]
        pos = text.find("ASHA_BEGIN_SHUTDOWN")
        self.assertGreaterEqual(pos, 0, "missing event: ASHA_BEGIN_SHUTDOWN")
        for m in markers:
            idx = text.find(m, pos + 1)
            self.assertGreaterEqual(idx, 0, "missing event: %s" % m)
            pos = idx
        self.assertNotIn("ASHA_SIGINT_SENT", text)
        self.assertIsNone(proc.poll(), "child must still be alive in persistent mode")


if __name__ == "__main__":
    unittest.main(verbosity=2)
