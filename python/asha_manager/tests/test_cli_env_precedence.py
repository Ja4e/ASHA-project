"""ENV.CLI_OVER_ENV: the single CLI-vs-ENV source-order switch.

False (default) keeps ENV > CLI > JSON > DEFAULTS; True selects
CLI > ENV > JSON > DEFAULTS. Only the winner between those two tiers may
change: coercion, validation, aliases, the JSON/DEFAULTS tiers and parser
rejection behave exactly as with the default order.
"""
import copy
import json
import re
from pathlib import Path
from unittest.mock import patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import configuration_options

ROOT = Path(__file__).resolve().parents[2]
OPTION = 'ENV.CLI_OVER_ENV'
CALLER_DEFAULT = object()

# How the option itself is supplied: nothing, or true/false via each normal source.
OPTION_SOURCES = {
    'absent': ((), {}, {}),
    'file-false': ((), {}, {'ENV': {'CLI_OVER_ENV': False}}),
    'env-false': ((), {'ASHA_ENV_CLI_OVER_ENV': 'false'}, {}),
    'cli-false': (('--no-env-cli-over-env',), {}, {}),
    'file-true': ((), {}, {'ENV': {'CLI_OVER_ENV': True}}),
    'env-true': ((), {'ASHA_ENV_CLI_OVER_ENV': 'true'}, {}),
    'cli-true': (('--env-cli-over-env',), {}, {}),
}
OFF = ('absent', 'file-false', 'env-false', 'cli-false')
ON = ('file-true', 'env-true', 'cli-true')

# key, type hint, ENV name, ENV raw, ENV value, CLI argv, CLI value, file value
TYPE_CASES = [
    ('GTK.KEEP_ON_RECONNECT', bool, 'ASHA_GTK_KEEP_ON_RECONNECT', 'true', True,
     ('--no-gtk-keep-on-reconnect',), False, True),
    ('PL.STEP', int, 'ASHA_PL_STEP', '7', 7, ('--pl-step', '9'), 9, 11),
    ('PL.COOLDOWN', float, 'ASHA_PL_COOLDOWN', '1.5', 1.5, ('--pl-cooldown', '2.5'), 2.5, 3.5),
    ('GTK.WINDOW_TITLE', str, 'ASHA_GTK_WINDOW_TITLE', 'From ENV', 'From ENV',
     ('--gtk-window-title', 'From CLI'), 'From CLI', 'From FILE'),
    ('APP.PRIMARY_DEVICES', list, 'ASHA_APP_PRIMARY_DEVICES', 'Env Aid,Env Two', ['Env Aid', 'Env Two'],
     ('--app-primary-devices', '["Cli Aid"]'), ['Cli Aid'], ['File Aid']),
    ('BT.INIT_COMMANDS', list, 'ASHA_BT_INIT_COMMANDS', '[["rfkill","unblock","bluetooth"]]',
     [['rfkill', 'unblock', 'bluetooth']],
     ('--bt-init-commands', '[["bluetoothctl", "power", "on"]]'), [['bluetoothctl', 'power', 'on']],
     [['rfkill', 'unblock', 'all']]),
]
TYPE_IDS = [case[0] for case in TYPE_CASES]


@pytest.fixture(autouse=True)
def isolated_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def merge(base, extra):
    out = copy.deepcopy(base)
    for key, value in extra.items():
        out[key] = merge(out[key], value) if isinstance(value, dict) and isinstance(out.get(key), dict) else value
    return out


def nested(key, value):
    section, name = key.split('.', 1)
    return {section: {name: value}}


