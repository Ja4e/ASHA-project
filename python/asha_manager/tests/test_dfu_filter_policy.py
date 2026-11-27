"""User-selected independent DFU gate: real admission/manual consumers, fake I/O."""
from dataclasses import replace,FrozenInstanceError
from unittest.mock import Mock,patch
import pytest
from asha_manager.config.settings import DfuFilterSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth import manual_gatt
from test_configuration_rewiring import config
from test_discovery_regex_profile import make_manager
from test_configuration_rewiring import force_fields

MAC='AA:BB:CC:DD:EE:01'

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(enabled=True,blacklist=None,pattern=None):
    data={'APP':{'PRIMARY_DEVICES':['target'],'FILTER_DFU':enabled},'BLACKLIST':blacklist or []}
    if pattern is not None:data['REGEX']={'DFU_PATTERN':pattern}
    return make_manager(config(data))


@pytest.mark.parametrize('name', ['DFU','target dfu','target DfU mode','DFU-target','target (DFU)','target.DFU'])
def test_enabled_standalone_token_blocks_real_scanner_and_connector(name):
    _,_,m=make()
    m.scanner._maybe_dispatch(MAC,name)
    assert m.scanner._on_device_found(MAC,name) is False
    m.scanner._connect_pool.submit.assert_not_called()
    assert not m.scanner._processed
    assert m.connector.handle_device_found(MAC,name) is False
    m.backend.connect.assert_not_called();m.backend.write_characteristic.assert_not_called()
    assert m.connector._reject_reason(MAC,name,'primary')=='filtered by DFU policy'


@pytest.mark.parametrize('name',['target DFUish','target preDFU','target _DFU','target DFU_','target éDFU','target DFU9','target normal'])
def test_word_boundary_nonmatches_remain_eligible(name):
    _,_,m=make();m.scanner._maybe_dispatch(MAC,name)
    m.scanner._connect_pool.submit.assert_called_once()
    assert m.connector._reject_reason(MAC,name,'primary') is None


def test_false_reaches_scanner_dispatch_callback_and_connector_not_just_diagnostics():
    _,_,m=make(False)
    callback=Mock(return_value=True);m.scanner.set_device_callback(callback)
    m.scanner._maybe_dispatch(MAC,'target DFU')
    m.scanner._connect_pool.submit.assert_called_once()
    assert m.scanner._on_device_found(MAC,'target DFU') is None  # existing worker callback API
    assert MAC in m.scanner._processed
    callback.assert_called_once_with(MAC,'target DFU')
    m.device_manager.is_connected.return_value=True
    assert m.connector.handle_device_found(MAC,'target DFU') is True


@pytest.mark.parametrize('enabled',[False,True])
def test_explicit_blacklist_still_rejects_independently(enabled):
    _,_,m=make(enabled,['target DFU'])
    assert m.connector._reject_reason(MAC,'target DFU','primary')=='filtered by blacklist'
    assert m.connector.handle_device_found(MAC,'target DFU') is False


def test_default_true_is_now_effective_even_with_empty_blacklist():
    _,_,m=make_manager(config({'APP':{'PRIMARY_DEVICES':['target']},'BLACKLIST':[]}))
    assert m._dfu_profile.filter_dfu is True
    assert m.connector.handle_device_found(MAC,'target dfu') is False
    m.scanner._maybe_dispatch(MAC,'target dfu');m.scanner._connect_pool.submit.assert_not_called()


@pytest.mark.parametrize('native',[False,True])
def test_enumeration_uses_gate_without_disabling_scan_or_shared_backend(native):
    _,_,m=make();m.scanner._use_dbus=native
    m.backend.scan_devices.return_value={MAC:'target DFU','other':'target normal'}
    with patch.object(m.scanner._scan_stop,'wait',return_value=True):m.scanner._enumerate_worker()
    m.backend.scan_devices.assert_called_once()
    assert m.scanner._connect_pool.submit.call_args.args[1:]==('other','target normal')
    m.backend.close.assert_not_called()


