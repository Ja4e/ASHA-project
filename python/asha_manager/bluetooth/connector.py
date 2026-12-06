import asyncio
import contextlib
import subprocess
import threading
import time
from concurrent.futures import CancelledError as FutCancelledError
from concurrent.futures import ThreadPoolExecutor
from concurrent.futures import TimeoutError as FutTimeoutError

from ..config.settings import ConnectionDispatchSettings, ConnectionVerificationSettings, ConnectionOutcomeSettings, ConnectionWorkerSettings, ConnectionCooldownSettings, ConnectionDiagnosticSettings, ConnectionTimingSettings, ConnectionAttemptBudgetSettings, ConnectorDelaySettings, ConnectorAttemptSettings, ConnectionRetrySettings, ConnectionFailureRemovalSettings, ConnectorPreparationSettings
from ..config.settings import BluetoothConnectorSettings, DeviceNameSettings, DfuFilterSettings
from ..config.defaults import DEFAULTS
from ..process import helper_text
from ..core.async_loop import AsyncEventLoopManager, AsyncLoopUnavailable
from ..core.snapshot import log_snapshot
from ..core.events import AshaStarted, DeviceConnected
from ..process import cached_cmd
from ..process.subprocess_cache import cached_cmd as _PRODUCTION_CACHED_CMD
from .connect_trace import NullConnectTracer
from .dbus_property import read_device_property_bool

# Module-level alias: tests (and callers) patch this name to substitute the
# thread hop.  requires-python >= 3.10, so asyncio.to_thread always exists.
_asyncio_to_thread = asyncio.to_thread

# bluetoothctl prints this (exact wording) when the addressed device has
# no org.bluez.Device1 object on the bus -- the device object was
# removed, never created, or dropped by the adapter.  A `connect`
# against a missing object can NEVER succeed until an advertisement
# re-creates the object, so the attempt loop treats it as TERMINAL
# instead of burning its remaining retries -- and its connection slot --
# on guaranteed failures (observed 2026-09-21: `bluetoothctl info
# 0A:0B:0C:0D:0E:B5` -> "Device ... not available" while the attempt
# kept re-issuing connects for it).
# Configurable via BTP.DEVICE_NOT_AVAILABLE_MARKER; instances read it
# from settings (self._device_not_available_marker) -- this module
# constant remains as the documented default.
DEVICE_NOT_AVAILABLE_MARKER = DEFAULTS['BTP']['DEVICE_NOT_AVAILABLE_MARKER']


# bluetoothctl echoes BlueZ property changes on stdout while a `connect`
# runs.  When the daemon-side procedure completes, it prints
#   [CHG] Device <mac> Connected: yes
# -- the device ACTUALLY connected -- yet some BlueZ builds still exit
# the client with status 1 and no "Connection successful" line (real
# hardware 2026-09-21 01:41-01:42: every `bluetoothctl connect` to the
# aid exited rc=1 after 5-13s with the [CHG] Connected: yes event in
# the output; the marker-only classification called it "other-failure",
# two false failures were recorded, the connect-failure cooldown fired
# against the aid's CURRENT address (39 REJECTED lines), and the
# success only surfaced ~60s later through the timeout-verify path).
# The event line is success-ELIGIBLE, never success itself: it routes
# the outcome into the same BlueZ-verified branch as the textual
# markers, so the actual BlueZ connection state still decides.
def _saw_connected_event(out, mac):
    return bool(out) and ("[CHG] Device " + mac + " Connected: yes") in out


# Outcome categories returned by _classify_connect_outcome, shared by all
# four `bluetoothctl connect` attempt paths (BluetoothConnector async/sync,
# SecondaryReconnectionManager async/sync).  Plain strings rather than an
# enum so _classify's historical one-word PROCESS_RETURN trace notes keep
# their exact values (log readers and tests match on them).
OUTCOME_CLIENT_TIMEOUT = "client-side-timeout"
OUTCOME_NOT_AVAILABLE = "not-available"
OUTCOME_SUCCESS_MARKER = "success-marker"
OUTCOME_CONNECTED_EVENT = "connected-event"
OUTCOME_IN_PROGRESS = "in-progress"
OUTCOME_OTHER_FAILURE = "other-failure"


def _classify_connect_outcome(
    out,
    mac=None,
    connect_marker="",
    already_connected_marker="",
    in_progress_marker="",
    not_available_marker=None,
):
    """Pure, side-effect-free classification of one `bluetoothctl connect`
    outcome (B4 deduplication).  Returns exactly one of the OUTCOME_*
    constants above.

    This centralizes ONLY the marker matching -- the predicates that read
    the subprocess output.  It deliberately does NOT decide routing
    (terminal vs verify vs poll vs retry): the four attempt loops keep
    their own branch logic, because their semantics are intentionally not
    interchangeable.  In particular reconnect consumes neither the
    not-available category (it passes no marker, so a "Device not
    available" output classifies as other-failure and burns the retries
    exactly as before -- see the characterization tests) nor the [CHG]
    Connected event (it passes mac=None), and it routes client-side
    timeouts into its poll path while the connector verifies once.

    Precedence (mirrors the connector attempt loops' branch order):
      1. out is None                                        -> CLIENT_TIMEOUT
      2. not_available_marker in out                        -> NOT_AVAILABLE
                                                               (only when a
                                                               marker is given)
      3. "[CHG] Device <mac> Connected: yes" in out         -> CONNECTED_EVENT
                                                               (only when mac
                                                               is given)
      4. connect_marker / already_connected_marker in out   -> SUCCESS_MARKER
      5. in_progress_marker in out                          -> IN_PROGRESS
      6. anything else                                      -> OTHER_FAILURE

    Empty/None markers are skipped rather than matched (an empty marker is
    a substring of every output); production settings always carry real
    marker strings.
    """
    if out is None:
        return OUTCOME_CLIENT_TIMEOUT
    if not_available_marker and not_available_marker in out:
        return OUTCOME_NOT_AVAILABLE
    if mac and _saw_connected_event(out, mac):
        return OUTCOME_CONNECTED_EVENT
    if (connect_marker and connect_marker in out) or (
            already_connected_marker and already_connected_marker in out):
        return OUTCOME_SUCCESS_MARKER
    if in_progress_marker and in_progress_marker in out:
        return OUTCOME_IN_PROGRESS
    return OUTCOME_OTHER_FAILURE


def _classify(out, in_progress_marker, connect_marker, already_connected_marker, mac=None):
    """One-word classification of a `bluetoothctl connect` result, for
    the PROCESS_RETURN trace note.  Mirrors the branching in _attempt()/
    the sync fallback below exactly, so the trace note always matches
    what the code actually did with this outcome.

    B4: delegates to the shared pure classifier.  It passes no
    not-available marker, so the note vocabulary is unchanged -- a
    "Device not available" output is still noted "other-failure" here
    even though the attempt loops route it to their terminal branch via
    their own classification call.  (For an output containing BOTH the
    success marker and the InProgress marker -- never observed from real
    bluetoothctl -- the note now follows the attempt loops' own
    precedence, success-marker, which the previous inline order got
    backwards relative to the routing it claimed to mirror.)"""
    return _classify_connect_outcome(
        out,
        mac=mac,
        connect_marker=connect_marker,
        already_connected_marker=already_connected_marker,
        in_progress_marker=in_progress_marker,
    )


# Canonical effective-volume resolution shared by the GattManager,
# BluetoothConnector, and SecondaryReconnectionManager call paths (each
# keeps its own thin method for signature stability; see
# tests/test_effective_volume_consolidation.py).  Owned by
# bluetooth/volume_selection.py since the architecture remediation moved it
# out of this module: gatt_manager must not import the whole connector for
# one pure policy function.  This re-export keeps the historical import
# path (and the identity ``connector._effective_volume is
# volume_selection._effective_volume``) working.
from .volume_selection import _effective_volume  # noqa: F401,E402  (deliberate re-export)


