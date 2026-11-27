"""Small construction-time keys, proven at their real consumers.

MANUAL_PAIR.INITIAL_DELAY / LOCK_POLL_INTERVAL, STARTUP.COMMAND_TIMEOUT,
GTK_APP.APPLICATION_ID and the SCAN.DBUS_POLL_INTERVAL compatibility fallback.
No real Bluetooth, D-Bus, GTK or subprocess is used.
"""
import json
import math
import threading
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import startup
from asha_manager.bluetooth.manual_pairing import ManualPairingWorkflow
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (
    DBUS_REPLY_TIMEOUT_MAX, GtkSettings, ManualPairingSettings, StartupSettings)
from asha_manager.app import wiring as bootstrap
from asha_manager.cli import build_cli_parser
from asha_manager.gui import gtk_manager
from test_configuration_rewiring import ROOT, bootstrap_settings, config

CONFIG_ERROR = DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
KEYS = ('MANUAL_PAIR.INITIAL_DELAY', 'MANUAL_PAIR.LOCK_POLL_INTERVAL', 'STARTUP.COMMAND_TIMEOUT',
        'GTK_APP.APPLICATION_ID', 'SCAN.DBUS_POLL_INTERVAL')


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def preflight(data):
    return ConfigValidator.validate(config(data), CONFIG_SCHEMA)


# --------------------------------------------------------------- MANUAL_PAIR

def test_manual_pair_defaults_are_unchanged_and_frozen():
    settings = ManualPairingSettings()
    assert (settings.initial_delay, settings.lock_poll_interval) == (3.54, 0.1)
    assert ManualPairingSettings.from_config(config()) == settings
    assert ManualPairingWorkflow.INITIAL_DELAY == 3.54
    with pytest.raises(FrozenInstanceError):
        settings.initial_delay = 1.0


def test_manual_pair_nondefault_values_reach_the_workflow_through_from_config():
    cfg = config({'MANUAL_PAIR': {'INITIAL_DELAY': 0, 'LOCK_POLL_INTERVAL': 0.37}})
    workflow = ManualPairingWorkflow(Mock(), Mock(), ManualPairingSettings.from_config(cfg))
    # The connector reads workflow.INITIAL_DELAY as the pre-Pair settle wait.
    assert workflow.INITIAL_DELAY == 0.0 and workflow.settings.lock_poll_interval == 0.37
    cfg._loader._file_data['MANUAL_PAIR']['LOCK_POLL_INTERVAL'] = 9.0
    assert workflow.settings.lock_poll_interval == 0.37  # captured, not reread


def test_manual_pair_lock_poll_interval_is_the_actual_acquire_timeout():
    proxy = Mock(); proxy.manual_pair_device.return_value = 'success'; proxy.is_connected.return_value = True
    workflow = ManualPairingWorkflow(proxy, Mock(), ManualPairingSettings(lock_poll_interval=0.37))
    lock = Mock(); lock.acquire.side_effect = [False, False, True]
    workflow.lock = lock
    assert workflow.run('AA', lambda: False)
    assert [c.kwargs for c in lock.acquire.call_args_list] == [{'timeout': 0.37}] * 3
    lock.release.assert_called_once_with()


def test_manual_pair_cancel_is_observed_between_lock_polls():
    proxy = Mock()
    workflow = ManualPairingWorkflow(proxy, Mock(), ManualPairingSettings(lock_poll_interval=0.01))
    workflow.lock.acquire()  # another request holds the workflow lock
    polls = []
    assert workflow.run('AA', lambda: polls.append(1) or len(polls) >= 3) is False
    assert len(polls) == 3
    proxy.manual_pair_device.assert_not_called()


def test_manual_pair_initial_delay_reaches_connector_pre_pair_wait():
    source = (ROOT / 'bluetooth/connector.py').read_text()
    assert 'pre_delay = workflow.INITIAL_DELAY if workflow is not None' in source
    text = (ROOT / 'app/wiring.py').read_text()
    assert ('ManualPairingWorkflow(backend._proxy, logger, ManualPairingSettings.from_config(config))'
            in text)


@pytest.mark.parametrize('field,value', [
    ('initial_delay', -0.01), ('initial_delay', math.nan), ('initial_delay', math.inf),
    ('initial_delay', threading.TIMEOUT_MAX * 2), ('initial_delay', True), ('initial_delay', None),
    ('initial_delay', '1'),
    ('lock_poll_interval', 0), ('lock_poll_interval', -1), ('lock_poll_interval', math.nan),
    ('lock_poll_interval', threading.TIMEOUT_MAX * 2), ('lock_poll_interval', False),
    ('lock_poll_interval', None),
])
def test_manual_pair_direct_profile_rejects_unusable_timing(field, value):
    with pytest.raises(ValueError, match='MANUAL_PAIR.' + field.upper()):
        ManualPairingSettings(**{field: value})


