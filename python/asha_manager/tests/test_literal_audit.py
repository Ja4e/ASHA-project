"""Literal classification.

* asha_manager/tests/validation/literal_audit.py --check: the string/boolean/None audit and the
  numeric audit match the current tree, every review-category literal has a
  hand disposition, and no review entry is stale.
* The second copies removed earlier stay removed and the code now
  follows the owning setting/profile.
"""
import ast
import csv
import importlib.util
import inspect
import math
import pathlib
import re
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import ManualGattSettings

ROOT = pathlib.Path(__file__).resolve().parents[2]
PKG = ROOT / 'asha_manager'


def _audit():
    spec = importlib.util.spec_from_file_location('literal_audit', ROOT / 'asha_manager' / 'tests' / 'validation' / 'literal_audit.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.fixture(scope='module')
def audit():
    return _audit()


@pytest.fixture(scope='module')
def scanned(audit):
    return audit.scan()


# --------------------------------------------------------------- audit gate
def test_string_audit_current_and_fully_reviewed(audit, scanned, capsys):
    assert audit.main(['--check']) == 0, capsys.readouterr().out


def test_every_review_category_literal_has_a_disposition(audit, scanned):
    out, missing = audit.aggregate(scanned)
    assert missing == []
    assert not [r for r in out if r['disposition'] == 'UNREVIEWED']


def test_review_rows_are_complete_and_use_the_vocabulary(audit):
    allowed = {'2-represented-by-setting', '3-protocol-abi-invariant', '4-structural',
               '5-intentionally-fixed', '6-diagnostic'}
    rows = list(audit.load_review().values())
    assert len(rows) > 250
    for r in rows:
        assert r['disposition'] in allowed, r
        assert r['reason'].strip(), r
        assert r['final_category'] in audit.CATEGORIES, r


def test_related_settings_named_in_the_review_exist(audit):
    for r in audit.load_review().values():
        for token in re.findall(r'\b[A-Z][A-Z_]*(?:\.[A-Z][A-Z_0-9]*)+\b', r['related_setting']):
            assert token in CONFIG_SCHEMA, (token, r)


def test_only_known_setting_duplicate_remains(audit):
    rows = [r for r in audit.load_review().values() if r['disposition'] == '2-represented-by-setting']
    # gatt_applied.py is production-unwired and left as is by user decision.
    assert [(r['module'], r['value']) for r in rows] == [
        ('asha_manager/bluetooth/gatt_applied.py', repr('(?:0[xX])?[0-9a-fA-F]{2}'))]


def test_numeric_audit_has_no_setting_duplicates(audit):
    with open(audit.NUMERIC, newline='') as fh:
        rows = list(csv.DictReader(fh))
    assert rows and all(r['category'] != '2-represented-by-setting' for r in rows)
    assert audit.numeric_problems() == []


def test_categories_cover_every_scanned_literal(audit, scanned):
    assert {r[5] for r in scanned} <= set(audit.CATEGORIES)
    # docstrings are excluded; every other str/bool/None constant is present
    total = 0
    for p in PKG.rglob('*.py'):
        if 'tests' in p.parts:
            continue
        tree = ast.parse(p.read_text())
        docs = {id(n.body[0].value) for n in ast.walk(tree)
                if isinstance(n, (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
                and n.body and isinstance(n.body[0], ast.Expr) and isinstance(n.body[0].value, ast.Constant)
                and isinstance(n.body[0].value.value, str)}
        total += sum(1 for n in ast.walk(tree) if isinstance(n, ast.Constant) and id(n) not in docs
                     and (n.value is None or isinstance(n.value, (str, bool))))
    assert total == len(scanned)


def test_classifier_detects_a_new_unreviewed_external_string(audit, tmp_path, monkeypatch):
    # A hard-coded bluetoothctl marker compared against output must land in a
    # review category and fail the gate until it is dispositioned.
    tree = ast.parse("def f(out):\n    return 'Brand new marker' in out\n")
    keys, parts = audit.load_config_keys()
    c = audit.Classifier(pathlib.Path('asha_manager/x.py'), tree, keys, parts, set(), set())
    node = next(n for n in ast.walk(tree) if isinstance(n, ast.Constant))
    assert c.classify(node) == 'MATCH' and audit.CATEGORIES['MATCH'][0] is True


# ------------------------------------------------ read-timeout domain owner
@pytest.mark.parametrize('value,ok', [(0.1, True), (60, True), (5, True), (0.09, False), (60.01, False),
                                      (math.nan, False), (math.inf, False), (True, False), ('5', False)])
def test_valid_seconds_is_the_read_timeout_domain(value, ok):
    assert ManualGattSettings.valid_seconds('read_timeout', value) is ok


def test_valid_seconds_rejects_unknown_field():
    with pytest.raises(KeyError):
        ManualGattSettings.valid_seconds('nope', 1)


def test_seconds_bounds_drive_construction_validation():
    base = ManualGattSettings.from_config(Mock(get=lambda key, kind, default: default))
    import dataclasses
    with patch.object(ManualGattSettings, 'SECONDS_BOUNDS',
                      (('trigger_duration', 0.0, 60.0), ('write_timeout', 0.1, 60.0), ('read_timeout', 0.1, 120.0))):
        assert dataclasses.replace(base, read_timeout=90.0).read_timeout == 90.0
    with pytest.raises(ValueError, match='READ_TIMEOUT'):
        dataclasses.replace(base, read_timeout=90.0)


def _readback(timeout):
    from asha_manager.bluetooth import gatt_readback as mod
    ctl = mod.GattReadbackController.__new__(mod.GattReadbackController)
    ctl._settings = Mock(read_timeout=timeout)
    ctl.backend = Mock(supports_gatt_read=True)
    ctl.backend.read_characteristic.return_value = b'\x10'
    ctl.events, ctl.logger = Mock(), Mock()
    import threading
    ctl._lock = threading.RLock()
    ctl._ready = ctl._visible = True
    ctl._closed = False
    ctl._rows = {}
    row = mod.ReadbackRow(1, 'AA', 'Aid', '1234', 'reading', backend='dbus')
    ctl._seen = {'AA': 1}
    return ctl, row


@pytest.mark.parametrize('timeout,called', [(0.1, True), (60.0, True), (0.05, False), (61.0, False)])
def test_readback_guard_uses_the_owner_domain(timeout, called):
    ctl, row = _readback(timeout)
    ctl._read(row)
    assert ctl.backend.read_characteristic.called is called
    assert ctl._rows['AA'].state == ('obtained' if called else 'unconfirmed')


def test_readback_guard_follows_patched_owner_bounds():
    ctl, row = _readback(90.0)
    with patch.object(ManualGattSettings, 'SECONDS_BOUNDS',
                      (('trigger_duration', 0.0, 60.0), ('write_timeout', 0.1, 60.0), ('read_timeout', 0.1, 120.0))):
        ctl._read(row)
    ctl.backend.read_characteristic.assert_called_once_with('AA', '1234', timeout=90.0)
    source = (PKG / 'bluetooth' / 'gatt_readback.py').read_text()
    assert '<= 60' not in source and '.1 <=' not in source


# ------------------------------------------------ connector connect verb
def _connector(cmd):
    from asha_manager.bluetooth import connector as mod
    obj = mod.BluetoothConnector.__new__(mod.BluetoothConnector)
    obj._connect_cmd = cmd
    obj._bt_cmd = ['btctl']
    obj._cmd_settings = None
    return mod, obj


@pytest.mark.parametrize('cmd', ['connect', 'custom-connect'])
def test_connect_verb_is_the_configured_one(cmd):
    mod, obj = _connector(cmd)
    fake = Mock(return_value='ok')
    with patch.object(mod, 'cached_cmd', fake):
        assert obj._run_connect_cmd('AA', 3) == 'ok'
    assert fake.call_args.args[0] == ['btctl', cmd, 'AA']


def test_popen_connect_uses_the_configured_verb():
    mod, obj = _connector('custom-connect')
    import threading
    obj._procs_lock = threading.Lock()
    obj._connect_procs = {}
    obj.logger = Mock()
    proc = Mock()
    proc.communicate.return_value = ('out', None)
    with patch.object(mod.subprocess, 'Popen', return_value=proc) as popen:
        assert obj._popen_connect('AA', 3) == 'out'
    assert popen.call_args.args[0] == ['btctl', 'custom-connect', 'AA']


def test_connector_has_no_connect_literal_fallback():
    source = (PKG / 'bluetooth' / 'connector.py').read_text()
    assert 'or "connect"' not in source and "or 'connect'" not in source


# ------------------------------------------------ removed / derived copies
def test_gtk_manager_dead_gatt_value_copy_removed():
    from asha_manager.gui import gtk_manager
    assert not hasattr(gtk_manager.GtkUIManager, '_RE_GATT_VALUE')
    assert not hasattr(gtk_manager.GtkUIManager, '_is_hex')


def test_property_reader_mac_default_is_the_registered_pattern():
    source = (PKG / 'bluetooth' / 'dbus_property.py').read_text()
    assert "_RE_MAC = re.compile(DEFAULTS['REGEX']['MAC_PATTERN'])" in source
    fresh = re.compile(DEFAULTS['REGEX']['MAC_PATTERN'])
    assert fresh.match('AA:BB:CC:DD:EE:FF') and not fresh.match('AA:BB')


def test_bluetooth_manager_defaults_are_the_registered_ones():
    from asha_manager.bluetooth.manager import BluetoothManager
    params = inspect.signature(BluetoothManager.__init__).parameters
    assert params['disconnect_on_exit'].default is DEFAULTS['APP']['DISCONNECT_ON_EXIT']
    assert params['reconnect'].default is DEFAULTS['APP']['RECONNECT']
    source = (PKG / 'bluetooth' / 'manager.py').read_text()
    assert "disconnect_on_exit=DEFAULTS['APP']['DISCONNECT_ON_EXIT']" in source
    assert "reconnect=DEFAULTS['APP']['RECONNECT']" in source


def test_gate_fails_without_the_hand_review(audit, capsys):
    with patch.object(audit, 'load_review', return_value={}):
        out, missing = audit.aggregate(audit.scan())
        assert len(missing) > 200
        assert audit.main(['--check']) == 1
    assert 'without a disposition' in capsys.readouterr().out