class BluetoothConnector:
    def __init__(
        self,
        context,
        backend,
        device_manager,
        connection_delay,
        asha_process,
        packet_loss,
        reconnect_manager,
        settings: BluetoothConnectorSettings,
        logger,
        async_manager: AsyncEventLoopManager = None,
        asha_monitor=None,
        cmd_settings=None,
        audio_start_submitter=None,
        post_connect_executor=None,
        tracer=None,
        dfu_settings=None,
        removal_policy=None,
        pair_gate=None,
    ):
        self._dispatch_settings = ConnectionDispatchSettings.capture(settings)
        self._preparation_settings = ConnectorPreparationSettings.capture(settings)
        self._failure_removal_settings = ConnectionFailureRemovalSettings.capture(settings)
        # REMOVAL.* policy executor; None (minimal/test wiring) disables every
        # removal policy and every gate that consults it.
        self._removal_policy = removal_policy
        # BT.PAIR_BEFORE_CONNECT gate; None (minimal/test wiring or the
        # registered default) leaves the connect-first behavior untouched.
        self.pair_gate = pair_gate
        # Terminal classification of the last finished attempt per mac
        # (lower -> 'not_available'): set by the attempt loops when BlueZ
        # reports the device object missing, consumed by
        # _remove_failed_connection (the off-loop removal decision point).
        self._terminal_not_available = set()
        self._terminal_lock = threading.Lock()
        self._retry_settings = ConnectionRetrySettings.capture(settings)
        self._delay_settings = ConnectorDelaySettings.capture(settings)
        self._attempt_budget_settings = ConnectionAttemptBudgetSettings.capture(settings)
        self._timing_settings = ConnectionTimingSettings.capture(settings)
        self._diagnostic_settings = ConnectionDiagnosticSettings.capture(settings)
        self._cooldown_settings = ConnectionCooldownSettings.capture(settings)
        self._worker_settings = ConnectionWorkerSettings.capture(settings)
        self._dfu_profile = DfuFilterSettings.capture(dfu_settings)
        self._name_profile = DeviceNameSettings.capture(context)
        self._outcome_settings = ConnectionOutcomeSettings.capture(settings)
        self._verification = ConnectionVerificationSettings.from_settings(settings)
        # Validated before the connect semaphore exists.
        self._attempt_settings = ConnectorAttemptSettings.capture(settings)
        self.settings = settings
        self.logger = logger
        self.tracer = tracer if tracer is not None else NullConnectTracer()
        self.runtime = context.runtime
        self.event_bus = context.event_bus
        self.backend = backend
        self.device_manager = device_manager
        self._connection_delay = connection_delay
        self._asha_proc = asha_process
        self.packet_loss = packet_loss
        self._reconnect_manager = reconnect_manager
        self._context = context  # keep reference for live mode_override reads
        self._allow_mac_replace = self._preparation_settings.allow_mac_replacement
        self._primary_devices = self._name_profile.primary_devices
        self._secondary_devices = self._name_profile.secondary_devices
        self._blacklist = self._name_profile.blacklist
        self._re_mac = context.re_mac
        self._volume_value = context.volume_value
        self._volume_sec_value = context.volume_sec_value
        self._loudness = context.loudness
        self._reset_on_failure = False
        self._reconnect = context.reconnect
        self._connect_semaphore = threading.Semaphore(self._worker_settings.max_concurrent_connect_attempts)
        self._connect_max_retries = self._retry_settings.connect_max_retries
        self._retry_delay = self._delay_settings.retry_delay
        self._connect_attempt_timeout = self._attempt_budget_settings.connect_attempt_timeout
        self._use_dbus = self._attempt_settings.use_dbus
        self._use_async = self._dispatch_settings.enable_async_loop
        self._async_manager = async_manager if self._use_async else None
        self._bt_cmd = list(self._verification.argv)
        # bluetoothctl connect verb (BTP.CONNECT_CMD via settings.bt_connect_cmd).
        self._connect_cmd = self._attempt_settings.connect_cmd
        # BlueZ's response to a `connect` issued while a Connect() D-Bus
        # call for this mac is already outstanding -- ours (a prior
        # retry iteration whose subprocess we gave up waiting on, but
        # which bluetoothd keeps processing after the client dies) or,
        # after a top-level attempt exhausts its retries and releases
        # the attempt guard, a fresh top-level attempt's first try.
        # Recognizing this string is what lets _attempt() poll for the
        # actual outcome instead of blindly re-issuing `connect`, which
        # is what produced repeated "Failed to connect: ...InProgress"
        # lines while the FIRST attempt was still resolving.
        self._in_progress_marker = self._outcome_settings.bt_in_progress_marker
        self.remove_on_timeout = self._failure_removal_settings.remove_on_timeout
        self._connection_attempts = set()
        self._attempts_lock = threading.Lock()
        # Preserve disabled legacy direct construction versus configured 30s default.
        self._connect_failure_cooldown = self._cooldown_settings.connect_failure_cooldown
        self._cooldown_threshold = self._cooldown_settings.connect_failure_cooldown_threshold
        self._failure_history_max = self._cooldown_settings.connect_failure_history_max
        # Grace wait between terminate and kill of a live `bluetoothctl
        # connect` client (APP.CONNECT_PROC_KILL_WAIT).
        self._connect_proc_kill_wait = self._timing_settings.connect_proc_kill_wait
        # Interruptible pre-connect delay poll step
        # (APP.PRE_CONNECT_POLL_INTERVAL).
        self._pre_connect_poll_interval = self._timing_settings.pre_connect_poll_interval
        # Bounded timeout for the authoritative D-Bus Connected probe
        # (APP.DBUS_PROBE_TIMEOUT).
        self._dbus_probe_timeout = self._timing_settings.dbus_probe_timeout
        # Fallback post-connect executor size (APP.POST_CONNECT_POOL_SIZE)
        # -- used only when BluetoothManager does not supply the executor.
        self._post_connect_pool_size = self._worker_settings.post_connect_pool_size
        # Raw output excerpt length in connect-retry log lines
        # (APP.CONNECT_RAW_SNIPPET_CHARS).
        self._connect_raw_snippet_chars = self._diagnostic_settings.connect_raw_snippet_chars
        # Terminal "device object missing" classification marker
        # (BTP.DEVICE_NOT_AVAILABLE_MARKER).
        self._device_not_available_marker = self._verification.missing_marker
        self._failure_counts = {}
        self._failure_last_ts = {}
        self._failure_lock = threading.Lock()
        # MACs whose in-flight attempt became irrelevant because a
        # PRIMARY_ONLY primary already connected.  Checked after
        # _connect_device returns and at the start of the post-connect
        # tail so an alternate cannot trigger another connection /
        # post-connect path even if its bluetoothctl call cannot be
        # cancelled in time.
        #
        # Episode-scoped: the marks describe "a primary won THIS
        # selection episode", not a permanent verdict on the MAC.  They
        # are cleared by clear_obsolete_alternates() when the primary
        # disconnects (wired from BluetoothManager._on_device_disconnected);
        # without that, an alternate MAC is a permanent liveness dead-end
        # -- every later attempt is cancelled as obsolete even with no
        # primary connected.
        self._obsolete_attempts = set()
        self._obsolete_lock = threading.Lock()
        # Live `bluetoothctl connect` Popen objects, keyed by mac.lower(),
        # so suppress_obsolete_alternates can terminate an alternate's
        # client.  Only populated on the production Popen path; tests
        # that patch cached_cmd never register one (they can inject).
        self._connect_procs = {}
        self._procs_lock = threading.Lock()
        self._asha_monitor = asha_monitor
        self._cmd_settings = cmd_settings
        self._semaphore_timeout = self._worker_settings.semaphore_timeout
        self._async_timeout_buffer = self._attempt_budget_settings.async_timeout_buffer
        # Process-terminal shutdown signal.  Set by Application.shutdown()
        # (via BluetoothManager.begin_shutdown()).  Checked at each step
        # of _run_post_connect_tail and again inside _start_asha_safely
        # after the ASHA lifecycle lock is acquired, so that a tail
        # already in flight when shutdown begins cannot (a) wait out
        # trust_and_pair / disable_discoverable_pairable GATT timeouts
        # (BTP.GATT_TIMEOUT ~ 6-10s per call; two calls per tail) or
        # (b) race past asha_monitor.stop() and spawn a fresh ASHA
        # subprocess after the monitor has been shut down -- an orphan
        # because ASHA runs with os.setsid and survives the parent's
        # eventual os._exit(1).  Never cleared: process-terminal signal.
        # Partial restarts do not call begin_shutdown().
        self._shutdown_pending = False

        # Futures for connection attempts currently scheduled on the
        # shared async event loop.  Tracked so begin_shutdown() can
        # cancel them while the loop is still alive.  Without this a
        # worker already blocked in future.result() waits out
        # APP.CONNECT_ATTEMPT_TIMEOUT + APP.CONNECT_ASYNC_TIMEOUT_BUFFER
        # (default random:25.0,45.0 + 2.0, i.e. 27-47 s) on a loop that
        # has already stopped and will never run the coroutine -- long
        # past the shutdown watchdog's 15 s, forcing os._exit(1).
        self._inflight_futures = set()
        self._inflight_by_mac = {}
        self._inflight_lock = threading.Lock()

        # Post-connect tail executor.  Supplied by BluetoothManager so it
        # can be lifecycle-managed alongside the audio-start executor and
        # the rest of the bluetooth subsystem.  If not supplied, fall
        # back to an internal executor so the connector remains usable
        # in isolation (tests, minimal wiring).  In that fallback case,
        # close() must be called to shut the executor down; otherwise
        # its worker threads will be joined by Python's process-wide
        # ThreadPoolExecutor atexit hook, which can keep the process
        # alive past the shutdown watchdog.
        if post_connect_executor is not None:
            self._post_connect_executor = post_connect_executor
            self._owns_post_connect_executor = False
        else:
            self._post_connect_executor = ThreadPoolExecutor(
                max_workers=self._post_connect_pool_size, thread_name_prefix="post-connect"
            )
            self._owns_post_connect_executor = True

        # Optional callback that submits a "maybe start audio combiner"
        # task to the audio-start executor owned by BluetoothManager.
        # Used by _start_asha_safely to re-evaluate combiner start after
        # ASHA comes up, since the earlier DeviceConnected-triggered
        # check may have run before the ASHA sink existed.
        self._audio_start_submitter = audio_start_submitter

    def set_reset_on_failure(self, value):
        self._reset_on_failure = value

    def begin_shutdown(self):
        """Signal that a full application shutdown is in progress.

        Checked at each step of _run_post_connect_tail and again inside
        _start_asha_safely after the ASHA lifecycle lock is acquired,
        so that a tail already running on the post-connect executor
        returns promptly instead of waiting out trust_and_pair /
        disable_discoverable GATT timeouts and cannot race past
        asha_monitor.stop() to spawn an orphan ASHA subprocess.

        Also cancels connection attempts already scheduled on the shared
        async event loop.  This must happen here, before the service
        container stops the AsyncEventLoopManager, because cancelling a
        cross-thread future needs the loop to still be running in order
        to deliver the cancellation.  Application.shutdown() calls this
        before services.shutdown(), so the ordering holds.

        Idempotent.  _shutdown_pending is never cleared: this is a
        process-terminal signal.  Partial restarts do not call this,
        so the tail continues to run normally during a partial restart.
        """
        with self._inflight_lock:
            self._shutdown_pending = True
            pending = list(self._inflight_futures)
        for future in pending:
            try:
                future.cancel()
            except RuntimeError as e:
                # The loop closed before the cancellation could be
                # delivered.  The waiting worker falls back to its own
                # result() timeout; nothing further can be done here.
                self.logger.debug(
                    "Could not cancel in-flight connection attempt: %s", e)

    def _remove_failed_connection(self, mac, future=None):
        """Failure cleanup is not cancellation cleanup.

        Serialize the removal decision/call with begin_shutdown. A removal
        already started before shutdown cannot be remotely undone; no new
        removal may start after the shutdown barrier. Partial restart never
        sets that process-terminal barrier.
        """
        with self._inflight_lock:
            if (self._shutdown_pending or self._is_obsolete(mac)
                    or (future is not None and future.cancelled())):
                self.logger.debug("Skipping failure removal for %s: attempt cancelled/shutting down", mac)
                return
            if self.remove_on_timeout:
                self.backend.remove(mac)
        # REMOVAL.ON_CONNECT_FAILURE / REMOVAL.ON_RETRY_EXHAUSTED: independent,
        # default-disabled policies evaluated at this same guarded, off-loop
        # decision point. A full attempt that returns False has by definition
        # exhausted its configured tries (or ended terminally).  getattr keeps
        # minimal/test wiring (constructors bypassed) working.
        removal = getattr(self, '_removal_policy', None)
        if removal is not None:
            with self._terminal_lock:
                permanent = mac.lower() in self._terminal_not_available
                self._terminal_not_available.discard(mac.lower())
            try:
                removal.remove_for_connection_failure(
                    mac, permanent=permanent, retry_exhausted=True)
            except Exception:
                # A failed policy removal leaves stale device
                # state behind and was invisible at DEBUG (default level
                # INFO).  Not a hot loop -- one call per failed connect --
                # so a plain warning with the traceback is safe.
                self.logger.warning("Policy removal for %s failed", mac,
                                    exc_info=True)

    def close(self):
        """Shut down any executor this connector owns.

        When the manager supplies a post-connect executor (production
        path), this is a no-op because the manager handles its lifecycle
        via BluetoothManager.stop().  When the connector was constructed
        in isolation (tests, minimal wiring), this shuts down the
        fallback executor it created so its worker threads do not pin
        the process open past shutdown via the process-wide
        ThreadPoolExecutor atexit join.

        Safe to call multiple times; idempotent after the first call.
        """
        if self._owns_post_connect_executor and self._post_connect_executor is not None:
            try:
                self._post_connect_executor.shutdown(wait=False, cancel_futures=True)
            except TypeError:
                # Python < 3.9 fallback (cancel_futures unsupported); unreachable
                # under requires-python >= 3.10, kept as is.
                self._post_connect_executor.shutdown(wait=False)
            self._post_connect_executor = None
        with self._procs_lock:
            leftover = list(self._connect_procs.values())
            self._connect_procs.clear()
        for proc in leftover:
            self._kill_proc(proc)

    @property
    def _mode_override(self):
        return self._context.mode_override

    def _try_acquire_attempt(self, mac: str) -> bool:
        with self._attempts_lock:
            if mac in self._connection_attempts:
                return False
            self._connection_attempts.add(mac)
            return True

    def _release_attempt(self, mac: str):
        with self._attempts_lock:
            self._connection_attempts.discard(mac)

    # ------------------------------------------------------------------
    # Per-mac connect-failure cooldown (2026-09-21 follow-up).
    #
    # The incident: stale-RPA objects of the rotating-address aids are
    # re-enumerated on every discovery pass, match by name, and were
    # re-dispatched INSTANTLY after each failure (scanner releases the
    # processed entry on failure so "a fresh discovery is a legitimate
    # retry").  Two stale RPAs thus monopolised both device slots with
    # hung connects, cycle after cycle, and the aid's CURRENT RPA rarely
    # won a slot ("device slot capacity full").  An earlier change made each such
    # failure fast (terminal on the first "not available"), but the
    # re-dispatch loop itself remained instant.
    #
    # Mechanism: count CONSECUTIVE failed connect attempts per mac.
    # After COOLDOWN_THRESHOLD consecutive *definitive* failures (timeout,
    # InProgress exhausted, client-side bluetoothctl timeout, Device1
    # disappeared, or any other real connect failure) the mac is put on a
    # cooldown for settings.connect_failure_cooldown seconds.  While
    # cooling:
    #   * the scanner's dispatch gate (cheap, in-memory, wired via
    #     set_cooldown_check) rejects rediscoveries BEFORE the connect
    #     pool -- no worker, no slot, no spawn, no probe hot loop;
    #   * this connector's own gate (AFTER the BlueZ adopt probe, BEFORE
    #     reserve_slot) guarantees that no code path -- including direct
    #     callers -- can spawn a doomed `connect` or occupy a slot.
    # Both gates deliberately sit so that an ALREADY-CONNECTED device is
    # still adopted during its cooldown window (manual connection while
    # cooling -> adopted as soon as a dispatch reaches the connector).
    # A single definitive failure starts the cooldown; a cooling mac is
    # not logged as "retry eligible".  Capacity/semaphore/filter rejections
    # still do not count.  Success (or adoption) clears the mac's history.
    # The live values come from settings (APP.CONNECT_FAILURE_COOLDOWN_*,
    # self._cooldown_threshold / self._failure_history_max set in
    # __init__).

    def _connect_failure_count(self, mac: str) -> int:
        with self._failure_lock:
            return self._failure_counts.get(mac.lower(), 0)

    def connect_failure_cooldown_remaining(self, mac: str) -> float:
        """Seconds left in this mac's connect-failure cooldown (0.0 = clear).

        Pure in-memory math (monotonic clock + dict lookups) -- safe to
        call for every scan line from the scanner's dispatch gate.
        """
        cooldown = self._connect_failure_cooldown
        if cooldown <= 0:
            return 0.0
        key = mac.lower()
        with self._failure_lock:
            count = self._failure_counts.get(key, 0)
            if count < self._cooldown_threshold:
                return 0.0
            last = self._failure_last_ts.get(key)
        if last is None:
            return 0.0
        return max(0.0, cooldown - (time.monotonic() - last))

    def _record_connect_failure(self, mac: str):
        """Count one failed connect attempt for this mac (cooldown bookkeeping).

        Called ONLY from paths where an actual connect attempt was made
        (slot reserved, spawn or D-Bus Connect issued) -- capacity,
        semaphore, filter and attempt-guard rejections are NOT device
        failures and must not start a cooldown.
        """
        if self._connect_failure_cooldown <= 0:
            return
        key = mac.lower()
        with self._failure_lock:
            if (len(self._failure_counts) >= self._failure_history_max
                    and key not in self._failure_counts):
                self._failure_counts.clear()
                self._failure_last_ts.clear()
            self._failure_counts[key] = self._failure_counts.get(key, 0) + 1
            self._failure_last_ts[key] = time.monotonic()

    def _clear_connect_failures(self, mac: str):
        """Forget this mac's failure history (success / adoption)."""
        key = mac.lower()
        with self._failure_lock:
            self._failure_counts.pop(key, None)
            self._failure_last_ts.pop(key, None)

    def _is_obsolete(self, mac: str) -> bool:
        with self._obsolete_lock:
            return mac.lower() in self._obsolete_attempts

    def _live_primary_mac(self):
        """MAC of a currently-connected primary, or None."""
        lister = getattr(self.device_manager, "list_connected", None)
        if not callable(lister):
            return None
        try:
            for mac, _name, dtype in lister():
                if dtype == "primary":
                    return mac
        except Exception:
            return None
        return None

    def suppress_obsolete_alternates(self, keep_mac: str):
        """PRIMARY_ONLY: mark every in-flight attempt except keep_mac
        obsolete, cancel its asyncio future, and terminate its
        bluetoothctl client.  Does not cancel the kept (primary) MAC.
        """
        keep = (keep_mac or "").lower()
        with self._obsolete_lock:
            with self._attempts_lock:
                others = [m for m in self._connection_attempts if m.lower() != keep]
            for m in others:
                self._obsolete_attempts.add(m.lower())
        inflight = getattr(self, "_inflight_by_mac", None) or {}
        with self._inflight_lock:
            for m, fut in list(inflight.items()):
                if m != keep:
                    try:
                        fut.cancel()
                    except Exception:
                        pass
        with self._procs_lock:
            for m, proc in list(self._connect_procs.items()):
                if m != keep:
                    self._kill_proc(proc)
                    self._connect_procs.pop(m, None)

    def clear_obsolete_alternates(self):
        """End the PRIMARY_ONLY suppression episode.

        Called when the primary disconnects (BluetoothManager.
        _on_device_disconnected).  The obsolete marks exist to keep a
        suppressed alternate from completing its connection / post-connect
        path WHILE the primary that won the episode is connected.  Once
        that primary is gone, a rediscovered alternate is a legitimate
        candidate again: without this clear, every later attempt for the
        marked MAC would be cancelled at the _is_obsolete gates as
        "obsolete alternate; primary already selected" -- even with no
        primary in the session -- permanently locking the MAC out of
        autonomous reconnection.

        Idempotent; no-op when nothing was marked.  A new primary
        success simply re-marks the alternates in flight at that moment
        via suppress_obsolete_alternates().
        """
        with self._obsolete_lock:
            if self._obsolete_attempts:
                self._obsolete_attempts.clear()

    def _kill_proc(self, proc):
        if proc is None:
            return
        try:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=self._connect_proc_kill_wait)
                except Exception:
                    # The process outliving the grace wait is the EXPECTED
                    # trigger for the kill below; it stays unlogged.
                    try:
                        proc.kill()
                    except Exception as e:
                        # A failed kill leaves the connect
                        # process running; that must be visible (it was
                        # swallowed silently).  Disjoint failure mode
                        # from the outer handler: this one covers kill()
                        # itself raising.
                        self.logger.warning(
                            "kill connect proc %s: kill() failed: %s",
                            getattr(proc, 'pid', '?'), e)
        except Exception as e:
            # terminate()/poll() itself failed -- the connect
            # process cleanup did not happen.  Raised from DEBUG to
            # WARNING; fires once per timed-out connect attempt, not in
            # a loop.
            self.logger.warning("kill connect proc: %s", e)

    def _run_connect_cmd(self, mac, timeout):
        """Issue `bluetoothctl connect`. Production uses Popen so
        suppress_obsolete_alternates can terminate the client; tests
        that patch cached_cmd keep the cached_cmd path.
        """
        # BTP.CONNECT_CMD, validated nonblank by the attempt profile.
        connect_cmd = self._connect_cmd
        if cached_cmd is _PRODUCTION_CACHED_CMD:
            return self._popen_connect(mac, timeout)
        return cached_cmd(
            self._bt_cmd + [connect_cmd, mac],
            ttl=0,
            timeout=timeout,
            cmd_settings=self._cmd_settings,
        )

    def _popen_connect(self, mac, timeout):
        key = mac.lower()
        # BTP.CONNECT_CMD, validated nonblank by the attempt profile.
        connect_cmd = self._connect_cmd
        try:
            proc = subprocess.Popen(
                self._bt_cmd + [connect_cmd, mac],
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                **helper_text.current().popen_kwargs(),
            )
        except Exception as e:
            self.logger.debug("popen connect %s: %s", mac, e)
            return None
        with self._procs_lock:
            self._connect_procs[key] = proc
        try:
            try:
                out, _ = proc.communicate(timeout=timeout)
            except subprocess.TimeoutExpired:
                self._kill_proc(proc)
                return None
            return out
        finally:
            with self._procs_lock:
                if self._connect_procs.get(key) is proc:
                    self._connect_procs.pop(key, None)
            # communicate() closes the pipe when it completes; after a timeout it is
            # still open, so close it here rather than leave it to garbage collection.
            stdout = getattr(proc, "stdout", None)
            if stdout is not None and not stdout.closed:
                try:
                    stdout.close()
                except Exception:
                    pass

    def handle_device_found(self, mac, name) -> bool:
        recovery = getattr(self, "controller_recovery", None)
        if recovery is None or not recovery.settings.restart_enabled:
            return self._handle_device_found(mac, name)
        # Nonblocking admission: existing attempts finish, but no new attempt
        # may race an optional controller cycle. Disabled path is unchanged.
        with recovery.attempt() as admitted:
            if not admitted:
                self.tracer.cancelled(mac, "controller recovery pending/in progress")
                return False
            return self._handle_device_found(mac, name)

    def _controller_result(self, dtype, success):
        recovery = getattr(self, "controller_recovery", None)
        if recovery is not None and not self._shutdown_pending:
            recovery.result(dtype, success)

    def _handle_device_found(self, mac, name) -> bool:
        """Evaluate a discovered device and, if appropriate, connect to it.

        Returns True when the device is (or is already) connected, False
        otherwise.  BluetoothScanner uses this to decide whether to keep
        the mac in its de-duplication set or release it so a later
        discovery pass can retry -- matching the monolith, which called
        processed_devices.discard(mac) on every failure path of
        handle_new_device.

        A device that is filtered out by PRIMARY_ONLY / SECONDARY_ONLY or
        by the blacklist returns False, so it is retried cheaply on the
        next pass rather than permanently retired; the filter itself is
        unchanged and still rejects it every time.
        """
        dtype = "primary" if any(p in name for p in self._primary_devices) else "secondary"
        reject_reason = self._reject_reason(mac, name, dtype)
        if reject_reason is not None:
            # Specific reason (blacklist / mac pattern / PRIMARY_ONLY /
            # SECONDARY_ONLY) so the DEBUG trace shows WHY a device was
            # not dispatched instead of a lumped "filtered" bucket.
            self.tracer.rejected(mac, reject_reason)
            return False
        if self.device_manager.is_connected(mac):
            self._controller_result(dtype, True)
            self.tracer.result(mac, True, note="already connected (device_manager)")
            return True
        if self._connection_delay.is_active():
            self.tracer.rejected(mac, "connection delay active")
            return False
        if not self._try_acquire_attempt(mac):
            # Another worker is already attempting this mac; treat as
            # in-flight rather than failed so we do not re-submit it.
            # This -- not a bug in the scanner's own dedup -- is the
            # mechanism that answers "why did another connect get
            # issued while one was in progress": this guard prevents
            # CONCURRENT handle_device_found calls for the same mac from
            # overlapping, but it is released (see the outer finally
            # below) as soon as ANY one top-level call finishes, success
            # or failure -- including a failure caused by BlueZ still
            # working on the connection in the background.  A later,
            # separate top-level call (a fresh scanner MATCH) is then
            # free to start a NEW attempt while that background
            # operation is still unresolved.  The actual fix for that is
            # in _connect_via_bluetoothctl: an ambiguous outcome
            # (timeout or BlueZ's own InProgress response) makes this
            # attempt poll for the real outcome instead of both (a)
            # issuing a redundant `connect` itself and (b) giving up so
            # quickly that a fresh top-level attempt collides with it.
            self.tracer.rejected(mac, "connection attempt already in-flight (attempt guard held)")
            return True

        connected = False
        # True while THIS call still owns the attempt guard for `mac`.  The success
        # path hands it back early (before the DeviceConnected publish), after which
        # another worker may legitimately take the guard for the same mac; the
        # final release below must then leave it alone.
        attempt_held = True
        try:
            # BlueZ-authoritative pre-check: if the device is ALREADY
            # connected (manual connection, device-initiated reconnect,
            # another agent), spawning our own `bluetoothctl connect`
            # would return an instant success marker -- BlueZ no-ops a
            # Connect() on an already-connected device -- which this
            # attempt would then misattribute to itself (the 2026-09-21
            # run adopted the manual hearing-aid connection exactly this way:
            # PROCESS_SPAWN -> success-marker within the same second ->
            # "Connected: yes" verify -> claimed as its own success).
            # Adopt the connection deterministically instead: no spawn,
            # an explicit RESULT note, session bookkeeping and the
            # normal post-connect tail.
            if self._adopt_if_already_connected(mac, name, dtype):
                # Adopted == the device IS connected; its failure history
                # is obsolete.
                self._clear_connect_failures(mac)
                self._controller_result(dtype, True)
                if dtype == "primary" and self._mode_override == "primary_only":
                    self.suppress_obsolete_alternates(mac)
                return True

            # PRIMARY_ONLY: once a valid primary is in the session, do
            # not start a new attempt for any other MAC.  After the
            # adopt probe so an already-connected alternate can still
            # be adopted if it IS the selected primary; before
            # reserve_slot so an alternate never occupies a slot.
            selected_primary = self._live_primary_mac()
            if selected_primary and selected_primary.lower() != mac.lower():
                self.tracer.rejected(
                    mac, "primary already connected; alternate suppressed")
                return False

            # Connector-side cooldown gate (defense in depth -- the
            # scanner gate upstream suppresses the redispatch hot loop;
            # this one guarantees no code path reaches a spawn).  It is
            # placed AFTER the adopt probe on purpose (an already-
            # connected device is adopted even while cooling) and BEFORE
            # reserve_slot (a cooling mac never occupies a device slot).
            cooldown_left = self.connect_failure_cooldown_remaining(mac)
            if cooldown_left > 0:
                self.tracer.rejected(
                    mac,
                    "connect failure cooldown active "
                    "(%.1fs remaining after %d consecutive failed attempt(s))" % (
                        cooldown_left, self._connect_failure_count(mac)))
                return False

            # WORKER_START -> PROCESS_SPAWN phase accounting.  A real-
            # hardware trace showed ~1.966 s between the scanner worker
            # picking up a match and the `bluetoothctl connect`
            # subprocess being issued.  Rather than guessing (async-loop
            # scheduling? bluetoothctl startup? executor/lock delay?),
            # every phase between WORKER_START and _connect_device is
            # timed individually and emitted as one DEBUG breakdown line
            # right before PROCESS_SPAWN.  (Measured answer: the default
            # APP.PRE_CONNECT_DELAY is random:1.5,2.5 s -- a deliberate
            # configured settle sleep, by far the largest contributor.)
            t_worker = time.monotonic()
            phase_times = {}

            if not self.device_manager.reserve_slot(mac, dtype):
                self.tracer.cancelled(mac, "deferred: device slot capacity full")
                self.logger.dev("Slot reservation failed for %s (%s)", name, dtype, dtype=dtype)
                self.tracer.rejected(mac, "device slot capacity full")
                return False
            phase_times["slot_reserve"] = time.monotonic() - t_worker

            acquired = False
            t_sem = time.monotonic()
            try:
                if not self._connect_semaphore.acquire(timeout=self._semaphore_timeout):
                    self.device_manager.release_slot(mac)
                    self.tracer.rejected(mac, "max concurrent connect attempts reached (semaphore timeout)")
                    return False
                acquired = True
                phase_times["semaphore_acquire"] = time.monotonic() - t_sem

                @contextlib.contextmanager
                def _cleanup():
                    try:
                        yield
                    finally:
                        if not self.device_manager.is_connected(mac):
                            self.device_manager.release_slot(mac)

                with _cleanup():
                    t_mr = time.monotonic()
                    self._replace_stale_mac(mac, name)
                    phase_times["mac_replace_check"] = time.monotonic() - t_mr

                    t_pd = time.monotonic()
                    pre_delay = self._pre_connect_settle(mac)
                    phase_times["pre_connect_delay"] = time.monotonic() - t_pd
                    if self._shutdown_pending or self._is_obsolete(mac):
                        self.tracer.cancelled(
                            mac,
                            "shutdown" if self._shutdown_pending
                            else "obsolete alternate; primary already selected")
                        return False

                    t_done = time.monotonic()
                    total_since_worker = t_done - t_worker
                    # One DEBUG line per connect attempt: cheap, and lets
                    # a real-hardware run answer "where did the
                    # WORKER_START -> PROCESS_SPAWN time actually go"
                    # without any re-instrumentation.
                    self.logger.debug(
                        "[PRE-CONNECT-TIMING] mac=%s %s total_since_worker_start=%.3fs "
                        "(PROCESS_SPAWN follows; pre_connect_delay configured=%.3fs)",
                        mac,
                        " ".join(f"{k}={v:.3f}s" for k, v in phase_times.items()),
                        total_since_worker,
                        pre_delay,
                    )

                    connect_outcome = False
                    try:
                        connect_outcome = self._connect_device(mac, dtype)
                    except Exception as e:
                        # An unexpected attempt error must still produce
                        # exactly one terminal RESULT trace: without
                        # this, the per-mac state machine stays
                        # CONNECTING forever and the scanner's state
                        # gate suppresses every future rediscovery with
                        # "already connecting (attempt in flight)" --
                        # the device can then never be connected
                        # autonomously again.
                        self.logger.error(
                            "Connection attempt to %s raised: %s", mac, e,
                            exc_info=True)
                    obsolete = self._is_obsolete(mac)
                    if obsolete:
                        # A PRIMARY_ONLY primary connected while this
                        # alternate was in flight.  The result must not
                        # take the post-connect/ASHA path even if BlueZ
                        # happened to complete the link.
                        self.tracer.cancelled(
                            mac, "obsolete alternate; primary already selected")
                        if connect_outcome:
                            try:
                                self.backend.disconnect(mac)
                            except Exception as e:
                                self.logger.debug(
                                    "disconnect obsolete alternate %s: %s", mac, e)
                            connect_outcome = False
                    else:
                        self.tracer.result(mac, connect_outcome)
                    if connect_outcome:
                        connected = True
                        # Success forgets this mac's failure history so a
                        # much later disconnect starts from a clean slate.
                        self._clear_connect_failures(mac)
                        default_vol = self._volume_sec_value if dtype == "secondary" else self._volume_value
                        self.device_manager.add(mac, name, dtype, default_vol, reserved=True)
                        self._controller_result(dtype, True)
                        if dtype == "primary" and self._mode_override == "primary_only":
                            self.suppress_obsolete_alternates(mac)
                        self.logger.dev("Connected %s (%s)", name, dtype, dtype=dtype)
                        log_snapshot(
                            self.logger, f"after connection ({dtype})",
                            async_manager=self._async_manager, runtime=self.runtime,
                            executors={"post_connect_executor": self._post_connect_executor},
                            asha_monitor=self._asha_monitor,
                        )

                        # Release connection-attempt bookkeeping as soon as
                        # the device is logically connected.  This MUST
                        # happen before event_bus.publish(DeviceConnected(...))
                        # because that publish is synchronous and one of its
                        # subscribers (BluetoothManager._on_device_connected)
                        # enqueues work that can block for many seconds.  If
                        # these releases were placed after the publish, they
                        # would inherit that delay and defeat their purpose
                        # of freeing the attempt slot and connection permit
                        # for legitimate reconnection attempts during partial
                        # restarts.
                        self._release_attempt(mac)
                        attempt_held = False

                        # Release the semaphore early as well.  Setting
                        # acquired=False prevents the outer finally from
                        # releasing it a second time, which would
                        # over-increment the semaphore and allow more than
                        # the configured maximum concurrent connections.
                        if acquired:
                            self._connect_semaphore.release()
                            acquired = False

                        self.event_bus.publish(DeviceConnected(mac=mac))

                        # Dispatch the post-connect tail to a dedicated
                        # executor.  The tail is bound by GATT timeouts
                        # (trust/pair makes two sequential calls, worst
                        # case ~20s; disable_discoverable_pairable is
                        # similar), and running it inline on the
                        # connect_pool worker pins that worker for the
                        # full duration, which is what caused the pool
                        # exhaustion under rapid repeated restarts.
                        try:
                            self._post_connect_executor.submit(
                                self._run_post_connect_tail, mac, name, dtype
                            )
                        except RuntimeError:
                            # Executor already shut down (race with stop()).
                            # Expected during shutdown; do not fall back to
                            # inline execution, since we are tearing down.
                            self.logger.debug(
                                "Post-connect executor unavailable for %s (%s)",
                                mac, dtype,
                            )
                    else:
                        self.device_manager.release_slot(mac)
                        # An actual connect attempt failed (BlueZ error,
                        # verify said not-connected, not-available terminal,
                        # timeout exhausted, or attempt raised).  Count it;
                        # after CONNECT_FAILURE_COOLDOWN_THRESHOLD
                        # consecutive failures the mac backs off for
                        # settings.connect_failure_cooldown seconds.
                        # Obsolete-alternate cancellation is not a device
                        # failure and must not start a cooldown.
                        if not obsolete:
                            self._record_connect_failure(mac)
                            self._controller_result(dtype, False)
                        if self._reset_on_failure and dtype == "primary" and not self.runtime.asha_started:
                            self.logger.warning("Primary connection failed, requesting restart")
                            self.runtime.request_restart()
            finally:
                if acquired:
                    self._connect_semaphore.release()
        finally:
            # Only release if still held (success path releases early above).
            if attempt_held:
                self._release_attempt(mac)
        return connected

    def _replace_stale_mac(self, mac: str, name: str) -> None:
        """APP.ALLOW_MAC_REPLACEMENT: forget a device record that has this
        name under a different MAC (disconnect, remove, cancel its
        reconnect) before connecting `mac`.  Not under manual pairing."""
        if self._allow_mac_replace and getattr(self.backend, "manual_pairing", None) is None:
            existing = self.device_manager.find_device_by_name(name)
            if existing and existing.mac != mac:
                # A name is not identity: while BlueZ still reports the old MAC
                # connected, `mac` is a different device (an address change
                # implies the old link is gone), so never unpair it here.
                if self.backend.is_connected(existing.mac):
                    self.logger.warning(
                        "Not replacing %s with %s: %s is still connected under the same name",
                        existing.mac, mac, existing.mac)
                    return
                self.logger.dev("MAC replacement %s -> %s", existing.mac, mac, dtype=existing.dtype)
                self.backend.disconnect(existing.mac)
                self.backend.remove(existing.mac)
                self.device_manager.remove(existing.mac)
                self._reconnect_manager.cancel(existing.mac)

    def _pre_connect_settle(self, mac: str) -> float:
        """Sleep the pre-connect settle delay, interruptibly; returns the
        configured delay (manual-pairing INITIAL_DELAY when that workflow
        is active)."""
        workflow = getattr(self.backend, "manual_pairing", None)
        pre_delay = workflow.INITIAL_DELAY if workflow is not None else self._delay_settings.pre_connect_delay
        if pre_delay > 0:
            # Interruptible: if PRIMARY_ONLY selects a
            # primary while this alternate is settling, do
            # not occupy the worker for the rest of the
            # configured delay.
            deadline = time.monotonic() + pre_delay
            while time.monotonic() < deadline:
                if self._shutdown_pending or self._is_obsolete(mac):
                    break
                time.sleep(min(self._pre_connect_poll_interval, max(0.0, deadline - time.monotonic())))
        return pre_delay

    def _adopt_if_already_connected(self, mac: str, name: str, dtype: str) -> bool:
        """Adopt an ALREADY-established BlueZ connection as ours to manage.

        Asked BEFORE this attempt spawns anything: when BlueZ already
        reports the device connected, this attempt must not issue its
        own ``bluetoothctl connect`` (BlueZ no-ops it -> instant
        "success" marker that proves nothing about who established the
        link).  Instead the connection is adopted: RESULT traced with an
        explicit external note, session bookkeeping, DeviceConnected,
        and the normal post-connect tail (trust/pair,
        services-resolved, ASHA start).

        Returns False when the backend cannot answer (tests / minimal
        wiring without ``is_connected``) or reports the device NOT
        connected -- the caller then proceeds with a real attempt.
        Never raises.  Runs under the connection attempt guard, so it
        cannot race an in-flight worker for the same mac.
        """
        probe = getattr(self.backend, "is_connected", None)
        if not callable(probe):
            return False
        try:
            already = bool(probe(mac))
        except Exception as e:
            self.logger.debug(
                "BlueZ pre-connect is_connected probe failed for %s: %s", mac, e)
            return False
        if not already:
            return False
        # Re-check the session under the attempt guard: a worker that
        # just finished releases the guard BEFORE its DeviceConnected
        # publish, so this caller can win the race in that window.
        if self.device_manager.is_connected(mac):
            self.tracer.result(mac, True, note="already connected (device_manager)")
            return True
        self.tracer.result(
            mac, True,
            note="external/already-connected per BlueZ (no connect issued)")
        default_vol = self._volume_sec_value if dtype == "secondary" else self._volume_value
        self.device_manager.add(mac, name, dtype, default_vol, reserved=False)
        self.logger.dev("Connected %s (%s, external)", name, dtype, dtype=dtype)
        self.event_bus.publish(DeviceConnected(mac=mac))
        try:
            self._post_connect_executor.submit(
                self._run_post_connect_tail, mac, name, dtype)
        except RuntimeError:
            # Executor already shut down (race with stop()); expected
            # during teardown.
            self.logger.debug(
                "Post-connect executor unavailable for %s (%s)", mac, dtype)
        return True

    def _verify_connected_detail(self, mac: str) -> str:
        """Tri-state BlueZ Connected check: 'connected', 'disconnected',
        or 'missing' (configured CLI missing-device evidence). Unknown or
        conflicting CLI output retains the legacy 'disconnected' routing;
        that value is nonconfirmation, not proof of an observed disconnection.

        Same authority as _verify_connected: D-Bus Device1.Connected
        first, bluetoothctl info text only when the property is
        unobservable.  'missing' is the fail-fast signal for a gone
        Device1 object (client-side timeout + unavailable, or
        InProgress poll watching the object disappear).
        """
        dbus_state = read_device_property_bool(
            mac, "Connected", logger=self.logger, timeout=self._dbus_probe_timeout)
        if dbus_state is True:
            return "connected"
        if dbus_state is False:
            return "disconnected"
        info = cached_cmd(
            self._verification.command(mac),
            ttl=0,
            timeout=self._connect_attempt_timeout,
            cmd_settings=self._cmd_settings,
        )
        state = self._verification.classify(info)
        # Preserve this legacy API's nonconfirmation -> disconnected routing.
        # The profile itself distinguishes explicit negative from unknown output.
        return state if state in ('connected', 'missing') else 'disconnected'

    def _verify_connected(self, mac: str) -> bool:
        """Authoritative BlueZ Connected verification for one mac.

        1. org.bluez.Device1.Connected read over the system bus (the
           same CLI channel the ServicesResolved observer uses):
           authoritative, locale-independent, and immune to
           bluetoothctl's fixed output-shape.  True/False ends the
           verification.
        2. bluetoothctl info text marker ("Connected: yes") -- the
           historical fallback, used only when the D-Bus property is
           unobservable (no busctl/dbus-send/gdbus, device object
           missing, or read failure).

        A `bluetoothctl connect` success marker is NEVER sufficient on
        its own: BlueZ no-ops Connect() on an already-connected device,
        so the marker alone cannot attribute the link to this attempt
        -- but it also cannot prove the link exists at all. Native booleans
        take priority; fallback text must contain an unambiguous configured
        positive marker, without negative or missing-device evidence. Neither
        a subprocess exit code nor this connection check proves GATT readiness.
        """
        return self._verify_connected_detail(mac) == "connected"

    def _device_still_connected(self, mac: str):
        """Tri-state BlueZ Connected re-check for the post-connect tail.

        Returns True / False from the authoritative D-Bus property read
        (the same channel -- and the same MAC->object-path resolution --
        that _verify_connected uses as its fast path).  Returns None
        when liveness cannot be observed at all (no system-bus CLI,
        device object missing, read failure, minimal/test wiring); the
        caller treats None as "no new information" and proceeds, so
        hosts where the D-Bus channel never answers keep the exact
        historical behavior.

        Never raises (read_device_property_bool is contractually
        non-raising; the guard is belt-and-suspenders for the tail
        thread, which must never die to an unexpected probe error).
        """
        try:
            return read_device_property_bool(
                mac, "Connected", logger=self.logger, timeout=self._dbus_probe_timeout)
        except Exception as e:  # pragma: no cover - defensive
            self.logger.debug(
                "Post-connect liveness probe failed for %s: %s", mac, e)
            return None

    def _run_post_connect_tail(self, mac, name, dtype):
        """Post-connect operations that can be slow due to GATT timeouts.

        Runs on the dedicated post-connect executor so the connect_pool
        worker is freed immediately after the device is marked connected.

        Each step is guarded by a _shutdown_pending check so that a tail
        already in flight when Application.shutdown() fires returns
        promptly instead of waiting out trust_and_pair /
        disable_discoverable_pairable GATT timeouts (BTP.GATT_TIMEOUT
        ~ 6-10 s per call; two calls per trust_and_pair, one call per
        disable_discoverable_pairable).  Without this, a straggling tail
        could pin a post-connect worker past shutdown and, via the
        process-wide ThreadPoolExecutor atexit join, force the shutdown
        watchdog to os._exit(1).

        _start_asha_safely re-checks _shutdown_pending after acquiring
        the ASHA lifecycle lock: a tail that reaches _start_asha_safely
        just as asha_monitor.stop() runs would otherwise block on the
        lifecycle lock, then race past the monitor's teardown and spawn
        a fresh ASHA subprocess during shutdown (orphaned because ASHA
        runs with os.setsid and survives the parent's os._exit(1)).

        Thread-safety for concurrent execution across different macs:
          - trust_and_pair(mac) is per-mac; the pool implementation pops
            a worker from the pool, uses it, and returns it, all under
            the pool's own lock.
          - disable_discoverable_pairable() is idempotent; concurrent
            invocation is harmless.
          - _start_asha_safely() is guarded by asha_lock and the
            asha_started flag; only the first caller actually starts.
          - the secondary GATT volume write is per-mac.
          - ConnectionDelayManager.start() holds its own timer lock.

        Exceptions are caught and logged so a failure in one tail does
        not silently vanish into an unobserved future.  The elapsed-time
        debug log is intentionally always emitted so that any future
        straggler that pins this worker past shutdown is observable.
        """
        if self._is_obsolete(mac):
            # PRIMARY_ONLY selected a different primary after this
            # tail was submitted; do not trust/pair or start ASHA.
            self.logger.debug(
                "Post-connect tail for %s (%s) skipped: obsolete alternate",
                mac, dtype)
            return

        t0 = time.monotonic()
        self.tracer.post_connect_started(mac)
        log_snapshot(
            self.logger, f"beginning of post-connect tail ({dtype})",
            async_manager=self._async_manager, runtime=self.runtime,
            executors={"post_connect_executor": self._post_connect_executor},
            asha_monitor=self._asha_monitor,
        )
        phase_times = {}
        # Set by _do_asha_start when the BlueZ liveness gate finds the
        # device no longer connected (dropped during the tail -- the
        # tail can legitimately spend 10s+ in services_resolved_wait).
        # Checked after the asha_start phase so the rest of the tail is
        # skipped for a device that is already gone.
        device_lost_in_tail = False

        def _phase(name, fn):
            """Run one tail phase, timing it regardless of outcome.

            Recording the duration even when the phase is skipped by a
            _shutdown_pending check (fn is a no-op lambda in that case)
            keeps phase_times complete for the final breakdown log --
            the whole point of this being per-phase rather than a single
            total is to show WHICH phase a slow tail is actually in.
            """
            pt0 = time.monotonic()
            try:
                fn()
            finally:
                phase_times[name] = time.monotonic() - pt0

        try:
            if self._shutdown_pending:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted before start: shutdown in progress",
                    mac, dtype)
                return

            def _do_trust_pair():
                prep = self._preparation_settings
                if prep.pair_trust_all and not prep.pair_trust_allowed(mac):
                    self.logger.info("Not pairing/trusting %s: not listed in APP.PAIR_TRUST_MACS", mac)
                elif prep.pair_trust_all:
                    if hasattr(self.backend, "trust_and_pair"):
                        self.backend.trust_and_pair(mac)
                    elif hasattr(self.backend, "pool"):
                        self.backend.pool.trust_and_pair(mac)
                    else:
                        self.logger.warning("Pair/trust not supported by backend, skipping")

            _phase("trust_and_pair", _do_trust_pair)

            if self._shutdown_pending:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted after trust/pair: shutdown in progress",
                    mac, dtype)
                return

            def _do_disable_discoverable():
                if (
                    self._preparation_settings.disable_discoverable_mode == "all"
                    or (self._preparation_settings.disable_discoverable_mode == "primary" and dtype == "primary")
                ) and hasattr(self.backend, "pool"):
                    self.backend.pool.disable_discoverable_pairable()

            _phase("disable_discoverable_pairable", _do_disable_discoverable)

            if self._shutdown_pending:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted after discoverable-disable: shutdown in progress",
                    mac, dtype)
                return

            def _do_services_resolved():
                # ASHA audio cannot flow until BlueZ has finished GATT
                # service discovery; the earlier Connected: yes verify
                # does not guarantee that.
                #
                # Observation order (added after a real-hardware run
                # spent 7.6 s polling `bluetoothctl info` for a state
                # BlueZ had already reached):
                #
                # 1. D-Bus property read (authoritative, text-shape
                #    independent) when the backend can observe it.  A
                #    True answer ends the wait immediately -- if BlueZ
                #    has already resolved services, we do not spend a
                #    single extra second polling.
                # 2. bluetoothctl pool poll with the robust parser
                #    (info dump + async [CHG] notification shapes,
                #    drained-output capture, per-poll [SERVICES-POLL] DEBUG
                #    raw dumps) -- the fallback when D-Bus is not in
                #    use or could not answer.
                t_sr = time.monotonic()
                if dtype == "primary" and hasattr(self.backend, "services_resolved"):
                    try:
                        dbus_state = self.backend.services_resolved(mac)
                    except Exception as e:
                        self.logger.debug(
                            "D-Bus ServicesResolved probe failed for %s: %s", mac, e)
                        dbus_state = None
                    if dbus_state is True:
                        self.logger.debug(
                            "[PRE-CONNECT] ServicesResolved already true for %s "
                            "(D-Bus, %.3fs); skipping bluetoothctl poll entirely",
                            mac, time.monotonic() - t_sr)
                        return
                    if dbus_state is False:
                        self.logger.debug(
                            "[PRE-CONNECT] ServicesResolved false for %s per D-Bus; "
                            "falling back to bluetoothctl poll", mac)
                if dtype == "primary" and hasattr(self.backend, "pool"):
                    pool = self.backend.pool
                    if hasattr(pool, "wait_services_resolved"):
                        pool.wait_services_resolved(mac)

            _phase("services_resolved_wait", _do_services_resolved)

            if self._shutdown_pending:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted after services-resolved wait: shutdown in progress",
                    mac, dtype)
                return

            if dtype == "primary" and not self.runtime.asha_started:
                def _do_asha_start():
                    nonlocal device_lost_in_tail
                    # DO NOT START ASHA WHEN THE PRIMARY IS GONE
                    # (real-hardware 2026-09-21 12:46:40 incident: the
                    # aid dropped mid-tail -- "Device My Hearing
                    # Device lost" WARNING -- and 4 log lines later
                    # ASHA_PROCESS_CREATED spawned the sink against a
                    # device that no longer existed, then sat there
                    # unreachable for 70s+ with zero reconnects).
                    #
                    # The tail can spend 10s+ in services_resolved_wait;
                    # liveness at CONNECT time proves nothing about
                    # liveness at ASHA-START time.  Re-decide on BlueZ's
                    # own state -- the same authority that decides the
                    # connect itself: an authoritative False skips the
                    # start entirely; an unobservable None proceeds with
                    # the historical behavior (no new information = no
                    # behavior change).  The reconnect pipeline
                    # (DeviceDisconnected -> scanner dedup release ->
                    # rediscovery -> fresh connect -> this tail again)
                    # owns bringing the device -- and then ASHA -- back.
                    if self._device_still_connected(mac) is False:
                        device_lost_in_tail = True
                        self.logger.warning(
                            "[PRE-CONNECT] ASHA start skipped for %s (%s): "
                            "device no longer connected per BlueZ (lost during "
                            "post-connect); the reconnect pipeline owns "
                            "bringing it back", name, mac)
                        return
                    # Traced here, not inside _start_asha_safely: that
                    # method's signature is a stable, pre-existing
                    # contract that other code (and at least one
                    # existing test) replaces wholesale, so it is not
                    # safe to add a parameter to it.  mac is already in
                    # scope in this closure.
                    self.tracer.asha_connect_started(mac)
                    log_snapshot(
                        self.logger, "before ASHA startup",
                        async_manager=self._async_manager, runtime=self.runtime,
                        executors={"post_connect_executor": self._post_connect_executor},
                        asha_monitor=self._asha_monitor,
                    )
                    self._start_asha_safely(name)
                    if self.runtime.asha_started and self.runtime.asha_handle:
                        pid = self.runtime.asha_handle[0]
                        self.tracer.asha_connected(mac, note=f"pid={pid}")
                        log_snapshot(
                            self.logger, "after ASHA startup",
                            async_manager=self._async_manager, runtime=self.runtime,
                            executors={"post_connect_executor": self._post_connect_executor},
                            asha_monitor=self._asha_monitor,
                        )

                _phase("asha_start", _do_asha_start)

            if device_lost_in_tail:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted after ASHA-start skip: "
                    "device no longer connected per BlueZ", mac, dtype)
                return

            if self._shutdown_pending:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted after ASHA start: shutdown in progress",
                    mac, dtype)
                return

            def _do_secondary_gatt_write():
                if dtype == "secondary" and self._attempt_settings.reconnect_secondary_enabled:
                    try:
                        vol = self._get_effective_volume(mac, "secondary")
                        if self.backend.write_characteristic(mac, self._attempt_settings.gatt_volume_sec_id, vol):
                            self.device_manager.set_vol(mac, vol)
                    except Exception as e:
                        self.logger.error("Secondary GATT volume write failed: %s", e, exc_info=True)

            _phase("secondary_gatt_volume_write", _do_secondary_gatt_write)

            if self._shutdown_pending:
                self.logger.debug(
                    "Post-connect tail for %s (%s) aborted before delay start: shutdown in progress",
                    mac, dtype)
                return

            _phase("connection_delay_start", lambda: self._connection_delay.start(dtype, self.device_manager))
        except Exception:
            self.logger.error(
                "Post-connect tail failed for %s (%s)", mac, dtype, exc_info=True
            )
        finally:
            total = time.monotonic() - t0
            # Per-phase breakdown so a slow tail is diagnosable from the
            # log directly instead of only knowing the total -- answers
            # "which operation, start, end, duration, reason for wait"
            # without needing a separate investigation each time.
            breakdown = " ".join(f"{k}={v:.3f}s" for k, v in phase_times.items())
            self.logger.debug(
                "Post-connect tail done for %s (%s) in %.2fs | %s",
                mac, dtype, total, breakdown,
            )
            self.tracer.post_connect_finished(mac, note=f"total={total:.3f}s")

    def _start_asha_safely(self, device_name: str):
        """Start ASHA with lifecycle-lock coordination.

        Called from the post-connect executor thread (never the
        connect_pool thread, and never the caller's thread).  After a
        successful start, submits another audio-start check because the
        DeviceConnected subscribers that fired earlier may have run
        before the ASHA sink existed, causing their combiner-start
        attempt to fail; this second submission catches that case.

        Re-checks _shutdown_pending AFTER acquiring the ASHA lifecycle
        lock.  The earlier check in _run_post_connect_tail is not
        sufficient: Application.shutdown() calls bluetooth.begin_shutdown()
        BEFORE services.shutdown(), so a tail blocked on the lifecycle
        lock while asha_monitor.stop() runs would acquire it, see
        asha_started == False, and start a fresh ASHA subprocess during
        shutdown -- orphaned when the parent eventually os._exit(1)s.
        The post-lock check is the first point at which _shutdown_pending
        is guaranteed visible for this race to be closed.
        """
        started = False

        if self._asha_monitor is not None and not self._asha_monitor.acquire_lifecycle_lock(blocking=True):
            self.logger.warning("Failed to acquire ASHA lifecycle lock for %s", device_name)
            return

        try:
            if self._shutdown_pending:
                self.logger.debug(
                    "ASHA start aborted for %s: shutdown in progress", device_name)
                return

            with self.runtime.asha_lock:
                if self.runtime.asha_started:
                    return

                result = self._asha_proc.start()
                if result:
                    pid, proc, fd, is_pty = result
                    self.runtime.asha_handle = (pid, proc, fd, is_pty)
                    self.runtime.asha_started = True
                    started = True
                else:
                    self.logger.error("Failed to start ASHA process")
        finally:
            if self._asha_monitor is not None:
                self._asha_monitor.release_lifecycle_lock()

        if started:
            self.event_bus.publish(AshaStarted())
            if self.packet_loss and self.packet_loss.should_reset_on_reconnect():
                self.packet_loss.reset()

            # ASHA is now up.  Re-evaluate the audio combiner start: the
            # earlier DeviceConnected submission may have checked before
            # the ASHA sink existed, and if so, failed and did not leave
            # a pending retry.  Submitting here catches that case.
            if self._audio_start_submitter is not None:
                try:
                    self._audio_start_submitter()
                except RuntimeError:
                    # Executor already shut down (race with stop()); this
                    # is an expected condition during shutdown.
                    self.logger.debug("Audio-start executor unavailable after ASHA start")

    def _reject_reason(self, mac, name, dtype):
        """None if the device may be connected, else a short
        machine-readable reason it was rejected -- used verbatim in the
        REJECTED trace so the log always shows the deciding filter."""
        if any(bl in name for bl in self._blacklist):
            return "filtered by blacklist"
        if self._dfu_profile.rejects(name):
            return "filtered by DFU policy"
        if not self._re_mac.match(mac):
            return "invalid mac pattern"
        if self._mode_override == "primary_only" and dtype != "primary":
            return "filtered by PRIMARY_ONLY mode"
        if self._mode_override == "secondary_only" and dtype != "secondary":
            return "filtered by SECONDARY_ONLY mode"
        # A policy-removed device stays removed for this session: the scanner
        # would otherwise rediscover the unpaired device and start a
        # reconnect/pair/remove loop. The mark is session-scoped runtime state
        # (bluetooth/removal_policy.py) and clears on application restart.
        # Late-wired collaborator: getattr keeps minimal/test wiring working.
        removal = getattr(self, '_removal_policy', None)
        if removal is not None:
            try:
                if removal.is_intentionally_removed(mac):
                    return "intentionally removed this session (REMOVAL policy)"
            except Exception:
                self.logger.debug("Intentionally-removed gate failed for %s", mac,
                                  exc_info=True)
        return None

    def _should_connect_device(self, mac, name, dtype):
        return self._reject_reason(mac, name, dtype) is None

    def _connect_device(self, mac, dtype):
        # One terminal classification per attempt: a success in between must
        # not let an older not-available verdict misclassify a later failure.
        # Late-wired bookkeeping: getattr keeps minimal/test wiring working.
        if getattr(self, '_terminal_lock', None) is not None:
            with self._terminal_lock:
                self._terminal_not_available.discard(mac.lower())
        # BT.PAIR_BEFORE_CONNECT: the authoritative pair-first gate. The gate
        # itself skips when the explicit --manual-pairing workflow is installed
        # (its own pair-or-connect semantics keep precedence) and passes
        # through when the setting is disabled. A refused gate must not issue
        # Connect: returning False routes the attempt into the ordinary
        # failure accounting (RESULT trace, failure cooldown) without any
        # connect call. The gate runs while this attempt owns the per-mac
        # guard, so a duplicate Pair cannot overlap.
        gate = getattr(self, 'pair_gate', None)
        if gate is not None and not gate.gate(mac):
            self.logger.info(
                "Connect to %s withheld: pair-before-connect did not establish "
                "a paired/bonded state", mac)
            return False
        if self._use_dbus and hasattr(self.backend, "_proxy"):
            return self._connect_via_dbus(mac)
        return self._connect_via_bluetoothctl(mac)

    def _connect_via_dbus(self, mac):
        workflow = getattr(self.backend, "manual_pairing", None)
        if workflow is not None:
            return workflow.run(mac, lambda: self._shutdown_pending or self._is_obsolete(mac))
        for _ in range(self._connect_max_retries):
            if self._is_obsolete(mac) or self._shutdown_pending:
                return False
            if self.backend.connect(mac) and self.backend.is_connected(mac):
                return True
            time.sleep(self._retry_delay)
        return False

    def _connect_via_bluetoothctl(self, mac):
        connect_marker = self._outcome_settings.bt_connect_marker
        already_connected = self._outcome_settings.bt_already_connected_marker
        verify_cmd = self._verification.verify_cmd
        connected_marker = self._verification.connected_marker
        in_progress_marker = self._in_progress_marker

        if self._use_async and self._async_manager:
            # Guard against ZeroDivisionError if retry attempts configured as 0
            retries_safe = self._connect_max_retries if self._connect_max_retries > 0 else 1
            per_call_timeout = (
                self._connect_attempt_timeout / retries_safe if retries_safe else self._connect_attempt_timeout
            )

            async def _verify_detail_once():
                try:
                    return await asyncio.wait_for(
                        _asyncio_to_thread(self._verify_connected_detail, mac),
                        timeout=per_call_timeout + self._async_timeout_buffer,
                    )
                except asyncio.TimeoutError:
                    return "disconnected"

            async def _poll_verify_until(deadline):
                """Poll verify -- never issuing a new `connect` -- until
                either it confirms the connection, the Device1 object
                disappears (fail fast), or `deadline` passes.

                Used only for BlueZ InProgress (a Connect() is still
                outstanding at the daemon).  Client-side timeout is NOT
                routed here: a timeout plus Connected=false / device
                unavailable is a definitive failure, not ambiguous
                success.
                """
                while True:
                    if self._is_obsolete(mac) or self._shutdown_pending:
                        return False
                    detail = await _verify_detail_once()
                    if detail == "connected":
                        return True
                    if detail == "missing":
                        if self.logger:
                            self.logger.debug(
                                "Connect to %s: BlueZ Device1 object disappeared "
                                "during InProgress poll; terminating attempt", mac)
                        return "missing"
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return False
                    await asyncio.sleep(min(self._retry_delay, remaining))

            async def _attempt():
                for _ in range(self._connect_max_retries):
                    if self._is_obsolete(mac) or self._shutdown_pending:
                        return False
                    iteration_deadline = time.monotonic() + per_call_timeout
                    self.tracer.process_spawn(mac)
                    try:
                        out = await asyncio.wait_for(
                            _asyncio_to_thread(
                                self._run_connect_cmd, mac, per_call_timeout,
                            ),
                            timeout=per_call_timeout + self._async_timeout_buffer,
                        )
                    except asyncio.TimeoutError:
                        out = None
                    self.tracer.process_return(mac, note=_classify(out, in_progress_marker, connect_marker, already_connected, mac))

                    if self._is_obsolete(mac) or self._shutdown_pending:
                        return False

                    # Marker matching is done by the shared pure classifier
                    # (_classify_connect_outcome); the routing below applies its
                    # result.  The PROCESS_RETURN note above goes through
                    # _classify, which delegates to the same classifier but passes no
                    # not-available marker, so its notes keep the older vocabulary.
                    outcome = _classify_connect_outcome(
                        out,
                        mac=mac,
                        connect_marker=connect_marker,
                        already_connected_marker=already_connected,
                        in_progress_marker=in_progress_marker,
                        not_available_marker=self._device_not_available_marker,
                    )

                    if outcome == OUTCOME_NOT_AVAILABLE:
                        # BlueZ no longer exports this device object:
                        # every further retry inside this attempt is a
                        # guaranteed failure AND keeps holding a device
                        # slot.  Terminate now; the scanner re-dispatches
                        # if an advertisement re-creates the object.
                        # REMOVAL.ON_CONNECT_FAILURE consumes the terminal
                        # classification at the guarded decision point.
                        with self._terminal_lock:
                            self._terminal_not_available.add(mac.lower())
                        self.logger.debug(
                            "Connect to %s: BlueZ reports the device object "
                            "missing; terminating attempt without further "
                            "retries (raw=%r)", mac, out.strip()[:self._connect_raw_snippet_chars])
                        return False

                    if outcome in (OUTCOME_SUCCESS_MARKER,
                                   OUTCOME_CONNECTED_EVENT):
                        if await _verify_detail_once() == "connected":
                            return True
                        await asyncio.sleep(self._retry_delay)
                        continue

                    if outcome == OUTCOME_CLIENT_TIMEOUT:
                        # Client-side timeout is NOT ambiguous success.
                        # Verify once: connected -> honour it; missing
                        # -> terminal fail; disconnected -> this
                        # iteration failed (fresh connect next retry).
                        detail = await _verify_detail_once()
                        if detail == "connected":
                            return True
                        if detail == "missing":
                            if self.logger:
                                self.logger.debug(
                                    "Connect to %s: client-side timeout and BlueZ "
                                    "device object missing; terminating attempt", mac)
                            return False
                        await asyncio.sleep(self._retry_delay)
                        continue

                    if outcome == OUTCOME_IN_PROGRESS:
                        # BlueZ still has a Connect() outstanding --
                        # poll for the real outcome instead of issuing
                        # another connect.
                        if self.logger:
                            self.logger.debug(
                                "Connect to %s ambiguous (InProgress); polling %s instead of "
                                "re-issuing connect",
                                mac, verify_cmd)
                        polled = await _poll_verify_until(iteration_deadline)
                        if polled is True:
                            if self.logger:
                                self.logger.debug(
                                    "Connect to %s confirmed via verify-poll; no "
                                    "additional connect command was issued this "
                                    "iteration", mac)
                            return True
                        if polled == "missing":
                            return False
                        continue

                    # Any other, unambiguous failure (device not found,
                    # auth rejected, etc.) - genuinely failed this
                    # iteration; a fresh `connect` next iteration is the
                    # existing, correct behavior for a real failure.
                    await asyncio.sleep(self._retry_delay)
                return False

            # Do not open new async work once shutdown has begun.  This
            # is the lifecycle half of the fix: it stops the race at the
            # source rather than coping with it afterwards.
            # Application.shutdown() calls begin_shutdown() before the
            # service container stops the AsyncEventLoopManager, so a
            # worker reaching this point after that call gives up here
            # instead of scheduling onto a loop that is going away.
            if self._shutdown_pending:
                self.logger.debug(
                    "Skipping async connection attempt to %s: shutdown in progress", mac)
                return False

            # Built once, so it can be handed to the loop manager, which
            # closes it if the submission is rejected.  _attempt() is
            # invoked *inside* this wrapper rather than being passed to
            # wait_for() eagerly: closing a coroutine that never started
            # does not close coroutines already bound into its arguments,
            # so the eager form leaked _attempt() as un-awaited whenever
            # the submission was declined.
            async def _guarded_attempt():
                return await asyncio.wait_for(
                    _attempt(), timeout=self._connect_attempt_timeout)

            coro = _guarded_attempt()

            return self._run_inflight_attempt(mac, coro)
        else:
            for _ in range(self._connect_max_retries):
                if self._is_obsolete(mac) or self._shutdown_pending:
                    return False
                iteration_deadline = time.monotonic() + self._connect_attempt_timeout
                self.tracer.process_spawn(mac)
                out = self._run_connect_cmd(mac, self._connect_attempt_timeout)
                self.tracer.process_return(mac, note=_classify(out, in_progress_marker, connect_marker, already_connected, mac))

                if self._is_obsolete(mac) or self._shutdown_pending:
                    return False

                # Marker matching is done by the shared pure classifier
                # (_classify_connect_outcome); the routing below applies its
                # result.  The PROCESS_RETURN note above goes through
                # _classify, which delegates to the same classifier but passes no
                # not-available marker, so its notes keep the older vocabulary.
                outcome = _classify_connect_outcome(
                    out,
                    mac=mac,
                    connect_marker=connect_marker,
                    already_connected_marker=already_connected,
                    in_progress_marker=in_progress_marker,
                    not_available_marker=self._device_not_available_marker,
                )

                if outcome == OUTCOME_NOT_AVAILABLE:
                    # Same terminal handling as the async path: the
                    # device object is gone, further connects inside
                    # this attempt cannot succeed.
                    # REMOVAL.ON_CONNECT_FAILURE consumes the terminal
                    # classification at the guarded decision point.
                    # getattr: minimal/test wiring may bypass __init__.
                    terminal_lock = getattr(self, '_terminal_lock', None)
                    if terminal_lock is not None:
                        with terminal_lock:
                            self._terminal_not_available.add(mac.lower())
                    if self.logger:
                        self.logger.debug(
                            "Connect to %s: BlueZ reports the device object "
                            "missing; terminating attempt without further "
                            "retries (raw=%r)", mac, out.strip()[:self._connect_raw_snippet_chars])
                    break

                if outcome in (OUTCOME_SUCCESS_MARKER,
                               OUTCOME_CONNECTED_EVENT):
                    if self._verify_connected(mac):
                        return True
                    time.sleep(self._retry_delay)
                    continue

                if outcome == OUTCOME_CLIENT_TIMEOUT:
                    # Client-side timeout is NOT ambiguous success.
                    detail = self._verify_connected_detail(mac)
                    if detail == "connected":
                        return True
                    if detail == "missing":
                        if self.logger:
                            self.logger.debug(
                                "Connect to %s: client-side timeout and BlueZ "
                                "device object missing; terminating attempt", mac)
                        break
                    time.sleep(self._retry_delay)
                    continue

                if outcome == OUTCOME_IN_PROGRESS:
                    if self.logger:
                        self.logger.debug(
                            "Connect to %s ambiguous (InProgress); polling %s instead of "
                            "re-issuing connect",
                            mac, verify_cmd)
                    polled = self._poll_verify_sync(mac, verify_cmd, connected_marker, iteration_deadline)
                    if polled is True:
                        if self.logger:
                            self.logger.debug(
                                "Connect to %s confirmed via verify-poll; no "
                                "additional connect command was issued this "
                                "iteration", mac)
                        return True
                    if polled == "missing":
                        break
                    continue

                time.sleep(self._retry_delay)

            self._remove_failed_connection(mac)
            return False

    def _run_inflight_attempt(self, mac, coro):
        """Submit one guarded async connect attempt to the loop manager,
        register its future as in flight (so begin_shutdown() and
        suppress_obsolete_alternates() can cancel it), wait for the bounded
        result and deregister it.  Returns the attempt result (False on
        rejection, timeout, cancellation or error)."""
        try:
            # Goes through the manager's guarded API rather than
            # touching self._async_manager.loop directly.  The manager
            # snapshots the loop once and validates it atomically; the
            # previous direct dereference could read a loop that stop()
            # had just set to None, giving
            # "'NoneType' object has no attribute 'call_soon_threadsafe'".
            future = self._async_manager.run_coroutine_threadsafe(coro)
        except AsyncLoopUnavailable as e:
            # The attempt never started, so there is nothing to time
            # out and nothing to remove.  Narrow and specific: this
            # exception is raised only by the loop manager, only when
            # it has declined the submission.
            self.logger.warning(
                "Async event loop unavailable; abandoning connection attempt to %s (%s)",
                mac, e)
            return False

        with self._inflight_lock:
            self._inflight_futures.add(future)
            self._inflight_by_mac[mac.lower()] = future
            cancel_now = self._shutdown_pending
        # Submission can run the coroutine before its future is registered.
        # Close that gap without requiring shutdown to discover the future.
        if cancel_now:
            future.cancel()
        try:
            result = future.result(
                timeout=self._connect_attempt_timeout + self._async_timeout_buffer)
            # Consistent remove_on_timeout behavior between sync and async paths.
            if not result:
                self._remove_failed_connection(mac, future)
            return result
        except (FutTimeoutError, asyncio.TimeoutError):
            self.logger.error("Connection attempt to %s timed out after %s s", mac, self._connect_attempt_timeout)
            # Removal first: _remove_failed_connection() skips a cancelled
            # future (cancellation is not a failure for removal purposes).
            self._remove_failed_connection(mac, future)
            # The backstop expired but result(timeout=) does not stop the
            # coroutine.  Left running it would keep spawning/polling
            # `bluetoothctl connect` for a mac whose slot and attempt guard
            # the caller releases right after this returns (a duplicate
            # dispatch then collides with it), and the finally below stops
            # tracking it so shutdown could no longer cancel it.
            future.cancel()
            return False
        except (FutCancelledError, asyncio.CancelledError):
            # begin_shutdown() or suppress_obsolete_alternates()
            # cancelled this attempt.  Expected during teardown /
            # PRIMARY_ONLY primary selection, not a connection
            # failure -- and caught explicitly because
            # asyncio.CancelledError derives from BaseException on
            # 3.8+, so the handler below would not see it and it
            # would escape the worker silently.
            self.logger.debug(
                "Connection attempt to %s cancelled by shutdown", mac)
            return False
        except Exception as e:
            self.logger.error("Connection attempt to %s failed: %s", mac, e, exc_info=True)
            return False
        finally:
            with self._inflight_lock:
                self._inflight_futures.discard(future)
                if self._inflight_by_mac.get(mac.lower()) is future:
                    self._inflight_by_mac.pop(mac.lower(), None)

    def _poll_verify_sync(self, mac, verify_cmd, connected_marker, deadline):
        """Synchronous counterpart to _poll_verify_until, for the
        enable_async_loop=False fallback path.  Returns True on
        connected, 'missing' when Device1 disappeared, False on
        deadline."""
        while True:
            if self._is_obsolete(mac) or self._shutdown_pending:
                return False
            detail = self._verify_connected_detail(mac)
            if detail == "connected":
                return True
            if detail == "missing":
                if self.logger:
                    self.logger.debug(
                        "Connect to %s: BlueZ Device1 object disappeared "
                        "during InProgress poll; terminating attempt", mac)
                return "missing"
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return False
            time.sleep(min(self._retry_delay, remaining))

    def _get_effective_volume(self, mac, dtype):
        # Shared core; the (mac, dtype) signature is unchanged.
        return _effective_volume(
            mac, dtype,
            primary_value=self._volume_value,
            secondary_value=self._volume_sec_value,
            loudness=self._loudness,
            device_manager=self.device_manager)
