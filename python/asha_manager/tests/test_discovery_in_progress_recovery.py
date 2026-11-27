"""Discovery recovery when BlueZ still holds this client's discovery session.

BlueZ allows one discovery session per D-Bus client (src/adapter.c
start_discovery: "Every client can only start one discovery"; a second
StartDiscovery from the same client returns org.bluez.Error.InProgress) and
keeps that session while the adapter is powered off. Before this change a
lost ownership record made every scanner poll repeat StartDiscovery, fail with
InProgress and return no devices, with StopDiscovery never sent.

Covered here:
- DBUS.DISCOVERY_IN_PROGRESS_ERRORS: registry default, catalog CLI/ENV names,
  ENV > CLI > JSON into DBusErrorPolicySettings, explicit session restart,
  invalid names rejected at preflight.
- DiscoverySession: an InProgress StartDiscovery makes the next poll send
  StopDiscovery then StartDiscovery; other errors and an empty list keep the
  plain retry; a power-off release survives polls while the adapter is off.
- BluezDBusInterface: the configured names reach the session classifier, and
  a Powered=false / PowerState change requests the release.
"""
import json
import os
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.discovery import DiscoverySession
from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBusErrorPolicySettings, configuration_options
from test_configuration_rewiring import config
from test_helper_tool_agent_and_codec_settings import isolated_native_backend
from test_text_marker_and_error_policy_settings import Err, interface

KEY = 'DBUS.DISCOVERY_IN_PROGRESS_ERRORS'
IN_PROGRESS = 'org.bluez.Error.InProgress'


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


class FakeAdapter:
    """One discovery registration per client, kept across power-off."""

    def __init__(self):
        self.registered = False
        self.powered = True
        self.calls = []

    def props(self):
        return {'Powered': self.powered, 'PowerState': 'on' if self.powered else 'off',
                'Discovering': self.registered and self.powered}

    def start(self, timeout=None):
        self.calls.append('Start')
        if self.registered:
            raise Err(IN_PROGRESS, 'Operation already in progress')
        self.registered = True

    def stop(self, timeout=None):
        self.calls.append('Stop')
        if not self.registered:
            raise Err('org.bluez.Error.Failed', 'No discovery started')
        self.registered = False


def session(adapter, names=(IN_PROGRESS,)):
    return DiscoverySession(adapter.props, adapter.start, adapter.stop, Mock(),
                            is_in_progress=lambda exc: exc.get_dbus_name() in names)


# ------------------------------------------------------------------ setting
def test_registry_default_and_catalog_names():
    assert DEFAULTS['DBUS']['DISCOVERY_IN_PROGRESS_ERRORS'] == [IN_PROGRESS]
    item = {o.key: o for o in configuration_options()}[KEY]
    assert item.cli_flag == '--dbus-discovery-in-progress-errors'
    assert item.env_name == 'ASHA_DBUS_DISCOVERY_IN_PROGRESS_ERRORS'
    assert CONFIG_SCHEMA[KEY]['type'] is list
    assert DBusErrorPolicySettings.from_config(config()).discovery_in_progress_errors == (IN_PROGRESS,)


def test_env_cli_json_precedence():
    def held(cfg):
        return DBusErrorPolicySettings.from_config(cfg).discovery_in_progress_errors
    cfg = config({'DBUS': {'DISCOVERY_IN_PROGRESS_ERRORS': ['j.Error.A']}})
    assert held(cfg) == ('j.Error.A',)
    cfg = config({'DBUS': {'DISCOVERY_IN_PROGRESS_ERRORS': ['j.Error.A']}},
                 ['--dbus-discovery-in-progress-errors=' + json.dumps(['c.Error.A'])])
    assert held(cfg) == ('c.Error.A',)
    with patch.dict('os.environ', {'ASHA_DBUS_DISCOVERY_IN_PROGRESS_ERRORS': json.dumps(['e.Error.A', 'e.Error.B'])}):
        assert held(cfg) == ('e.Error.A', 'e.Error.B')
    assert vars(build_cli_parser().parse_args(
        ['--dbus-discovery-in-progress-errors=[]']))['dbus_discovery_in_progress_errors'] is not None


def test_is_an_explicit_session_restart_key():
    assert KEY in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(KEY) == 'session_restart'


@pytest.mark.parametrize('value', [['org.bluez.Error.'], ['InProgress'], ['a\0b.c']])
def test_invalid_values_are_single_preflight_errors(value):
    errors = ConfigValidator.validate(config({'DBUS': {'DISCOVERY_IN_PROGRESS_ERRORS': value}}), CONFIG_SCHEMA)
    assert len(errors) == 1 and KEY in errors[0], errors


def test_empty_list_is_accepted():
    assert ConfigValidator.validate(config({'DBUS': {'DISCOVERY_IN_PROGRESS_ERRORS': []}}), CONFIG_SCHEMA) == []


