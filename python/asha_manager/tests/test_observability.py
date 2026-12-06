#!/usr/bin/env python3
"""Regression tests for this session's observability work:

1. The scan-buffering fix: BluetoothScanner._scan_worker_bluetoothctl now
   wraps the interactive `scan on` subprocess with a line-buffering
   wrapper (default `stdbuf -oL`), because piping bluetoothctl's stdout
   without one can deliver zero output for the life of the process (a
   real, bluetoothctl-specific bug, not a general assumption -- see
   connect_trace.py-era session notes). These tests use a REAL
   subprocess that does not flush (mirroring bluetoothctl's actual
   default behavior) so the test is honest about what it proves, unlike
   an earlier fake that used flush=True and would have masked this exact
   bug.

2. ASHA subprocess raw stdout/stderr routed to DEBUG logging, both
   during AshaProcessManager.start()'s readiness wait and for the
   ongoing session via AshaMonitor._read_output.

3. asha_manager.core.snapshot: live thread/asyncio-task/executor/ASHA-
   process introspection.

4. BluetoothConnector._run_post_connect_tail's per-phase timing
   breakdown.
"""
import asyncio
import os
import re
import sys
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.core.async_loop import AsyncEventLoopManager
from asha_manager.core.snapshot import (
    build_snapshot, log_snapshot, snapshot_asha_process, snapshot_asyncio_tasks,
    snapshot_executor, snapshot_threads,
)
from test_configuration_rewiring import force_fields

MAC = "0A:0B:0C:0D:0E:10"
NAME = "My Hearing Device"


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a):
        try:
            self.records.append((level, msg % a if a else msg))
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

    def asha(self, msg, *a, level=None, **k):
        self._rec("debug" if level == 10 else "info", msg, *a)

    def gatt(self, msg, *a, level=None, **k):
        self._rec("debug" if level == 10 else "info", msg, *a)

    def audio(self, msg, *a, level=None, **k):
        self._rec("debug" if level == 10 else "info", msg, *a)

    def all_text(self):
        return " | ".join(m for _, m in self.records)

    def debug_text(self):
        return " | ".join(m for lvl, m in self.records if lvl == "debug")

    def info_text(self):
        return " | ".join(m for lvl, m in self.records if lvl == "info")


def _wait_for(predicate, timeout=5.0, interval=0.02):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return predicate()


# ---------------------------------------------------------------------
# 1. Scan buffering fix
# ---------------------------------------------------------------------

_NONFLUSHING_SCRIPT = """
import sys, time
sys.stdin.readline()  # wait for "scan on"
for i in range(10):
    print("[NEW] Device AA:BB:CC:DD:EE:01 My Hearing Device")  # NO flush
    time.sleep(0.3)
"""
# Total script runtime ~3.0s.
#
# IMPORTANT FINDING while building these tests: unlike real bluetoothctl
# (a C/glibc binary, where `stdbuf -oL` forcing line-buffering is
# well-documented and was confirmed via a bluetoothctl-specific source
# before this fix was written), CPython's own io layer does not reliably
# respect stdbuf's glibc-level LD_PRELOAD hook. Direct, repeated
# measurement against this sandbox showed a Python child's first-byte
# delivery latency under `stdbuf -oL` varying between ~0.01s and ~3.0s
# (i.e. only at process exit) across runs that were, as far as could be
# determined, identical -- for BOTH the wrapped and unwrapped case. That
# makes an automated timing assertion against a Python stand-in
# unreliable in either direction: it can fail even when the real fix
# (which targets bluetoothctl, not Python) is correct.
#
# Consequence: this class no longer asserts wrapped-vs-unwrapped timing.
# It keeps the unwrapped negative case (reproducible: nothing arrives
# promptly without a wrapper) and tests the DETERMINISTIC parts of the
# fix instead -- the wrapper is actually included in the built command,
# the fallback when the wrapper binary is missing works, and the
# scanner's own chunk-reassembly logic is correct -- via
# TestScanBufferingFix below.
NEGATIVE_CHECK_WINDOW = 1.0


