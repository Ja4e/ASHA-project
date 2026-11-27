"""APP.ENABLE_BLUETOOTH and APP.MANUAL_PAIRING: settings behind the historical
--enable-bluetooth and --manual-pairing switches.

Both default to False. JSON, ENV, the catalog flag (--app-enable-bluetooth /
--app-manual-pairing, with --no- forms) and the historical switch all reach the
same bootstrap decision. No radio, bus, subprocess or GTK loop is used.
"""
import ast
import json
import os
from contextlib import ExitStack
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest
from test_configuration_rewiring import ROOT, config

from asha_manager.bluetooth.manual_pairing import ManualPairingWorkflow
from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import SessionModeSettings, configuration_options
from asha_manager.app import wiring as bootstrap

KEYS = {'enable_bluetooth': 'APP.ENABLE_BLUETOOTH', 'manual_pairing': 'APP.MANUAL_PAIRING'}
LEGACY = {'enable_bluetooth': '--enable-bluetooth', 'manual_pairing': '--manual-pairing'}
CATALOG = {'enable_bluetooth': '--app-enable-bluetooth', 'manual_pairing': '--app-manual-pairing'}
ENV = {'enable_bluetooth': 'ASHA_APP_ENABLE_BLUETOOTH', 'manual_pairing': 'ASHA_APP_MANUAL_PAIRING'}


class Reached(Exception):
    pass


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


# --- registration --------------------------------------------------------------

@pytest.mark.parametrize('field', list(KEYS))
def test_registered_with_false_default_in_normal_cli_group(field):
    key = KEYS[field]
    options = {o.key: o for o in configuration_options()}
    assert options[key].default is False
    assert DEFAULTS['APP'][key.split('.')[1]] is False
    assert SessionModeSettings.CONFIG_KEYS[field] == key
    parser = build_cli_parser()
    normal = next(g for g in parser._action_groups if g.title == 'Normal user configuration')
    canonical_flag = options[key].canonical_cli_flag
    assert canonical_flag in {s for a in normal._group_actions for s in a.option_strings}
    aliases = next(g for g in parser._action_groups if g.title == 'Compatibility aliases')
    alias_flags = {s for a in aliases._group_actions for s in a.option_strings}
    assert CATALOG[field] in alias_flags                 # the older --app-... flag is still registered
    legacy = next(a for a in aliases._group_actions if LEGACY[field] in a.option_strings)
    assert f'[alias for {canonical_flag}]' in legacy.help


@pytest.mark.parametrize('field', list(KEYS))
def test_absent_switch_does_not_mask_the_file(field):
    assert getattr(build_cli_parser().parse_args([]), field) is None
    option = KEYS[field].split('.')[1]
    assert getattr(SessionModeSettings.from_config(config({'APP': {option: True}})), field) is True


@pytest.mark.parametrize('field', list(KEYS))
@pytest.mark.parametrize('source,expected', [
    ('default', False), ('json', True), ('env', True), ('legacy', True), ('catalog', True),
    ('env_false_over_json', False), ('no_catalog_over_json', False)])
def test_every_source_reaches_the_snapshot(field, source, expected):
    option = KEYS[field].split('.')[1]
    data, argv, env = None, [], {}
    if source in ('json', 'env_false_over_json', 'no_catalog_over_json'):
        data = {'APP': {option: True}}
    if source == 'env':
        env = {ENV[field]: 'true'}
    elif source == 'env_false_over_json':
        env = {ENV[field]: 'false'}
    elif source == 'legacy':
        argv = [LEGACY[field]]
    elif source == 'catalog':
        argv = [CATALOG[field]]
    elif source == 'no_catalog_over_json':
        argv = ['--no-' + CATALOG[field][2:]]
    with patch.dict('os.environ', env):
        cfg = config(data, argv) if argv else config(data)
        assert getattr(SessionModeSettings.from_config(cfg), field) is expected


