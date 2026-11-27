"""Approved PRI_O/SEC_O meaning via existing resolver and name consumers."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock,patch,mock_open
import json
import pytest
from asha_manager.config.settings import DeviceNameSettings
from asha_manager.config.loader import ConfigValidator,ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config
from test_discovery_regex_profile import make_manager

ROLES=[('PRI_O_KEY','PRIMARY_DEVICES','primary_name','primary_devices'),('SEC_O_KEY','SECONDARY_DEVICES','secondary_name','secondary_devices')]
@pytest.fixture(autouse=True)
def clean_env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('selector,key,field,device_field',ROLES)
@pytest.mark.parametrize('raw,expected',[
    ('left, right',['left','right']),('["Aid, Left", "Aid", "Aid", ""]',['Aid, Left','Aid','Aid','']),
    ('',[]),('[]',[])])
def test_selected_variable_beats_cli_file_with_existing_list_grammar(selector,key,field,device_field,raw,expected):
    with patch.dict('os.environ',{'CUSTOM_NAMES':raw}):
        cfg=config({'ENV':{selector:'CUSTOM_NAMES'},'APP':{key:['file']}},['--app-'+key.lower().replace('_','-')+'=cli'])
        assert cfg.get('APP.'+key,list)==expected
        assert getattr(DeviceNameSettings.from_config(cfg),device_field)==tuple(expected)

@pytest.mark.parametrize('selector,key,field,device_field',ROLES)
@pytest.mark.parametrize('canonical',['canonical','[]',''])
def test_canonical_environment_wins_including_empty(selector,key,field,device_field,canonical):
    with patch.dict('os.environ',{'CUSTOM_NAMES':'compatibility','ASHA_APP_'+key:canonical}):
        cfg=config({'ENV':{selector:'CUSTOM_NAMES'}})
        assert cfg.get('APP.'+key,list)==([] if canonical in ('','[]') else ['canonical'])

@pytest.mark.parametrize('selector,key,field,device_field',ROLES)
def test_selector_precedence_namespace_absolute_name_and_cache(selector,key,field,device_field):
    data={'ENV':{'PREFIX':'AID_',selector:'FILE_NAMES'}}
    argv=['--env-'+selector.lower().replace('_','-')+'=CLI_NAMES']
    with patch.dict('os.environ',{'AID_ENV_'+selector:'ENV_NAMES','ENV_NAMES':'chosen','AID_ENV_NAMES':'wrong','CLI_NAMES':'cli'}):
        cfg=config(data,argv)
        assert cfg.get('ENV.'+selector,str)=='ENV_NAMES'
        assert cfg.get('APP.'+key,list)==['chosen']
        profile=cfg._loader._device_list_environment
        with pytest.raises(FrozenInstanceError):setattr(profile,field,'CLI_NAMES')
        with patch.dict('os.environ',{'AID_ENV_'+selector:'CLI_NAMES'}):
            assert cfg.get('ENV.'+selector,str)=='ENV_NAMES'
            assert cfg.get('APP.'+key,list)==['chosen']
            assert config(data,argv).get('APP.'+key,list)==['cli']


def test_both_defaults_feed_actual_scanner_role_selection_and_source_isolation():
    with patch.dict('os.environ',{'PRI_O':'Left','SEC_O':'Right'}):
        cfg=config();_,_,manager=make_manager(cfg)
    manager.device_manager.is_connected.return_value=True
    manager.connector._controller_result=Mock()
    with patch.dict('os.environ',{'PRI_O':'Intruder','SEC_O':''}),patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        for mac,name in [('a','Left aid'),('b','Right aid'),('c','Intruder aid')]:
            manager.scanner._maybe_dispatch(mac,name)
        assert [c.args[1:] for c in manager.scanner._connect_pool.submit.call_args_list]==[('a','Left aid'),('b','Right aid')]
        assert manager.connector.handle_device_found('AA:BB:CC:DD:EE:01','Left aid')
        manager.connector._controller_result.assert_called_with('primary',True)
        assert manager.connector.handle_device_found('AA:BB:CC:DD:EE:02','Right aid')
        manager.connector._controller_result.assert_called_with('secondary',True)
    assert manager.connector._primary_devices==('Left',)
    assert manager.connector._secondary_devices==('Right',)
    manager.backend.connect.assert_not_called()

@pytest.mark.parametrize('selector,key,field,device_field',ROLES)
@pytest.mark.parametrize('bad',['',' bad','bad ','a=b','x\0y',False,[]])
def test_invalid_selector_fails_loader_capture(selector,key,field,device_field,bad):
    with pytest.raises(ValueError,match='ENV.'+selector):config({'ENV':{selector:bad}})

@pytest.mark.parametrize('selector,key,field,device_field',ROLES)
@pytest.mark.parametrize('raw',['[broken','[1]','[{}]'])
def test_invalid_list_fails_preflight_and_owner_profile(selector,key,field,device_field,raw):
    with patch.dict('os.environ',{'CUSTOM_NAMES':raw}):
        cfg=config({'ENV':{selector:'CUSTOM_NAMES'}})
        assert any('APP.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
        with pytest.raises(ValueError):DeviceNameSettings.from_config(cfg)

@pytest.mark.parametrize('selector,key,field,device_field',ROLES)
def test_overlay_selector_requires_new_loader_after_save(selector,key,field,device_field,tmp_path):
    with patch.dict('os.environ',{'ONE':'original','TWO':'new'}):
        cfg=config({'ENV':{selector:'ONE'}})
        old=DeviceNameSettings.from_config(cfg)
        session=SessionConfig(cfg);session.set('ENV.'+selector,'TWO')
        assert session.get('APP.'+key,list)==['original']
        dest=tmp_path/'config.json';session.save(str(dest))
        new=DeviceNameSettings.from_config(config(json.loads(dest.read_text())))
        assert getattr(old,device_field)==('original',) and getattr(new,device_field)==('new',)
        session.set('APP.'+key,['explicit overlay'])
        assert session.get('APP.'+key,list)==['explicit overlay']
        assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('ENV.'+selector)=='session_restart'


def test_unset_selected_names_keep_cli_json_and_manual_settings_independent():
    from asha_manager.config.settings import ManualGattSettings
    cfg=config({'APP':{'PRIMARY_DEVICES':['file'],'SECONDARY_DEVICES':['secondary']}},['--app-primary-devices=cli'])
    assert DeviceNameSettings.from_config(cfg).primary_devices==('cli',)
    assert DeviceNameSettings.from_config(cfg).secondary_devices==('secondary',)
    before=ManualGattSettings.from_config(cfg)
    with patch.dict('os.environ',{'PRI_O':'other','SEC_O':'different'}):
        assert ManualGattSettings.from_config(cfg)==before


def test_invalid_selector_stops_bootstrap_before_os_or_logging(capsys):
    from asha_manager.app import wiring as bootstrap
    from asha_manager.cli import build_cli_parser
    args=build_cli_parser().parse_args(['--enable-bluetooth','--config','/unused/config.json'])
    with patch('builtins.open',mock_open(read_data=json.dumps({'ENV':{'PRI_O_KEY':''}}))),patch.object(bootstrap,'setup_logging') as logging,patch('asha_manager.bluetooth.startup.prepare_bluetooth_os') as prepare,patch('asha_manager.bluetooth.startup.enable_bluetooth') as enable:
        with pytest.raises(SystemExit):bootstrap.Bootstrap.create(args)
        logging.assert_not_called();prepare.assert_not_called();enable.assert_not_called()
    assert 'ENV.PRI_O_KEY' in capsys.readouterr().err