def resolve(key, hint, option='absent', argv=(), env=None, data=None):
    """Resolved value (CALLER_DEFAULT when coercion fails) and validator errors naming key.

    ENV is read at resolution time, so it stays patched for construction,
    resolution and validation alike.
    """
    option_argv, option_env, option_data = OPTION_SOURCES[option]
    with patch.dict('os.environ', {**(env or {}), **option_env}):
        args = vars(build_cli_parser().parse_args([*argv, *option_argv]))
        resolver = ConfigResolver(ConfigLoader(args, file_data=merge(data or {}, option_data)), DEFAULTS)
        value = resolver.get(key, hint, CALLER_DEFAULT)
        errors = [e for e in ConfigValidator.validate(resolver, CONFIG_SCHEMA) if key in e]
    return value, errors


def registered_default(key):
    value = DEFAULTS
    for part in key.split('.'):
        value = value[part]
    return value


# ------------------------------------------------------------------ registration and docs
def test_exactly_one_precedence_setting_registered_with_false_default():
    options = {o.key: o for o in configuration_options()}
    assert [k for k in options if re.search(r'CLI_OVER|ENV_OVER|PRECEDENCE', k)] == [OPTION]
    option = options[OPTION]
    assert option.default is False and DEFAULTS['ENV']['CLI_OVER_ENV'] is False
    assert option.cli_flag == '--env-cli-over-env'
    assert option.env_name == 'ASHA_ENV_CLI_OVER_ENV'
    assert resolve(OPTION, bool) == (False, [])


@pytest.mark.parametrize('source,expected', [
    ('file-true', True), ('env-true', True), ('cli-true', True),
    ('file-false', False), ('env-false', False), ('cli-false', False)])
def test_option_loads_from_every_normal_source(source, expected):
    assert resolve(OPTION, bool, source) == (expected, [])


def test_option_documented_in_annotations_example_config_catalog_and_wiki():
    import sys
    sys.path.insert(0, str(ROOT / 'asha_manager' / 'tests' / 'validation'))
    try:
        import doc_sync
    finally:
        sys.path.pop(0)
    note = doc_sync.annotations()[OPTION]
    assert note['cli'] == '--env-cli-over-env' and note['env'] == 'ASHA_ENV_CLI_OVER_ENV'
    assert 'CLI > ENV > JSON > DEFAULTS' in note['description']
    example = json.loads((ROOT / 'config.example.json').read_text())
    assert example['RUNTIME']['ENV']['CLI_OVER_ENV'] is False        # canonical layout
    assert ('| `ENV.CLI_OVER_ENV` | `RUNTIME.ENV.CLI_OVER_ENV` | `ASHA_ENV_CLI_OVER_ENV` | `--env-cli-over-env` | `false` |'
            in (ROOT / 'CONFIGURATION.md').read_text())
    assert '### `ENV.CLI_OVER_ENV`' in (ROOT / 'wiki' / 'Configuration-ENV.md').read_text()


def test_option_is_a_session_restart_setting():
    assert ConfigChangeHandler(None, None, None).classify(OPTION) == 'session_restart'


def test_single_decision_point_no_consumer_checks():
    """Only the registry, the name table (data only), the loader and the --help description name the option."""
    package = ROOT / 'asha_manager'
    users = sorted(str(p.relative_to(package)) for p in package.rglob('*.py')
                   if 'tests' not in p.relative_to(package).parts and 'CLI_OVER_ENV' in p.read_text())
    assert users == ['cli.py', 'config/defaults.py', 'config/hierarchy.py', 'config/loader.py']
    assert [str(p.relative_to(package)) for p in package.rglob('*.py')
            if 'tests' not in p.relative_to(package).parts and '_cli_over_env' in p.read_text()] == [
        'config/loader.py']


