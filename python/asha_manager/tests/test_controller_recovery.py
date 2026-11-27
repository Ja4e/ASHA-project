"""Opt-in controller recovery: counters, primary protection, transport, lifecycle."""
import json
import subprocess
import threading
from dataclasses import replace
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.controller import (
    ControllerRecovery, GnomeControllerTransport, RecoveryCancelled,
)
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import ControllerSettings


def config(data=None):
    return ConfigResolver(ConfigLoader({}, file_data=data or {}), DEFAULTS)


def recovery(**overrides):
    settings = replace(ControllerSettings(), restart_enabled=True, **overrides)
    transport = Mock()
    transport.primary_connected.return_value = False
    dm = Mock()
    dm.primary_count.return_value = 0
    return ControllerRecovery(settings, transport, dm, threading.Event(), Mock(),
                              pause=Mock(), resume=Mock())


def failures(controller, count=3, dtype='primary'):
    for _ in range(count):
        controller.result(dtype, False)


def test_both_features_default_off_and_no_io():
    settings = ControllerSettings.from_config(config())
    assert not settings.off_on_exit and not settings.restart_enabled
    assert settings.failure_threshold == 3 and settings.max_restarts == 0
    transport = Mock()
    controller = ControllerRecovery(settings, transport, Mock(), threading.Event(), Mock())
    failures(controller, 10)
    assert controller.poll() is False
    controller.shutdown()
    assert controller.failures == 0
    assert transport.mock_calls == []


@pytest.mark.parametrize('threshold', [1, 3, 5])
def test_threshold_and_unlimited_counter_reset(threshold):
    c = recovery(failure_threshold=threshold)
    for cycle in range(4):
        failures(c, threshold - 1)
        assert c.poll() is False
        failures(c, 1)
        assert c.poll() is True
        assert c.restarts == cycle + 1
        assert c.failures == 0 and not c.pending
    assert c.transport.restart.call_count == 4
    assert c.pause.call_count == c.resume.call_count == 4


@pytest.mark.parametrize('limit', [1, 2])
def test_configurable_session_restart_limit(limit):
    c = recovery(max_restarts=limit)
    for _ in range(limit):
        failures(c)
        assert c.poll() is True
    failures(c, 20)
    assert c.poll() is False
    assert c.transport.restart.call_count == limit


@pytest.mark.parametrize('primary_count', [0, 1, 2])
def test_secondary_failures_never_count_or_trigger(primary_count):
    c = recovery()
    c.device_manager.primary_count.return_value = primary_count
    failures(c, 30, 'secondary')
    assert c.failures == 0 and not c.pending
    assert not c.poll()
    c.transport.restart.assert_not_called()


def test_primary_success_clears_counter_secondary_success_does_not():
    c = recovery()
    failures(c, 2)
    c.result('secondary', True)
    assert c.failures == 2
    c.result('primary', True)
    assert c.failures == 0 and not c.pending
    failures(c, 2)
    assert not c.poll()


def test_primary_connected_protects_against_primary_failures_too():
    c = recovery()
    c.device_manager.primary_count.return_value = 1
    failures(c, 20)
    assert c.failures == 0
    assert not c.poll()
    c.transport.restart.assert_not_called()


def test_pending_cycle_cancelled_when_primary_connects_before_poll():
    c = recovery()
    failures(c)
    c.device_manager.primary_count.return_value = 1
    assert not c.poll()
    assert c.failures == 0 and not c.pending
    c.transport.primary_connected.assert_not_called()


@pytest.mark.parametrize('when', ['before_pause', 'after_pause', 'local_after_pause'])
def test_authoritative_and_late_primary_protection(when):
    c = recovery()
    if when == 'before_pause':
        c.transport.primary_connected.return_value = True
    elif when == 'after_pause':
        c.transport.primary_connected.side_effect = [False, True]
    else:
        c.pause.side_effect = lambda: setattr(c.device_manager.primary_count, 'return_value', 1)
    failures(c)
    assert not c.poll()
    c.transport.restart.assert_not_called()
    assert c.restarts == 0 and c.failures == 0
    if when != 'before_pause':
        c.resume.assert_called_once()


