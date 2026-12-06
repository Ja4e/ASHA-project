"""No-target headless startup exits before resources, never on discovery results."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock,patch
from contextlib import ExitStack
import json
import pytest
from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import NoDeviceStartupSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.app import wiring as bootstrap
from test_configuration_rewiring import config

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield

class ReachedStartup(RuntimeError):pass

def invoke(tmp_path,data,argv=(),allow=False):
    path=tmp_path/'config.json';path.write_text(json.dumps(data))
    args=build_cli_parser().parse_args(['--config',str(path),'--enable-bluetooth',*argv])
    with ExitStack() as stack:
        prepare=stack.enter_context(patch('asha_manager.bluetooth.startup.prepare_bluetooth_os',side_effect=ReachedStartup if allow else None))
        enable=stack.enter_context(patch('asha_manager.bluetooth.startup.enable_bluetooth',side_effect=ReachedStartup if allow else None))
        logging=stack.enter_context(patch.object(bootstrap,'setup_logging'))
        pool=stack.enter_context(patch.object(bootstrap,'BluetoothctlPool'))
        if allow:
            with pytest.raises(ReachedStartup):bootstrap.Bootstrap.create(args)
            assert prepare.call_count+enable.call_count==1
            code=None
        else:
            with pytest.raises(SystemExit) as result:bootstrap.Bootstrap.create(args)
            code=result.value.code;prepare.assert_not_called();enable.assert_not_called()
        logging.assert_not_called();pool.assert_not_called()
    return code

@pytest.mark.parametrize('code',[0,3,17,255])
def test_headless_empty_targets_exit_with_actual_configured_code_before_resources(tmp_path,code,capsys):
    assert invoke(tmp_path,{'APP':{'EXIT_CODE_NO_DEVICES':code},'GTK':{'ENABLED':False}})==code
    assert 'No configured primary or secondary device names' in capsys.readouterr().err

@pytest.mark.parametrize('gtk,primary,secondary',[
    (True,[],[]),(False,['Left'],[]),(False,[],['Right']),
    (False,['Left'],['Right']),(True,['Left'],[]),(False,[''],[])])
def test_only_exact_empty_lists_and_disabled_gtk_exit(tmp_path,gtk,primary,secondary):
    invoke(tmp_path,{'GTK':{'ENABLED':gtk},'APP':{'PRIMARY_DEVICES':primary,'SECONDARY_DEVICES':secondary}},allow=True)

@pytest.mark.parametrize('argv,env,expected',[
    ([],{},17),(['--app-exit-code-no-devices=23'],{},23),
    (['--app-exit-code-no-devices=23'],{'ASHA_APP_EXIT_CODE_NO_DEVICES':'29'},29)])
def test_exit_code_resolution_reaches_bootstrap_exit(tmp_path,argv,env,expected):
    with patch.dict('os.environ',env):
        assert invoke(tmp_path,{'APP':{'EXIT_CODE_NO_DEVICES':17}},argv)==expected


def test_canonical_empty_env_lists_win_over_file_targets(tmp_path):
    with patch.dict('os.environ',{'ASHA_APP_PRIMARY_DEVICES':'[]','ASHA_APP_SECONDARY_DEVICES':''}):
        assert invoke(tmp_path,{'APP':{'PRIMARY_DEVICES':['Left'],'SECONDARY_DEVICES':['Right']}})==3

@pytest.mark.parametrize('env',[{'PRI_O':'Left'},{'SEC_O':'Right'},{'ASHA_GTK_ENABLED':'true'}])
def test_compatibility_target_env_or_gtk_env_keeps_startup_available(tmp_path,env):
    with patch.dict('os.environ',env):invoke(tmp_path,{},allow=True)

@pytest.mark.parametrize('bad',[-1,256,True,False,1.5,'1.5','nan','random:1,2'])
def test_invalid_exit_code_is_config_error_not_no_device_exit(tmp_path,bad):
    cfg=config({'APP':{'EXIT_CODE_NO_DEVICES':bad}})
    assert any('APP.EXIT_CODE_NO_DEVICES' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError):NoDeviceStartupSettings.from_config(cfg)
    assert invoke(tmp_path,{'APP':{'EXIT_CODE_NO_DEVICES':bad}})==DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']


def test_snapshot_freezing_source_isolation_overlay_and_classification():
    data={'APP':{'PRIMARY_DEVICES':['Left'],'EXIT_CODE_NO_DEVICES':19},'GTK':{'ENABLED':False}}
    cfg=config(data);old=NoDeviceStartupSettings.from_config(cfg)
    data['APP']['PRIMARY_DEVICES'].clear();data['APP']['EXIT_CODE_NO_DEVICES']=27
    assert old.names.primary_devices==('Left',) and old.exit_code==19 and not old.should_exit
    with pytest.raises(FrozenInstanceError):old.exit_code=99
    fresh=NoDeviceStartupSettings.from_config(cfg);assert fresh.should_exit and fresh.exit_code==27
    session=SessionConfig(cfg);session.set('GTK.ENABLED',True)
    assert not NoDeviceStartupSettings.from_config(session).should_exit
    assert fresh.should_exit
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in ('APP.EXIT_CODE_NO_DEVICES','GTK.ENABLED','APP.PRIMARY_DEVICES','APP.SECONDARY_DEVICES'):
        assert handler.classify(key)=='session_restart'


def test_startup_guard_is_not_a_discovery_empty_result_policy(tmp_path):
    # Prove bootstrap reaches preparation based on configured names alone,
    # without calling a device enumerator or constructing a backend.
    with patch.object(bootstrap,'BluetoothManager') as manager,patch.object(bootstrap,'BluetoothCache') as cache:
        invoke(tmp_path,{'APP':{'PRIMARY_DEVICES':['currently absent aid']}},allow=True)
        manager.assert_not_called();cache.assert_not_called()


def test_custom_namespace_and_empty_default_configuration(tmp_path):
    with patch.dict('os.environ',{'AID_APP_EXIT_CODE_NO_DEVICES':'31'}):
        assert invoke(tmp_path,{'ENV':{'PREFIX':'AID_'}})==31
    assert NoDeviceStartupSettings.from_config(config()).should_exit

