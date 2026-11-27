"""User-selected default-template-only EXIT_CMD precedence; no native commands."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock,patch
import subprocess
import pytest
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import BluetoothctlCommandProfile
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.bluetoothctl import pool as module
from test_bluetoothctl_command_profile import make
from test_configuration_rewiring import config,bootstrap_settings
from test_configuration_rewiring import force_fields

ARGS=('AA:BB:CC:DD:EE:FF','1234','ff')
DEFAULT=DEFAULTS['GATT']['SCRIPT_TEMPLATE']
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield


def send(pool):
    child=Mock();child.returncode=0;child.communicate.return_value=('','')
    with patch.object(module.subprocess,'Popen',return_value=child) as spawn:
        assert pool.execute(*ARGS)
    spawn.assert_called_once();child.communicate.assert_called_once()
    return child.communicate.call_args.args[0]

@pytest.mark.parametrize('explicit',[False,True])
@pytest.mark.parametrize('exit_command',['quit','leave now','print 100%','print %s %%'])
def test_actual_default_script_uses_configured_literal_exit(explicit,exit_command):
    data={'BTP':{'EXIT_CMD':exit_command,'GATT_METHOD':'returncode'}}
    if explicit:data['GATT']={'SCRIPT_TEMPLATE':DEFAULT}
    _,_,pool=make(data)
    assert send(pool)=='connect '+ARGS[0]+'\ngatt.select-attribute 1234\ngatt.write ff\n'+exit_command+'\n'

@pytest.mark.parametrize('template',[
    'open %s\nselect %s\nwrite %s\ncustom-exit\n',
    DEFAULT+'\n',
    DEFAULT.replace('\n','\r\n'),
    'open %s\nselect %s\nwrite %s\nexit\n',
])
def test_custom_template_is_authoritative_byte_for_byte(template):
    _,_,pool=make({'BTP':{'EXIT_CMD':'never-insert-this','GATT_METHOD':'returncode'},'GATT':{'SCRIPT_TEMPLATE':template}})
    assert send(pool)==template % ARGS


def test_default_effective_script_is_unchanged():
    _,_,pool=make({'BTP':{'GATT_METHOD':'returncode'}})
    assert send(pool)==DEFAULT % ARGS


def test_source_mutation_partial_restart_and_pending_overlay_do_not_change_script():
    cfg,settings,pool=make({'BTP':{'EXIT_CMD':'bye','GATT_METHOD':'returncode'}})
    force_fields(settings, exit_cmd='changed');force_fields(settings, gatt_script_template='changed')
    cfg._loader._file_data['BTP']['EXIT_CMD']='changed'
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('operational lookup')),patch.object(module,'PersistentProcess'):
        pool.close_all(permanent=False);pool.start()
        assert send(pool).endswith('\nbye\n')
    session=SessionConfig(cfg);session.set('BTP.EXIT_CMD','new-session-exit')
    rebuilt=BluetoothctlCommandProfile.from_config(session)
    assert rebuilt.render_script(*ARGS).endswith('\nnew-session-exit\n')
    assert pool._command_profile.render_script(*ARGS).endswith('\nbye\n')
    with pytest.raises(FrozenInstanceError):pool._command_profile.returncode_template='changed'

@pytest.mark.parametrize('bad',['',' ','quit\nwrite ff','quit\r','quit\0','\ud800'])
@pytest.mark.parametrize('custom',[False,True])
def test_invalid_exit_rejects_before_resources_even_when_custom_script_wins(bad,custom):
    data={'BTP':{'EXIT_CMD':bad}}
    if custom:data['GATT']={'SCRIPT_TEMPLATE':'a %s\nb %s\nc %s\ncustom\n'}
    cfg=config(data)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(module.threading,'Lock') as lock,patch.object(module,'PersistentProcess') as child,patch.object(module.subprocess,'Popen') as spawn:
        with pytest.raises(ValueError):module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();child.assert_not_called();spawn.assert_not_called()


def test_precedence_reaches_actual_communicate_and_requires_session_restart():
    cfg=config({'BTP':{'EXIT_CMD':'file','GATT_METHOD':'returncode'}},argv=['--btp-exit-cmd=cli'])
    with patch.dict('os.environ',{'ASHA_BTP_EXIT_CMD':'env'}),patch.object(module,'PersistentProcess'):
        pool=module.BluetoothctlPool(bootstrap_settings('pool_settings',cfg),cfg,Mock())
    assert send(pool).endswith('\nenv\n')
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('BTP.EXIT_CMD')=='session_restart'


def test_timeout_drain_does_not_resubmit_script_or_commands():
    _,_,pool=make({'BTP':{'EXIT_CMD':'bye','GATT_METHOD':'returncode'}})
    child=Mock();child.communicate.side_effect=[subprocess.TimeoutExpired('fake',.1),('','')]
    with patch.object(module.subprocess,'Popen',return_value=child) as spawn:
        assert not pool.execute(*ARGS,timeout=.1)
    spawn.assert_called_once();child.kill.assert_called_once()
    assert child.communicate.call_count==2
    assert child.communicate.call_args_list[0].args[0].endswith('\nbye\n')
    assert child.communicate.call_args_list[1].args==()  # drain only, no write replay


def test_echo_mode_does_not_inject_exit_command():
    _,_,pool=make({'BTP':{'EXIT_CMD':'quit','WRITE_DELAY':'static:0'}})
    child=Mock();child.send.side_effect=[pool._connect_marker,'',pool._write_success_marker,pool._marker_prefix+'1'];pool._pool.append(child)
    assert pool.execute(*ARGS)
    assert len(child.send.call_args_list)==4
    assert all(c.args[0]!='quit' for c in child.send.call_args_list)

