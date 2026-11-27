"""Health policy and worker ownership with mocked threads and health providers."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import threading

import pytest
from asha_manager.config.settings import HealthMonitorSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.health import HealthMonitor
from test_configuration_rewiring import config, bootstrap_settings

KEYS=('APP.HEALTH_CHECK_INTERVAL','APP.HEALTH_JOIN_TIMEOUT')

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(values=None):
    cfg=config({'APP':values or {}})
    settings=bootstrap_settings('health_settings',cfg)
    runtime=SimpleNamespace(asha_started=True,devices={'one':1},get_latencies=lambda:(30,40))
    m=HealthMonitor(settings,Mock(),runtime,Mock(),Mock(),Mock(),Mock())
    return cfg,m


def test_interval_reaches_wait_and_actual_collection_without_source_reread():
    cfg,m=make({'HEALTH_CHECK_INTERVAL':.125})
    cfg._loader._file_data['APP']['HEALTH_CHECK_INTERVAL']=99.
    event=Mock();event.wait.side_effect=[False,True]
    m._loop(event)
    assert [c.args for c in event.wait.call_args_list]==[(.125,),(.125,)]
    m.lock_manager.health.assert_called_once();m.audio_combiner.health.assert_called_once()
    m.bluetooth_pool.health.assert_called_once()
    report=m.logger.debug.call_args.kwargs['extra']
    assert report['runtime']=={'asha_started':True,'lats':(30,40),'devices':1}


@pytest.mark.parametrize('interval',[0.,-1.,-30.])
def test_nonpositive_interval_preserves_disabled_service(interval):
    _,m=make({'HEALTH_CHECK_INTERVAL':interval})
    with patch('asha_manager.core.health.threading.Thread') as thread:
        assert m.start() is False
        assert m.stop() is True
    thread.assert_not_called()


def test_join_budget_reaches_real_stop_and_timeout_retains_ownership():
    cfg,m=make({'HEALTH_JOIN_TIMEOUT':.27})
    cfg._loader._file_data['APP']['HEALTH_JOIN_TIMEOUT']=99.
    worker=Mock();worker.is_alive.return_value=True;m._thread=worker
    assert m.stop() is False
    worker.join.assert_called_once_with(timeout=.27)
    assert m._thread is worker and m._stop.is_set()
    with patch('asha_manager.core.health.threading.Thread') as thread:
        assert m.start() is False
    thread.assert_not_called();m.logger.warning.assert_called_once()


def test_zero_join_is_nonblocking_not_exit_proof():
    _,m=make({'HEALTH_JOIN_TIMEOUT':0.})
    worker=Mock();worker.is_alive.return_value=True;m._thread=worker
    assert m.stop() is False
    worker.join.assert_called_once_with(timeout=0.)
    assert m._thread is worker


def test_duplicate_start_refused_then_stopped_worker_can_be_restarted():
    _,m=make();first=Mock();second=Mock();first.is_alive.return_value=True
    with patch('asha_manager.core.health.threading.Thread',side_effect=[first,second]) as factory:
        assert m.start() is True
        event1=m._stop
        assert m.start() is False
        assert factory.call_count==1
        first.is_alive.return_value=False
        assert m.stop() is True
        assert m._thread is None
        assert m.start() is True
        assert m._stop is not event1
        assert event1.is_set() and not m._stop.is_set()
    assert factory.call_args_list[0].kwargs['args']==(event1,)
    assert factory.call_args_list[1].kwargs['args']==(m._stop,)
    first.start.assert_called_once();second.start.assert_called_once()


def test_old_worker_uses_own_stop_event_not_new_session_event():
    _,m=make();old=Mock();old.wait.return_value=True
    m._stop=Mock();m._collect=Mock()
    m._loop(old)
    old.wait.assert_called_once_with(m.settings.interval)
    m._stop.wait.assert_not_called();m._collect.assert_not_called()


def test_self_stop_requests_cancellation_without_self_join():
    _,m=make();worker=Mock();m._thread=worker
    with patch('asha_manager.core.health.threading.current_thread',return_value=worker):
        assert m.stop() is False
    assert m._stop.is_set() and m._thread is worker
    worker.join.assert_not_called()


def test_join_is_outside_lock_and_old_stop_cannot_clear_new_worker():
    _,m=make();old=Mock();new=Mock();old.is_alive.return_value=False;m._thread=old
    def join(**kwargs):
        assert m._lifecycle_lock.acquire(blocking=False)
        m._lifecycle_lock.release()
        with patch('asha_manager.core.health.threading.Thread',return_value=new):
            assert m.start() is True
    old.join.side_effect=join
    assert m.stop() is True
    assert m._thread is new and not m._stop.is_set()


def test_start_failure_clears_unstarted_worker_and_allows_retry():
    _,m=make();failed=Mock();failed.start.side_effect=RuntimeError('no thread');ok=Mock()
    with patch('asha_manager.core.health.threading.Thread',side_effect=[failed,ok]):
        with pytest.raises(RuntimeError,match='no thread'):m.start()
        assert m._thread is None and m._stop.is_set()
        assert m.start() is True
    assert m._thread is ok


def test_direct_source_is_copied_and_reconstruction_applies_changes():
    source=SimpleNamespace(interval=.12,join_timeout=.23)
    args=[Mock() for _ in range(6)]
    m=HealthMonitor(source,*args)
    source.interval=7.;source.join_timeout=8.
    assert m.settings==HealthMonitorSettings(.12,.23)
    with pytest.raises(FrozenInstanceError):m.settings.interval=2.
    assert HealthMonitor(source,*args).settings==HealthMonitorSettings(7.,8.)


@pytest.mark.parametrize('key,value',[(k,v) for k in KEYS for v in ('nan','inf',True,'bad',threading.TIMEOUT_MAX*2)] + [('APP.HEALTH_JOIN_TIMEOUT',-1.)])
def test_invalid_profile_rejected_before_event_or_worker_creation(key,value):
    cfg=config({'APP':{key.split('.')[1]:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch('asha_manager.core.health.threading.Thread') as thread:
        with pytest.raises(ValueError):bootstrap_settings('health_settings',cfg)
        thread.assert_not_called()


def test_direct_invalid_source_rejected_before_event_creation():
    with patch('asha_manager.core.health.threading.Event') as event:
        with pytest.raises(ValueError):HealthMonitor(SimpleNamespace(interval=float('nan')), *[Mock() for _ in range(6)])
        event.assert_not_called()


def test_session_overlay_validation():
    cfg=SessionConfig(config());cfg.set('APP.HEALTH_JOIN_TIMEOUT',-1.)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):HealthMonitorSettings.from_config(cfg)


@pytest.mark.parametrize('key',KEYS)
def test_retained_owner_requires_session_reconstruction(key):
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_env_over_cli_reaches_actual_wait():
    cfg=config(argv=['--app-health-check-interval=.7'])
    with patch.dict('os.environ',{'ASHA_APP_HEALTH_CHECK_INTERVAL':'.3'}):
        settings=bootstrap_settings('health_settings',cfg)
    m=HealthMonitor(settings,*[Mock() for _ in range(6)])
    stop=Mock();stop.wait.return_value=True;m._loop(stop)
    stop.wait.assert_called_once_with(.3)

