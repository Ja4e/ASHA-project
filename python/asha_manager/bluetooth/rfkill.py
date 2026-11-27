"""Bluetooth-only Linux rfkill v1 ABI access; no subprocesses or escalation.

Each open owns a fresh event snapshot. Indexes are transient kernel handles,
not device identities. The v1 ABI is native-endian, packed, and eight bytes;
extended events are not opted into. GNOME needs read access; direct mutations
need read/write access. All descriptors are nonblocking and close-on-exec.
"""
from dataclasses import dataclass

from ..config.defaults import DEFAULTS
from enum import Enum
import os
import struct
import threading
import time

RFKILL_TYPE_BLUETOOTH = 2
RFKILL_OP_ADD = 0
RFKILL_OP_DEL = 1
RFKILL_OP_CHANGE = 2
RFKILL_OP_CHANGE_ALL = 3
EVENT = struct.Struct('=IBBBB')


class RecoveryCancelled(RuntimeError):
    pass


class RfkillUnavailable(RuntimeError):
    """No reliable kernel state; never equivalent to unblocked/off."""


class RfkillPermissionError(RfkillUnavailable):
    pass


class RfkillWriteUncertain(RuntimeError):
    """Mutation did not complete reliably. Never retry the write automatically."""


class RfkillHardBlocked(RuntimeError):
    pass


class RadioState(str, Enum):
    UNBLOCKED = 'UNBLOCKED'
    SOFT_BLOCKED = 'SOFT_BLOCKED'
    HARD_BLOCKED = 'HARD_BLOCKED'
    SOFT_AND_HARD_BLOCKED = 'SOFT_AND_HARD_BLOCKED'
    UNKNOWN = 'UNKNOWN / UNAVAILABLE'


@dataclass(frozen=True)
class Radio:
    index: int
    soft: bool
    hard: bool

    @property
    def state(self):
        if self.hard:
            return RadioState.SOFT_AND_HARD_BLOCKED if self.soft else RadioState.HARD_BLOCKED
        return RadioState.SOFT_BLOCKED if self.soft else RadioState.UNBLOCKED


def describe(radios):
    return ', '.join(f'index={r.index} {r.state.value}' for r in radios) or RadioState.UNKNOWN.value


def require_no_hard_block(radios):
    if any(r.hard for r in radios):
        raise RfkillHardBlocked('Kernel Bluetooth hard block cannot be overridden by software: ' + describe(radios))


def check_cancel(cancel):
    if cancel is not None and cancel.is_set():
        raise RecoveryCancelled('Controller recovery cancelled by application shutdown')


def parse_event(data):
    if len(data) != EVENT.size:
        raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: malformed /dev/rfkill event length')
    index, kind, operation, soft, hard = EVENT.unpack(data)
    if operation not in (RFKILL_OP_ADD, RFKILL_OP_DEL, RFKILL_OP_CHANGE) or soft not in (0, 1) or hard not in (0, 1):
        raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: malformed /dev/rfkill event fields')
    return index, kind, operation, bool(soft), bool(hard)


class KernelRfkill:
    # CONTROLLER.RFKILL_DEVICE registry default; the controller passes the
    # configured path (see ControllerSettings.rfkill_device).
    DEVICE_PATH = DEFAULTS['CONTROLLER']['RFKILL_DEVICE']

    def __init__(self, writable=False, device_path=None):
        self.writable = writable
        self.device_path = device_path or self.DEVICE_PATH
        self.fd = None
        self._radios = {}
        self._waiter = threading.Event()

    def __enter__(self):
        flags = (os.O_RDWR if self.writable else os.O_RDONLY) | os.O_NONBLOCK | os.O_CLOEXEC
        try:
            self.fd = os.open(self.device_path, flags)
        except PermissionError as exc:
            raise RfkillPermissionError(f'UNKNOWN / UNAVAILABLE: permission denied opening {self.device_path}; no privilege escalation') from exc
        except OSError as exc:
            raise RfkillUnavailable(f'UNKNOWN / UNAVAILABLE: cannot open {self.device_path}: {exc}') from exc
        self._radios.clear()
        return self

    def __exit__(self, *_):
        if self.fd is not None:
            fd, self.fd = self.fd, None
            os.close(fd)

    def snapshot(self, deadline, cancel=None):
        if self.fd is None:
            raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: /dev/rfkill is not open')
        while True:
            check_cancel(cancel)
            if time.monotonic() >= deadline:
                raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: kernel rfkill observation deadline exceeded')
            try:
                data = os.read(self.fd, EVENT.size)
            except BlockingIOError:
                break
            except InterruptedError:
                continue  # read-only; still deadline/cancellation bounded
            except PermissionError as exc:
                raise RfkillPermissionError(f'UNKNOWN / UNAVAILABLE: permission denied reading {self.device_path}') from exc
            except OSError as exc:
                raise RfkillUnavailable(f'UNKNOWN / UNAVAILABLE: cannot read {self.device_path}: {exc}') from exc
            index, kind, operation, soft, hard = parse_event(data)
            if kind != RFKILL_TYPE_BLUETOOTH:
                # An index reused by a different radio type must not retain an
                # old Bluetooth entry, nor authorize a write to that type.
                self._radios.pop(index, None)
                continue
            if operation == RFKILL_OP_DEL:
                self._radios.pop(index, None)
            else:
                if operation == RFKILL_OP_CHANGE and index not in self._radios:
                    raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: rfkill change without observed add')
                self._radios[index] = Radio(index, soft, hard)
        check_cancel(cancel)
        if time.monotonic() >= deadline:
            raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: kernel rfkill observation deadline exceeded')
        if not self._radios:
            raise RfkillUnavailable('UNKNOWN / UNAVAILABLE: no observable Bluetooth rfkill entries')
        return tuple(self._radios[index] for index in sorted(self._radios))

    def set_blocked(self, blocked, deadline, cancel=None):
        # Re-observe before every mutation, including a compensating unblock.
        radios = self.snapshot(deadline, cancel)
        if not blocked:
            require_no_hard_block(radios)
        if not self.writable:
            raise RfkillPermissionError('Direct rfkill mutation requires read/write access; observer is read-only')
        check_cancel(cancel)
        # idx is ignored for CHANGE_ALL. Type MUST remain Bluetooth, never ALL.
        data = EVENT.pack(0, RFKILL_TYPE_BLUETOOTH, RFKILL_OP_CHANGE_ALL, int(bool(blocked)), 0)
        try:
            written = os.write(self.fd, data)
        except PermissionError as exc:
            raise RfkillPermissionError('Permission denied controlling /dev/rfkill; no privilege escalation') from exc
        except OSError as exc:
            raise RfkillWriteUncertain(f'/dev/rfkill write outcome unconfirmed; no retry: {exc}') from exc
        if written != EVENT.size:
            raise RfkillWriteUncertain('/dev/rfkill short write; outcome unconfirmed; no retry')
        # A full write is submission only; kernel events must confirm state.

    def wait_for(self, blocked, deadline, poll_interval, cancel=None, enabling=False):
        while True:
            radios = self.snapshot(deadline, cancel)
            if enabling or not blocked:
                require_no_hard_block(radios)
            if all(r.soft == blocked for r in radios):
                return radios
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('Kernel Bluetooth rfkill state unconfirmed: ' + describe(radios))
            (cancel if cancel is not None else self._waiter).wait(min(poll_interval, remaining))

