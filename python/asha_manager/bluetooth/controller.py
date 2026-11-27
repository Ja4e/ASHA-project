"""Opt-in Bluetooth-wide exit blocking and primary-only recovery.

No worker-local Python D-Bus connection or GLib dispatcher. Bounded CLI calls
run on the application control thread, never on GTK or a connect worker.
"""
import contextlib
import functools
import json
import subprocess
import threading
import time

from ..config.defaults import DEFAULTS
from ..config.settings import BluezProtocolSettings, ControllerSettings
from ..process import helper_text


from .rfkill import (
    KernelRfkill, RecoveryCancelled, check_cancel, describe, require_no_hard_block,
)


class _RestartPhase:
    """Which Bluetooth-wide writes the current restart cycle has already requested."""
    __slots__ = ('block_requested', 'unblock_requested')

    def __init__(self):
        self.block_requested = False
        self.unblock_requested = False


class _ControllerTransport:
    # CONTROLLER.GNOME_PROPERTIES_IFACE registry default (instances use the
    # configured value); BlueZ calls use DBUS.PROPERTIES_IFACE instead.
    PROPERTIES = DEFAULTS['CONTROLLER']['GNOME_PROPERTIES_IFACE']

    def __init__(self, config, settings, runner=None, *, rfkill_factory=None, logger=None):
        settings = ControllerSettings.capture(settings)
        protocol = BluezProtocolSettings.from_config(config)
        self.settings = settings
        self.protocol = protocol
        # CONTROLLER.GNOME_* names, captured once.
        self.PROPERTIES = settings.gnome_properties_iface
        self.SERVICE = settings.gnome_rfkill_service
        self.PATH = settings.gnome_rfkill_path
        self.GNOME_IFACE = settings.gnome_rfkill_iface
        self.AIRPLANE_PROPERTY = settings.gnome_airplane_property
        # CONTROLLER.RFKILL_DEVICE reaches the default kernel transport; injected
        # factories keep their (writable=...) signature.
        self._rfkill_factory = rfkill_factory or functools.partial(
            KernelRfkill, device_path=settings.rfkill_device)
        self.logger = logger
        self._runner = runner or subprocess.run
        self.gdbus = list(settings.gdbus_command)
        self.busctl = list(settings.busctl_command)
        self.bluez = protocol.service_name
        self.adapter = config.get('DBUS.ADAPTER_PATH', str, DEFAULTS['DBUS']['ADAPTER_PATH'])
        self.adapter_iface = protocol.adapter_iface
        self.device_iface = protocol.device_iface
        self.object_iface = protocol.object_manager_iface
        self.properties_iface = protocol.properties_iface
        self.primary_names = tuple(config.get('APP.PRIMARY_DEVICES', list,
                                             DEFAULTS['APP']['PRIMARY_DEVICES']))
        self._waiter = threading.Event()
        if settings.off_on_exit or settings.restart_enabled:
            if not self.gdbus or not self.busctl:
                raise ValueError('Controller gdbus/busctl commands must not be empty')

    def _run(self, argv, deadline=None):
        timeout = self.settings.command_timeout
        if deadline is not None:
            timeout = min(timeout, deadline - time.monotonic())
            if timeout <= 0:
                raise TimeoutError('Controller state confirmation timed out')
        try:
            result = self._runner(argv, capture_output=True, text=True,
                                  check=True, timeout=timeout, **helper_text.current().popen_kwargs())
        except subprocess.CalledProcessError as exc:
            raise RuntimeError(f"Controller command failed: {exc}; {exc.stderr or ''}") from exc
        return result.stdout

    def _json(self, bus, args, signature, deadline=None, call=False):
        result = json.loads(self._run(self.busctl + [bus, '--json=short'] + args, deadline))
        if result.get('type') != signature or 'data' not in result:
            raise RuntimeError('Unobservable controller state: unexpected busctl JSON signature')
        data = result['data']
        if call:
            if not isinstance(data, list) or len(data) != 1:
                raise RuntimeError('Unobservable controller state: malformed D-Bus reply')
            data = data[0]
        return data

    @staticmethod
    def _property(props, name, signature):
        value = props.get(name)
        if not isinstance(value, dict) or value.get('type') != signature or 'data' not in value:
            raise RuntimeError('Unobservable controller/device property: ' + name)
        data = value['data']
        if signature == 'b' and type(data) is not bool:
            raise RuntimeError('Non-boolean controller/device property: ' + name)
        if signature == 's' and not isinstance(data, str):
            raise RuntimeError('Non-string controller/device property: ' + name)
        return data

    def primary_connected(self):
        # Bluetooth-wide rfkill affects ALL Bluetooth adapters; inspect all of BlueZ,
        # not just hci0. Unknown connected-device identity fails closed.
        if not self.primary_names:
            raise RuntimeError('No configured primary names; controller recovery is unsafe')
        objects = self._json('--system', ['call', self.bluez, '/', self.object_iface,
                                         'GetManagedObjects'], 'a{oa{sa{sv}}}', call=True)
        if not isinstance(objects, dict) or self.adapter not in objects:
            raise RuntimeError('Configured adapter absent from authoritative BlueZ snapshot')
        for interfaces in objects.values():
            if self.device_iface not in interfaces:
                continue
            props = interfaces[self.device_iface]
            if not self._property(props, 'Connected', 'b'):
                continue
            name = self._property(props, 'Name', 's')
            if not name:
                raise RuntimeError('Connected device has unknown name; recovery refused')
            if any(primary in name for primary in self.primary_names):
                return True
        return False

    def _adapter_properties(self, deadline=None):
        props = self._json('--system', ['call', self.bluez, self.adapter, self.properties_iface,
                                      'GetAll', 's', self.adapter_iface], 'a{sv}', deadline, call=True)
        powered = self._property(props, 'Powered', 'b')
        state = self._property(props, 'PowerState', 's') if 'PowerState' in props else ('on' if powered else 'off')
        return powered, state

    def _report_radio(self, radios):
        if self.logger:
            self.logger.info('[CONTROLLER] transport=%s kernel rfkill: %s',
                             type(self).__name__, describe(radios))

    def _observe(self, radio, cancel=None, deadline=None, enabling=False):
        radios = radio.snapshot(deadline if deadline is not None else
                                time.monotonic() + self.settings.state_timeout, cancel)
        self._report_radio(radios)
        if enabling:
            require_no_hard_block(radios)
        return radios

    @staticmethod
    def _cancelled(cancel):
        check_cancel(cancel)

    def _wait(self, check, cancel=None):
        deadline = time.monotonic() + self.settings.state_timeout
        while True:
            self._cancelled(cancel)
            if check(deadline):
                return
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('BlueZ adapter state confirmation timed out')
            (cancel if cancel is not None else self._waiter).wait(
                min(self.settings.poll_interval, remaining))

    def _confirm_radio(self, radio, blocked, cancel=None, enabling=False):
        radios = radio.wait_for(blocked, time.monotonic() + self.settings.state_timeout,
                                self.settings.poll_interval, cancel, enabling=enabling)
        self._report_radio(radios)

    def _off_confirmed(self, radio, deadline, cancel=None, enabling=False):
        radios = self._observe(radio, cancel, deadline, enabling)
        if not all(r.soft for r in radios):
            return False
        powered, state = self._adapter_properties(deadline)
        return not powered and state in ('off-blocked', 'off')

    def off(self):
        # Terminal shutdown: its already-set cancellation event is irrelevant.
        with self._rfkill_factory(writable=self.kernel_mutations) as radio:
            self._observe(radio)
            self._set_blocked(radio, True)
            self._confirm_radio(radio, True)
            self._wait(lambda deadline: self._off_confirmed(radio, deadline))
            if self.logger:
                self.logger.info('[CONTROLLER] BlueZ adapter OFF independently confirmed')

    def restart(self, cancel):
        phase = _RestartPhase()
        try:
            self._restart_cycle(cancel, phase)
        except RecoveryCancelled:
            raise       # cancellation keeps its own compensating-unblock policy
        except Exception as exc:
            # CONTROLLER.UNBLOCK_ON_FAILURE: the failed cycle may have left the
            # radios soft-blocked.  Only while that block was requested and no
            # unblock was: after an unblock request the write is uncertain and,
            # like every power write here, never repeated.
            if (self.settings.unblock_on_failure and phase.block_requested
                    and not phase.unblock_requested):
                self._compensating_unblock(exc)
            raise

    def _compensating_unblock(self, cause):
        """One best-effort unblock after a failed recovery that may have left Bluetooth blocked.

        The failed cycle's rfkill handle is closed, so this opens a fresh one and takes a
        fresh kernel snapshot: nothing is written unless a radio is still soft-blocked, and a
        hard block is never forced past.  Never repeated; its own failure is logged and never
        replaces the recovery error being propagated."""
        if self.logger:
            self.logger.warning('[CONTROLLER] recovery failed after requesting the Bluetooth block (%s: %s); '
                                'making one compensating unblock request', type(cause).__name__, cause)
        try:
            with self._rfkill_factory(writable=self.kernel_mutations) as radio:
                if not any(r.soft for r in self._observe(radio, enabling=True)):
                    if self.logger:
                        self.logger.info('[CONTROLLER] compensating unblock not needed: no radio is soft-blocked')
                    return
                self._set_blocked(radio, False)
            if self.logger:
                self.logger.info('[CONTROLLER] compensating unblock requested; result not confirmed, no retry')
        except Exception as exc:
            if self.logger:
                self.logger.error('[CONTROLLER] compensating unblock failed: %s; Bluetooth may remain '
                                  'blocked. No retry.', exc, exc_info=True)

    def _unblock_after_cancel(self, radio, phase):
        """The single compensating unblock of a cancelled recovery (exit OFF follows anyway when enabled)."""
        if not self.settings.off_on_exit:
            phase.unblock_requested = True      # this policy is the single compensating unblock
            self._observe(radio, enabling=True)
            self._set_blocked(radio, False)

    def _restart_cycle(self, cancel, phase):
        self._cancelled(cancel)
        with self._rfkill_factory(writable=self.kernel_mutations) as radio:
            self._observe(radio, cancel, enabling=True)
            self._cancelled(cancel)
            phase.block_requested = True
            self._set_blocked(radio, True, cancel)
            try:
                self._confirm_radio(radio, True, cancel, enabling=True)
                self._wait(lambda deadline: self._off_confirmed(
                    radio, deadline, cancel, enabling=True), cancel)
                self._cancelled(cancel)
            except RecoveryCancelled:
                # Preserve the existing single compensating unblock policy.
                # Re-observe kernel hard state; never force past a hard block.
                self._unblock_after_cancel(radio, phase)
                raise
            try:
                self._observe(radio, cancel, enabling=True)
                self._cancelled(cancel)
            except RecoveryCancelled:
                # The block is still in place and no unblock was requested: the
                # same single compensating unblock, when CONTROLLER.UNBLOCK_ON_LATE_CANCEL
                # selects it (False keeps the earlier behavior).
                if self.settings.unblock_on_late_cancel:
                    self._unblock_after_cancel(radio, phase)
                raise
            phase.unblock_requested = True
            self._set_blocked(radio, False, cancel)
            self._confirm_radio(radio, False, cancel, enabling=True)

            def unblocked(deadline):
                radios = self._observe(radio, cancel, deadline, enabling=True)
                if any(r.soft for r in radios):
                    return False
                return self._adapter_properties(deadline)[1] in ('off', 'off-enabling', 'on')

            self._wait(unblocked, cancel)
            self._cancelled(cancel)
            powered, state = self._adapter_properties()
            # Kernel state must still be clear immediately before a power Set,
            # including changes arriving during the preceding BlueZ read.
            self._confirm_radio(radio, False, cancel, enabling=True)
            self._cancelled(cancel)
            if not powered:
                self._run(self.gdbus + ['call', '--system', '--dest', self.bluez,
                                       '--object-path', self.adapter, '--method', self.properties_iface + '.Set',
                                       self.adapter_iface, 'Powered', '<true>'])

            def on(deadline):
                radios = self._observe(radio, cancel, deadline, enabling=True)
                return (not any(r.soft for r in radios)
                        and self._adapter_properties(deadline) == (True, 'on'))

            self._wait(on, cancel)
            if self.logger:
                self.logger.info('[CONTROLLER] kernel rfkill unblocked; BlueZ adapter ON independently confirmed')


