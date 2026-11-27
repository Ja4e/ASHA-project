"""The canonical hierarchy layer: one name table, every spelling resolves to the same setting.

Covers, for EVERY registered setting: table integrity, JSON / ENV / CLI resolution with the registered id
only, the canonical name only and both (canonical wins within a tier, existing tier order untouched),
pinned change classification, canonical persistence and canonical validation messages.
"""
import argparse
import copy
import json

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config import keymap
from asha_manager.config.catalog import CLI_ALIASES, FILE_ALIASES, configuration_options
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.hierarchy import CANONICAL, PINNED_CHANGE_CLASS, STATUS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig

OPTIONS = {o.key: o for o in configuration_options()}
ALIAS_IDS = keymap.ALIAS_IDS
# settings whose raw value changes how the loader itself behaves; covered by explicit tests below
LOADER_PINNED = {'ENV.PREFIX', 'ENV.CLI_OVER_ENV'}
GENERIC = sorted(k for k in OPTIONS if k not in LOADER_PINNED)


def nested(path, value):
    root, node = {}, None
    node = root
    parts = path.split('.')
    for part in parts[:-1]:
        node = node.setdefault(part, {})
    node[parts[-1]] = value
    return root


def merge(a, b):
    out = copy.deepcopy(a)
    for k, v in b.items():
        out[k] = merge(out[k], v) if isinstance(v, dict) and isinstance(out.get(k), dict) else v
    return out


def loader(file=None, cli=None):
    return ConfigLoader(cli or {}, file_data=file or {})


# ------------------------------------------------------------------ table integrity
def test_table_covers_exactly_the_registry():
    assert set(CANONICAL) == set(OPTIONS) == set(PINNED_CHANGE_CLASS)
    assert len(OPTIONS) == 675
    assert set(STATUS) <= set(OPTIONS)


def test_alias_ids_share_their_targets_canonical_name_and_nothing_else_is_shared():
    from asha_manager.config.catalog import CONFIG_COMPATIBILITY_KEYS
    targets = dict(CONFIG_COMPATIBILITY_KEYS, **{'SCAN.ON_CMD': 'SCAN.COMMAND'})
    assert set(targets) == set(ALIAS_IDS)
    for alias, target in targets.items():
        assert CANONICAL[alias] == CANONICAL[target]
    owners = {}
    for rid, canon in CANONICAL.items():
        if rid not in ALIAS_IDS:
            assert canon not in owners, f'{canon} used by {owners[canon]} and {rid}'
            owners[canon] = rid
    assert len(owners) == 668


def test_canonical_paths_never_collide_with_registered_ids_or_each_other_structurally():
    canon = {c for r, c in CANONICAL.items() if r not in ALIAS_IDS}
    ids = set(CANONICAL)
    prefixes = lambda keys: {'.'.join(k.split('.')[:i]) for k in keys for i in range(1, len(k.split('.')))}
    # a canonical name that is not also its own registered id must not be another setting's id
    assert {c for c in canon if c in ids and CANONICAL[c] != c} == set()
    # no canonical leaf is also a group, and no group coincides with a registered leaf
    assert not (canon & prefixes(canon))
    assert not (prefixes(canon) & ids)
    assert not (canon & prefixes(ids))


def test_every_spelling_resolves_back_to_one_registered_id():
    for rid, canon in CANONICAL.items():
        assert keymap.canonical_name(rid) == canon
        assert keymap.registered_id(canon) in {i for i, c in CANONICAL.items() if c == canon}
        assert keymap.registered_id(rid) == rid
        assert keymap.is_registered(canon) and keymap.is_registered(rid)


def test_env_names_and_cli_flags_have_no_cross_setting_collisions():
    parser = build_cli_parser()
    envs = {}
    for rid, option in OPTIONS.items():
        target = keymap.registered_id(option.canonical_key)          # an alias id shares its target's setting
        for name in (option.env_name, option.canonical_env_name):
            assert envs.setdefault(name, target) == target, f'{name} names two settings'
    assert len({o.canonical_env_name for r, o in OPTIONS.items() if r not in ALIAS_IDS}) == 668
    assert len({o.canonical_cli_flag for r, o in OPTIONS.items() if r not in ALIAS_IDS}) == 668
    flags = {}
    for action in parser._actions:
        for flag in action.option_strings:
            assert flags.setdefault(flag, action) is action          # no flag registered twice


