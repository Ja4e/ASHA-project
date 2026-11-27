"""BT.PAIR_BEFORE_CONNECT: configurable pair-before-connect without
--manual-pairing.

Covers the gate module (bluetooth/pair_gate.py) and every normal connection
path: the connector's discovery-driven attempts and the secondary
reconnection workers. All backend effects are mocks; the D-Bus backend's
pair_device contract and the bluetoothctl pool's ensure_paired sequence are
exercised at their boundaries. Real BlueZ pairing is not tested here (no
adapter in the test environment).
"""
import threading
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import reconnect as rm
from asha_manager.bluetooth.pair_gate import PairBeforeConnectGate
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import PairBeforeConnectSettings
from asha_manager.config.schema import CONFIG_SCHEMA

from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def make_gate(enabled=True, backend=None):
    backend = backend if backend is not None else Mock(manual_pairing=None)
    settings = PairBeforeConnectSettings(enabled=enabled)
    return PairBeforeConnectGate(settings, backend, Mock()), backend


# --- registered default, schema, profile ---------------------------------------------

def test_registered_default_is_connect_first():
    assert DEFAULTS['BT']['PAIR_BEFORE_CONNECT'] is False
    assert PairBeforeConnectSettings().enabled is False
    assert CONFIG_SCHEMA['BT.PAIR_BEFORE_CONNECT']['type'] is bool


@pytest.mark.parametrize('bad', [None, 'true', 1, ['x']])
def test_nonboolean_order_setting_rejected(bad):
    with pytest.raises(ValueError, match='BT.PAIR_BEFORE_CONNECT'):
        PairBeforeConnectSettings(enabled=bad)


def test_disabled_gate_passes_through_with_no_bluetooth_traffic():
    gate, backend = make_gate(enabled=False)
    assert gate.gate('AA:BB') is True
    backend.pair_device.assert_not_called()
    backend.remove.assert_not_called()


# --- gate semantics: pair-first, skip-if-paired, definitive outcomes ------------------

def test_unpaired_device_is_paired_before_connect():
    gate, backend = make_gate()
    backend.pair_device.return_value = True  # Pair succeeded (definitive)
    assert gate.gate('AA:BB') is True
    backend.pair_device.assert_called_once_with('AA:BB')


def test_already_paired_device_skips_pair_call():
    gate, backend = make_gate()
    backend.pair_device.return_value = True
    gate.gate('AA:BB')
    # One authoritative check; the pair_device contract itself skips Pair for
    # an already paired/bonded device (its documented return-True path).
    assert backend.pair_device.call_count == 1
    assert not backend.manual_pairing  # no manual workflow installed


def test_failed_pair_prevents_connect():
    gate, backend = make_gate()
    backend.pair_device.return_value = False  # rejected / failed / unresolved
    assert gate.gate('AA:BB') is False


def test_pair_exception_is_fail_closed_and_never_raises():
    gate, backend = make_gate()
    backend.pair_device.side_effect = TimeoutError('pair timed out')
    assert gate.gate('AA:BB') is False


def test_concurrent_pair_calls_for_one_device_serialize():
    gate, backend = make_gate()
    started = threading.Event()
    release = threading.Event()

    def slow_pair(mac):
        started.set()
        release.wait(2.0)
        return True

    backend.pair_device.side_effect = slow_pair
    first = threading.Thread(target=lambda: gate.gate('AA:BB'), daemon=True)
    first.start()
    assert started.wait(2.0)
    # The second caller refuses (fail-closed) instead of duplicating the Pair.
    assert gate.gate('AA:BB') is False
    release.set()
    first.join(2.0)
    assert backend.pair_device.call_count == 1


def test_dual_devices_gate_independently():
    gate, backend = make_gate()
    backend.pair_device.side_effect = lambda mac: mac == 'AA:BB'
    assert gate.gate('AA:BB') is True   # left paired successfully
    assert gate.gate('CC:DD') is False  # right failed; left unaffected
    assert gate.gate('AA:BB') is True   # left still passable
    assert {c.args[0] for c in backend.pair_device.call_args_list} == {'AA:BB', 'CC:DD'}


def test_manual_pairing_workflow_keeps_precedence_and_no_duplicate_pair():
    gate, backend = make_gate()
    backend.manual_pairing = Mock()  # --manual-pairing workflow installed
    assert gate.gate('AA:BB') is True
    backend.pair_device.assert_not_called()  # the workflow owns pairing


def test_gate_without_pairing_capability_is_fail_closed():
    backend = Mock(spec=['connect', 'is_connected'])  # no pair_device, no pool
    gate, _ = make_gate(backend=backend)
    assert gate.gate('AA:BB') is False


# --- bluetoothctl pool gate ------------------------------------------------------------

def _pool_with_policy():
    from asha_manager.bluetooth.bluetoothctl.pool import BluetoothctlPool
    pool = BluetoothctlPool.__new__(BluetoothctlPool)
    pool.logger = Mock()
    from asha_manager.config.settings import DBusPairStateSettings
    pool._pair_state_policy = DBusPairStateSettings()
    pool._pop = Mock()
    pool._release = Mock()
    return pool


