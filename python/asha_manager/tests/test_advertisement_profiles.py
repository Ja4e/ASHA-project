"""Runtime advertisement export metadata and profile consumers, with inert bus.

The recording service metaclass exercises decorator-driven dispatch, not a real
BlueZ connection. Existing backend/mainloop tests separately cover proxy routing.
"""
import contextlib
import gc
import importlib.util
import json
import sys
import weakref
from dataclasses import FrozenInstanceError, fields, replace
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock, mock_open, patch

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import AdvertisementSettings
from test_cached_config_consumers import config
from test_configuration_rewiring import bootstrap_settings
from _bluez_stub import _install_dbus_stub, _StubServiceObject


@contextlib.contextmanager
def isolated_advertisement_module():
    """An isolated bluetooth/advertisement.py over the recording service stub;
    sys.modules and the stub's exports are restored on exit.  Shared by the
    `advertisement` fixtures."""
    names = ('dbus', 'dbus.exceptions', 'dbus.mainloop', 'dbus.mainloop.glib', 'dbus.service')
    missing = object()
    saved = {name: sys.modules.get(name, missing) for name in names}
    module_name = 'asha_manager.bluetooth._advertisement_profile_test'
    prior_module = sys.modules.get(module_name, missing)
    exports = list(_StubServiceObject.exports)
    decorators = []
    try:
        _install_dbus_stub()
        dbus = sys.modules['dbus']
        class ProfileDBusException(Exception):
            def __init__(self, message, name=None):
                super().__init__(message)
                self._dbus_error_name = name
            def get_dbus_name(self):
                return self._dbus_error_name
        dbus.exceptions.DBusException = ProfileDBusException
        def method(iface, in_signature='', out_signature=''):
            def decorate(fn):
                fn._dbus_is_method = True
                fn._dbus_interface = iface
                fn._dbus_in_signature = in_signature
                fn._dbus_out_signature = out_signature
                decorators.append((iface, fn.__name__, in_signature, out_signature))
                return fn
            return decorate
        class ServiceMeta(type):
            def __new__(meta, name, bases, attrs):
                cls = super().__new__(meta, name, bases, attrs)
                methods = {}
                for base in bases:
                    methods.update(getattr(base, '_wire_methods', {}))
                for member, fn in attrs.items():
                    if hasattr(fn, '_dbus_interface'):
                        methods[(fn._dbus_interface, member)] = fn
                cls._wire_methods = methods
                # Model dbus-python's shared, fully-qualified-class-name table
                # as well as callable dispatch. Identical generated class names
                # for different profiles would overwrite this shared entry.
                table = getattr(cls, '_dbus_class_table', {})
                cls._dbus_class_table = table
                entry = table[cls.__module__ + '.' + name] = {}
                for (interface, member), fn in methods.items():
                    entry.setdefault(interface, {})[member] = fn
                return cls
        class ServiceObject(_StubServiceObject, metaclass=ServiceMeta):
            def dispatch(self, interface, member, *args):
                return type(self)._wire_methods[(interface, member)](self, *args)
        dbus.service.method = method
        dbus.service.Object = ServiceObject
        dbus.SystemBus = Mock(side_effect=AssertionError('must not create a connection'))
        path = Path(__file__).resolve().parents[1] / 'bluetooth/advertisement.py'
        spec = importlib.util.spec_from_file_location(module_name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[module_name] = module
        spec.loader.exec_module(module)
        module._recorded_decorators = decorators
        yield module
    finally:
        _StubServiceObject.exports[:] = exports
        for name, previous in {**saved, module_name: prior_module}.items():
            if previous is missing:
                sys.modules.pop(name, None)
            else:
                sys.modules[name] = previous


@pytest.fixture
def advertisement():
    with isolated_advertisement_module() as module:
        yield module


def settings(**overrides):
    profile = AdvertisementSettings(ad_iface='test.Advertisement', properties_iface='test.Properties',
        ad_path_base='/test/advertisement', ad_type='broadcast', volume_id='1234',
        ad_local_name='Configured Aid', ad_includes=['appearance'], legacy_advertising=False,
        service_name='test.bluez', adapter_path='/test/adapter', ad_manager_iface='test.Manager',
        interface_wait_timeout=.43, unregister_timeout=.37, stop_join_timeout=.19)
    return replace(profile, **overrides)


def test_no_import_bound_decorators_and_actual_dispatch_uses_custom_interfaces(advertisement):
    adv = advertisement
    assert adv._recorded_decorators == []
    bus = Mock(); profile = settings()
    obj = adv.Advertisement(bus, 7, profile)
    assert isinstance(obj, adv.Advertisement)
    assert obj.get_path() == '/test/advertisement7'
    assert _StubServiceObject.exports[-1] == (bus, '/test/advertisement7')
    assert obj.dispatch('test.Properties', 'GetAll', 'test.Advertisement') == {
        'Type': 'broadcast', 'ServiceUUIDs': ['1234'], 'Includes': ['appearance'],
        'LocalName': 'Configured Aid', 'LegacyAdvertising': False}
    assert obj.dispatch('test.Advertisement', 'Release') is None
    assert type(obj).GetAll._dbus_in_signature == 's'
    assert type(obj).GetAll._dbus_out_signature == 'a{sv}'
    assert type(obj).Release._dbus_in_signature == type(obj).Release._dbus_out_signature == ''
    with pytest.raises(KeyError):
        obj.dispatch('org.bluez.LEAdvertisement1', 'Release')
    with pytest.raises(KeyError):
        obj.dispatch('org.freedesktop.DBus.Properties', 'GetAll', 'test.Advertisement')
    with pytest.raises(adv.dbus.exceptions.DBusException) as error:
        obj.dispatch('test.Properties', 'GetAll', 'wrong.Advertisement')
    assert error.value.get_dbus_name() == 'org.freedesktop.DBus.Error.InvalidArgs'
    adv.dbus.SystemBus.assert_not_called()


def test_profiles_do_not_mutate_each_others_decorator_metadata(advertisement):
    adv = advertisement
    a = adv.Advertisement(Mock(), 0, settings())
    b = adv.Advertisement(Mock(), 1, settings(ad_iface='other.Advertisement', properties_iface='other.Properties'))
    c = adv.Advertisement(Mock(), 2, settings(ad_local_name='Other payload', legacy_advertising=True))
    assert type(a) is type(c) and type(a) is not type(b)
    assert type(a).__name__ != type(b).__name__
    table = type(a)._dbus_class_table
    a_entry = table[type(a).__module__ + '.' + type(a).__name__]
    b_entry = table[type(b).__module__ + '.' + type(b).__name__]
    assert set(a_entry) == {'test.Advertisement', 'test.Properties'}
    assert set(b_entry) == {'other.Advertisement', 'other.Properties'}
    assert a_entry['test.Properties']['GetAll'] is type(a).GetAll
    assert type(a).GetAll is not type(b).GetAll
    assert len(adv._recorded_decorators) == 4  # compiled once per interface pair
    assert a.dispatch('test.Properties', 'GetAll', 'test.Advertisement')['LocalName'] == 'Configured Aid'
    assert b.dispatch('other.Properties', 'GetAll', 'other.Advertisement')['LocalName'] == 'Configured Aid'
    assert c.dispatch('test.Properties', 'GetAll', 'test.Advertisement')['LegacyAdvertising'] is True
    assert a.dispatch('test.Properties', 'GetAll', 'test.Advertisement')['LegacyAdvertising'] is False


def test_export_type_cache_does_not_strongly_retain_unused_classes(advertisement):
    obj = advertisement.Advertisement(Mock(), 0, settings())
    reference = weakref.ref(type(obj))
    obj.remove_from_connection()
    del obj
    gc.collect()
    assert reference() is None
    assert len(advertisement._export_classes) == 0


def test_profile_is_captured_before_backend_wait_and_not_reread(advertisement):
    profile = settings()
    raw = NS(**{f.name: getattr(profile, f.name) for f in fields(profile)})
    raw.ad_includes = ['appearance']
    proxy = Mock(); proxy.glib_mainloop_available = True
    bus = Mock()
    def wait(**kwargs):
        assert kwargs == {'timeout': .43}
        raw.ad_iface = 'changed.Advertisement'; raw.properties_iface = 'changed.Properties'
        raw.ad_includes.append('changed-token'); raw.legacy_advertising = True
        return NS(bus=bus)
    proxy.wait_for_interface.side_effect = wait
    obj, loop, thread = advertisement.start_advertising(raw, NS(_proxy=proxy))
    assert obj is not None and loop is thread is None
    assert obj.dispatch('test.Properties', 'GetAll', 'test.Advertisement')['Includes'] == ['appearance']
    assert obj.get_properties()['test.Advertisement']['LegacyAdvertising'] is False
    proxy.register_advertisement.assert_called_once_with(obj)
    with pytest.raises(FrozenInstanceError):
        obj._settings.ad_iface = 'changed.Advertisement'


def test_bootstrap_custom_namespace_and_false_reach_export(advertisement, monkeypatch):
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'TEST_')
    monkeypatch.setenv('TEST_BT_AD_LEGACY_ADVERTISING', 'false')
    cfg = config({'BT': {'AD_LEGACY_ADVERTISING': True, 'AD_INCLUDES': []},
                  'DBUS': {'AD_IFACE': 'configured.Advertisement', 'PROPERTIES_IFACE': 'configured.Properties'},
                  'GATT': {'VOLUME_ID': '5678', 'Volume': {'ID': '1234'}}})
    profile = bootstrap_settings('ad_settings', cfg)
    cfg.set('DBUS.AD_IFACE', 'changed.Advertisement')
    cfg.set('BT.AD_LEGACY_ADVERTISING', True)
    obj = advertisement.Advertisement(Mock(), 0, profile)
    props = obj.dispatch('configured.Properties', 'GetAll', 'configured.Advertisement')
    assert props['LegacyAdvertising'] is False and props['Includes'] == []
    assert props['ServiceUUIDs'] == ['1234']