def test_pinned_classes_equal_the_original_prefix_algorithm(monkeypatch):
    handler = object.__new__(ConfigChangeHandler)
    handler._live_appliers = {}
    handler._registered_keys = ConfigChangeHandler._cached_registered_keys()
    monkeypatch.setattr(keymap, 'change_class', lambda name: None)       # force the original algorithm
    derived = {rid: handler.classify(rid) for rid in CANONICAL}
    monkeypatch.undo()
    assert derived == PINNED_CHANGE_CLASS
    for rid, canon in CANONICAL.items():
        assert handler.classify(canon) == handler.classify(rid) == PINNED_CHANGE_CLASS[rid]
    assert {k for k, v in PINNED_CHANGE_CLASS.items() if v == 'live'} == {'AUDIO.LAT1', 'AUDIO.LAT2'}


def test_canonical_prefix_does_not_drive_classification():
    # AUDIO.PACKET_LOSS.* sits under an AUDIO prefix but is the old PL.* (session_restart), not AUDIO.* backend_restart
    handler = object.__new__(ConfigChangeHandler)
    handler._live_appliers = {}
    handler._registered_keys = ConfigChangeHandler._cached_registered_keys()
    assert handler.classify('AUDIO.PACKET_LOSS.STEP') == handler.classify('PL.STEP') == 'session_restart'
    assert handler.classify('AUDIO.LATENCY.LAT1') == 'live'


def test_canonical_tree_round_trips_every_default():
    tree = keymap.canonical_tree(DEFAULTS)
    for rid, canon in CANONICAL.items():
        if rid in ALIAS_IDS:
            continue
        node = tree
        for part in canon.split('.'):
            node = node[part]
        assert node == OPTIONS[rid].default


# ------------------------------------------------------------------ JSON
@pytest.mark.parametrize('rid', GENERIC)
def test_json_old_only_new_only_and_mixed(rid):
    canon = CANONICAL[rid]
    old_path = FILE_ALIASES.get(rid, rid)
    assert loader(nested(rid, 'old')).get_raw(rid) == 'old'
    assert loader(nested(rid, 'old')).get_raw(canon) == 'old'
    assert loader(nested(canon, 'new')).get_raw(rid) == 'new'
    assert loader(nested(canon, 'new')).get_raw(canon) == 'new'
    mixed = merge(nested(old_path, 'old'), nested(canon, 'new'))
    assert loader(mixed).get_raw(rid) == loader(mixed).get_raw(canon) == 'new'     # canonical wins


def test_json_historical_gatt_spelling_keeps_its_rule_below_the_canonical_path():
    rid = 'GATT.VOLUME_VALUE'
    flat, hist, canon = nested(rid, 'flat'), nested(FILE_ALIASES[rid], 'hist'), nested(CANONICAL[rid], 'canon')
    assert loader(merge(flat, hist)).get_raw(rid) == 'hist'                 # unchanged: historical spelling beats flat
    assert loader(merge(merge(flat, hist), canon)).get_raw(rid) == 'canon'  # canonical beats both


def test_json_compat_alias_families_keep_canonical_first():
    assert loader(merge(nested('DBUS.ADAPTER_PATH', 'dbus'), nested('BT.ADAPTER_PATH', 'bt'))).get_raw('BT.ADAPTER_PATH') == 'dbus'
    assert loader(nested('BT.ADAPTER_PATH', 'bt')).get_raw('BLUETOOTH.ADAPTER.PATH.ADAPTER_PATH') == 'bt'
    both = merge(nested('SCAN.COMMAND', 'cmd'), nested('SCAN.ON_CMD', 'on'))
    assert loader(both).get_raw('SCAN.COMMAND') == loader(both).get_raw(CANONICAL['SCAN.COMMAND']) == 'cmd'
    assert loader(nested('SCAN.ON_CMD', 'on')).get_raw('SCAN.COMMAND') == 'on'   # unchanged: the alias still feeds the command


