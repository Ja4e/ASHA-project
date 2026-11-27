"""The remaining hard-coded values.

* Every constant in production code is classified by exactly one audit
  (strings, numeric, residual), and the residual audit is current.
* Schema bounds are the single documented domain: no literal bound in
  schema.py is silently replaced later, every numeric key's Values annotation
  states its bounds, and the startup validator accepts the schema's own
  minimum and maximum (except the listed cross-field/semantic rules).
* Legacy migration fills absent keys from DEFAULTS, not literal copies.
"""
import ast
import collections
import copy
import csv
import math
import os
import pathlib
import re
import sys
from unittest.mock import patch

import pytest

from asha_manager.config import migration as migration_module
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from test_configuration_rewiring import config

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'asha_manager' / 'tests' / 'validation'))
import doc_sync  # noqa: E402
import literal_audit  # noqa: E402

NUMERIC = {k: r for k, r in CONFIG_SCHEMA.items() if r.get('type') in (int, float) and {'min', 'max'} & set(r)}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict(os.environ, {}, clear=True):
        yield


# ---- every constant is classified exactly once ---------------------------------------

def _all_constants():
    counts = collections.Counter()
    per_line = collections.Counter()
    for p in sorted((ROOT / 'asha_manager').rglob('*.py')):
        if 'tests' in p.parts:
            continue
        tree = ast.parse(p.read_text())
        docs = {id(n.body[0].value) for n in ast.walk(tree)
                if isinstance(n, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)) and n.body
                and isinstance(n.body[0], ast.Expr) and isinstance(n.body[0].value, ast.Constant)
                and isinstance(n.body[0].value.value, str)}
        for n in ast.walk(tree):
            if isinstance(n, ast.Constant) and id(n) not in docs:
                counts['text' if type(n.value) in (str, bool, type(None)) else 'other'] += 1
                if type(n.value) not in (str, bool, type(None)):
                    per_line[(str(p.relative_to(ROOT)), n.lineno)] += 1
    return counts, per_line


def test_every_constant_is_in_exactly_one_audit():
    counts, per_line = _all_constants()
    assert len(literal_audit.scan()) == counts['text']
    audited = collections.Counter((m, int(l)) for m, l, _v, _s in literal_audit.numeric_scan())
    audited.update((m, l) for m, l, *_ in literal_audit.residual_scan())
    assert audited == per_line  # no constant missed, none counted by both audits


def test_residual_audit_is_current_and_fully_disposed():
    expected = literal_audit.render_residual(literal_audit.residual_scan())
    assert literal_audit.RESIDUAL.read_text() == expected, 'run asha_manager/tests/validation/literal_audit.py --write'
    with open(literal_audit.RESIDUAL, newline='') as residual_file:
        rows = list(csv.DictReader(residual_file))
    assert rows and all(r['disposition'] and r['reason'] for r in rows)
    assert {r['disposition'] for r in rows} <= {'1-setting-definition', '3-protocol-abi-invariant', '4-structural',
                                                 '5-intentionally-fixed', '6-diagnostic', '7-presentation'}


def test_keyword_arguments_never_fall_to_the_generic_rule():
    # A new literal keyword argument (timeout=1, max_workers=1, ...) needs its own decision.
    generic = literal_audit.RESIDUAL_RULES[-1][3][1]
    loose = [r for r in literal_audit.residual_scan() if r[2].startswith('kw:') and r[5] == generic]
    assert loose == []


def test_numbers_outside_config_are_structural_protocol_fixed_or_display():
    # Outside the config package no 0/+-1 literal is a setting definition or represents one.
    rows = [r for r in literal_audit.residual_scan() if '/config/' not in r[0]]
    assert {r[4] for r in rows} <= {'3-protocol-abi-invariant', '4-structural', '5-intentionally-fixed',
                                    '6-diagnostic', '7-presentation'}


# ---- schema bounds are the one documented domain ------------------------------------

def _schema_literal_entries():
    src = (ROOT / 'asha_manager/config/schema.py').read_text()
    for node in ast.parse(src).body:
        targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, ast.AnnAssign) else []
        if any(isinstance(t, ast.Name) and t.id == 'CONFIG_SCHEMA' for t in targets) and isinstance(node.value, ast.Dict):
            return {k.value: v for k, v in zip(node.value.keys, node.value.values) if isinstance(k, ast.Constant)}
    raise AssertionError('CONFIG_SCHEMA literal not found')


def test_no_literal_schema_bound_is_replaced_later():
    import asha_manager.config.schema as schema_module
    replaced = []
    for key, node in _schema_literal_entries().items():
        literal = eval(compile(ast.Expression(node), 'schema.py', 'eval'), dict(vars(schema_module)))
        for field in ('type', 'min', 'max', 'exclusive_min', 'choices'):
            if field in literal and CONFIG_SCHEMA[key].get(field) != literal[field]:
                replaced.append((key, field, literal[field], CONFIG_SCHEMA[key].get(field)))
    assert replaced == []


def test_drain_select_cap_documents_the_enforced_domain():
    rule = CONFIG_SCHEMA['ASHA.DRAIN_SELECT_CAP']
    assert (rule['min'], rule['max'], rule.get('exclusive_min')) == (0, __import__('threading').TIMEOUT_MAX, True)
    assert doc_sync.annotations()['ASHA.DRAIN_SELECT_CAP']['values'] == 'number > 0 up to threading.TIMEOUT_MAX.'


_ALIASES = {9223372036.0: ('threading.TIMEOUT_MAX',), 2147483647: ('2147483647',),
            9223372036854775807: ('sys.maxsize', 'platform-sized'),
            -9223372036854775808: ('-sys.maxsize-1',), -9223372036.0: ('-threading.TIMEOUT_MAX',)}