@pytest.mark.parametrize('index', [-1, True, '0', 1.5])
def test_invalid_index_does_not_export(advertisement, index):
    before = list(_StubServiceObject.exports)
    with pytest.raises(ValueError, match='index'):
        advertisement.Advertisement(Mock(), index, settings())
    assert _StubServiceObject.exports == before


BAD = [
    ('DBUS.AD_IFACE', 'ad_iface', 'no-dot'),
    ('DBUS.AD_IFACE', 'ad_iface', '1invalid.Interface'),
    ('DBUS.AD_IFACE', 'ad_iface', 'a.' + 'b' * 254),
    ('DBUS.PROPERTIES_IFACE', 'properties_iface', 'bad-interface.Name'),
    ('DBUS.AD_MANAGER_IFACE', 'ad_manager_iface', 'invalid'),
    ('DBUS.AD_PATH_BASE', 'ad_path_base', '/bad//path'),
    ('DBUS.AD_PATH_BASE', 'ad_path_base', 'relative'),
    ('DBUS.ADAPTER_PATH', 'adapter_path', '/bad-path'),
    ('DBUS.SERVICE_NAME', 'service_name', 'invalid'),
    ('BT.AD_TYPE', 'ad_type', 'unsupported'),
    ('GATT.VOLUME_ID', 'volume_id', 'not-a-uuid'),
    ('BT.AD_LOCAL_NAME', 'ad_local_name', 'bad\0name'),
    ('BT.AD_LOCAL_NAME', 'ad_local_name', '\ud800'),
    ('BT.AD_INCLUDES', 'ad_includes', ['local-name']),
    ('BT.AD_INCLUDES', 'ad_includes', ['bad\0token']),
    ('BT.AD_INCLUDES', 'ad_includes', ['\ud800']),
    ('BT.AD_INCLUDES', 'ad_includes', ['']),
    ('BT.AD_INTERFACE_WAIT_TIMEOUT', 'interface_wait_timeout', 0.),
    ('DBUS.ADVERTISEMENT_TIMEOUT', 'unregister_timeout', float('inf')),
    ('BT.AD_THREAD_JOIN_TIMEOUT', 'stop_join_timeout', -1.),
]


