"""REMOVAL.* independent BlueZ device-removal policies.

Covers the policy executor (bluetooth/removal_policy.py) and its integration
points: the connector's guarded failure-removal decision point (terminal
not-available classification vs retry exhaustion), the manager's
unexpected-disconnect path (including suppression of the secondary reconnect
for an intentionally removed device), the connector's dispatch gate, and the
shutdown barrier. All backend effects are mocks; no real BlueZ call happens.
"""
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.removal_policy import DeviceRemovalPolicy
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import DeviceRemovalSettings
from asha_manager.config.schema import CONFIG_SCHEMA

from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def make_policy(enabled=(), backend=None, devices=(), **overrides):
    values = {key: (key in enabled) for key in (
        'on_exit', 'on_asha_failure', 'on_connect_failure',
        'on_retry_exhausted', 'on_unexpected_disconnect')}
    values.update(overrides)
    settings = DeviceRemovalSettings(**values)
    backend = backend if backend is not None else Mock()
    device_manager = Mock()
    device_manager.list_connected.return_value = list(devices)
    return DeviceRemovalPolicy(settings, backend, device_manager, Mock())


# --- registered defaults and schema -------------------------------------------------

def test_all_removal_policies_default_disabled():
    settings = DeviceRemovalSettings()
    assert (settings.on_exit, settings.on_asha_failure, settings.on_connect_failure,
            settings.on_retry_exhausted, settings.on_unexpected_disconnect) == \
        (False, False, False, False, False)
    for key in ('ON_EXIT', 'ON_ASHA_FAILURE', 'ON_CONNECT_FAILURE',
                'ON_RETRY_EXHAUSTED', 'ON_UNEXPECTED_DISCONNECT'):
        assert DEFAULTS['REMOVAL'][key] is False
        assert CONFIG_SCHEMA[f'REMOVAL.{key}']['type'] is bool


@pytest.mark.parametrize('bad', [None, 'true', 1, ['ON_EXIT']])
def test_nonboolean_removal_settings_rejected(bad):
    with pytest.raises(ValueError, match='REMOVAL'):
        DeviceRemovalSettings(on_exit=bad)


def test_enabling_one_policy_leaves_the_others_disabled():
    policy = make_policy(enabled=('on_unexpected_disconnect',))
    assert policy.settings.on_unexpected_disconnect is True
    assert (policy.settings.on_exit, policy.settings.on_asha_failure,
            policy.settings.on_connect_failure, policy.settings.on_retry_exhausted) == \
        (False, False, False, False)


# --- executor: independence, identity, idempotency ----------------------------------

def test_disabled_policies_never_touch_the_backend():
    policy = make_policy()
    assert policy.remove_for_exit() == 0
    policy.remove_for_asha_failure()
    assert policy.remove_for_connection_failure('AA:BB', permanent=True) is False
    assert policy.remove_for_connection_failure('AA:BB', retry_exhausted=True) is False
    assert policy.remove_for_unexpected_disconnect('AA:BB') is False
    policy.backend.remove.assert_not_called()


def test_exit_removes_each_connected_device_individually():
    devices = [('AA:BB', 'Left', 'primary'), ('CC:DD', 'Right', 'secondary')]
    policy = make_policy(enabled=('on_exit',), devices=devices)
    assert policy.remove_for_exit() == 2
    assert {call.args[0] for call in policy.backend.remove.call_args_list} == \
        {'AA:BB', 'CC:DD'}
    assert policy.is_intentionally_removed('AA:BB')
    assert policy.is_intentionally_removed('CC:DD')


def test_exit_backend_failure_does_not_stop_the_other_device():
    devices = [('AA:BB', 'Left', 'primary'), ('CC:DD', 'Right', 'secondary')]
    backend = Mock()
    backend.remove.side_effect = [RuntimeError('dbus down'), None]
    policy = make_policy(enabled=('on_exit',), backend=backend, devices=devices)
    assert policy.remove_for_exit() == 1  # only the second device attempted+removed
    assert policy.backend.remove.call_count == 2
    assert policy.is_intentionally_removed('CC:DD')
    assert not policy.is_intentionally_removed('AA:BB')