def test_manual_pair_boundaries_are_accepted():
    ManualPairingSettings(initial_delay=0, lock_poll_interval=threading.TIMEOUT_MAX)
    assert ManualPairingSettings(initial_delay=1).initial_delay == 1.0
    assert type(ManualPairingSettings(initial_delay=1).initial_delay) is float


@pytest.mark.parametrize('key,value', [
    ('INITIAL_DELAY', -1), ('INITIAL_DELAY', 'soon'), ('INITIAL_DELAY', 'inf'),
    ('INITIAL_DELAY', 1e300), ('LOCK_POLL_INTERVAL', 0), ('LOCK_POLL_INTERVAL', 'nan'),
    ('LOCK_POLL_INTERVAL', 1e300),
])
def test_manual_pair_bad_values_fail_preflight(key, value):
    errors = preflight({'MANUAL_PAIR': {key: value}})
    assert any(f'MANUAL_PAIR.{key}' in e for e in errors), errors


def test_manual_pair_failed_conversion_is_rejected_not_defaulted():
    # Bypass the schema: the profile itself must not substitute 3.54.
    cfg = config({'MANUAL_PAIR': {'INITIAL_DELAY': 'soon'}})
    with pytest.raises(ValueError, match='MANUAL_PAIR.INITIAL_DELAY'):
        ManualPairingSettings.from_config(cfg)


def test_manual_pair_profile_error_is_not_duplicated_after_schema_error():
    errors = preflight({'MANUAL_PAIR': {'LOCK_POLL_INTERVAL': 0}})
    assert sum('MANUAL_PAIR.LOCK_POLL_INTERVAL' in e for e in errors) == 1


# ------------------------------------------------------------------- STARTUP

def test_startup_defaults_are_unchanged():
    settings = StartupSettings.from_config(config())
    assert settings == StartupSettings()
    assert (settings.command_timeout, settings.property_call_timeout) == (30.0, 2.0)


@pytest.mark.parametrize('euid,prefix', [(0, []), (1000, ['sudo', '--'])])
def test_command_timeout_reaches_probe_and_privileged_setup(euid, prefix):
    settings = StartupSettings.from_config(config({'STARTUP': {'COMMAND_TIMEOUT': 4.25}}))
    denied = SimpleNamespace(returncode=1, stdout='', stderr='Permission denied')
    with patch.object(startup.subprocess, 'run', side_effect=[denied, None]) as run, \
            patch.object(startup.os, 'geteuid', return_value=euid):
        if euid == 0:
            with pytest.raises(startup.BluetoothStartupError, match='no automatic elevation'):
                startup._setup_if_authorized(['rfkill', 'unblock', 'bluetooth'], Mock(), settings=settings)
            calls = run.call_args_list[:1]
        else:
            startup._setup_if_authorized(['rfkill', 'unblock', 'bluetooth'], Mock(), settings=settings)
            calls = run.call_args_list
            assert calls[1].args[0] == prefix + ['rfkill', 'unblock', 'bluetooth']
    assert all(c.kwargs['timeout'] == 4.25 for c in calls)


def test_command_timeout_reaches_every_os_step_of_prepare_bluetooth_os():
    settings = StartupSettings(command_timeout=0.75)
    active = SimpleNamespace(returncode=0, stdout='active\n', stderr='')
    with patch.object(startup.subprocess, 'run', return_value=active) as run, \
            patch.object(startup, 'rfkill_state', return_value=[
                {'name': 'hci0', 'soft': True, 'hard': False}]):
        startup.prepare_bluetooth_os(Mock(), settings=settings)
    assert run.call_count >= 2
    assert {c.kwargs['timeout'] for c in run.call_args_list} == {0.75}


def run_enable_bluetooth(tmp_path, data):
    path = tmp_path / 'config.json'; path.write_text(json.dumps(data))
    args = build_cli_parser().parse_args(['--config', str(path), '--enable-bluetooth'])

    class Reached(Exception):
        pass
    with ExitStack() as stack:
        prepare = stack.enter_context(patch('asha_manager.bluetooth.startup.prepare_bluetooth_os',
                                            side_effect=Reached))
        stack.enter_context(patch('asha_manager.bluetooth.startup.enable_bluetooth', side_effect=Reached))
        stack.enter_context(patch.object(bootstrap, 'setup_logging'))
        pool = stack.enter_context(patch.object(bootstrap, 'BluetoothctlPool'))
        with pytest.raises((Reached, SystemExit)) as outcome:
            bootstrap.Bootstrap.create(args)
        pool.assert_not_called()
    return outcome, prepare


