"""Per-device connection lifecycle tracing.

Added to answer, from a real run, exactly where time is spent between a
scanner MATCH and a resolved connection outcome, and to expose an
explicit per-device connection state machine (QUEUED / CONNECTING /
CONNECTED / FAILED / CANCELLED) with logged transitions.

This is intentionally narrow and mac-keyed, not a general event bus: a
few dict/list operations and one debug-level log call per stage, cheap
enough to run unconditionally rather than behind a flag.

Stage checkpoints, in the order a successful attempt visits them:

    MATCH               scanner found a device matching the configured filters
    SUBMIT              scanner handed the device to the connect_pool executor
    WORKER_START        a connect_pool worker thread picked it up
    PROCESS_SPAWN       a `bluetoothctl connect` subprocess is being issued
    PROCESS_RETURN      that subprocess call returned (or our side timed out)
    RESULT              the top-level attempt concluded, success or failure
    ASHA_CONNECT_STARTED  (primary only) _start_asha_safely is about to
                           spawn the ASHA subprocess
    ASHA_CONNECTED         the ASHA subprocess reported ready and
                           runtime.asha_started was set
    POST_CONNECT_STARTED   _run_post_connect_tail began (trust/pair,
                           discoverable-disable, ASHA start, secondary
                           GATT write, connection-delay arm)
    POST_CONNECT_FINISHED  _run_post_connect_tail returned, success or not

REJECTED/CANCELLED are logged separately, without a full timeline block,
since they mean no connection was actually attempted this call.

Each MATCH for a given mac starts a fresh episode (its own events list),
overwriting whatever the previous episode recorded -- this is what
produces one self-contained timeline block per attempt, matching a
device that gets rediscovered and re-dispatched multiple times.
"""
from ..config.defaults import DEFAULTS
from ..config.settings import ConnectionTraceSettings
import threading
import time

# Connection states. Plain string constants rather than enum.Enum so a
# bare string ("connecting") is also accepted by set_state/get_state
# callers and comparisons, and so log lines need no extra formatting.
QUEUED = "queued"
CONNECTING = "connecting"
CONNECTED = "connected"
FAILED = "failed"
CANCELLED = "cancelled"

VALID_STATES = frozenset({QUEUED, CONNECTING, CONNECTED, FAILED, CANCELLED})

# Activity-age retention, swept on episode creation. Small configured windows
# can discard quiet in-flight diagnostics; no cross-budget minimum is imposed.
# CONNECTED state survives age sweeps until explicit lifecycle forget().
_DEFAULT_STALE_AFTER = DEFAULTS['APP']['TRACE_STALE_AFTER']


class _Episode:
    __slots__ = ("mac", "events")

    def __init__(self, mac):
        self.mac = mac
        self.events = []  # list of (stage, monotonic_t, note)


