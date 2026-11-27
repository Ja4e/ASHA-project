"""User-defined APP.POLL_DEVICES_ENABLED scope, with no radio/process/thread I/O."""
from dataclasses import replace
from unittest.mock import Mock,patch
import pytest
from asha_manager.bluetooth import scanner as module
from asha_manager.config.settings import ScannerSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_scanner_profiles import make
from test_configuration_rewiring import config,bootstrap_settings

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('native',[False,True])
def test_false_disables_all_scanner_owned_automatic_entry_points(native):
    _,m,_=make({'APP':{'POLL_DEVICES_ENABLED':False}},native=native)
    callback=Mock();m.set_device_callback(callback)
    with patch.object(module.threading,'Thread') as thread,patch.object(module.subprocess,'Popen') as popen:
        assert m.start() is False
        m._enumerate_worker();m._scan_worker_bluetoothctl()
        m._maybe_dispatch('mac','target')
        assert m._on_device_found('mac','target') is False
        assert m.stop() is True
    thread.assert_not_called();popen.assert_not_called();callback.assert_not_called()
    m.backend.scan_devices.assert_not_called()
    m.backend._proxy.start_scan.assert_not_called();m.backend._proxy.stop_scan.assert_not_called()
    m._connect_pool.submit.assert_not_called();assert not m._processed
    # Pool allocation is inert; terminal stop still releases its owned executor.
    m._connect_pool.shutdown.assert_called_once()

@pytest.mark.parametrize('native,workers',[(False,2),(True,1)])
def test_true_preserves_automatic_startup_paths(native,workers):
    _,m,_=make({'APP':{'POLL_DEVICES_ENABLED':True}},native=native)
    with patch.object(module.threading,'Thread') as thread:
        assert m.start() is True
    assert thread.call_count==workers
    assert m.backend._proxy.start_scan.call_count==int(native)


def test_source_false_to_true_requires_reconstruction():
    cfg,m,_=make({'APP':{'POLL_DEVICES_ENABLED':False}})
    cfg._loader._file_data['APP']['POLL_DEVICES_ENABLED']=True
    assert m.start() is False
    assert bootstrap_settings('scanner_settings',cfg).poll_devices_enabled is True


def test_false_leaves_shared_backend_manual_operations_available():
    _,m,_=make({'APP':{'POLL_DEVICES_ENABLED':False}},native=True)
    m.start();m.stop()
    # No monkeypatching/closing of the shared backend or proxy as a side effect.
    m.backend.close.assert_not_called();m.backend._proxy.stop.assert_not_called()
    m.backend.connect('manual-address')
    m.backend.connect.assert_called_once_with('manual-address')


def test_false_beats_default_true_through_env_cli_json():
    cfg=config({'APP':{'POLL_DEVICES_ENABLED':True}},argv=['--app-poll-devices-enabled'])
    with patch.dict('os.environ',{'ASHA_APP_POLL_DEVICES_ENABLED':'false'}):
        settings=bootstrap_settings('scanner_settings',cfg)
    assert settings.poll_devices_enabled is False
    assert not ConfigValidator.validate(config({'APP':{'POLL_DEVICES_ENABLED':False}}),CONFIG_SCHEMA)


def test_bad_boolean_rejected_before_pool_or_threads():
    cfg=config({'APP':{'POLL_DEVICES_ENABLED':'maybe'}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):ScannerSettings.from_config(cfg)
    _,m,_=make()
    with pytest.raises(ValueError):replace(m.settings,poll_devices_enabled=0)
    session=SessionConfig(config());session.set('APP.POLL_DEVICES_ENABLED','maybe')
    assert ConfigValidator.validate(session,CONFIG_SCHEMA)


def test_policy_is_session_reconstruction_not_backend_restart():
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.POLL_DEVICES_ENABLED')=='session_restart'

