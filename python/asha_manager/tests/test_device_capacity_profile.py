"""Actual slot/volume consumers; no native Bluetooth or application launch."""
from dataclasses import FrozenInstanceError
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import Mock,patch
import threading
import pytest
from asha_manager.config.settings import DeviceCapacitySettings
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.process import device_manager as module
from asha_manager.core.state import RuntimeState
from test_configuration_rewiring import config

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(data=None):
    cfg=config(data);lock=Mock();lock.get_volume.return_value=None
    return cfg,module.DeviceManager(cfg,Mock(),lock,RuntimeState()),lock


def test_nondefault_global_limit_counts_connected_and_pending_and_is_cached():
    cfg,owner,_=make({'APP':{'MAX_DEVICES':3,'SECONDARY_SINGLE_DEVICE_MODE':False}})
    cfg._loader._file_data['APP']['MAX_DEVICES']=1
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        assert owner.reserve_slot('one','primary')
        owner.add('one','One','primary','ff',reserved=True)
        assert owner.reserve_slot('two','secondary')
        assert owner.reserve_slot('three','secondary')
        assert owner.reserve_slot('three','secondary') # existing reservation idempotent
        assert not owner.reserve_slot('four','primary')
        owner.release_slot('two');assert owner.reserve_slot('four','primary')
        owner.remove('one');assert owner.reserve_slot('five','primary')
    assert owner.total()==0 and len(owner._pending_macs)==3
    assert DeviceCapacitySettings.from_config(cfg).max_devices==1

@pytest.mark.parametrize('mode,single,normal,expected',[
    (True,2,1,2),(False,1,3,3),(True,0,1,4),(False,1,0,4),
    (True,16,1,4),(False,1,16,4)])
def test_mode_selects_its_cap_and_zero_never_removes_global_cap(mode,single,normal,expected):
    _,owner,_=make({'APP':{'MAX_DEVICES':4,'SECONDARY_SINGLE_DEVICE_MODE':mode,'SECONDARY_SINGLE_DEVICE_MAX':single,'SECONDARY_MAX_CONNECTIONS':normal}})
    admitted=[owner.reserve_slot(str(i),'secondary') for i in range(5)]
    assert admitted==[True]*expected+[False]*(5-expected)
    if expected<4:assert owner.reserve_slot('primary','primary')


def test_secondary_connected_and_reserved_counts_share_cap():
    _,owner,_=make({'APP':{'MAX_DEVICES':5,'SECONDARY_SINGLE_DEVICE_MAX':2}})
    assert owner.reserve_slot('one','secondary');owner.add('one','One','secondary','ff',reserved=True)
    assert owner.reserve_slot('two','secondary');assert not owner.reserve_slot('three','secondary')
    assert owner.secondary_count()==1
    owner.release_slot('two');assert owner.reserve_slot('three','secondary')
    owner.remove('one');assert owner.reserve_slot('four','secondary')


def test_reservations_remain_atomic_under_competing_callers():
    _,owner,_=make({'APP':{'MAX_DEVICES':3,'SECONDARY_SINGLE_DEVICE_MODE':False}})
    barrier=threading.Barrier(12)
    def reserve(i):barrier.wait();return owner.reserve_slot(str(i),'secondary')
    with ThreadPoolExecutor(max_workers=12) as executor:results=list(executor.map(reserve,range(12)))
    assert sum(results)==3 and len(owner._pending_macs)==3

@pytest.mark.parametrize('enabled',[False,True])
def test_remembered_volume_read_flag_cached_without_disabling_writes(enabled):
    cfg,owner,lock=make({'GATT':{'PER_DEVICE_VOLUME':enabled}})
    cfg._loader._file_data['GATT']['PER_DEVICE_VOLUME']=not enabled
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        owner.set_vol('mac','71');lock.set_volume.assert_called_once_with('mac','71')
        assert owner.get_vol('mac','ff')==('71' if enabled else 'ff')
        lock.get_volume.return_value='82'
        assert owner.get_vol('mac','ff')==('82' if enabled else 'ff')
    assert lock.get_volume.call_count==(2 if enabled else 0)


def test_clear_and_role_replacement_preserve_state_and_volume_contract():
    _,owner,_=make({'APP':{'MAX_DEVICES':3,'SECONDARY_SINGLE_DEVICE_MODE':False}})
    owner.reserve_slot('mac','primary');owner.add('mac','Aid','primary','ff',reserved=True)
    owner.add('mac','Aid','secondary','ff')
    assert owner.primary_count()==0 and owner.secondary_count()==1 and owner.total()==1
    owner.set_vol('mac','70');owner.reserve_slot('pending','primary');owner.clear_all()
    assert owner.total()==0 and not owner._pending_macs
    assert owner.get_vol('mac','ff')=='70' # clear connections does not erase remembered volume
    assert owner.reserve_slot('new','primary')

@pytest.mark.parametrize('key', ['MAX_DEVICES','SECONDARY_MAX_CONNECTIONS','SECONDARY_SINGLE_DEVICE_MAX'])
@pytest.mark.parametrize('bad',[-1,17,True,False,1.5,'1.5','bad'])
def test_bad_capacity_rejected_by_preflight_and_before_owner_lock(key,bad):
    cfg=config({'APP':{key:bad}})
    assert any('APP.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with patch.object(module.threading,'RLock') as lock:
        with pytest.raises(ValueError):module.DeviceManager(cfg,Mock(),Mock(),Mock())
        lock.assert_not_called()


def test_zero_global_cap_rejected_without_clamping_or_resource_creation():
    cfg=config({'APP':{'MAX_DEVICES':0}})
    with patch.object(module.threading,'RLock') as lock:
        with pytest.raises(ValueError):module.DeviceManager(cfg,Mock(),Mock(),Mock())
        lock.assert_not_called()

@pytest.mark.parametrize('field',['secondary_single_device_mode','per_device_volume'])
@pytest.mark.parametrize('bad',[1,'true',None])
def test_direct_policy_boolean_requires_actual_bool(field,bad):
    with pytest.raises(ValueError):DeviceCapacitySettings(**{field:bad})


def test_source_precedence_frozen_snapshot_overlay_and_restart_classification():
    cfg=config({'APP':{'MAX_DEVICES':4}},['--app-max-devices=3'])
    with patch.dict('os.environ',{'ASHA_APP_MAX_DEVICES':'2'}):snapshot=DeviceCapacitySettings.from_config(cfg)
    assert snapshot.max_devices==2
    with pytest.raises(FrozenInstanceError):snapshot.max_devices=9
    session=SessionConfig(cfg);session.set('APP.MAX_DEVICES',5)
    assert DeviceCapacitySettings.from_config(session).max_devices==5 and snapshot.max_devices==2
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key,_ in snapshot.CONFIG_KEYS.values():assert handler.classify(key)=='session_restart'


def test_invalid_capacity_aborts_bootstrap_before_os_or_workers(tmp_path):
    from test_no_device_startup import invoke
    assert invoke(tmp_path,{'APP':{'PRIMARY_DEVICES':['Aid'],'MAX_DEVICES':1.5}})==4

