"""Regression pins for the 2026-10-17 code sweep (two confirmed defects)."""
import json
import os
import subprocess
import sys
import tempfile
import time
from unittest.mock import Mock, patch

import pytest

import test_asha_lifecycle as lifecycle
from asha_manager.core import lock as lock_module
from test_lock_persistence_profile import make as make_lock


# ---- lock: a local acquire error is not "another instance holds the lock" ----
def test_non_contention_acquire_failure_is_logged_and_never_signals_stale_pid(tmp_path):
    victim = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    try:
        state = tmp_path / "state.json"
        state.write_text(json.dumps({"pid": victim.pid}), encoding="utf-8")
        _, _, owner = make_lock({"LOCK": {"GUI_REOPEN_SIGNAL": "SIGUSR1"}})
        owner._lock_path = str(tmp_path / "missing_dir" / "lock")   # ENOENT, nobody holds a lock
        owner._state_path = str(state)
        owner._read_old_state = lock_module.ProcessLockManager._read_old_state.__get__(owner)
        with patch.dict("os.environ", {}, clear=True):
            assert owner.acquire() is False
        owner.logger.error.assert_called_once()
        assert "not lock contention" in owner.logger.error.call_args.args[0]
        with patch.object(lock_module.os, "kill") as kill:
            assert owner.request_gui_reopen() is False
        kill.assert_not_called()
    finally:
        victim.kill()
        victim.wait()


def test_contended_acquire_failure_still_signals_holder(tmp_path):
    _, _, owner = make_lock({"LOCK": {"GUI_REOPEN_SIGNAL": "SIGUSR1"}})
    lock_file = tmp_path / "lock"
    holder_fd = os.open(str(lock_file), os.O_CREAT | os.O_RDWR, 0o600)
    import fcntl
    fcntl.flock(holder_fd, fcntl.LOCK_EX)
    try:
        owner._lock_path = str(lock_file)
        owner._read_old_state = Mock(return_value={"pid": 4242})
        with patch.dict("os.environ", {}, clear=True):
            assert owner.acquire() is False
        owner.logger.error.assert_not_called()
        with patch.object(lock_module.os, "kill") as kill:
            assert owner.request_gui_reopen() is True
        assert kill.call_count == 1 and kill.call_args.args[0] == 4242
    finally:
        os.close(holder_fd)


@pytest.mark.parametrize("bad", [-1, 0, 1, True, "12", 3.5, None, [7]])
def test_gui_reopen_refuses_unsignalable_state_file_pids(bad):
    _, _, owner = make_lock({"LOCK": {"GUI_REOPEN_SIGNAL": "SIGUSR1"}})
    owner._read_old_state = Mock(return_value={"pid": bad})
    with patch.object(lock_module.os, "kill") as kill:
        assert owner.request_gui_reopen() is False
    kill.assert_not_called()


# ---- ASHA reader: final shutdown output survives a delayed reader ----
_STALLED_READER_SCRIPT = r'''
import signal, sys, time
def _on_int(sig, frm):
    print("FINAL-A first shutdown line", flush=True)
    time.sleep(0.10)
    print("FINAL-B second shutdown line", flush=True)
    print("FINAL-C third shutdown line", flush=True)
    sys.exit(0)
signal.signal(signal.SIGINT, _on_int)
print("Properties read callback", flush=True)
while True:
    time.sleep(0.05)
'''


def test_graceful_stop_waits_for_delayed_reader_to_drain_final_output():
    with tempfile.TemporaryDirectory() as tmp:
        logger = lifecycle._Logger()
        env = lifecycle._LifecycleEnv(_STALLED_READER_SCRIPT, persist_on_exit=False,
                                      tmpdir=tmp, logger=logger)
        try:
            env.start_child()
            env.start_reader()
            assert lifecycle._wait_for(lambda: logger.find("Properties read callback"))
            mon = env.monitor
            original = mon._log_raw
            stalled = {"done": False}

            def stalled_log_raw(data):
                # A log sink that stalls once after shutdown began: the child
                # exits while the reader is still inside its first read.
                if mon._shutdown_requested and not stalled["done"]:
                    stalled["done"] = True
                    time.sleep(0.5)
                return original(data)

            mon._log_raw = stalled_log_raw
            mon.begin_shutdown()
            mon.stop()
            for marker in ("FINAL-A", "FINAL-B", "FINAL-C"):
                assert logger.find("[SINK-OUTPUT] " + marker), marker + " lost at shutdown"
        finally:
            env.cleanup()


# ---- config: ASHA_CONTROL UUID grammar must fail validation, not wiring ----
@pytest.mark.parametrize("key,value", [
    ("CONTROL_ID", "not-a-uuid"), ("CONTROL_ID", ""), ("CONTROL_ID", "0x1234"),
    ("AUDIO_STATUS_ID", "x"), ("AUDIO_STATUS_ID", ""),
])
def test_malformed_asha_control_uuid_is_a_validation_error_not_a_wiring_traceback(key, value):
    from asha_manager.cli import build_cli_parser
    from asha_manager.config.defaults import DEFAULTS
    from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
    from asha_manager.config.schema import CONFIG_SCHEMA
    cli = vars(build_cli_parser().parse_args([]))
    file_data = {"ASHA_CONTROL": {key: value}}
    file_errors, warnings = ConfigValidator.file_diagnostics(file_data)
    config = ConfigResolver(ConfigLoader(cli, file_data=file_data), DEFAULTS)
    errors = ConfigValidator.validate(config, CONFIG_SCHEMA,
                                      _precomputed_diagnostics=(file_errors, warnings))
    assert any("ASHA_CONTROL." + key in e and "UUID" in e for e in errors), errors
    # reported exactly once (no duplicate from the schema loop)
    assert sum(("ASHA_CONTROL." + key) in e for e in errors) == 1, errors


