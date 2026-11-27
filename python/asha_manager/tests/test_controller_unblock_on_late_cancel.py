"""CONTROLLER.UNBLOCK_ON_LATE_CANCEL: choose between the earlier cancellation behavior and the fix.

A shutdown that cancels a recovery after the block and the adapter off state are confirmed,
but before the unblock is requested (the final kernel observation and the cancel check), used
to leave Bluetooth blocked, because only a cancel before that point got the single
compensating unblock.  With the option on, that last window gets the same single compensating
unblock; off (the default) keeps the earlier behavior exactly.
"""
import threading
from dataclasses import fields, replace
from unittest.mock import patch

import pytest
from test_controller_recovery import config, selected_transport
from test_controller_unblock_on_failure import requests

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


def late_cancel(transport, cancel, how, on_cancel=None):
    """Make the cancel arrive in the last window, once the adapter off state is confirmed.

    how == 'check':   the cancel event is set during the final observation, so the cancel
                      check that follows it raises RecoveryCancelled;
    how == 'observe': the final observation itself is interrupted by the cancel."""
    state = {'off': False, 'fired': False}
    off_confirmed = transport._off_confirmed
    observe = transport._observe

    def confirmed(*args, **kwargs):
        result = off_confirmed(*args, **kwargs)
        if result:
            state['off'] = True
        return result

    def observing(radio, cancel_token=None, *args, **kwargs):
        if state['off'] and cancel_token is not None and not state['fired']:
            state['fired'] = True
            if on_cancel:
                on_cancel()
            if how == 'observe':
                raise RecoveryCancelled('cancelled while observing')
            cancel.set()
        return observe(radio, cancel_token, *args, **kwargs)

    transport._off_confirmed = confirmed
    transport._observe = observing
    return state


def build(available, flag, **kwargs):
    return selected_transport(available, unblock_on_late_cancel=flag, **kwargs)


# ------------------------------------------------------------------ the setting itself

def test_registered_default_keeps_the_earlier_behavior():
    assert DEFAULTS['CONTROLLER']['UNBLOCK_ON_LATE_CANCEL'] is False
    assert CONFIG_SCHEMA['CONTROLLER.UNBLOCK_ON_LATE_CANCEL'] == {'type': bool}
    assert ControllerSettings().unblock_on_late_cancel is False
    assert 'unblock_on_late_cancel' in {f.name for f in fields(ControllerSettings)}


@pytest.mark.parametrize('value', [True, False])
def test_configuration_file_value_reaches_the_frozen_settings(value):
    cfg = config({'CONTROLLER': {'UNBLOCK_ON_LATE_CANCEL': value}})
    assert ControllerSettings.from_config(cfg).unblock_on_late_cancel is value