def test_cycle_waits_for_attempts_and_blocks_new_admission():
    c = recovery()
    with c.attempt() as allowed:
        assert allowed
        failures(c)
        assert not c.poll()
        with c.attempt() as another:
            assert not another
        assert c.active == 1
    assert c.active == 0
    def during_restart(_cancel):
        with c.attempt() as admitted:
            assert not admitted
    c.transport.restart.side_effect = during_restart
    assert c.poll()
    with c.attempt() as admitted:
        assert admitted


def test_inflight_primary_success_cancels_pending_recovery():
    c = recovery()
    with c.attempt():
        failures(c)
        assert not c.poll()
        c.result('primary', True)
    assert not c.poll()
    assert c.active == 0 and c.failures == 0


def test_attempt_exception_releases_admission():
    c = recovery()
    with pytest.raises(RuntimeError):
        with c.attempt():
            raise RuntimeError('controlled attempt exception')
    assert c.active == 0


@pytest.mark.parametrize('where', ['primary_connected', 'restart'])
def test_unobservable_or_failed_recovery_latches_no_retry(where):
    c = recovery()
    getattr(c.transport, where).side_effect = TimeoutError('uncertain')
    failures(c)
    assert not c.poll()
    assert c.faulted and not c.resetting
    previous = getattr(c.transport, where).call_count
    failures(c, 30)
    assert not c.poll()
    assert getattr(c.transport, where).call_count == previous
    c.logger.error.assert_called()


def test_shutdown_cancels_pending_cycle_and_exit_off_is_once():
    c = recovery(off_on_exit=True)
    failures(c)
    c.shutdown_event.set()
    assert not c.poll()
    c.begin_shutdown()
    failures(c, 10)
    c.shutdown()
    c.shutdown()
    assert c.failures == 0
    c.transport.restart.assert_not_called()
    c.transport.off.assert_called_once()


def test_exit_off_independent_of_restart_feature():
    c = recovery(off_on_exit=True)
    c.settings = replace(c.settings, restart_enabled=False)
    c.shutdown()
    c.transport.off.assert_called_once()
    c.transport.restart.assert_not_called()


def test_exit_off_error_is_reported_not_retried():
    c = recovery(off_on_exit=True)
    c.transport.off.side_effect = RuntimeError('no GNOME session')
    c.shutdown()
    c.shutdown()
    c.transport.off.assert_called_once()
    c.logger.error.assert_called_once()


class FakeBus:
    """busctl JSON shapes confirmed against a real dbus-daemon; no host radio I/O."""
    def __init__(self, auto_power=False):
        self.blocked = False
        self.powered = True
        self.auto_power = auto_power
        self.calls = []
        self.devices = {}

    def __call__(self, argv, **kwargs):
        self.calls.append((argv, kwargs))
        assert kwargs['check'] is True
        assert 0 < kwargs['timeout'] <= 5
        if argv[0] == 'gdbus':
            if 'BluetoothAirplaneMode' in argv:
                self.blocked = argv[-1] == '<true>'
                self.powered = False if self.blocked else self.auto_power
            elif 'Powered' in argv:
                self.powered = argv[-1] == '<true>'
            else:
                raise AssertionError(argv)
            return SimpleNamespace(stdout='()\n')
        if 'get-property' in argv:
            result = {'type': 'b', 'data': self.blocked}
        elif 'GetAll' in argv:
            state = 'off-blocked' if self.blocked else ('on' if self.powered else 'off')
            result = {'type': 'a{sv}', 'data': [{'Powered': {'type': 'b', 'data': self.powered},
                                               'PowerState': {'type': 's', 'data': state}}]}
        elif 'GetManagedObjects' in argv:
            result = {'type': 'a{oa{sa{sv}}}', 'data': [{'/org/bluez/hci0': {'org.bluez.Adapter1': {}}, **self.devices}]}
        else:
            raise AssertionError(argv)
        return SimpleNamespace(stdout=json.dumps(result))