# ------------------------------------------------------------------ DiscoverySession
def test_in_progress_is_released_then_restarted_on_the_next_poll():
    adapter = FakeAdapter()
    s = session(adapter)
    assert s.request() is True
    s.invalidate()                        # ownership record lost; BlueZ keeps the session
    assert s.ensure() is False            # InProgress
    assert s.needs_release is True and s.owned is False
    assert s.ensure() is True             # StopDiscovery, then StartDiscovery
    assert adapter.calls == ['Start', 'Start', 'Stop', 'Start']
    assert s.owned is True and s.needs_release is False
    assert s.ensure() is True and adapter.calls[-1] == 'Start'   # owned + Discovering: no new call
    assert len(adapter.calls) == 4


def test_custom_names_replace_the_default():
    adapter = FakeAdapter()
    s = session(adapter, names=('test.Error.Busy',))
    s.request()
    s.invalidate()
    assert s.ensure() is False            # org.bluez.Error.InProgress no longer matches
    assert s.needs_release is False


@pytest.mark.parametrize('names', [(), ('test.Error.Other',)])
def test_other_errors_and_empty_list_keep_the_plain_retry(names):
    adapter = FakeAdapter()
    s = session(adapter, names=names)
    s.request()
    s.invalidate()
    assert [s.ensure() for _ in range(3)] == [False, False, False]
    assert adapter.calls == ['Start'] * 4          # the previous behaviour: StartDiscovery only


def test_direct_construction_without_classifier_never_matches():
    adapter = FakeAdapter()
    s = DiscoverySession(adapter.props, adapter.start, adapter.stop, Mock())
    s.request()
    s.invalidate()
    s.ensure()
    assert s.needs_release is False


def test_power_off_release_survives_polls_while_the_adapter_is_off():
    adapter = FakeAdapter()
    s = session(adapter)
    s.request()
    adapter.powered = False
    s.invalidate(release=True)            # what _adapter_changed now does on Powered=false
    assert s.ensure() is False and s.ensure() is False   # adapter not ready
    assert s.needs_release is True
    adapter.powered = True
    assert s.ensure() is True
    assert adapter.calls == ['Start', 'Stop', 'Start']  # no InProgress round-trip at all


def test_failed_stop_does_not_loop():
    """If BlueZ already dropped the session, the release StopDiscovery fails once
    and the following poll starts discovery normally."""
    adapter = FakeAdapter()
    s = session(adapter)
    s.request()
    s.invalidate(release=True)
    adapter.registered = False            # BlueZ no longer has it
    assert s.ensure() is False            # StopDiscovery -> Failed
    assert s.ensure() is True             # plain StartDiscovery
    assert adapter.calls == ['Start', 'Stop', 'Start']


# ------------------------------------------------------------------ BluezDBusInterface wiring
@pytest.fixture
def native():
    with isolated_native_backend() as module:
        yield module


def wired(native, data=None):
    iface = interface(native, data or {})
    adapter = FakeAdapter()
    iface.adapter = object()
    # The session is built at construction and bound to the real
    # _adapter_properties, so answer at the proxy level: GetAll,
    # StartDiscovery and StopDiscovery go to the fake adapter.
    iface._trace_iface = lambda obj, name: Mock(
        StartDiscovery=adapter.start, StopDiscovery=adapter.stop,
        GetAll=lambda interface, timeout=None: adapter.props())
    iface.get_devices = lambda: {'AA:BB:CC:DD:EE:FF': 'Aid'}
    return iface, adapter


def test_configured_names_reach_the_session_classifier(native):
    iface, _ = wired(native, {'DISCOVERY_IN_PROGRESS_ERRORS': ['test.Error.Busy']})
    s = iface._discovery_session()
    assert s.is_in_progress(Err('test.Error.Busy')) is True
    assert s.is_in_progress(Err(IN_PROGRESS)) is False
    iface, _ = wired(native)
    assert iface._discovery_session().is_in_progress(Err(IN_PROGRESS)) is True


def test_scanner_polls_recover_from_in_progress_through_the_backend(native):
    iface, adapter = wired(native)
    s = iface._discovery_session()
    s.request()
    s.invalidate()                        # ownership lost, session kept by BlueZ
    assert iface.get_scan_devices() == {}
    assert iface.get_scan_devices() == {'AA:BB:CC:DD:EE:FF': 'Aid'}
    assert adapter.calls == ['Start', 'Start', 'Stop', 'Start']


@pytest.mark.parametrize('changed,invalidated', [
    ({'Powered': False}, []),
    ({'PowerState': 'off-enabling'}, []),
    ({}, ['Powered']),
])
def test_power_off_signal_requests_a_release(native, changed, invalidated):
    iface, adapter = wired(native)
    s = iface._discovery_session()
    s.request()
    iface._adapter_changed(iface._iface('adapter'), changed, invalidated)
    assert s.owned is False and s.needs_release is True
    assert iface.get_scan_devices() == {'AA:BB:CC:DD:EE:FF': 'Aid'}
    assert adapter.calls == ['Start', 'Stop', 'Start']


# ------------------------------------------------------------------ DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL
VERIFY = 'DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL'


