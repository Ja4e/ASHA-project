"""APP session-mode switches and the configuration-error exit code.

Keys: APP.CLEAN_STATE, PAIR_MODE, DISABLE_ADVERTISEMENT, RESET_ON_FAILURE,
LOUDNESS, PRIMARY_ONLY, SECONDARY_ONLY, DISCONNECT_ON_EXIT, ENABLE_BLUETOOTH,
MANUAL_PAIRING and EXIT_CODE_CONFIG_ERROR.  No radio, bus, subprocess or GTK loop is used.
"""
import ast
import dataclasses
import json
import os
from contextlib import ExitStack
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import manager as manager_module, scanner
from asha_manager.bluetooth.connect_trace import ConnectTracer
from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import SessionModeSettings, config_error_exit_code
from asha_manager.app import wiring as bootstrap
from test_bluetooth_cli_adapter_profile import initialize, make
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_gatt_trigger_session import _make_monitor

FIELDS = dict(SessionModeSettings.CONFIG_KEYS)
LEGACY = {'clean_state': '--clean-state', 'pair_mode': '--pair',
          'disable_advertisement': '--disable-advertisement',
          'reset_on_failure': '--reset-on-failure', 'loudness': '--loudness',
          'primary_only': '--primary-only', 'secondary_only': '--secondary-only',
          'disconnect_on_exit': '--disconnect', 'enable_bluetooth': '--enable-bluetooth',
          'manual_pairing': '--manual-pairing'}
DEFAULT_EXIT = DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


def modes(data=None, argv=()):
    return SessionModeSettings.from_config(config(data, list(argv)) if argv else config(data))


def direct(**changes):
    values = dict.fromkeys(FIELDS, False)
    values.update(changes)
    return SessionModeSettings(**values)


# --- profile ---------------------------------------------------------------

def test_registered_defaults_and_frozen():
    settings = modes()
    assert settings == SessionModeSettings(**{f: DEFAULTS['APP'][k.split('.')[1]] for f, k in FIELDS.items()})
    assert settings.mode_override is None
    with pytest.raises(dataclasses.FrozenInstanceError):
        settings.loudness = True


@pytest.mark.parametrize('field', list(FIELDS))
def test_file_legacy_cli_catalog_cli_and_env_reach_each_field(field):
    option = FIELDS[field].split('.')[1]
    assert getattr(modes({'APP': {option: True}}), field) is True
    assert getattr(modes(argv=[LEGACY[field]]), field) is True
    assert getattr(modes(argv=['--' + FIELDS[field].lower().replace('.', '-').replace('_', '-')]), field) is True
    with patch.dict('os.environ', {'ASHA_' + FIELDS[field].replace('.', '_'): 'true'}):
        assert getattr(modes(), field) is True
    with patch.dict('os.environ', {'ASHA_' + FIELDS[field].replace('.', '_'): 'false'}):
        assert getattr(modes({'APP': {option: True}}), field) is False


@pytest.mark.parametrize('primary,secondary,expected', [
    (False, False, None), (True, False, 'primary_only'), (False, True, 'secondary_only'),
    (True, True, 'secondary_only')])
def test_role_precedence_is_decided_once(primary, secondary, expected):
    assert direct(primary_only=primary, secondary_only=secondary).mode_override == expected


@pytest.mark.parametrize('field', list(FIELDS))
@pytest.mark.parametrize('bad', [1, 0, 'true', None])
def test_direct_non_boolean_rejected(field, bad):
    with pytest.raises(ValueError, match=FIELDS[field].replace('.', r'\.')):
        direct(**{field: bad})


@pytest.mark.parametrize('field', list(FIELDS))
def test_failed_conversion_is_rejected_not_defaulted(field):
    option = FIELDS[field].split('.')[1]
    with pytest.raises(ValueError, match=FIELDS[field].replace('.', r'\.')):
        modes({'APP': {option: 'maybe'}})
    errors = ConfigValidator.validate(config({'APP': {option: 'maybe'}}), CONFIG_SCHEMA)
    assert sum(FIELDS[field] in e for e in errors) == 1, errors