class FakeRadio:
    """Independent kernel observer; existing command tests model successful propagation."""
    def __init__(self):
        self.soft = False
        self.hard = False
        self.writes = []
        self.observations = []
        self.closed = False

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.closed = True

    def snapshot(self, deadline, cancel=None):
        from asha_manager.bluetooth.rfkill import Radio, check_cancel
        check_cancel(cancel)
        self.observations.append((self.soft, self.hard))
        return (Radio(7, self.soft, self.hard),)

    def wait_for(self, blocked, deadline, poll_interval, cancel=None, enabling=False):
        from asha_manager.bluetooth.rfkill import check_cancel, require_no_hard_block
        check_cancel(cancel)
        radios = self.snapshot(deadline, cancel)
        if enabling or not blocked:
            require_no_hard_block(radios)
        if self.soft != blocked:
            raise TimeoutError('Kernel rfkill state unconfirmed')
        return radios

    def set_blocked(self, blocked, deadline, cancel=None):
        from asha_manager.bluetooth.rfkill import check_cancel, require_no_hard_block
        check_cancel(cancel)
        if not blocked:
            require_no_hard_block(self.snapshot(deadline, cancel))
        self.writes.append(blocked)
        self.soft = blocked


def transport(bus=None, **settings):
    # Existing GNOME mutation assertions remain unchanged. Supply the NEW
    # authoritative kernel observer explicitly; never open the host rfkill.
    radio = FakeRadio()
    runner = bus or FakeBus()
    def run(argv, **kwargs):
        result = runner(argv, **kwargs)
        if argv[0] == 'gdbus' and 'BluetoothAirplaneMode' in argv:
            radio.soft = argv[-1] == '<true>'
        return result
    return GnomeControllerTransport(config({'APP': {'PRIMARY_DEVICES': ['Primary']}}),
                                    replace(ControllerSettings(), **settings), runner=run,
                                    rfkill_factory=lambda **kw: radio)


@pytest.mark.parametrize('auto_power', [False, True])
def test_transport_exact_gnome_off_on_with_conditional_explicit_power(auto_power):
    bus = FakeBus(auto_power)
    t = transport(bus, restart_enabled=True)
    t.restart(threading.Event())
    mutations = [argv for argv, _ in bus.calls if argv[0] == 'gdbus']
    assert mutations[0] == ['gdbus', 'call', '--session', '--dest', t.SERVICE,
                            '--object-path', t.PATH, '--method', t.PROPERTIES + '.Set',
                            t.SERVICE, 'BluetoothAirplaneMode', '<true>']
    assert mutations[1] == mutations[0][:-1] + ['<false>']
    assert len(mutations) == (2 if auto_power else 3)
    if not auto_power:
        assert mutations[2] == ['gdbus', 'call', '--system', '--dest', 'org.bluez',
                                '--object-path', '/org/bluez/hci0', '--method', t.PROPERTIES + '.Set',
                                'org.bluez.Adapter1', 'Powered', '<true>']
    assert bus.powered and not bus.blocked
    assert all('systemctl' not in argv and 'RemoveDevice' not in argv for argv, _ in bus.calls)


def test_transport_exit_confirms_off_without_power_false_or_on():
    bus = FakeBus()
    transport(bus, off_on_exit=True).off()
    mutations = [argv for argv, _ in bus.calls if argv[0] == 'gdbus']
    assert len(mutations) == 1
    assert mutations[0][-2:] == ['BluetoothAirplaneMode', '<true>']
    assert bus.blocked and not bus.powered


@pytest.mark.parametrize('connected,name,expected', [(False, 'Primary aid', False),
                                                     (True, 'Primary aid', True),
                                                     (True, 'Secondary aid', False)])
def test_transport_authoritative_guard_checks_other_adapters(connected, name, expected):
    bus = FakeBus()
    bus.devices['/org/bluez/hci1/dev_AA'] = {'org.bluez.Device1': {
        'Connected': {'type': 'b', 'data': connected}, 'Name': {'type': 's', 'data': name}}}
    assert transport(bus).primary_connected() is expected


def test_unknown_connected_device_identity_refuses_cycle():
    bus = FakeBus()
    bus.devices['/org/bluez/hci0/dev_AA'] = {'org.bluez.Device1': {
        'Connected': {'type': 'b', 'data': True}}}
    with pytest.raises(RuntimeError, match='Name'):
        transport(bus).primary_connected()


