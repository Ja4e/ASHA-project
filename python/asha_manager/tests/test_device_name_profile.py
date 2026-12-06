"""Immutable name policy through real scanner, connector and recovery guard consumers."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock,patch
import pytest
from asha_manager.config.settings import DeviceNameSettings,ControllerSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth import manager as module
from asha_manager.bluetooth.connector import BluetoothConnector
from asha_manager.bluetooth.controller import _ControllerTransport
from test_configuration_rewiring import config,bootstrap_settings
from test_discovery_regex_profile import make_manager
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def source(primary=('left',),secondary=('right',),blacklist=('blocked',)):
    return {'APP':{'PRIMARY_DEVICES':list(primary),'SECONDARY_DEVICES':list(secondary)},'BLACKLIST':list(blacklist)}


def test_nondefault_primary_secondary_and_blacklist_reach_actual_consumers():
    cfg,settings,m=make_manager(config(source()))
    for mac,name in [('a','left aid'),('b','right aid'),('c','unrelated')]:
        m.scanner._maybe_dispatch(mac,name)
    assert [c.args[1:] for c in m.scanner._connect_pool.submit.call_args_list]==[('a','left aid'),('b','right aid')]
    assert m.connector._reject_reason('AA:BB:CC:DD:EE:01','left blocked','primary')=='filtered by blacklist'
    assert m.connector._reject_reason('AA:BB:CC:DD:EE:01','left allowed','primary') is None


def test_manager_settings_context_and_source_mutations_cannot_change_existing_owners():
    cfg,settings,m=make_manager(config(source()))
    force_fields(settings, primary_devices=('intruder',), secondary_devices=(), blacklist=())  # frozen carrier
    cfg._loader._file_data['APP']['PRIMARY_DEVICES']=['different']
    m.connect_context.primary_devices=['changed context'];m.connect_context.blacklist=[]
    assert m.scanner._matches_filters('left aid') and m.scanner._matches_filters('right aid')
    assert not m.scanner._matches_filters('intruder aid')
    assert m.connector._primary_devices==('left',) and m.connector._secondary_devices==('right',)
    assert m.connector._reject_reason('mac','blocked','primary')=='filtered by blacklist'
    fresh=DeviceNameSettings.from_config(cfg)
    assert fresh.primary_devices==('different',)
    # Carrier lists are caller-owned copies, so clearing them no
    # longer empties the loaded JSON; only the explicit source edit is visible.
    assert fresh.secondary_devices==('right',) and fresh.blacklist==('blocked',)


def test_direct_connector_copies_context_lists_before_later_mutation():
    _,_,m=make_manager()
    primary=['left'];secondary=['right'];blacklist=['blocked']
    context=m.connect_context
    context.primary_devices=primary;context.secondary_devices=secondary;context.blacklist=blacklist
    connector=BluetoothConnector(context,Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),
        m.connector.settings,Mock(),post_connect_executor=Mock(),audio_start_submitter=Mock())
    primary.clear();secondary.clear();blacklist.clear()
    assert connector._primary_devices==('left',) and connector._secondary_devices==('right',)
    assert connector._reject_reason('mac','blocked','primary')=='filtered by blacklist'


@pytest.mark.parametrize('name,expected',[
    ('left right','primary'),('left','primary'),('right','secondary'),('unmatched','secondary')])
def test_existing_role_precedence_and_direct_secondary_fallback_unchanged(name,expected):
    _,_,m=make_manager(config(source()))
    m.device_manager.is_connected.return_value=True
    m.connector._controller_result=Mock()
    assert m.connector.handle_device_found('AA:BB:CC:DD:EE:01',name) is True
    m.connector._controller_result.assert_called_once_with(expected,True)
    m.backend.connect.assert_not_called()


@pytest.mark.parametrize('mode,name,expected',[
    ('primary_only','right',False),('secondary_only','left',False),
    ('primary_only','left',True),('secondary_only','right',True)])
def test_mode_rules_are_not_frozen_or_reinterpreted_by_name_snapshot(mode,name,expected):
    _,_,m=make_manager(config(source()))
    m.device_manager.is_connected.return_value=True
    m.connect_context.mode_override=mode
    assert m.connector.handle_device_found('AA:BB:CC:DD:EE:01',name) is expected


def test_empty_entries_duplicates_and_case_sensitive_substrings_not_normalized():
    _,_,m=make_manager(config(source(primary=['','Aid','Aid'],secondary=[],blacklist=[])))
    assert m.connector._primary_devices==('','Aid','Aid')
    assert m.scanner._matches_filters('Aid device')
    assert not m.scanner._matches_filters('aid device')  # scanner ignores empty strings
    m.device_manager.is_connected.return_value=True;m.connector._controller_result=Mock()
    assert m.connector.handle_device_found('AA:BB:CC:DD:EE:01','unrelated') is True
    m.connector._controller_result.assert_called_once_with('primary',True)  # legacy empty substring
    _,_,blocked=make_manager(config(source(blacklist=[''])))
    assert blocked.connector._reject_reason('AA:BB:CC:DD:EE:01','anything','primary')=='filtered by blacklist'


def test_empty_lists_are_authoritative_not_replaced_by_defaults():
    data=source(primary=[],secondary=[],blacklist=[])
    data['APP']['FILTER_DFU']=False  # isolate blacklist semantics from independent DFU policy
    _,_,m=make_manager(config(data))
    assert not m.scanner._matches_filters('AudioStream Adapter DFU')
    assert m.connector._reject_reason('AA:BB:CC:DD:EE:01','AudioStream Adapter DFU','secondary') is None
    assert m._name_profile.blacklist==()


@pytest.mark.parametrize('name,key',list(DeviceNameSettings.CONFIG_KEYS.items()))
@pytest.mark.parametrize('bad',[None,[1],[{}],True])
def test_bad_direct_collections_rejected_before_manager_resources(name,key,bad):
    settings=bootstrap_settings('bt_manager_settings',config())
    force_fields(settings, **{name: bad})
    with patch.object(module,'ThreadPoolExecutor') as pool,patch.object(module,'BluetoothScanner') as scanner:
        with pytest.raises(ValueError):
            module.BluetoothManager(SimpleNamespace(logger=Mock()),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),settings,Mock())
        pool.assert_not_called();scanner.assert_not_called()


@pytest.mark.parametrize('key',list(DeviceNameSettings.CONFIG_KEYS.values()))
def test_bad_application_collection_rejected_by_preflight_and_profile(key):
    data=source()
    if key=='BLACKLIST':data[key]=[{'bad':'item'}]
    else:data['APP'][key.split('.')[1]]=[{'bad':'item'}]
    cfg=config(data)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):DeviceNameSettings.from_config(cfg)


@pytest.mark.parametrize('name,key',list(DeviceNameSettings.CONFIG_KEYS.items()))
def test_env_cli_json_precedence_and_reconstruction_classification(name,key):
    cfg=config(source(),argv=['--'+key.lower().replace('.','-').replace('_','-')+'=["cli"]'])
    assert getattr(DeviceNameSettings.from_config(cfg),name)==('cli',)
    with patch.dict('os.environ',{'ASHA_'+key.replace('.','_'):'[]'}):
        p=DeviceNameSettings.from_config(cfg)
    assert getattr(p,name)==()
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_existing_recovery_primary_guard_captures_same_source_without_radio_io():
    cfg=config(source())
    runner=Mock(side_effect=AssertionError('no commands allowed'))
    transport=_ControllerTransport(cfg,ControllerSettings(),runner=runner)
    cfg._loader._file_data['APP']['PRIMARY_DEVICES'][:]=['intruder']
    objects={transport.adapter:{},'/device':{transport.device_iface:{
        'Connected':{'type':'b','data':True},'Name':{'type':'s','data':'left aid'}}}}
    with patch.object(transport,'_json',return_value=objects):
        assert transport.primary_connected() is True
        objects['/device'][transport.device_iface]['Name']['data']='intruder aid'
        assert transport.primary_connected() is False
    runner.assert_not_called()
    assert transport.primary_names==('left',)


def test_profile_is_immutable_and_copies_lists_with_legacy_missing_defaults():
    raw=['left'];p=DeviceNameSettings(primary_devices=raw)
    raw.clear();assert p.primary_devices==('left',)
    assert DeviceNameSettings.capture(p) is p
    assert DeviceNameSettings.capture(SimpleNamespace())==DeviceNameSettings()
    with pytest.raises(FrozenInstanceError):p.primary_devices=()
    with pytest.raises(TypeError):p.CONFIG_KEYS['bad']='bad'

