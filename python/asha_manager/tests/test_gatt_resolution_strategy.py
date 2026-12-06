"""Resolution strategy integration with real cache/resolver/backend, inert bus.

No radio, native bus, GTK loop, subprocess or large allocation is used.
"""
import copy
import importlib
import json
import sys
from types import SimpleNamespace as NS
from unittest.mock import Mock

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import ManualGattSettings
from _bluez_stub import _install_dbus_stub

KEY = 'GTK.GATT.RESOLUTION_STRATEGY'
CACHE = 'connection_scoped_cache'
FRESH = 'fresh_per_write'
DEVICE = 'org.bluez.Device1'
SERVICE = 'org.bluez.GattService1'
CHAR = 'org.bluez.GattCharacteristic1'
MAC = '0A:0B:0C:0D:0E:13'
CURRENT = '0A:0B:0C:0D:0E:10'
PATH = '/org/bluez/hci0/dev_observed_not_derived'
UUID = DEFAULTS['GTK']['GATT']['VOLUME_ID']
OTHER_UUID = '1234'


@pytest.fixture(autouse=True)
def environment(monkeypatch):
    import os
    for key in tuple(os.environ):
        if key.startswith('ASHA_'):
            monkeypatch.delenv(key)


def config(mode=None, cli=None):
    data = {'DBUS': {'AGENT': True}, 'BT': {'USE_DBUS': True}}
    if mode is not None:
        data['GTK'] = {'GATT': {'RESOLUTION_STRATEGY': mode}}
    return ConfigResolver(ConfigLoader(cli or {}, file_data=data), DEFAULTS)


@pytest.mark.parametrize('mode', [CACHE, FRESH])
def test_configuration_modes_and_typed_settings(mode):
    c = config(mode)
    assert ConfigValidator.validate(c, CONFIG_SCHEMA) == []
    assert ManualGattSettings.from_config(c).resolution_strategy == mode


def test_default_and_normal_user_cli_help():
    assert config().get(KEY, str) == FRESH
    help_text = build_cli_parser().format_help()
    assert '--gtk-gatt-resolution-strategy' in help_text
    assert CACHE in help_text and FRESH in help_text


@pytest.mark.parametrize('invalid', ['cache', '', 'FRESH_PER_WRITE', 7, [], {}])
def test_invalid_strategy_rejected(invalid):
    assert any(KEY in e for e in ConfigValidator.validate(config(invalid), CONFIG_SCHEMA))


def test_existing_precedence_and_session_persistence(monkeypatch, tmp_path):
    args = vars(build_cli_parser().parse_args(['--gtk-gatt-resolution-strategy', CACHE]))
    c = config(FRESH, args)
    assert c.get(KEY, str) == CACHE
    monkeypatch.setenv('ASHA_GTK_GATT_RESOLUTION_STRATEGY', FRESH)
    assert c.get(KEY, str) == FRESH
    monkeypatch.delenv('ASHA_GTK_GATT_RESOLUTION_STRATEGY')
    session = SessionConfig(c)
    session.set(KEY, FRESH)
    path = tmp_path / 'config.json'
    session.save(str(path))
    data = json.loads(path.read_text())
    loaded = ConfigResolver(ConfigLoader({}, file_data=data), DEFAULTS)
    assert loaded.get(KEY, str) == FRESH


@pytest.fixture
def dbus_module():
    # Restore exact prior module identities and backend namespace, even if
    # another test installed stubs already. No blind removal of GI modules.
    import asha_manager.bluetooth.backend.dbus as module
    namespace = dict(module.__dict__)
    prior = dict(sys.modules)
    names = _install_dbus_stub()
    try:
        yield importlib.reload(module)
    finally:
        for name in names:
            if name in prior:
                sys.modules[name] = prior[name]
            else:
                sys.modules.pop(name, None)
        module.__dict__.clear()
        module.__dict__.update(namespace)


def tree(connected=True, services=True, address=MAC, char='char003e', uuid=UUID, path=PATH):
    service = path + '/service0036'
    return {
        path: {DEVICE: {'Address': address, 'Connected': connected, 'ServicesResolved': services}},
        service: {SERVICE: {'Device': path}},
        service + '/' + char: {CHAR: {'UUID': uuid, 'Service': service}},
    }