def test_default_asha_control_uuids_still_validate():
    from asha_manager.cli import build_cli_parser
    from asha_manager.config.defaults import DEFAULTS
    from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
    from asha_manager.config.schema import CONFIG_SCHEMA
    cli = vars(build_cli_parser().parse_args([]))
    config = ConfigResolver(ConfigLoader(cli, file_data={}), DEFAULTS)
    assert ConfigValidator.validate(config, CONFIG_SCHEMA,
                                    _precomputed_diagnostics=([], [])) == []


# ---- config save: symlinked config stays a link; file mode is preserved ----
def _latency_settings(path):
    import dataclasses
    from asha_manager.config.settings import LatencyPersistenceSettings
    return dataclasses.replace(LatencyPersistenceSettings(), enabled=True,
                               config_path=str(path), config_lock=True)


def test_latency_save_writes_through_a_symlinked_config(tmp_path):
    from asha_manager.config.config_save import save_latencies_to_config
    real_dir = tmp_path / "dotfiles"
    real_dir.mkdir()
    real = real_dir / "config.json"
    real.write_text(json.dumps({"AUDIO": {"LAT1": 1}, "PRIMARY_DEVICES": ["A"]}), encoding="utf-8")
    link = tmp_path / "config.json"
    os.symlink(real, link)
    assert save_latencies_to_config(_latency_settings(link), Mock(), 111, 222) is True
    assert os.path.islink(link), "the symlink must not be replaced by a regular file"
    saved = json.loads(real.read_text(encoding="utf-8"))
    assert saved["AUDIO"] == {"LATENCY": {"LAT1": 111, "LAT2": 222}}
    assert saved["PRIMARY_DEVICES"] == ["A"]


def test_latency_save_preserves_restrictive_file_mode(tmp_path):
    import stat
    from asha_manager.config.config_save import save_latencies_to_config
    cfg = tmp_path / "config.json"
    cfg.write_text(json.dumps({"AUDIO": {}}), encoding="utf-8")
    os.chmod(cfg, 0o600)
    assert save_latencies_to_config(_latency_settings(cfg), Mock(), 5, 6) is True
    assert stat.S_IMODE(os.stat(cfg).st_mode) == 0o600


# ---- connection monitor: one failing check must not hide other devices ----
def test_failing_check_for_one_device_does_not_starve_the_others():
    from asha_manager.bluetooth.connection_monitor import ConnectionMonitor
    from asha_manager.config.settings import ConnectionMonitorSettings
    import dataclasses
    settings = dataclasses.replace(ConnectionMonitorSettings(), check_ttl=0.0, active_sleep=0.02,
                                   idle_sleep=0.02, loss_confirmation_checks=1)
    first, second = "AA:AA:AA:AA:AA:AA", "BB:BB:BB:BB:BB:BB"
    manager = Mock()
    manager.list_connected.return_value = [(first, "left", "primary"), (second, "right", "secondary")]
    manager.primary_count.return_value = manager.secondary_count.return_value = 1
    backend = Mock()

    def is_connected(mac):
        if mac == first:
            raise TimeoutError("D-Bus call timed out")
        return False                      # the second device really disconnected
    backend.is_connected.side_effect = is_connected
    bus = Mock()
    monitor = ConnectionMonitor(settings, backend, manager, bus, Mock())
    monitor.start()
    try:
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline and not bus.publish.called:
            time.sleep(0.01)
    finally:
        monitor.stop()
    published = [c.args[0] for c in bus.publish.call_args_list]
    assert [e.mac for e in published] == [second], published
    removed = [c.args[0] for c in manager.remove.call_args_list]
    assert removed == [second], "an unknown (raised) check must never remove the device"


# ---- connector: a timed-out in-flight attempt must be cancelled, not abandoned ----
def test_inflight_attempt_timeout_cancels_the_coroutine_after_removal():
    import asyncio
    import threading
    from asha_manager.bluetooth.connector import BluetoothConnector
    from asha_manager.core.async_loop import AsyncEventLoopManager

    connector = object.__new__(BluetoothConnector)
    manager = AsyncEventLoopManager(join_timeout=3.0, executor_join_timeout=1.0,
                                    task_cancel_drain_timeout=1.0)
    manager.start()
    try:
        connector._async_manager = manager
        connector._inflight_lock = threading.Lock()
        connector._inflight_futures = set()
        connector._inflight_by_mac = {}
        connector._shutdown_pending = False
        connector._connect_attempt_timeout = 0.2
        connector._async_timeout_buffer = 0.1
        connector.logger = Mock()
        seen_cancelled_at_removal = []
        connector._remove_failed_connection = lambda mac, future=None: seen_cancelled_at_removal.append(
            future.cancelled())
        state = {"finished": False, "cancelled": False}

        async def attempt():
            try:
                await asyncio.sleep(1.5)
                state["finished"] = True
                return True
            except asyncio.CancelledError:
                state["cancelled"] = True
                raise

        assert connector._run_inflight_attempt("AA:BB:CC:DD:EE:FF", attempt()) is False
        # removal must still run (it skips cancelled futures) ...
        assert seen_cancelled_at_removal == [False]
        # ... and the attempt must then be stopped instead of running on untracked
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline and not state["cancelled"]:
            time.sleep(0.01)
        assert state == {"finished": False, "cancelled": True}
    finally:
        manager.stop()
