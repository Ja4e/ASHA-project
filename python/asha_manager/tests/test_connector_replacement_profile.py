"""Real pre-connect replacement block, with all backend mutations mocked."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch, call
import pytest
from asha_manager.config.settings import ConnectorPreparationSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth import connector as cm
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('existing',['none','same','different','case-different'])
@pytest.mark.parametrize('manual',[False,True])
@pytest.mark.parametrize('live_old',[False,True])
def test_actual_replacement_order_source_isolation_and_manual_bypass(enabled,existing,manual,live_old):
    cfg=config({'APP':{'ALLOW_MAC_REPLACEMENT':enabled}})
    settings=bootstrap_settings('connector_settings',cfg); force_fields(settings, pre_connect_delay=0)
    owner=make_connector(settings)
    force_fields(settings, allow_mac_replacement=not enabled)
    cfg._loader._file_data['APP']['ALLOW_MAC_REPLACEMENT']=not enabled
    owner._reject_reason=Mock(return_value=None)
    owner.device_manager.is_connected.return_value=False
    owner.backend.is_connected=Mock(return_value=live_old)
    owner.device_manager.reserve_slot.return_value=True
    owner._connection_delay.is_active.return_value=False
    owner._adopt_if_already_connected=Mock(return_value=False)
    owner._live_primary_mac=Mock(return_value=None)
    owner._is_obsolete=Mock(return_value=False)
    owner.backend.manual_pairing=SimpleNamespace(INITIAL_DELAY=0) if manual else None
    old_mac={'same':'AA','different':'BB','case-different':'aa','none':None}[existing]
    owner.device_manager.find_device_by_name.return_value=(SimpleNamespace(mac=old_mac,dtype='secondary') if old_mac else None)
    owner._connect_device=Mock(return_value=False)
    order=Mock()
    for name,method in [('disconnect',owner.backend.disconnect),('remove_backend',owner.backend.remove),
                        ('remove_tracked',owner.device_manager.remove),('cancel_reconnect',owner._reconnect_manager.cancel),
                        ('connect',owner._connect_device)]:
        order.attach_mock(method,name)
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        assert owner._handle_device_found('AA','device') is False
    eligible=enabled and not manual and existing in ('different','case-different')
    replace=eligible and not live_old
    expected=[]
    if replace:
        expected=[call.disconnect(old_mac),call.remove_backend(old_mac),call.remove_tracked(old_mac),call.cancel_reconnect(old_mac)]
    expected.append(call.connect('AA','secondary'))
    assert order.mock_calls==expected
    assert owner.device_manager.find_device_by_name.call_count==int(enabled and not manual)
    if enabled and not manual: owner.device_manager.find_device_by_name.assert_called_once_with('device')
    # Live check only for a different-MAC same-name record; a still-connected
    # old MAC is a different device and must never be disconnected/removed.
    if eligible: owner.backend.is_connected.assert_called_once_with(old_mac)
    else: owner.backend.is_connected.assert_not_called()

@pytest.mark.parametrize('bad',[None,0,1,'true','false'])
def test_invalid_typed_before_resources(bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError,match='APP.ALLOW_MAC_REPLACEMENT'):
            make_connector(_settings(allow_mac_replacement=bad))
    semaphore.assert_not_called()


def test_invalid_source_preflight_and_bootstrap():
    cfg=config({'APP':{'ALLOW_MAC_REPLACEMENT':'invalid'}})
    assert any('APP.ALLOW_MAC_REPLACEMENT' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectorPreparationSettings.capture(bootstrap_settings('connector_settings',cfg))


def test_precedence_overlay_frozen_default_and_classification():
    cfg=config({'APP':{'ALLOW_MAC_REPLACEMENT':False}},['--allow-mac-replacement'])
    with patch.dict('os.environ',{'ASHA_APP_ALLOW_MAC_REPLACEMENT':'false'}): old=ConnectorPreparationSettings.from_config(cfg)
    assert old.allow_mac_replacement is False
    assert ConnectorPreparationSettings.from_config(cfg).allow_mac_replacement is True
    overlay=SessionConfig(cfg); overlay.set('APP.ALLOW_MAC_REPLACEMENT',False)
    assert ConnectorPreparationSettings.from_config(overlay).allow_mac_replacement is False
    assert old.allow_mac_replacement is False
    with pytest.raises(FrozenInstanceError): old.allow_mac_replacement=True
    assert ConnectorPreparationSettings.capture(SimpleNamespace()).allow_mac_replacement is True
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.ALLOW_MAC_REPLACEMENT')=='session_restart'

