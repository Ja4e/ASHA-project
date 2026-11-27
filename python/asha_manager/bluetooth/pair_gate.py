"""BT.PAIR_BEFORE_CONNECT: pair an unpaired device BEFORE any Connect().

One gate object, shared by every normal connection path (the connector's
discovery-driven attempts, explicit connection requests and the secondary
reconnection workers), so two components can never issue overlapping Pair
calls for the same device.

Backend selection is the project's own:
  * D-Bus backend  -> backend.pair_device(mac): the established contract that
    already reads Paired/Bonded authoritatively, skips an already paired or
    bonded device, honours DBUS.PAIR_UNKNOWN_STATE_POLICY (fail_closed by
    default) and issues Pair only for a determinate unpaired device.  It is
    reused verbatim -- no second pairing implementation exists.
  * bluetoothctl backend -> backend.pool.ensure_paired(mac): the same
    gate-grade contract over the persistent bluetoothctl process (info ->
    conditional pair -> info verification).

Precedence: when the explicit --manual-pairing workflow is installed on the
backend (APP.MANUAL_PAIRING), the callers skip this gate -- the manual
workflow owns the pairing decision for that session and a second Pair path
could duplicate the operation.

Disabled (the registered default) the gate passes through without any
Bluetooth traffic, preserving the existing connect-first behavior exactly.
"""
import threading


class PairBeforeConnectGate:
    """Serializes authoritative pair-before-connect checks per device."""

    def __init__(self, settings, backend, logger):
        self.enabled = bool(settings.enabled)
        self.backend = backend
        self.logger = logger
        # Per-mac serialization: a Pair is never issued concurrently for the
        # same device, whatever component asks first.
        self._locks = {}
        self._locks_guard = threading.Lock()

    def _mac_lock(self, mac):
        key = (mac or '').lower()
        with self._locks_guard:
            if key not in self._locks:
                self._locks[key] = threading.Lock()
            return self._locks[key]

    def gate(self, mac) -> bool:
        """True when the caller may issue Connect for this device.

        Never raises: a gate failure must not produce a connect, but it also
        must not break the caller's attempt flow beyond the refusal.
        """
        if not self.enabled:
            return True
        # Explicit manual-pairing mode keeps precedence: its own workflow
        # performs (at most) one pairing for this session.
        if getattr(self.backend, 'manual_pairing', None) is not None:
            self.logger.debug(
                '[PAIR-GATE] manual-pairing workflow installed; gate skipped for %s', mac)
            return True
        lock = self._mac_lock(mac)
        if not lock.acquire(blocking=False):
            # Another pairing decision for this device is in progress.  The
            # fail-closed outcome is an immediate refusal -- never a blocking
            # wait on a worker thread and never a concurrent duplicate Pair;
            # the caller's ordinary failure accounting (trace, cooldown,
            # retry) owns what happens next.
            self.logger.warning(
                '[PAIR-GATE] %s: another pairing decision is in progress; '
                'Connect not issued', mac)
            return False
        try:
            if hasattr(self.backend, '_proxy') and hasattr(self.backend, 'pair_device'):
                # The D-Bus backend's own contract is authoritative: True for
                # paired/bonded or a successful Pair; False for an unknown
                # state under fail_closed or a failed/rejected Pair.
                ok = bool(self.backend.pair_device(mac))
            else:
                pool = getattr(self.backend, 'pool', None)
                ensure = getattr(pool, 'ensure_paired', None)
                if not callable(ensure):
                    self.logger.warning(
                        '[PAIR-GATE] backend offers no pairing-state check; '
                        'refusing to connect %s (fail-closed)', mac)
                    return False
                ok = bool(ensure(mac))
        except Exception as exc:
            self.logger.warning(
                '[PAIR-GATE] %s: pairing-state check failed (%s); Connect not issued',
                mac, exc)
            return False
        finally:
            lock.release()
        if not ok:
            self.logger.warning(
                '[PAIR-GATE] %s: pairing not established; Connect not issued '
                '(BT.PAIR_BEFORE_CONNECT)', mac)
        return ok
