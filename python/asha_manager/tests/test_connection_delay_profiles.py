"""Polled connection-delay policy; fake monotonic clock, no timer threads."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest
from asha_manager.bluetooth.delay import ConnectionDelayManager
from asha_manager.config.settings import ConnectionDelaySettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config, bootstrap_settings

KEYS=('ENV.DELAY_SECONDS_KEY','DELAY.CONNECTION_SECONDS','DELAY.CONNECTION_ENABLED',
      'DELAY.ONLY_AFTER_BOTH','DELAY.APPLY_TO','DELAY.RESET_AFTER_DISCONNECT')

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(values=None):
    d={'CONNECTION_ENABLED':True,'CONNECTION_SECONDS':.25,'ONLY_AFTER_BOTH':False}
    d.update(values or {})
    cfg=config({'DELAY':d})
    return cfg,ConnectionDelayManager(bootstrap_settings('delay_settings',cfg),Mock())


def devices(primary=1,secondary=1):
    return SimpleNamespace(primary_count=lambda:primary,secondary_count=lambda:secondary)


def test_configured_deadline_expires_at_boundary_without_a_timer_or_join():
    _,m=make();clock=[10.]
    with patch('asha_manager.bluetooth.delay.time.monotonic',side_effect=lambda:clock[0]), \
         patch('asha_manager.bluetooth.delay.threading.Timer') as timer:
        assert m.start('primary',devices()) is True
        clock[0]=10.249;assert m.is_active()
        clock[0]=10.25;assert not m.is_active()
        assert not m.is_active()
        assert m.should_apply('primary',devices())
    timer.assert_not_called()
    assert sum(c.args[0]=='Connection delay completed' for c in m.logger.delay.call_args_list)==1


def test_duplicate_start_does_not_extend_active_deadline():
    _,m=make();clock=[0.]
    with patch('asha_manager.bluetooth.delay.time.monotonic',side_effect=lambda:clock[0]):
        assert m.start('primary',devices())
        clock[0]=.2;assert not m.start('secondary',devices())
        clock[0]=.25;assert not m.is_active()
        assert m.start('secondary',devices())
        assert m._deadline==.5


def test_stale_eligibility_result_cannot_extend_active_gate():
    _,m=make()
    with patch('asha_manager.bluetooth.delay.time.monotonic',return_value=0.):
        assert m.should_apply('primary',devices())
        assert m.should_apply('secondary',devices())
        assert m.start('primary',devices())
        assert not m.start('secondary',devices())


@pytest.mark.parametrize('role,target,expected',[
    ('primary','primary',True),('secondary','primary',False),
    ('primary','secondary',False),('secondary','secondary',True),
    ('primary','all',True),('secondary','all',True)])
def test_role_policy_reaches_start(role,target,expected):
    _,m=make({'APPLY_TO':target})
    assert m.start(role,devices()) is expected
    assert m.is_active() is expected


@pytest.mark.parametrize('both,pri,sec,expected',[
    (True,1,0,False),(True,0,1,False),(True,1,1,True),(False,1,0,True),(False,0,1,True)])
def test_both_role_presence_policy(both,pri,sec,expected):
    _,m=make({'ONLY_AFTER_BOTH':both})
    assert m.start('primary',devices(pri,sec)) is expected


def test_disabled_gate_never_activates():
    _,m=make({'CONNECTION_ENABLED':False})
    assert not m.should_apply('primary',devices())
    assert not m.start('primary',devices())
    assert not m.is_active()


def test_zero_duration_never_creates_transient_active_gate():
    _,m=make({'CONNECTION_SECONDS':0.})
    assert m.start('primary',devices())
    assert not m.is_active()


@pytest.mark.parametrize('reset',[False,True])
def test_disconnect_reset_policy_and_rearm(reset):
    _,m=make({'RESET_AFTER_DISCONNECT':reset})
    with patch('asha_manager.bluetooth.delay.time.monotonic',return_value=0.):
        m.start('primary',devices());m.handle_disconnect('secondary',devices())
        assert m.is_active() is (not reset)
        assert m.start('primary',devices()) is reset


def test_disconnect_without_device_manager_preserves_legacy_noop():
    _,m=make()
    with patch('asha_manager.bluetooth.delay.time.monotonic',return_value=0.):
        m.start('primary',devices());m.handle_disconnect('primary',None)
        assert m.is_active()
        m.reset();assert not m.is_active()


def test_direct_source_is_frozen_and_running_gate_retains_original_policy():
    source=SimpleNamespace(env_delay_key='DELAY_CUSTOM',connection_seconds=.25,
        enabled=True,only_after_both=False,apply_to='primary',reset_after_disconnect=False)
    m=ConnectionDelayManager(source,Mock())
    source.connection_seconds=10.;source.apply_to='secondary';source.reset_after_disconnect=True
    with patch('asha_manager.bluetooth.delay.time.monotonic',return_value=0.):
        assert m.start('primary',devices());assert m._deadline==.25
        m.handle_disconnect('primary',devices());assert m.is_active()
    with pytest.raises(FrozenInstanceError):m.settings.apply_to='all'
    rebuilt=ConnectionDelayManager(source,Mock())
    assert not rebuilt.should_apply('primary',devices())
    assert rebuilt.seconds==10.


def test_custom_env_and_explicit_false_beat_legacy_seconds_enable():
    cfg=config({'ENV':{'DELAY_SECONDS_KEY':'CUSTOM-DELAY'},'DELAY':{'CONNECTION_ENABLED':False}},['--delay-connection-seconds=3'])
    with patch.dict('os.environ',{'CUSTOM-DELAY':'.17'}):
        m=ConnectionDelayManager(bootstrap_settings('delay_settings',cfg),Mock())
    assert m.seconds==.17 and m.enabled is False
    assert not m.start('primary',devices())


def test_custom_env_seconds_shorthand_and_cached_namespace():
    cfg=config({'ENV':{'DELAY_SECONDS_KEY':'CUSTOM-DELAY'},'DELAY':{'ONLY_AFTER_BOTH':False}})
    with patch.dict('os.environ',{'CUSTOM-DELAY':'.17'}):
        m=ConnectionDelayManager(bootstrap_settings('delay_settings',cfg),Mock())
    cfg._loader._file_data['ENV']['DELAY_SECONDS_KEY']='CHANGED'
    with patch.dict('os.environ',{'CUSTOM-DELAY':'9','CHANGED':'8'}), \
         patch('asha_manager.bluetooth.delay.time.monotonic',return_value=1.):
        assert m.enabled and m.start('primary',devices())
        assert m._deadline==pytest.approx(1.17)


@pytest.mark.parametrize('section,key,value',[
    ('DELAY','CONNECTION_SECONDS',-1),('DELAY','CONNECTION_SECONDS','nan'),
    ('DELAY','CONNECTION_SECONDS','inf'),('DELAY','CONNECTION_SECONDS','bad'),
    ('DELAY','CONNECTION_ENABLED','maybe'),('DELAY','ONLY_AFTER_BOTH','maybe'),
    ('DELAY','RESET_AFTER_DISCONNECT','maybe'),('DELAY','APPLY_TO','other'),
    ('ENV','DELAY_SECONDS_KEY',''),('ENV','DELAY_SECONDS_KEY','A=B'),
    ('ENV','DELAY_SECONDS_KEY','A\0B')])
def test_preflight_and_bootstrap_reject_invalid_profiles(section,key,value):
    cfg=config({section:{key:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):bootstrap_settings('delay_settings',cfg)


def test_invalid_direct_policy_fails_before_lock():
    with patch('asha_manager.bluetooth.delay.threading.Lock') as lock:
        with pytest.raises(ValueError):ConnectionDelayManager(SimpleNamespace(connection_seconds=float('nan')),Mock())
        lock.assert_not_called()


def test_overlay_validation_preserves_explicit_false():
    cfg=SessionConfig(config());cfg.set('DELAY.CONNECTION_ENABLED',False)
    with patch.dict('os.environ',{'ASHA_DELAY_CONNECTION_SECONDS':'3'}):
        assert ConnectionDelaySettings.from_config(cfg).enabled is False
    cfg.set('DELAY.CONNECTION_SECONDS',-1)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)


@pytest.mark.parametrize('key',KEYS)
def test_retained_gate_requires_session_reconstruction(key):
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_preflight_uses_same_explicit_env_name_as_actual_consumer():
    cfg=config({'ENV':{'DELAY_SECONDS_KEY':'CUSTOM'},'DELAY':{'CONNECTION_SECONDS':'bad'}})
    with patch.dict('os.environ',{'CUSTOM':'.23','ASHA_DELAY_CONNECTION_SECONDS':'also-bad'}):
        assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)
        assert ConnectionDelaySettings.from_config(cfg).connection_seconds==.23


def test_selected_env_name_does_not_fall_back_to_canonical_environment():
    cfg=config({'ENV':{'DELAY_SECONDS_KEY':'CUSTOM'},'DELAY':{'CONNECTION_SECONDS':3}})
    with patch.dict('os.environ',{'ASHA_DELAY_CONNECTION_SECONDS':'bad'}):
        assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)
        assert ConnectionDelaySettings.from_config(cfg).connection_seconds==3