class GnomeControllerTransport(_ControllerTransport):
    """Optional GNOME mutation integration; kernel state remains authoritative.
    Names come from CONTROLLER.GNOME_* (class values are the registry defaults)."""
    SERVICE = DEFAULTS['CONTROLLER']['GNOME_RFKILL_SERVICE']
    PATH = DEFAULTS['CONTROLLER']['GNOME_RFKILL_PATH']
    GNOME_IFACE = DEFAULTS['CONTROLLER']['GNOME_RFKILL_IFACE']
    AIRPLANE_PROPERTY = DEFAULTS['CONTROLLER']['GNOME_AIRPLANE_PROPERTY']
    kernel_mutations = False

    def _set_blocked(self, radio, blocked, cancel=None):
        self._observe(radio, cancel, enabling=not blocked)
        self._cancelled(cancel)
        self._run(self.gdbus + ['call', '--session', '--dest', self.SERVICE,
                              '--object-path', self.PATH, '--method', self.PROPERTIES + '.Set',
                              self.GNOME_IFACE, self.AIRPLANE_PROPERTY, '<true>' if blocked else '<false>'])


class KernelRfkillTransport(_ControllerTransport):
    """Desktop-independent Bluetooth-only /dev/rfkill mutations."""
    kernel_mutations = True

    def _set_blocked(self, radio, blocked, cancel=None):
        radio.set_blocked(blocked, time.monotonic() + self.settings.command_timeout, cancel)