def test_malformed_busctl_json_refuses_cycle():
    with pytest.raises(RuntimeError, match='signature'):
        transport(lambda *a, **k: SimpleNamespace(stdout='{"type":"s","data":"unknown"}')).primary_connected()


def test_mutation_timeout_is_not_retried():
    runner = Mock(side_effect=subprocess.TimeoutExpired('gdbus', 5))
    with pytest.raises(subprocess.TimeoutExpired):
        transport(runner).restart(threading.Event())
    assert runner.call_count == 1


@pytest.mark.parametrize('off_on_exit', [False, True])
def test_shutdown_during_block_cancels_cycle_without_power_on(off_on_exit):
    bus = FakeBus()
    cancel = threading.Event()
    def run(argv, **kwargs):
        result = bus(argv, **kwargs)
        if argv[0] == 'gdbus' and argv[-1] == '<true>':
            cancel.set()
        return result
    with pytest.raises(RecoveryCancelled):
        transport(run, off_on_exit=off_on_exit).restart(cancel)
    mutations = [argv for argv, _ in bus.calls if argv[0] == 'gdbus']
    assert len(mutations) == (1 if off_on_exit else 2)
    assert all('Powered' not in argv for argv in mutations)
    assert bus.blocked is off_on_exit


@pytest.mark.parametrize('key,value', [('FAILURE_THRESHOLD', 0), ('FAILURE_THRESHOLD', -1),
                                      ('MAX_RESTARTS', -1), ('COMMAND_TIMEOUT', 'nan'),
                                      ('STATE_TIMEOUT', 0), ('POLL_INTERVAL', -1)])
def test_invalid_controller_configuration_rejected(key, value):
    errors = ConfigValidator.validate(config({'CONTROLLER': {key: value}}), CONFIG_SCHEMA)
    assert any('CONTROLLER.' + key in e for e in errors)


def test_connector_counts_actual_attempt_only_and_respects_pending_gate():
    import test_spawn_gap_timing as spawn
    case = spawn.TestSpawnGapTiming()
    try:
        case.setUp()
        backend = spawn._ScriptedBackend([])
        conn, manager, logger = spawn._make_connector(backend, add_cleanup=case.addCleanup)
        case.addCleanup(conn._post_connect_executor.shutdown, wait=True, cancel_futures=True)
        case.addCleanup(conn.close)
        conn.device_manager.primary_count = lambda: len(conn.device_manager._connected)
        c = recovery()
        c.device_manager = conn.device_manager
        conn.controller_recovery = c
        with patch.object(conn, '_connect_device', return_value=False) as connect:
            assert not conn.handle_device_found('invalid', spawn.NAME)
            assert c.failures == 0
            for _ in range(3):
                assert not conn.handle_device_found(spawn.MAC, spawn.NAME)
            assert c.failures == 3 and c.pending
            assert not conn.handle_device_found(spawn.MAC, spawn.NAME)
            assert connect.call_count == 3
            assert c.active == 0
        assert c.poll()
        assert c.failures == 0
    finally:
        case.doCleanups()


def test_controller_pause_resume_retains_asha_and_agent():
    from asha_manager.bluetooth.manager import BluetoothManager
    manager = Mock()
    manager._disable_advert = False
    BluetoothManager.pause_controller_discovery(manager)
    BluetoothManager.resume_controller_discovery(manager)
    manager.scanner.stop.assert_called_once_with(permanent=False)
    manager.scanner.start.assert_called_once()
    manager.stop_advertising.assert_called_once()
    manager.start_advertising.assert_called_once()
    assert manager.asha_monitor.mock_calls == []
    assert manager.dbus_lifecycle.mock_calls == []
    assert manager.backend.mock_calls == []


def test_partial_restart_does_not_invoke_exit_block():
    from asha_manager.app.application import Application
    app = Mock()
    Application._partial_restart(app)
    app.bluetooth.controller_recovery.shutdown.assert_not_called()
    assert app.bluetooth._in_partial_restart is False