# ------------------------------------------------------------------ ENV
@pytest.mark.parametrize('rid', GENERIC)
def test_env_old_only_new_only_and_mixed(rid, monkeypatch):
    option = OPTIONS[rid]
    old_env = option.env_name
    new_env = option.canonical_env_name
    monkeypatch.setenv(old_env, 'old')
    assert loader().get_raw(rid) == loader().get_raw(option.canonical_key) == 'old'
    monkeypatch.delenv(old_env)
    monkeypatch.setenv(new_env, 'new')
    assert loader().get_raw(rid) == loader().get_raw(option.canonical_key) == 'new'
    monkeypatch.setenv(old_env, 'old')
    assert loader().get_raw(rid) == 'new'                                   # canonical env name wins


def test_env_prefix_keeps_its_single_fixed_anchor(monkeypatch):
    assert OPTIONS['ENV.PREFIX'].canonical_env_name == 'ASHA_ENV_PREFIX'
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'X_')
    monkeypatch.setenv('X_AUDIO_LATENCY_LAT1', '5')
    assert loader().get_raw('AUDIO.LAT1') == '5'
    monkeypatch.delenv('ASHA_ENV_PREFIX')
    monkeypatch.setenv('ASHA_RUNTIME_ENV_PREFIX', 'Y_')                      # not an accepted spelling of the anchor
    assert loader().get_raw('AUDIO.LAT1') is None


# ------------------------------------------------------------------ CLI
@pytest.mark.parametrize('rid', GENERIC)
def test_cli_old_only_new_only_and_mixed(rid):
    option = OPTIONS[rid]
    old_dest, new_dest = option.cli_dest, option.canonical_cli_dest
    assert loader(cli={old_dest: 'old'}).get_raw(rid) == loader(cli={old_dest: 'old'}).get_raw(option.canonical_key) == 'old'
    assert loader(cli={new_dest: 'new'}).get_raw(rid) == loader(cli={new_dest: 'new'}).get_raw(option.canonical_key) == 'new'
    assert loader(cli={old_dest: 'old', new_dest: 'new'}).get_raw(rid) == 'new'


def test_parser_accepts_old_and_canonical_flags_without_duplicate_registration():
    parser = build_cli_parser()
    old = vars(parser.parse_args(['--lat1', '5', '--audio-saveonapply'] if False else ['--lat1', '5']))
    new = vars(parser.parse_args(['--audio-latency-lat1', '6', '--no-bluetooth-dbus-use-dbus']))
    assert old['lat1'] == '5' or old['lat1'] == 5
    assert new['audio_latency_lat1'] == '6' and new['bluetooth_dbus_use_dbus'] is False
    both = vars(parser.parse_args(['--lat1', '5', '--audio-latency-lat1', '6']))
    assert loader(cli=both).get_raw('AUDIO.LAT1') == '6'                      # canonical flag wins regardless of order
    both = vars(parser.parse_args(['--audio-latency-lat1', '6', '--lat1', '5']))
    assert loader(cli=both).get_raw('AUDIO.LAT1') == '6'


def test_every_canonical_flag_is_registered_once_and_help_names_both_spellings():
    parser = build_cli_parser()
    by_flag = {f: a for a in parser._actions for f in a.option_strings}
    for rid, option in OPTIONS.items():
        if rid in ALIAS_IDS:
            continue
        action = by_flag[option.canonical_cli_flag]
        assert action.dest == option.canonical_cli_dest
        assert option.canonical_key in action.help and rid in action.help or option.canonical_key == rid
        assert by_flag[option.cli_flag].dest == option.cli_dest               # the older flag is still there


# ------------------------------------------------------------------ precedence across tiers is untouched
def test_tier_order_is_unchanged_with_canonical_names(monkeypatch):
    f = nested('AUDIO.LATENCY.LAT1', 'file')
    cli = {'audio_latency_lat1': 'cli'}
    assert loader(f).get_raw('AUDIO.LAT1') == 'file'
    assert loader(f, cli).get_raw('AUDIO.LAT1') == 'cli'
    monkeypatch.setenv('ASHA_AUDIO_LAT1', 'env')
    assert loader(f, cli).get_raw('AUDIO.LAT1') == 'env'                       # ENV > CLI > JSON, even across spellings
    monkeypatch.setenv('ASHA_ENV_CLI_OVER_ENV', 'true')
    assert loader(f, cli).get_raw('AUDIO.LAT1') == 'cli'                       # CLI_OVER_ENV flips ENV and CLI only