def build(module, mode=CACHE, resolved_config=None):
    # Real constructor consumes the real configuration (AGENT=True defers
    # initialization). SystemBus is the recording Python stub, never native.
    iface = module.BluezDBusInterface(resolved_config or config(mode), Mock(), mainloop=object())
    callbacks = []
    subscriptions = []
    manager = NS(GetManagedObjects=Mock(return_value=tree()))
    def subscribe(fn, **kwargs):
        subscriptions.append((fn, kwargs))
        return NS(remove=Mock())
    iface.bus = NS(get_object=Mock(return_value=manager), add_signal_receiver=subscribe, close=Mock())
    iface._get_adapter = Mock(return_value=object())
    iface._trace_iface = lambda obj, name: obj
    def begin(obj, interface, member, args, done, **kwargs):
        assert member == 'GetManagedObjects'
        assert interface == 'org.freedesktop.DBus.ObjectManager'
        callbacks.append(done)
    iface._begin_call = Mock(side_effect=begin)
    iface._write_gatt_value = Mock()
    iface.initialize_bluez()
    proxy = module.DbusProxy.__new__(module.DbusProxy)
    proxy._call = Mock(side_effect=lambda method, *args, **kwargs: getattr(iface, method)(*args))
    backend = module.DBusBackend.__new__(module.DBusBackend)
    backend._proxy = proxy; backend._pool = Mock()
    return NS(iface=iface, callbacks=callbacks, subscriptions=subscriptions,
              manager=manager, backend=backend, proxy=proxy)


def complete(h, objects=None, index=0, error=None):
    h.callbacks.pop(index)(copy.deepcopy(objects if objects is not None else tree()), error)


def populate(h, objects=None):
    complete(h, objects)  # startup discovery
    complete(h, objects)  # generation-scoped characteristic resolution


def write(h, address=MAC, uuid=UUID):
    return h.backend.write_manual_characteristic(address, uuid, '0xE0', timeout=2)


def signal(h, changed, invalidated=(), path=PATH):
    h.iface._manual_gatt_properties(DEVICE, changed, invalidated, path=path)


def test_initialization_subscribes_before_async_prime(dbus_module):
    h = build(dbus_module)
    signals = {opts['signal_name']: opts for _, opts in h.subscriptions}
    assert 'InterfacesAdded' in signals and 'InterfacesRemoved' in signals
    assert any(opts.get('path_keyword') == 'path' for _, opts in h.subscriptions)
    assert len(h.callbacks) == 1
    assert not write(h)
    h.iface._write_gatt_value.assert_not_called()


def test_connected_alone_never_populates_and_services_ready_does(dbus_module):
    h = build(dbus_module)
    complete(h, {})
    signal(h, {'Connected': True})
    assert not write(h)
    complete(h, tree(services=False))
    assert not write(h)
    signal(h, {'ServicesResolved': True})
    assert not write(h)  # resolution not finished
    complete(h)
    assert write(h)
    h.iface._write_gatt_value.assert_called_once_with(PATH + '/service0036/char003e', bytearray([0xe0]))


def test_repeated_writes_use_cache_no_object_manager_reads(dbus_module):
    h = build(dbus_module)
    populate(h)
    requests = h.iface._begin_call.call_count
    for _ in range(4):
        assert write(h)
    assert h.iface._write_gatt_value.call_count == 4
    assert h.iface._begin_call.call_count == requests
    h.manager.GetManagedObjects.assert_not_called()
    h.backend._pool.execute.assert_not_called()
    h.proxy._call.assert_called_with('gatt_write_manual', MAC, UUID, '0xE0', timeout=2)


def test_correct_uuid_device_and_rotated_address_binding(dbus_module):
    h = build(dbus_module)
    objects = tree(address=CURRENT)
    decoy = '/org/bluez/hci0/dev_decoy'
    objects.update(tree(path=decoy, address='00:11:22:33:44:55'))
    h.iface._device_paths[MAC.lower()] = PATH
    populate(h, objects)
    assert write(h)
    assert h.iface._write_gatt_value.call_args.args[0].startswith(PATH + '/')
    assert not write(h, uuid='ffff')
    assert not write(h, address='unbound-address')