def test_terminal_application_shutdown_blocks_after_service_teardown():
    # Real Application instance: shutdown() delegates the teardown body to
    # _shutdown_sequence, which only resolves on a real object -- a bare
    # Mock self would silently no-op the sequence (class-MRO lookup).
    from test_application_runtime_settings import make
    _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 0}})
    order = []
    app.bluetooth.controller_recovery = Mock()
    app.services.shutdown.side_effect = lambda **kw: order.append('services')
    app.bluetooth.controller_recovery.shutdown.side_effect = lambda: order.append('controller-off')
    with patch('asha_manager.app.application.log_snapshot'), patch('asha_manager.app.application.save_latencies_to_config'):
        app.shutdown()
        app.shutdown()
    assert order == ['services', 'controller-off']
    objects['lock'].release.assert_called_once_with(remove_state=True)


def test_terminal_application_shutdown_still_blocks_if_service_teardown_raises():
    from test_application_runtime_settings import make
    _cfg, app, objects = make({"APP": {"SHUTDOWN_WATCHDOG_TIMEOUT": 0}})
    order = []
    app.bluetooth.controller_recovery = Mock()
    app.services.shutdown.side_effect = RuntimeError('controlled teardown failure')
    app.bluetooth.controller_recovery.shutdown.side_effect = lambda: order.append('controller-off')
    with patch('asha_manager.app.application.log_snapshot'), patch('asha_manager.app.application.save_latencies_to_config'):
        with pytest.raises(RuntimeError, match='controlled teardown'):
            app.shutdown()
    app.bluetooth.controller_recovery.shutdown.assert_called_once()
    assert order == ['controller-off']
    # Failed teardown stays resumable: the done flag latches only on
    # completion, so a later caller re-runs the remaining idempotent steps.
    assert app._shutdown_done is False
    app.services.shutdown.side_effect = lambda **kw: order.append('services')
    app.shutdown()
    assert order == ['controller-off', 'services', 'controller-off']
    assert app._shutdown_done is True


class SelectionBus(FakeBus):
    def __init__(self, available=True):
        super().__init__()
        self.available = available
        self.property_reply = None

    def __call__(self, argv, **kwargs):
        if 'NameHasOwner' in argv:
            self.calls.append((argv, kwargs))
            assert '--auto-start=no' in argv
            assert 0 < kwargs['timeout'] <= 5
            return SimpleNamespace(stdout=json.dumps({'type': 'b', 'data': [self.available]}))
        if 'get-property' in argv and self.property_reply is not None:
            self.calls.append((argv, kwargs))
            return SimpleNamespace(stdout=self.property_reply)
        return super().__call__(argv, **kwargs)


def selected_transport(available=True, reflect_gnome=True, *, radio=None, bus=None, **settings):
    from asha_manager.bluetooth.controller import select_controller_transport
    radio = radio or FakeRadio()
    bus = bus or SelectionBus(available)
    def run(argv, **kwargs):
        result = bus(argv, **kwargs)
        if reflect_gnome and argv[0] == 'gdbus' and 'BluetoothAirplaneMode' in argv:
            radio.soft = bus.blocked
        return result
    original_set = radio.set_blocked
    def kernel_set(blocked, deadline, cancel=None):
        original_set(blocked, deadline, cancel)
        bus.blocked = blocked
        bus.powered = False if blocked else bus.auto_power
    radio.set_blocked = kernel_set
    factory = Mock(return_value=radio)
    t = select_controller_transport(config({'APP': {'PRIMARY_DEVICES': ['Primary']}}),
        replace(ControllerSettings(), restart_enabled=True, **settings), runner=run,
        rfkill_factory=factory, logger=Mock())
    return t, bus, radio, factory


@pytest.mark.parametrize('desktop', ['GNOME', 'ubuntu:GNOME', 'KDE', 'XFCE', 'sway', 'Hyprland', '', 'unknown'])
@pytest.mark.parametrize('available', [False, True])
def test_selection_uses_service_not_desktop_environment(monkeypatch, desktop, available):
    from asha_manager.bluetooth.controller import KernelRfkillTransport
    monkeypatch.setenv('XDG_CURRENT_DESKTOP', desktop)
    t, bus, radio, factory = selected_transport(available)
    assert isinstance(t, GnomeControllerTransport if available else KernelRfkillTransport)
    factory.assert_not_called()
    assert not radio.writes
    assert all(argv[0] == 'busctl' for argv, _ in bus.calls)
    assert len(bus.calls) == (2 if available else 1)
    # A changing desktop or disappearing service does not reselect mid-operation.
    bus.available = not available
    t.restart(threading.Event())
    assert sum('NameHasOwner' in argv for argv, _ in bus.calls) == 1
    factory.assert_called_once_with(writable=not available)
    assert radio.closed
    mutations = [argv for argv, _ in bus.calls if 'BluetoothAirplaneMode' in argv and argv[0] == 'gdbus']
    assert len(mutations) == (2 if available else 0)
    assert radio.writes == ([] if available else [True, False])
    assert bus.powered and not radio.soft