def test_asha_failure_removes_the_whole_failed_session():
    devices = [('AA:BB', 'Left', 'primary'), ('CC:DD', 'Right', 'secondary')]
    policy = make_policy(enabled=('on_asha_failure',), devices=devices)
    assert policy.remove_for_asha_failure() == 2
    assert policy.backend.remove.call_count == 2


def test_connection_failure_policies_are_mutually_independent():
    backend = Mock()
    only_permanent = make_policy(enabled=('on_connect_failure',), backend=backend)
    assert only_permanent.remove_for_connection_failure(
        'AA:BB', permanent=True, retry_exhausted=True) is True
    assert only_permanent.remove_for_connection_failure(
        'CC:DD', permanent=False, retry_exhausted=True) is False
    assert backend.remove.call_count == 1

    backend = Mock()
    only_exhausted = make_policy(enabled=('on_retry_exhausted',), backend=backend)
    assert only_exhausted.remove_for_connection_failure(
        'AA:BB', permanent=True, retry_exhausted=True) is False
    assert only_exhausted.remove_for_connection_failure(
        'CC:DD', permanent=False, retry_exhausted=True) is True
    assert backend.remove.call_count == 1


def test_removal_is_idempotent_and_blank_mac_ignored():
    policy = make_policy(enabled=('on_unexpected_disconnect',))
    assert policy.remove_for_unexpected_disconnect('AA:BB') is True
    assert policy.remove_for_unexpected_disconnect('AA:BB') is False
    assert policy.backend.remove.call_count == 1
    assert policy.remove_for_unexpected_disconnect('') is False
    assert policy.remove_for_unexpected_disconnect(None) is False


def test_unexpected_disconnect_skips_already_removed_device():
    devices = [('AA:BB', 'Left', 'primary'), ('CC:DD', 'Right', 'secondary')]
    policy = make_policy(enabled=('on_exit', 'on_unexpected_disconnect'),
                         devices=devices)
    policy.remove_for_exit()
    count = policy.backend.remove.call_count
    assert policy.remove_for_unexpected_disconnect('AA:BB') is False
    assert policy.backend.remove.call_count == count


def test_shutdown_barrier_blocks_failure_paths_not_the_exit_path():
    policy = make_policy(enabled=('on_exit', 'on_unexpected_disconnect',
                                 'on_retry_exhausted'))
    policy.begin_shutdown()
    assert policy.remove_for_unexpected_disconnect('AA:BB') is False
    assert policy.remove_for_connection_failure('AA:BB', retry_exhausted=True) is False
    assert policy.backend.remove.call_count == 0
    # The exit policy IS the shutdown path and stays available.
    policy.device_manager.list_connected.return_value = [('AA:BB', 'L', 'primary')]
    assert policy.remove_for_exit() == 1
    assert policy.backend.remove.call_count == 1


def test_removal_marks_are_session_scoped():
    policy = make_policy(enabled=('on_unexpected_disconnect',))
    policy.remove_for_unexpected_disconnect('aa:bb')
    # Case-insensitive identity lookup (MAC identity, not string form).
    assert policy.is_intentionally_removed('AA:BB')
    snapshot = policy.removed_devices()
    assert snapshot['aa:bb']['policy'] == 'ON_UNEXPECTED_DISCONNECT'


# --- connector integration -----------------------------------------------------------

def _connector_with_policy(policy):
    owner = make_connector(_settings())
    owner._removal_policy = policy
    return owner


def test_connector_failure_point_consumes_retry_exhaustion_policy():
    backend = Mock()
    policy = make_policy(enabled=('on_retry_exhausted',), backend=backend)
    owner = _connector_with_policy(policy)
    owner._shutdown_pending = False
    owner._is_obsolete = Mock(return_value=False)
    owner._remove_failed_connection('AA:BB', None)
    backend.remove.assert_called_once_with('AA:BB')
    assert policy.is_intentionally_removed('AA:BB')