def test_service_ownership_is_not_weakened(dbus_module):
    h = build(dbus_module)
    objects = tree()
    objects[PATH + '/service0036'][SERVICE]['Device'] = '/org/bluez/hci0/other'
    populate(h, objects)
    assert not write(h)
    h.iface._write_gatt_value.assert_not_called()


@pytest.mark.parametrize('kind', ['disconnect', 'services_lost', 'invalidated_connected',
                                  'invalidated_services', 'device_removed', 'char_removed',
                                  'service_removed', 'bluez_restart', 'adapter_off', 'close'])
def test_invalidation_refuses_old_path(dbus_module, kind):
    h = build(dbus_module); populate(h)
    assert write(h)
    if kind == 'disconnect': signal(h, {'Connected': False})
    elif kind == 'services_lost': signal(h, {'ServicesResolved': False})
    elif kind == 'invalidated_connected': signal(h, {}, ['Connected'])
    elif kind == 'invalidated_services': signal(h, {}, ['ServicesResolved'])
    elif kind == 'device_removed': h.iface._gatt_device_removed(PATH, [DEVICE])
    elif kind == 'char_removed': h.iface._gatt_device_removed(PATH + '/service0036/char003e', [CHAR])
    elif kind == 'service_removed': h.iface._gatt_device_removed(PATH + '/service0036', [SERVICE])
    elif kind == 'bluez_restart': h.iface._bluez_owner_changed('org.bluez', ':1.1', ':1.2')
    elif kind == 'adapter_off': h.iface._adapter_changed('org.bluez.Adapter1', {'Powered': False}, [])
    else: h.iface.close()
    assert not write(h)
    assert h.iface._write_gatt_value.call_count == 1


def test_reconnect_uses_new_generation_and_new_characteristic(dbus_module):
    h = build(dbus_module); populate(h)
    assert write(h)
    signal(h, {'Connected': False})
    signal(h, {'Connected': True})
    complete(h, tree(services=False, char='charNEW'))
    assert not write(h)
    signal(h, {'ServicesResolved': True})
    complete(h, tree(char='charNEW'))
    assert write(h)
    assert [c.args[0] for c in h.iface._write_gatt_value.call_args_list] == [
        PATH + '/service0036/char003e', PATH + '/service0036/charNEW']


def test_late_connection_a_result_cannot_overwrite_connection_b(dbus_module):
    h = build(dbus_module)
    complete(h)  # A resolution pending
    late_a = h.callbacks.pop()
    signal(h, {'Connected': False})
    signal(h, {'Connected': True, 'ServicesResolved': True})
    complete(h, tree(char='charB'))
    assert write(h)
    late_a(tree(char='charA'), None)
    assert write(h)
    assert all(c.args[0].endswith('/charB') for c in h.iface._write_gatt_value.call_args_list)


def test_disconnect_during_resolution_computation_rejects_result(dbus_module):
    h = build(dbus_module); complete(h)
    cache = h.iface._manual_gatt_cache
    original = cache._resolve
    def interrupted(objects, path, uuid):
        result = original(objects, path, uuid)
        signal(h, {'Connected': False})
        return result
    cache._resolve = interrupted
    complete(h)
    assert not write(h)


def test_old_prime_cannot_resurrect_removed_device(dbus_module):
    h = build(dbus_module)
    h.iface._gatt_device_removed(PATH, [DEVICE])
    complete(h)
    assert not h.callbacks
    assert not write(h)


def test_bluez_restart_rejects_old_reply_and_primes_new_connection(dbus_module):
    h = build(dbus_module); complete(h)
    late = h.callbacks.pop()
    h.iface._bluez_owner_changed('org.bluez', ':1.1', ':1.2')
    populate(h, tree(char='charB'))
    late(tree(), None)
    assert write(h)
    assert h.iface._write_gatt_value.call_args.args[0].endswith('/charB')


def test_reinitialization_invalidates_and_repopulates(dbus_module):
    h = build(dbus_module); populate(h)
    h.iface._bluez_initialized = False
    h.iface.initialize_bluez()
    assert not write(h)
    populate(h, tree(char='charNew'))
    assert write(h)
    assert h.iface._write_gatt_value.call_args.args[0].endswith('/charNew')