class SignallingAdapter(FakeAdapter):
    """BlueZ order: StopDiscovery emits Discovering=false, which the worker only
    dispatches after the following StartDiscovery has returned."""

    def __init__(self):
        super().__init__()
        self.queue = []

    def props(self):
        return {'Powered': True, 'PowerState': 'on', 'Discovering': self.registered}

    def stop(self, timeout=None):
        super().stop(timeout)
        self.queue.append(False)


def dispatch(adapter, handler):
    for value in adapter.queue:
        if not value:
            handler()
    adapter.queue.clear()


def recovering_session(verify):
    adapter = SignallingAdapter()
    s = DiscoverySession(adapter.props, adapter.start, adapter.stop, Mock(),
                         is_in_progress=lambda exc: exc.get_dbus_name() == IN_PROGRESS,
                         verify_stopped_signal=verify)
    s.request()
    s.invalidate()                        # ownership lost, BlueZ keeps it
    return adapter, s


def test_verify_setting_default_catalog_and_types():
    from asha_manager.config.settings import DBusDiscoverySettings
    assert DEFAULTS['DBUS']['DISCOVERY_VERIFY_STOPPED_SIGNAL'] is True
    item = {o.key: o for o in configuration_options()}[VERIFY]
    assert item.env_name == 'ASHA_DBUS_DISCOVERY_VERIFY_STOPPED_SIGNAL'
    assert item.cli_flag == '--dbus-discovery-verify-stopped-signal'
    assert CONFIG_SCHEMA[VERIFY]['type'] is bool
    assert DBusDiscoverySettings.from_config(config()).discovery_verify_stopped_signal is True
    with pytest.raises(ValueError, match=VERIFY):
        DBusDiscoverySettings(discovery_verify_stopped_signal='yes')


def test_verify_setting_env_cli_json_precedence():
    from asha_manager.config.settings import DBusDiscoverySettings

    def held(cfg):
        return DBusDiscoverySettings.from_config(cfg).discovery_verify_stopped_signal
    assert held(config({'DBUS': {'DISCOVERY_VERIFY_STOPPED_SIGNAL': False}})) is False
    item = {o.key: o for o in configuration_options()}[VERIFY]
    cli_off = build_cli_parser().parse_args([item.cli_flag.replace('--', '--no-', 1)])
    assert vars(cli_off)['dbus_discovery_verify_stopped_signal'] is False
    cfg = config({}, [item.cli_flag.replace('--', '--no-', 1)])
    assert held(cfg) is False
    with patch.dict('os.environ', {item.env_name: 'true'}):
        assert held(cfg) is True


def test_verify_setting_is_session_restart_and_rejects_non_booleans():
    assert VERIFY in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(VERIFY) == 'session_restart'
    errors = ConfigValidator.validate(config({'DBUS': {'DISCOVERY_VERIFY_STOPPED_SIGNAL': 'maybe'}}), CONFIG_SCHEMA)
    assert len(errors) == 1 and VERIFY in errors[0], errors


def test_verify_on_our_own_stop_signal_does_not_restart_discovery_again():
    adapter, s = recovering_session(verify=True)
    polls = []
    for _ in range(5):
        polls.append(s.ensure())
        dispatch(adapter, s.discovering_stopped)
    assert polls == [False, True, True, True, True]
    assert adapter.calls == ['Start', 'Start', 'Stop', 'Start']


def test_verify_off_keeps_the_previous_release_on_every_signal():
    adapter, s = recovering_session(verify=False)
    for _ in range(4):
        s.ensure()
        dispatch(adapter, s.discovering_stopped)
    assert adapter.calls == ['Start', 'Start', 'Stop', 'Start', 'Stop', 'Start', 'Stop', 'Start']


def test_verify_on_still_releases_when_discovery_really_stopped():
    adapter = FakeAdapter()
    s = DiscoverySession(adapter.props, adapter.start, adapter.stop, Mock(), verify_stopped_signal=True)
    s.request()
    s.discovering_stopped()
    assert s.owned is True and s.needs_release is False      # kept until verified
    adapter.powered = True
    real_props = adapter.props
    adapter.props = lambda: {**real_props(), 'Discovering': False}   # kernel scan stopped, registration kept
    s.read_properties = adapter.props
    assert s.ensure() is True
    assert adapter.calls == ['Start', 'Stop', 'Start']


def test_direct_construction_keeps_the_plain_release():
    adapter = FakeAdapter()
    s = DiscoverySession(adapter.props, adapter.start, adapter.stop, Mock())
    s.request()
    s.discovering_stopped()
    assert s.owned is False and s.needs_release is True


@pytest.mark.parametrize('value', [True, False])
def test_backend_passes_the_setting_and_routes_the_discovering_signal(native, value):
    iface, adapter = wired(native, {'DISCOVERY_VERIFY_STOPPED_SIGNAL': value})
    s = iface._discovery_session()
    assert s.verify_stopped_signal is value
    s.request()
    iface._adapter_changed(iface._iface('adapter'), {'Discovering': False}, [])
    assert s.needs_release is (not value)
    assert s.owned is value

