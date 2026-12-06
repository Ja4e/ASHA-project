"""User-approved compatibility names; inert protocol consumers only."""
import importlib.util
import json
import sys
from pathlib import Path
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch, mock_open
import pytest
from asha_manager.config.settings import CONFIG_COMPATIBILITY_KEYS, AdvertisementSettings, BluetoothObjectSettings
from asha_manager.config.loader import ConfigValidator, ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config
from test_advertisement_profiles import isolated_advertisement_module

PAIRS=[(alias, canonical) for alias, canonical in CONFIG_COMPATIBILITY_KEYS.items()
       if alias.startswith('BT.') and canonical.startswith('DBUS.')]
@pytest.fixture(autouse=True)
def clean_env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('alias,canonical',PAIRS)
@pytest.mark.parametrize('tier',['file','cli','env'])
def test_each_spelling_same_tier_canonical_wins_both_read_directions(alias,canonical,tier):
    suffix=alias.split('.')[1]
    data={};argv=[];env={}
    if tier=='file':data={'BT':{suffix:'legacy'},'DBUS':{suffix:'canonical'}}
    if tier=='cli':argv=['--'+canonical.lower().replace('.','-').replace('_','-')+'=canonical','--'+alias.lower().replace('.','-').replace('_','-')+'=legacy']
    if tier=='env':env={'ASHA_'+alias.replace('.','_'):'legacy','ASHA_'+canonical.replace('.','_'):'canonical'}
    cfg=config(data,argv)
    with patch.dict('os.environ',env):
        assert cfg.get(alias,str)==cfg.get(canonical,str)=='canonical'
        assert cfg.get_raw(alias)==cfg.get_raw(canonical)=='canonical'

@pytest.mark.parametrize('alias,canonical',PAIRS)
@pytest.mark.parametrize('higher',['legacy_env','canonical_env','legacy_cli','canonical_cli'])
def test_cross_spelling_tier_order(alias,canonical,higher):
    suffix=alias.split('.')[1];data={'BT':{suffix:'file_legacy'},'DBUS':{suffix:'file_canonical'}}
    highkey=alias if higher.startswith('legacy') else canonical
    lowkey=canonical if highkey==alias else alias
    flag=lambda k:'--'+k.lower().replace('.','-').replace('_','-')
    argv=[flag(lowkey)+'=lower'] if higher.endswith('env') else [flag(highkey)+'=higher']
    env={'ASHA_'+highkey.replace('.','_'):'higher'} if higher.endswith('env') else {}
    with patch.dict('os.environ',env):
        cfg=config(data,argv)
        assert cfg.get(alias,str)==cfg.get(canonical,str)=='higher'

@pytest.mark.parametrize('alias,canonical',PAIRS)
def test_custom_prefix_and_registered_defaults(alias,canonical):
    suffix=alias.split('.')[1]
    cfg=config({'ENV':{'PREFIX':'AID_'}})
    with patch.dict('os.environ',{'AID_'+alias.replace('.','_'):'chosen','ASHA_'+canonical.replace('.','_'):'ignored'}):
        assert cfg.get(canonical,str)==cfg.get(alias,str)=='chosen'
    from asha_manager.config.defaults import DEFAULTS
    assert cfg.get(alias,str)==cfg.get(canonical,str)==DEFAULTS['DBUS'][suffix]

@pytest.mark.parametrize('alias,canonical',PAIRS)
def test_overlay_aliases_rebuild_save_and_canonical_ties(alias,canonical,tmp_path):
    cfg=config();session=SessionConfig(cfg)
    session.set(alias,'legacy')
    assert session.get(canonical,str)==session.get_raw(canonical)=='legacy'
    assert session.is_set_in_session(canonical)
    session.set(canonical,'canonical');session.set(alias,'later_legacy')
    assert session.get(alias,str)==session.get(canonical,str)=='canonical'
    dest=tmp_path/'config.json';session.save(str(dest))
    loaded=config(json.loads(dest.read_text()))
    assert loaded.get(alias,str)==loaded.get(canonical,str)=='canonical'
    errors,warnings=ConfigValidator.file_diagnostics(json.loads(dest.read_text()))
    # the save writes ONE canonical path and drops the alias spellings: no conflicting pair is left behind
    assert not errors and not any('conflicts' in w for w in warnings)
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    assert classifier.classify(alias)==classifier.classify(canonical)=='session_restart'

@pytest.fixture
def advertisement():
    with isolated_advertisement_module() as module:
        yield module