def test_bootstrap_agent_path_hands_configured_command_timeout_to_os_preflight(tmp_path):
    outcome, prepare = run_enable_bluetooth(tmp_path, {
        'STARTUP': {'COMMAND_TIMEOUT': 6.5}, 'DBUS': {'AGENT': True}, 'BT': {'USE_DBUS': True},
        'GTK': {'ENABLED': False}, 'APP': {'PRIMARY_DEVICES': ['Left']}})
    assert outcome.type is not SystemExit, outcome.value
    assert prepare.call_args.kwargs['settings'].command_timeout == 6.5


def test_non_agent_enable_path_resolves_command_timeout_from_config():
    cfg = config({'STARTUP': {'COMMAND_TIMEOUT': 3.25}})

    class Reached(Exception):
        pass
    with patch.object(startup, 'prepare_bluetooth_os', side_effect=Reached) as prepare, \
            patch.dict('sys.modules', {'dbus': Mock()}):
        with pytest.raises(Reached):
            startup.enable_bluetooth(cfg, report=Mock())
    assert prepare.call_args.kwargs['settings'].command_timeout == 3.25


@pytest.mark.parametrize('value', [0, -1, 'slow', 'nan', 1e300])
def test_bootstrap_rejects_bad_command_timeout_before_any_startup_action(tmp_path, value):
    outcome, prepare = run_enable_bluetooth(tmp_path, {'STARTUP': {'COMMAND_TIMEOUT': value}})
    assert outcome.type is SystemExit and outcome.value.code == CONFIG_ERROR
    prepare.assert_not_called()


@pytest.mark.parametrize('field,value', [
    ('command_timeout', 0), ('command_timeout', -1), ('command_timeout', math.inf),
    ('command_timeout', math.nan), ('command_timeout', threading.TIMEOUT_MAX * 2),
    ('command_timeout', True), ('command_timeout', None),
    ('property_call_timeout', 0), ('property_call_timeout', DBUS_REPLY_TIMEOUT_MAX * 2),
    ('property_call_timeout', None),
])
def test_startup_direct_profile_rejects_unusable_budgets(field, value):
    with pytest.raises(ValueError, match='STARTUP.' + field.upper()):
        StartupSettings(**{field: value})


def test_startup_failed_conversion_is_a_preflight_error_and_dbus_fields_keep_resolution():
    assert any('STARTUP.COMMAND_TIMEOUT' in e for e in preflight({'STARTUP': {'COMMAND_TIMEOUT': 'slow'}}))
    with pytest.raises(ValueError, match='STARTUP.COMMAND_TIMEOUT'):
        StartupSettings.from_config(config({'STARTUP': {'COMMAND_TIMEOUT': -1}}))
    settings = StartupSettings.from_config(config({'DBUS': {'STARTUP_TIMEOUT': 7.0}}))
    assert settings.startup_timeout == 7.0 and settings.command_timeout == 30.0


def test_startup_profile_error_does_not_mask_or_mislabel_dbus_budget_check():
    errors = preflight({'STARTUP': {'COMMAND_TIMEOUT': 1e300}})
    assert sum('STARTUP.COMMAND_TIMEOUT' in e for e in errors) == 1
    assert not any(e.startswith('Native D-Bus operation budgets: STARTUP') for e in errors)


# ------------------------------------------------------------------- GTK_APP

@pytest.mark.parametrize('value', ['com.asha.manager', 'org.example.App', 'io.github.a-b.c_d',
                                   '_private.app', 'a.b', 'com.' + 'x' * 251])
def test_valid_application_ids_are_accepted(value):
    assert GtkSettings.from_config(config({'GTK_APP': {'APPLICATION_ID': value}})).application_id == value


@pytest.mark.parametrize('value', ['', 'manager', 'com..asha', '.com.asha', 'com.asha.',
                                   '1com.asha', 'com.1asha', 'com.asha manager', 'com.äsha.x',
                                   'com.asha\0x', 'com.' + 'x' * 252, ':1.42', 'com/asha.x'])
def test_invalid_application_ids_fail_preflight_and_direct_profile(value):
    errors = preflight({'GTK_APP': {'APPLICATION_ID': value}})
    assert any('GTK_APP.APPLICATION_ID' in e for e in errors), errors
    with pytest.raises(ValueError, match='GTK_APP.APPLICATION_ID'):
        GtkSettings.from_config(config({'GTK_APP': {'APPLICATION_ID': value}}))


def test_non_string_application_id_is_rejected_not_defaulted():
    with pytest.raises(ValueError, match='GTK_APP.APPLICATION_ID'):
        GtkSettings.capture(SimpleNamespace(**{**{f: getattr(GtkSettings.from_config(config()), f)
                                                 for f in GtkSettings.__dataclass_fields__},
                                              'application_id': None}))