def test_scan_stream_custom_pattern_and_cached_factory_reach_actual_admission():
    cfg,settings,m=make(pattern=r'(?i)bootloader')
    cfg._loader._file_data['REGEX']['DFU_PATTERN']='never-match';force_fields(settings, dfu_pattern='never-match')
    cfg._loader._file_data['APP']['FILTER_DFU']=False;force_fields(settings, filter_dfu=False)
    with patch('re.compile',side_effect=AssertionError('operational regex compile')):
        m.scanner.consume_scan_chunk('',f'[NEW] Device {MAC} target BootLoader\n'.encode())
        m.scanner._connect_pool.submit.assert_not_called()
        assert m.connector._reject_reason(MAC,'target BootLoader','primary')=='filtered by DFU policy'
        m.scanner._maybe_dispatch('other','target DFU')
        m.scanner._connect_pool.submit.assert_called_once()
    assert not DfuFilterSettings.from_config(cfg).filter_dfu
    assert m.scanner._dfu_profile is m.connector._dfu_profile is m._dfu_profile
    with pytest.raises(FrozenInstanceError):m._dfu_profile.filter_dfu=False


def test_manual_gatt_for_named_dfu_device_remains_independent():
    cfg=config({'APP':{'FILTER_DFU':True},'BLACKLIST':[]})
    backend=Mock();backend.write_manual_characteristic.return_value=True
    devices=Mock();devices.list_connected.return_value=[(MAC,'target DFU','primary')]
    with patch.object(manual_gatt,'ThreadPoolExecutor'):
        controller=manual_gatt.ManualGattController(cfg,backend,devices,Mock(),Mock())
    cancel=Mock();cancel.is_set.return_value=False
    controller._run(devices.list_connected(),controller._settings(),'0xE0',1,cancel)
    backend.write_manual_characteristic.assert_called_once()
    assert backend.write_manual_characteristic.call_args.args[0]==MAC
    backend.write_characteristic.assert_not_called()


@pytest.mark.parametrize('data',[
    {'APP':{'FILTER_DFU':'maybe'}}, {'REGEX':{'DFU_PATTERN':''}},
    {'REGEX':{'DFU_PATTERN':'('}}, {'APP':{'FILTER_DFU':False},'REGEX':{'DFU_PATTERN':'('}},
])
def test_invalid_policy_rejected_before_owner_resources(data):
    cfg=config(data)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):DfuFilterSettings.from_config(cfg)


def test_false_and_custom_pattern_env_cli_precedence_and_classification():
    cfg=config({'APP':{'FILTER_DFU':True}},argv=['--app-filter-dfu','--regex-dfu-pattern=cli'])
    with patch.dict('os.environ',{'ASHA_APP_FILTER_DFU':'false','ASHA_REGEX_DFU_PATTERN':'env'}):
        p=DfuFilterSettings.from_config(cfg)
    assert p.filter_dfu is False and p.dfu_pattern=='env'
    assert not p.rejects('env')
    for key in DfuFilterSettings.CONFIG_KEYS.values():
        assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'
    with pytest.raises(ValueError):replace(p,filter_dfu=1)


@pytest.mark.parametrize('enabled',[False,True])
def test_secondary_reconnect_admission_respects_same_policy_before_queue_or_bookkeeping(enabled):
    from asha_manager.bluetooth import reconnect
    from test_configuration_rewiring import bootstrap_settings
    cfg=config({'APP':{'FILTER_DFU':enabled}})
    settings=bootstrap_settings('reconnect_settings',cfg)
    with patch.object(reconnect,'ThreadPoolExecutor'):
        manager=reconnect.SecondaryReconnectionManager(settings,Mock(),Mock(),Mock(),Mock())
    manager.start(MAC,'target DFU')
    if enabled:
        manager.executor.submit.assert_not_called()
        assert not manager._stop_events and not manager._worker_gens and not manager._lost_device_names
    else:
        manager.executor.submit.assert_called_once()
        assert MAC in manager._stop_events
    manager.backend.connect.assert_not_called()

