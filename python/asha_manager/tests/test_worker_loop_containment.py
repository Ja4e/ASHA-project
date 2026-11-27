"""Worker-loop containment: an escaped exception must not end a long-lived thread.

Review finding: HealthMonitor._loop and ProcessLockManager._flush_worker ran
their bodies without a guard, so a single unexpected exception ended the
thread silently (health reporting / state persistence stopped with no log
line).  These tests inject a failure into each loop body and assert the loop
survives it and reports it.
"""
import threading
from unittest.mock import Mock, patch

from asha_manager.config.settings import HealthMonitorSettings
from asha_manager.core import lock as lock_module
from asha_manager.core.health import HealthMonitor
from test_configuration_rewiring import config, bootstrap_settings


def _monitor():
    return HealthMonitor(HealthMonitorSettings(0.01, 1.0), Mock(), Mock(), Mock(), Mock(), Mock(), Mock())


def test_health_loop_survives_collect_failure_and_reports_once_per_streak():
    monitor = _monitor()
    stop = threading.Event()
    calls = []

    def collect():
        calls.append(len(calls))
        if len(calls) == 4:
            stop.set()
        if len(calls) <= 3:
            raise RuntimeError("boom %d" % len(calls))

    monitor._collect = collect
    monitor._loop(stop)                       # returns only because stop is set

    assert len(calls) == 4                    # kept running after three failures
    assert monitor.logger.warning.call_count == 1       # one WARNING per streak
    assert monitor.logger.warning.call_args.kwargs.get("exc_info") is True
    assert monitor.logger.debug.call_count == 2          # repeats demoted


def test_health_loop_rearms_warning_after_recovery():
    monitor = _monitor()
    stop = threading.Event()
    outcomes = iter([RuntimeError("a"), None, RuntimeError("b")])

    def collect():
        try:
            outcome = next(outcomes)
        except StopIteration:
            stop.set()
            return
        if outcome is not None:
            raise outcome

    monitor._collect = collect
    monitor._loop(stop)
    assert monitor.logger.warning.call_count == 2        # a new streak warns again


def _lock_manager(tmp_path):
    settings = bootstrap_settings('lock_settings', config())
    with patch.dict('os.environ', {}, clear=True), patch.object(lock_module.atexit, 'register'):
        return lock_module.ProcessLockManager(str(tmp_path / 'asha.lock'),
                                              str(tmp_path / 'asha.state'),
                                              settings, Mock())


def test_flush_worker_survives_unexpected_write_error(tmp_path):
    manager = _lock_manager(tmp_path)
    manager._held = True
    manager._dirty = True
    manager._flush_delay = 0.0
    calls = []

    def write_state():
        calls.append(1)
        if len(calls) == 1:
            raise RuntimeError("unexpected")
        manager._held = False                  # ends the loop on the next pass

    manager._write_state = write_state
    worker = threading.Thread(target=manager._flush_worker, daemon=True)
    worker.start()
    worker.join(timeout=5)

    assert not worker.is_alive()
    assert len(calls) == 2                     # retried after the failure
    manager.logger.error.assert_called_once()
    assert manager.logger.error.call_args.kwargs.get("exc_info") is True