@pytest.mark.parametrize('reply', ['{}', '{"type":"s","data":"false"}',
                                  '{"type":"b","data":null}', 'not json'])
def test_name_owner_without_readable_boolean_interface_uses_kernel(reply):
    from asha_manager.bluetooth.controller import KernelRfkillTransport
    bus = SelectionBus(); bus.property_reply = reply
    t, bus, radio, factory = selected_transport(bus=bus)
    assert isinstance(t, KernelRfkillTransport)
    assert not radio.writes
    factory.assert_not_called()


@pytest.mark.parametrize('error', [FileNotFoundError('busctl'), subprocess.TimeoutExpired('busctl', 5),
                                 subprocess.CalledProcessError(1, 'busctl', stderr='no session bus')])
def test_failed_availability_probe_selects_kernel_before_mutation(error):
    from asha_manager.bluetooth.controller import select_controller_transport, KernelRfkillTransport
    runner = Mock(side_effect=error); factory = Mock()
    t = select_controller_transport(config(), replace(ControllerSettings(), off_on_exit=True),
                                    runner=runner, rfkill_factory=factory)
    assert isinstance(t, KernelRfkillTransport)
    assert runner.call_count == 1
    factory.assert_not_called()


def test_disabled_selector_performs_no_io():
    from asha_manager.bluetooth.controller import select_controller_transport
    runner = Mock(); factory = Mock()
    select_controller_transport(config(), ControllerSettings(), runner=runner, rfkill_factory=factory)
    runner.assert_not_called(); factory.assert_not_called()


@pytest.mark.parametrize('operation', ['off', 'restart'])
def test_gnome_property_write_is_not_authoritative(operation):
    t, bus, radio, factory = selected_transport(reflect_gnome=False)
    with pytest.raises(TimeoutError, match='Kernel rfkill'):
        t.off() if operation == 'off' else t.restart(threading.Event())
    assert bus.blocked  # GNOME reports the requested value
    assert not radio.soft  # kernel does NOT confirm it
    assert not radio.writes  # no fallback kernel mutation
    assert len([a for a, _ in bus.calls if a[0] == 'gdbus']) == 1
    assert not any('GetAll' in a for a, _ in bus.calls)  # no BlueZ off assertion yet
    assert radio.closed


@pytest.mark.parametrize('available', [False, True])
@pytest.mark.parametrize('soft', [False, True])
def test_hard_block_stops_before_any_radio_or_power_mutation(available, soft):
    from asha_manager.bluetooth.rfkill import RfkillHardBlocked
    radio = FakeRadio(); radio.hard = True; radio.soft = soft
    t, bus, radio, factory = selected_transport(available, radio=radio)
    with pytest.raises(RfkillHardBlocked, match='cannot be overridden'):
        t.restart(threading.Event())
    assert not radio.writes
    assert not any(a[0] == 'gdbus' for a, _ in bus.calls)
    assert radio.closed


@pytest.mark.parametrize('available', [False, True])
def test_explicit_off_confirms_both_soft_and_hard_block_without_unblocking(available):
    radio = FakeRadio(); radio.hard = True
    t, bus, radio, factory = selected_transport(available, radio=radio)
    t.off()
    assert radio.hard and radio.soft
    assert not bus.powered
    assert not any('Powered' in a for a, _ in bus.calls)