def test_pool_gate_paired_device_skips_pair():
    pool = _pool_with_policy()
    pool._hk = Mock(return_value=('Paired: yes\nBonded: yes', True))
    pool._release = Mock()
    assert pool.ensure_paired('AA:BB:CC:00:00:01') is True
    hk_cmds = [c.args[1] for c in pool._hk.call_args_list]
    assert all('pair ' not in c for c in hk_cmds)  # info only, no pair verb
    pool._hk.assert_called_once()


def test_pool_gate_unpaired_pairs_and_verifies():
    pool = _pool_with_policy()
    pool._hk = Mock(side_effect=[('', True), ('', True), ('Paired: yes', True)])
    pool._release = Mock()
    assert pool.ensure_paired('AA:BB:CC:00:00:01') is True
    assert pool._hk.call_count == 3  # info, pair, verify-info


def test_pool_gate_failed_pair_verification_refuses():
    pool = _pool_with_policy()
    pool._hk = Mock(side_effect=[('', True), ('', True), ('Paired: no', True)])
    pool._release = Mock()
    assert pool.ensure_paired('AA:BB:CC:00:00:01') is False


def test_pool_gate_unreadable_state_is_fail_closed():
    pool = _pool_with_policy()
    pool._hk = Mock(return_value=('', False))  # unresponsive info
    pool._release = Mock()
    assert pool.ensure_paired('AA:BB:CC:00:00:01') is False
    # No pair verb was issued for an unknown state under fail_closed.
    assert all('pair ' not in c.args[1] for c in pool._hk.call_args_list)


def test_pool_gate_fail_open_policy_pairs_despite_unknown_state():
    from asha_manager.config.settings import DBusPairStateSettings
    pool = _pool_with_policy()
    pool._pair_state_policy = DBusPairStateSettings(
        pair_unknown_state_policy=DBusPairStateSettings.FAIL_OPEN)
    pool._hk = Mock(side_effect=[('', False), ('', True), ('Paired: yes', True)])
    pool._release = Mock()
    assert pool.ensure_paired('AA:BB:CC:00:00:01') is True
    assert pool._hk.call_count == 3


def test_pool_gate_invalid_mac_refused():
    pool = _pool_with_policy()
    pool._hk = Mock()
    assert pool.ensure_paired('not a mac') is False
    pool._hk.assert_not_called()


# --- connector integration -------------------------------------------------------------

def _connector_with_gate(gate):
    owner = make_connector(_settings())
    owner.pair_gate = gate
    owner.logger = Mock()
    return owner


def test_connector_gated_path_issues_no_connect_when_pair_fails():
    gate, backend = make_gate()
    backend.pair_device.return_value = False
    owner = _connector_with_gate(gate)
    owner._run_connect_cmd = Mock(return_value='success')
    assert owner._connect_device('AA:BB', 'primary') is False
    owner._run_connect_cmd.assert_not_called()  # no connect issued


def test_connector_gated_path_connects_once_after_successful_pair():
    gate, backend = make_gate()
    backend.pair_device.return_value = True
    owner = _connector_with_gate(gate)
    owner._use_dbus = False
    owner._use_async = False
    owner._run_connect_cmd = Mock(return_value='Connection successful')
    owner._verify_connected = Mock(return_value=True)
    owner.backend.connect.return_value = True
    assert owner._connect_device('AA:BB', 'primary') is True
    backend.pair_device.assert_called_once_with('AA:BB')
    # Exactly one connect after the confirmed pairing.
    assert owner._run_connect_cmd.call_count == 1


def test_connector_default_behavior_unchanged_without_gate():
    owner = _connector_with_gate(None)
    owner._use_dbus = False
    owner._use_async = False
    owner._run_connect_cmd = Mock(return_value='Connection successful')
    owner._verify_connected = Mock(return_value=True)
    assert owner._connect_device('AA:BB', 'primary') is True
    owner._run_connect_cmd.assert_called_once()


# --- reconnection path ------------------------------------------------------------------

def test_secondary_reconnect_worker_cannot_bypass_the_gate():
    gate, backend = make_gate()
    backend.pair_device.return_value = False
    connects = []
    self = SimpleNamespace(
        pair_gate=gate, logger=Mock(), _use_dbus=False, backend=backend,
        _tls=SimpleNamespace(stop=None), _retry_delay=0,
        # Recording stubs for the paths the gate must (not) reach.
        _reconnect_via_bluetoothctl=lambda mac, retries: connects.append(mac) or True,
        _reconnect_via_dbus=lambda mac, retries: connects.append(mac) or True)
    assert rm.SecondaryReconnectionManager._reconnect_attempt(self, 'AA:BB', 2) is False
    assert connects == []  # no connect call happened

    backend.pair_device.return_value = True
    assert rm.SecondaryReconnectionManager._reconnect_attempt(self, 'AA:BB', 1) is True
    backend.pair_device.assert_called_with('AA:BB')
    assert connects == ['AA:BB']  # exactly one connect after the confirmed pairing


def test_secondary_reconnect_worker_without_gate_is_unchanged():
    connects = []
    self = SimpleNamespace(
        pair_gate=None, logger=Mock(), _use_dbus=False, backend=Mock(),
        _tls=SimpleNamespace(stop=None), _retry_delay=0,
        _reconnect_via_bluetoothctl=lambda mac, retries: connects.append(mac) or True,
        _reconnect_via_dbus=lambda mac, retries: connects.append(mac) or True)
    assert rm.SecondaryReconnectionManager._reconnect_attempt(self, 'AA:BB', 1) is True
    assert connects == ['AA:BB']