def _states(text, bound, low):
    if bound is None or bound == sys.float_info.max:
        return True
    text = text.replace('..', ' .. ')
    spelled = str(int(bound)) if float(bound).is_integer() else repr(bound)
    words = (spelled, *_ALIASES.get(bound, ()))
    if low and bound == 0:
        words += ('nonnegative', 'positive', '>= 0', '> 0', 'minimum 0')
    if low and bound == 1:
        words += ('positive', '>= 1', 'minimum 1')
    return any(re.search(r'(?<![\d.])' + re.escape(w) + r'(?!\d)', text) for w in words)


@pytest.mark.parametrize('key', sorted(NUMERIC))
def test_values_annotation_states_the_schema_domain(key):
    rule, text = NUMERIC[key], doc_sync.annotations()[key]['values']
    assert _states(text, rule.get('min'), True), (key, text)
    assert _states(text, rule.get('max'), False), (key, text)


# Values the schema allows on their own but another documented rule refuses
# (stated in each key's Values line): cross-key sums/ordering and owner semantics.
CROSS_FIELD = {
    'APP.CONNECT_ASYNC_TIMEOUT_BUFFER', 'DBUS.AGENT_PROXY_TIMEOUT', 'DBUS.AGENT_WIRE_TIMEOUT',
    'DBUS.CONNECT_PROXY_MARGIN', 'DBUS.MANUAL_PAIR_PROXY_TIMEOUT', 'DBUS.MANUAL_PAIR_WIRE_TIMEOUT',
    'DBUS.PAIR_PROXY_MARGIN', 'DBUS.STARTUP_PROXY_MARGIN', 'GATT.TRIGGER_DURATION', 'LOCK.DIR_PERMS',
    'LOCK.FALLBACK_PERMS', 'PL.HISTORY_SIZE', 'RECONN.ASYNC_TIMEOUT_BUFFER', 'RECONN.TOTAL_TIMEOUT',
    'ASHA_CONTROL.VOLUME_BASE',
}


def _nest(key, value):
    data, parts = {}, key.split('.')
    cur = data
    for part in parts[:-1]:
        cur = cur.setdefault(part, {})
    cur[parts[-1]] = value
    return data


def _boundaries(rule):
    step = 1 if rule['type'] is int else 1e-6
    values = []
    if rule.get('min') is not None:
        values.append(rule['min'] + step if rule.get('exclusive_min') else rule['min'])
    if rule.get('max') is not None and not math.isinf(rule['max']):
        values.append(rule['max'])
    return [rule['type'](v) for v in values]


@pytest.mark.parametrize('key', sorted(set(NUMERIC) - CROSS_FIELD))
def test_schema_boundaries_are_accepted_at_startup(key):
    for value in _boundaries(NUMERIC[key]):
        assert ConfigValidator.validate(config(_nest(key, value)), CONFIG_SCHEMA) == [], (key, value)


@pytest.mark.parametrize('key', sorted(CROSS_FIELD))
def test_cross_field_exceptions_are_documented(key):
    text = doc_sync.annotations()[key]['values']
    assert re.search(r'>=|at least|must also|within|keeps owner|minimum 2', text), (key, text)


# ---- legacy migration uses registered defaults --------------------------------------

def test_migration_has_no_literal_fallbacks():
    tree = ast.parse((ROOT / 'asha_manager/config/migration.py').read_text())
    fn = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name == '_migrate_legacy')
    literal = [ast.unparse(n) for n in ast.walk(fn)
               if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == 'get'
               and len(n.args) == 2 and isinstance(n.args[1], (ast.Constant, ast.List))
               and not (isinstance(n.args[1], ast.List) and not n.args[1].elts)]
    assert literal == []


def test_minimal_legacy_config_migrates_to_registered_defaults():
    result = migration_module.ConfigMigration.migrate_if_needed({'Devices': {}})
    for section, values in result.items():
        if isinstance(values, dict):
            for key, value in values.items():
                assert value == DEFAULTS[section][key], (section, key)
        else:
            assert values == DEFAULTS[section], section


@pytest.mark.parametrize('section,key,legacy', [
    ('APP', 'MAX_DEVICES', ('global', 'Max_Devices')),
    ('RECONN', 'SECONDARY_MAX_DELAY', ('Reconnection', 'Secondary', 'Max_Delay')),
    ('DELAY', 'CONNECTION_SECONDS', ('Connection_Delay', 'Delay_Seconds')),
    ('BT', 'DISABLE_DISCOVERABLE_MODE', ('BT', 'Disable_Discoverable_Mode')),
])
def test_absent_legacy_key_follows_the_registered_default(section, key, legacy):
    patched = copy.deepcopy(DEFAULTS)
    patched[section][key] = 'sentinel-default'
    with patch.object(migration_module, 'DEFAULTS', patched):
        assert migration_module.ConfigMigration.migrate_if_needed({'Devices': {}})[section][key] == 'sentinel-default'
        data = {'Devices': {}}
        cur = data
        for part in legacy[:-1]:
            cur = cur.setdefault(part, {})
        cur[legacy[-1]] = 'legacy-value'
        assert migration_module.ConfigMigration.migrate_if_needed(data)[section][key] == 'legacy-value'


def test_migrated_lists_do_not_alias_defaults():
    before = copy.deepcopy(DEFAULTS)
    result = migration_module.ConfigMigration.migrate_if_needed({'Devices': {}})
    result['BLACKLIST'].append('x')
    result['APP']['PRIMARY_DEVICES'].append('AA:BB:CC:DD:EE:FF')
    assert DEFAULTS == before

