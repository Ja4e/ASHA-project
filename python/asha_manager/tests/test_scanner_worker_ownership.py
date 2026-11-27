"""Scanner lifecycle ownership with fake workers/pool/proxy, no Bluetooth I/O."""
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import scanner as module
from test_scanner_profiles import make


def workers(m):
    scan=Mock();enum=Mock()
    scan.is_alive.return_value=True;enum.is_alive.return_value=True
    m._scan_thread=scan;m._enumerate_thread=enum
    return scan,enum


def test_timed_out_workers_remain_owned_and_restart_is_refused_before_discovery():
    _,m,_=make(native=True);scan,enum=workers(m)
    assert m.stop(permanent=False) is False
    assert m._scan_thread is scan and m._enumerate_thread is enum
    assert m._scan_stop.is_set()
    with patch.object(module.threading,'Thread') as thread:
        assert m.start() is False
    thread.assert_not_called();m.backend._proxy.start_scan.assert_not_called()
    assert m.logger.warning.call_count==3


def test_join_completion_clears_only_finished_workers():
    _,m,_=make();scan,enum=workers(m);enum.is_alive.return_value=False
    assert m.stop(permanent=False) is False
    assert m._enumerate_thread is None and m._scan_thread is scan
    scan.is_alive.return_value=False
    assert m.stop(permanent=False) is True
    assert m._scan_thread is None
    m._connect_pool.shutdown.assert_not_called()


def test_partial_stop_then_restart_uses_existing_pool():
    _,m,_=make();scan,enum=workers(m)
    scan.is_alive.return_value=False;enum.is_alive.return_value=False
    assert m.stop(permanent=False) is True
    pool=m._connect_pool
    with patch.object(module.threading,'Thread') as factory:
        assert m.start() is True
        assert factory.call_count==2
    assert m._connect_pool is pool and not m._scan_stop.is_set()
    pool.shutdown.assert_not_called()


def test_duplicate_start_refuses_second_native_discovery_and_threads():
    _,m,_=make(native=True)
    with patch.object(module.threading,'Thread') as factory:
        factory.return_value.is_alive.return_value=True
        assert m.start() is True
        assert m.start() is False
    factory.assert_called_once();m.backend._proxy.start_scan.assert_called_once()


def test_self_stop_does_not_join_its_own_worker():
    _,m,_=make();scan,enum=workers(m);enum.is_alive.return_value=False
    with patch.object(module.threading,'current_thread',return_value=scan):
        assert m.stop(permanent=False) is False
    scan.join.assert_not_called();enum.join.assert_called_once()
    assert m._scan_thread is scan and m._enumerate_thread is None


def test_join_is_outside_lock_and_stop_barrier_refuses_reentrant_restart():
    _,m,_=make();scan,enum=workers(m)
    def join(**kwargs):
        assert m._lifecycle_lock.acquire(blocking=False);m._lifecycle_lock.release()
        assert m.start() is False
        scan.is_alive.return_value=False
    scan.join.side_effect=join;enum.is_alive.return_value=False
    assert m.stop(permanent=False) is True
    assert not m._stop_in_progress


def test_permanent_escalation_during_partial_stop_is_not_lost():
    _,m,_=make();scan,enum=workers(m)
    def join(**kwargs):
        assert m.stop(permanent=True) is False
        scan.is_alive.return_value=False
    scan.join.side_effect=join;enum.is_alive.return_value=False
    assert m.stop(permanent=False) is True
    m._connect_pool.shutdown.assert_called_once_with(wait=False,cancel_futures=True)
    with patch.object(module.threading,'Thread') as thread:assert not m.start()
    thread.assert_not_called()


def test_permanent_stop_closes_pool_once_even_when_workers_time_out():
    _,m,_=make();scan,enum=workers(m)
    assert m.stop() is False
    assert m.stop() is False
    m._connect_pool.shutdown.assert_called_once_with(wait=False,cancel_futures=True)
    assert m._scan_thread is scan and m._enumerate_thread is enum
    assert m._permanent_stop and m._pool_shutdown


def test_second_worker_start_failure_retains_first_and_requests_cancellation():
    _,m,_=make();first=Mock();second=Mock();first.is_alive.return_value=True
    second.start.side_effect=RuntimeError('start failed')
    with patch.object(module.threading,'Thread',side_effect=[first,second]):
        with pytest.raises(RuntimeError,match='start failed'):m.start()
    assert m._enumerate_thread is first and m._scan_thread is None
    assert m._scan_stop.is_set()
    with patch.object(module.threading,'Thread') as factory:assert not m.start()
    factory.assert_not_called()
    first.is_alive.return_value=False
    assert m.stop(permanent=False) is True


@pytest.mark.parametrize('construction_failure',[False,True])
def test_native_start_failure_rolls_back_discovery(construction_failure):
    _,m,_=make(native=True);worker=Mock();worker.start.side_effect=RuntimeError('start failed')
    with patch.object(module.threading,'Thread',return_value=worker,
                      side_effect=RuntimeError('construction failed') if construction_failure else None):
        with pytest.raises(RuntimeError):m.start()
    m.backend._proxy.start_scan.assert_called_once();m.backend._proxy.stop_scan.assert_called_once()
    assert m._enumerate_thread is None and m._scan_stop.is_set()


def test_pool_shutdown_failure_retains_terminal_gate_and_allows_cleanup_retry():
    _,m,_=make();m._connect_pool.shutdown.side_effect=[RuntimeError('pool failed'),None]
    with pytest.raises(RuntimeError,match='pool failed'):m.stop()
    assert not m._stop_in_progress and m._permanent_stop and not m._pool_shutdown
    assert not m.start()
    assert m.stop() is True and m._pool_shutdown


def test_proxy_stop_failure_does_not_skip_pool_cleanup_or_claim_radio_success():
    _,m,_=make(native=True);m.backend._proxy.stop_scan.side_effect=RuntimeError('unknown')
    assert m.stop() is True  # producer completion only, not radio-success proof
    m.logger.warning.assert_called_once()
    m._connect_pool.shutdown.assert_called_once()
    assert not m._stop_in_progress


def test_start_after_permanent_stop_refused_even_without_existing_workers():
    _,m,_=make();assert m.stop() is True
    with patch.object(module.threading,'Thread') as factory:assert not m.start()
    factory.assert_not_called()


def test_late_dispatch_after_observed_stop_does_not_reach_pool_or_bookkeeping():
    _,m,_=make();m.stop(permanent=False)
    m._maybe_dispatch('AA:BB:CC:DD:EE:FF','target')
    m._connect_pool.submit.assert_not_called()
    assert not m._processed

