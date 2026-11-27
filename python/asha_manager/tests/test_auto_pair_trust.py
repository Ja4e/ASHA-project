"""APP.PAIR_TRUST_ALL: the single switch for automatic Pair/Trust of name-admitted devices.

Every automatic operation is observed where it reaches BlueZ:
  * post-connect tail, bluetoothctl backend -> real BluetoothctlPool.trust_and_pair
    issuing `pair <mac>` / `trust <mac>` lines;
  * post-connect tail, D-Bus backend -> real DBusBackend.trust_and_pair calling
    trust_device (Trusted=true) / pair_device (Device1.Pair);
  * --manual-pairing -> real BluezDBusInterface (built from config) submitting
    Device1.Pair or Device1.Connect.
No bus, Bluetooth or radio operation runs (recording dbus stub, mocked processes).
"""
import importlib.util
import json
import os
import sys
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.bluetooth.bluetoothctl.pool import BluetoothctlPool
from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import ConnectorPreparationSettings, configuration_options
from test_configuration_rewiring import ROOT, config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from _bluez_stub import _install_dbus_stub
from settings_source import settings_package_source

MAC = 'AA:BB:CC:DD:EE:FF'
KEY = 'APP.PAIR_TRUST_ALL'


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


@pytest.fixture
def native():
    """Isolated copy of the real backend/dbus.py over the recording dbus stub."""
    # GLib registers its enums once per process.  Import it BEFORE patch.dict snapshots sys.modules,
    # otherwise the restore at the end of the first test drops it and the next test registers it
    # again ("Unable to register enum"), which made this file fail whenever it ran on its own.
    try:
        import gi.repository.GLib  # noqa: F401
    except ImportError:
        pass
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._auto_pair_trust_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def run_tail(owner):
    owner._is_obsolete = Mock(return_value=False)
    owner.runtime.asha_started = True
    with patch.object(cm, 'log_snapshot'):
        owner._run_post_connect_tail(MAC, 'device', 'secondary')


def real_pool():
    """Real trust_and_pair; only process I/O is replaced. Reports a device that is
    neither paired, bonded nor trusted, so every automatic operation is due."""
    pool = BluetoothctlPool.__new__(BluetoothctlPool)
    pool.logger = Mock()
    pool._pop = Mock(return_value=object())
    pool._release = Mock()
    pool._hk = Mock(return_value=('', True))
    return pool


def issued(pool):
    return [c.args[1] for c in pool._hk.call_args_list]


# --- registration: one boolean, default true, defined in defaults.py only --------------

def test_single_boolean_setting_default_true_in_defaults_only():
    assert DEFAULTS['APP']['PAIR_TRUST_ALL'] is True
    assert CONFIG_SCHEMA[KEY]['type'] is bool
    option = {o.key: o for o in configuration_options()}[KEY]
    assert option.cli_dest == 'app_pair_trust_all'
    # Consumers take the registry default; no second literal default anywhere.
    assert ConnectorPreparationSettings.__dataclass_fields__['pair_trust_all'].default is DEFAULTS['APP']['PAIR_TRUST_ALL']
    settings_src = settings_package_source()
    assert "pair_trust_all: bool = DEFAULTS['APP']['PAIR_TRUST_ALL']" in settings_src
    assert 'pair_trust_all: bool = True' not in settings_src


def test_listed_as_normal_user_configuration():
    parser = build_cli_parser()
    group = next(g for g in parser._action_groups if g.title == 'Normal user configuration')
    # the canonical flag is the listed one; the older --app-pair-trust-all stays registered as a compatibility alias
    assert any('--bluetooth-pairing-housekeeping-pair-trust-all' in a.option_strings for a in group._group_actions)
    assert any('--app-pair-trust-all' in a.option_strings for a in parser._actions)


# --- post-connect tail, bluetoothctl backend ------------------------------------------

@pytest.mark.parametrize('enabled', [True, False])
def test_tail_bluetoothctl_pair_and_trust_follow_the_setting(enabled):
    owner = make_connector(_settings(pair_trust_all=enabled))
    pool = real_pool()
    owner.backend = SimpleNamespace(pool=pool)
    run_tail(owner)
    commands = issued(pool)
    if enabled:  # historical behaviour, unchanged
        assert f'pair {MAC}' in commands and f'trust {MAC}' in commands
    else:        # neither automatic pairing nor automatic trust
        assert not any(c.startswith(('pair ', 'trust ')) for c in commands)
        pool._pop.assert_not_called()
    owner._connection_delay.start.assert_called_once()  # rest of the tail unchanged