def select_controller_transport(config, settings, runner=None, *, rfkill_factory=None, logger=None):
    """Select once, before mutation. Disabled features perform no probe or I/O.

    Name ownership plus a readable correctly typed property proves availability;
    desktop environment variables are deliberately irrelevant. No auto-start,
    NetworkManager, fallback after mutation, or interactive authorization.
    """
    candidate = GnomeControllerTransport(config, settings, runner,
                                         rfkill_factory=rfkill_factory, logger=logger)
    available = False
    if settings.off_on_exit or settings.restart_enabled:
        try:
            # One bounded total discovery budget, not an unbounded session wait.
            deadline = time.monotonic() + settings.command_timeout
            owner = candidate._json('--user', ['--auto-start=no', 'call',
                'org.freedesktop.DBus', '/org/freedesktop/DBus',
                'org.freedesktop.DBus', 'NameHasOwner', 's', candidate.SERVICE],
                'b', deadline, call=True)
            if owner is True:
                value = candidate._json('--user', ['--auto-start=no', 'get-property',
                    candidate.SERVICE, candidate.PATH, candidate.GNOME_IFACE,
                    candidate.AIRPLANE_PROPERTY], 'b', deadline)
                available = type(value) is bool
        except (OSError, subprocess.SubprocessError, RuntimeError, ValueError, TypeError, AttributeError):
            available = False
        if logger:
            logger.info('[CONTROLLER] selected %s radio transport before mutation',
                        'GNOME (kernel-verified)' if available else 'kernel /dev/rfkill')
    if available:
        return candidate
    return KernelRfkillTransport(config, settings, runner,
                                 rfkill_factory=rfkill_factory, logger=logger)