# ------------------------------------------------------------------ one source only: never affected
@pytest.mark.parametrize('option', OFF + ON)
@pytest.mark.parametrize('key,hint,env_name,env_raw,env_value,cli_argv,cli_value,file_value', TYPE_CASES, ids=TYPE_IDS)
def test_single_source_results_do_not_depend_on_option(option, key, hint, env_name, env_raw, env_value,
                                                       cli_argv, cli_value, file_value):
    data = nested(key, file_value)
    assert resolve(key, hint, option, argv=cli_argv) == (cli_value, [])
    assert resolve(key, hint, option, argv=cli_argv, data=data) == (cli_value, [])
    assert resolve(key, hint, option, env={env_name: env_raw}) == (env_value, [])
    assert resolve(key, hint, option, env={env_name: env_raw}, data=data) == (env_value, [])
    assert resolve(key, hint, option, data=data) == (file_value, [])
    neither = resolve(key, hint, 'absent')
    assert resolve(key, hint, option) == neither
    default = registered_default(key)
    if not (isinstance(default, str) and hint is not str):  # PL.COOLDOWN defaults to a random: wrapper
        assert neither == (default, [])


# ------------------------------------------------------------------ both sources: the only change
@pytest.mark.parametrize('with_file', [False, True])
@pytest.mark.parametrize('option', OFF)
@pytest.mark.parametrize('key,hint,env_name,env_raw,env_value,cli_argv,cli_value,file_value', TYPE_CASES, ids=TYPE_IDS)
def test_both_sources_option_off_env_wins(option, with_file, key, hint, env_name, env_raw, env_value,
                                          cli_argv, cli_value, file_value):
    data = nested(key, file_value) if with_file else None
    assert env_value != cli_value
    assert resolve(key, hint, option, argv=cli_argv, env={env_name: env_raw}, data=data) == (env_value, [])


@pytest.mark.parametrize('with_file', [False, True])
@pytest.mark.parametrize('option', ON)
@pytest.mark.parametrize('key,hint,env_name,env_raw,env_value,cli_argv,cli_value,file_value', TYPE_CASES, ids=TYPE_IDS)
def test_both_sources_option_on_cli_wins(option, with_file, key, hint, env_name, env_raw, env_value,
                                         cli_argv, cli_value, file_value):
    data = nested(key, file_value) if with_file else None
    assert resolve(key, hint, option, argv=cli_argv, env={env_name: env_raw}, data=data) == (cli_value, [])


@pytest.mark.parametrize('key,hint,env_name,env_raw,env_value,equal_argv', [
    ('GTK.KEEP_ON_RECONNECT', bool, 'ASHA_GTK_KEEP_ON_RECONNECT', 'true', True, ('--gtk-keep-on-reconnect',)),
    ('PL.STEP', int, 'ASHA_PL_STEP', '7', 7, ('--pl-step', '7')),
    ('GTK.WINDOW_TITLE', str, 'ASHA_GTK_WINDOW_TITLE', 'Same', 'Same', ('--gtk-window-title', 'Same')),
    ('APP.PRIMARY_DEVICES', list, 'ASHA_APP_PRIMARY_DEVICES', 'A,B', ['A', 'B'],
     ('--app-primary-devices', '["A", "B"]')),
])
def test_equivalent_values_resolve_identically_in_both_modes(key, hint, env_name, env_raw, env_value, equal_argv):
    for option in OFF + ON:
        assert resolve(key, hint, option, argv=equal_argv, env={env_name: env_raw}) == (env_value, [])


# ------------------------------------------------------------------ invalid values: same handling, winner only
PL_STEP_ERRORS = ["PL.STEP: 'x7' (str); expected int; coercion failed [canonical: AUDIO.PACKET_LOSS.STEP]",
                  'Packet loss policy: PL.STEP requires integer in 1..500 [canonical: AUDIO.PACKET_LOSS.STEP]']
COOLDOWN_ERRORS = ["PL.COOLDOWN: 'def' (str); expected float; coercion failed [canonical: AUDIO.PACKET_LOSS.COOLDOWN]",
                   'Packet loss policy: PL.COOLDOWN requires finite seconds in 0..300 for every choice/endpoint [canonical: AUDIO.PACKET_LOSS.COOLDOWN]']


