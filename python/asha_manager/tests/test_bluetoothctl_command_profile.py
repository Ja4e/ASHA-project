"""Configured commands reach pool transports; no Bluetooth/process operations."""
from dataclasses import replace,FrozenInstanceError
from unittest.mock import Mock,patch
import pytest
from asha_manager.config.settings import BluetoothctlCommandProfile
from asha_manager.config.loader import ConfigValidator,ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.bluetoothctl import pool as module
from test_configuration_rewiring import config,bootstrap_settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

def make(data=None):
    data=dict(data or {});data['DBUS']={'AGENT':True}
    cfg=config(data);settings=bootstrap_settings('pool_settings',cfg)
    pool=module.BluetoothctlPool(settings,cfg,Mock())
    return cfg,settings,pool


def test_all_echo_commands_are_cached_and_reach_send_without_config_reads():
    cfg,settings,p=make({'BTP':{'CONNECT_CMD':'link','GATT_SELECT_ATTR_CMD':'choose','GATT_WRITE_CMD':'write-value','ECHO_CMD':'print','WRITE_DELAY':'static:0'}})
    force_fields(settings, connect_cmd='changed');cfg._loader._file_data['BTP']['GATT_WRITE_CMD']='changed'
    proc=Mock();proc.send.side_effect=[p._connect_marker,'',p._write_success_marker,p._marker_prefix+'1']
    p._pool.append(proc)
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late config')):
        assert p.execute('AA:BB:CC:DD:EE:FF','1234','ff')
    assert [c.args[0] for c in proc.send.call_args_list]==['link AA:BB:CC:DD:EE:FF','choose 1234','write-value ff','print '+p._marker_prefix+'1']


def test_info_pair_trust_and_controller_commands_reach_real_housekeeping():
    cfg,settings,p=make({'BTP':{'INFO_CMD':'inspect','PAIR_CMD':'bond','TRUST_CMD':'approve','DISCOVERABLE_OFF_CMD':'visible false','PAIRABLE_OFF_CMD':'bondable false'}})
    proc=Mock();proc.send_quiet.return_value='response';p._pool.append(proc)
    p.trust_and_pair('AA:BB:CC:DD:EE:FF');p.disable_discoverable_pairable()
    assert [c.args[0] for c in proc.send_quiet.call_args_list]==['inspect AA:BB:CC:DD:EE:FF','bond AA:BB:CC:DD:EE:FF','approve AA:BB:CC:DD:EE:FF','show','visible false','bondable false']
    drained=[];p._poll_services_resolved(proc,'AA:BB:CC:DD:EE:FF',drained)
    assert proc.send_quiet.call_args.args[0]=='inspect AA:BB:CC:DD:EE:FF'


def test_template_render_reaches_communicate_once_and_source_changes_do_not_apply():
    template='open %s\nchoose %s\nput %s\nprint 100%%\nquit\n'
    cfg,settings,p=make({'BTP':{'GATT_METHOD':'returncode'},'GATT':{'SCRIPT_TEMPLATE':template}})
    force_fields(settings, gatt_script_template='bad');cfg._loader._file_data['GATT']['SCRIPT_TEMPLATE']='bad'
    child=Mock();child.returncode=0;child.communicate.return_value=('','')
    with patch.object(module.subprocess,'Popen',return_value=child):assert p.execute('AA:BB:CC:DD:EE:FF','1234','ff')
    assert child.communicate.call_count==1
    assert child.communicate.call_args.args==('open AA:BB:CC:DD:EE:FF\nchoose 1234\nput ff\nprint 100%\nquit\n',)

@pytest.mark.parametrize('field,key,good,bad',[
    ('re_mac_pattern','MAC_PATTERN',('device','1234','ff'),('AA:BB:CC:DD:EE:FF','1234','ff')),
    ('re_gatt_uuid_short_pattern','GATT_UUID_SHORT_PATTERN',('AA:BB:CC:DD:EE:FF','short','ff'),('AA:BB:CC:DD:EE:FF','1234','ff')),
    ('re_gatt_uuid_long_pattern','GATT_UUID_LONG_PATTERN',('AA:BB:CC:DD:EE:FF','long','ff'),('AA:BB:CC:DD:EE:FF','12345678-1234-1234-1234-123456789abc','ff')),
    ('re_gatt_value_pattern','GATT_VALUE_PATTERN',('AA:BB:CC:DD:EE:FF','1234','value'),('AA:BB:CC:DD:EE:FF','1234','ff')),
])
def test_each_custom_grammar_controls_actual_admission(field,key,good,bad):
    expected={'MAC_PATTERN':'device','GATT_UUID_SHORT_PATTERN':'short','GATT_UUID_LONG_PATTERN':'long','GATT_VALUE_PATTERN':'value'}[key]
    _,settings,p=make({'REGEX':{key:'^'+expected+'$'}})
    force_fields(settings, **{field: '^changed$'})
    with patch.object(p,'_execute_echo',return_value=True) as send:
        assert p.execute(*good);assert not p.execute(*bad)
    send.assert_called_once()
    with pytest.raises(TypeError):p._command_profile.regexes[field]=None

@pytest.mark.parametrize('which',[0,1,2])
@pytest.mark.parametrize('control',['\n','\r','\0'])
def test_permissive_regex_cannot_authorize_new_cli_lines(which,control):
    _,_,p=make({'REGEX':{'MAC_PATTERN':'.*','GATT_UUID_SHORT_PATTERN':'.*','GATT_VALUE_PATTERN':'.*'}})
    args=['address','uuid','value'];args[which]+=control+'quit'
    with patch.object(p,'_execute_echo') as send,patch.object(p,'_pop') as pop:
        assert not p.execute(*args)
        if which==0:
            p.trust_and_pair(args[0]);assert not p.wait_services_resolved(args[0])
        send.assert_not_called();pop.assert_not_called()

@pytest.mark.parametrize('key,value',[(key,'\nquit') for key in BluetoothctlCommandProfile.CONFIG_KEYS.values() if key.startswith('BTP.')]+[
 ('GATT.SCRIPT_TEMPLATE','%s %s'),('GATT.SCRIPT_TEMPLATE','%s %s %d'),('GATT.SCRIPT_TEMPLATE','%s %s %s %'),
 ('REGEX.MAC_PATTERN','('),('REGEX.GATT_UUID_SHORT_PATTERN',''),('REGEX.GATT_UUID_LONG_PATTERN','('),('REGEX.GATT_VALUE_PATTERN','(')])
def test_invalid_profile_rejected_before_pool_resources(key,value):
    sec,name=key.split('.');cfg=config({sec:{name:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(module.threading,'Lock') as lock,patch.object(module,'PersistentProcess') as child:
        with pytest.raises(ValueError):module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();child.assert_not_called()


def test_canonical_precedence_compatibility_and_all_key_classification():
    cfg=config({'BTP':{'PAIR_CMD':'file-pair'}},argv=['--btp-pair-cmd=cli-pair'])
    with patch.dict('os.environ',{'ASHA_BTP_PAIR_CMD':'env-pair'}):profile=BluetoothctlCommandProfile.from_config(cfg)
    assert profile.pair_cmd=='env-pair'
    with pytest.raises(FrozenInstanceError):profile.pair_cmd='changed'
    assert replace(profile,re_mac_pattern='').re_mac_pattern==BluetoothctlCommandProfile().re_mac_pattern
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in profile.CONFIG_KEYS.values():assert classifier.classify(key)=='session_restart'