class ConnectTracer:
    """Thread-safe, mac-keyed connection lifecycle tracer.

    Shared between BluetoothScanner and BluetoothConnector (constructed
    once by BluetoothManager and passed to both), since a single
    attempt's checkpoints span both classes and, for PROCESS_SPAWN /
    PROCESS_RETURN, the shared async event-loop thread as well.
    """

    def __init__(self, logger, stale_after=_DEFAULT_STALE_AFTER):
        self._settings = ConnectionTraceSettings(stale_after)
        self._logger = logger
        self._lock = threading.Lock()
        self._episodes: dict[str, _Episode] = {}
        self._states: dict[str, str] = {}
        # Optional so tests can inject a small window; production
        # wiring injects APP.TRACE_STALE_AFTER via manager settings.
        # Lifecycle removal still owns connected entries.
        self._stale_after = self._settings.trace_stale_after

    def _mark(self, mac, stage, note=""):
        t = time.monotonic()
        thread = threading.current_thread()
        who = f"{thread.name}#{thread.ident}"
        with self._lock:
            ep = self._episodes.get(mac)
            if ep is None or stage == "MATCH":
                # New episodes and MATCH sweep first. This is lazy age
                # retention, not a hard count bound or periodic collector.
                self._sweep_stale_locked(t)
                ep = _Episode(mac)
                self._episodes[mac] = ep
            prev_t = ep.events[-1][1] if ep.events else None
            ep.events.append((stage, t, note, who))
        if self._logger:
            suffix = f" {note}" if note else ""
            if prev_t is None:
                self._logger.debug(
                    "[DISPATCH-TRACE] %s %-22s t=%.6f thread=%s%s",
                    mac, stage, t, who, suffix)
            else:
                self._logger.debug(
                    "[DISPATCH-TRACE] %s %-22s t=%.6f delta=%.6f thread=%s%s",
                    mac, stage, t, t - prev_t, who, suffix)

    # -- stage checkpoints --------------------------------------------

    def match(self, mac):
        self._mark(mac, "MATCH")
        self.set_state(mac, QUEUED)

    def submit(self, mac):
        self._mark(mac, "SUBMIT")

    def worker_start(self, mac):
        self._mark(mac, "WORKER_START")

    def process_spawn(self, mac, note=""):
        self._mark(mac, "PROCESS_SPAWN", note)
        self.set_state(mac, CONNECTING)

    def process_return(self, mac, note=""):
        self._mark(mac, "PROCESS_RETURN", note)

    def result(self, mac, connected: bool, note=""):
        self._mark(mac, "RESULT", note)
        self.set_state(mac, CONNECTED if connected else FAILED)
        self._log_summary(mac)

    def asha_connect_started(self, mac, note=""):
        """Primary-device connect only: _start_asha_safely is about to
        spawn the ASHA subprocess for this device.  Does not change the
        mac's CONNECTING/CONNECTED state -- that state machine tracks
        the Bluetooth connection, not the ASHA audio session, and a
        connect attempt has already resolved (RESULT already logged) by
        the time this fires, since ASHA start happens from the
        post-connect tail."""
        self._mark(mac, "ASHA_CONNECT_STARTED", note)

    def asha_connected(self, mac, note=""):
        self._mark(mac, "ASHA_CONNECTED", note)

    def post_connect_started(self, mac, note=""):
        self._mark(mac, "POST_CONNECT_STARTED", note)

    def post_connect_finished(self, mac, note=""):
        self._mark(mac, "POST_CONNECT_FINISHED", note)
        self._log_summary(mac)

    def rejected(self, mac, reason):
        """No connection was attempted this call -- deduplicated or
        filtered before reaching PROCESS_SPAWN.  Logged as a single line
        rather than a timeline block, since there is no spawn/return to
        summarize."""
        if self._logger:
            self._logger.debug(
                "[DISPATCH-TRACE] %s %-22s t=%.6f reason=%s",
                mac, "REJECTED", time.monotonic(), reason)

    def cancelled(self, mac, reason=""):
        self.set_state(mac, CANCELLED)
        if self._logger:
            self._logger.debug(
                "[DISPATCH-TRACE] %s %-22s t=%.6f reason=%s",
                mac, "CANCELLED", time.monotonic(), reason)

    # -- state machine ---------------------------------------------------

    def set_state(self, mac, state):
        if state not in VALID_STATES:
            raise ValueError(f"invalid connection state: {state!r}")
        with self._lock:
            prev = self._states.get(mac)
            self._states[mac] = state
        if prev != state and self._logger:
            self._logger.debug(
                "[DISPATCH-STATE] %s %s -> %s", mac, prev or "(none)", state)

    def get_state(self, mac):
        with self._lock:
            return self._states.get(mac)

    # -- bounded-state housekeeping ---------------------------------------

    def _sweep_stale_locked(self, now):
        """Prune tracer state whose lifecycle has ended.  Caller holds
        self._lock.

        Activity means episode events, not state-only transitions. Expiry uses
        strict greater-than; a short window may remove quiet in-flight episodes
        and non-CONNECTED state. CONNECTED state survives, but its episode may
        expire. No connection cancellation or transport operation is performed.
        """
        for m, state in list(self._states.items()):
            if state == CONNECTED:
                continue
            ep = self._episodes.get(m)
            if (ep is None or not ep.events
                    or now - ep.events[-1][1] > self._stale_after):
                del self._states[m]
        for m, ep in list(self._episodes.items()):
            if not ep.events or now - ep.events[-1][1] > self._stale_after:
                del self._episodes[m]

    def forget(self, mac):
        """Drop all tracer state for mac -- the device session ended.

        Wired from BluetoothManager._on_device_disconnected: from that
        moment the mac's CONNECTED state is stale by definition and must
        stop gating the scanner's get_state-based dispatch dedup, which
        treats a missing state exactly like a fresh device.  Idempotent
        (loss events can repeat and are published from more than one
        path).  Keyed with the exact string match()/set_state() were
        called with -- the same mac that flows through device_manager and
        the DeviceDisconnected event, matching every other tracer method
        (the tracer never re-cases keys).
        """
        with self._lock:
            self._states.pop(mac, None)
            self._episodes.pop(mac, None)

    # -- summary -----------------------------------------------------------

    def _log_summary(self, mac):
        with self._lock:
            ep = self._episodes.get(mac)
            events = list(ep.events) if ep else []
        if not events or not self._logger:
            return
        lines = [f"[DISPATCH-TRACE] {mac}"]
        prev_t = events[0][1]
        for stage, t, note, who in events:
            suffix = f" {note}" if note else ""
            lines.append(f"  {stage:<22}t={t:.3f} delta={t - prev_t:.3f} thread={who}{suffix}")
            prev_t = t
        self._logger.debug("\n".join(lines))


class NullConnectTracer:
    """No-op tracer for construction sites that do not pass one
    (existing tests, minimal wiring), so call sites never need to guard
    with `if tracer is not None`."""

    def match(self, mac):
        pass

    def submit(self, mac):
        pass

    def worker_start(self, mac):
        pass

    def process_spawn(self, mac, note=""):
        pass

    def process_return(self, mac, note=""):
        pass

    def result(self, mac, connected, note=""):
        pass

    def asha_connect_started(self, mac, note=""):
        pass

    def asha_connected(self, mac, note=""):
        pass

    def post_connect_started(self, mac, note=""):
        pass

    def post_connect_finished(self, mac, note=""):
        pass

    def rejected(self, mac, reason):
        pass

    def cancelled(self, mac, reason=""):
        pass

    def set_state(self, mac, state):
        pass

    def get_state(self, mac):
        return None
