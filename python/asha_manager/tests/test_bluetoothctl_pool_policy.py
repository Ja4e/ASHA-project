"""Pool retention and admission breaker: fake child transports only."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock,patch
import pytest
from asha_manager.bluetooth.bluetoothctl import pool as module
from asha_manager.config.settings import BluetoothctlPoolPolicy
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config,bootstrap_settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

def make(values=None,agent=True):
    cfg=config({'BTP':values or {},'DBUS':{'AGENT':agent}})
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(module,'PersistentProcess',side_effect=lambda *a,**k: Mock()) as spawn:
        pool=module.BluetoothctlPool(settings,cfg,Mock())
    return cfg,settings,pool,spawn

@pytest.mark.parametrize('capacity',[1,7,32])
def test_capacity_real_prefill_start_release_and_partial_restart(capacity):
    cfg,settings,pool,spawn=make({'MAX_WORKERS':capacity},agent=False)
    assert spawn.call_count==0              # construction no longer spawns: start() fills the pool
    with patch.object(module,'PersistentProcess',side_effect=lambda *a,**k: Mock()) as first_fill:
        pool.start()
    assert first_fill.call_count==capacity and len(pool._pool)==capacity
    pool.close_all(permanent=False)
    force_fields(settings, max_workers=1)
    cfg._loader._file_data['BTP']['MAX_WORKERS']=1
    with patch.object(module,'PersistentProcess',side_effect=lambda *a,**k: Mock()) as spawn:
        pool.start();pool.start()
    assert spawn.call_count==capacity
    overflow=Mock();pool._release(overflow,True);overflow.close.assert_called_once()
    retained=pool._pool.popleft();pool._release(retained,True)
    assert len(pool._pool)==capacity
    assert pool.health()['max_pool_size']==capacity


def test_capacity_is_not_a_concurrent_child_limit():
    _,_,pool,_=make({'MAX_WORKERS':1})
    with patch.object(module,'PersistentProcess',side_effect=lambda *a,**k: Mock()) as spawn:
        a=pool._pop();b=pool._pop()
    assert spawn.call_count==2
    pool._release(a,True);pool._release(b,True)
    assert len(pool._pool)==1;b.close.assert_called_once()

@pytest.mark.parametrize('threshold,cooldown',[(1,0.0),(2,2.5),(7,11.0)])
def test_real_execute_threshold_cooldown_success_and_no_automatic_replay(threshold,cooldown):
    cfg,settings,pool,_=make({'CIRCUIT_THRESHOLD':threshold,'CIRCUIT_COOLDOWN':cooldown})
    force_fields(settings, circuit_threshold=999);force_fields(settings, circuit_cooldown=999)
    cfg._loader._file_data['BTP']['CIRCUIT_THRESHOLD']=999
    now=[10.0]
    with patch.object(module.time,'monotonic',side_effect=lambda:now[0]),patch.object(pool,'_execute_echo',return_value=False) as transaction:
        for _ in range(threshold):assert pool.execute('AA:BB:CC:DD:EE:FF','1234','ff') is False
        assert pool._circuit_open and transaction.call_count==threshold
        if cooldown:
            now[0]=10.0+cooldown/2
            assert pool.execute('AA:BB:CC:DD:EE:FF','1234','ff') is False
            assert transaction.call_count==threshold
        # No timer/request is scheduled: only a new explicit call tests cooldown.
        now[0]=10.0+cooldown
        transaction.return_value=True
        assert pool.execute('AA:BB:CC:DD:EE:FF','1234','ff') is True
        assert transaction.call_count==threshold+1
        assert not pool._circuit_open and pool._consecutive_failures==0


def test_invalid_request_does_not_increment_breaker_and_success_resets_streak():
    _,_,pool,_=make({'CIRCUIT_THRESHOLD':2})
    with patch.object(pool,'_execute_echo',side_effect=[False,True,False]) as call:
        assert pool.execute('bad','1234','ff') is False
        call.assert_not_called();assert pool._consecutive_failures==0
        for expected in [False,True,False]:assert pool.execute('AA:BB:CC:DD:EE:FF','1234','ff') is expected
    assert pool._consecutive_failures==1 and not pool._circuit_open

@pytest.mark.parametrize('key,value',[
    ('MAX_WORKERS',0),('MAX_WORKERS',33),('MAX_WORKERS',True),('MAX_WORKERS',1.5),
    ('CIRCUIT_THRESHOLD',0),('CIRCUIT_THRESHOLD',-1),('CIRCUIT_THRESHOLD',True),('CIRCUIT_THRESHOLD',1.2),
    ('CIRCUIT_COOLDOWN',-1),('CIRCUIT_COOLDOWN',float('nan')),('CIRCUIT_COOLDOWN',float('inf')),('CIRCUIT_COOLDOWN',True),
])
def test_direct_and_global_validation_precedes_resources(key,value):
    cfg=config({'BTP':{key:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    _,settings,_,_=make()
    force_fields(settings, **{key.lower(): value})
    with patch.object(module,'PersistentProcess') as spawn,patch.object(module.threading,'Lock') as lock:
        with pytest.raises(ValueError):module.BluetoothctlPool(settings,cfg,Mock())
        spawn.assert_not_called();lock.assert_not_called()


def test_precedence_copy_freezing_restart_classification_and_reconstruction():
    cfg=config({'BTP':{'MAX_WORKERS':4}},argv=['--btp-max-workers','6'])
    with patch.dict('os.environ',{'ASHA_BTP_MAX_WORKERS':'2'}):
        settings=bootstrap_settings('pool_settings',cfg)
        with patch.object(module,'PersistentProcess'):
            pool=module.BluetoothctlPool(settings,cfg,Mock())
    assert pool._max==2
    force_fields(settings, max_workers=8)
    assert pool._pool_policy.max_workers==2
    with pytest.raises(FrozenInstanceError):pool._pool_policy.max_workers=8
    assert BluetoothctlPoolPolicy.capture(settings).max_workers==8
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in BluetoothctlPoolPolicy.CONFIG_KEYS.values():assert classifier.classify(key)=='session_restart'

    from asha_manager.config.session_config import SessionConfig
    session=SessionConfig(cfg)
    session.set('BTP.MAX_WORKERS',9)
    assert BluetoothctlPoolPolicy.from_config(session).max_workers==9
    assert pool._max==2  # overlay is pending, not an operational refresh
    session.set('BTP.CIRCUIT_THRESHOLD',1.5)
    assert ConfigValidator.validate(session,CONFIG_SCHEMA)
    with pytest.raises(ValueError):BluetoothctlPoolPolicy.from_config(session)

