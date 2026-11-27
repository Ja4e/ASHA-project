"""The previously "left fixed" literals made configurable.

Manual-GATT readiness/status text (readiness now travels as a flag, not a text
prefix), the native backend's D-Bus error classification and the agent's cancel
error, the GNOME rfkill names, the --enable-bluetooth helper locale/permission
markers/service-state vocabulary, the stale-lock command-line guard, the JSON
config and lock-state codecs, the raw DEBUG mirror decode handler, and the
GTK-side trigger texts.

Every key follows the same contract as the other registered settings: registry
default equal to the old literal, auto-derived CLI/ENV names, ENV > CLI > JSON
precedence into its construction profile, SessionConfig overlay, a single
preflight error for invalid values, session-restart classification and a real
consumer. No bus, radio, sudo or privileged command runs. The sudo prefix stays
fixed on purpose.
"""
import ast
import codecs
import json
import os
import sys
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import (
    AgentRegistrationSettings, AshaParserSettings, ControllerSettings, DBusErrorPolicySettings,
    GtkSettings, LatencyPersistenceSettings, LockStateSettings, ManualGattTextSettings,
    StaleLockOwnerSettings, StartupSettings, configuration_options,
)
from asha_manager.bluetooth import startup
from test_configuration_rewiring import ROOT, config
from test_helper_tool_agent_and_codec_settings import isolated_agent_module, isolated_native_backend

MAC = '0A:0B:0C:0D:0E:10'

# The literal each key replaced (the earlier "left fixed" list and the
# final sweep), per key.
HISTORIC = {
    'GTK.GATT_READY_TEXT': 'Ready: manual GATT can be triggered',
    'GTK.GATT_BUSY_TEXT': 'Not ready: Bluetooth startup/restart/shutdown in progress',
    'GTK.GATT_SETTINGS_ERROR_PREFIX': 'Not ready',
    'GTK.GATT_DISABLED_TEXT': 'Not ready: manual GATT is disabled',
    'GTK.GATT_NO_DEVICES_TEXT': 'Not ready: no connected devices',
    'GTK.GATT_UNAVAILABLE_TEXT': 'Not ready: manual GATT controller unavailable',
    'GTK.GATT_ENTRY_INVALID_TEXT': 'Not ready: enter one hex byte',
    'GTK.GATT_EMPTY_ENTRY_STATUS': 'Enter a hex volume value',
    'GTK.GATT_INVALID_ENTRY_STATUS': 'Enter one hex byte, e.g. 0xE0',
    'GTK.GATT_QUEUED_TEMPLATE': 'Queued: {volume}',
    'GTK.GATT_INVALID_VOLUME_STATUS': 'Volume must be one hex byte, e.g. 0xE0',
    'GTK.GATT_DISABLED_STATUS': 'GTK GATT is disabled',
    'GTK.GATT_NO_DEVICES_STATUS': 'No connected devices',
    'GTK.GATT_BUSY_STATUS': 'Bluetooth startup/restart/shutdown in progress',
    'GTK.GATT_SUPERSEDED_STATUS': 'Unsent GTK GATT writes canceled',
    'GTK.GATT_DISCONNECTED_STATUS': 'Device disconnected before GTK GATT write',
    'GTK.GATT_UNCONFIRMED_STOP_STATUS': 'Write not confirmed; remaining repetitions stopped',
    'GTK.GATT_COMPLETED_TEMPLATE': 'Completed: {volume} ({written} write(s))',
    'GTK.GATT_BOOKKEEPING_ERROR_PREFIX': 'Backend confirmed; bookkeeping error',
    'GTK.GATT_NOT_ATTEMPTED_PREFIX': 'Not attempted',
    'GTK.GATT_UNCONFIRMED_PREFIX': 'Write not confirmed',
    'DBUS.MANUAL_PAIR_RETRYABLE_ERRORS': ['org.bluez.Error.ConnectionAttemptFailed'],
    'DBUS.MANUAL_PAIR_ABORT_ERROR': 'org.bluez.Error.Failed',
    'DBUS.MANUAL_PAIR_ABORT_DETAIL': 'le-connection-abort-by-local',
    'DBUS.MANUAL_PAIR_REJECTED_ERRORS': [
        'org.bluez.Error.AuthenticationRejected', 'org.bluez.Error.AuthenticationCanceled',
        'org.bluez.Error.AuthenticationFailed', 'org.bluez.Error.AuthenticationTimeout',
        'org.bluez.Error.NotReady', 'org.bluez.Error.NotSupported',
        'org.bluez.Error.AlreadyExists', 'org.freedesktop.DBus.Error.UnknownObject'],
    'DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS': [
        'org.freedesktop.DBus.Error.NoReply', 'org.freedesktop.DBus.Error.Timeout', 'org.bluez.Error.InProgress'],
    'DBUS.MISSING_OBJECT_ERROR_MARKERS': ['UnknownObject'],
    'DBUS.STALE_OBJECT_ERROR_MARKERS': ['DoesNotExist'],
    'DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES': ['NotSupported'],
    'DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES': ['NoReply', 'Timeout', 'TimedOut'],
    'DBUS.PAIR_TIMEOUT_ERROR_MARKERS': ['NoReply'],
    'DBUS.AGENT_CANCEL_ERROR': 'org.bluez.Error.Canceled',
    'CONTROLLER.GNOME_RFKILL_SERVICE': 'org.gnome.SettingsDaemon.Rfkill',
    'CONTROLLER.GNOME_RFKILL_PATH': '/org/gnome/SettingsDaemon/Rfkill',
    'CONTROLLER.GNOME_RFKILL_IFACE': 'org.gnome.SettingsDaemon.Rfkill',
    'CONTROLLER.GNOME_AIRPLANE_PROPERTY': 'BluetoothAirplaneMode',
    'CONTROLLER.GNOME_PROPERTIES_IFACE': 'org.freedesktop.DBus.Properties',
    'STARTUP.HELPER_LOCALE': 'C',
    'STARTUP.PERMISSION_ERROR_MARKERS': [
        'permission denied', 'operation not permitted', 'access denied',
        'interactive authentication required', 'authentication is required',
        'not authorized', 'not permitted'],
    'STARTUP.SERVICE_ACTIVE_STATES': ['active'],
    'STARTUP.SERVICE_TRANSITION_STATES': ['activating', 'reloading'],
    'STARTUP.SERVICE_STARTABLE_STATES': ['inactive', 'failed'],
    'STARTUP.SERVICE_STARTABLE_EXIT_CODES': [0, 3],
    'LOCK.OWNER_CMDLINE_MARKERS': ['asha_manager'],
    'LOCK.OWNER_CMDLINE_SUFFIXES': ['__main__.py'],
    'LOCK.STATE_ENCODING': 'utf-8',
    'APP.CONFIG_ENCODING': 'utf-8',
    'PARSER.RAW_MIRROR_DECODE_ERRORS': 'replace',
}
KEYS = sorted(HISTORIC)
MANUAL_FIELDS = {v: k for k, v in ManualGattTextSettings.CONFIG_KEYS.items()}
ERROR_FIELDS = {v: k for k, v in DBusErrorPolicySettings.CONFIG_KEYS.items()}
CODEC_KEYS = ('LOCK.STATE_ENCODING', 'APP.CONFIG_ENCODING')