class ControllerRecovery:
    """Counters/admission are locked; only poll() executes a controller cycle.

    Counter = consecutive completed failed primary attempts across configured
    primaries. Secondary outcomes never contribute. 0 max_restarts = unlimited.
    Recovery transport errors latch a fault: never retry an uncertain power
    operation automatically. Normal connection policy remains untouched.
    """
    def __init__(self, settings, transport, device_manager, shutdown_event, logger,
                 pause=lambda: None, resume=lambda: None):
        settings = ControllerSettings.capture(settings)
        self.settings, self.transport = settings, transport
        self.device_manager, self.shutdown_event, self.logger = device_manager, shutdown_event, logger
        self.pause, self.resume = pause, resume
        self._lock = threading.Lock()
        self.failures = 0
        self.restarts = 0
        self.pending = False
        self.active = 0
        self.resetting = False
        self.faulted = False
        self.closing = False
        self._exit_done = False

    def _stopping(self):
        return self.closing or self.shutdown_event.is_set()

    @contextlib.contextmanager
    def attempt(self):
        with self._lock:
            admitted = not (self._stopping() or self.pending or self.resetting)
            if admitted:
                self.active += 1
        try:
            yield admitted
        finally:
            if admitted:
                with self._lock:
                    self.active -= 1

    def result(self, dtype, success):
        if not self.settings.restart_enabled or dtype != 'primary':
            return
        with self._lock:
            if self._stopping():
                return
            if success or self.device_manager.primary_count() > 0:
                self.failures = 0
                self.pending = False
                return
            if self.faulted or (self.settings.max_restarts and self.restarts >= self.settings.max_restarts):
                return
            self.failures = min(self.failures + 1, self.settings.failure_threshold)
            self.pending = self.failures >= self.settings.failure_threshold
            self.logger.info('[CONTROLLER] failed primary attempt %d/%d; recovery pending=%s',
                             self.failures, self.settings.failure_threshold, self.pending)

    def poll(self):
        if not self.settings.restart_enabled:
            return False
        with self._lock:
            if self.device_manager.primary_count() > 0:
                self.failures = 0
                self.pending = False
            if self._stopping() or self.faulted or not self.pending or self.active or self.resetting:
                return False
            self.resetting = True
            self.pending = False
            self.failures = 0
        paused = False
        try:
            # Two authoritative checks, the second after discovery quiesces.
            # App-owned connect attempts cannot enter while resetting=True.
            if self.transport.primary_connected():
                self.logger.info('[CONTROLLER] recovery cancelled: primary connected in BlueZ')
                return False
            paused = True
            self.pause()
            if self._stopping() or self.device_manager.primary_count() > 0 or self.transport.primary_connected():
                self.logger.info('[CONTROLLER] recovery cancelled: primary appeared or shutdown requested')
                return False
            with self._lock:
                self.restarts += 1
            self.logger.warning('[CONTROLLER] Bluetooth-wide recovery %d (limit=%s); no primary connected',
                                self.restarts, self.settings.max_restarts or 'unlimited')
            self.transport.restart(self.shutdown_event)
            self.logger.info('[CONTROLLER] controller recovery confirmed; failure counter reset to 0')
            return True
        except RecoveryCancelled as exc:
            self.logger.warning('[CONTROLLER] %s; no further recovery scheduled', exc)
            return False
        except Exception as exc:
            self.faulted = True
            self.logger.error('[CONTROLLER] recovery failed/uncertain: %s; automatic controller recovery disabled '
                              'for this run. Inspect rfkill/controller state; no power-command retry.', exc,
                              exc_info=True)
            return False
        finally:
            try:
                if paused and not self._stopping():
                    self.resume()
            except Exception as exc:
                self.faulted = True
                self.logger.error('[CONTROLLER] discovery resume failed: %s; automatic recovery disabled', exc,
                                  exc_info=True)
            finally:
                with self._lock:
                    self.resetting = False

    def begin_shutdown(self):
        with self._lock:
            self.closing = True
            self.pending = False
            self.failures = 0

    def shutdown(self):
        self.begin_shutdown()
        with self._lock:
            if self._exit_done:
                return
            self._exit_done = True
        if not self.settings.off_on_exit:
            return
        try:
            self.transport.off()
            self.logger.info('[CONTROLLER] full exit: kernel Bluetooth soft block and BlueZ adapter OFF independently confirmed')
        except Exception as exc:
            self.logger.error('[CONTROLLER] exit OFF failed/uncertain: %s; no retry or fallback', exc, exc_info=True)

