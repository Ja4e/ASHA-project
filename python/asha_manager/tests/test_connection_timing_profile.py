"""Connector local timing consumers; clocks, child processes and probes mocked."""
import subprocess
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch, call
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectionTimingSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('budget',[0, .7])
@pytest.mark.parametrize('timeout',[False,True])
def test_actual_child_termination_wait_escalation_and_cached_budget(budget,timeout):
    settings = _settings(connect_proc_kill_wait=budget)
    owner = make_connector(settings); force_fields(settings, connect_proc_kill_wait=20)
    proc = Mock(); proc.poll.return_value=None
    if timeout: proc.wait.side_effect=subprocess.TimeoutExpired('fake',budget)
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner._kill_proc(proc)
    expected=[call.poll(),call.terminate(),call.wait(timeout=budget)]
    if timeout: expected.append(call.kill())
    assert proc.mock_calls == expected  # no new reap wait or repeated signal
    proc.reset_mock(); proc.poll.return_value=0
    owner._kill_proc(proc)
    assert proc.mock_calls == [call.poll()]

@pytest.mark.parametrize('state',[True,False,None])
def test_both_real_dbus_probe_sites_receive_captured_nondefault_budget(state):
    settings = _settings(dbus_probe_timeout=2.75)
    owner = make_connector(settings); force_fields(settings, dbus_probe_timeout=9)
    with patch.object(cm,'read_device_property_bool',return_value=state) as probe, patch.object(cm,'cached_cmd',return_value='') as command, patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        expected = 'connected' if state is True else 'disconnected'
        assert owner._verify_connected_detail('AA') == expected
        assert owner._device_still_connected('AA') is state
    assert probe.call_args_list == [call('AA','Connected',logger=owner.logger,timeout=2.75)] * 2
    assert command.call_count == int(state is None)

@pytest.mark.parametrize('cancel',[False,True])
def test_real_preconnect_sleep_uses_captured_slice_and_remaining_delay(cancel):
    settings = _settings(pre_connect_poll_interval=.2,pre_connect_delay=.45)
    owner=make_connector(settings); force_fields(settings, pre_connect_poll_interval=.9)
    owner._reject_reason=Mock(return_value=None)
    owner.device_manager.is_connected.return_value=False
    owner.device_manager.reserve_slot.return_value=True
    owner._connection_delay.is_active.return_value=False
    owner._adopt_if_already_connected=Mock(return_value=False)
    owner._live_primary_mac=Mock(return_value=None)
    owner._allow_mac_replace=False
    owner.backend.manual_pairing=None
    owner._is_obsolete=Mock(return_value=False)
    owner._connect_device=Mock(return_value=False)
    now=[0.0]; sleeps=[]
    def sleep(seconds):
        sleeps.append(seconds); now[0]+=seconds
        if cancel: owner._shutdown_pending=True
    with patch.object(cm.time,'monotonic',side_effect=lambda:now[0]), patch.object(cm.time,'sleep',side_effect=sleep), patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        assert owner._handle_device_found('AA','device') is False
    assert sleeps == pytest.approx([.2] if cancel else [.2,.2,.05])
    assert owner._connect_device.call_count == int(not cancel)

@pytest.mark.parametrize('field,bad',[
    ('connect_proc_kill_wait',-1),('connect_proc_kill_wait',31),
    ('pre_connect_poll_interval',0),('pre_connect_poll_interval',1.1),
    ('dbus_probe_timeout',.09),('dbus_probe_timeout',61),
    ('connect_proc_kill_wait',True),('pre_connect_poll_interval',float('nan')),
    ('dbus_probe_timeout',float('inf')),('dbus_probe_timeout',None)])
def test_invalid_direct_before_resources(field,bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError): make_connector(_settings(**{field:bad}))
    semaphore.assert_not_called()

@pytest.mark.parametrize('key', ['CONNECT_PROC_KILL_WAIT','PRE_CONNECT_POLL_INTERVAL','DBUS_PROBE_TIMEOUT'])
@pytest.mark.parametrize('bad',['invalid','nan'])
def test_source_preflight_and_bootstrap(key,bad):
    cfg=config({'APP':{key:bad}})
    assert any('APP.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionTimingSettings.capture(bootstrap_settings('connector_settings',cfg))

@pytest.mark.parametrize('name',list(ConnectionTimingSettings.LIMITS))
def test_precedence_frozen_overlay_and_classification(name):
    key='APP.'+name.upper()
    cfg=config({'APP':{name.upper():.4}},['--app-'+name.replace('_','-')+'=0.3'])
    with patch.dict('os.environ',{'ASHA_APP_'+name.upper():'.2'}): old=ConnectionTimingSettings.from_config(cfg)
    assert getattr(old,name)==.2
    assert getattr(ConnectionTimingSettings.from_config(cfg),name)==.3
    overlay=SessionConfig(cfg); overlay.set(key,.5)
    assert getattr(ConnectionTimingSettings.from_config(overlay),name)==.5
    assert getattr(old,name)==.2
    with pytest.raises(FrozenInstanceError): setattr(old,name,.6)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'