def profile_value(key, cfg):
    section, name = key.split('.')
    if key in MANUAL_FIELDS:
        return getattr(ManualGattTextSettings.from_config(cfg), MANUAL_FIELDS[key])
    if key in ERROR_FIELDS:
        return getattr(DBusErrorPolicySettings.from_config(cfg), ERROR_FIELDS[key])
    if key == 'DBUS.AGENT_CANCEL_ERROR':
        return AgentRegistrationSettings.from_config(cfg).agent_cancel_error
    if key.startswith('LOCK.OWNER_'):
        return getattr(StaleLockOwnerSettings.from_config(cfg), name.lower())
    if key == 'LOCK.STATE_ENCODING':
        return LockStateSettings.capture(NS(state_encoding=cfg.get(key, str, None))).state_encoding
    if key == 'APP.CONFIG_ENCODING':
        return LatencyPersistenceSettings.from_config(cfg).config_encoding
    if key == 'PARSER.RAW_MIRROR_DECODE_ERRORS':
        return AshaParserSettings.from_config(cfg).raw_mirror_decode_errors
    profile = {'GTK': GtkSettings, 'CONTROLLER': ControllerSettings, 'STARTUP': StartupSettings}[section]
    return getattr(profile.from_config(cfg), name.lower())


def sources(key):
    """(json, cli, env, overlay) values valid for *key*."""
    section, name = key.split('.')
    table = {
        'GTK.GATT_QUEUED_TEMPLATE': ('J {volume}', 'C {volume}', 'E {volume}', 'O {volume}'),
        'GTK.GATT_COMPLETED_TEMPLATE': ('J {volume}/{written}', 'C {written}', 'E', 'O {volume}'),
        'DBUS.MANUAL_PAIR_ABORT_ERROR': ('j.Error.F', 'c.Error.F', 'e.Error.F', 'o.Error.F'),
        'DBUS.AGENT_CANCEL_ERROR': ('j.Error.No', 'c.Error.No', 'e.Error.No', 'o.Error.No'),
        'CONTROLLER.GNOME_RFKILL_SERVICE': ('j.Rfkill', 'c.Rfkill', 'e.Rfkill', 'o.Rfkill'),
        'CONTROLLER.GNOME_RFKILL_IFACE': ('j.Rfkill', 'c.Rfkill', 'e.Rfkill', 'o.Rfkill'),
        'CONTROLLER.GNOME_PROPERTIES_IFACE': ('j.Props', 'c.Props', 'e.Props', 'o.Props'),
        'CONTROLLER.GNOME_RFKILL_PATH': ('/j/rf', '/c/rf', '/e/rf', '/o/rf'),
        'CONTROLLER.GNOME_AIRPLANE_PROPERTY': ('JMode', 'CMode', 'EMode', 'OMode'),
        'STARTUP.HELPER_LOCALE': ('POSIX', 'C.UTF-8', 'en_US.UTF-8', ''),
        'STARTUP.SERVICE_STARTABLE_EXIT_CODES': ([1], [2, 4], [5], []),
        'LOCK.STATE_ENCODING': ('ascii', 'latin-1', 'cp1252', 'utf-8'),
        'APP.CONFIG_ENCODING': ('latin-1', 'utf-16', 'ascii', 'cp1252'),
        'PARSER.RAW_MIRROR_DECODE_ERRORS': ('ignore', 'backslashreplace', 'surrogateescape', 'replace'),
    }
    if key in table:
        return table[key]
    if key in ('DBUS.MANUAL_PAIR_RETRYABLE_ERRORS', 'DBUS.MANUAL_PAIR_REJECTED_ERRORS',
               'DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS'):
        return ['j.Error.A', 'j.Error.B'], ['c.Error.A'], ['e.Error.A'], ['o.Error.A']
    if isinstance(HISTORIC[key], list):
        return ['json-x', 'json-y'], ['cli-x'], ['env-x', 'env-y'], ['overlay-x']
    return 'json text', 'cli text', 'env text', 'overlay text'


def held(key, value):
    if key in CODEC_KEYS:
        return codecs.lookup(value).name
    return tuple(value) if isinstance(value, list) else value


def flag(value):
    return json.dumps(value) if isinstance(value, list) else value


def option(key):
    return {o.key: o for o in configuration_options()}[key]


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


# ------------------------------------------------------------------ registry and precedence
def test_forty_eight_keys_were_added():
    assert len(KEYS) == 48


@pytest.mark.parametrize('key', KEYS)
def test_registry_default_is_the_old_literal_with_catalog_names(key):
    section, name = key.split('.')
    assert DEFAULTS[section][name] == HISTORIC[key]
    item = option(key)
    assert item.default == HISTORIC[key]
    assert item.cli_flag == '--' + key.lower().replace('.', '-').replace('_', '-')
    assert item.env_name == 'ASHA_' + key.replace('.', '_')
    assert CONFIG_SCHEMA[key]['type'] is (list if isinstance(HISTORIC[key], list) else str)
    assert profile_value(key, config()) == held(key, HISTORIC[key])


@pytest.mark.parametrize('key', KEYS)
def test_env_cli_json_precedence_and_session_overlay(key):
    section, name = key.split('.')
    json_value, cli_value, env_value, overlay_value = sources(key)
    item = option(key)
    cfg = config({section: {name: json_value}})
    assert profile_value(key, cfg) == held(key, json_value)
    cfg = config({section: {name: json_value}}, [f'{item.cli_flag}={flag(cli_value)}'])
    assert profile_value(key, cfg) == held(key, cli_value)
    with patch.dict('os.environ', {item.env_name: flag(env_value)}):
        assert profile_value(key, cfg) == held(key, env_value)
    overlay = SessionConfig(cfg)
    overlay.set(key, overlay_value)
    assert profile_value(key, overlay) == held(key, overlay_value)
    parsed = vars(build_cli_parser().parse_args([f'{item.cli_flag}={flag(cli_value)}']))
    assert parsed[item.cli_flag[2:].replace('-', '_')] is not None


