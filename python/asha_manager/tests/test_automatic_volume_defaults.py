"""Explicit environment override affects automatic defaults, not manual values."""
import ast
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
from pathlib import Path
import pytest
from asha_manager.config.settings import AutomaticVolumeDefaults, ManualGattSettings
from asha_manager.config.loader import ConfigValidator, ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.gatt_manager import GattManager
from asha_manager.bluetooth.connector import BluetoothConnector
from asha_manager.bluetooth.reconnect import SecondaryReconnectionManager
from test_configuration_rewiring import config, bootstrap_settings

KEY='ENV.GATT_VOLUME_OVERRIDE_KEY'
@pytest.fixture(autouse=True)
def clean_env():
    with patch.dict('os.environ', {}, clear=True):yield

@pytest.mark.parametrize('value', ['00','7a','FF','0xA3'])
def test_override_reaches_actual_batch_write_and_saved_values_win(value):
    cfg=config({'GATT':{'VOLUME_VALUE':'11','VOLUME_SEC_VALUE':'22','FREQUENCY_INT':1}})
    with patch.dict('os.environ',{'ASHA_GATT_VOLUME_OVERRIDE':value}):
        settings=bootstrap_settings('gatt_settings',cfg)
    dm=Mock();dm.list_connected.return_value=[('P','primary','primary'),('S','secondary','secondary')]
    dm.get_vol.side_effect=lambda mac,default: '39' if mac=='S' else default
    backend=Mock();backend.write_characteristic.return_value=True
    with patch('asha_manager.bluetooth.gatt_manager.GATTOperationBatcher'):
        owner=GattManager(settings,Mock(),backend,dm)
    stop=Mock();stop.is_set.return_value=False;stop.wait.return_value=False
    owner._batcher.batch_gatt.side_effect=lambda devices,task,budget:[task(*d,stop,budget) for d in devices]
    # The carrier is frozen, so it cannot be mutated after capture.
    with pytest.raises(FrozenInstanceError):settings.volume_value='99'
    cfg._loader._file_data['GATT']['VOLUME_VALUE']='88'
    with patch.dict('os.environ',{'ASHA_GATT_VOLUME_OVERRIDE':'77'}),patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner.trigger_volume()
    assert [c.args[2] for c in backend.write_characteristic.call_args_list]==[value.lower().removeprefix('0x'),'39']

@pytest.mark.parametrize('owner_name',['reconnect_settings','gatt_settings','bt_manager_settings'])
def test_bootstrap_automatic_owners_and_capture_isolation(owner_name):
    cfg=config({'ENV':{'GATT_VOLUME_OVERRIDE_KEY':'CUSTOM_VOLUME'},'GATT':{'Volume':{'Value':'11'},'Volume_Sec':{'Value':'22'}}})
    with patch.dict('os.environ',{'CUSTOM_VOLUME':'a1','ASHA_GATT_VOLUME_OVERRIDE':'b2'}):
        settings=bootstrap_settings(owner_name,cfg)
    assert settings.volume_sec_value=='a1'
    if hasattr(settings,'volume_value'):assert settings.volume_value=='a1'
    if owner_name=='reconnect_settings':
        owner=SecondaryReconnectionManager.__new__(SecondaryReconnectionManager)
        owner._volume_sec_value=settings.volume_sec_value;owner._loudness=False;owner.device_manager=Mock()
        owner.device_manager.get_vol.side_effect=lambda mac,default:default
        assert owner._get_effective_volume('S')=='a1'
    elif owner_name=='bt_manager_settings':
        owner=BluetoothConnector.__new__(BluetoothConnector)
        owner._volume_value=settings.volume_value;owner._volume_sec_value=settings.volume_sec_value
        owner._loudness=False;owner.device_manager=Mock();owner.device_manager.get_vol.side_effect=lambda mac,default:default
        assert owner._get_effective_volume('P','primary')=='a1'
        assert owner._get_effective_volume('S','secondary')=='a1'


def test_normal_defaults_nested_precedence_and_manual_independence():
    cfg=config({'GATT':{'Volume':{'Value':'12'},'VOLUME_VALUE':'34','VOLUME_SEC_VALUE':'56'},'GTK':{'GATT':{'VOLUME_VALUE':'78'}}})
    base=AutomaticVolumeDefaults.from_config(cfg)
    assert (base.primary,base.secondary)==('12','56')
    with patch.dict('os.environ',{'ASHA_GATT_VOLUME_OVERRIDE':'9a'}):
        override=AutomaticVolumeDefaults.from_config(cfg)
        assert override.primary==override.secondary=='9a'
        assert ManualGattSettings.from_config(cfg).volume_value=='78'
        assert cfg.get('GATT.VOLUME_VALUE',str)=='12'
        from test_gatt_readback import make_ui
        ui=make_ui();ui.config=cfg;ui._configured_gatt_volume=ui.configured_gatt_volume(cfg);ui._initialize_gatt_config_value()
        ui._gatt_volume_entry.set_text.assert_called_once_with('0x12')
    with pytest.raises(FrozenInstanceError):override.primary='ff'