def test_removed_gatt_added_again_resolves_without_writing(dbus_module):
    h = build(dbus_module); populate(h)
    h.iface._gatt_device_removed(PATH + '/service0036/char003e', [CHAR])
    assert not write(h)
    h.iface._manual_gatt_added(PATH + '/service0036/charNew', {CHAR: {'UUID': UUID}})
    complete(h, tree(char='charNew'))
    h.iface._write_gatt_value.assert_not_called()
    assert write(h)
    assert h.iface._write_gatt_value.call_args.args[0].endswith('/charNew')


@pytest.mark.parametrize('failure', ['error', 'no_characteristic', 'not_ready', 'no_device'])
def test_resolution_failure_no_hidden_write_fallback(dbus_module, failure):
    h = build(dbus_module); complete(h)
    objects = tree()
    if failure == 'no_characteristic': objects.pop(PATH + '/service0036/char003e')
    if failure == 'not_ready': objects[PATH][DEVICE]['ServicesResolved'] = False
    if failure == 'no_device': objects = {}
    complete(h, objects, error=TimeoutError('resolution') if failure == 'error' else None)
    count = h.iface._begin_call.call_count
    for _ in range(3): assert not write(h)
    assert h.iface._begin_call.call_count == count
    h.manager.GetManagedObjects.assert_not_called()
    h.iface._write_gatt_value.assert_not_called()


@pytest.mark.parametrize('mode', [CACHE, FRESH])
@pytest.mark.parametrize('error', [TimeoutError('unknown remote result'), RuntimeError('object vanished')])
def test_uncertain_or_failed_write_never_repeats(dbus_module, mode, error):
    h = build(dbus_module, mode)
    if mode == CACHE: populate(h)
    h.iface._write_gatt_value.side_effect = error
    with pytest.raises(type(error)):
        write(h)
    assert h.iface._write_gatt_value.call_count == 1
    if mode == CACHE:
        assert not write(h)  # invalid until a lifecycle event, not a retry
        assert h.iface._write_gatt_value.call_count == 1


def test_fresh_mode_never_consumes_connection_cache_and_refreshes_each_write(dbus_module):
    h = build(dbus_module, FRESH)
    assert h.iface._manual_gatt_cache is None
    assert not h.callbacks
    # Even an accidentally retained object must never be consulted by this mode.
    h.iface._manual_gatt_cache = Mock()
    for char in ['charA', 'charB', 'charC']:
        h.manager.GetManagedObjects.return_value = tree(char=char)
        assert write(h)
    assert h.manager.GetManagedObjects.call_count == 3
    assert [c.args[0].rsplit('/', 1)[-1] for c in h.iface._write_gatt_value.call_args_list] == ['charA', 'charB', 'charC']
    assert h.iface._manual_gatt_cache.mock_calls == []


def test_fresh_reconnect_preserves_fresh_resolution_semantics(dbus_module):
    h = build(dbus_module, FRESH)
    assert write(h)
    signal(h, {'Connected': False})
    h.manager.GetManagedObjects.return_value = tree(connected=False)
    assert not write(h)
    signal(h, {'Connected': True, 'ServicesResolved': True})
    h.manager.GetManagedObjects.return_value = tree(char='charB')
    assert write(h)
    assert h.manager.GetManagedObjects.call_count == 3
    assert h.iface._write_gatt_value.call_count == 2
    assert not h.callbacks


def test_snapshot_uses_existing_async_transport(dbus_module):
    h = build(dbus_module)
    args, kwargs = h.iface._begin_call.call_args
    assert args[1:4] == ('org.freedesktop.DBus.ObjectManager', 'GetManagedObjects', ())
    assert kwargs['reply_transform'](tree()) == tree()
    h.iface.bus.get_object.assert_called_with('org.bluez', '/', introspect=False)