def test_configured_application_id_reaches_gtk_application_and_is_captured():
    cfg = config({'GTK_APP': {'APPLICATION_ID': 'org.example.HearingAids'}})
    devices = Mock(); devices.list_connected.return_value = []
    gtk = Mock()
    with patch.object(gtk_manager, 'Gtk', gtk, create=True), \
            patch.object(gtk_manager, 'GLib', Mock(), create=True):
        from asha_manager.core.state import RuntimeState
        from asha_manager.core.event_bus import EventBus
        ui = gtk_manager.GtkUIManager(cfg, Mock(), RuntimeState(), devices, EventBus(), Mock(),
                                      settings=GtkSettings.from_config(cfg))
        cfg._loader._file_data['GTK_APP']['APPLICATION_ID'] = 'org.example.Mutated'
        ui._gtk_main()
    gtk.Application.assert_called_once_with(application_id='org.example.HearingAids')


# ---------------------------------------------------------------------- SCAN

def test_dbus_poll_interval_is_inactive_in_production_because_poll_interval_cannot_be_zero():
    # The fallback only applies to direct ScannerSettings(poll_interval=None/0);
    # the registered SCAN.POLL_INTERVAL (minimum 0.1) always reaches production.
    assert any('SCAN.POLL_INTERVAL' in e for e in preflight({'SCAN': {'POLL_INTERVAL': 0}}))
    settings = bootstrap_settings('scanner_settings', config({'SCAN': {'DBUS_POLL_INTERVAL': 0.19}}))
    assert settings.poll_interval == DEFAULTS['SCAN']['POLL_INTERVAL'] != 0.19


@pytest.mark.parametrize('value', [0, -1, 'nan', 1e300])
def test_dbus_poll_interval_is_still_validated(value):
    assert any('SCAN.DBUS_POLL_INTERVAL' in e for e in preflight({'SCAN': {'DBUS_POLL_INTERVAL': value}}))


# -------------------------------------------------------- classification/docs

@pytest.mark.parametrize('key', KEYS)
def test_keys_are_session_restart(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert handler.classify(key) == 'session_restart' and handler.handle_change(key, 'a', 'b') is False


def test_bounds_match_direct_profiles():
    assert CONFIG_SCHEMA['STARTUP.COMMAND_TIMEOUT']['max'] == threading.TIMEOUT_MAX
    assert CONFIG_SCHEMA['STARTUP.PROPERTY_CALL_TIMEOUT']['max'] == DBUS_REPLY_TIMEOUT_MAX
    assert CONFIG_SCHEMA['MANUAL_PAIR.INITIAL_DELAY']['max'] == threading.TIMEOUT_MAX
    assert CONFIG_SCHEMA['MANUAL_PAIR.LOCK_POLL_INTERVAL']['max'] == threading.TIMEOUT_MAX


def test_valid_startup_profile_still_feeds_the_dbus_startup_budget_check():
    errors = preflight({'DBUS': {'STARTUP_TIMEOUT': 20.0, 'STARTUP_PROXY_MARGIN': threading.TIMEOUT_MAX - 1}})
    assert any('DBUS.STARTUP_TIMEOUT + DBUS.STARTUP_PROXY_MARGIN' in e for e in errors), errors


@pytest.mark.parametrize('section,key,value,label', [
    ('STARTUP', 'COMMAND_TIMEOUT', 1e300, 'Bluetooth startup budgets: STARTUP.COMMAND_TIMEOUT'),
    ('MANUAL_PAIR', 'INITIAL_DELAY', 1e300, 'Manual pairing timing: MANUAL_PAIR.INITIAL_DELAY'),
])
def test_profile_preflight_reports_what_a_looser_schema_would_miss(section, key, value, label):
    # Direct-profile checks are the backstop if schema bounds ever drift.
    schema = dict(CONFIG_SCHEMA)
    schema[f'{section}.{key}'] = {k: v for k, v in schema[f'{section}.{key}'].items() if k != 'max'}
    errors = ConfigValidator.validate(config({section: {key: value}}), schema)
    assert any(e.startswith(label) for e in errors), errors


@pytest.mark.parametrize('value', [['com.asha.manager'], {'id': 'com.asha.manager'}, 5, True])
def test_non_text_application_id_from_config_is_rejected(value):
    # The resolver's str hint passes non-text JSON through unchanged.
    with pytest.raises(ValueError, match='GTK_APP.APPLICATION_ID'):
        GtkSettings.from_config(config({'GTK_APP': {'APPLICATION_ID': value}}))
    assert any('GTK_APP.APPLICATION_ID' in e for e in preflight({'GTK_APP': {'APPLICATION_ID': value}}))

