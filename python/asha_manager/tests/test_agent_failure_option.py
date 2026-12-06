from unittest.mock import Mock, patch
import pytest
from test_dbus_lifecycle_optional import lifecycle, manager
from test_dbus_proxy_architecture import _GLibTestBase
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.schema import CONFIG_SCHEMA


def test_option_defaults_off():
    o,p=lifecycle(True,False)
    assert not o.proceed_on_failure
    assert DEFAULTS['DBUS']['AGENT_PROCEED_ON_FAILURE'] is False
    assert CONFIG_SCHEMA['DBUS.AGENT_PROCEED_ON_FAILURE']['type'] is bool

@pytest.mark.parametrize('agent_enabled', [True, False])
def test_unsupported_opt_in_rejected_before_transport_creation(agent_enabled):
    from asha_manager.bluetooth.lifecycle import BluetoothDBusLifecycle
    from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
    cfg = ConfigResolver(ConfigLoader({}, file_data={'DBUS': {
        'AGENT': agent_enabled, 'AGENT_PROCEED_ON_FAILURE': True}}), DEFAULTS)
    backend = Mock()
    with patch('asha_manager.bluetooth.lifecycle.DBusLifecycleSettings.from_config',
               wraps=__import__('asha_manager.config.settings', fromlist=['DBusLifecycleSettings']).DBusLifecycleSettings.from_config) as resolve:
        with pytest.raises(ValueError, match='AGENT_PROCEED_ON_FAILURE=True is unsupported'):
            BluetoothDBusLifecycle(cfg, backend, Mock())
        resolve.assert_called_once_with(cfg)
    assert backend.mock_calls == []
    errors = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    assert any('DBUS.AGENT_PROCEED_ON_FAILURE' in error for error in errors)


def test_success_keeps_strict_path_even_when_option_enabled():
    o,p=lifecycle(True,False);o.proceed_on_failure=True;o.start()
    p.complete_agent_startup.assert_called_once_with(False)
    p.continue_without_agent.assert_not_called();assert not o.agent_fallback

@pytest.mark.parametrize('stage',['start_transport','complete_agent_startup','register_lifecycle_agent'])
def test_option_does_not_mask_transport_or_adapter_failure(stage):
    o,p=lifecycle(True,False);o.proceed_on_failure=True
    getattr(p,stage).side_effect=RuntimeError('unavailable')
    with pytest.raises(RuntimeError,match='Bluetooth startup stopped'):o.start()
    assert not o.started
    p.continue_without_agent.assert_not_called()


def test_agent_off_ignores_failure_option():
    o,p=lifecycle(False,True);o.proceed_on_failure=True;o.start()
    p.register_lifecycle_agent.assert_not_called();p.continue_without_agent.assert_not_called()

class MandatoryRegistrationTests(_GLibTestBase):
    def test_interface_rejects_legacy_fallback_even_if_enabled(self):
        dev,_=self._make_device_obj();i=self._make_iface(dev)
        i.config=Mock();i.config.get.return_value=True;i._finish_startup=Mock()
        with pytest.raises(RuntimeError,match='mandatory'):i.continue_without_agent()
        i._finish_startup.assert_not_called()

    def test_interface_rejects_legacy_fallback_when_disabled(self):
        dev,_=self._make_device_obj();i=self._make_iface(dev);i._finish_startup=Mock()
        with pytest.raises(RuntimeError,match='mandatory'):i.continue_without_agent()
        i._finish_startup.assert_not_called()

    def test_facade_rejects_legacy_fallback(self):
        p=self._proxy_cls.__new__(self._proxy_cls);p._call=Mock()
        with pytest.raises(RuntimeError,match='mandatory'):p.continue_without_agent()
        p._call.assert_not_called()

@pytest.mark.parametrize('use_dbus', [True, False])
@pytest.mark.parametrize('failure', [RuntimeError('registration failed'), TimeoutError('unknown outcome')])
def test_default_barrier_preserves_registration_failure_matrix(use_dbus, failure):
    o, p = lifecycle(True, True)
    p.register_lifecycle_agent.side_effect = failure
    m = manager(o, use_dbus=use_dbus)
    with pytest.raises(RuntimeError, match='Bluetooth startup stopped'):
        o.start()
    assert not o.started and not o.agent_fallback
    p.continue_without_agent.assert_not_called()
    p.complete_agent_startup.assert_not_called()
    with pytest.raises(RuntimeError, match='must complete'):
        m.start()
    m.scanner.start.assert_not_called()
    with patch('asha_manager.bluetooth.manager.cached_cmd') as cli:
        m.stop()
    assert cli.call_count == 2
    p.unregister_lifecycle_agent.assert_called_once()
    p.power_off_lifecycle.assert_called_once()

