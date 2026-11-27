"""Profile -> real manager/scanner/connector consumers; no native/process startup."""
from contextlib import ExitStack
from dataclasses import FrozenInstanceError,replace
from types import SimpleNamespace
from unittest.mock import Mock,patch
import pytest
from asha_manager.bluetooth import manager as module
from asha_manager.bluetooth import scanner as scan_module
from asha_manager.config.settings import DiscoveryRegexSettings
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config,bootstrap_settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make_manager(cfg=None,settings=None):
    cfg=cfg or config({'APP':{'PRIMARY_DEVICES':['target']}})
    settings=settings or bootstrap_settings('bt_manager_settings',cfg)
    context=SimpleNamespace(logger=Mock(),runtime=Mock(),event_bus=Mock(),mode_override=None,config=cfg)
    with ExitStack() as stack:
        for cls in ('GattManager','AshaMonitor','ConnectionMonitor','ThreadPoolExecutor'):
            stack.enter_context(patch.object(module,cls))
        stack.enter_context(patch.object(scan_module,'ThreadPoolExecutor'))
        manager=module.BluetoothManager(context,Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),
            settings,Mock(),scanner_settings=bootstrap_settings('scanner_settings',cfg),
            connector_settings=bootstrap_settings('connector_settings',cfg))
    return cfg,settings,manager


@pytest.mark.parametrize('key,prefix',[('NEW_PATTERN','N'),('CHG_PATTERN','C'),('DEVICE_PATTERN','D')])
def test_custom_capture_grammar_reaches_real_scanner_dispatch(key,prefix):
    cfg=config({'APP':{'PRIMARY_DEVICES':['target']},'REGEX':{key:rf'^{prefix} (ID-[0-9]+)(:) (.*)$'}})
    _,_,m=make_manager(cfg)
    m.scanner._process_scan_line(f'{prefix} ID-7: target aid')
    assert m.scanner._connect_pool.submit.call_args.args[1:]==('ID-7','target aid')
    role={'NEW_PATTERN':'new','CHG_PATTERN':'chg','DEVICE_PATTERN':'device'}[key]
    assert getattr(m.scanner,'_re_'+role) is getattr(m._discovery_profile,role+'_regex')


def test_custom_mac_pattern_reaches_real_connector_admission_and_preserves_match_semantics():
    _,_,m=make_manager(config({'REGEX':{'MAC_PATTERN':r'^ID-[0-9]+'}}))
    assert m.connector._re_mac is m._discovery_profile.mac_regex
    assert m.connector._reject_reason('ID-7suffix','target','primary') is None
    assert m.connector._reject_reason('AA:BB:CC:DD:EE:01','target','primary')=='invalid mac pattern'
    m.backend.connect.assert_not_called()  # admission is not physical connection proof


def test_all_four_source_and_manager_settings_edits_leave_existing_consumers_unchanged():
    patterns={key:r'^OLD (ID-[0-9]+)(:) (.*)$' for key in ('NEW_PATTERN','CHG_PATTERN','DEVICE_PATTERN')}
    patterns['MAC_PATTERN']=r'^OLD$'
    cfg,settings,m=make_manager(config({'APP':{'PRIMARY_DEVICES':['target']},'REGEX':patterns}))
    for name,key in DiscoveryRegexSettings.CONFIG_KEYS.items():
        force_fields(settings, **{name: r'^NEW (X)(:) (.*)$'})
        cfg._loader._file_data['REGEX'][key.split('.')[1]]=r'^NEXT (X)(:) (.*)$'
    with patch('re.compile',side_effect=AssertionError('operational regex compile')):
        m.scanner._process_scan_line('OLD ID-7: target')
        assert m.connector._reject_reason('OLD','target','primary') is None
    assert m.scanner._connect_pool.submit.call_args.args[1:]==('ID-7','target')
    fresh=DiscoveryRegexSettings.from_config(cfg)
    assert all(getattr(fresh,name).startswith('^NEXT') for name in fresh.CONFIG_KEYS)
    with pytest.raises(FrozenInstanceError):m._discovery_profile.re_new_pattern='changed'
    with pytest.raises(TypeError):m._discovery_profile.CONFIG_KEYS['other']='other'