# --- post-connect tail, D-Bus backend --------------------------------------------------

@pytest.mark.parametrize('enabled', [True, False])
def test_tail_dbus_pair_and_trusted_follow_the_setting(native, enabled):
    owner = make_connector(_settings(pair_trust_all=enabled))
    backend = native.DBusBackend.__new__(native.DBusBackend)
    backend._proxy = Mock()
    backend.logger = Mock()
    owner.backend = backend
    run_tail(owner)
    if enabled:
        backend._proxy.trust_device.assert_called_once_with(MAC)            # Trusted=true
        backend._proxy.pair_device.assert_called_once_with(MAC, timeout=None)  # Device1.Pair
    else:
        backend._proxy.trust_device.assert_not_called()
        backend._proxy.pair_device.assert_not_called()
    owner._connection_delay.start.assert_called_once()


# --- --manual-pairing submission (real BluezDBusInterface built from config) -----------

def with_agent(data):
    """DBUS.AGENT=true defers the adapter lookup, so the real __init__ runs on the stub."""
    return dict(data or {}, DBUS={'AGENT': True})


def manual_iface(native, cfg):
    iface = native.BluezDBusInterface(cfg, Mock())
    iface.bus = Mock()
    iface._adapter_is_ready = Mock(return_value=True)
    iface._forget_device_path = Mock()
    iface.resolve_device_path = Mock(return_value='/org/bluez/hci0/dev_AA')
    iface._trace_iface = Mock()
    iface._begin_call = Mock()
    return iface


@pytest.mark.parametrize('setting', [None, True, False])
@pytest.mark.parametrize('bonded', [False, True])
def test_manual_pairing_submits_pair_only_when_enabled(native, setting, bonded):
    data = {} if setting is None else {'APP': {'PAIR_TRUST_ALL': setting}}
    iface = manual_iface(native, config(with_agent(data)))
    iface._trace_iface.return_value.GetAll.return_value = {'Paired': bonded}
    iface.begin_manual_pair_device(MAC, Mock())
    enabled = setting is not False  # None = default (true)
    member = iface._begin_call.call_args.args[2]
    assert member == ('Pair' if enabled and not bonded else 'Connect')
    iface._begin_call.assert_called_once()  # the connection attempt itself is unchanged
    assert iface._begin_call.call_args.kwargs['success'] == 'success'
    iface._trace_iface.return_value.Set.assert_not_called()  # never sets Trusted


# --- manual pairing x APP.PAIR_TRUST_MACS: the connector's pair_trust_allowed rule ----

OTHER_MAC = '11:22:33:44:55:66'


@pytest.mark.parametrize('pair_trust_all', [True, False])
@pytest.mark.parametrize('macs,listed', [([], True), ([MAC], True), ([MAC.lower()], True),
                                         ([OTHER_MAC], False), ([OTHER_MAC, MAC], True)])
def test_manual_pairing_pairs_unbonded_device_only_when_allowed(native, pair_trust_all, macs, listed):
    data = {'APP': {'PAIR_TRUST_ALL': pair_trust_all, 'PAIR_TRUST_MACS': macs}}
    iface = manual_iface(native, config(with_agent(data)))
    iface._trace_iface.return_value.GetAll.return_value = {'Paired': False}
    iface.begin_manual_pair_device(MAC, Mock())
    assert iface._begin_call.call_args.args[2] == ('Pair' if pair_trust_all and listed else 'Connect')
    iface._begin_call.assert_called_once()  # exactly one attempt either way
    iface._trace_iface.return_value.Set.assert_not_called()  # never sets Trusted