@pytest.mark.parametrize('key,field,value', BAD)
def test_invalid_profile_fails_preflight_and_direct_start_before_wait_or_export(advertisement, key, field, value):
    cfg = config(); cfg.set(key, value)
    assert any(key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    profile = settings()
    raw = NS(**{f.name: getattr(profile, f.name) for f in fields(profile)})
    setattr(raw, field, value)
    with pytest.raises(ValueError, match=key):
        AdvertisementSettings.capture(raw)
    proxy = Mock(); before = list(_StubServiceObject.exports)
    assert advertisement.start_advertising(raw, NS(_proxy=proxy)) == (None, None, None)
    proxy.wait_for_interface.assert_not_called(); proxy.register_advertisement.assert_not_called()
    assert _StubServiceObject.exports == before


def test_interface_collision_is_rejected_as_a_profile_combination(advertisement):
    cfg = config({'DBUS': {'AD_IFACE': 'same.Interface', 'PROPERTIES_IFACE': 'same.Interface'}})
    assert any('must be distinct' in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError, match='must be distinct'):
        settings(ad_iface='same.Interface', properties_iface='same.Interface')


@pytest.mark.parametrize('uuid', ['1850', '00001850', '00001850-0000-1000-8000-00805F9B34FB'])
def test_supported_uuid_widths_are_preserved_in_actual_payload(advertisement, uuid):
    obj = advertisement.Advertisement(Mock(), 0, settings(volume_id=uuid))
    assert obj.get_properties()['test.Advertisement']['ServiceUUIDs'] == [uuid]


@pytest.mark.parametrize('with_backend', [False, True])
def test_direct_cleanup_reuses_export_bus_and_captured_budget(advertisement, with_backend):
    bus = Mock(); obj = advertisement.Advertisement(bus, 7, settings())
    manager = Mock()
    backend = NS(_proxy=None, config=Mock()) if with_backend else None
    with patch.object(advertisement.dbus, 'Interface', return_value=manager) as interface:
        advertisement.stop_advertising(obj, None, None, backend)
    bus.get_object.assert_called_once_with('test.bluez', '/test/adapter', introspect=False)
    interface.assert_called_once_with(bus.get_object.return_value, 'test.Manager')
    manager.UnregisterAdvertisement.assert_called_once_with('/test/advertisement7', timeout=.37)
    advertisement.dbus.SystemBus.assert_not_called()
    assert (bus, '/test/advertisement7') not in _StubServiceObject.exports
    if with_backend:
        backend.config.get.assert_not_called()


def test_direct_cleanup_keeps_explicit_adapter_overrides(advertisement):
    bus = Mock(); obj = advertisement.Advertisement(bus, 0, settings())
    manager = Mock()
    with patch.object(advertisement.dbus, 'Interface', return_value=manager) as interface:
        advertisement.stop_advertising(obj, None, None, None, '/other/adapter', 'other.Manager')
    bus.get_object.assert_called_once_with('test.bluez', '/other/adapter', introspect=False)
    interface.assert_called_once_with(bus.get_object.return_value, 'other.Manager')
    manager.UnregisterAdvertisement.assert_called_once_with('/test/advertisement0', timeout=.37)


def test_native_proxy_cleanup_and_captured_legacy_join_budget(advertisement):
    bus = Mock(); obj = advertisement.Advertisement(bus, 0, settings())
    proxy = Mock(); loop = Mock(); thread = Mock(); thread.is_alive.return_value = True
    advertisement.stop_advertising(obj, loop, thread, NS(_proxy=proxy))
    proxy.unregister_advertisement.assert_called_once_with(obj)
    bus.get_object.assert_not_called(); advertisement.dbus.SystemBus.assert_not_called()
    loop.quit.assert_called_once(); thread.join.assert_called_once_with(timeout=.19)


def test_unknown_unregister_outcome_has_no_retry_but_removes_local_export(advertisement):
    bus = Mock(); obj = advertisement.Advertisement(bus, 0, settings())
    proxy = Mock(); proxy.unregister_advertisement.side_effect = TimeoutError('unknown remote result')
    advertisement.stop_advertising(obj, None, None, NS(_proxy=proxy))
    proxy.unregister_advertisement.assert_called_once_with(obj)
    assert (bus, '/test/advertisement0') not in _StubServiceObject.exports
    advertisement.dbus.SystemBus.assert_not_called()


@pytest.mark.parametrize('key', list(AdvertisementSettings.CONFIG_KEYS.values()))
def test_profile_keys_require_reconstruction(key):
    from asha_manager.config.change_handler import ConfigChangeHandler
    assert ConfigChangeHandler(None, None, None).classify(key) == 'session_restart'


def test_invalid_profile_aborts_bootstrap_before_os_preparation(capsys):
    from asha_manager.app import wiring as bootstrap
    from asha_manager.cli import build_cli_parser
    args = build_cli_parser().parse_args(['--enable-bluetooth', '--config', '/unused/config.json'])
    with patch('builtins.open', mock_open(read_data=json.dumps({'DBUS': {'AD_IFACE': 'invalid'}}))), \
         patch.object(bootstrap, 'setup_logging') as logging, \
         patch('asha_manager.bluetooth.startup.prepare_bluetooth_os') as prepare, \
         patch('asha_manager.bluetooth.startup.enable_bluetooth') as enable:
        with pytest.raises(SystemExit) as error:
            bootstrap.Bootstrap.create(args)
    assert error.value.code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    logging.assert_not_called(); prepare.assert_not_called(); enable.assert_not_called()
    assert 'DBUS.AD_IFACE' in capsys.readouterr().err


def test_exported_property_arrays_cannot_mutate_the_captured_profile(advertisement):
    includes = ['appearance']
    profile = settings(ad_includes=includes)
    obj = advertisement.Advertisement(Mock(), 0, profile)
    includes.append('mutated-source')
    first = obj.dispatch('test.Properties', 'GetAll', 'test.Advertisement')
    first['Includes'].append('mutated-result')
    first['ServiceUUIDs'].append('9999')
    again = obj.dispatch('test.Properties', 'GetAll', 'test.Advertisement')
    assert again['Includes'] == ['appearance'] and again['ServiceUUIDs'] == ['1234']


# --- #24: "Advertisement stopped" only after a confirmed stop -------------

def _stop_with(advertisement, *, unregister_exc=None, remove_exc=None, thread_stays_alive=False):
    bus = Mock(); obj = advertisement.Advertisement(bus, 0, settings())
    proxy = Mock(); proxy.unregister_advertisement.side_effect = unregister_exc
    if remove_exc is not None:
        obj.remove_from_connection = Mock(side_effect=remove_exc)
    loop = Mock(); thread = Mock(); thread.is_alive.return_value = True
    if not thread_stays_alive:
        thread.join.side_effect = lambda timeout: setattr(thread.is_alive, 'return_value', False)
    log = Mock()
    with patch.object(advertisement, 'logger', log):
        advertisement.stop_advertising(obj, loop, thread, NS(_proxy=proxy))
    return log, loop, thread


def _messages(method):
    return [c.args[0] % c.args[1:] if len(c.args) > 1 else c.args[0] for c in method.call_args_list]


def test_confirmed_stop_logs_advertisement_stopped(advertisement):
    log, _loop, _thread = _stop_with(advertisement)
    log.info.assert_called_once_with("Advertisement stopped")
    log.warning.assert_not_called()


@pytest.mark.parametrize('kwargs,expected', [
    ({'unregister_exc': RuntimeError('NoReply from BlueZ')},
     "Failed to unregister advertisement: NoReply from BlueZ"),
    ({'remove_exc': LookupError('not exported')},
     "Failed to remove advertisement from D-Bus connection: not exported"),
    ({'thread_stays_alive': True},
     "Advertisement main-loop thread still running after 0.19s join"),
])
def test_failed_stop_logs_the_error_not_stopped(advertisement, kwargs, expected):
    log, loop, thread = _stop_with(advertisement, **kwargs)
    assert "Advertisement stopped" not in _messages(log.info)
    warnings = _messages(log.warning)
    assert expected in warnings
    assert warnings[-1] == "Advertisement stop incomplete; see the failure above"
    # Error handling unchanged: every teardown step still runs.
    loop.quit.assert_called_once(); thread.join.assert_called_once_with(timeout=.19)