@pytest.mark.parametrize('key', KEYS)
def test_every_key_is_an_explicit_session_restart_construction_key(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'


INVALID = [
    ({'GTK': {'GATT_READY_TEXT': 'a\0'}}, 'GTK.GATT_READY_TEXT'),
    ({'GTK': {'GATT_UNAVAILABLE_TEXT': 'x\0'}}, 'GTK.GATT_UNAVAILABLE_TEXT'),
    ({'GTK': {'GATT_COMPLETED_TEMPLATE': 'Done {count}'}}, 'GTK.GATT_COMPLETED_TEMPLATE'),
    ({'GTK': {'GATT_COMPLETED_TEMPLATE': 'Done {volume'}}, 'GTK.GATT_COMPLETED_TEMPLATE'),
    ({'GTK': {'GATT_COMPLETED_TEMPLATE': 'Done {}'}}, 'GTK.GATT_COMPLETED_TEMPLATE'),
    ({'GTK': {'GATT_COMPLETED_TEMPLATE': 'Done {written:q}'}}, 'GTK.GATT_COMPLETED_TEMPLATE'),
    ({'GTK': {'GATT_QUEUED_TEMPLATE': 'Queued {written}'}}, 'GTK.GATT_QUEUED_TEMPLATE'),
    ({'GTK': {'GATT_QUEUED_TEMPLATE': 'Queued {volume.upper}'}}, 'GTK.GATT_QUEUED_TEMPLATE'),
    ({'DBUS': {'MANUAL_PAIR_REJECTED_ERRORS': ['NotAName']}}, 'DBUS.MANUAL_PAIR_REJECTED_ERRORS'),
    ({'DBUS': {'MANUAL_PAIR_RETRYABLE_ERRORS': ['org.bluez.Error.NotReady']}}, 'DBUS.MANUAL_PAIR_RETRYABLE_ERRORS'),
    ({'DBUS': {'CONNECT_UNKNOWN_OUTCOME_ERRORS': ['org.bluez.Error.', 'x']}}, 'DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS'),
    ({'DBUS': {'MANUAL_PAIR_ABORT_ERROR': 'Failed'}}, 'DBUS.MANUAL_PAIR_ABORT_ERROR'),
    ({'DBUS': {'MANUAL_PAIR_ABORT_DETAIL': 'a\0'}}, 'DBUS.MANUAL_PAIR_ABORT_DETAIL'),
    ({'DBUS': {'MISSING_OBJECT_ERROR_MARKERS': ['']}}, 'DBUS.MISSING_OBJECT_ERROR_MARKERS'),
    ({'DBUS': {'GATT_READ_TIMEOUT_ERROR_SUFFIXES': ['a\0']}}, 'DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES'),
    ({'DBUS': {'AGENT_CANCEL_ERROR': 'Canceled'}}, 'DBUS.AGENT_CANCEL_ERROR'),
    ({'CONTROLLER': {'GNOME_RFKILL_SERVICE': ':1.5'}}, 'CONTROLLER.GNOME_RFKILL_SERVICE'),
    ({'CONTROLLER': {'GNOME_RFKILL_SERVICE': 'Rfkill'}}, 'CONTROLLER.GNOME_RFKILL_SERVICE'),
    ({'CONTROLLER': {'GNOME_RFKILL_PATH': 'org/gnome'}}, 'CONTROLLER.GNOME_RFKILL_PATH'),
    ({'CONTROLLER': {'GNOME_RFKILL_IFACE': 'Rfkill'}}, 'CONTROLLER.GNOME_RFKILL_IFACE'),
    ({'CONTROLLER': {'GNOME_AIRPLANE_PROPERTY': 'Airplane-Mode'}}, 'CONTROLLER.GNOME_AIRPLANE_PROPERTY'),
    ({'CONTROLLER': {'GNOME_PROPERTIES_IFACE': 'Properties'}}, 'CONTROLLER.GNOME_PROPERTIES_IFACE'),
    ({'STARTUP': {'HELPER_LOCALE': 'LC_ALL=C'}}, 'STARTUP.HELPER_LOCALE'),
    ({'STARTUP': {'PERMISSION_ERROR_MARKERS': ['']}}, 'STARTUP.PERMISSION_ERROR_MARKERS'),
    ({'STARTUP': {'SERVICE_ACTIVE_STATES': ['inactive']}}, 'STARTUP.SERVICE_ACTIVE_STATES'),
    ({'STARTUP': {'SERVICE_TRANSITION_STATES': [' starting ']}}, 'STARTUP.SERVICE_TRANSITION_STATES'),
    ({'STARTUP': {'SERVICE_STARTABLE_EXIT_CODES': [256]}}, 'STARTUP.SERVICE_STARTABLE_EXIT_CODES'),
    ({'STARTUP': {'SERVICE_STARTABLE_EXIT_CODES': ['3']}}, 'STARTUP.SERVICE_STARTABLE_EXIT_CODES'),
    ({'STARTUP': {'SERVICE_STARTABLE_EXIT_CODES': [True]}}, 'STARTUP.SERVICE_STARTABLE_EXIT_CODES'),
    ({'LOCK': {'OWNER_CMDLINE_MARKERS': ['']}}, 'LOCK.OWNER_CMDLINE_MARKERS'),
    ({'LOCK': {'OWNER_CMDLINE_SUFFIXES': ['a\0']}}, 'LOCK.OWNER_CMDLINE_SUFFIXES'),
    ({'LOCK': {'STATE_ENCODING': 'utf-16'}}, 'LOCK.STATE_ENCODING'),
    ({'LOCK': {'STATE_ENCODING': 'nope'}}, 'LOCK.STATE_ENCODING'),
    ({'APP': {'CONFIG_ENCODING': 'nope'}}, 'APP.CONFIG_ENCODING'),
    ({'APP': {'CONFIG_ENCODING': 'base64'}}, 'APP.CONFIG_ENCODING'),
    ({'PARSER': {'RAW_MIRROR_DECODE_ERRORS': 'strict'}}, 'PARSER.RAW_MIRROR_DECODE_ERRORS'),
]


@pytest.mark.parametrize('data,key', INVALID)
def test_invalid_values_are_single_preflight_errors(data, key):
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert len(errors) == 1 and key in errors[0], errors


@pytest.mark.parametrize('data', [
    {'DBUS': {'MANUAL_PAIR_RETRYABLE_ERRORS': [], 'MANUAL_PAIR_REJECTED_ERRORS': [],
              'CONNECT_UNKNOWN_OUTCOME_ERRORS': [], 'MISSING_OBJECT_ERROR_MARKERS': [],
              'STALE_OBJECT_ERROR_MARKERS': [], 'GATT_READ_UNSUPPORTED_ERROR_SUFFIXES': [],
              'GATT_READ_TIMEOUT_ERROR_SUFFIXES': [], 'PAIR_TIMEOUT_ERROR_MARKERS': [],
              'MANUAL_PAIR_ABORT_ERROR': '', 'MANUAL_PAIR_ABORT_DETAIL': ''}},
    {'STARTUP': {'HELPER_LOCALE': '', 'PERMISSION_ERROR_MARKERS': [], 'SERVICE_STARTABLE_STATES': [],
                 'SERVICE_STARTABLE_EXIT_CODES': [], 'SERVICE_ACTIVE_STATES': ['started']}},
    {'LOCK': {'OWNER_CMDLINE_MARKERS': [], 'OWNER_CMDLINE_SUFFIXES': [], 'STATE_ENCODING': 'latin-1'}},
    {'GTK': {'GATT_COMPLETED_TEMPLATE': 'Fertig', 'GATT_QUEUED_TEMPLATE': '{{wait}} {volume:>6}',
             'GATT_READY_TEXT': '', 'GATT_UNAVAILABLE_TEXT': 'Nicht verfügbar'}},
    {'APP': {'CONFIG_ENCODING': 'utf-16'}, 'PARSER': {'RAW_MIRROR_DECODE_ERRORS': 'surrogateescape'}},
])
def test_documented_edge_values_are_accepted(data):
    assert ConfigValidator.validate(config(data), CONFIG_SCHEMA) == []


def test_invalid_value_stops_bootstrap_before_bluetooth_startup(tmp_path, capsys):
    from test_no_device_startup import invoke
    code = invoke(tmp_path, {'DBUS': {'AGENT_CANCEL_ERROR': 'Canceled'}, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert 'DBUS.AGENT_CANCEL_ERROR' in capsys.readouterr().err


# ------------------------------------------------------------------ manual GATT text
CUSTOM_MANUAL = {key.split('.')[1]: f'custom-{n}' for n, key in enumerate(MANUAL_FIELDS)}
CUSTOM_MANUAL['GATT_COMPLETED_TEMPLATE'] = 'fertig {written}x {volume}'


def manual(gatt=None, texts=None):
    texts = CUSTOM_MANUAL if texts is None else texts
    from asha_manager.bluetooth.manual_gatt import ManualGattController
    from asha_manager.core.event_bus import EventBus
    cfg = config({'GTK': {'GATT': {'ALLOW': True, **(gatt or {})}, **texts}})
    backend = Mock()
    backend.write_manual_characteristic.return_value = True
    devices = Mock()
    devices.list_connected.return_value = [(MAC, 'test', 'primary')]
    bus = EventBus()
    states = []
    bus.subscribe('ManualGattResult', states.append)
    return ManualGattController(cfg, backend, devices, bus, Mock()), backend, devices, states


def test_readiness_uses_the_configured_texts_and_carries_the_decision_as_a_flag():
    ctl, _backend, devices, _states = manual()
    try:
        busy = ctl.readiness()
        assert busy == CUSTOM_MANUAL['GATT_BUSY_TEXT'] and busy.ready is False
        ctl.start()
        ready = ctl.readiness()
        assert ready == CUSTOM_MANUAL['GATT_READY_TEXT'] and ready.ready is True
        devices.list_connected.return_value = []
        none = ctl.readiness()
        assert none == CUSTOM_MANUAL['GATT_NO_DEVICES_TEXT'] and none.ready is False
    finally:
        ctl.shutdown()
    ctl, *_ = manual({'ALLOW': False})
    try:
        ctl.start()
        assert ctl.readiness() == CUSTOM_MANUAL['GATT_DISABLED_TEXT'] and not ctl.readiness().ready
    finally:
        ctl.shutdown()


def test_settings_error_readiness_uses_the_configured_prefix():
    ctl, *_ = manual()
    try:
        ctl.start()
        ctl._settings = Mock(side_effect=ValueError('broken'))
        assert ctl.readiness() == CUSTOM_MANUAL['GATT_SETTINGS_ERROR_PREFIX'] + ': broken'
    finally:
        ctl.shutdown()


def test_refused_requests_report_the_configured_statuses():
    ctl, backend, devices, states = manual()
    try:
        ctl.submit('0xE0', 1)
        assert states[-1].message == CUSTOM_MANUAL['GATT_BUSY_STATUS']
        ctl.start()
        ctl.submit('zz', 2)
        assert states[-1].message == CUSTOM_MANUAL['GATT_INVALID_VOLUME_STATUS']
        devices.list_connected.return_value = []
        ctl.submit('0xE0', 3)
        assert states[-1].message == CUSTOM_MANUAL['GATT_NO_DEVICES_STATUS']
        backend.write_manual_characteristic.assert_not_called()
    finally:
        ctl.shutdown()
    ctl, _backend, _devices, states = manual({'ALLOW': False})
    try:
        ctl.start()
        ctl.submit('0xE0', 4)
        assert states[-1].message == CUSTOM_MANUAL['GATT_DISABLED_STATUS']
    finally:
        ctl.shutdown()


def test_completed_and_failed_writes_report_the_configured_texts():
    ctl, backend, devices, states = manual()
    cancel = Mock()
    cancel.is_set.return_value = False
    try:
        ctl._run(devices.list_connected(), ctl._settings(), '0xE0', 1, cancel)
        assert states[-1].message == 'fertig 1x 0xE0'
        backend.write_manual_characteristic.return_value = False
        ctl._run(devices.list_connected(), ctl._settings(), '0xE0', 2, cancel)
        # Dual-device contract: the aggregate failure carries the completed
        # count and one per-device summary row (MAC identity + detail).
        assert states[-1].message == (CUSTOM_MANUAL['GATT_UNCONFIRMED_PREFIX'] + ': '
                                      + '0 write(s) completed; test: '
                                      + CUSTOM_MANUAL['GATT_UNCONFIRMED_STOP_STATUS'])
        backend.write_manual_characteristic.return_value = True
        devices.set_vol.side_effect = RuntimeError('ledger')
        ctl._run(devices.list_connected(), ctl._settings(), '0xE0', 3, cancel)
        assert states[-1].message == CUSTOM_MANUAL['GATT_BOOKKEEPING_ERROR_PREFIX'] + ': ledger'
        devices.list_connected.return_value = []
        ctl._run([(MAC, 'test', 'primary')], ctl._settings(), '0xE0', 4, cancel)
        # Nothing was ever attempted: the aggregate keeps the not-attempted
        # prefix and the per-device summary row.
        assert states[-1].message == (CUSTOM_MANUAL['GATT_NOT_ATTEMPTED_PREFIX'] + ': '
                                      + '0 write(s) completed; test: '
                                      + CUSTOM_MANUAL['GATT_DISCONNECTED_STATUS'] + ': ' + MAC)
        cancel.is_set.return_value = True
        ctl._run([(MAC, 'test', 'primary')], ctl._settings(), '0xE0', 5, cancel)
        assert states[-1].message == CUSTOM_MANUAL['GATT_SUPERSEDED_STATUS']
    finally:
        ctl.shutdown()


def test_default_texts_are_the_historic_ones():
    ctl, _backend, devices, states = manual(texts={})
    cancel = Mock()
    cancel.is_set.return_value = False
    try:
        ctl.start()
        assert ctl.readiness() == HISTORIC['GTK.GATT_READY_TEXT']
        ctl._run(devices.list_connected(), ctl._settings(), '0xE0', 1, cancel)
        assert states[-1].message == 'Completed: 0xE0 (1 write(s))'
    finally:
        ctl.shutdown()
    from asha_manager.bluetooth.manual_gatt import ManualGattController
    assert ManualGattController.__new__(ManualGattController)._texts == ManualGattTextSettings()


# ------------------------------------------------------------------ GTK side
GTK_TEXTS = {'GATT_UNAVAILABLE_TEXT': 'Kein Regler', 'GATT_ENTRY_INVALID_TEXT': 'Ein Byte eingeben',
             'GATT_EMPTY_ENTRY_STATUS': 'Wert fehlt', 'GATT_INVALID_ENTRY_STATUS': 'Kein Hex-Byte',
             'GATT_QUEUED_TEMPLATE': 'Eingereiht: {volume}'}


def gtk_bare(texts=GTK_TEXTS):
    from asha_manager.gui.gtk_manager import GtkUIManager
    ui = GtkUIManager.__new__(GtkUIManager)
    ui.settings = GtkSettings.from_config(config({'GTK': texts}))
    ui._gatt_volume_entry = Mock()
    ui._set_gatt_status = Mock()
    ui.event_bus = Mock()
    ui.logger = Mock()
    ui._gatt_request_seq = 0
    return ui


def test_readiness_flag_not_the_wording_decides_entry_validation():
    from asha_manager.bluetooth.manual_gatt import GattReadiness
    ui = gtk_bare()
    ui._gatt_volume_entry.get_text.return_value = 'zz'
    ui.gatt_readiness = lambda: GattReadiness('Bereit', ready=True)
    assert ui._gatt_ready_text() == 'Ein Byte eingeben'
    ui._gatt_volume_entry.get_text.return_value = '0xE0'
    assert ui._gatt_ready_text() == 'Bereit'
    # Text that merely looks ready is not ready any more.
    ui._gatt_volume_entry.get_text.return_value = 'zz'
    ui.gatt_readiness = lambda: 'Ready: manual GATT can be triggered'
    assert ui._gatt_ready_text() == 'Ready: manual GATT can be triggered'
    ui.gatt_readiness = None
    assert ui._gatt_ready_text() == 'Kein Regler'


def test_trigger_statuses_use_the_configured_texts():
    ui = gtk_bare()
    for entry, expected in (('', 'Wert fehlt'), ('zz', 'Kein Hex-Byte'), ('0xe0', 'Eingereiht: 0xe0')):
        ui._gatt_volume_entry.get_text.return_value = entry
        ui._on_trigger_gatt(None)
        assert ui._set_gatt_status.call_args.args[0] == expected
    assert ui.event_bus.publish.call_count == 1


def test_gtk_side_texts_fall_back_to_registry_defaults_without_init():
    from asha_manager.gui.gtk_manager import GtkUIManager
    bare = GtkUIManager.__new__(GtkUIManager)
    for key in GTK_TEXTS:
        assert bare._text(key.lower()) == HISTORIC['GTK.' + key]


# ------------------------------------------------------------------ D-Bus error policy
class Err(Exception):
    def __init__(self, name, message=''):
        super().__init__(message or name)
        self._name = name

    def get_dbus_name(self):
        return self._name


def test_default_policy_classifies_like_the_old_literals():
    policy = DBusErrorPolicySettings()
    assert policy.manual_pair_outcome('org.bluez.Error.Failed', 'le-connection-abort-by-local') == 'retryable'
    assert policy.manual_pair_outcome('org.bluez.Error.Failed', 'other') is None
    assert policy.manual_pair_outcome('org.bluez.Error.ConnectionAttemptFailed', '') == 'retryable'
    for name in HISTORIC['DBUS.MANUAL_PAIR_REJECTED_ERRORS']:
        assert policy.manual_pair_outcome(name, '') == 'rejected'
    assert policy.is_missing_object('x', 'UnknownObject: gone') and not policy.is_missing_object('x', 'y')
    assert policy.is_stale_object('org.bluez.Error.DoesNotExist', '') and not policy.is_stale_object('Failed', '')
    assert policy.is_pair_timeout('org.freedesktop.DBus.Error.NoReply', '')


def test_empty_policy_lists_never_match():
    empty = DBusErrorPolicySettings(**{name: () for name in DBusErrorPolicySettings.CONFIG_KEYS
                                       if name not in ('manual_pair_abort_error', 'manual_pair_abort_detail')},
                                    manual_pair_abort_error='', manual_pair_abort_detail='')
    assert empty.manual_pair_outcome('org.bluez.Error.Failed', 'le-connection-abort-by-local') is None
    assert not empty.is_missing_object('UnknownObject', 'UnknownObject')
    assert not empty.is_stale_object('DoesNotExist', 'DoesNotExist')
    assert not empty.is_pair_timeout('NoReply', 'NoReply')


@pytest.fixture
def native():
    with isolated_native_backend() as module:
        yield module


@pytest.fixture
def agent_module():
    with isolated_agent_module() as module:
        yield module


def interface(native, data):
    iface = native.BluezDBusInterface(config({'DBUS': {'AGENT': True, **data}}), Mock())
    iface.bus = Mock()
    iface._begin_call = Mock()
    iface._adapter_is_ready = lambda: True
    iface.resolve_device_path = lambda mac: '/dev0'
    return iface


def test_configured_manual_pair_lists_reach_the_pair_failure_handler(native):
    iface = interface(native, {'MANUAL_PAIR_RETRYABLE_ERRORS': ['test.Error.Busy'],
                               'MANUAL_PAIR_REJECTED_ERRORS': ['test.Error.Denied'],
                               'MANUAL_PAIR_ABORT_ERROR': 'test.Error.Link', 'MANUAL_PAIR_ABORT_DETAIL': 'dropped'})
    iface._forget_device_path = Mock()
    iface._trace_iface = lambda obj, name: NS(GetAll=lambda i, timeout: {'Paired': True})
    iface.begin_manual_pair_device(MAC, Mock())
    failed = iface._begin_call.call_args.kwargs['failure']
    assert failed(Err('test.Error.Busy')) == ('retryable', None)
    assert failed(Err('test.Error.Link', 'link dropped')) == ('retryable', None)
    assert failed(Err('test.Error.Denied')) == ('rejected', None)
    for historic in ('org.bluez.Error.ConnectionAttemptFailed', 'org.bluez.Error.AuthenticationFailed'):
        outcome, error = failed(Err(historic))
        assert outcome is None and isinstance(error, TimeoutError)


def test_configured_unknown_outcome_errors_reach_the_connect_failure_handler(native):
    iface = interface(native, {'CONNECT_UNKNOWN_OUTCOME_ERRORS': ['test.Error.Later']})
    iface.begin_connect_device(MAC, Mock())
    failed = iface._begin_call.call_args.kwargs['failure']
    outcome, error = failed(Err('test.Error.Later'))
    assert outcome is None and isinstance(error, TimeoutError)
    assert failed(Err('org.freedesktop.DBus.Error.NoReply')) == (False, None)


def test_configured_gatt_read_suffixes_reach_the_read_failure_handler(native):
    iface = interface(native, {'GATT_READ_UNSUPPORTED_ERROR_SUFFIXES': ['Nope'],
                               'GATT_READ_TIMEOUT_ERROR_SUFFIXES': ['Slow']})
    iface.resolve_characteristic_path = lambda mac, uuid: '/dev0/char1'
    iface.begin_gatt_read(MAC, '00002a00-0000-1000-8000-00805f9b34fb', 1.0, Mock())
    failure = iface._begin_call.call_args.kwargs['failure']
    assert isinstance(failure(Err('x.Nope'))[1], NotImplementedError)
    assert isinstance(failure(Err('x.Slow'))[1], TimeoutError)
    plain = Err('org.bluez.Error.NotSupported')
    assert failure(plain) == (None, plain)


def test_configured_markers_drive_missing_and_stale_object_detection(native):
    iface = interface(native, {'MISSING_OBJECT_ERROR_MARKERS': ['Vanished'], 'STALE_OBJECT_ERROR_MARKERS': ['Old']})
    assert iface._error_is_missing_object(Err('x.Vanished'))
    assert not iface._error_is_missing_object(Err('org.freedesktop.DBus.Error.UnknownObject'))
    assert iface._gatt_error_is_stale(Err('x.Old')) and iface._gatt_error_is_stale(Err('x', 'Vanished'))
    assert not iface._gatt_error_is_stale(Err('org.bluez.Error.DoesNotExist'))
    assert iface._error_policy.is_pair_timeout('org.freedesktop.DBus.Error.NoReply', '')


def test_new_instances_fall_back_to_the_registry_error_policy(native):
    bare = native.BluezDBusInterface.__new__(native.BluezDBusInterface)
    assert bare._error_policy == DBusErrorPolicySettings()
    assert bare._error_is_missing_object(Err('org.freedesktop.DBus.Error.UnknownObject'))


def test_agent_cancel_replies_use_the_configured_error_name(agent_module):
    default = agent_module.LifecycleAgent('bus', '/a', Mock(), Mock())
    with pytest.raises(agent_module.PolicyUnavailable) as caught:
        default.RequestPinCode('/dev')
    assert caught.value._dbus_error_name == 'org.bluez.Error.Canceled'
    custom = agent_module.LifecycleAgent('bus', '/a', Mock(), Mock(), cancel_error='test.Error.Denied')
    with pytest.raises(agent_module.PolicyUnavailable) as caught:
        custom.AuthorizeService('/dev', 'uuid')
    assert caught.value._dbus_error_name == 'test.Error.Denied'
    assert agent_module.PolicyUnavailable._dbus_error_name == 'org.bluez.Error.Canceled'


def test_backend_passes_a_configured_cancel_error_to_the_agent(native):
    from test_helper_tool_agent_and_codec_settings import registering
    created = []

    class Agent:
        INTERFACE = 'org.bluez.Agent1'

        def __init__(self, bus, path, logger, released, **kwargs):
            created.append(kwargs)
    for data, expected in (({}, {}), ({'AGENT_CANCEL_ERROR': 'test.Error.Denied'},
                                      {'cancel_error': 'test.Error.Denied'})):
        iface = registering(native, data)
        iface._lifecycle_agent = None
        with patch.dict(sys.modules, {'asha_manager.bluetooth.agent': NS(LifecycleAgent=Agent)}):
            iface.begin_register_lifecycle_agent(Mock())
        assert created[-1] == expected


# ------------------------------------------------------------------ GNOME rfkill names
GNOME = {'GNOME_RFKILL_SERVICE': 'test.Desktop.Radio', 'GNOME_RFKILL_PATH': '/test/Radio',
         'GNOME_RFKILL_IFACE': 'test.Desktop.Radio1', 'GNOME_AIRPLANE_PROPERTY': 'FlightMode',
         'GNOME_PROPERTIES_IFACE': 'test.Props'}


def test_configured_gnome_names_reach_the_mutation_argv():
    from asha_manager.bluetooth.controller import GnomeControllerTransport
    settings = ControllerSettings.from_config(config({'CONTROLLER': GNOME}))
    transport = GnomeControllerTransport(config(), settings, Mock())
    transport._observe = Mock()
    transport._run = Mock()
    transport._set_blocked(Mock(), True)
    argv = transport._run.call_args.args[0]
    assert argv[-9:] == ['--dest', 'test.Desktop.Radio', '--object-path', '/test/Radio', '--method',
                         'test.Props.Set', 'test.Desktop.Radio1', 'FlightMode', '<true>']


def test_configured_gnome_names_reach_the_availability_probe():
    from asha_manager.bluetooth import controller
    settings = ControllerSettings.from_config(config({'CONTROLLER': {**GNOME, 'OFF_ON_EXIT': True}}))
    probes = []

    def fake_json(self, scope, argv, signature, deadline, call=False):
        probes.append(argv)
        return True
    with patch.object(controller.GnomeControllerTransport, '_json', fake_json):
        chosen = controller.select_controller_transport(config(), settings, Mock())
    assert isinstance(chosen, controller.GnomeControllerTransport)
    assert probes[0][-1] == 'test.Desktop.Radio'
    assert probes[1][-4:] == ['test.Desktop.Radio', '/test/Radio', 'test.Desktop.Radio1', 'FlightMode']


def test_default_gnome_names_are_the_historic_ones():
    from asha_manager.bluetooth.controller import GnomeControllerTransport
    transport = GnomeControllerTransport(config(), ControllerSettings(), Mock())
    assert (transport.SERVICE, transport.PATH, transport.GNOME_IFACE, transport.AIRPLANE_PROPERTY,
            transport.PROPERTIES) == tuple(HISTORIC['CONTROLLER.GNOME_' + k] for k in
                                           ('RFKILL_SERVICE', 'RFKILL_PATH', 'RFKILL_IFACE',
                                            'AIRPLANE_PROPERTY', 'PROPERTIES_IFACE'))


# ------------------------------------------------------------------ startup helpers
def result(code=0, out='', err=''):
    return NS(returncode=code, stdout=out, stderr=err)


def test_helper_locale_is_configurable_and_empty_inherits():
    for locale, expected in (('C.UTF-8', 'C.UTF-8'), ('', 'inherited')):
        settings = StartupSettings(helper_locale=locale)
        with patch.dict('os.environ', {'LC_ALL': 'inherited'}), \
                patch.object(startup.subprocess, 'run', return_value=result(0, 'active')) as run:
            startup.ensure_bluetooth_service(Mock(), settings=settings)
        assert run.call_args.kwargs['env']['LC_ALL'] == expected


def test_configured_service_state_vocabulary_is_used():
    settings = StartupSettings(service_status_cmd=('rc-service', 'bluetooth', 'status'),
                               service_start_cmd=('rc-service', 'bluetooth', 'start'),
                               service_active_states=('started',), service_transition_states=('starting',),
                               service_startable_states=('stopped',), service_startable_exit_codes=(3,))
    for stdout, code, runs in (('started', 0, 1), ('starting', 0, 1), ('stopped', 3, 2)):
        with patch.object(startup.subprocess, 'run', side_effect=[result(code, stdout), result(0)]) as run:
            startup.ensure_bluetooth_service(Mock(), settings=settings)
        assert run.call_count == runs, stdout
    for stdout, code in (('active', 0), ('stopped', 0), ('inactive', 3)):
        with patch.object(startup.subprocess, 'run', return_value=result(code, stdout)), \
                pytest.raises(startup.BluetoothStartupError, match='refusing blind elevated start'):
            startup.ensure_bluetooth_service(Mock(), settings=settings)


def test_configured_permission_markers_decide_the_sudo_rerun():
    settings = StartupSettings(service_start_cmd=('svc', 'up'), permission_error_markers=('Zugriff Verweigert',))
    calls = [result(3, 'inactive'), result(1, err='FEHLER: zugriff verweigert'), result(0)]
    with patch.object(startup.subprocess, 'run', side_effect=calls) as run, \
            patch.object(startup.os, 'geteuid', return_value=1000):
        startup.ensure_bluetooth_service(Mock(), settings=settings)
    assert run.call_args_list[-1].args[0] == ['sudo', '--', 'svc', 'up']
    for markers in (('zugriff verweigert',), ()):
        settings = StartupSettings(service_start_cmd=('svc', 'up'), permission_error_markers=markers)
        calls = [result(3, 'inactive'), result(1, err='Permission denied')]
        with patch.object(startup.subprocess, 'run', side_effect=calls) as run, \
                patch.object(startup.os, 'geteuid', return_value=1000), \
                pytest.raises(startup.BluetoothStartupError, match='no automatic elevation'):
            startup.ensure_bluetooth_service(Mock(), settings=settings)
        assert all(c.args[0][0] != 'sudo' for c in run.call_args_list)


# ------------------------------------------------------------------ stale lock owner guard
def test_owner_cmdline_guard_uses_the_configured_markers_and_suffixes():
    default = StaleLockOwnerSettings()
    assert default.owner_cmdline_matches(['python3', '-m', 'asha_manager'])
    assert default.owner_cmdline_matches(['python3', '/opt/x/__main__.py'])
    assert not default.owner_cmdline_matches(['python3', 'other.py'])
    custom = StaleLockOwnerSettings(owner_cmdline_markers=('hearing-app',), owner_cmdline_suffixes=('run.py',))
    assert custom.owner_cmdline_matches(['python3', '/srv/run.py'])
    assert custom.owner_cmdline_matches(['/usr/bin/hearing-app'])
    assert not custom.owner_cmdline_matches(['python3', '-m', 'asha_manager'])
    never = StaleLockOwnerSettings(owner_cmdline_markers=(), owner_cmdline_suffixes=())
    assert not never.owner_cmdline_matches(['python3', '-m', 'asha_manager', '__main__.py'])


def test_lock_settings_carry_the_guard_and_codec_into_the_sub_profiles():
    from test_configuration_rewiring import bootstrap_settings
    cfg = config({'LOCK': {'OWNER_CMDLINE_MARKERS': ['hearing-app'], 'OWNER_CMDLINE_SUFFIXES': [],
                           'STATE_ENCODING': 'latin-1'}})
    settings = bootstrap_settings('lock_settings', cfg)
    stale = StaleLockOwnerSettings.capture(settings)
    assert stale.owner_cmdline_markers == ('hearing-app',) and stale.owner_cmdline_suffixes == ()
    assert LockStateSettings.capture(settings).state_encoding == 'iso8859-1'


def test_lock_state_file_round_trips_with_the_configured_codec(tmp_path):
    from asha_manager.core.lock import ProcessLockManager
    from test_configuration_rewiring import bootstrap_settings
    settings = bootstrap_settings('lock_settings', config({'LOCK': {'STATE_ENCODING': 'latin-1'}}))
    manager = ProcessLockManager(str(tmp_path / 'x.lock'), str(tmp_path / 'x.state'), settings, Mock())
    manager._held, manager._dirty = True, True
    manager._data = {'name': 'Hörgerät'}
    manager._write_state()
    raw = (tmp_path / 'x.state').read_bytes()
    assert b'H\\u00f6rger\\u00e4t' in raw  # ASCII-escaped JSON, readable by any ASCII-compatible codec
    assert manager._state_settings.state_encoding == 'iso8859-1'


# ------------------------------------------------------------------ JSON config codec
def test_latency_save_and_load_use_the_configured_config_codec(tmp_path):
    from asha_manager.config.config_save import load_latencies_from_config, save_latencies_to_config
    path = tmp_path / 'config.json'
    path.write_bytes(json.dumps({'APP': {'PRIMARY_DEVICES': ['Hörgerät']}}, ensure_ascii=False).encode('latin-1'))
    cfg = config({'APP': {'CONFIG_PATH': str(path), 'CONFIG_ENCODING': 'latin-1', 'SAVE_CONFIG_COOLDOWN': 0},
                  'PERSIST': {'LATENCIES_ENABLED': True}})
    assert save_latencies_to_config(cfg, Mock(), 120, 60) is not False
    data = json.loads(path.read_bytes().decode('latin-1'))
    assert data['APP']['PRIMARY_DEVICES'] == ['Hörgerät'] and data['AUDIO']['LATENCY']['LAT1'] == 120
    assert load_latencies_from_config(cfg, Mock()) == (120, 60)


def test_session_save_merges_with_the_configured_config_codec(tmp_path):
    path = tmp_path / 'config.json'
    path.write_bytes(json.dumps({'APP': {'PRIMARY_DEVICES': ['Hörgerät']}}, ensure_ascii=False).encode('utf-16'))
    cfg = config({'APP': {'CONFIG_ENCODING': 'utf-16'}})
    session = SessionConfig(cfg)
    session.set('GTK.APPLY_BUTTON_LABEL', 'Übernehmen')
    session.save(config_path=str(path))
    data = json.loads(path.read_bytes().decode('utf-16'))
    assert data['APP']['PRIMARY_DEVICES'] == ['Hörgerät'] and data['UI']['GTK']['APPLY_BUTTON_LABEL'] == 'Übernehmen'


def test_bootstrap_reads_the_config_file_with_the_env_selected_codec(tmp_path, capsys):
    path = tmp_path / 'latin.json'
    path.write_bytes(json.dumps({'DBUS': {'AGENT_CANCEL_ERROR': 'Abgebrochen'}, 'GTK': {'ENABLED': False},
                                 'APP': {'PRIMARY_DEVICES': ['Hörgerät']}}, ensure_ascii=False).encode('latin-1'))
    from asha_manager.app.wiring import Bootstrap
    args = build_cli_parser().parse_args(['--app-config-path', str(path)])
    with patch.dict('os.environ', {'ASHA_APP_CONFIG_ENCODING': 'latin-1'}), pytest.raises(SystemExit):
        Bootstrap.create(args)
    err = capsys.readouterr().err
    # The latin-1 file decoded: the failure is the invalid value, not a decode error.
    assert 'DBUS.AGENT_CANCEL_ERROR' in err and 'codec' not in err
    with patch.dict('os.environ', {'ASHA_APP_CONFIG_ENCODING': 'nope'}), pytest.raises(SystemExit):
        Bootstrap.create(args)
    assert 'APP.CONFIG_ENCODING' in capsys.readouterr().err


# ------------------------------------------------------------------ raw DEBUG mirror
def test_raw_mirror_uses_the_configured_decode_handler():
    from test_asha_reader_profile import make
    _, _settings, owner = make({'PARSER': {'RAW_MIRROR_DECODE_ERRORS': 'backslashreplace'}})
    owner.logger = Mock()
    owner._raw_line_buf = ''
    owner._log_raw(b'caf\xe9\n')
    owner.logger.info.assert_called_with('[SINK-OUTPUT] %s', 'caf\\xe9')
    assert owner._raw_decode_errors == 'backslashreplace'


def test_raw_mirror_rejects_strict_at_construction():
    with pytest.raises(ValueError, match='PARSER.RAW_MIRROR_DECODE_ERRORS'):
        AshaParserSettings(raw_mirror_decode_errors='strict')
    from test_configuration_rewiring import bootstrap_settings
    from dataclasses import replace
    settings = bootstrap_settings('asha_monitor_settings', config())
    assert settings.parser_raw_mirror_decode_errors == 'replace'
    with pytest.raises(ValueError, match='PARSER.RAW_MIRROR_DECODE_ERRORS'):
        from test_asha_reader_profile import fixture
        with patch.object(fixture, '_monitor_settings',
                          return_value=replace(settings, parser_raw_mirror_decode_errors='strict')):
            fixture._make_monitor()


# ------------------------------------------------------------------ no literal left
def constants(rel):
    return [n.value for n in ast.walk(ast.parse((ROOT / rel).read_text()))
            if isinstance(n, ast.Constant) and isinstance(n.value, str)]


def joined_parts(rel):
    parts = []
    for node in ast.walk(ast.parse((ROOT / rel).read_text())):
        if isinstance(node, ast.JoinedStr):
            parts += [v.value for v in node.values if isinstance(v, ast.Constant)]
    return parts


@pytest.mark.parametrize('rel,literals', [
    ('bluetooth/manual_gatt.py', [v for k, v in HISTORIC.items() if k in MANUAL_FIELDS]
     + ['Not ready: ', 'Completed: ', 'Device disconnected before GTK GATT write: ']),
    ('gui/gtk_manager.py', [HISTORIC['GTK.' + k] for k in GTK_TEXTS] + ['Ready', 'Queued: ']),
    ('bluetooth/backend/dbus.py', HISTORIC['DBUS.MANUAL_PAIR_REJECTED_ERRORS']
     + HISTORIC['DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS'] + HISTORIC['DBUS.MANUAL_PAIR_RETRYABLE_ERRORS']
     + ['org.bluez.Error.Failed', 'le-connection-abort-by-local', 'UnknownObject', 'DoesNotExist',
        'NoReply', 'Timeout', 'TimedOut', 'NotSupported']),
    ('bluetooth/agent.py', ['org.bluez.Error.Canceled']),
    ('bluetooth/controller.py', [v for k, v in HISTORIC.items() if k.startswith('CONTROLLER.')]),
    ('bluetooth/startup.py', ['LC_ALL', 'C', 'active', 'activating', 'reloading', 'inactive', 'failed']
     + HISTORIC['STARTUP.PERMISSION_ERROR_MARKERS']),
    ('core/lock.py', ['asha_manager', '__main__.py', 'utf-8']),
    ('config/config_save.py', ['utf-8']),
    ('config/session_config.py', ['utf-8']),
    ('app/wiring.py', ['utf-8']),
    ('bluetooth/asha_monitor.py', ['replace']),
])
def test_no_replaced_literal_remains_in_its_consumer(rel, literals):
    found = set(constants(rel)) | set(joined_parts(rel))
    assert not found & set(literals), sorted(found & set(literals))


def test_rfkill_messages_name_the_configured_device():
    assert not [part for part in joined_parts('bluetooth/rfkill.py') + constants('bluetooth/rfkill.py')
                if part.rstrip(': ').endswith('/dev/rfkill') and 'UNKNOWN' in part]
    from asha_manager.bluetooth.rfkill import KernelRfkill, RfkillPermissionError
    radio = KernelRfkill.__new__(KernelRfkill)
    radio.device_path, radio.fd = '/test/rfkill', 99
    with patch('os.read', side_effect=PermissionError), \
            pytest.raises(RfkillPermissionError, match='/test/rfkill'):
        radio.snapshot(deadline=__import__('time').monotonic() + 1)


@pytest.mark.parametrize('data,cmdline,signalled', [
    (None, [sys.executable, '-m', 'asha_manager'], True),
    ({'OWNER_CMDLINE_MARKERS': ['hearing-app'], 'OWNER_CMDLINE_SUFFIXES': []},
     [sys.executable, '-m', 'asha_manager'], False),
    ({'OWNER_CMDLINE_MARKERS': ['hearing-app']}, [sys.executable, '/opt/hearing-app/run'], True),
    ({'OWNER_CMDLINE_MARKERS': [], 'OWNER_CMDLINE_SUFFIXES': []}, [sys.executable, '__main__.py'], False),
])
def test_stale_owner_signal_follows_the_configured_cmdline_guard(data, cmdline, signalled):
    from test_stale_process_cleanup_profile import cleanup, lock_owner, previous
    _, _, owner = lock_owner(None if data is None else {'LOCK': data})
    _, calls = cleanup(owner, {'pid': 4242, 'start_time': 1000.0}, previous(cmdline=cmdline))
    assert bool(calls) is signalled

