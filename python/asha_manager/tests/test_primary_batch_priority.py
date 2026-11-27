"""User-selected primary-first known-device batches; no threads or native I/O."""
from dataclasses import replace,FrozenInstanceError
from unittest.mock import Mock,patch
from types import SimpleNamespace
import pytest
from asha_manager.bluetooth import scanner as module
from asha_manager.config.settings import ScannerSettings
from asha_manager.config.loader import ConfigValidator,ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config,bootstrap_settings

@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

def make(enabled=True,native=False,primary=None,secondary=None,**app):
    cfg=config({'APP':dict(PRIORITY_PRIMARY=enabled,**app)})
    settings=replace(bootstrap_settings('scanner_settings',cfg),use_dbus=native)
    primary=['Primary'] if primary is None else primary
    secondary=['Secondary'] if secondary is None else secondary
    with patch.object(module,'ThreadPoolExecutor'):
        scanner=module.BluetoothScanner(settings,SimpleNamespace(event_bus=Mock(),re_new=Mock(),re_chg=Mock()),Mock(),primary,secondary,Mock())
    return cfg,scanner

def enumerate_once(m,devices):
    m.backend.scan_devices.return_value=devices
    with patch.object(m._scan_stop,'wait',return_value=True):m._enumerate_worker()
    return [call.args[1] for call in m._connect_pool.submit.call_args_list]

@pytest.mark.parametrize('native',[False,True])
@pytest.mark.parametrize('enabled,expected',[(True,['p2','p1','s2','s1']),(False,['s2','p2','s1','p1'])])
def test_actual_enumeration_and_dispatch_submit_in_selected_order(native,enabled,expected):
    _,m=make(enabled,native)
    assert enumerate_once(m,{'s2':'Secondary two','p2':'Primary two','s1':'Secondary one','p1':'Primary one'})==expected
    assert set(m._processed)=={'p1','p2','s1','s2'}

@pytest.mark.parametrize('primary,names,expected',[
    ([],['Secondary one','Secondary two'],[0,1]),
    ([''],['Secondary one','Primary two'],[0,1]),
    (['Primary'],['secondary','primary','Primary valid','Secondary'],[2,0,1,3]),
    (['Aid'],['Aid Secondary','Aid Primary','Secondary'],[0,1,2]),
    (['one','two'],['Secondary','Primary two','Primary one','unmatched'],[1,2,0,3]),
])
def test_stable_partition_preserves_existing_case_sensitive_substring_semantics(primary,names,expected):
    _,m=make(primary=primary)
    m._maybe_dispatch=Mock()
    m.backend.scan_devices.return_value=dict(enumerate(names))
    with patch.object(m._scan_stop,'wait',return_value=True):m._enumerate_worker()
    assert [c.args[0] for c in m._maybe_dispatch.call_args_list]==expected


def test_priority_does_not_bypass_dfu_admission_or_unknown_name_filter():
    _,m=make()
    assert enumerate_once(m,{'s':'Secondary valid','dfu':'Primary DFU','x':'unknown','p':'Primary valid'})==['p','s']
    assert 'dfu' not in m._processed and 'x' not in m._processed


def test_live_discovery_dispatch_keeps_arrival_order():
    _,m=make(True)
    for mac,name in [('s','Secondary'),('p','Primary')]:m._maybe_dispatch(mac,name)
    assert [c.args[1] for c in m._connect_pool.submit.call_args_list]==['s','p']


def test_disabled_discovery_remains_disabled_even_with_priority():
    _,m=make(True,POLL_DEVICES_ENABLED=False)
    m._enumerate_worker()
    m.backend.scan_devices.assert_not_called();m._connect_pool.submit.assert_not_called()


def test_stop_after_first_submission_prevents_remaining_dispatch():
    _,m=make()
    m._connect_pool.submit.side_effect=lambda *args:(m._scan_stop.set(),Mock())[1]
    assert enumerate_once(m,{'s':'Secondary','p':'Primary','p2':'Primary two'})==['p']

@pytest.mark.parametrize('enabled',[False,True])
def test_batch_is_copied_before_callbacks_mutate_backend_mapping(enabled):
    _,m=make(enabled)
    devices={'s':'Secondary','p':'Primary'}
    m._maybe_dispatch=Mock(side_effect=lambda *args:devices.clear())
    m.backend.scan_devices.return_value=devices
    with patch.object(m._scan_stop,'wait',return_value=True):m._enumerate_worker()
    assert [c.args[0] for c in m._maybe_dispatch.call_args_list]==(['p','s'] if enabled else ['s','p'])
    m.logger.error.assert_not_called()


def test_capture_isolation_pending_overlay_and_reconstruction():
    names=['Primary'];cfg,m=make(True,primary=names)
    names[:]=['Secondary'];cfg._loader._file_data['APP']['PRIORITY_PRIMARY']=False
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('operational lookup')):
        assert enumerate_once(m,{'s':'Secondary','p':'Primary'})==['p','s']
    session=SessionConfig(cfg);session.set('APP.PRIORITY_PRIMARY',False)
    assert ScannerSettings.from_config(session).priority_primary is False
    assert m.settings.priority_primary is True
    with pytest.raises(FrozenInstanceError):m.settings.priority_primary=False
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.PRIORITY_PRIMARY')=='session_restart'


def test_default_activation_and_canonical_env_cli_precedence():
    assert ScannerSettings.from_config(config()).priority_primary is True
    cfg=config({'APP':{'PRIORITY_PRIMARY':True}},argv=['--no-app-priority-primary'])
    assert bootstrap_settings('scanner_settings',cfg).priority_primary is False
    with patch.dict('os.environ',{'ASHA_APP_PRIORITY_PRIMARY':'true'}):
        assert bootstrap_settings('scanner_settings',cfg).priority_primary is True

@pytest.mark.parametrize('bad',[None,1,'bad'])
def test_direct_invalid_boolean_rejected_before_executor(bad):
    cfg,m=make()
    values={f:getattr(m.settings,f) for f in ScannerSettings.CONFIG_KEYS};values['priority_primary']=bad
    with patch.object(module,'ThreadPoolExecutor') as pool:
        with pytest.raises(ValueError):module.BluetoothScanner(SimpleNamespace(**values),SimpleNamespace(),Mock(),[],[],Mock())
        pool.assert_not_called()
    if bad is not None:
        cfg._loader._file_data['APP']['PRIORITY_PRIMARY']='invalid'
        assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)

