"""Real event-armed reader watchdog with fake I/O and time, no process signals."""
import threading
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import asha_monitor as module
from asha_manager.config.settings import AshaReadinessWatchdogSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.core.events import AshaRestart, AshaCritical
from test_configuration_rewiring import config, bootstrap_settings
from test_asha_reader_profile import make
import test_gatt_trigger_session as fixture
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield


def run_reader(owner,steps):
    owner._reader_thread=threading.current_thread()
    owner.runtime.asha_handle=(4242,Mock(),42,False)
    owner._wake_r=43; owner.event_bus=Mock()
    owner._kill_current_session=Mock(); owner._teardown_all_devices=Mock()
    owner._handle_state_change_gatt=Mock()
    owner.parser=Mock(); now=[0.]; pending=[None]; index=[0]; order=[]
    owner._kill_current_session.side_effect=lambda reason:order.append(('kill',reason))
    owner._teardown_all_devices.side_effect=lambda:order.append(('teardown',))
    owner.event_bus.publish.side_effect=lambda event:order.append(('event',type(event)))
    def select(*args):
        assert index[0]<len(steps), 'unexpected extra reader iteration'
        when,event=steps[index[0]]; index[0]+=1; now[0]=when
        if event=='stop':
            owner._reader_stop.set(); return [],[],[]
        pending[0]=event
        return [42],[],[]
    owner.parser.feed.side_effect=lambda data: [] if pending[0] is None else [{'type':pending[0]}]
    with patch.object(module.os,'kill'), patch.object(module.os,'read',return_value=b'x\n'), patch.object(module.select,'select',side_effect=select), patch.object(module.time,'monotonic',side_effect=lambda:now[0]), patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner._read_output()
    assert owner._reader_thread is None
    return order,index[0]

@pytest.mark.parametrize('teardown',[False,True])
@pytest.mark.parametrize('reconnect',[False,True])
@pytest.mark.parametrize('active_restart',[False,True])
def test_actual_expiry_strict_boundary_source_isolation_and_existing_actions(teardown,reconnect,active_restart):
    cfg,settings,owner=make({'APP':{'TIMEOUT_QS':.25}})
    force_fields(settings, timeout_qs=99); cfg._loader._file_data['APP']['TIMEOUT_QS']=99
    owner._timeout_teardown=teardown; owner._reconnect=reconnect; owner._restarting=active_restart
    order,count=run_reader(owner,[(0,'ready'),(.25,None),(.26,None)])
    assert count==3  # equality does not expire, strict greater-than does
    expected=[]
    if not active_restart:
        if teardown: expected.append(('teardown',))
        expected += [('kill','timeout'),('event',AshaRestart)]
        if reconnect: expected.append(('event',AshaCritical))
    assert order==expected

@pytest.mark.parametrize('event',['props_read','state_change'])
def test_progress_events_disarm_watchdog(event):
    _,_,owner=make({'APP':{'TIMEOUT_QS':.25}})
    order,count=run_reader(owner,[(0,'ready'),(.1,event),(100,None),(101,'stop')])
    assert count==4 and order==[]
    assert owner._handle_state_change_gatt.call_count==int(event=='state_change')


def test_repeated_ready_rearms_from_latest_event():
    _,_,owner=make({'APP':{'TIMEOUT_QS':.25}})
    order,count=run_reader(owner,[(0,'ready'),(.2,'ready'),(.4,None),(.46,None)])
    assert count==4 and ('kill','timeout') in order


def test_unarmed_reader_has_no_watchdog_deadline():
    _,_,owner=make({'APP':{'TIMEOUT_QS':.01}})
    order,count=run_reader(owner,[(100,None),(1000,'stop')])
    assert count==2 and order==[]

@pytest.mark.parametrize('value,steps',[(0,[(0,'ready'),(.01,None)]),(-1,[(0,'ready')])])
def test_legacy_nonpositive_is_armed_immediate_expiry_not_disabled(value,steps):
    _,_,owner=make({'APP':{'TIMEOUT_QS':value}})
    order,count=run_reader(owner,steps)
    assert count==len(steps) and ('kill','timeout') in order

@pytest.mark.parametrize('bad',[None,True,'2',float('nan'),float('inf')])
def test_invalid_direct_before_reader_resources(bad):
    settings=bootstrap_settings('asha_monitor_settings',config()); force_fields(settings, timeout_qs=bad)
    with patch.object(fixture,'_monitor_settings',return_value=settings), patch.object(module.threading,'Event') as event:
        with pytest.raises(ValueError,match='APP.TIMEOUT_QS'): fixture._make_monitor()
    event.assert_not_called()

@pytest.mark.parametrize('bad',['nan','inf','invalid'])
def test_invalid_source_preflight_and_bootstrap(bad):
    cfg=config({'APP':{'TIMEOUT_QS':bad}})
    assert any('APP.TIMEOUT_QS' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): AshaReadinessWatchdogSettings.capture(bootstrap_settings('asha_monitor_settings',cfg))


def test_precedence_overlay_frozen_default_and_classification():
    cfg=config({'APP':{'TIMEOUT_QS':4}},['--app-timeout-qs=0.3'])
    with patch.dict('os.environ',{'ASHA_APP_TIMEOUT_QS':'0.2'}): old=AshaReadinessWatchdogSettings.from_config(cfg)
    assert old.timeout_qs==.2
    assert AshaReadinessWatchdogSettings.from_config(cfg).timeout_qs==.3
    overlay=SessionConfig(cfg); overlay.set('APP.TIMEOUT_QS',.1)
    assert AshaReadinessWatchdogSettings.from_config(overlay).timeout_qs==.1
    assert old.timeout_qs==.2
    with pytest.raises(FrozenInstanceError): old.timeout_qs=5
    assert AshaReadinessWatchdogSettings.capture(SimpleNamespace()).timeout_qs==30
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.TIMEOUT_QS')=='session_restart'

