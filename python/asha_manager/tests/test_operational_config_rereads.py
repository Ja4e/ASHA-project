"""No configuration reads after construction in production code.

With every settings carrier frozen, an AST scan of the
production modules found four operational rereads:
- GattAppliedValueController.refresh read GTK.GATT.VOLUME_ID / VOLUME_SEC_ID
  on every refresh;
- DbusProxy.gatt_read rebuilt ManualGattSettings on every call without a
  timeout;
- GtkUIManager reread GATT.VOLUME_VALUE each time a window was created;
- GtkUIManager._on_reset reread AUDIO.LAT1/LAT2 for direct embeddings
  (bootstrap already passed a snapshot).
Each now resolves once at construction. The static guard below keeps it that
way: a new read outside construction must be added to ALLOWED with a reason.
"""
import ast
import importlib.util
import sys
from unittest.mock import MagicMock, Mock, patch

import pytest

from asha_manager.bluetooth.gatt_applied import GattAppliedValueController
from asha_manager.config.loader import ConfigResolver
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.event_bus import EventBus
from asha_manager.core.events import GattOperationResult
from test_configuration_rewiring import ROOT, config

READ_METHODS = {'get', 'get_cv', 'get_raw', 'get_environment', 'from_config'}
CONSTRUCTION = {'__init__', '__post_init__', 'from_config', 'capture', 'create'}
# (module relative to the package, qualified function): reason.
ALLOWED = {
    ('bluetooth/startup.py', 'enable_bluetooth'): 'one-shot startup routine',
    ('logger.py', 'setup_logging'): 'one-shot logging setup',
    ('bluetooth/manual_gatt.py', 'ManualGattController._load_settings'): 'called only from __init__',
    ('gui/gtk_manager.py', 'GtkUIManager.configured_gatt_volume'): 'called only from __init__',
}
LATE = AssertionError('late configuration read')
MAC = 'AA:BB:CC:DD:EE:FF'


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def production_reads():
    found = []
    for path in sorted(ROOT.rglob('*.py')):
        rel = path.relative_to(ROOT).as_posix()
        if rel.startswith(('tests/', 'config/')) or rel == 'app/wiring.py':
            continue
        stack = []

        def visit(node):
            scope = isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
            if scope:
                stack.append(node.name)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr in READ_METHODS:
                receiver = ast.unparse(node.func.value)
                if node.func.attr == 'from_config' or 'config' in receiver.lower() or 'resolver' in receiver.lower():
                    function = next((s for s in reversed(stack) if s[:1].islower() or s.startswith('_')), '<module>')
                    found.append((rel, '.'.join(stack), function, node.lineno))
            for child in ast.iter_child_nodes(node):
                visit(child)
            if scope:
                stack.pop()
        visit(ast.parse(path.read_text()))
    return found


def callers(rel, name):
    tree = ast.parse((ROOT / rel).read_text())
    result = set()
    for fn in ast.walk(tree):
        if isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for node in ast.walk(fn):
                if isinstance(node, ast.Attribute) and node.attr == name and fn.name != name:
                    result.add(fn.name)
    return result


# --- static guard ----------------------------------------------------------------

def test_no_production_config_read_outside_construction():
    offenders = [(rel, qual, line) for rel, qual, function, line in production_reads()
                 if function not in CONSTRUCTION and (rel, qual) not in ALLOWED]
    assert offenders == []


def test_allowed_helpers_are_only_called_from_construction():
    assert callers('bluetooth/manual_gatt.py', '_load_settings') == {'__init__'}
    assert callers('gui/gtk_manager.py', 'configured_gatt_volume') == {'__init__'}


def test_guard_detects_the_former_rereads():
    # The four sites fixed here would be offenders if reintroduced.
    reads = {(rel, qual) for rel, qual, function, _ in production_reads()}
    for site in [('bluetooth/gatt_applied.py', 'GattAppliedValueController.refresh'),
                 ('bluetooth/backend/dbus.py', 'DbusProxy.gatt_read'),
                 ('gui/gtk_manager.py', 'GtkUIManager._initialize_gatt_config_value'),
                 ('gui/gtk_manager.py', 'GtkUIManager._on_reset')]:
        assert site not in reads


# --- GattAppliedValueController ------------------------------------------------------

def applied(data):
    cfg = config(data)
    devices = Mock(); devices.list_connected.return_value = [(MAC, 'Aid', 'primary'), ('11:22:33:44:55:66', 'Sec', 'secondary')]
    events = EventBus(logger=Mock()); rows = []
    events.subscribe('GattAppliedValueUpdated', lambda e: rows.append(e.rows))
    controller = GattAppliedValueController(cfg, Mock(), devices, events, Mock())
    return cfg, events, controller, rows


def test_applied_value_refresh_uses_captured_uuids_without_config_reads():
    cfg, events, controller, rows = applied({'GTK': {'GATT': {'VOLUME_ID': '2a01', 'VOLUME_SEC_ID': '2a02'}}})
    cfg._loader._file_data['GTK']['GATT'] = {'VOLUME_ID': '9999', 'VOLUME_SEC_ID': '8888'}
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        controller.start(); controller.open_window()
        events.publish(GattOperationResult(outcome='BACKEND_CONFIRMED', operation='write', source='gtk-manual',
                                           mac=MAC, uuid='2A01', requested_value='0xd0'))
    primary, secondary = rows[-1]
    assert (primary.uuid, primary.value, primary.state) == ('2a01', b'\xd0', 'applied')
    assert (secondary.uuid, secondary.value, secondary.state) == ('2a02', None, 'waiting')
    controller.shutdown()