# --- APP.ENABLE_BLUETOOTH: bootstrap OS preparation -----------------------------

def _run_create(tmp_path, data, argv=(), env=None):
    path = tmp_path / 'config.json'
    data = dict(data)
    data.setdefault('APP', {}).setdefault('PRIMARY_DEVICES', ['Aid'])
    path.write_text(json.dumps(data))
    args = build_cli_parser().parse_args(['--config', str(path), *argv])
    with ExitStack() as stack:
        stack.enter_context(patch.dict('os.environ', env or {}))
        mocks = {name: stack.enter_context(patch(f'asha_manager.bluetooth.startup.{name}'))
                 for name in ('prepare_bluetooth_os', 'enable_bluetooth')}
        # Logging is the first step after the OS preparation; stop there.
        stack.enter_context(patch.object(bootstrap, 'setup_logging', side_effect=Reached))
        with pytest.raises(Reached):
            bootstrap.Bootstrap.create(args)
    return [name for name, mock in mocks.items() if mock.called]


@pytest.mark.parametrize('agent,called', [(True, 'prepare_bluetooth_os'), (False, 'enable_bluetooth')])
@pytest.mark.parametrize('source', ['json', 'env', 'catalog', 'legacy'])
def test_enable_bluetooth_from_any_source_runs_the_startup_step(tmp_path, agent, called, source):
    data = {'DBUS': {'AGENT': agent}}
    argv, env = [], None
    if source == 'json':
        data['APP'] = {'ENABLE_BLUETOOTH': True}
    elif source == 'env':
        env = {'ASHA_APP_ENABLE_BLUETOOTH': 'true'}
    else:
        argv = [CATALOG['enable_bluetooth'] if source == 'catalog' else LEGACY['enable_bluetooth']]
    assert _run_create(tmp_path, data, argv, env) == [called]


@pytest.mark.parametrize('data,argv,env', [
    ({}, [], None),
    ({'APP': {'ENABLE_BLUETOOTH': False}}, [], None),
    ({'APP': {'ENABLE_BLUETOOTH': True}}, ['--no-app-enable-bluetooth'], None),
    ({'APP': {'ENABLE_BLUETOOTH': True}}, [], {'ASHA_APP_ENABLE_BLUETOOTH': 'false'})])
def test_enable_bluetooth_off_runs_no_startup_step(tmp_path, data, argv, env):
    assert _run_create(tmp_path, data, argv, env) == []


def test_enable_bluetooth_failure_from_json_exits_with_configured_code(tmp_path):
    from asha_manager.bluetooth.startup import BluetoothStartupError
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'APP': {'ENABLE_BLUETOOTH': True, 'EXIT_CODE_CONFIG_ERROR': 23,
                                        'PRIMARY_DEVICES': ['L']}}))
    args = build_cli_parser().parse_args(['--config', str(path)])
    with patch('asha_manager.bluetooth.startup.prepare_bluetooth_os', side_effect=BluetoothStartupError('x')), \
         patch('asha_manager.bluetooth.startup.enable_bluetooth', side_effect=BluetoothStartupError('x')), \
         patch.object(bootstrap, 'setup_logging') as logging, pytest.raises(SystemExit) as result:
        bootstrap.Bootstrap.create(args)
    assert result.value.code == 23
    logging.assert_not_called()


def _lifecycle_statements():
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    method = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef)
                  and n.name == '_create_bluetooth_manager')
    wanted = []
    for node in method.body:
        if isinstance(node, ast.Assign) and any(
                (isinstance(t, ast.Name) and t.id == 'enable_power')
                or (isinstance(t, ast.Attribute) and t.attr == 'dbus_lifecycle') for t in node.targets):
            wanted.append(node)
    assert len(wanted) == 2
    return wanted