@pytest.mark.parametrize('key',['NEW_PATTERN','CHG_PATTERN','DEVICE_PATTERN'])
@pytest.mark.parametrize('pattern',['(',r'^no-groups$',r'^(one)(two)$'])
def test_bad_discovery_grammar_rejected_before_owner_resources(key,pattern):
    cfg=config({'REGEX':{key:pattern}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch.object(module,'ThreadPoolExecutor') as pool,patch.object(module,'BluetoothScanner') as scanner:
        with pytest.raises(ValueError):DiscoveryRegexSettings.from_config(cfg)
        # Valid syntax with bad group count must also fail at direct manager entry.
        if pattern!='(':
            settings=bootstrap_settings('bt_manager_settings',cfg)
            with pytest.raises(ValueError):
                module.BluetoothManager(SimpleNamespace(logger=Mock()),Mock(),Mock(),Mock(),Mock(),
                    Mock(),Mock(),Mock(),settings,Mock())
        pool.assert_not_called();scanner.assert_not_called()


@pytest.mark.parametrize('key',list(DiscoveryRegexSettings.CONFIG_KEYS.values()))
def test_invalid_syntax_in_any_application_regex_rejected_globally(key):
    cfg=config({'REGEX':{key.split('.')[1]:'['}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):DiscoveryRegexSettings.from_config(cfg)


@pytest.mark.parametrize('role',['new','chg','mac'])
def test_existing_empty_application_fallback_is_retained(role):
    name=f're_{role}_pattern';key=DiscoveryRegexSettings.CONFIG_KEYS[name]
    cfg=config({'REGEX':{key.split('.')[1]:''}})
    assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    profile=DiscoveryRegexSettings.from_config(cfg)
    assert getattr(profile,name)==DEFAULTS['REGEX'][key.split('.')[1]]


def test_device_application_empty_stays_rejected_but_direct_legacy_empty_falls_back():
    cfg=config({'REGEX':{'DEVICE_PATTERN':''}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):DiscoveryRegexSettings.from_config(cfg)
    profile=DiscoveryRegexSettings.capture(SimpleNamespace(re_device_pattern=''))
    assert profile.device_regex.pattern==DEFAULTS['REGEX']['DEVICE_PATTERN']


@pytest.mark.parametrize('role',['device','mac'])
def test_legacy_direct_invalid_syntax_warns_and_falls_back(role):
    logger=Mock()
    profile=DiscoveryRegexSettings.capture(SimpleNamespace(**{f're_{role}_pattern':'('}),logger=logger)
    assert getattr(profile,role+'_regex').pattern==DEFAULTS['REGEX'][role.upper()+'_PATTERN']
    logger.warning.assert_called_once()


@pytest.mark.parametrize('role',['new','chg'])
def test_legacy_direct_new_chg_invalid_syntax_keeps_characterized_fatal_policy(role):
    with pytest.raises(SystemExit) as error:
        DiscoveryRegexSettings.capture(SimpleNamespace(**{f're_{role}_pattern':'('}),logger=Mock())
    assert error.value.code==DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']


@pytest.mark.parametrize('key',list(DiscoveryRegexSettings.CONFIG_KEYS.values()))
def test_env_cli_json_precedence_reaches_cached_grammar(key):
    suffix=key.split('.')[1]
    cfg=config({'REGEX':{suffix:r'^FILE (a)(b)(c)$'}},argv=['--'+key.lower().replace('.','-').replace('_','-')+'=^CLI (a)(b)(c)$'])
    field=next(n for n,k in DiscoveryRegexSettings.CONFIG_KEYS.items() if k==key)
    assert getattr(DiscoveryRegexSettings.from_config(cfg),field).startswith('^CLI')
    with patch.dict('os.environ',{'ASHA_'+key.replace('.','_'):r'^ENV (a)(b)(c)$'}):
        profile=DiscoveryRegexSettings.from_config(cfg)
    assert getattr(profile,field).startswith('^ENV')
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_default_lines_and_optional_name_still_work():
    _,_,m=make_manager()
    for marker,mac,suffix in [('[NEW]','AA:BB:CC:DD:EE:01','target'),('[CHG]','AA:BB:CC:DD:EE:02','Name: target'),('', 'AA:BB:CC:DD:EE:03','target')]:
        line=f'{marker} Device {mac} {suffix}'.strip()
        m.scanner._process_scan_line(line)
    assert m.scanner._connect_pool.submit.call_count==3
    assert m.connector._reject_reason('AA:BB:CC:DD:EE:01','target','primary') is None
    assert m.connector._reject_reason('invalid','target','primary')=='invalid mac pattern'


def test_profile_capture_of_profile_is_identity_and_non_string_direct_input_rejected():
    p=DiscoveryRegexSettings()
    assert DiscoveryRegexSettings.capture(p) is p
    with pytest.raises(ValueError):replace(p,re_chg_pattern=None)