def test_defaults_are_reachable_by_either_spelling_with_identical_values():
    resolver = ConfigResolver(loader(), DEFAULTS)
    for rid, canon in CANONICAL.items():
        if rid in LOADER_PINNED:
            continue
        hint = type(OPTIONS[rid].default)
        # an alias id is resolved through its target (catalog.configuration_source_keys), so its
        # effective default is the target's registered default - exactly as before the hierarchy
        effective = OPTIONS[keymap.spellings(rid)[1]].default
        assert resolver.get(rid, hint, None) == resolver.get(canon, hint, None) == effective


def test_typed_values_match_across_spellings_in_every_source(monkeypatch):
    for file in (nested('AUDIO.LAT1', 61), nested('AUDIO.LATENCY.LAT1', 61)):
        r = ConfigResolver(loader(file), DEFAULTS)
        assert r.get('AUDIO.LAT1', int, 0) == r.get('AUDIO.LATENCY.LAT1', int, 0) == 61
    monkeypatch.setenv('ASHA_AUDIO_LATENCY_LAT1', '77')
    r = ConfigResolver(loader(), DEFAULTS)
    assert r.get('AUDIO.LAT1', int, 0) == r.get('AUDIO.LATENCY.LAT1', int, 0) == 77


# ------------------------------------------------------------------ file diagnostics / validation
def test_canonical_paths_are_known_to_file_diagnostics():
    errors, warnings = ConfigValidator.file_diagnostics(keymap.canonical_tree(DEFAULTS))
    assert errors == [] and warnings == []


def test_unknown_keys_are_still_reported_under_a_canonical_group():
    errors, warnings = ConfigValidator.file_diagnostics({'AUDIO': {'LATENCY': {'LAT3': 1}}})
    assert errors == [] and warnings == ['AUDIO.LATENCY.LAT3: 1 (int); unknown setting (ignored)']


def test_json_conflict_and_legacy_notice_warnings():
    data = merge(nested('AUDIO.LAT1', 5), nested('AUDIO.LATENCY.LAT1', 9))
    errors, warnings = ConfigValidator.file_diagnostics(data)
    assert errors == []
    assert any('AUDIO.LATENCY.LAT1=9' in w and 'legacy AUDIO.LAT1=5' in w and 'canonical AUDIO.LATENCY.LAT1 wins' in w for w in warnings)
    assert any('legacy names that are still accepted' in w and 'AUDIO.LAT1 -> AUDIO.LATENCY.LAT1' in w for w in warnings)
    assert ConfigValidator.file_diagnostics(nested('AUDIO.LATENCY.LAT1', 5)) == ([], [])
    equal = merge(nested('AUDIO.LAT1', 5), nested('AUDIO.LATENCY.LAT1', 5))
    assert not any('conflicts' in w for w in ConfigValidator.file_diagnostics(equal)[1])


def test_env_and_cli_conflicts_are_reported_and_resolved_to_the_canonical_name(monkeypatch):
    monkeypatch.setenv('ASHA_AUDIO_LAT1', '5')
    monkeypatch.setenv('ASHA_AUDIO_LATENCY_LAT1', '7')
    warnings = loader(cli={'lat2': 3, 'audio_latency_lat2': 4}).spelling_conflicts()
    assert any(w.startswith("ENV ASHA_AUDIO_LATENCY_LAT1='7' conflicts with ASHA_AUDIO_LAT1='5'") for w in warnings)
    assert any(w.startswith("CLI audio_latency_lat2=4 conflicts with lat2=3") for w in warnings)
    monkeypatch.setenv('ASHA_AUDIO_LAT1', '7')                                  # equal values: no conflict
    assert not any('ASHA_AUDIO_LAT1' in w for w in loader().spelling_conflicts())