@pytest.mark.parametrize('available', [False, True])
def test_kernel_unblock_does_not_mean_bluez_powered_on(available):
    t, bus, radio, factory = selected_transport(available)
    original = t._adapter_properties
    def properties(deadline=None):
        # Observe radio-unblocked/adapter-off as a legitimate intermediate state.
        value = original(deadline)
        if not radio.soft and not value[0]:
            assert not any('Powered' in a for a, _ in bus.calls)
        return value
    t._adapter_properties = properties
    t.restart(threading.Event())
    powers = [a for a, _ in bus.calls if 'Powered' in a]
    assert len(powers) == 1 and powers[0][-1] == '<true>'
    assert bus.powered and not radio.soft


@pytest.mark.parametrize('available', [False, True])
def test_unblock_not_confirmed_prevents_bluez_power_on(available):
    t, bus, radio, factory = selected_transport(available)
    wait = radio.wait_for
    def refusing_wait(blocked, *args, **kwargs):
        if not blocked:
            radio.soft = True
        return wait(blocked, *args, **kwargs)
    radio.wait_for = refusing_wait
    with pytest.raises(TimeoutError):
        t.restart(threading.Event())
    assert not any('Powered' in a for a, _ in bus.calls)
    assert radio.writes == ([] if available else [True, False])


@pytest.mark.parametrize('available', [False, True])
def test_hard_block_arriving_during_bluez_read_prevents_power_set(available):
    from asha_manager.bluetooth.rfkill import RfkillHardBlocked
    t, bus, radio, factory = selected_transport(available)
    original = t._adapter_properties
    def properties(deadline=None):
        value = original(deadline)
        if not radio.soft:
            radio.hard = True
        return value
    t._adapter_properties = properties
    with pytest.raises(RfkillHardBlocked):
        t.restart(threading.Event())
    assert not any('Powered' in a for a, _ in bus.calls)


@pytest.mark.parametrize('available', [False, True])
def test_bluez_power_true_is_not_enough_if_kernel_reblocked(available):
    t, bus, radio, factory = selected_transport(available)
    original = t._runner
    def run(argv, **kwargs):
        result = original(argv, **kwargs)
        if 'Powered' in argv:
            radio.soft = True
        return result
    t._runner = run
    # No real waiting required: force the bounded adapter-confirmation deadline.
    t.settings = replace(t.settings, state_timeout=.01, poll_interval=.001)
    with pytest.raises(TimeoutError, match='BlueZ adapter'):
        t.restart(threading.Event())
    assert bus.powered and radio.soft
    assert len([a for a, _ in bus.calls if 'Powered' in a]) == 1


@pytest.mark.parametrize('available', [False, True])
@pytest.mark.parametrize('failure', ['permission', 'unavailable'])
def test_unobservable_kernel_aborts_without_radio_mutation(available, failure):
    from asha_manager.bluetooth.rfkill import RfkillPermissionError, RfkillUnavailable
    t, bus, radio, factory = selected_transport(available)
    error = RfkillPermissionError('permission denied') if failure == 'permission' else RfkillUnavailable('no rfkill')
    factory.side_effect = error
    with pytest.raises(type(error)):
        t.restart(threading.Event())
    assert not any(a[0] == 'gdbus' for a, _ in bus.calls)
    assert not radio.writes


def test_uncertain_gnome_mutation_never_falls_back_to_kernel():
    t, bus, radio, factory = selected_transport()
    original = t._runner
    def run(argv, **kwargs):
        if argv[0] == 'gdbus':
            bus.calls.append((argv, kwargs))
            raise subprocess.TimeoutExpired('gdbus', 5)
        return original(argv, **kwargs)
    t._runner = run
    with pytest.raises(subprocess.TimeoutExpired):
        t.restart(threading.Event())
    assert not radio.writes
    assert len([a for a, _ in bus.calls if a[0] == 'gdbus']) == 1
    assert radio.closed


def test_kernel_write_failure_never_tries_gnome_or_power():
    from asha_manager.bluetooth.rfkill import RfkillWriteUncertain
    t, bus, radio, factory = selected_transport(False)
    radio.set_blocked = Mock(side_effect=RfkillWriteUncertain('uncertain'))
    with pytest.raises(RfkillWriteUncertain):
        t.restart(threading.Event())
    radio.set_blocked.assert_called_once()
    assert not any(a[0] == 'gdbus' for a, _ in bus.calls)