@pytest.mark.parametrize('key', list(FIELDS.values()) + ['APP.EXIT_CODE_CONFIG_ERROR'])
def test_keys_are_explicit_session_restart(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'


# --- bootstrap wiring (executes the real bootstrap statements) -------------

def _bootstrap_statements():
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    uses = lambda n: any(isinstance(x, ast.Name) and x.id == 'session_modes' for x in ast.walk(n))
    # Bootstrap stage calls that receive the whole snapshot (APP.ENABLE_BLUETOOTH /
    # APP.MANUAL_PAIRING) are exercised end to end in test_enable_bluetooth_manual_pairing_settings.
    stage = lambda n: (isinstance(n, ast.Expr) and isinstance(n.value, ast.Call)
                       and ast.unparse(n.value.func).startswith('Bootstrap.'))
    # Setter calls and attribute assignments (bt_context.mode_override); the
    # snapshot's own creation and the BluetoothManager(...) call are checked separately.
    statements = [n for n in ast.walk(tree) if uses(n) and not stage(n) and (
        isinstance(n, ast.Expr) or (isinstance(n, ast.Assign)
                                    and all(isinstance(t, ast.Attribute) for t in n.targets)))]
    return sorted(statements, key=lambda n: n.lineno), tree


@pytest.mark.parametrize('field', list(FIELDS) + ['both_roles'])
def test_bootstrap_forwards_every_field_to_its_owner(field):
    data = {'APP': {'PRIMARY_ONLY': True, 'SECONDARY_ONLY': True}} if field == 'both_roles' else \
        {'APP': {FIELDS[field].split('.')[1]: True}}
    snapshot = modes(data)
    statements, _ = _bootstrap_statements()
    bt_context, reconnect = NS(mode_override='unset'), Mock()
    bluetooth = Mock()
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('reread')):
        exec(compile(ast.Module(body=statements, type_ignores=[]), 'bootstrap', 'exec'),
             {'session_modes': snapshot, 'bt_context': bt_context, 'reconnect': reconnect,
              'bluetooth': bluetooth})
    calls = {c[0]: c.args for c in bluetooth.method_calls}
    assert bt_context.mode_override == snapshot.mode_override
    assert reconnect.set_loudness.call_args.args == (snapshot.loudness,)
    assert calls['set_loudness'] == (snapshot.loudness,)
    assert calls['set_clean_state'] == (snapshot.clean_state,)
    assert calls['set_disable_advertisement'] == (snapshot.disable_advertisement,)
    assert calls['set_pair_mode'] == (snapshot.pair_mode,)
    assert calls['set_reset_on_failure'] == (snapshot.reset_on_failure,)
    assert calls['set_primary_only'] == (snapshot.mode_override == 'primary_only',)
    assert calls['set_secondary_only'] == (snapshot.mode_override == 'secondary_only',)


def test_bootstrap_resolves_modes_once_and_passes_snapshot_to_manager():
    source = (ROOT / 'app/wiring.py').read_text()
    assert source.count('SessionModeSettings.from_config(config)') == 1
    for key in FIELDS.values():
        assert f'"{key}"' not in source and f"'{key}'" not in source
    _, tree = _bootstrap_statements()
    call = next(n for n in ast.walk(tree) if isinstance(n, ast.Call)
                and getattr(n.func, 'id', None) == 'BluetoothManager')
    keywords = {k.arg: ast.unparse(k.value) for k in call.keywords}
    assert keywords['disconnect_on_exit'] == 'session_modes.disconnect_on_exit'
    assert keywords['session_modes'] == 'session_modes'


# --- consumers ---------------------------------------------------------------

