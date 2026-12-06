"""Non-default consumer and snapshot regressions. No native bus/radio/GTK loop."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import BluetoothCacheSettings, GtkSettings
from asha_manager.core.event_bus import EventBus
from asha_manager.core.state import RuntimeState
from test_configuration_rewiring import bootstrap_settings
from test_bluetooth_startup import Clock


def config(data=None):
    return SessionConfig(ConfigResolver(ConfigLoader({}, file_data=data or {}), DEFAULTS))


@pytest.fixture(autouse=True)
def clean_env(monkeypatch):
    import os
    for key in tuple(os.environ):
        if key.startswith('ASHA_'):
            monkeypatch.delenv(key)


@pytest.mark.parametrize('per_call,total,read_elapsed,expected', [
    (.25, 10., 0., .25), (5., 10., 0., 5.),
    (5., 1., .75, .25), (.25, 1., .9, .1),
])
def test_configured_property_budget_reaches_real_set_call(per_call, total, read_elapsed, expected):
    from asha_manager.bluetooth import startup
    cfg = config({'STARTUP': {'PROPERTY_CALL_TIMEOUT': per_call}, 'DBUS': {
        'STARTUP_TIMEOUT': total, 'STARTUP_POLL_INTERVAL': .01, 'SERVICE_NAME': 'test.bluez',
        'ADAPTER_PATH': '/test/adapter', 'ADAPTER_IFACE': 'test.Adapter',
        'PROPERTIES_IFACE': 'test.Properties'}})
    clock = Clock()
    props = NS(Set=Mock())
    calls = []
    def get_all(iface, timeout):
        calls.append((iface, timeout))
        if len(calls) == 1:
            clock.t += read_elapsed
            return {'Powered': False, 'PowerState': 'off'}
        return {'Powered': True, 'PowerState': 'on'}
    props.GetAll = Mock(side_effect=get_all)
    bus = NS(get_object=Mock(return_value=object()), close=Mock())
    dbus = NS(SystemBus=Mock(return_value=bus), Interface=Mock(return_value=props), Boolean=lambda value, **kw: bool(value))
    original_wait = startup.wait_until_ready
    def wait(*args, **kwargs):
        return original_wait(*args, **kwargs, clock=clock.now, sleep=clock.sleep)
    def mutate_source(*args, **kwargs):
        # OS preparation must not cause a later re-resolution of this operation.
        cfg.set('STARTUP.PROPERTY_CALL_TIMEOUT', 99.)
        cfg.set('DBUS.ADAPTER_IFACE', 'changed.Adapter')
    with patch.dict('sys.modules', {'dbus': dbus}), \
         patch.object(startup, 'prepare_bluetooth_os', side_effect=mutate_source), \
         patch.object(startup, 'wait_until_ready', side_effect=wait):
        startup.enable_bluetooth(cfg, report=Mock())
    assert calls[0] == ('test.Adapter', min(per_call, total))
    props.Set.assert_called_once()
    assert props.Set.call_args.args == ('test.Adapter', 'Powered', True)
    assert props.Set.call_args.kwargs['timeout'] == pytest.approx(expected)
    assert dbus.Interface.call_args.args[1] == 'test.Properties'
    assert bus.get_object.call_args.args == ('test.bluez', '/test/adapter')
    bus.close.assert_called_once()


def test_read_exhausting_deadline_cannot_issue_set():
    from asha_manager.bluetooth.startup import wait_until_ready, BluetoothStartupError
    clock = Clock(); write = Mock()
    def read(budget):
        assert budget == 1.
        clock.t += 1.
        return {'Powered': False}
    with pytest.raises(BluetoothStartupError):
        wait_until_ready(read, write, timeout=1., property_call_timeout=5.,
                         clock=clock.now, sleep=clock.sleep, report=Mock())
    write.assert_not_called()


def test_device_enumeration_uses_cached_configured_regex_and_copied_command():
    from asha_manager.bluetooth.cache import BluetoothCache
    grammar = r'^Peer (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2})=(.*)$'
    cfg = config({'REGEX': {'DEVICE_PATTERN': grammar},
                  'BTP': {'BLUETOOTHCTL_CMD': ['custom-bt', '--flag']},
                  'BT_CACHE': {'DEVICES_COMMAND': 'custom devices'}})
    settings = bootstrap_settings('cache_settings', cfg)
    cache = BluetoothCache(settings, Mock())
    compiled = cache._device_pattern
    cfg.set('REGEX.DEVICE_PATTERN', 'broken')
    cfg.set('BTP.BLUETOOTHCTL_CMD', ['changed'])
    with patch('asha_manager.bluetooth.cache.cached_cmd', return_value=(
            'Peer AA:BB:CC:DD:EE:FF=Aid\nDevice 11:22:33:44:55:66 Ignored')) as run:
        assert cache.get_devices() == {'AA:BB:CC:DD:EE:FF': 'Aid'}
    assert run.call_args.args[0] == ['custom-bt', '--flag', 'custom devices']
    assert cache._device_pattern is compiled
    argv = ['bt']; direct = BluetoothCacheSettings(1., .1, argv)
    argv.append('unexpected')
    assert direct.bluetoothctl_cmd == ('bt',)
    with pytest.raises(FrozenInstanceError):
        direct.ttl = 999


@pytest.mark.parametrize('pattern', ['[', '', '^Device (.*)$'])
def test_invalid_device_grammar_rejected_before_consumer(pattern):
    cfg = config({'REGEX': {'DEVICE_PATTERN': pattern}})
    assert any('REGEX.DEVICE_PATTERN' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    from asha_manager.bluetooth.cache import BluetoothCache
    with pytest.raises((ValueError, __import__('re').error)):
        BluetoothCache(BluetoothCacheSettings(1., .1, ['bt'], device_pattern=pattern), Mock())


@pytest.mark.parametrize('width', [0, -1])
def test_nonpositive_row_width_rejected(width):
    assert any('GTK.GATT_ROW_MAX_WIDTH' in e for e in
               ConfigValidator.validate(config({'GTK': {'GATT_ROW_MAX_WIDTH': width}}), CONFIG_SCHEMA))


@pytest.mark.parametrize('custom_title', [None, 'Explicit user title'])
def test_gtk_cached_width_and_conditional_title_reach_widgets(custom_title):
    from asha_manager.gui import gtk_manager as gm
    values = {'GATT_ROW_MAX_WIDTH': 612, 'GATT_ONLY_TITLE': 'Custom manual control'}
    if custom_title is not None:
        values['WINDOW_TITLE'] = custom_title
    cfg = config({'GTK': values}); devices = Mock(); devices.list_connected.return_value = []
    gtk = Mock(); gtk.Orientation.VERTICAL = 1; gtk.Orientation.HORIZONTAL = 2
    runtime = RuntimeState(); runtime.set_latencies(34, 0)
    with patch.object(gm, 'Gtk', gtk, create=True), patch.object(gm, 'GLib', Mock(), create=True):
        ui = gm.GtkUIManager(cfg, Mock(), runtime, devices, EventBus(), Mock(),
                             show_latency_controls=False)
        assert isinstance(ui.settings, GtkSettings)
        cfg.set('GTK.GATT_ROW_MAX_WIDTH', 999)
        cfg.set('GTK.GATT_ONLY_TITLE', 'Changed after construction')
        cfg.set('GTK.WINDOW_TITLE', 'Changed after construction')
        ui._gtk_app = Mock(); ui._create_window()
        gtk.ApplicationWindow.return_value.set_title.assert_called_once_with(
            custom_title or 'Custom manual control')
        assert any(612.0 in call.args for call in gtk.Constraint.new.call_args_list)
        with pytest.raises(FrozenInstanceError):
            ui.settings.gatt_row_max_width = 999


@pytest.mark.parametrize('key', [
    'GTK.GATT.RESOLUTION_STRATEGY', 'GTK.GATT.VOLUME_ID', 'GTK.GATT.VOLUME_SEC_ID',
    'GTK.GATT.WRITE_TIMEOUT', 'GTK.GATT.TRIGGER_DURATION', 'GTK.GATT.FREQUENCY_INT',
    'GTK.GATT_ROW_MAX_WIDTH', 'GTK.GATT_ONLY_TITLE', 'ASHA.USE_PROCESS_GROUP',
    'STARTUP.PROPERTY_CALL_TIMEOUT', 'REGEX.DEVICE_PATTERN',
    'DBUS.AGENT_PROCEED_ON_FAILURE',
])
def test_constructor_settings_never_claim_partial_backend_or_live_update(key):
    from asha_manager.config.change_handler import ConfigChangeHandler
    bus = EventBus(); changes = []; restarts = []
    bus.subscribe('ConfigChanged', changes.append)
    bus.subscribe('BackendRestartRequired', restarts.append)
    handler = ConfigChangeHandler(bus, Mock(), RuntimeState())
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, 'old', 'new') is False
    assert changes[-1].applied_live is False and changes[-1].restart_backend is False
    assert restarts == []  # partial restart retains the constructor-captured backend


def test_manual_requests_keep_snapshot_after_source_mutation():
    from asha_manager.bluetooth.manual_gatt import ManualGattController
    cfg = config({'GTK': {'GATT': {'VOLUME_ID': '1234', 'VOLUME_SEC_ID': '5678',
                                  'FREQUENCY_INT': 2, 'WRITE_TIMEOUT': 2.5}}})
    backend = Mock(); backend.write_manual_characteristic.return_value = True
    devices = Mock(); devices.list_connected.return_value = [('AA', 'Aid', 'primary')]
    controller = ManualGattController(cfg, backend, devices, EventBus(), Mock())
    original = controller._settings()
    def mutate(*args, **kwargs):
        cfg.set('GTK.GATT.VOLUME_ID', '9999'); cfg.set('GTK.GATT.FREQUENCY_INT', 9)
        cfg.set('GTK.GATT.ALLOW', False); cfg.set('GTK.GATT.WRITE_TIMEOUT', 9.)
        return True
    backend.write_manual_characteristic.side_effect = mutate
    try:
        controller.start()
        controller.submit('0xE0', 1).result(2)
        controller.submit('0xD0', 2).result(2)
        assert controller._settings() is original
        assert backend.write_manual_characteristic.call_count == 4
        assert [c.args[1] for c in backend.write_manual_characteristic.call_args_list] == ['1234'] * 4
        assert all(c.kwargs['timeout'] == 2.5 for c in backend.write_manual_characteristic.call_args_list)
    finally:
        controller.shutdown()


def test_programmatic_readback_uses_cached_uuid_and_timeout():
    from asha_manager.bluetooth.gatt_readback import GattReadbackController
    cfg = config({'GTK': {'GATT': {'VOLUME_SEC_ID': '8765', 'READ_TIMEOUT': .3}}})
    backend = Mock(); backend.read_characteristic.return_value = b'\xe0'
    devices = Mock(); devices.list_connected.return_value = [('AA', 'Aid', 'secondary')]
    controller = GattReadbackController(cfg, backend, devices, EventBus(), Mock())
    cfg.set('GTK.GATT.VOLUME_SEC_ID', '9999'); cfg.set('GTK.GATT.READ_TIMEOUT', 9.)
    try:
        controller.start(); controller.open_window()
        controller._executor.submit(lambda: None).result(2)
        backend.read_characteristic.assert_called_once_with('AA', '8765', timeout=.3)
    finally:
        controller.shutdown()


from test_dbus_proxy_architecture import _GLibTestBase


class NativeStartupSnapshotTests(_GLibTestBase):
    def check_budget(self, per_call):
        from asha_manager.bluetooth import startup
        cfg = config({'DBUS': {'AGENT': True, 'STARTUP_TIMEOUT': 10.,
                               'PROPERTIES_IFACE': 'test.Properties', 'ADAPTER_IFACE': 'test.Adapter'},
                      'STARTUP': {'PROPERTY_CALL_TIMEOUT': per_call}})
        bus = Mock(); props = Mock()
        props.GetAll.side_effect = [{'Powered': False}, {'Powered': True}]
        clock = Clock(); original_wait = startup.wait_until_ready
        def wait(*args, **kwargs):
            return original_wait(*args, **kwargs, clock=clock.now, sleep=clock.sleep)
        with patch.object(self._mod.dbus, 'SystemBus', return_value=bus), \
             patch.object(self._mod.dbus, 'Interface', return_value=props), \
             patch.object(self._mod.dbus, 'Boolean', side_effect=lambda v, **kw: bool(v)), \
             patch.object(startup, 'wait_until_ready', side_effect=wait):
            iface = self._iface_cls(cfg, Mock(), mainloop=object())
            iface._agent_registered = True
            iface.initialize_bluez = Mock()
            cfg.set('STARTUP.PROPERTY_CALL_TIMEOUT', 99.)
            cfg.set('DBUS.ADAPTER_IFACE', 'changed.Adapter')
            cfg.get = Mock(side_effect=AssertionError('operational configuration reread'))
            assert iface.complete_agent_startup(True) is True
        props.Set.assert_called_once_with('test.Adapter', 'Powered', True, timeout=per_call)
        assert props.GetAll.call_args_list[0].kwargs['timeout'] == per_call

    def test_small_budget(self):
        self.check_budget(.25)

    def test_large_budget(self):
        self.check_budget(5.)

    def test_adapter_observer_uses_cached_properties_interface(self):
        cfg = config({'DBUS': {'AGENT': True, 'PROPERTIES_IFACE': 'test.Properties'}})
        bus = Mock()
        with patch.object(self._mod.dbus, 'SystemBus', return_value=bus):
            iface = self._iface_cls(cfg, Mock(), mainloop=object())
        iface._get_adapter = Mock(return_value=object())
        iface._trace_iface = Mock()
        cfg.set('DBUS.PROPERTIES_IFACE', 'changed.Properties')
        iface.initialize_bluez()
        calls = [c for c in bus.add_signal_receiver.call_args_list
                 if c.kwargs.get('signal_name') == 'PropertiesChanged']
        assert len(calls) == 1 and calls[0].kwargs['dbus_interface'] == 'test.Properties'