@pytest.mark.parametrize('enabled', [True, False])
def test_enable_bluetooth_selects_adapter_power_after_agent_registration(enabled):
    snapshot = SessionModeSettings.from_config(config({'APP': {'ENABLE_BLUETOOTH': enabled}}))
    lifecycle = Mock()
    namespace = {'session_modes': snapshot, 'BluetoothDBusLifecycle': lifecycle, 'config': Mock(),
                 'backend': Mock(), 'logger': Mock(), 'bluetooth': NS()}
    exec(compile(ast.Module(body=_lifecycle_statements(), type_ignores=[]), 'bootstrap', 'exec'), namespace)
    assert lifecycle.call_args.kwargs['enable_power'] is enabled
    assert namespace['bluetooth'].dbus_lifecycle is lifecycle.return_value


# --- APP.MANUAL_PAIRING: workflow installation ----------------------------------

class FakeDBusBackend:
    def __init__(self, *args, **kwargs):
        self._proxy = Mock(name='proxy')


def _backend(data=None, argv=(), env=None):
    with patch.dict('os.environ', env or {}):
        cfg = config(data, list(argv)) if argv else config(data)
        modes = SessionModeSettings.from_config(cfg)
        with patch.object(bootstrap, 'BluetoothctlPool'), patch.object(bootstrap, 'BluetoothCache'), \
             patch.object(bootstrap, 'HAS_DBUS', True), patch.object(bootstrap, 'DBusBackend', FakeDBusBackend), \
             patch.object(bootstrap, 'BluetoothctlBackend', side_effect=lambda *a, **k: NS()):
            _pool, use_dbus, backend = bootstrap.Bootstrap._create_bluetooth_backend(
                Mock(), cfg, Mock(), False, Mock(), Mock(), modes)
    return use_dbus, backend


@pytest.mark.parametrize('data,argv,env', [
    ({'APP': {'MANUAL_PAIRING': True}, 'BT': {'USE_DBUS': True}}, [], None),
    ({'BT': {'USE_DBUS': True}}, [], {'ASHA_APP_MANUAL_PAIRING': 'true'}),
    ({'BT': {'USE_DBUS': True}}, ['--app-manual-pairing'], None),
    ({'BT': {'USE_DBUS': True}}, ['--manual-pairing'], None)])
def test_manual_pairing_from_any_source_installs_the_workflow(data, argv, env):
    use_dbus, backend = _backend(data, argv, env)
    assert use_dbus is True
    assert isinstance(backend.manual_pairing, ManualPairingWorkflow)
    assert backend.manual_pairing.proxy is backend._proxy


@pytest.mark.parametrize('data,argv,env', [
    ({'BT': {'USE_DBUS': True}}, [], None),
    ({'APP': {'MANUAL_PAIRING': True}, 'BT': {'USE_DBUS': True}}, ['--no-app-manual-pairing'], None),
    ({'APP': {'MANUAL_PAIRING': True}, 'BT': {'USE_DBUS': True}}, [], {'ASHA_APP_MANUAL_PAIRING': 'false'})])
def test_manual_pairing_off_keeps_the_ordinary_connect_path(data, argv, env):
    _use_dbus, backend = _backend(data, argv, env)
    assert not hasattr(backend, 'manual_pairing')


def test_manual_pairing_from_json_without_dbus_is_rejected_with_the_existing_error():
    with pytest.raises(RuntimeError, match='--manual-pairing requires an available --use-dbus backend'):
        _backend({'APP': {'MANUAL_PAIRING': True}, 'BT': {'USE_DBUS': False}})


def test_manual_pairing_help_names_the_delay_setting_instead_of_a_fixed_value():
    # MANUAL_PAIR.INITIAL_DELAY is configurable; the help must not quote a number.
    action = next(a for a in build_cli_parser()._actions if '--manual-pairing' in a.option_strings)
    assert 'MANUAL_PAIR.INITIAL_DELAY' in action.help
    assert '%g' % DEFAULTS['MANUAL_PAIR']['INITIAL_DELAY'] not in action.help