@pytest.fixture
def native(advertisement):
    name='asha_manager.bluetooth.backend._compatibility_test'
    missing=object();old=sys.modules.get(name,missing)
    path=Path(__file__).resolve().parents[1]/'bluetooth/backend/dbus.py'
    spec=importlib.util.spec_from_file_location(name,path);module=importlib.util.module_from_spec(spec)
    sys.modules[name]=module
    try:
        spec.loader.exec_module(module)
        yield module
    finally:
        if old is missing:sys.modules.pop(name,None)
        else:sys.modules[name]=old


def test_legacy_adapter_selection_registration_export_and_no_late_lookup(native,advertisement):
    cfg=config({'BT':{'ADAPTER_PATH':'/test/hci7','AD_MANAGER_IFACE':'test.AdManager','AD_PATH_BASE':'/test/export'},'DBUS':{'AGENT':True}})
    bus=Mock()
    with patch.object(native.dbus,'SystemBus',return_value=bus):
        owner=native.BluezDBusInterface(cfg,Mock())
    profile=AdvertisementSettings.from_config(cfg)
    adv=advertisement.Advertisement(bus,3,profile)
    assert adv.get_path()=='/test/export3'
    cfg._loader._file_data['BT'].update(ADAPTER_PATH='/changed',AD_MANAGER_IFACE='changed.Manager',AD_PATH_BASE='/changed/export')
    iface=Mock();iface.GetManagedObjects.return_value={'/test/hci7':{'org.bluez.Adapter1':{}}}
    owner._trace_iface=Mock(return_value=iface)
    owner._begin_call=Mock()
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        owner.adapter=owner._get_adapter()
        assert bus.get_object.call_args.args==('org.bluez','/test/hci7')
        owner.register_advertisement(adv)
        assert owner._trace_iface.call_args.args[1]=='test.AdManager'
        assert iface.RegisterAdvertisement.call_args.args[0]=='/test/export3'
        owner.begin_register_advertisement(adv,Mock())
        assert owner._begin_call.call_args.args[1:3]==('test.AdManager','RegisterAdvertisement')
        owner.begin_unregister_advertisement(adv,Mock())
        assert owner._begin_call.call_args.args[1:3]==('test.AdManager','UnregisterAdvertisement')
        owner.unregister_advertisement(adv)
        assert iface.UnregisterAdvertisement.call_args.args[0]=='/test/export3'
        with patch.object(native.dbus,'Interface',return_value=iface),patch.object(native.dbus,'Boolean',side_effect=lambda value,**kw:value):
            owner.power_off_lifecycle()
        assert iface.Set.call_args.args==('org.bluez.Adapter1','Powered',False)
    assert profile.adapter_path=='/test/hci7' and owner._adapter_path=='/test/hci7'
    with pytest.raises(FrozenInstanceError):owner._object_settings.adapter_path='/changed'
    assert BluetoothObjectSettings.from_config(cfg).adapter_path=='/changed'

@pytest.mark.parametrize('suffix,bad',[('ADAPTER_PATH','relative'),('ADAPTER_PATH','/bad-path'),('AD_MANAGER_IFACE','invalid'),('AD_MANAGER_IFACE','a..b'),('AD_PATH_BASE','/bad//base'),('AD_PATH_BASE','relative')])
def test_invalid_legacy_profile_preflight_and_direct_native_before_bus(native,suffix,bad):
    cfg=config({'BT':{suffix:bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch.object(native.dbus,'SystemBus') as bus,patch.object(native.threading,'Lock') as lock:
        with pytest.raises(ValueError):native.BluezDBusInterface(cfg,Mock())
        bus.assert_not_called();lock.assert_not_called()

@pytest.mark.parametrize('alias,canonical',PAIRS)
def test_canonical_valid_value_wins_over_shadowed_invalid_alias(alias,canonical):
    from asha_manager.config.defaults import DEFAULTS
    suffix=alias.split('.')[1]
    cfg=config({'BT':{suffix:'bad-value'},'DBUS':{suffix:DEFAULTS['DBUS'][suffix]}})
    assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)


def test_invalid_legacy_profile_aborts_before_os_prepare(capsys):
    from asha_manager.app import wiring as bootstrap
    from asha_manager.cli import build_cli_parser
    args=build_cli_parser().parse_args(['--enable-bluetooth','--config','/unused/config.json'])
    with patch('builtins.open',mock_open(read_data=json.dumps({'BT':{'ADAPTER_PATH':'bad-path'}}))),patch.object(bootstrap,'setup_logging') as logging,patch('asha_manager.bluetooth.startup.prepare_bluetooth_os') as prepare,patch('asha_manager.bluetooth.startup.enable_bluetooth') as enable:
        with pytest.raises(SystemExit):bootstrap.Bootstrap.create(args)
    logging.assert_not_called();prepare.assert_not_called();enable.assert_not_called()
    assert 'DBUS.ADAPTER_PATH' in capsys.readouterr().err