def test_connector_terminal_not_available_consumes_connect_failure_policy():
    backend = Mock()
    policy = make_policy(enabled=('on_retry_exhausted',), backend=backend)
    owner = _connector_with_policy(policy)
    owner._shutdown_pending = False
    owner._is_obsolete = Mock(return_value=False)
    # The sync attempt loop recorded the terminal classification.
    with owner._terminal_lock:
        owner._terminal_not_available.add('aa:bb')
    owner._remove_failed_connection('AA:BB', None)
    # ON_RETRY_EXHAUSTED must NOT fire for a permanent classification...
    backend.remove.assert_not_called()
    assert not policy.is_intentionally_removed('AA:BB')
    # ...and the consumed flag does not linger.
    assert 'aa:bb' not in owner._terminal_not_available

    backend2 = Mock()
    permanent_policy = make_policy(enabled=('on_connect_failure',), backend=backend2)
    owner2 = _connector_with_policy(permanent_policy)
    owner2._shutdown_pending = False
    owner2._is_obsolete = Mock(return_value=False)
    with owner2._terminal_lock:
        owner2._terminal_not_available.add('aa:bb')
    owner2._remove_failed_connection('AA:BB', None)
    backend2.remove.assert_called_once_with('AA:BB')


def test_connector_without_policy_keeps_existing_behavior():
    owner = _connector_with_policy(None)
    owner._shutdown_pending = False
    owner._is_obsolete = Mock(return_value=False)
    owner._remove_failed_connection('AA:BB', None)  # no raise, no effect
    owner.backend.remove.assert_not_called()


def test_connector_dispatch_gate_rejects_intentionally_removed():
    policy = make_policy(enabled=('on_unexpected_disconnect',))
    policy.remove_for_unexpected_disconnect('AA:BB')
    owner = _connector_with_policy(policy)
    reason = owner._reject_reason('AA:BB', 'Left Aid', 'primary')
    assert reason == 'intentionally removed this session (REMOVAL policy)'
    # Other devices are unaffected.
    assert owner._reject_reason('CC:DD', 'Right Aid', 'secondary') is None
    # Absent policy: no gate.
    owner2 = _connector_with_policy(None)
    assert owner2._reject_reason('AA:BB', 'Left Aid', 'primary') is None


# --- manager integration -------------------------------------------------------------

def test_manager_unexpected_disconnect_invokes_policy_and_suppresses_reconnect():
    from asha_manager.bluetooth.manager import BluetoothManager

    def dispatch(policy, reconn_enabled):
        """Call the real _on_device_disconnected with stubbed collaborators."""
        self = SimpleNamespace(
            removal_policy=policy,
            release_lost_device=Mock(),
            audio_combiner=Mock(),
            device_manager=Mock(),
            _connection_delay=Mock(),
            _reconn_secondary_enabled=reconn_enabled,
            _reconnect_manager=Mock(),
            _reconnect_flag=False,
            runtime=Mock(),
            logger=Mock(),
        )
        BluetoothManager._on_device_disconnected(
            self, SimpleNamespace(mac='AA:BB', device_name='Left', dtype='secondary'))
        return self

    policy = make_policy(enabled=('on_unexpected_disconnect',))
    mgr = dispatch(policy, reconn_enabled=True)
    assert policy.is_intentionally_removed('AA:BB')
    mgr._reconnect_manager.start.assert_not_called()

    # Without the removal policy, the secondary reconnect runs as before.
    mgr2 = dispatch(None, reconn_enabled=True)
    mgr2._reconnect_manager.start.assert_called_once_with('AA:BB', 'Left')


def test_removed_device_is_not_redispatched_through_scanner_gate():
    policy = make_policy(enabled=('on_unexpected_disconnect',))
    owner = _connector_with_policy(policy)
    policy.remove_for_unexpected_disconnect('AA:BB')
    assert owner._reject_reason('AA:BB', 'Left', 'primary') is not None
    assert owner._should_connect_device('AA:BB', 'Left', 'primary') is False