def test_applied_value_controller_uses_the_validated_manual_profile():
    with pytest.raises(ValueError, match='GTK.GATT.VOLUME_ID must be a four-hex-digit or canonical 128-bit UUID'):
        applied({'GTK': {'GATT': {'VOLUME_ID': 'not-a-uuid'}}})


# --- DbusProxy.gatt_read --------------------------------------------------------------

@pytest.fixture
def native():
    from _bluez_stub import _install_dbus_stub
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._reread_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def test_proxy_default_read_budget_captured_once(native):
    cfg = config({'GTK': {'GATT': {'READ_TIMEOUT': 2.5}}, 'DBUS': {'AGENT': True}})
    proxy = native.DbusProxy(cfg, Mock())
    assert proxy._manual_read_timeout == 2.5
    cfg._loader._file_data['GTK']['GATT']['READ_TIMEOUT'] = 9.0
    proxy._call = Mock(return_value=b'\x01')
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        assert proxy.gatt_read('AA', '1234') == b'\x01'
        assert proxy._call.call_args.args == ('gatt_read', 'AA', '1234', 2.5)
        assert proxy._call.call_args.kwargs == {'timeout': 2.5}
        proxy.gatt_read('AA', '1234', timeout=0.5)
        assert proxy._call.call_args.args[3] == 0.5


# --- GtkUIManager ------------------------------------------------------------------

def gtk(data, **kwargs):
    from asha_manager.gui.gtk_manager import GtkUIManager
    from test_lifecycle import MockLogger
    session = SessionConfig(config(data), logger=MockLogger())
    ui = GtkUIManager(session, MockLogger(), Mock(), MagicMock(), EventBus(logger=MockLogger()), Mock(), **kwargs)
    ui._gatt_volume_entry = Mock()
    ui._gatt_entry_edited = False
    return session, ui


def test_gtk_prefill_resolved_once_per_manager_not_per_window():
    with patch.dict('os.environ', {'ASHA_GATT_VOLUME_VALUE': '0xc0'}):
        session, ui = gtk({'GATT': {'VOLUME_VALUE': '0xe0'}}, latency_defaults=(10, 0))
    session._resolver._loader._file_data['GATT']['VOLUME_VALUE'] = '0x11'
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        ui._initialize_gatt_config_value()
        ui._gatt_volume_entry.set_text.assert_called_with('0xC0')
        ui._gatt_volume_entry = Mock()
        ui._initialize_gatt_config_value()   # a second window
        ui._gatt_volume_entry.set_text.assert_called_with('0xC0')


def test_gtk_prefill_invalid_or_wrong_type_value_is_not_claimed():
    from asha_manager.gui.gtk_manager import GtkUIManager
    ui = GtkUIManager.__new__(GtkUIManager)
    ui._gatt_volume_entry = Mock(); ui._gatt_entry_edited = False
    for value in ('zz', None, 7):
        ui._configured_gatt_volume = value
        ui._initialize_gatt_config_value()
        ui._gatt_volume_entry.set_placeholder_text.assert_called_with('Invalid configured volume')


def test_gtk_reset_with_bootstrap_snapshot_does_not_touch_the_resolver():
    session, ui = gtk({'AUDIO': {'LAT1': 1, 'LAT2': 2}}, latency_defaults=(120, 45))
    assert ui._latency_defaults == (120, 45)


# --- GattManagerSettings: carried argv/template follow their owners' rules -----------------
# AshaMonitor substitutes registered defaults for a falsy argv/template at
# operation time. Preflight already rejected empty configured values through
# the owners; the carrier now applies the same rules on direct construction,
# so only minimal wiring (argv None) reaches that fallback.

def gatt_settings():
    from test_configuration_rewiring import bootstrap_settings
    return bootstrap_settings('gatt_settings', config())


@pytest.mark.parametrize('bad', ['', '   ', 'only %s %s', '%s %s %s %d', None, 7])
def test_gatt_settings_template_uses_the_command_profile_rule(bad):
    import dataclasses
    from asha_manager.config.settings import BluetoothctlCommandProfile
    with pytest.raises(ValueError) as carried:
        dataclasses.replace(gatt_settings(), script_template=bad)
    with pytest.raises(ValueError) as owner:
        BluetoothctlCommandProfile.check_script_template(bad)
    assert str(carried.value) == str(owner.value)


@pytest.mark.parametrize('bad', [[], (), [''], ['bt', 3], ['bt\0'], 'bluetoothctl'])
def test_gatt_settings_argv_uses_the_shared_rule(bad):
    import dataclasses
    with pytest.raises(ValueError, match='^BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL$'):
        dataclasses.replace(gatt_settings(), bluetoothctl_cmd=bad)


def test_gatt_settings_minimal_argv_none_and_valid_values_still_accepted():
    import dataclasses
    settings = gatt_settings()
    assert dataclasses.replace(settings, bluetoothctl_cmd=None).bluetoothctl_cmd is None
    custom = dataclasses.replace(settings, bluetoothctl_cmd=['bt2', '--x'], script_template='a %s %%\nb %s\nc %s')
    assert custom.bluetoothctl_cmd == ('bt2', '--x') and custom.script_template == 'a %s %%\nb %s\nc %s'

