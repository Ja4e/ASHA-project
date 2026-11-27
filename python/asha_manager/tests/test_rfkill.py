"""Pure mocked /dev/rfkill ABI tests. Never open or mutate a host radio."""
from collections import deque
import os
import threading
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from asha_manager.bluetooth import rfkill as rf


def event(index=7, kind=2, operation=0, soft=0, hard=0):
    return rf.EVENT.pack(index, kind, operation, soft, hard)


class Device:
    def __init__(self, monkeypatch, events=()):
        self.events = deque(events)
        self.writes = []
        self.open = Mock(return_value=42)
        self.close = Mock()
        self.write_error = None
        self.write_size = 8
        self.clock = 0.0
        self.read_step = 0.0
        self.api = SimpleNamespace(open=self.open, close=self.close, read=self.read,
                                   write=self.write, O_RDWR=os.O_RDWR, O_RDONLY=os.O_RDONLY,
                                   O_NONBLOCK=os.O_NONBLOCK, O_CLOEXEC=os.O_CLOEXEC)
        monkeypatch.setattr(rf, 'os', self.api)
        monkeypatch.setattr(rf.time, 'monotonic', lambda: self.clock)

    def read(self, fd, size):
        assert fd == 42 and size == 8
        self.clock += self.read_step
        if not self.events:
            raise BlockingIOError()
        value = self.events.popleft()
        if isinstance(value, BaseException):
            raise value
        return value

    def write(self, fd, data):
        assert fd == 42
        self.writes.append(data)
        if self.write_error:
            raise self.write_error
        return self.write_size

    def wait(self, seconds):
        self.clock += seconds
        return False


@pytest.mark.parametrize('soft,hard,state', [
    (0, 0, rf.RadioState.UNBLOCKED), (1, 0, rf.RadioState.SOFT_BLOCKED),
    (0, 1, rf.RadioState.HARD_BLOCKED), (1, 1, rf.RadioState.SOFT_AND_HARD_BLOCKED),
])
def test_event_fields_and_all_four_states(monkeypatch, soft, hard, state):
    assert rf.parse_event(event(123, soft=soft, hard=hard)) == (123, 2, 0, bool(soft), bool(hard))
    device = Device(monkeypatch, [event(123, soft=soft, hard=hard)])
    with rf.KernelRfkill() as radio:
        rows = radio.snapshot(1)
        assert rows == (rf.Radio(123, bool(soft), bool(hard)),)
        assert rows[0].state is state
        assert state.value in rf.describe(rows)
    device.close.assert_called_once_with(42)


def test_bluetooth_filter_and_mixed_states_are_not_collapsed(monkeypatch):
    Device(monkeypatch, [event(1, kind=1, hard=1), event(2), event(3, soft=1)])
    with rf.KernelRfkill() as radio:
        rows = radio.snapshot(1)
        assert [r.index for r in rows] == [2, 3]
        assert 'UNBLOCKED' in rf.describe(rows) and 'SOFT_BLOCKED' in rf.describe(rows)
        rf.require_no_hard_block(rows)  # Wi-Fi hard block is irrelevant


@pytest.mark.parametrize('data', [b'', b'123', b'123456789', event(operation=3),
                                 event(operation=255), event(soft=2), event(hard=2)])
def test_malformed_events_fail_closed(monkeypatch, data):
    Device(monkeypatch, [data])
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillUnavailable, match='malformed'):
            radio.snapshot(1)


@pytest.mark.parametrize('events', [[], [event(kind=1)], [event(), event(operation=1)]])
def test_no_observable_bluetooth_is_unknown(monkeypatch, events):
    Device(monkeypatch, events)
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillUnavailable, match='no observable Bluetooth'):
            radio.snapshot(1)
    assert rf.describe(()) == rf.RadioState.UNKNOWN.value


@pytest.mark.parametrize('error,expected', [(PermissionError('denied'), rf.RfkillPermissionError),
                                         (FileNotFoundError('absent'), rf.RfkillUnavailable),
                                         (OSError('unsupported'), rf.RfkillUnavailable)])
def test_open_unavailable_or_permission_failure(monkeypatch, error, expected):
    device = Device(monkeypatch)
    device.open.side_effect = error
    with pytest.raises(expected, match='UNKNOWN / UNAVAILABLE'):
        with rf.KernelRfkill(writable=True):
            pytest.fail('must not enter')
    device.close.assert_not_called()
    assert not device.writes


@pytest.mark.parametrize('error,expected', [(PermissionError(), rf.RfkillPermissionError),
                                         (OSError(), rf.RfkillUnavailable)])
def test_read_failure_is_unknown(monkeypatch, error, expected):
    Device(monkeypatch, [error])
    with rf.KernelRfkill() as radio:
        with pytest.raises(expected):
            radio.snapshot(1)


def test_add_change_remove_and_index_reuse(monkeypatch):
    device = Device(monkeypatch, [event(7)])
    with rf.KernelRfkill() as radio:
        assert radio.snapshot(1)[0].index == 7
        device.events.extend([event(7, operation=2, soft=1), event(8, hard=1)])
        assert radio.snapshot(1) == (rf.Radio(7, True, False), rf.Radio(8, False, True))
        device.events.extend([event(7, operation=1), event(8, operation=1), event(99)])
        assert radio.snapshot(1) == (rf.Radio(99, False, False),)
        device.events.extend([event(99, operation=1), event(99, soft=1)])
        assert radio.snapshot(1) == (rf.Radio(99, True, False),)