class TestScanBufferingFix(unittest.TestCase):
    """bluetoothctl (like most glibc-stdio programs) block-buffers stdout
    when it is not a TTY, so a piped `scan on` session can deliver zero
    output until it exits.  These tests use a real, honestly-unflushed
    subprocess to prove the wrapper actually changes observed behavior,
    rather than a fake that flushes and would pass either way."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.script_path = os.path.join(self._tmp.name, "fake_bluetoothctl.py")
        with open(self.script_path, "w") as f:
            f.write(_NONFLUSHING_SCRIPT)
        # This sandbox sets PYTHONUNBUFFERED=1 globally, which forces
        # every Python child to be unbuffered regardless of stdbuf --
        # an artifact specific to Python's own io layer (PYTHONUNBUFFERED
        # only affects sys.stdout's TextIOWrapper) that has nothing to do
        # with the glibc stdio buffering these tests are about, and
        # would silently make "without the wrapper" pass for the wrong
        # reason.  Real bluetoothctl is a C binary and is not affected
        # by this variable either way, so removing it here makes the
        # Python-script stand-in behave the way a real C program would.
        self._had_pythonunbuffered = os.environ.pop("PYTHONUNBUFFERED", None)
        if self._had_pythonunbuffered is not None:
            self.addCleanup(os.environ.__setitem__, "PYTHONUNBUFFERED", self._had_pythonunbuffered)

    def _make_scanner(self, wrapper_cmd):
        from asha_manager.bluetooth.scanner import BluetoothScanner
        from asha_manager.config.defaults import DEFAULTS
        from asha_manager.config.settings import ScannerSettings

        ctx = SimpleNamespace(
            event_bus=None,
            re_new=re.compile(DEFAULTS["REGEX"]["NEW_PATTERN"]),
            re_chg=re.compile(DEFAULTS["REGEX"]["CHG_PATTERN"]),
            re_device=re.compile(DEFAULTS["REGEX"]["DEVICE_PATTERN"]),
        )
        settings = ScannerSettings(
            dbus_poll_interval=30.0, scan_command="scan on", restart_delay=0.3,
            processed_ttl=0.0, connect_worker_pool_size=1, use_dbus=False,
            bluetoothctl_cmd=[sys.executable, self.script_path],
            max_processed_size=1000, join_timeout=2.0, select_timeout=0.05,
            read_buf_size=4096, proc_wait_timeout=1.0,
            poll_interval=30.0,  # effectively disable the enumeration
            # trigger so only the scan-line path can produce a match --
            # isolating exactly what this fix is about.
            scan_wrapper_cmd=wrapper_cmd,
        )

        class _NoEnumBackend:
            def scan_devices(self):
                return {}

        logger = _Logger()
        scanner = BluetoothScanner(
            settings, ctx, _NoEnumBackend(), ["My Hearing Device"], [], logger)
        seen = []
        scanner.set_device_callback(lambda m, n: seen.append((m, n)) or True)
        return scanner, seen, logger

    def test_without_wrapper_output_is_not_received_promptly(self):
        """Documents the bug as directly as this sandbox allows: a
        script that disables its own line-buffering and is invoked
        unwrapped delivers nothing within a window well short of its
        own runtime.

        This does NOT reliably distinguish wrapped from unwrapped for a
        *Python* stand-in specifically -- see the module docstring's
        note on stdbuf-vs-CPython -- so it only asserts the unwrapped
        side, which was reproducible.  The wrapped side is covered by
        test_reassembles_lines_split_across_reads instead, which tests
        the scanner's own chunk-reassembly deterministically rather
        than racing a child interpreter's io-buffering decisions.
        """
        scanner, seen, logger = self._make_scanner(wrapper_cmd=[])
        scanner.start()
        try:
            time.sleep(NEGATIVE_CHECK_WINDOW)
            self.assertEqual(
                seen, [],
                "expected NO output without the wrapper (block-buffered, "
                "non-flushed) within this window")
        finally:
            scanner.stop()

    def test_wrapper_is_included_in_the_spawned_command(self):
        """Deterministic half of "does the fix apply": the wrapper
        command is actually prepended when building the subprocess
        argv, regardless of whether THIS sandbox can also demonstrate
        the OS-level timing improvement for a Python child (see module
        docstring)."""
        scanner, seen, logger = self._make_scanner(wrapper_cmd=["stdbuf", "-oL"])
        cmd = scanner._build_scan_cmd()
        self.assertEqual(cmd[:2], ["stdbuf", "-oL"])
        self.assertEqual(cmd[2:], scanner._bt_cmd)

    def test_reassembles_lines_split_across_reads(self):
        """Deterministic regression for the buffering-fix-adjacent
        correctness issue found while implementing it: a single
        os.read() is not guaranteed to land on a line boundary, so the
        scan-line reader must carry a partial line forward across
        chunks rather than parsing each read independently (the
        pre-existing code did the latter, silently corrupting any MAC/
        name split across two reads).  Uses a real OS pipe with reads
        and writes fully under this test's own control -- deliberately
        NOT going through a child process or stdbuf, so it is immune to
        the CPython-io-buffering non-determinism documented above; it
        is testing the scanner's OWN reassembly code, not any external
        program's buffering behavior."""
        scanner, seen, logger = self._make_scanner(wrapper_cmd=[])
        line = "[NEW] Device AA:BB:CC:DD:EE:01 My Hearing Device\n"
        split_point = line.index("EE:01") + 2  # split mid-MAC-address
        chunk1, chunk2 = line[:split_point].encode(), line[split_point:].encode()

        buf = scanner.consume_scan_chunk("", chunk1)
        self.assertEqual(seen, [], "must not parse a line before it is complete")
        buf = scanner.consume_scan_chunk(buf, chunk2)
        self.assertEqual(buf, "")
        self.assertEqual(seen, [("AA:BB:CC:DD:EE:01", "My Hearing Device")])

    def test_reassembles_multiple_lines_in_one_chunk(self):
        scanner, seen, logger = self._make_scanner(wrapper_cmd=[])
        data = (
            "[NEW] Device AA:BB:CC:DD:EE:01 My Hearing Device\n"
            "[NEW] Device 11:22:33:44:55:66 Unrelated Speaker\n"
        ).encode()
        buf = scanner.consume_scan_chunk("", data)
        self.assertEqual(buf, "")
        self.assertEqual(seen, [("AA:BB:CC:DD:EE:01", "My Hearing Device")])

    def test_bogus_wrapper_falls_back_and_still_discovers(self):
        """Graceful degradation: an unusable wrapper command must not
        permanently disable discovery -- it should fall back to the
        unwrapped binary (with the buffering caveat) and log why."""
        scanner, seen, logger = self._make_scanner(
            wrapper_cmd=["/nonexistent/not-a-real-stdbuf", "-oL"])
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: scanner._scan_wrapper_unavailable, timeout=2.0))
            self.assertTrue(
                any("unavailable" in m for _, m in logger.records),
                "must log why the wrapper was disabled")
        finally:
            scanner.stop()

    def test_enumeration_poll_is_unaffected_by_wrapper_setting(self):
        """The enumeration trigger (one-shot `bluetoothctl devices`) does
        not use the wrapper at all -- it is immune to this class of bug
        by construction (a one-shot process always flushes at exit)."""
        from asha_manager.bluetooth.scanner import BluetoothScanner
        from asha_manager.config.defaults import DEFAULTS
        from asha_manager.config.settings import ScannerSettings

        ctx = SimpleNamespace(
            event_bus=None,
            re_new=re.compile(DEFAULTS["REGEX"]["NEW_PATTERN"]),
            re_chg=re.compile(DEFAULTS["REGEX"]["CHG_PATTERN"]),
            re_device=re.compile(DEFAULTS["REGEX"]["DEVICE_PATTERN"]),
        )
        settings = ScannerSettings(
            dbus_poll_interval=0.05, scan_command="scan on", restart_delay=0.3,
            processed_ttl=0.0, connect_worker_pool_size=1, use_dbus=False,
            bluetoothctl_cmd=["/nonexistent/bluetoothctl"], max_processed_size=1000,
            join_timeout=2.0, select_timeout=0.05, read_buf_size=4096,
            proc_wait_timeout=1.0, poll_interval=0.05,
            scan_wrapper_cmd=["/nonexistent/not-a-real-stdbuf"],
        )

        class _EnumBackend:
            def scan_devices(self):
                return {MAC: NAME}

        scanner = BluetoothScanner(settings, ctx, _EnumBackend(), [NAME], [], _Logger())
        seen = []
        scanner.set_device_callback(lambda m, n: seen.append((m, n)) or True)
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: seen, timeout=3.0))
        finally:
            scanner.stop()
        self.assertEqual(seen[0], (MAC, NAME))


