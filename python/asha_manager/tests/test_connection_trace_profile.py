"""Retention policy through real tracer and manager, no native operations."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connect_trace as trace, manager as manager
from asha_manager.config.settings import ConnectionTraceSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_audio_start_worker_profile import make
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def test_manager_snapshot_real_lazy_sweep_boundary_connected_exemption_and_forget():
    cfg,settings,owner,_ = make({'TRACE_STALE_AFTER':2.5})
    tracer = owner.connect_tracer
    force_fields(settings, trace_stale_after=99)
    cfg._loader._file_data['APP']['TRACE_STALE_AFTER'] = 99
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')), patch.object(trace.time,'monotonic',return_value=100) as clock:
        tracer.match('quiet'); tracer.process_spawn('quiet')
        tracer.match('connected'); tracer.result('connected',True)
        clock.return_value = 102.5
        tracer.match('boundary')
        assert tracer.get_state('quiet') == trace.CONNECTING
        clock.return_value = 103
        assert tracer.get_state('quiet') == trace.CONNECTING  # read is not a sweep
        tracer.match('new')
        assert tracer.get_state('quiet') is None  # no protected in-flight exemption
        assert 'quiet' not in tracer._episodes
        assert tracer.get_state('connected') == trace.CONNECTED
        assert 'connected' not in tracer._episodes
        tracer.forget('connected')
        assert tracer.get_state('connected') is None


def test_activity_extends_retention_but_state_only_does_not_and_new_stage_can_sweep():
    tracer = trace.ConnectTracer(Mock(),stale_after=1)
    with patch.object(trace.time,'monotonic',return_value=0) as clock:
        tracer.match('active'); tracer.match('state-only')
        clock.return_value = .75
        tracer.submit('active'); tracer.set_state('state-only',trace.CANCELLED)
        clock.return_value = 1.5
        tracer.worker_start('new-without-match')
        assert tracer.get_state('active') == trace.QUEUED
        assert tracer.get_state('state-only') is None
        assert 'state-only' not in tracer._episodes
        assert 'active' in tracer._episodes

@pytest.mark.parametrize('bad',[None,True,0,-1,float('nan'),float('inf'),'2'])
def test_invalid_direct_tracer_before_lock(bad):
    with patch.object(trace.threading,'Lock') as lock:
        with pytest.raises(ValueError,match='APP.TRACE_STALE_AFTER'):
            trace.ConnectTracer(Mock(),stale_after=bad)
    lock.assert_not_called()

@pytest.mark.parametrize('bad',[True,0,-1,'nan','inf','invalid'])
def test_preflight_and_bootstrap_reject(bad):
    cfg = config({'APP':{'TRACE_STALE_AFTER':bad}})
    assert any('APP.TRACE_STALE_AFTER' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionTraceSettings.capture(bootstrap_settings('bt_manager_settings',cfg))


def test_manager_validates_before_services():
    settings = bootstrap_settings('bt_manager_settings',config()); force_fields(settings, trace_stale_after=False)
    with patch.object(manager,'GattManager') as gatt, patch.object(manager,'ConnectTracer') as tracer:
        with pytest.raises(ValueError):
            manager.BluetoothManager(Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),settings,Mock())
    gatt.assert_not_called(); tracer.assert_not_called()


def test_precedence_overlay_frozen_default_and_classification():
    cfg = config({'APP':{'TRACE_STALE_AFTER':4}},['--app-trace-stale-after=3'])
    with patch.dict('os.environ',{'ASHA_APP_TRACE_STALE_AFTER':'2'}): old = ConnectionTraceSettings.from_config(cfg)
    assert old.trace_stale_after == 2
    assert ConnectionTraceSettings.from_config(cfg).trace_stale_after == 3
    overlay = SessionConfig(cfg); overlay.set('APP.TRACE_STALE_AFTER',1)
    assert ConnectionTraceSettings.from_config(overlay).trace_stale_after == 1
    assert old.trace_stale_after == 2
    with pytest.raises(FrozenInstanceError): old.trace_stale_after = 5
    assert trace.ConnectTracer(None)._stale_after == 300
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.TRACE_STALE_AFTER') == 'session_restart'