def test_index_reused_by_wifi_does_not_leave_bluetooth_state(monkeypatch):
    Device(monkeypatch, [event(7), event(7, kind=1)])
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillUnavailable):
            radio.snapshot(1)


def test_change_without_add_is_unknown(monkeypatch):
    Device(monkeypatch, [event(operation=2)])
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillUnavailable, match='without observed add'):
            radio.snapshot(1)


@pytest.mark.parametrize('blocked', [False, True])
def test_exact_bluetooth_only_mutation_and_no_optimistic_state(monkeypatch, blocked):
    device = Device(monkeypatch, [event(soft=int(not blocked))])
    with rf.KernelRfkill(writable=True) as radio:
        radio.set_blocked(blocked, 1)
        assert device.writes == [rf.EVENT.pack(0, 2, 3, int(blocked), 0)]
        assert radio.snapshot(1)[0].soft is not blocked  # write != confirmation
        device.events.append(event(operation=2, soft=int(blocked)))
        assert radio.wait_for(blocked, 1, .1)[0].soft is blocked
    device.open.assert_called_once_with('/dev/rfkill', os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)


def test_observer_read_only_flags_and_no_write(monkeypatch):
    device = Device(monkeypatch, [event()])
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillPermissionError, match='read/write'):
            radio.set_blocked(True, 1)
    device.open.assert_called_once_with('/dev/rfkill', os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
    assert not device.writes


@pytest.mark.parametrize('soft', [0, 1])
def test_hard_block_refuses_unblock_once(monkeypatch, soft):
    device = Device(monkeypatch, [event(soft=soft, hard=1)])
    with rf.KernelRfkill(writable=True) as radio:
        with pytest.raises(rf.RfkillHardBlocked, match='cannot be overridden'):
            radio.set_blocked(False, 1)
        with pytest.raises(rf.RfkillHardBlocked):
            radio.wait_for(False, 1, .1)
    assert not device.writes


def test_hard_block_does_not_prevent_explicit_soft_block(monkeypatch):
    device = Device(monkeypatch, [event(hard=1)])
    with rf.KernelRfkill(writable=True) as radio:
        radio.set_blocked(True, 1)
        device.events.append(event(operation=2, soft=1, hard=1))
        assert radio.wait_for(True, 1, .1)[0].state is rf.RadioState.SOFT_AND_HARD_BLOCKED


@pytest.mark.parametrize('size', [0, 1, 7])
def test_short_write_uncertain_no_retry(monkeypatch, size):
    device = Device(monkeypatch, [event()]); device.write_size = size
    with rf.KernelRfkill(writable=True) as radio:
        with pytest.raises(rf.RfkillWriteUncertain, match='no retry'):
            radio.set_blocked(True, 1)
    assert len(device.writes) == 1


@pytest.mark.parametrize('error,expected', [(PermissionError(), rf.RfkillPermissionError),
                                         (InterruptedError(), rf.RfkillWriteUncertain),
                                         (BlockingIOError(), rf.RfkillWriteUncertain),
                                         (OSError(), rf.RfkillWriteUncertain)])
def test_write_errors_no_retry(monkeypatch, error, expected):
    device = Device(monkeypatch, [event()]); device.write_error = error
    with rf.KernelRfkill(writable=True) as radio:
        with pytest.raises(expected):
            radio.set_blocked(True, 1)
    assert len(device.writes) == 1


def test_confirmation_is_bounded_without_sleeping(monkeypatch):
    device = Device(monkeypatch, [event()])
    with rf.KernelRfkill() as radio:
        radio._waiter = device
        with pytest.raises((rf.RfkillUnavailable, TimeoutError)):
            radio.wait_for(True, .3, .1)
    assert .3 <= device.clock <= .4


def test_continuous_events_cannot_make_snapshot_unbounded(monkeypatch):
    device = Device(monkeypatch, [event()] * 100); device.read_step = .1
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillUnavailable, match='deadline'):
            radio.snapshot(.3)
    assert len(device.events) > 90


def test_cancelled_observe_wait_and_mutation_do_no_write(monkeypatch):
    device = Device(monkeypatch, [event()]); cancel = threading.Event(); cancel.set()
    with rf.KernelRfkill(writable=True) as radio:
        for operation in (lambda: radio.snapshot(1, cancel),
                          lambda: radio.wait_for(True, 1, .1, cancel),
                          lambda: radio.set_blocked(True, 1, cancel)):
            with pytest.raises(rf.RecoveryCancelled):
                operation()
    assert not device.writes


def test_cancellation_during_wait(monkeypatch):
    Device(monkeypatch, [event()])
    cancel = threading.Event()
    cancel.wait = Mock(side_effect=lambda timeout: cancel.set())
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RecoveryCancelled):
            radio.wait_for(True, 1, .1, cancel)
    cancel.wait.assert_called_once()


def test_hard_block_arriving_during_confirmation(monkeypatch):
    Device(monkeypatch, [event(soft=1), event(operation=2, soft=1, hard=1)])
    with rf.KernelRfkill() as radio:
        with pytest.raises(rf.RfkillHardBlocked):
            radio.wait_for(True, 1, .1, enabling=True)

