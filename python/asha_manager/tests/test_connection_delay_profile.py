"""Real connector delay consumers with fake clocks and mocked transport."""
from types import SimpleNamespace
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectorDelaySettings, PersistentTimingRecipe
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector, execute_async_immediately
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('manual',[False,True])
@pytest.mark.parametrize('delay',[0,.35])
def test_actual_preconnect_delay_snapshot_and_manual_override(manual,delay):
    settings=_settings(pre_connect_delay=delay,pre_connect_poll_interval=.1)
    owner=make_connector(settings); force_fields(settings, pre_connect_delay=50)
    owner._reject_reason=Mock(return_value=None)
    owner.device_manager.is_connected.return_value=False
    owner.device_manager.reserve_slot.return_value=True
    owner._connection_delay.is_active.return_value=False
    owner._adopt_if_already_connected=Mock(return_value=False)
    owner._live_primary_mac=Mock(return_value=None)
    owner._allow_mac_replace=False
    owner.backend.manual_pairing=SimpleNamespace(INITIAL_DELAY=.12) if manual else None
    owner._is_obsolete=Mock(return_value=False)
    owner._connect_device=Mock(return_value=False)
    now=[0.]; sleeps=[]
    def sleep(seconds): sleeps.append(seconds); now[0]+=seconds
    with patch.object(cm.time,'monotonic',side_effect=lambda:now[0]), patch.object(cm.time,'sleep',side_effect=sleep), patch.object(ConfigResolver,'get',side_effect=AssertionError('late config read')):
        assert owner._handle_device_found('AA','device') is False
    assert sum(sleeps)==pytest.approx(.12 if manual else delay)
    assert all(0 <= value <= .1 for value in sleeps)
    owner._connect_device.assert_called_once()

@pytest.mark.parametrize('route',['dbus','sync','async'])
@pytest.mark.parametrize('delay',[0,.27])
def test_existing_failed_attempt_delays_use_snapshot_without_extra_retries(route,delay):
    settings=_settings(retry_delay=delay,connect_max_retries=2)
    owner=make_connector(settings); force_fields(settings, retry_delay=99)
    owner._is_obsolete=Mock(return_value=False)
    owner._remove_failed_connection=Mock()
    owner._run_connect_cmd=Mock(return_value='unrecognized failure')
    owner.backend.manual_pairing=None
    owner.backend.connect.return_value=False
    owner._use_async=route=='async'
    if route=='async': execute_async_immediately(owner)
    sleeps=[]
    async def asleep(seconds): sleeps.append(seconds)
    async def run(fn,*args,**kwargs): return fn(*args,**kwargs)
    operation=owner._connect_via_dbus if route=='dbus' else owner._connect_via_bluetoothctl
    with patch.object(cm.time,'sleep',side_effect=sleeps.append), patch.object(cm.asyncio,'sleep',side_effect=asleep), patch.object(cm,'_asyncio_to_thread',side_effect=run), patch.object(ConfigResolver,'get',side_effect=AssertionError('late config read')):
        assert operation('AA') is False
    assert sleeps==[delay,delay]  # historical sleep after final failure retained
    command=owner.backend.connect if route=='dbus' else owner._run_connect_cmd
    assert command.call_count==2

@pytest.mark.parametrize('name',list(ConnectorDelaySettings.LIMITS))
@pytest.mark.parametrize('bad',[True,-1,float('nan'),float('inf'),None,'2',301])
def test_invalid_direct_before_resources(name,bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError): make_connector(_settings(**{name:bad}))
    semaphore.assert_not_called()

@pytest.mark.parametrize('name',list(ConnectorDelaySettings.LIMITS))
@pytest.mark.parametrize('raw',['random:-1,2','random:1,nan','invalid'])
def test_whole_wrapper_domain_validated(name,raw):
    cfg=config({'APP':{name.upper():raw}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError): ConnectorDelaySettings.from_config(cfg,sample=False)


def test_preflight_no_sampling_and_profile_sampling_once_per_field():
    cfg=config({'APP':{'PRE_CONNECT_DELAY':'random:1.0,2.0','RETRY_DELAY':'random:0.2,0.4'}})
    with patch.object(PersistentTimingRecipe,'sample',side_effect=AssertionError('preflight sample')):
        ConnectorDelaySettings.from_config(cfg,sample=False)
    with patch.object(PersistentTimingRecipe,'sample',side_effect=[1.5,.3]) as sample:
        profile=ConnectorDelaySettings.from_config(cfg)
        assert ConnectorDelaySettings.capture(profile) is profile
        assert sample.call_count==2
    assert (profile.pre_connect_delay,profile.retry_delay)==(1.5,.3)

@pytest.mark.parametrize('name',list(ConnectorDelaySettings.LIMITS))
def test_precedence_bootstrap_overlay_frozen_and_classification(name):
    key='APP.'+name.upper()
    cfg=config({'APP':{name.upper():4}},['--app-'+name.replace('_','-')+'=3'])
    with patch.dict('os.environ',{'ASHA_APP_'+name.upper():'2'}):
        old=ConnectorDelaySettings.capture(bootstrap_settings('connector_settings',cfg))
    assert getattr(old,name)==2
    assert getattr(ConnectorDelaySettings.from_config(cfg),name)==3
    overlay=SessionConfig(cfg); overlay.set(key,1)
    assert getattr(ConnectorDelaySettings.from_config(overlay),name)==1
    assert getattr(old,name)==2
    with pytest.raises(FrozenInstanceError): setattr(old,name,5)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'