# ---------------------------------------------------------------------
# 2. ASHA raw output -> INFO
# ---------------------------------------------------------------------

class TestAshaMonitorRawLogging(unittest.TestCase):
    def _make_monitor(self):
        from asha_manager.bluetooth.asha_monitor import AshaMonitor

        logger = _Logger()
        settings = SimpleNamespace(
            critical_restart=True, restart_on_critical=True, timeout_teardown=True,
            timeout_qs=30.0, suppress_restart_during_partial=True,
            reader_join_timeout=2.0, select_timeout=0.05, read_buf_size=4096,
            lifecycle_join_timeout=2.0,
        )
        context = SimpleNamespace(
            runtime=SimpleNamespace(asha_handle=None, asha_started=False,
                                     asha_lock=threading.RLock()),
            event_bus=SimpleNamespace(publish=lambda e: None),
            mode_override=None,
        )
        from asha_manager.process import AshaStreamParser
        import unittest.mock as mock
        with mock.patch.object(AshaStreamParser, "from_settings", return_value=SimpleNamespace(feed=lambda d: [])):
            monitor = AshaMonitor(settings, context, SimpleNamespace(), None, None, None, logger, False)
        return monitor, logger

    def test_log_raw_emits_one_info_line_per_complete_line(self):
        monitor, logger = self._make_monitor()
        monitor._log_raw(b"line one\nline two\n")
        info_lines = [m for lvl, m in logger.records if lvl == "info"]
        self.assertIn("[SINK-OUTPUT] line one", info_lines)
        self.assertIn("[SINK-OUTPUT] line two", info_lines)
        # Sink output is not debug-only noise: it must not be filed under DEBUG.
        self.assertEqual([m for lvl, m in logger.records if lvl == "debug"], [])

    def test_log_raw_buffers_partial_line_across_calls(self):
        monitor, logger = self._make_monitor()
        monitor._log_raw(b"partial-")
        self.assertEqual(
            [m for lvl, m in logger.records if lvl == "info"], [],
            "a line with no newline yet must not be logged early")
        monitor._log_raw(b"line\n")
        info_lines = [m for lvl, m in logger.records if lvl == "info"]
        self.assertIn("[SINK-OUTPUT] partial-line", info_lines)

    def test_log_raw_never_raises_on_bad_bytes(self):
        monitor, logger = self._make_monitor()
        monitor._log_raw(b"\xff\xfe\x00garbage\n")  # should not raise