def _manager(session_modes=None, data=None):
    cfg = config(data)
    settings = bootstrap_settings('bt_manager_settings', cfg)
    context = NS(logger=Mock(), runtime=Mock(), event_bus=Mock(), mode_override=None, config=cfg)
    with ExitStack() as stack:
        for name in ('GattManager', 'AshaMonitor', 'ConnectionMonitor'):
            stack.enter_context(patch.object(manager_module, name))
        stack.enter_context(patch.object(manager_module, 'ThreadPoolExecutor', side_effect=lambda **kw: Mock()))
        stack.enter_context(patch.object(scanner, 'ThreadPoolExecutor'))
        owner = manager_module.BluetoothManager(
            context, Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), settings, Mock(),
            scanner_settings=bootstrap_settings('scanner_settings', cfg),
            connector_settings=bootstrap_settings('connector_settings', cfg),
            session_modes=session_modes)
    return owner


@pytest.mark.parametrize('loud', [True, False])
def test_loudness_seed_comes_from_the_snapshot_not_config(loud):
    # The file says the opposite; the snapshot wins and nothing rereads APP.LOUDNESS.
    owner = _manager(direct(loudness=loud), data={'APP': {'LOUDNESS': not loud}})
    assert owner.connect_context.loudness is loud
    assert owner._session_modes.loudness is loud


def test_minimal_wiring_without_snapshot_keeps_the_characterized_seed():
    assert _manager(data={'APP': {'LOUDNESS': True}}).connect_context.loudness is True


@pytest.mark.parametrize('pair', [True, False])
def test_pair_mode_selects_pair_matrix(pair):
    _settings, owner = make({'INIT_COMMANDS': [], 'PAIR_INIT_COMMANDS': [['p']],
                             'NORMAL_AGENT_CMD': ['n'], 'PAIRABLE_ON_CMD': []})
    calls, _ = initialize(owner, pair=direct(pair_mode=pair).pair_mode)
    assert (['p'] in calls, ['n'] in calls) == (pair, not pair)


@pytest.mark.parametrize('disabled', [True, False])
def test_disable_advertisement_suppresses_registration(disabled):
    _settings, owner = make()
    owner.set_disable_advertisement(direct(disable_advertisement=disabled).disable_advertisement)
    try:
        with patch.object(manager_module, 'start_advertising', return_value=(1, 2, 3)) as start:
            owner.start_advertising()
            owner.resume_controller_discovery()
        assert start.call_count == (0 if disabled else 2)
    finally:
        # resume_controller_discovery() also starts the real scanner workers;
        # stop() wakes and joins them so none outlives this test.
        workers = (owner.scanner._scan_thread, owner.scanner._enumerate_thread)
        assert owner.scanner.stop() is True
    assert not any(t is not None and t.is_alive() for t in workers)


@pytest.mark.parametrize('enabled', [True, False])
def test_disconnect_on_exit_runs_exit_commands_only_when_enabled(enabled):
    _settings, owner = make({'AGENT_OFF_CMD': ['a', 'off'], 'POWER_OFF_CMD': ['p', 'off'],
                             'PAIRABLE_OFF_CMD': []})
    owner._disconnect_on_exit, owner._use_dbus = direct(disconnect_on_exit=enabled).disconnect_on_exit, False
    with patch.object(manager_module, 'cached_cmd') as run:
        owner.stop()
    assert [list(c.args[0]) for c in run.call_args_list] == ([['a', 'off'], ['p', 'off']] if enabled else [])


@pytest.mark.parametrize('clean', [True, False])
def test_clean_state_gates_the_streaming_one_shot(clean):
    monitor, logger = _make_monitor()
    monitor.set_clean_state(direct(clean_state=clean).clean_state)
    monitor._asha_is_running = Mock(return_value=True)
    monitor.fire_gatt_for_all_devices = Mock()
    monitor._handle_state_change_gatt({'type': 'state_change', 'new_state': 'STREAMING'})
    assert monitor.fire_gatt_for_all_devices.called is (not clean)
    assert bool(logger.find('clean-state')) is clean


@pytest.mark.parametrize('enabled,asha_started,restarts', [
    (True, False, 1), (False, False, 0), (True, True, 0)])