@pytest.mark.parametrize('bad', ['maybe', 'nan', [], {}])
def test_values_that_cannot_be_coerced_to_a_boolean_are_reported(bad):
    cfg = config({'CONTROLLER': {'UNBLOCK_ON_LATE_CANCEL': bad}})
    assert any('CONTROLLER.UNBLOCK_ON_LATE_CANCEL' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


@pytest.mark.parametrize('bad', ['yes', 'true', 1, 0, None, []])
def test_the_frozen_settings_only_accept_a_real_boolean(bad):
    with pytest.raises(ValueError):
        replace(ControllerSettings(), unblock_on_late_cancel=bad)


def test_command_line_flag_and_environment_variable_exist_and_resolve():
    parser = build_cli_parser()
    assert parser.parse_args(['--controller-unblock-on-late-cancel']).controller_unblock_on_late_cancel is True
    assert parser.parse_args(['--no-controller-unblock-on-late-cancel']).controller_unblock_on_late_cancel is False
    with patch.dict('os.environ', {'ASHA_CONTROLLER_UNBLOCK_ON_LATE_CANCEL': 'true'}):
        assert config().get('CONTROLLER.UNBLOCK_ON_LATE_CANCEL', bool, False,
                            env_key='ASHA_CONTROLLER_UNBLOCK_ON_LATE_CANCEL') is True


# --------------------------------------------- default: the earlier behavior is unchanged

@pytest.mark.parametrize('available', [False, True])
@pytest.mark.parametrize('how', ['check', 'observe'])
def test_default_leaves_the_block_in_place_after_a_late_cancel(available, how):
    t, bus, radio, factory = build(available, False)
    cancel = threading.Event()
    state = late_cancel(t, cancel, how)
    with pytest.raises(RecoveryCancelled):
        t.restart(cancel)
    assert state['fired']
    assert requests(t, bus, radio, available) == [True]            # blocked and never unblocked
    assert radio.soft
    factory.assert_called_once()


# ------------------------------------------------------------- the fix: one unblock

@pytest.mark.parametrize('available', [False, True])
@pytest.mark.parametrize('how', ['check', 'observe'])
def test_selected_fix_makes_the_single_compensating_unblock(available, how):
    t, bus, radio, factory = build(available, True)
    cancel = threading.Event()
    state = late_cancel(t, cancel, how)
    with pytest.raises(RecoveryCancelled):                          # the cancellation still propagates
        t.restart(cancel)
    assert state['fired']
    assert requests(t, bus, radio, available) == [True, False]
    assert not radio.soft
    assert not any('Powered' in argv for argv, _ in bus.calls)      # a cancelled recovery never powers on


@pytest.mark.parametrize('available', [False, True])
def test_exit_off_skips_the_compensation_because_it_turns_bluetooth_off_anyway(available):
    t, bus, radio, factory = build(available, True, off_on_exit=True)
    cancel = threading.Event()
    late_cancel(t, cancel, 'check')
    with pytest.raises(RecoveryCancelled):
        t.restart(cancel)
    assert requests(t, bus, radio, available) == [True]
    assert radio.soft


def test_a_hard_block_in_the_late_window_is_never_overridden():
    t, bus, radio, factory = build(False, True)
    cancel = threading.Event()
    late_cancel(t, cancel, 'check', on_cancel=lambda: setattr(radio, 'hard', True))
    with pytest.raises(RfkillHardBlocked):                          # as for the earlier window, the observation fails
        t.restart(cancel)
    assert radio.writes == [True]
    assert radio.hard and radio.soft


def test_the_late_compensation_is_single_even_with_unblock_on_failure():
    t, bus, radio, factory = build(False, True, unblock_on_failure=True)
    cancel = threading.Event()
    late_cancel(t, cancel, 'check')
    original = radio.set_blocked
    calls = []

    def flaky(blocked, deadline, token=None):
        calls.append(blocked)
        if not blocked:
            raise RfkillWriteUncertain('uncertain')
        original(blocked, deadline, token)

    radio.set_blocked = flaky
    with pytest.raises(RfkillWriteUncertain):
        t.restart(cancel)
    assert calls == [True, False]                                   # the policy's own attempt; no second one
    factory.assert_called_once()


# ------------------------------------------- the earlier window is the same either way

@pytest.mark.parametrize('flag', [False, True])
@pytest.mark.parametrize('off_on_exit', [False, True])
def test_the_earlier_cancellation_window_behaves_identically_for_both_values(flag, off_on_exit):
    t, bus, radio, factory = build(False, flag, off_on_exit=off_on_exit)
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


@pytest.mark.parametrize('available', [False, True])
@pytest.mark.parametrize('flag', [False, True])
def test_a_recovery_that_is_not_cancelled_is_unaffected_by_the_option(available, flag):
    t, bus, radio, factory = build(available, flag)
    assert t.restart(threading.Event()) is None
    assert requests(t, bus, radio, available) == [True, False]      # one block, one unblock, nothing else
    assert not radio.soft
    factory.assert_called_once()