@pytest.mark.parametrize('option', OFF)
def test_invalid_env_wins_and_reports_when_off(option):
    env = {'ASHA_PL_STEP': 'x7'}
    assert resolve('PL.STEP', int, option, argv=('--pl-step', '9'), env=env) == (CALLER_DEFAULT, PL_STEP_ERRORS)
    assert resolve('PL.STEP', int, option, env=env) == (CALLER_DEFAULT, PL_STEP_ERRORS)


@pytest.mark.parametrize('option', ON)
def test_invalid_env_ignored_when_valid_cli_wins_but_reported_alone(option):
    env = {'ASHA_PL_STEP': 'x7'}
    assert resolve('PL.STEP', int, option, argv=('--pl-step', '9'), env=env) == (9, [])
    assert resolve('PL.STEP', int, option, argv=('--pl-step', '9'), env=env,
                   data=nested('PL.STEP', 11)) == (9, [])
    # No CLI value: the invalid ENV still wins, with the identical coercion/validation outcome.
    assert resolve('PL.STEP', int, option, env=env) == (CALLER_DEFAULT, PL_STEP_ERRORS)
    list_env = {'ASHA_APP_PRIMARY_DEVICES': '[broken'}
    assert resolve('APP.PRIMARY_DEVICES', list, option, argv=('--app-primary-devices', '["Cli Aid"]'),
                   env=list_env)[0] == ['Cli Aid']


@pytest.mark.parametrize('option', OFF)
def test_invalid_cli_ignored_when_env_wins(option):
    env = {'ASHA_PL_COOLDOWN': '1.5'}
    assert resolve('PL.COOLDOWN', float, option, argv=('--pl-cooldown', 'def'), env=env) == (1.5, [])


@pytest.mark.parametrize('option', ON)
def test_invalid_cli_wins_without_fallback_when_on(option):
    env = {'ASHA_PL_COOLDOWN': '1.5'}
    got = resolve('PL.COOLDOWN', float, option, argv=('--pl-cooldown', 'def'), env=env,
                  data=nested('PL.COOLDOWN', 3.5))
    assert got == (CALLER_DEFAULT, COOLDOWN_ERRORS)
    # Identical to the long-standing invalid-CLI-only outcome.
    assert got == resolve('PL.COOLDOWN', float, 'absent', argv=('--pl-cooldown', 'def'))


@pytest.mark.parametrize('option', OFF + ON)
def test_parser_typed_cli_rejection_unchanged(option):
    with pytest.raises(SystemExit) as exc:
        resolve('PL.STEP', int, option, argv=('--pl-step', 'y9'), env={'ASHA_PL_STEP': '7'})
    assert exc.value.code == 2


def test_invalid_option_value_keeps_default_order_and_is_reported():
    env = {'ASHA_ENV_CLI_OVER_ENV': 'maybe', 'ASHA_GTK_WINDOW_TITLE': 'From ENV'}
    argv = ('--gtk-window-title', 'From CLI', '--env-cli-over-env')
    value, _ = resolve('GTK.WINDOW_TITLE', str, argv=argv, env=env)
    assert value == 'From ENV'
    option_value, option_errors = resolve(OPTION, bool, argv=argv, env=env)
    assert option_value is CALLER_DEFAULT
    assert option_errors and all(e.startswith(OPTION) for e in option_errors)