def test_validation_messages_keep_the_registered_text_and_append_the_canonical_name():
    resolver = ConfigResolver(loader(nested('AUDIO.LATENCY.LAT1', 'not-a-number')), DEFAULTS)
    errors = ConfigValidator.validate(resolver, CONFIG_SCHEMA)
    assert any(e.startswith('AUDIO.LAT1:') and e.endswith('[canonical: AUDIO.LATENCY.LAT1]') for e in errors)
    assert keymap.rewrite_message('APP.DEBUG x') == 'APP.DEBUG x [canonical: LOGGING.LEVELS.DEBUG]'
    assert keymap.rewrite_message('DBUS.ADAPTER_PATH vs BT.ADAPTER_PATH, APP.DEBUG') == (
        'DBUS.ADAPTER_PATH vs BT.ADAPTER_PATH, APP.DEBUG '
        '[canonical: BLUETOOTH.ADAPTER.PATH.ADAPTER_PATH, LOGGING.LEVELS.DEBUG]')
    already = keymap.rewrite_message('APP.DEBUG x')
    assert keymap.rewrite_message(already) == already                           # idempotent
    for untouched in ('ASHA_APP_DEBUG and BLUETOOTH.DISCOVERY.BLACKLIST.NAME_SUBSTRINGS', 'no setting named here'):
        assert keymap.rewrite_message(untouched) == untouched


# ------------------------------------------------------------------ session + save/reload
def make_session(file=None):
    return SessionConfig(ConfigResolver(loader(file or {}), DEFAULTS))


@pytest.mark.parametrize('spelling', ['AUDIO.LAT1', 'AUDIO.LATENCY.LAT1'])
def test_session_overlay_is_one_entry_per_setting_whatever_the_spelling(spelling):
    session = make_session()
    session.set(spelling, 55)
    assert session.get('AUDIO.LAT1', int, 0) == session.get('AUDIO.LATENCY.LAT1', int, 0) == 55
    assert session.is_set_in_session('AUDIO.LAT1') and session.is_set_in_session('AUDIO.LATENCY.LAT1')
    assert session.get_session_overlay() == {'AUDIO.LAT1': 55}                  # internal id unchanged


def test_session_save_writes_canonical_paths_removes_older_spellings_and_reloads(tmp_path):
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'AUDIO': {'LAT1': 5, 'LAT2': 6, 'ENABLED': False}, 'GATT': {'Volume': {'Value': '0x10'}}, 'X': 1}))
    session = make_session(json.loads(path.read_text()))
    session.set('AUDIO.LAT1', 70)
    session.set('GATT.VOLUME_VALUE', '0x22')
    session.save(str(path))
    saved = json.loads(path.read_text())
    assert saved['AUDIO'] == {'LAT2': 6, 'ENABLED': False, 'LATENCY': {'LAT1': 70}}
    assert saved['ASHA']['VOLUME']['GATT']['VOLUME_VALUE'] == '0x22'
    assert 'GATT' not in saved and saved['X'] == 1
    reloaded = ConfigResolver(loader(saved), DEFAULTS)
    assert reloaded.get('AUDIO.LAT1', int, 0) == 70 and reloaded.get('AUDIO.LAT2', int, 0) == 6
    assert reloaded.get('GATT.VOLUME_VALUE', str, '') == '0x22'
    assert ConfigValidator.file_diagnostics(saved)[1] == [w for w in ConfigValidator.file_diagnostics(saved)[1] if 'conflicts' not in w]


def test_write_canonical_prunes_empty_legacy_parents_only():
    doc = {'GATT': {'Volume': {'Value': '1'}}, 'KEEP': {'a': 1}}
    removed = keymap.write_canonical(doc, 'GATT.VOLUME_VALUE', '2')
    assert removed == ['GATT.Volume.Value'] and 'GATT' not in doc and doc['KEEP'] == {'a': 1}


def test_gtk_apply_latency_save_lands_at_the_canonical_path_and_is_not_overridden(tmp_path):
    from unittest.mock import Mock
    from asha_manager.config.config_save import load_latencies_from_config, save_latencies_to_config
    path = tmp_path / 'config.json'
    # a file that already carries BOTH spellings (e.g. hand-edited after an earlier canonical save)
    path.write_text(json.dumps({'AUDIO': {'LAT1': 10, 'LAT2': 20, 'LATENCY': {'LAT1': 11, 'LAT2': 21}},
                                'APP': {'CONFIG_PATH': str(path)}}))
    cfg = ConfigResolver(loader(json.loads(path.read_text()), None), DEFAULTS)
    assert save_latencies_to_config(cfg, Mock(), 120, 130) is not False
    saved = json.loads(path.read_text())
    assert saved['AUDIO'] == {'LATENCY': {'LAT1': 120, 'LAT2': 130}}
    resolver = ConfigResolver(loader(saved), DEFAULTS)
    assert (resolver.get('AUDIO.LAT1', int, 0), resolver.get('AUDIO.LAT2', int, 0)) == (120, 130)
    assert load_latencies_from_config(cfg, Mock()) == (120, 130)


