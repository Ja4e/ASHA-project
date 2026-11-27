"""Independent BlueZ device-removal policies (REMOVAL.*), executed through the
project's existing Bluetooth backend.

Integration contract:
  * The BlueZ call is the canonical ``backend.remove(mac)`` path -- the
    D-Bus backend's Adapter1.RemoveDevice or the bluetoothctl backend's
    remove command. No second D-Bus implementation and no new dependency.
  * Policies are independent by construction: each public method checks
    exactly one frozen DeviceRemovalSettings flag and never another.
  * Every removal is addressed to ONE device by its actual MAC identity.
    Multi-device entry points (exit, ASHA session failure) iterate the
    session's device list and remove each device individually; a failure on
    one device is logged and never prevents the others or the caller.
  * Idempotency: an already-absent device is a completed removal goal (the
    backends log "already gone" and return cleanly), so a repeated policy
    call cannot fail the caller.
  * Loop prevention: after a policy-driven removal the MAC is recorded in
    this object's intentionally-removed register (session-scoped runtime
    state). The connector's dispatch gate consults is_intentionally_removed()
    so the scanner does not rediscover the unpaired device into a
    reconnect/pair/remove loop. The register lives only in this process;
    restarting the application clears it.
  * Thread discipline: methods run on the worker that already owns the
    failure (connector worker, connection-monitor thread, application
    shutdown thread) -- never on the GTK main loop or the async event loop.
    Each call is bounded by the backend's own timeouts; no method ever
    raises to its caller.
  * Shutdown safety: begin_shutdown() freezes new policy removals (except
    the exit path, which IS the shutdown path); a failed removal is logged
    and the caller continues.
"""
import threading
import time


class DeviceRemovalPolicy:
    """Executes the REMOVAL.* policies against the existing backend."""

    def __init__(self, settings, backend, device_manager, logger):
        self.settings = settings
        self.backend = backend
        self.device_manager = device_manager
        self.logger = logger
        self._lock = threading.Lock()
        # mac(lower) -> {'policy': ..., 'reason': ..., 'ts': monotonic}
        self._removed = {}
        self._shutdown = False

    # ------------------------------------------------------------------
    # Lifecycle
    # ------------------------------------------------------------------
    def begin_shutdown(self):
        """Freeze failure-path removals; the exit path stays available
        (it runs during terminal shutdown, after this barrier)."""
        with self._lock:
            self._shutdown = True

    # ------------------------------------------------------------------
    # Intentionally-removed register (session-scoped runtime state)
    # ------------------------------------------------------------------
    def is_intentionally_removed(self, mac) -> bool:
        with self._lock:
            return (mac or '').lower() in self._removed

    def removed_devices(self):
        """Snapshot of the register for diagnostics/tests."""
        with self._lock:
            return dict(self._removed)

    # ------------------------------------------------------------------
    # Policy entry points -- one classification per method
    # ------------------------------------------------------------------
    def remove_for_exit(self):
        """REMOVAL.ON_EXIT: every connected device at terminal shutdown.

        Returns the number of attempted removals; never raises. Runs on the
        application shutdown thread after sessions are cancelled and before
        the backend teardown, so a removal failure cannot block or break
        shutdown.
        """
        if not self.settings.on_exit:
            return 0
        try:
            devices = self.device_manager.list_connected()
        except Exception:
            devices = []
        attempted = 0
        for mac, name, _dtype in devices:
            if self._remove(mac, 'ON_EXIT',
                            f'application exit ({name or mac})'):
                attempted += 1
        return attempted

    def remove_for_asha_failure(self, macs=None):
        """REMOVAL.ON_ASHA_FAILURE: the session's devices on an unrecoverable
        ASHA session failure, before the existing restart request runs."""
        if not self.settings.on_asha_failure:
            return 0
        if macs is None:
            try:
                macs = [mac for mac, _n, _d in self.device_manager.list_connected()]
            except Exception:
                macs = []
        attempted = 0
        for mac in macs:
            if self._remove(mac, 'ON_ASHA_FAILURE',
                            'unrecoverable ASHA session failure'):
                attempted += 1
        return attempted

    def remove_for_connection_failure(self, mac, *, permanent=False,
                                      retry_exhausted=False):
        """REMOVAL.ON_CONNECT_FAILURE (terminal device-not-available) or
        REMOVAL.ON_RETRY_EXHAUSTED (a full attempt ended without a
        connection). The two policies are separate classifications; a
        permanently classified failure never consumes the retry-exhausted
        policy and vice versa."""
        if permanent:
            policy = 'ON_CONNECT_FAILURE'
            enabled = self.settings.on_connect_failure
        elif retry_exhausted:
            policy = 'ON_RETRY_EXHAUSTED'
            enabled = self.settings.on_retry_exhausted
        else:
            return False
        if not enabled:
            return False
        return self._remove(mac, policy, 'connection attempt failed')

    def remove_for_unexpected_disconnect(self, mac):
        """REMOVAL.ON_UNEXPECTED_DISCONNECT: a monitor-reported device loss
        while the application keeps running."""
        if not self.settings.on_unexpected_disconnect:
            return False
        if self.is_intentionally_removed(mac):
            # Already removed by an earlier policy decision this session;
            # the monitor's report is the echo of that removal.
            return False
        return self._remove(mac, 'ON_UNEXPECTED_DISCONNECT',
                            'unexpected disconnect')

    # ------------------------------------------------------------------
    # Core
    # ------------------------------------------------------------------
    def _remove(self, mac, policy, reason) -> bool:
        """One policy-gated backend removal. Returns True when a removal was
        attempted; never raises to the caller."""
        mac = (mac or '').strip()
        if not mac:
            return False
        with self._lock:
            if self._shutdown and policy != 'ON_EXIT':
                self.logger.debug(
                    '[REMOVAL] %s skipped for %s: shutdown barrier', policy, mac)
                return False
            if mac in self._removed:
                return False
        try:
            self.backend.remove(mac)
        except Exception as exc:
            # A failed removal never prevents shutdown or the caller's flow;
            # the device stays paired and the failure is visible.
            self.logger.warning(
                '[REMOVAL] %s: removing %s failed (%s); device left paired',
                policy, mac, exc)
            return False
        with self._lock:
            self._removed[mac.lower()] = {
                'policy': policy, 'reason': reason, 'ts': time.monotonic()}
        self.logger.info(
            '[REMOVAL] %s: device %s removed from BlueZ (%s); it will not be '
            'reconnected until the application restarts', policy, mac, reason)
        return True