@pytest.mark.parametrize('mode,valid', [(FRESH, True), (CACHE, False)])
def test_bluetoothctl_does_not_silently_pretend_to_cache(mode, valid):
    data = {'BT': {'USE_DBUS': False}, 'GTK': {'GATT': {'RESOLUTION_STRATEGY': mode}}}
    c = ConfigResolver(ConfigLoader({}, file_data=data), DEFAULTS)
    errors = ConfigValidator.validate(c, CONFIG_SCHEMA)
    assert (not any(KEY in e for e in errors)) is valid


def test_reinitialization_invalidates_before_adapter_lookup(dbus_module):
    h = build(dbus_module); populate(h)
    h.iface._bluez_initialized = False
    def adapter():
        assert not write(h)
        return object()
    h.iface._get_adapter.side_effect = adapter
    h.iface.initialize_bluez()
    h.iface._write_gatt_value.assert_not_called()


def test_both_configured_uuids_prefetched_with_existing_short_uuid_expansion(dbus_module):
    c = config(CACHE)
    c._loader._file_data['GTK']['GATT']['VOLUME_SEC_ID'] = '1234'
    h = build(dbus_module, resolved_config=c)
    objects = tree()
    secondary = PATH + '/service0036/charSecondary'
    objects[secondary] = {CHAR: {'UUID': '00001234-0000-1000-8000-00805f9b34fb',
                                'Service': PATH + '/service0036'}}
    populate(h, objects)
    before = h.iface._begin_call.call_count
    assert write(h, uuid=UUID)
    assert write(h, uuid='1234')
    assert [c.args[0] for c in h.iface._write_gatt_value.call_args_list] == [
        PATH + '/service0036/char003e', secondary]
    assert h.iface._begin_call.call_count == before


def test_device_added_after_removal_gets_new_cache(dbus_module):
    h = build(dbus_module); populate(h)
    h.iface._gatt_device_removed(PATH, [DEVICE])
    assert not write(h)
    h.iface._manual_gatt_added(PATH, tree(char='charB')[PATH])
    complete(h, tree(char='charB'))
    assert write(h)
    assert h.iface._write_gatt_value.call_args.args[0].endswith('/charB')


def test_gatt_identity_property_change_invalidates_before_refresh(dbus_module):
    h = build(dbus_module); populate(h)
    h.iface._manual_gatt_properties(CHAR, {'UUID': 'ffff'}, [],
                                  path=PATH + '/service0036/char003e')
    assert not write(h)
    complete(h, tree(uuid='ffff'))
    assert not write(h)
    h.iface._write_gatt_value.assert_not_called()


def test_adapter_recovery_primes_again_after_power_loss(dbus_module):
    h = build(dbus_module); populate(h)
    h.iface._adapter_changed('org.bluez.Adapter1', {'Powered': False}, [])
    assert not write(h)
    h.iface._adapter_changed('org.bluez.Adapter1', {'Powered': True}, [])
    populate(h, tree(char='charB'))
    assert write(h)
    assert h.iface._write_gatt_value.call_args.args[0].endswith('/charB')


def test_signal_wiring_delivers_device_readiness_to_cache(dbus_module):
    h = build(dbus_module)
    complete(h, {})
    callback = next(fn for fn, opts in h.subscriptions if opts.get('path_keyword') == 'path')
    callback(DEVICE, {'Connected': True, 'ServicesResolved': False}, [], path=PATH)
    assert not h.callbacks and not write(h)
    callback(DEVICE, {'ServicesResolved': True}, [], path=PATH)
    complete(h)
    assert write(h)


def test_stale_lease_cannot_validate_after_reconnect(dbus_module):
    h = build(dbus_module); populate(h)
    cache = h.iface._manual_gatt_cache
    lease_a = cache.lookup(MAC, UUID)
    assert cache.valid(lease_a)
    signal(h, {'Connected': False})
    signal(h, {'Connected': True, 'ServicesResolved': True})
    complete(h)  # even an identical characteristic path has a new generation
    assert not cache.valid(lease_a)
    lease_b = cache.lookup(MAC, UUID)
    assert cache.valid(lease_b)
    cache.invalidate_lease(lease_a)  # old failure must not evict B
    assert cache.valid(lease_b)


