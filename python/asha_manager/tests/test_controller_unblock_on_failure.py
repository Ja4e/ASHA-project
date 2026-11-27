"""CONTROLLER.UNBLOCK_ON_FAILURE: one compensating unblock after a failed recovery.

A recovery that already requested the Bluetooth-wide soft block and then fails or cannot
confirm the next step used to leave Bluetooth blocked for the rest of the run.  With the
option on, the transport makes exactly one compensating unblock request: only while a
radio is still soft-blocked, never past a hard block, never repeated, and never after an
unblock was already requested.  Off (the default) keeps the previous behaviour exactly.
"""
import threading
from dataclasses import fields, replace
from unittest.mock import Mock, patch

import pytest
from test_controller_recovery import FakeRadio, config, failures, recovery, selected_transport

from asha_manager.bluetooth.controller import RecoveryCancelled
from asha_manager.bluetooth.rfkill import RfkillHardBlocked, RfkillWriteUncertain
from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import ControllerSettings


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def requests(transport, bus, radio, available):
    """The Bluetooth block states requested so far, in order (True = block)."""
    if available:                                   # GNOME: the airplane-mode property writes
        return [argv[-1] == '<true>' for argv, _ in bus.calls
                if argv[0] == 'gdbus' and 'BluetoothAirplaneMode' in argv]
    return list(radio.writes)                       # kernel: /dev/rfkill writes


def block_confirmation_fails(radio):
    """The block request is submitted (and takes effect) but its confirmation times out."""
    def unconfirmed(*args, **kwargs):
        raise TimeoutError('Kernel rfkill state unconfirmed')
    radio.wait_for = unconfirmed


def make(available, flag, **kwargs):
    t, bus, radio, factory = selected_transport(available, unblock_on_failure=flag, **kwargs)
    return t, bus, radio, factory


# ------------------------------------------------------------------ the setting itself

def test_registered_default_is_off_and_documented_as_a_boolean():
    assert DEFAULTS['CONTROLLER']['UNBLOCK_ON_FAILURE'] is False
    assert CONFIG_SCHEMA['CONTROLLER.UNBLOCK_ON_FAILURE'] == {'type': bool}
    assert ControllerSettings().unblock_on_failure is False
    assert 'unblock_on_failure' in {f.name for f in fields(ControllerSettings)}


@pytest.mark.parametrize('value', [True, False])
def test_configuration_file_value_reaches_the_frozen_settings(value):
    cfg = config({'CONTROLLER': {'UNBLOCK_ON_FAILURE': value}})
    assert ControllerSettings.from_config(cfg).unblock_on_failure is value