@pytest.mark.parametrize('listed_as', [MAC, MAC.lower()])
def test_allowlist_matches_the_device_address_case_insensitively(native, listed_as):
    """The rule shared by the tail and the manual worker normalises both sides."""
    rule = ConnectorPreparationSettings(pair_trust_macs=[listed_as])
    assert rule.pair_trust_allowed(MAC.lower()) and rule.pair_trust_allowed(MAC)
    assert not rule.pair_trust_allowed(OTHER_MAC.lower())
    iface = manual_iface(native, config(with_agent({'APP': {'PAIR_TRUST_MACS': [listed_as]}})))
    iface._trace_iface.return_value.GetAll.return_value = {'Paired': False}
    iface.begin_manual_pair_device(MAC.lower(), Mock())
    assert iface._begin_call.call_args.args[2] == 'Pair'


def test_manual_pairing_bonded_unlisted_device_still_connects(native):
    data = {'APP': {'PAIR_TRUST_MACS': [OTHER_MAC]}}
    iface = manual_iface(native, config(with_agent(data)))
    iface._trace_iface.return_value.GetAll.return_value = {'Paired': True}
    iface.begin_manual_pair_device(MAC, Mock())
    assert iface._begin_call.call_args.args[2] == 'Connect'


@pytest.mark.parametrize('data,reason', [
    ({'PAIR_TRUST_MACS': [OTHER_MAC]}, 'not listed in APP.PAIR_TRUST_MACS'),
    ({'PAIR_TRUST_ALL': False, 'PAIR_TRUST_MACS': [OTHER_MAC]}, 'APP.PAIR_TRUST_ALL=false'),
])
def test_manual_pairing_logs_why_pair_was_withheld(native, data, reason):
    iface = manual_iface(native, config(with_agent({'APP': data})))
    iface._trace_iface.return_value.GetAll.return_value = {'Paired': False}
    iface.begin_manual_pair_device(MAC, Mock())
    lines = [c.args[0] % c.args[1:] for c in iface.logger.info.call_args_list]
    assert [line for line in lines if reason in line] == [
        f'[MANUAL-PAIR] {MAC} not bonded; {reason}: Connect, no Pair']
    assert any(line.startswith(f'[MANUAL-PAIR] mac={MAC} ') and 'member=Connect' in line for line in lines)


@pytest.mark.parametrize('source', ['json', 'env', 'cli'])
def test_pair_trust_macs_sources_reach_tail_and_manual_pairing(native, source):
    macs = ['aa:bb:cc:dd:ee:ff']
    data, argv, env = {}, (), {}
    if source == 'json':
        data = {'APP': {'PAIR_TRUST_MACS': macs}}
    elif source == 'env':
        env = {'ASHA_APP_PAIR_TRUST_MACS': json.dumps(macs)}
    else:
        argv = ['--app-pair-trust-macs', json.dumps(macs)]
    with patch.dict('os.environ', env):
        cfg = config(with_agent(data), argv)
        tail = ConnectorPreparationSettings.capture(bootstrap_settings('connector_settings', cfg))
        worker = native.BluezDBusInterface(cfg, Mock())._pair_trust
    assert tail.pair_trust_macs == worker.pair_trust_macs == ('AA:BB:CC:DD:EE:FF',)
    assert worker.pair_trust_allowed(MAC) and not worker.pair_trust_allowed(OTHER_MAC)


# --- sources: JSON / ENV / CLI reach every consumer ------------------------------------

def consumers(native, data=None, argv=(), env=None):
    with patch.dict('os.environ', env or {}):
        cfg = config(with_agent(data), argv)
        tail = ConnectorPreparationSettings.capture(bootstrap_settings('connector_settings', cfg)).pair_trust_all
        worker = native.BluezDBusInterface(cfg, Mock())._pair_trust.pair_trust_all
    return tail, worker


def test_default_preserves_existing_behavior(native):
    assert consumers(native) == (True, True)


@pytest.mark.parametrize('data,argv,env,expected', [
    ({'APP': {'PAIR_TRUST_ALL': False}}, (), None, False),                          # JSON
    ({'APP': {'PAIR_TRUST_ALL': True}}, (), {'ASHA_APP_PAIR_TRUST_ALL': 'false'}, False),  # ENV over JSON
    ({}, ('--no-app-pair-trust-all',), None, False),                                # CLI
    ({'APP': {'PAIR_TRUST_ALL': False}}, ('--app-pair-trust-all',), None, True),    # CLI over JSON
])
def test_sources_reach_tail_and_manual_pairing(native, data, argv, env, expected):
    assert consumers(native, data, argv, env) == (expected, expected)