def test_load_latencies_reads_canonical_then_legacy(tmp_path):
    from unittest.mock import Mock
    from asha_manager.config.config_save import load_latencies_from_config
    for body, expected in (({'AUDIO': {'LAT1': 1, 'LAT2': 2}}, (1, 2)),
                           ({'AUDIO': {'LATENCY': {'LAT1': 3, 'LAT2': 4}}}, (3, 4)),
                           ({'AUDIO': {'LAT1': 1, 'LAT2': 2, 'LATENCY': {'LAT1': 3}}}, (3, 2))):
        path = tmp_path / 'c.json'
        path.write_text(json.dumps(dict(body, APP={'CONFIG_PATH': str(path)})))
        cfg = ConfigResolver(loader(json.loads(path.read_text())), DEFAULTS)
        assert load_latencies_from_config(cfg, Mock()) == expected


def test_save_refuses_a_non_object_canonical_group_without_touching_the_file(tmp_path):
    from unittest.mock import Mock
    from asha_manager.config.config_save import save_latencies_to_config
    path = tmp_path / 'config.json'
    body = json.dumps({'AUDIO': {'LATENCY': 5}, 'APP': {'CONFIG_PATH': str(path)}})
    path.write_text(body)
    cfg = ConfigResolver(loader(json.loads(body)), DEFAULTS)
    assert save_latencies_to_config(cfg, Mock(), 1, 2) is False
    assert path.read_text() == body


# ------------------------------------------------------------------ end-to-end Apply path, docs, call sites
def test_gtk_apply_flush_persists_canonically_and_the_next_start_reads_it(tmp_path):
    """GTK Apply -> LatencyConfigSaver.flush -> JSON -> next start's resolver/diagnostics."""
    from unittest.mock import Mock
    from asha_manager.config.config_save import LatencyConfigSaver
    from asha_manager.core.state import RuntimeState
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'AUDIO': {'LAT1': 40, 'LAT2': 41}, 'APP': {'CONFIG_PATH': str(path)}}))
    cfg = ConfigResolver(loader(json.loads(path.read_text())), DEFAULTS)
    runtime = RuntimeState()
    runtime.set_latencies(88, 99)
    assert LatencyConfigSaver(cfg, Mock(), runtime).flush() is True
    saved = json.loads(path.read_text())
    assert saved['AUDIO'] == {'LATENCY': {'LAT1': 88, 'LAT2': 99}}
    next_start = ConfigResolver(loader(saved), DEFAULTS)
    assert next_start.get('AUDIO.LAT1', int, 0) == 88 and next_start.get('AUDIO.LATENCY.LAT2', int, 0) == 99
    errors, warnings = ConfigValidator.file_diagnostics(saved)
    assert errors == [] and not any('conflicts' in w for w in warnings)


def test_generated_hierarchy_page_is_current():
    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).parent / 'validation'))
    import hierarchy_doc
    assert hierarchy_doc.main(['--check']) == 0


def test_every_literal_key_consumers_read_is_a_known_spelling():
    """Production call sites may use either spelling; a typo in either would silently read nothing."""
    import ast
    from pathlib import Path
    root = Path(__file__).resolve().parents[1]
    historical = set(FILE_ALIASES.values())
    unknown = []
    for source in root.rglob('*.py'):
        if 'tests' in source.relative_to(root).parts:
            continue
        for node in ast.walk(ast.parse(source.read_text())):
            if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and node.func.attr in ('get', 'get_raw', 'get_cv') and node.args
                    and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str)):
                name = node.args[0].value
                head = name.split('.')[0]
                looks_like_key = '.' in name and head.isupper() and name.replace('.', '').replace('_', '').isalnum()
                if looks_like_key and not (keymap.is_registered(name) or name in historical):
                    unknown.append((str(source.relative_to(root)), node.lineno, name))
    assert unknown == []


def _settings_classes():
    import inspect
    import asha_manager.config.settings as package
    return sorted((name, cls) for name, cls in vars(package).items()
                  if inspect.isclass(cls) and hasattr(cls, 'from_config')
                  and cls.__module__.startswith('asha_manager.config.settings'))