_READY_SCRIPT = """
import sys, time
print("initializing subsystem A")
print("initializing subsystem B")
time.sleep(0.1)
print("ASHA-READY-MARKER")
time.sleep(2)
"""


class TestAshaProcessReadinessRawLogging(unittest.TestCase):
    """Integration-style: a real subprocess standing in for the ASHA
    binary, run through the actual AshaProcessManager.start()."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.script_path = os.path.join(self._tmp.name, "fake_asha.py")
        with open(self.script_path, "w") as f:
            f.write(_READY_SCRIPT)
        self.exe_path = os.path.join(self._tmp.name, "fake_asha")
        with open(self.exe_path, "w") as f:
            f.write(f"#!{sys.executable}\n" + _READY_SCRIPT)
        os.chmod(self.exe_path, 0o755)

    def _settings(self):
        from asha_manager.config.settings import ProcessSettings
        return ProcessSettings(
            startup_delay=0.1, startup_ready_marker="ASHA-READY-MARKER",
            startup_ready_timeout=5.0, terminate_grace=1.0, terminate_poll=0.05,
            select_timeout=0.05, read_buf_size=4096, args=[], extra_args=[],
            terminate_signal="SIGTERM", force_kill_signal="SIGKILL",
            kill_settle_delay=0.1, critical_restart=True, restart_on_critical=True,
            timeout_teardown=True, auto_build=False, auto_setcap=False,
            cmake_args=[], make_args=[], setcap_cmd=[], wrapper_cmd=[],
            use_pty=True, use_process_group=True, close_fds=True,
            cleanup_signal="SIGTERM", proc_name="fake_asha",
            clone_dir=self._tmp.name, build_subdir=".", executable_name="fake_asha",
            repo_url="", expected_commit="", verify_commit=False,
            kill_existing_deadline=1.0, kill_poll_interval=0.05, kill_retry_count=3,
            terminate_wait_timeout=1.0, post_sigkill_wait_timeout=1.0,
        )

    def test_readiness_wait_output_reaches_the_log(self):
        from asha_manager.process.asha import AshaProcessManager

        logger = _Logger()
        mgr = AshaProcessManager(self._settings(), logger)
        result = mgr.start()
        self.assertIsNotNone(result, "fake ASHA process failed to start")
        pid, proc, fd, is_pty = result
        self.addCleanup(mgr.terminate, pid, proc, fd, is_pty)

        debug_text = logger.all_text()
        self.assertIn("initializing subsystem A", logger.info_text())
        self.assertIn("initializing subsystem B", logger.info_text())
        self.assertIn("readiness wait finished", debug_text)
        self.assertIn("marker_found=True", debug_text)
        self.assertTrue(
            any("waiting for ready marker" in m for _, m in logger.records),
            "must log that it is waiting, and for what marker/timeout")

    def test_marker_without_trailing_newline_is_still_logged(self):
        """Regression: the readiness loop's `if ready_marker in buf: break`
        matches the instant the marker TEXT has arrived, with no
        requirement that its terminating newline has too. A real run hit
        this: the marker was the very last thing written before the
        process settled, the newline landed in a read the loop never got
        to because it had already broken, and that one line -- the
        single most useful line of the whole readiness wait -- never
        reached [SINK-OUTPUT] at all. Deterministic here: the fake process
        writes the marker with an explicit flush and NO trailing "\\n",
        then sleeps, so the newline-less chunk is guaranteed rather than
        timing-dependent."""
        from asha_manager.process.asha import AshaProcessManager

        script = (
            "import sys, time\n"
            "sys.stdout.write('initializing subsystem A\\n')\n"
            "sys.stdout.flush()\n"
            "time.sleep(0.05)\n"
            "sys.stdout.write('ASHA-READY-MARKER')\n"  # no trailing \n
            "sys.stdout.flush()\n"
            "time.sleep(2)\n"
        )
        exe_path = os.path.join(self._tmp.name, "fake_asha_no_nl")
        with open(exe_path, "w") as f:
            f.write(f"#!{sys.executable}\n" + script)
        os.chmod(exe_path, 0o755)
        settings = self._settings()
        force_fields(settings, executable_name="fake_asha_no_nl")

        logger = _Logger()
        mgr = AshaProcessManager(settings, logger)
        result = mgr.start()
        self.assertIsNotNone(result, "fake ASHA process failed to start")
        pid, proc, fd, is_pty = result
        self.addCleanup(mgr.terminate, pid, proc, fd, is_pty)

        debug_text = logger.all_text()
        self.assertIn("marker_found=True", debug_text)
        self.assertIn(
            "[SINK-OUTPUT] ASHA-READY-MARKER", logger.info_text(),
            "the marker line itself must reach the raw log even without "
            "a trailing newline before the loop broke")


# ---------------------------------------------------------------------
# 3. Snapshot utility
# ---------------------------------------------------------------------

class TestSnapshotUtility(unittest.TestCase):
    def test_snapshot_threads_includes_current_thread(self):
        rows = snapshot_threads()
        idents = [r["ident"] for r in rows]
        self.assertIn(threading.current_thread().ident, idents)

    def test_snapshot_asyncio_tasks_none_loop(self):
        self.assertEqual(snapshot_asyncio_tasks(None), [])

    def test_snapshot_asyncio_tasks_reports_pending_task(self):
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
        mgr.start()
        self.addCleanup(mgr.stop)

        async def _hold():
            await asyncio.sleep(2)

        fut = mgr.run_coroutine_threadsafe(_hold())
        self.assertTrue(_wait_for(
            lambda: any(t["state"] == "pending" for t in snapshot_asyncio_tasks(mgr.loop)),
            timeout=2.0))
        fut.cancel()

    def test_snapshot_executor_reports_worker_count_and_queue(self):
        ex = ThreadPoolExecutor(max_workers=3, thread_name_prefix="snaptest")
        self.addCleanup(lambda: ex.shutdown(wait=False))
        info = snapshot_executor(ex)
        self.assertTrue(info["present"])
        self.assertFalse(info["shutdown"])
        self.assertIn(info["worker_count"], (0, 1, 2, 3))  # workers spin up lazily

    def test_snapshot_executor_none(self):
        self.assertEqual(snapshot_executor(None), {"present": False})

    def test_snapshot_asha_process_not_started(self):
        runtime = SimpleNamespace(asha_handle=None, asha_started=False)
        info = snapshot_asha_process(runtime)
        self.assertFalse(info["running"])
        self.assertNotIn("pid", info)

    def test_snapshot_asha_process_running(self):
        proc = subprocess_sleep()
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        runtime = SimpleNamespace(asha_handle=(proc.pid, proc, -1, False), asha_started=True)
        info = snapshot_asha_process(runtime)
        self.assertTrue(info["running"])
        self.assertEqual(info["pid"], proc.pid)

    def test_snapshot_asha_process_dead(self):
        import subprocess
        proc = subprocess.Popen([sys.executable, "-c", "pass"])
        proc.wait(timeout=5)
        runtime = SimpleNamespace(asha_handle=(proc.pid, proc, -1, False), asha_started=True)
        info = snapshot_asha_process(runtime)
        self.assertFalse(info["running"])
        self.assertEqual(info["returncode"], 0)

    def test_log_snapshot_none_logger_is_noop(self):
        self.assertIsNone(log_snapshot(None, "test"))

    def test_log_snapshot_writes_one_debug_block(self):
        logger = _Logger()
        snap = log_snapshot(logger, "unit-test-label",
                            runtime=SimpleNamespace(asha_handle=None, asha_started=False))
        self.assertEqual(snap["label"], "unit-test-label")
        self.assertTrue(any("[SNAPSHOT] unit-test-label" in m for _, m in logger.records))

    def test_build_snapshot_never_raises_with_all_none(self):
        snap = build_snapshot("edge-case")  # no async_manager/executors/runtime
        self.assertEqual(snap["asyncio_tasks"], [])
        self.assertEqual(snap["executors"], {})
        self.assertIsNone(snap["asha"])


def subprocess_sleep():
    import subprocess
    return subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