# ------------------------------------------------------------------ the option's own resolution
@pytest.mark.parametrize('env_raw,argv,data,effective', [
    ('true', ('--no-env-cli-over-env',), None, True),
    ('false', ('--env-cli-over-env',), None, False),
    ('false', (), {'ENV': {'CLI_OVER_ENV': True}}, False),
    (None, ('--env-cli-over-env',), {'ENV': {'CLI_OVER_ENV': False}}, True),
])
def test_option_itself_always_resolves_env_over_cli(env_raw, argv, data, effective):
    env = {} if env_raw is None else {'ASHA_ENV_CLI_OVER_ENV': env_raw}
    title_env = {**env, 'ASHA_GTK_WINDOW_TITLE': 'From ENV'}
    title_argv = (*argv, '--gtk-window-title', 'From CLI')
    assert resolve(OPTION, bool, argv=argv, env=env, data=data) == (effective, [])
    # The resolved (reported/validated) value is the one actually in effect.
    assert resolve(OPTION, bool, argv=title_argv, env=title_env, data=data) == (effective, [])
    assert resolve('GTK.WINDOW_TITLE', str, argv=title_argv, env=title_env, data=data)[0] == (
        'From CLI' if effective else 'From ENV')


def test_option_captured_once_at_loader_construction():
    args = vars(build_cli_parser().parse_args(['--gtk-window-title', 'From CLI']))
    loader = ConfigLoader(args, file_data={})
    with patch.dict('os.environ', {'ASHA_ENV_CLI_OVER_ENV': 'true', 'ASHA_GTK_WINDOW_TITLE': 'From ENV'}):
        assert ConfigResolver(loader, DEFAULTS).get('GTK.WINDOW_TITLE', str) == 'From ENV'


# ------------------------------------------------------------------ tier internals preserved
@pytest.mark.parametrize('option', OFF + ON)
def test_compatibility_names_and_within_tier_order_preserved(option):
    on = option in ON
    compat = {'ASHA_BT_ADAPTER_PATH': '/org/bluez/hci1'}
    argv = ('--dbus-adapter-path', '/org/bluez/hci9')
    assert resolve('DBUS.ADAPTER_PATH', str, option, argv=argv, env=compat)[0] == (
        '/org/bluez/hci9' if on else '/org/bluez/hci1')
    both = {**compat, 'ASHA_DBUS_ADAPTER_PATH': '/org/bluez/hci3'}
    assert resolve('DBUS.ADAPTER_PATH', str, option, env=both)[0] == '/org/bluez/hci3'
    # Selected compatibility list variable (PRI_O) and repeatable CLI alias.
    assert resolve('APP.PRIMARY_DEVICES', list, option, argv=('--primary-device', 'Cli Rep'),
                   env={'PRI_O': 'Pri O Aid'})[0] == (['Cli Rep'] if on else ['Pri O Aid'])
    assert resolve('APP.PRIMARY_DEVICES', list, option,
                   env={'PRI_O': 'Pri O Aid', 'ASHA_APP_PRIMARY_DEVICES': 'Canon'})[0] == ['Canon']
    # Explicit connection-delay ENV name.
    assert resolve('DELAY.CONNECTION_SECONDS', float, option, argv=('--connection-delay', '4.0'),
                   env={'ASHA_DELAY_CONNECTION_SECONDS': '2.0'})[0] == (4.0 if on else 2.0)
    # Nested legacy JSON alias stays inside the JSON tier.
    nested_file = {'GATT': {'Volume': {'Value': '0x11'}}}
    assert resolve('GATT.VOLUME_VALUE', str, option, data=nested_file)[0] == '0x11'
    assert resolve('GATT.VOLUME_VALUE', str, option, argv=('--gatt-volume-value', '0xE1'),
                   data=nested_file)[0] == '0xE1'


@pytest.mark.parametrize('option', OFF + ON)
def test_env_prefix_bootstrap_keeps_env_over_cli(option):
    env = {'ASHA_ENV_PREFIX': 'ENVPFX_', 'ENVPFX_GTK_WINDOW_TITLE': 'Prefixed'}
    argv = ('--env-prefix', 'CLIPFX_')
    assert resolve('ENV.PREFIX', str, option, argv=argv, env=env) == ('ENVPFX_', [])
    if option != 'env-true':  # env-true uses the default-prefix option name, not ENVPFX_
        assert resolve('GTK.WINDOW_TITLE', str, option, argv=argv, env=env)[0] == 'Prefixed'