@pytest.mark.parametrize('available', [False, True])
def test_hard_block_failure_keeps_existing_recovery_fault_policy(available):
    t, bus, radio, factory = selected_transport(available)
    radio.hard = True
    c = recovery(); c.transport = t
    failures(c)
    assert not c.poll()
    assert c.faulted
    failures(c, 9)
    assert not c.poll()
    factory.assert_called_once()
    c.resume.assert_called_once()
    assert not radio.writes


@pytest.mark.parametrize('off_on_exit', [False, True])
def test_kernel_cancellation_preserves_single_compensating_unblock(off_on_exit):
    t, bus, radio, factory = selected_transport(False, off_on_exit=off_on_exit)
    cancel = threading.Event()
    original = radio.set_blocked
    def blocking(value, deadline, token=None):
        original(value, deadline, token)
        if value:
            cancel.set()
    radio.set_blocked = blocking
    with pytest.raises(RecoveryCancelled):
        t.restart(cancel)
    assert radio.writes == ([True] if off_on_exit else [True, False])
    assert not any('Powered' in a for a, _ in bus.calls)


def test_gnome_write_needs_only_read_access_to_kernel_observer():
    t, bus, radio, factory = selected_transport()
    radio.set_blocked = Mock(side_effect=AssertionError('must not mutate kernel directly'))
    t.off()
    factory.assert_called_once_with(writable=False)
    radio.set_blocked.assert_not_called()


@pytest.mark.parametrize('available', [False, True])
def test_selected_transport_end_to_end_with_real_rfkill_parser_and_mocked_device(monkeypatch, available):
    """Exercise actual selector + transport + binary event parser, not FakeRadio."""
    from test_rfkill import Device, event
    from asha_manager.bluetooth import rfkill as rf
    from asha_manager.bluetooth.controller import select_controller_transport
    device = Device(monkeypatch, [event(7)])
    bus = SelectionBus(available)
    trace = []
    def update_kernel(blocked):
        # Device replacement exercises DEL/ADD across the OFF/ON sequence.
        device.events.extend([event(7, operation=1), event(9, soft=int(blocked))])
        bus.blocked = blocked
        bus.powered = False
    def runner(argv, **kwargs):
        trace.append(('bus', tuple(argv)))
        if 'Powered' in argv:
            assert not bus.blocked
            assert not device.events  # unblock event already consumed/verified
        result = bus(argv, **kwargs)
        if argv[0] == 'gdbus' and 'BluetoothAirplaneMode' in argv:
            update_kernel(argv[-1] == '<true>')
        return result
    original_write = device.api.write
    def write(fd, data):
        trace.append(('kernel-write', data))
        result = original_write(fd, data)
        _, kind, operation, soft, hard = rf.EVENT.unpack(data)
        assert kind == 2 and operation == 3 and hard == 0
        update_kernel(bool(soft))
        return result
    device.api.write = write
    t = select_controller_transport(config({'APP': {'PRIMARY_DEVICES': ['Primary']}}),
        replace(ControllerSettings(), restart_enabled=True), runner=runner)
    device.open.assert_not_called()
    t.restart(threading.Event())
    assert bus.powered and not bus.blocked
    assert len(device.writes) == (0 if available else 2)
    device.close.assert_called_once_with(42)
    assert 'NameHasOwner' in trace[0][1]
    assert ('get-property' in trace[1][1]) if available else trace[1][0] == 'kernel-write'


@pytest.mark.parametrize('available', [False, True])
def test_real_kernel_permission_denial_cannot_reach_mutation(monkeypatch, available):
    from test_rfkill import Device
    from asha_manager.bluetooth import rfkill as rf
    from asha_manager.bluetooth.controller import select_controller_transport
    device = Device(monkeypatch)
    device.open.side_effect = PermissionError('test permission denial')
    bus = SelectionBus(available)
    t = select_controller_transport(config(), replace(ControllerSettings(), off_on_exit=True), runner=bus)
    with pytest.raises(rf.RfkillPermissionError, match='permission denied'):
        t.off()
    assert not device.writes
    assert all(a[0] == 'busctl' for a, _ in bus.calls)