@pytest.mark.parametrize('bad', ['maybe', 'nan', [], {}])
def test_values_that_cannot_be_coerced_to_a_boolean_are_reported(bad):
    cfg = config({'CONTROLLER': {'UNBLOCK_ON_FAILURE': bad}})
    assert any('CONTROLLER.UNBLOCK_ON_FAILURE' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


@pytest.mark.parametrize('bad', ['yes', 'true', 1, 0, None, []])
def test_the_frozen_settings_only_accept_a_real_boolean(bad):
    with pytest.raises(ValueError):
        replace(ControllerSettings(), unblock_on_failure=bad)


def test_command_line_flag_and_environment_variable_exist_and_resolve():
    parser = build_cli_parser()
    assert parser.parse_args(['--controller-unblock-on-failure']).controller_unblock_on_failure is True
    assert parser.parse_args(['--no-controller-unblock-on-failure']).controller_unblock_on_failure is False
    with patch.dict('os.environ', {'ASHA_CONTROLLER_UNBLOCK_ON_FAILURE': 'true'}):
        assert config().get('CONTROLLER.UNBLOCK_ON_FAILURE', bool, False,
                            env_key='ASHA_CONTROLLER_UNBLOCK_ON_FAILURE') is True


# --------------------------------------------------- off (default): behaviour unchanged

@pytest.mark.parametrize('available', [False, True])
def test_default_leaves_bluetooth_blocked_after_a_failed_confirmation(available):
    t, bus, radio, factory = make(available, False)
    block_confirmation_fails(radio)
    with pytest.raises(TimeoutError):
        t.restart(threading.Event())
    assert requests(t, bus, radio, available) == [True]        # blocked, and never unblocked
    assert radio.soft
    factory.assert_called_once()                               # no second handle was opened


# ---------------------------------------------------------------- on: one compensation

@pytest.mark.parametrize('available', [False, True])
def test_failed_confirmation_after_the_block_gets_exactly_one_unblock(available):
    t, bus, radio, factory = make(available, True)
    t.logger = Mock()
    block_confirmation_fails(radio)
    with pytest.raises(TimeoutError, match='unconfirmed'):         # the recovery error is what propagates
        t.restart(threading.Event())
    assert requests(t, bus, radio, available) == [True, False]
    assert not radio.soft
    assert not any('Powered' in argv for argv, _ in bus.calls)     # and no BlueZ power command
    assert factory.call_count == 2                                 # the failed cycle's handle, then a fresh one
    t.logger.warning.assert_called_once()
    assert 'compensating unblock request' in t.logger.warning.call_args.args[0]


@pytest.mark.parametrize('available', [False, True])
def test_failure_before_the_block_request_writes_nothing(available):
    t, bus, radio, factory = make(available, True)
    radio.hard = True                                              # refused before any write
    with pytest.raises(RfkillHardBlocked):
        t.restart(threading.Event())
    assert requests(t, bus, radio, available) == []
    factory.assert_called_once()


@pytest.mark.parametrize('available', [False, True])
def test_a_hard_block_arriving_after_the_block_is_never_overridden(available):
    t, bus, radio, factory = make(available, True)
    t.logger = Mock()
    if available:                                   # GNOME: the property write succeeds, then the kernel reports a hard block
        run = t._runner

        def run_then_hard(argv, **kwargs):
            result = run(argv, **kwargs)
            if argv[0] == 'gdbus' and argv[-1] == '<true>' and 'BluetoothAirplaneMode' in argv:
                radio.hard = True
            return result

        t._runner = run_then_hard
    else:
        kernel_set = radio.set_blocked

        def set_then_hard(blocked, deadline, cancel=None):
            kernel_set(blocked, deadline, cancel)
            if blocked:
                radio.hard = True

        radio.set_blocked = set_then_hard
    with pytest.raises(RfkillHardBlocked):
        t.restart(threading.Event())
    assert requests(t, bus, radio, available) == [True]            # the hard block stops the compensation
    assert radio.hard and radio.soft
    t.logger.error.assert_called_once()
    assert 'compensating unblock failed' in t.logger.error.call_args.args[0]


def test_a_block_that_never_took_effect_needs_no_compensating_write():
    t, bus, radio, factory = make(False, True)
    t.logger = Mock()
    writes = []
    radio.set_blocked = lambda blocked, deadline, cancel=None: writes.append(blocked)   # accepted, no effect
    with pytest.raises(TimeoutError):
        t.restart(threading.Event())
    assert writes == [True] and not radio.soft                     # nothing is blocked, so nothing is unblocked
    assert any('not needed' in c.args[0] for c in t.logger.info.call_args_list)


@pytest.mark.parametrize('available', [False, True])
def test_a_failure_after_the_unblock_was_requested_is_not_compensated(available):
    t, bus, radio, factory = make(available, True)
    wait = radio.wait_for

    def refusing_wait(blocked, *args, **kwargs):
        if not blocked:
            radio.soft = True                                      # the unblock never lands
        return wait(blocked, *args, **kwargs)

    radio.wait_for = refusing_wait
    with pytest.raises(TimeoutError):
        t.restart(threading.Event())
    assert requests(t, bus, radio, available) == [True, False]     # one unblock request, never a second
    assert not any('Powered' in argv for argv, _ in bus.calls)
    factory.assert_called_once()


def test_the_power_on_is_never_retried_after_it_fails():
    t, bus, radio, factory = make(True, True)
    original = t._runner

    def run(argv, **kwargs):
        if 'Powered' in argv:
            raise RuntimeError('Set Powered refused')
        return original(argv, **kwargs)

    t._runner = run
    with pytest.raises(RuntimeError, match='Set Powered refused'):
        t.restart(threading.Event())
    assert requests(t, bus, radio, True) == [True, False]
    factory.assert_called_once()


def test_a_failing_compensation_never_replaces_the_recovery_error_and_is_not_retried():
    t, bus, radio, factory = make(False, True)
    t.logger = Mock()
    block_confirmation_fails(radio)
    original = radio.set_blocked
    calls = []

    def flaky(blocked, deadline, cancel=None):
        calls.append(blocked)
        if not blocked:
            raise RfkillWriteUncertain('uncertain')
        return original(blocked, deadline, cancel)

    radio.set_blocked = flaky
    with pytest.raises(TimeoutError):                              # not RfkillWriteUncertain
        t.restart(threading.Event())
    assert calls == [True, False]                                  # one attempt, no retry
    t.logger.error.assert_called_once()
    assert 'Bluetooth may remain blocked' in t.logger.error.call_args.args[0]


# ----------------------------------------------------- cancellation keeps its own policy

@pytest.mark.parametrize('flag', [False, True])
@pytest.mark.parametrize('off_on_exit', [False, True])
def test_cancellation_is_not_a_failure_and_never_gets_a_second_unblock(flag, off_on_exit):
    t, bus, radio, factory = make(False, flag, off_on_exit=off_on_exit)
    cancel = threading.Event()
    original = radio.set_blocked

    def blocking(value, deadline, token=None):
        original(value, deadline, token)
        if value:
            cancel.set()

    radio.set_blocked = blocking
    with pytest.raises(RecoveryCancelled):
        t.restart(cancel)
    assert radio.writes == ([True] if off_on_exit else [True, False])     # the existing single policy
    factory.assert_called_once()


def test_a_failing_cancellation_compensation_is_not_followed_by_a_second_attempt():
    t, bus, radio, factory = make(False, True, off_on_exit=False)
    cancel = threading.Event()
    original = radio.set_blocked
    calls = []

    def blocking(value, deadline, token=None):
        calls.append(value)
        if not value:
            raise RfkillWriteUncertain('uncertain')
        original(value, deadline, token)
        cancel.set()

    radio.set_blocked = blocking
    with pytest.raises(RfkillWriteUncertain):
        t.restart(cancel)
    assert calls == [True, False]                                  # the policy's own attempt only
    factory.assert_called_once()


# ------------------------------------------------------- through the recovery controller

def test_recovery_poll_latches_the_fault_and_compensates_once():
    t, bus, radio, factory = make(False, True)
    block_confirmation_fails(radio)
    controller = recovery(unblock_on_failure=True)
    controller.transport = t
    failures(controller)
    assert not controller.poll()
    assert controller.faulted
    assert radio.writes == [True, False]
    failures(controller, 9)
    assert not controller.poll()                                    # latched: no further cycle, no more writes
    assert radio.writes == [True, False]
    controller.resume.assert_called_once()


def test_fake_radio_helper_is_the_shared_kernel_observer():
    assert isinstance(selected_transport(False)[2], FakeRadio)