def _legacy_layout():
    """Every registered setting at its default, in the pre-hierarchy (registered-id) JSON layout."""
    data = {}
    for rid, option in OPTIONS.items():
        if rid in ALIAS_IDS:
            continue
        node = data
        *parents, leaf = rid.split('.')
        for part in parents:
            node = node.setdefault(part, {})
        node[leaf] = copy.deepcopy(option.default)
    return data


CARRIED = {'GattManagerSettings': dict(volume_id='v', volume_value='0x10', volume_sec_value='0x11')}
NOT_SETTINGS = {'_ResolvedSettings'}      # private helper of the resolver, not a settings class


@pytest.mark.parametrize('name,cls', [(n, c) for n, c in _settings_classes() if n not in NOT_SETTINGS],
                         ids=[n for n, _ in _settings_classes() if n not in NOT_SETTINGS])
def test_runtime_settings_capture_identical_values_from_every_layout(name, cls):
    """Consumers receive the same effective values from {}, the legacy layout and the canonical layout.

    Random-range defaults (``random:a,b``) are drawn once per capture, so the generator is re-seeded
    before each capture: identical inputs then give identical draws.
    """
    import random

    import dataclasses

    def capture(data):
        random.seed(1234)
        obj = cls.from_config(ConfigResolver(loader(data), DEFAULTS), **CARRIED.get(name, {}))
        # field-wise: several settings classes are declared eq=False (identity equality)
        return {f.name: getattr(obj, f.name) for f in dataclasses.fields(obj)}

    empty, legacy, canonical = capture({}), capture(_legacy_layout()), capture(keymap.canonical_tree(DEFAULTS))
    assert empty and empty == legacy == canonical


def test_non_default_values_reach_the_runtime_settings_through_either_spelling():
    """Representative consumers (GATT trigger, ASHA stream control) see non-default values identically."""
    import dataclasses
    from asha_manager.config.settings import AshaControlSettings, GattManagerSettings

    import random

    def capture(cls, data, **kw):
        random.seed(99)               # random-range defaults are drawn once per capture
        obj = cls.from_config(ConfigResolver(loader(data), DEFAULTS), **kw)
        return {f.name: getattr(obj, f.name) for f in dataclasses.fields(obj)}

    carried = CARRIED['GattManagerSettings']
    base = capture(GattManagerSettings, {}, **carried)
    for rid, value in (('GATT.FREQUENCY_INT', 7.5), ('GATT.ALLOW', not DEFAULTS['GATT']['ALLOW'])):
        old = capture(GattManagerSettings, nested(rid, value), **carried)
        new = capture(GattManagerSettings, nested(CANONICAL[rid], value), **carried)
        assert old == new and old != base, rid
        cli = ConfigResolver(loader(cli={OPTIONS[rid].canonical_cli_dest: str(value)}), DEFAULTS)
        assert cli.get(rid, type(value), None) == value
    key = 'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'
    old = capture(AshaControlSettings, nested(key, 3.0))
    new = capture(AshaControlSettings, nested(CANONICAL[key], 3.0))
    assert old == new and old['stop_min_pause_seconds'] == 3.0


@pytest.mark.parametrize('order', [('DBUS.ADAPTER_PATH', 'BT.ADAPTER_PATH'), ('BT.ADAPTER_PATH', 'DBUS.ADAPTER_PATH')])
def test_session_save_writes_the_value_get_returns_whatever_order_alias_entries_were_set(tmp_path, order):
    session = make_session()
    for key in order:
        session.set(key, 'canonical-target' if key.startswith('DBUS') else 'alias')
    expected = session.get('BT.ADAPTER_PATH', str, '')
    assert expected == session.get('DBUS.ADAPTER_PATH', str, '') == 'canonical-target'
    path = tmp_path / 'c.json'
    session.save(str(path))
    saved = json.loads(path.read_text())
    assert saved['BLUETOOTH']['ADAPTER']['PATH']['ADAPTER_PATH'] == 'canonical-target'
    assert 'DBUS' not in saved and 'BT' not in saved
    assert ConfigResolver(loader(saved), DEFAULTS).get('BT.ADAPTER_PATH', str, '') == 'canonical-target'