def test_reset_on_failure_requests_restart_after_failed_primary(enabled, asha_started, restarts):
    from asha_manager.bluetooth import connector as connector_mod
    from asha_manager.process import cached_cmd as real
    from test_connect_dedup_and_trace import NAME, MAC, _Logger, _ScriptedBackend
    from test_connect_failure_cooldown import _connector_with
    backend = _ScriptedBackend(connect_script=[''], info_script=['Connected: no'])
    conn, mgr, _logger, restore = _connector_with(backend, tracer=ConnectTracer(_Logger()))
    try:
        conn.runtime = Mock(asha_started=asha_started)
        conn.set_reset_on_failure(direct(reset_on_failure=enabled).reset_on_failure)
        assert conn.handle_device_found(MAC, NAME) is False
        assert conn.runtime.request_restart.call_count == restarts
    finally:
        mgr.stop(); conn.close(); restore(); connector_mod.cached_cmd = real


# --- configuration-error exit code -------------------------------------------

@pytest.mark.parametrize('value,expected', [(9, 9), (1, 1), (255, 255), (0, DEFAULT_EXIT),
                                            (256, DEFAULT_EXIT), ('x', DEFAULT_EXIT), (True, DEFAULT_EXIT)])
def test_exit_code_helper_domain(value, expected):
    cfg = Mock(); cfg.get.return_value = value if value != 'x' else None
    assert config_error_exit_code(cfg) == expected


def test_exit_code_helper_without_or_with_broken_resolver():
    assert config_error_exit_code() == DEFAULT_EXIT
    broken = Mock(); broken.get.side_effect = RuntimeError('boom')
    assert config_error_exit_code(broken) == DEFAULT_EXIT


def _create(tmp_path, text, argv=()):
    path = tmp_path / 'config.json'; path.write_text(text)
    args = build_cli_parser().parse_args(['--config', str(path), *argv])
    with patch.object(bootstrap, 'setup_logging') as logging, pytest.raises(SystemExit) as result:
        bootstrap.Bootstrap.create(args)
    logging.assert_not_called()
    return result.value.code


def test_validation_error_exits_with_file_configured_code(tmp_path, capsys):
    code = _create(tmp_path, json.dumps({'APP': {'EXIT_CODE_CONFIG_ERROR': 9}, 'PL': {'HISTORY_SIZE': -1}}))
    assert code == 9 and 'Config error:' in capsys.readouterr().err


def test_unreadable_file_uses_cli_or_env_code(tmp_path):
    assert _create(tmp_path, '{not json') == DEFAULT_EXIT
    assert _create(tmp_path, '{not json', ['--app-exit-code-config-error', '11']) == 11
    with patch.dict('os.environ', {'ASHA_APP_EXIT_CODE_CONFIG_ERROR': '12'}):
        assert _create(tmp_path, '{not json') == 12


@pytest.mark.parametrize('bad', [0, 256, 'x'])
def test_invalid_configured_code_is_reported_and_default_used(tmp_path, capsys, bad):
    assert _create(tmp_path, json.dumps({'APP': {'EXIT_CODE_CONFIG_ERROR': bad}})) == DEFAULT_EXIT
    assert 'APP.EXIT_CODE_CONFIG_ERROR' in capsys.readouterr().err


def test_bluetooth_startup_failure_uses_configured_code(tmp_path):
    from asha_manager.bluetooth.startup import BluetoothStartupError
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'APP': {'EXIT_CODE_CONFIG_ERROR': 21, 'PRIMARY_DEVICES': ['L']}}))
    args = build_cli_parser().parse_args(['--config', str(path), '--enable-bluetooth'])
    with patch('asha_manager.bluetooth.startup.prepare_bluetooth_os', side_effect=BluetoothStartupError('x')), \
         patch('asha_manager.bluetooth.startup.enable_bluetooth', side_effect=BluetoothStartupError('x')), \
         patch.object(bootstrap, 'setup_logging'), pytest.raises(SystemExit) as result:
        bootstrap.Bootstrap.create(args)
    assert result.value.code == 21


def test_bootstrap_has_no_hardcoded_config_error_exit():
    source = (ROOT / 'app/wiring.py').read_text()
    assert 'DEFAULTS["APP"]["EXIT_CODE_CONFIG_ERROR"]' not in source
    assert source.count('config_error_exit_code(') == 7