def test_selector_env_cli_json_prefix_and_session_reconstruction():
    cfg=config({'ENV':{'PREFIX':'AID_','GATT_VOLUME_OVERRIDE_KEY':'JSON_VOLUME'}},['--env-gatt-volume-override-key=CLI_VOLUME'])
    with patch.dict('os.environ',{'AID_ENV_GATT_VOLUME_OVERRIDE_KEY':'ENV_VOLUME','ENV_VOLUME':'ab','CLI_VOLUME':'bc','JSON_VOLUME':'cd'}):
        snapshot=AutomaticVolumeDefaults.from_config(cfg)
        assert snapshot.environment_name=='ENV_VOLUME' and snapshot.primary=='ab'
        session=SessionConfig(cfg);session.set(KEY,'CLI_VOLUME')
        assert AutomaticVolumeDefaults.from_config(session).primary=='bc'
        assert snapshot.primary=='ab'
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(KEY)=='session_restart'

@pytest.mark.parametrize('name',['', ' bad', 'bad ', 'a=b', 'x\0y'])
def test_invalid_selector_preflight(name):
    cfg=config({'ENV':{'GATT_VOLUME_OVERRIDE_KEY':name}})
    assert any(KEY in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError):AutomaticVolumeDefaults.from_config(cfg)

@pytest.mark.parametrize('value',['',' ','1','100','zz','random:1,2','ff\n','-1','ff ff'])
def test_invalid_environment_value_preflight_before_bootstrap_side_effects(value):
    cfg=config()
    with patch.dict('os.environ',{'ASHA_GATT_VOLUME_OVERRIDE':value}):
        assert any(KEY in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
        with pytest.raises(ValueError):AutomaticVolumeDefaults.from_config(cfg)


def test_capture_precedes_bootstrap_side_effects():
    import asha_manager.app.wiring as module
    tree=ast.parse(Path(module.__file__).read_text())
    capture=next(n for n in ast.walk(tree) if isinstance(n,ast.Assign) and any(isinstance(t,ast.Name) and t.id=='automatic_volume_defaults' for t in n.targets))
    calls=[n for n in ast.walk(tree) if isinstance(n,ast.Call) and isinstance(n.func,ast.Name) and n.func.id in ('prepare_bluetooth_os','enable_bluetooth','BluetoothctlPool','BluetoothManager')]
    assert calls and all(capture.lineno<c.lineno for c in calls)

@pytest.mark.parametrize('dtype',['primary','secondary'])
def test_streaming_script_receives_captured_automatic_default(dtype):
    from test_gatt_trigger_session import _make_monitor, MAC, NAME
    cfg=config()
    with patch.dict('os.environ',{'ASHA_GATT_VOLUME_OVERRIDE':'0x81'}):
        settings=bootstrap_settings('gatt_settings',cfg)
    monitor,_=_make_monitor();monitor._gatt_settings=settings
    proc=Mock(returncode=0,stdout='',stderr='')
    with patch('asha_manager.bluetooth.asha_monitor.subprocess.run',return_value=proc) as run,patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        monitor.perform_gatt_operations(MAC,NAME,dtype)
    assert 'gatt.write 81\n' in run.call_args.kwargs['input']
    run.assert_called_once()

@pytest.mark.parametrize('environment,argv,expected',[
    ({},[],('11','22')),
    ({},['--gatt-volume-value=33','--gatt-volume-sec-value=44'],('33','44')),
    ({'ASHA_GATT_VOLUME_VALUE':'55','ASHA_GATT_VOLUME_SEC_VALUE':'66'},['--gatt-volume-value=33'],('55','66')),
    ({'ASHA_GATT_VOLUME_VALUE':'55','ASHA_GATT_VOLUME_OVERRIDE':'77'},['--gatt-volume-value=33'],('77','77')),
])
def test_class_default_precedence_and_overriding_both_classes(environment,argv,expected):
    cfg=config({'GATT':{'Volume':{'Value':'11'},'VOLUME_VALUE':'99','Volume_Sec':{'Value':'22'}}},argv)
    with patch.dict('os.environ',environment):s=AutomaticVolumeDefaults.from_config(cfg)
    assert (s.primary,s.secondary)==expected


def test_invalid_override_exits_before_bootstrap_native_work():
    from asha_manager.cli import build_cli_parser
    from asha_manager.app.wiring import Bootstrap
    args=build_cli_parser().parse_args([])
    with patch.dict('os.environ',{'ASHA_GATT_VOLUME_OVERRIDE':'invalid'}),patch('asha_manager.app.wiring.os.path.isfile',return_value=False),patch('asha_manager.bluetooth.startup.prepare_bluetooth_os') as prepare,patch('asha_manager.app.wiring.BluetoothctlPool') as pool:
        with pytest.raises(SystemExit):Bootstrap.create(args)
        prepare.assert_not_called();pool.assert_not_called()


def test_captured_defaults_survive_source_change_and_new_session_rebuilds():
    cfg=config({'ENV':{'GATT_VOLUME_OVERRIDE_KEY':'ONE'}})
    with patch.dict('os.environ',{'ONE':'ab','TWO':'cd'}):
        old=AutomaticVolumeDefaults.from_config(cfg)
        cfg._loader._file_data['ENV']['GATT_VOLUME_OVERRIDE_KEY']='TWO'
        new=AutomaticVolumeDefaults.from_config(cfg)
        assert old.primary=='ab' and new.primary=='cd'
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in (KEY,'GATT.VOLUME_VALUE','GATT.VOLUME_SEC_VALUE'):
        assert classifier.classify(key)=='session_restart'