@pytest.mark.parametrize('registered', [FRESH, CACHE])
def test_uninitialized_instance_follows_the_registered_strategy_default(dbus_module, monkeypatch, registered):
    # An instance built without __init__ (no captured _gtk_gatt_strategy)
    # uses the registry default itself, not a second literal copy of it.
    monkeypatch.setitem(DEFAULTS['GTK']['GATT'], 'RESOLUTION_STRATEGY', registered)
    iface = dbus_module.BluezDBusInterface.__new__(dbus_module.BluezDBusInterface)
    iface.logger = Mock(); iface._manual_gatt_cache = None
    iface._device_paths_lock = __import__('threading').Lock(); iface._device_paths = {}
    iface.resolve_characteristic_path = Mock(return_value=PATH + '/service0036/char003e')
    iface._write_gatt_value = Mock()
    written = iface.gatt_write_manual(MAC, UUID, '0xE0')
    if registered == FRESH:
        assert written is True
        iface.resolve_characteristic_path.assert_called_once_with(MAC, UUID, manual=True)
        iface._write_gatt_value.assert_called_once()
    else:
        assert written is False
        iface.resolve_characteristic_path.assert_not_called()
        iface._write_gatt_value.assert_not_called()
        assert 'connection cache unavailable' in iface.logger.warning.call_args.args[0]



# ---------------------------------------------------------------- automatic writers
def test_automatic_route_follows_observed_binding_when_the_address_changed(dbus_module):
    """ASHA-CONTROL Start/Stop and GATT triggers hold the address the device
    had when it connected; the device may report another one while staying
    connected.  The automatic resolver now uses the observed binding too."""
    h = build(dbus_module)
    h.manager.GetManagedObjects.return_value = tree(address=CURRENT)
    h.iface._device_paths[MAC.lower()] = PATH
    assert h.iface.resolve_characteristic_path(MAC, UUID) == PATH + '/service0036/char003e'


def test_automatic_route_prefers_a_real_address_match_over_the_binding(dbus_module):
    h = build(dbus_module)
    other = '/org/bluez/hci0/dev_other'
    objects = tree(address=CURRENT)
    objects.update(tree(path=other, address=MAC, char='charREAL'))
    h.manager.GetManagedObjects.return_value = objects
    h.iface._device_paths[MAC.lower()] = PATH
    assert h.iface.resolve_characteristic_path(MAC, UUID) == other + '/service0036/charREAL'


def test_automatic_route_without_binding_stays_address_only(dbus_module):
    h = build(dbus_module)
    h.manager.GetManagedObjects.return_value = tree(address=CURRENT)
    assert h.iface.resolve_characteristic_path(MAC, UUID) is None


def test_automatic_route_refuses_a_binding_that_is_not_connected_and_ready(dbus_module):
    h = build(dbus_module)
    h.iface._device_paths[MAC.lower()] = PATH
    for kw in ({'connected': False}, {'services': False}):
        h.manager.GetManagedObjects.return_value = tree(address=CURRENT, **kw)
        assert h.iface.resolve_characteristic_path(MAC, UUID) is None
    # Present-but-not-ready keeps the binding (device operations share it) ...
    assert h.iface._device_paths.get(MAC.lower()) == PATH
    # ... while an object BlueZ no longer exports drops it.
    h.manager.GetManagedObjects.return_value = {}
    assert h.iface.resolve_characteristic_path(MAC, UUID) is None
    assert MAC.lower() not in h.iface._device_paths


def test_automatic_write_lands_on_the_bound_device_after_an_address_change(dbus_module):
    h = build(dbus_module)
    h.manager.GetManagedObjects.return_value = tree(address=CURRENT)
    h.iface._device_paths[MAC.lower()] = PATH
    assert h.iface.gatt_write(MAC, UUID, '0xE0')
    h.iface._write_gatt_value.assert_called_once_with(PATH + '/service0036/char003e', bytearray([0xe0]))


def test_address_change_is_reported_once_per_pair(dbus_module):
    h = build(dbus_module)
    h.manager.GetManagedObjects.return_value = tree(address=CURRENT)
    h.iface._device_paths[MAC.lower()] = PATH
    for _ in range(3):
        h.iface.resolve_characteristic_path(MAC, UUID)
    notes = [c for c in h.iface.logger.info.call_args_list if 'GATT device binding' in c.args[0]]
    assert len(notes) == 1
