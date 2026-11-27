"""Actual reader critical/timeout/death routing with mocked OS and cleanup."""
import threading
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import asha_monitor as module
from asha_manager.config.settings import AshaRecoveryEventSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.core.events import AshaDied,AshaRestart,AshaCritical
from test_configuration_rewiring import config,bootstrap_settings
from test_asha_reader_profile import make
from test_asha_readiness_watchdog_profile import run_reader
import test_gatt_trigger_session as fixture
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('route',['critical','timeout','death'])
@pytest.mark.parametrize('critical,restart,teardown',[(a,b,c) for a in (False,True) for b in (False,True) for c in (False,True)])
def test_actual_actions_event_order_and_source_snapshot(route,critical,restart,teardown):
    values={'CRITICAL_RESTART':critical,'RESTART_ON_CRITICAL':restart,'TIMEOUT_TEARDOWN':teardown}
    cfg,settings,owner=make({'ASHA':values,'APP':{'TIMEOUT_QS':.25}})
    for key,value in values.items():
        force_fields(settings, **{key.lower(): not value})
        cfg._loader._file_data['ASHA'][key]=not value
    owner._reconnect=True
    if route=='death':
        owner._reader_thread=threading.current_thread()
        owner.runtime.asha_handle=(4242,Mock(),42,False)
        owner._kill_current_session=Mock(); owner._teardown_all_devices=Mock(); owner.event_bus=Mock()
        order=[]
        owner._kill_current_session.side_effect=lambda reason:order.append(('kill',reason))
        owner.event_bus.publish.side_effect=lambda event:order.append(('event',type(event)))
        with patch.object(module.os,'kill',side_effect=ProcessLookupError), patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
            owner._read_output()
        expected=[('kill','process-death'),('event',AshaDied)]
        if restart: expected.append(('event',AshaRestart))
        expected.append(('event',AshaCritical))
        owner._teardown_all_devices.assert_not_called()
    else:
        steps=[(0,'critical')] if route=='critical' else [(0,'ready'),(.26,None)]
        order,_=run_reader(owner,steps)
        if route=='critical':
            expected=[('kill','critical')]
            if critical: expected.append(('teardown',))
            if restart: expected.append(('event',AshaRestart))
        else:
            expected=[('teardown',)] if teardown else []
            expected += [('kill','timeout'),('event',AshaRestart)]
        expected.append(('event',AshaCritical))
    assert order==expected
    assert owner._reader_thread is None

@pytest.mark.parametrize('field',[f for f in AshaRecoveryEventSettings.CONFIG_KEYS
                                  if f != 'restart_sink_min_pause_seconds'])
@pytest.mark.parametrize('bad',[None,1,'false'])
def test_invalid_direct_before_reader_event(field,bad):
    settings=bootstrap_settings('asha_monitor_settings',config()); force_fields(settings, **{field: bad})
    with patch.object(fixture,'_monitor_settings',return_value=settings), patch.object(module.threading,'Event') as event:
        with pytest.raises(ValueError): fixture._make_monitor()
    event.assert_not_called()

@pytest.mark.parametrize('bad',[None,'false',-0.1,3600.1,True])
def test_invalid_min_pause_direct_before_reader_event(bad):
    # The float member rejects non-numeric and out-of-domain values; a
    # plain int is a VALID number of seconds (coerced), unlike the bools.
    field='restart_sink_min_pause_seconds'
    settings=bootstrap_settings('asha_monitor_settings',config()); force_fields(settings, **{field: bad})
    with patch.object(fixture,'_monitor_settings',return_value=settings), patch.object(module.threading,'Event') as event:
        with pytest.raises(ValueError): fixture._make_monitor()
    event.assert_not_called()

def test_min_pause_accepts_a_plain_int_and_coerces():
    settings=bootstrap_settings('asha_monitor_settings',config())
    force_fields(settings, restart_sink_min_pause_seconds=1)
    with patch.object(fixture,'_monitor_settings',return_value=settings):
        owner,_=fixture._make_monitor()
    assert owner._restart_sink_min_pause == 1.0

@pytest.mark.parametrize('field,key',list(AshaRecoveryEventSettings.CONFIG_KEYS.items()))
def test_source_preflight_and_both_bootstrap_carriers(field,key):
    cfg=config({'ASHA':{key.split('.')[1]:'invalid'}})
    assert any(key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    for carrier in ('asha_monitor_settings','process_settings'):
        with pytest.raises(ValueError): AshaRecoveryEventSettings.capture(bootstrap_settings(carrier,cfg))

@pytest.mark.parametrize('field,key',[(f,k) for f,k in AshaRecoveryEventSettings.CONFIG_KEYS.items()
                                      if f != 'restart_sink_min_pause_seconds'])
def test_precedence_overlay_frozen_and_classification(field,key):
    cfg=config({'ASHA':{key.split('.')[1]:False}},['--'+key.lower().replace('.','-').replace('_','-')])
    with patch.dict('os.environ',{'ASHA_'+key.replace('.','_'):'false'}): old=AshaRecoveryEventSettings.from_config(cfg)
    assert getattr(old,field) is False
    assert getattr(AshaRecoveryEventSettings.from_config(cfg),field) is True
    overlay=SessionConfig(cfg); overlay.set(key,False)
    assert getattr(AshaRecoveryEventSettings.from_config(overlay),field) is False
    assert getattr(old,field) is False
    with pytest.raises(FrozenInstanceError): setattr(old,field,True)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'

def test_min_pause_precedence_overlay_frozen_and_classification():
    key = 'ASHA.RESTART_SINK_MIN_PAUSE_SECONDS'
    cfg=config({'ASHA':{'RESTART_SINK_MIN_PAUSE_SECONDS':10.0}},
               ['--asha-restart-sink-min-pause-seconds','20'])
    assert AshaRecoveryEventSettings.from_config(cfg).restart_sink_min_pause_seconds == 20.0
    with patch.dict('os.environ',{'ASHA_ASHA_RESTART_SINK_MIN_PAUSE_SECONDS':'5.0'}):
        old=AshaRecoveryEventSettings.from_config(cfg)
    assert old.restart_sink_min_pause_seconds == 5.0
    overlay=SessionConfig(cfg); overlay.set(key,7.0)
    assert AshaRecoveryEventSettings.from_config(overlay).restart_sink_min_pause_seconds == 7.0
    assert old.restart_sink_min_pause_seconds == 5.0
    with pytest.raises(FrozenInstanceError): setattr(old,'restart_sink_min_pause_seconds',1.0)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'

