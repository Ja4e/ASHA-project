from .gatt_outcome import GattOutcome as Outcome, report, request_id
import fcntl
import os
import select
import subprocess
import threading
import time
from types import SimpleNamespace

from ..config.defaults import DEFAULTS
from ..process import helper_text
from ..config.settings import AshaTerminationSignalSettings, ProcessSettings, AshaRecoveryEventSettings, AshaReadinessWatchdogSettings, AshaRestartSuppressionSettings, AshaReaderSettings, AshaMonitorSettings, AshaCleanupTimingSettings, ThreadSettings, RAW_MIRROR_DECODE_ERRORS
from ..core.events import AshaCritical, AshaDied, AshaRemoveDevice, AshaRestart, AshaStats, GattTrigger, LatencyAdjusted
from ..process import AshaStreamParser
from .retry_policy import FINAL_CONFIRMED, FINAL_FAILED, FINAL_UNCERTAIN, AttemptResult, execute_with_retries

# Primary-device defaults for the state-change GATT trigger when the
# settings object lacks the field (minimal/test wiring).  Single source of
# truth: DEFAULTS["GATT"]; the secondary fields use their own VOLUME_SEC_*
# entries.
GATT_DEFAULT_UUID = DEFAULTS["GATT"]["VOLUME_ID"]
GATT_DEFAULT_VOLUME = DEFAULTS["GATT"]["VOLUME_VALUE"]


def _default_gatt_settings():
    _g = DEFAULTS["GATT"]
    return SimpleNamespace(
        allow=_g["ALLOW"],
        trigger_mode=_g["TRIGGER_MODE"],
        trigger_duration=_g["TRIGGER_DURATION"],
        frequency_int=_g["FREQUENCY_INT"],
        volume_id=_g["VOLUME_ID"],
        volume_value=_g["VOLUME_VALUE"],
        volume_sec_id=_g["VOLUME_SEC_ID"],
        volume_sec_value=_g["VOLUME_SEC_VALUE"],
    )


class AshaMonitor:
    def __init__(
        self,
        settings: AshaMonitorSettings,
        context,
        asha_process,
        packet_loss,
        backend,
        device_manager,
        logger,
        reconnect,
        gatt_settings=None,
        thread_settings=None,
        retry_settings=None,
        requested_volume=None,
    ):
        self._recovery_event_settings = AshaRecoveryEventSettings.capture(settings)
        self._readiness_watchdog_settings = AshaReadinessWatchdogSettings.capture(settings)
        self._restart_suppression_settings = AshaRestartSuppressionSettings.capture(settings)
        self._reader_settings = AshaReaderSettings.capture(settings)
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self._termination_signal_settings = self._capture_termination_signals(asha_process)
        # ASHA session lifecycle mode (PERSIST_ON_EXIT): one boolean captured from
        # the AshaProcessManager's ProcessSettings, the single source of truth.
        self._persist_on_exit = self._capture_persist_on_exit(asha_process)
        self.settings = settings
        self.logger = logger
        self.runtime = context.runtime
        self.event_bus = context.event_bus
        self._asha_proc = asha_process
        self.packet_loss = packet_loss
        self.backend = backend
        self.device_manager = device_manager
        self._reconnect = reconnect
        self._critical_restart = self._recovery_event_settings.critical_restart
        self._restart_on_critical = self._recovery_event_settings.restart_on_critical
        self._timeout_teardown = self._recovery_event_settings.timeout_teardown
        self._timeout_qs = self._readiness_watchdog_settings.timeout_qs
        self._suppress_restart_during_partial = self._restart_suppression_settings.suppress_restart_during_partial
        # ASHA.RESTART_SINK_ON_STREAMING_TRANSITION: restart the managed sink
        # when the sink itself reports PAUSED -> STREAMING.  Captured and
        # validated once with the other reader recovery/publication flags;
        # the reader-side decision state lives in the per-generation tracker
        # below.
        self._restart_sink_on_streaming = \
            self._recovery_event_settings.restart_sink_on_streaming_transition
        # ASHA.RESTART_SINK_MIN_PAUSE_SECONDS: a reported PAUSED -> STREAMING
        # transition only schedules the sink restart when the preceding pause
        # held at least this long; shorter pauses are stream flapping, and
        # restarting over them churns the audio transport (field log
        # 2026-10-15: sub-second pauses restarted the sink twice in seven
        # seconds).  0.0 restores the historical any-transition behavior.
        self._restart_sink_min_pause = \
            self._recovery_event_settings.restart_sink_min_pause_seconds
        # Sink-restart decision state.  _sink_restart_state is (re)initialized
        # at every reader-session start (_read_output) with that session's
        # pid -- one reader session == one sink process generation; None
        # means no active session.  _sink_restart_pending coalesces duplicate
        # requests between the reader's publish and the lifecycle owner's
        # restart() and is consumed there.
        self._sink_restart_state = None
        self._sink_restart_pending = False
        self._clean_state = False
        self._context = context  # keep reference for live mode_override reads
        self._in_partial_restart = False
        self._restarting = False
        self._reader_stop = threading.Event()
        self._reader_thread = None
        for field in self._reader_settings.CONFIG_KEYS:
            setattr(self, '_' + field, getattr(self._reader_settings, field))

        _ps = getattr(asha_process, "settings", None)
        # Signals/grace: the manager's captured profile (validated, resolved).
        signals = self._termination_signal_settings
        self._shutdown_signal = signals.shutdown_signal
        self._shutdown_grace = signals.shutdown_grace_timeout
        self._terminate_signal_name = signals.terminate_signal
        self._force_kill_signal_name = signals.force_kill_signal
        timing = getattr(asha_process, "_cleanup_timing", None)
        if not isinstance(timing, AshaCleanupTimingSettings):
            # Legacy adapters need only expose the two budgets this owner uses.
            # Preserve their historical numeric coercion, but validate its result.
            defaults = AshaCleanupTimingSettings()
            timing = AshaCleanupTimingSettings(
                terminate_wait_timeout=float(getattr(_ps, "terminate_wait_timeout", defaults.terminate_wait_timeout)),
                post_sigkill_wait_timeout=float(getattr(_ps, "post_sigkill_wait_timeout", defaults.post_sigkill_wait_timeout)),
            )
        self._cleanup_timing = timing
        self._terminate_wait = timing.terminate_wait_timeout
        self._post_sigkill_wait = timing.post_sigkill_wait_timeout

        # Process-terminal shutdown flag.  Set by begin_shutdown() (via
        # BluetoothManager.begin_shutdown() from Application.shutdown());
        # never cleared.  Partial restarts do not call it, so their stop()
        # keeps the historical full-teardown behavior.
        self._process_exit_pending = False
        # Set while a graceful (non-persistent) stop is draining the
        # child: tells the reader to keep consuming final output until
        # EOF and to suppress death/restart events.  Reset when a NEW
        # reader session starts.
        self._shutdown_requested = False
        # Last-session bookkeeping surfaced through lifecycle_info() and
        # the snapshot integration ("intentionally detached", never
        # "silently leaked").
        self._last_lifecycle = {
            "detached": False,
            "detached_pid": None,
            "reader_joined": False,
            "sigint_sent": False,
            "process_exited": None,
        }

        # Late-wired scanner reference (set_scanner, called by the
        # BluetoothManager after both components exist).  Used ONLY by
        # the ASHA-critical/timeout teardown to release the torn-down
        # macs from the scanner's dispatch processed set; None (tests,
        # minimal wiring) leaves that recovery lever disabled.
        self._scanner = None

        # Late-wired stream-control engine (set_stream_control, called by
        # BluetoothManager after both components exist).  Turns the parsed
        # PipeWire state_change transitions into ASHA AudioControlPoint
        # Start/Stop writes.  None (tests, minimal wiring) leaves the
        # feature inert.
        self._stream_control = None

        # Lifecycle lock: serializes ASHA start/stop/restart operations
        self._lifecycle_lock = threading.Lock()

        # Wake pipe for interrupting select() in reader thread.
        self._wake_r = None
        self._wake_w = None

        self.parser = AshaStreamParser.from_settings(settings, logger=logger)
        # Partial-line buffer for _log_raw: os.read() can split a line
        # across two reads, so this holds whatever hasn't seen a
        # newline yet.  Only ever touched from the reader thread.
        self._raw_line_buf = ""
        # Latched after the first raw-mirror failure so its
        # diagnostic is emitted once per session (the failure can recur
        # per stream line; the output must stay bounded).
        self._raw_mirror_failure_logged = False
        # PARSER.ENCODING for the DEBUG raw-output mirror with
        # PARSER.RAW_MIRROR_DECODE_ERRORS (never 'strict': a
        # diagnostic copy must never stop the reader thread). The stream parser
        # applies PARSER.DECODE_ERRORS itself.
        self._raw_encoding = getattr(settings, 'parser_encoding', None) or DEFAULTS['PARSER']['ENCODING']
        raw_errors = getattr(settings, 'parser_raw_mirror_decode_errors', None) or DEFAULTS['PARSER']['RAW_MIRROR_DECODE_ERRORS']
        if raw_errors not in RAW_MIRROR_DECODE_ERRORS:
            raise ValueError('PARSER.RAW_MIRROR_DECODE_ERRORS must be one of ' + ', '.join(RAW_MIRROR_DECODE_ERRORS))
        self._raw_decode_errors = raw_errors

        # -- State-change GATT trigger (exact mechanism) ---------------
        # GattManagerSettings snapshot (allow / trigger_mode /
        # trigger_duration / frequency_int / volume[_sec]_[id|value]);
        # built from config in bootstrap.  Falls back to spec defaults
        # when constructed without one (minimal/test wiring).
        self._gatt_settings = gatt_settings if gatt_settings is not None else _default_gatt_settings()
        # One-shot per reader session: set True when the trigger fires,
        # re-armed (False) by "Removing bluetooth device" /
        # "Connected: false" lines.  Reset when a NEW reader session
        # starts (see _read_output), matching the per-session flag in
        # the reference mechanism.
        #
        # REAL-HARDWARE RELIABILITY FIX: the flag used to be
        # re-armed ONLY by those two sink stdout markers (or a fresh
        # reader session).  A device-level reconnect that the sink
        # process SURVIVES printed neither marker in the field, so the
        # flag stayed consumed and every later "new: PAUSED/STREAMING"
        # line of that sink lifetime was swallowed -- the GATT trigger
        # "does not happen reliably across connection cycles".  The
        # flag is now ALSO re-armed authoritatively on DeviceDisconnected
        # (rearm_on_device_disconnected, wired by BluetoothManager),
        # which is the same per-device-session-end semantic the stdout
        # markers approximate.  Guarded by _gatt_lock: the reader
        # thread decides the trigger while the event-bus subscriber
        # (ConnectionMonitor's thread) re-arms concurrently.
        self.gatt_triggered = False
        self._gatt_lock = threading.Lock()
        self._gatt_operation_context = threading.local()
        # Connection epoch for the poke path: bumped on every DeviceConnected
        # (on_device_connected, wired by BluetoothManager).  A running poke
        # sequence and its RETRY.VOLUME_* reattempts capture the epoch when
        # they start; a new ASHA connection invalidates the outstanding
        # reattempts of the previous connection set (field direction
        # 2026-10-16): remaining sequence repetitions stop before their next
        # poke and pending poke reattempts end at their next cancellation
        # check.  Sequences started AFTER the bump carry the new epoch and
        # run their policy normally; the one-shot flag's own lifecycle is
        # untouched.
        self._gatt_conn_epoch = 0

        # Independent volume-trigger retry policy (RETRY.VOLUME_*), captured
        # once.  None (minimal wiring / direct construction) and enabled=False
        # (the registered default) both preserve the historical one-shot
        # behaviour exactly: an unconfirmed poke ends the device's sequence
        # and nothing is retried.  The ASHA Start/Stop policies live in the
        # stream-control engine and never share this policy's counters.
        # Last GUI-requested volume (RequestedVolumeState, wired by
        # bootstrap via BluetoothManager): the poke path below prefers it
        # over the configured GATT.VOLUME_* byte so the automatic trigger
        # stays consistent with what was requested through the GTK UI.
        # None (minimal/test wiring) keeps the configured byte.
        self._requested_volume = requested_volume
        self._volume_retry = None
        if retry_settings is not None:
            self._volume_retry = retry_settings.policy_for('volume')

    def _log_raw(self, data: bytes):
        """Log each complete line of raw ASHA subprocess output at
        INFO (not DEBUG: the sink's own output is always worth keeping),
        so the full trace is visible without requiring ad-hoc prints.  Best-effort: a decode/logging failure
        here must never take down the reader thread, since that thread
        also owns restart-on-death detection."""
        try:
            self._raw_line_buf += data.decode(
                getattr(self, '_raw_encoding', DEFAULTS['PARSER']['ENCODING']),
                getattr(self, '_raw_decode_errors', DEFAULTS['PARSER']['RAW_MIRROR_DECODE_ERRORS']))
            *complete, self._raw_line_buf = self._raw_line_buf.split("\n")
            for line in complete:
                line = line.rstrip("\r")
                if line:
                    self.logger.info("[SINK-OUTPUT] %s", line)
        except Exception as exc:
            # The mirror used to die here silently for the
            # whole session (and it used to log at DEBUG, so it was
            # doubly invisible).  One WARNING per session surfaces the
            # loss while bounding the output; the reader thread keeps
            # running either way.  The warning call is itself guarded:
            # a failing logger is one plausible cause of this failure.
            if not getattr(self, '_raw_mirror_failure_logged', False):
                self._raw_mirror_failure_logged = True
                try:
                    self.logger.warning(
                        "ASHA raw-stream mirror failed; further mirror "
                        "errors are suppressed for this session: %s", exc)
                except Exception:
                    pass

    def _flush_raw(self):
        """Log whatever partial line is still buffered when the reader
        loop is about to exit for any reason (EOF, stop requested,
        process death).  _log_raw only logs a line once its terminating
        "\\n" has arrived; the sink's actual final output before exit is
        not guaranteed to end with one (a graceful-shutdown line, or the
        process simply being killed mid-line), so without this call that
        last line is silently lost -- "drain final output" is one of the
        explicit lifecycle requirements this reader is built to satisfy.
        """
        try:
            remainder = self._raw_line_buf.rstrip("\r")
            if remainder:
                self.logger.info("[SINK-OUTPUT] %s", remainder)
            self._raw_line_buf = ""
        except Exception:
            pass

    def acquire_lifecycle_lock(self, blocking=True):
        return self._lifecycle_lock.acquire(blocking=blocking)

    def release_lifecycle_lock(self):
        self._lifecycle_lock.release()

    def set_scanner(self, scanner):
        """Late-wire the discovery scanner (composition-root wiring).

        The scanner keeps every successfully-dispatched mac in its
        processed set (APP.PROCESSED_TTL=0 -> forever by design).  When
        the ASHA-critical or timeout teardown clears the device manager,
        those entries must be released or the torn-down devices are
        locked out of redispatch FOREVER -- "deduplicated: already in
        scanner processed set" -- and neither they nor ASHA could ever
        come back.  See _teardown_all_devices."""
        self._scanner = scanner

    def set_stream_control(self, engine):
        """Late-wire the ASHA stream-control engine (composition-root wiring).

        The engine (bluetooth/asha_control.py) turns the parser's PipeWire
        state_change events into ASHA AudioControlPoint Start/Stop writes on
        its own worker thread.  None (tests, minimal wiring) leaves the
        feature entirely inert: the volume one-shot below is and stays an
        independent mechanism with its own gates.
        """
        self._stream_control = engine

    def _stream_control_started(self):
        engine = self._stream_control
        if engine is None:
            return
        try:
            engine.on_reader_session_started()
        except Exception:
            # A stream-control failure must never take the reader down.
            self.logger.error('stream-control session-start hook failed', exc_info=True)

    def _stream_control_state(self, new_state):
        engine = self._stream_control
        if engine is None:
            return
        try:
            engine.on_stream_state(new_state)
        except Exception:
            self.logger.error('stream-control state hook failed', exc_info=True)

    def _stream_control_stopped(self):
        engine = self._stream_control
        if engine is None:
            return
        try:
            engine.on_reader_session_stopped()
        except Exception:
            self.logger.error('stream-control session-stop hook failed', exc_info=True)

    def _stream_control_restart_scheduled(self):
        engine = self._stream_control
        if engine is None:
            return
        hook = getattr(engine, 'on_sink_restart_scheduled', None)
        if hook is None:
            # Engine version without the restart hook (tests, embeddings):
            # the replacement reader session's baseline reset remains the
            # only invalidation point, exactly as before this hook existed.
            return
        try:
            hook()
        except Exception:
            # A stream-control failure must never take the restart down.
            self.logger.error('stream-control restart-scheduled hook failed', exc_info=True)

    def _session_superseded(self, pid):
        """True when a REPLACEMENT reader session is registered in our place.

        The event bus invokes subscribers synchronously on the publisher's
        thread: a handler that publishes AshaRestart may run a FULL restart()
        on this very thread -- terminating this generation, spawning the
        replacement and registering ITS reader (start() also clears
        _reader_stop for the new session).  When that dispatch returns, this
        loop must not resume: the next child-liveness probe would hit the
        deliberately-terminated pid and publish a false AshaDied (the
        real-hardware 22:33 incident: "ASHA process died unexpectedly.
        Reconnect is disabled - exiting." took the whole application down
        because the app-level reconnect policy treats an unexpected death as
        process-terminal).  A superseded session exits QUIETLY: this
        generation's death is expected and owned by the restart that replaced
        it, and the replacement's reader owns the child from here.

        An UNREGISTERED reader (a direct _read_output start, or a
        registration already cleared after our exit) is not superseded: the
        _reader_stop flag and the normal exit paths own those sessions.
        """
        current = threading.current_thread()
        registered = self._reader_thread
        if registered is None or registered is current:
            return False
        self.logger.debug(
            "[SINK-LIFECYCLE] ASHA_READER_SESSION_SUPERSEDED pid=%s "
            "(replacement reader registered during dispatch); exiting quietly",
            pid)
        return True

    def _kill_current_session(self, reason):
        """Take ownership of the current ASHA session and kill it.

        This is the reader-side half of "kill asha when it dies": the
        critical, timeout and process-death paths used to just DROP
        asha_handle -- leaving the child orphaned (alive or zombie,
        never reaped, PTY master leaked) until some later start()'
        is_running() sweep happened to clean it up.  This method
        atomically takes the handle out from under asha_lock FIRST (so
        a concurrent restart()/stop() sees no handle and cannot
        double-terminate), then runs the existing bounded terminate
        escalation (terminate signal -> force kill -> reap) which also
        releases the Python-owned PTY/pipe fd.

        Safe on an already-dead child: the signals no-op
        (ProcessLookupError is swallowed) and the wait reaps the zombie.
        Returns True when a session was actually taken and killed."""
        with self.runtime.asha_lock:
            handle = self.runtime.asha_handle
            self.runtime.asha_handle = None
            self.runtime.asha_started = False
        if not handle:
            return False
        pid = handle[0]
        self.logger.debug(
            "[SINK-LIFECYCLE] ASHA_SESSION_KILL pid=%s reason=%s", pid, reason)
        try:
            self._asha_proc.terminate(
                handle[0], handle[1], handle[2], handle[3], self._wake_w)
        except Exception as e:
            # Never let kill bookkeeping take the reader thread down.
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_SESSION_KILL_ERROR pid=%s reason=%s: %s",
                pid, reason, e)
        return True

    # ------------------------------------------------------------------
    # Lifecycle observability (integrated with core/snapshot.py: the
    # snapshot system calls lifecycle_info() and prints the dict under
    # its existing asha_reader section -- no parallel tracking system)
    # ------------------------------------------------------------------

    @staticmethod
    def _capture_termination_signals(asha_process):
        """One termination-signal policy shared with the process manager."""
        shared = getattr(asha_process, "_termination_signal_settings", None)
        if isinstance(shared, AshaTerminationSignalSettings):
            return shared  # manager terminate() and stop() cannot diverge
        carrier = getattr(asha_process, "settings", None)
        if isinstance(carrier, ProcessSettings):
            return AshaTerminationSignalSettings.capture(carrier)
        # Minimal test doubles without a settings carrier: canonical defaults,
        # the values the historical getattr fallbacks supplied.
        return AshaTerminationSignalSettings()

    @staticmethod
    def _capture_persist_on_exit(asha_process):
        """ASHA.PERSIST_ON_EXIT from the manager's carrier, validated once.

        A manager without a ProcessSettings carrier (minimal test doubles)
        gets the registered default, false: graceful shutdown (user
        decision; the historical fallback here was true).
        """
        carrier = getattr(asha_process, "settings", None)
        if isinstance(carrier, ProcessSettings):
            value = carrier.persist_on_exit
            if type(value) is not bool:
                raise ValueError(f"ASHA.PERSIST_ON_EXIT requires a boolean, not {value!r}")
            return value
        return ProcessSettings.__dataclass_fields__["persist_on_exit"].default

    def begin_shutdown(self):
        """Mark the beginning of a PROCESS-TERMINAL application shutdown.

        Called once from Application.shutdown() (via
        BluetoothManager.begin_shutdown()) BEFORE the service container
        stops services.  Only after this flag is set does stop() consult
        PERSIST_ON_EXIT: a partial restart's stop() (which never calls
        begin_shutdown) keeps the historical full-teardown behavior, and
        an idempotent second call is a no-op.
        """
        self._process_exit_pending = True
        engine = self._stream_control
        if engine is not None:
            try:
                engine.begin_shutdown()
            except Exception:
                self.logger.error('stream-control begin_shutdown failed', exc_info=True)
        self.logger.debug(
            "[SINK-LIFECYCLE] ASHA_BEGIN_SHUTDOWN persist_on_exit=%s",
            self._persist_on_exit,
        )

    def lifecycle_info(self) -> dict:
        """Live answer to: does the reader exist / is it alive / which
        thread is it / which ASHA process does it belong to / is shutdown
        requested / has the reader exited / has the child exited / is the
        session intentionally detached?"""
        t = self._reader_thread
        info = {
            "persist_on_exit": self._persist_on_exit,
            "process_exit_pending": self._process_exit_pending,
            "shutdown_requested": bool(self._shutdown_requested),
            "reader_present": t is not None,
            "reader_alive": bool(t is not None and t.is_alive()),
            "reader_name": t.name if t is not None else None,
            "reader_ident": t.ident if t is not None else None,
            "reader_stop_requested": bool(self._reader_stop.is_set()),
            "reader_join_timeout": self._reader_join_timeout,
            "drain_timeout": self._drain_timeout,
            "shutdown_signal": self._shutdown_signal,
            "shutdown_grace_timeout": self._shutdown_grace,
            "detached": bool(self._last_lifecycle.get("detached")),
            "detached_pid": self._last_lifecycle.get("detached_pid"),
            "reader_joined": bool(self._last_lifecycle.get("reader_joined")),
        }
        handle = None
        try:
            with self.runtime.asha_lock:
                handle = self.runtime.asha_handle
        except Exception:
            handle = None
        if handle:
            pid = handle[0]
            proc = handle[1] if len(handle) > 1 else None
            info["associated_pid"] = pid
            info["process_alive"] = self._asha_proc.pid_alive(pid) if hasattr(self._asha_proc, "pid_alive") else None
            rc = None
            try:
                rc = proc.poll() if proc is not None else None
            except Exception:
                rc = "unknown"
            info["process_returncode"] = rc
        else:
            # No owned session: after a persistent detach, still surface
            # WHICH process was intentionally left running.
            info["associated_pid"] = self._last_lifecycle.get("detached_pid")
            info["process_alive"] = None
            info["process_returncode"] = None
        return info

    def _create_wake_pipe(self):
        self._close_wake_pipe()
        self._wake_r, self._wake_w = os.pipe()
        for fd in (self._wake_r, self._wake_w):
            # FD_CLOEXEC is a descriptor flag (F_SETFD), not a file-status flag (F_SETFL).
            fl = fcntl.fcntl(fd, fcntl.F_GETFL)
            fcntl.fcntl(fd, fcntl.F_SETFL, fl | os.O_NONBLOCK)
            fcntl.fcntl(fd, fcntl.F_SETFD, fcntl.FD_CLOEXEC)

    def _close_wake_pipe(self):
        for fd in (self._wake_r, self._wake_w):
            if fd is not None:
                try:
                    os.close(fd)
                except (OSError, ValueError):
                    pass
        self._wake_r = None
        self._wake_w = None

    def set_clean_state(self, val):
        self._clean_state = val

    # ------------------------------------------------------------------
    # State-change GATT trigger -- the exact mechanism:
    #
    #   * The reader thread (this class) reads the asha_pipewire_sink
    #     stdout; the parser emits a `state_change` event when a line
    #     contains BOTH "on_change_state" AND "new: PAUSED" or
    #     "new: STREAMING" (single-line form; a two-line fallback keeps
    #     other output shapes working).
    #   * The trigger acts only on a parsed STREAMING state; a PAUSED
    #     report is ignored ("waiting for STREAMING").  It is gated by
    #     three conditions, ALL of which must hold: the one-shot flag is
    #     False, --clean-state was not passed (self._clean_state), and
    #     GATT Allow is True.  A trigger that would fire but finds no
    #     running ASHA subprocess or no connected device is suppressed
    #     and leaves the flag armed.
    #   * On trigger: set the one-shot, then poke every connected device
    #     concurrently -- one policy-controlled thread per device running
    #     run_device_sequence (Frequency_int pokes spaced by
    #     Trigger.Duration_s, "increment" or "constant" mode).
    #   * Re-arm the one-shot when a line contains "Removing bluetooth
    #     device" or "Connected: false".
    #   * Ordering guarantee ("never do gatt before the asha"): the
    #     trigger can only originate from the ASHA subprocess's own
    #     output (the reader only exists after the sink is spawned), and
    #     every GATT operation additionally re-verifies that the ASHA
    #     subprocess is alive before touching bluetoothctl.
    #   * Lifecycle policy (pinned by tests): the flag is per reader
    #     session (reset ARMED at every _read_output entry) and re-arms
    #     on the DeviceDisconnected event, the two stdout markers below,
    #     and a suppressed (unable-to-run) trigger -- i.e. one poke
    #     sequence per device-connection session, by design.  Later
    #     PAUSED -> STREAMING transitions of a live connection are
    #     handled by the INDEPENDENT consumers of the same parser event
    #     (the stream-control engine and the sink-restart tracker), not
    #     by re-running this trigger.  The bluetoothctl pool's circuit
    #     breaker shares no state with this flag: opening it can neither
    #     consume, re-arm, nor fire the trigger (test_breaker_isolation).
    #   * Reattempt invalidation (pinned by tests): a NEW ASHA connection
    #     (on_device_connected) invalidates the outstanding reattempts of
    #     every sequence started under the previous connection set --
    #     remaining repetitions stop before their next poke and pending
    #     RETRY.VOLUME_* attempts end at their next cancellation check;
    #     sequences started after the new connection run normally.
    #   * Requested volume (pinned by tests): the last volume requested
    #     through the GTK UI (ManualGattTrigger -> RequestedVolumeState)
    #     overrides the configured GATT.VOLUME_* byte for every poke of
    #     this trigger, both device roles, UUID selection unchanged; the
    #     same byte feeds the NEXT sink launch converted with
    #     core.requested_volume.hex_to_volume (the running sink is never
    #     adjusted), so trigger write and sink --volume stay consistent
    #     with the GTK request.  No request keeps the configured byte.
    # ------------------------------------------------------------------

    def _handle_state_change_gatt(self, evt):
        """Run the trigger for one parsed ASHA state change.

        Decision matrix (every outcome emits one [GATT-TRIGGER] DEBUG
        line answering WHY a transition did or did not trigger):
          fired                        -> one poke sequence for every
                                          connected device; flag consumed
                                          ONLY here, and only because the
                                          trigger will actually run
                                          (a suppressed trigger does not
                                          burn the one-shot)
          ignored: one-shot already fired -> same-session repetition
          ignored: clean-state         -> -cst mode, silent by spec
          ignored: GATT Allow false    -> config gate
          suppressed: asha not running -> flag LEFT ARMED (retry on the
                                          next transition)
          suppressed: no devices       -> flag LEFT ARMED
        """
        new_state = evt.get("new_state") if isinstance(evt, dict) else None
        if new_state != "STREAMING":
            self.logger.debug(
                "[GATT-TRIGGER] new=%s ignored: waiting for STREAMING", new_state)
            return
        thread_name = threading.current_thread().name
        # Observability event only (tests subscribe; nothing in the GUI does,
        # and it is not wired to a GATT write); same gate as before.
        if not self._clean_state:
            self.event_bus.publish(GattTrigger())

        devices = []
        fired = False
        flag_consumed = False
        decision = reason = None
        with self._gatt_lock:
            flag_before = self.gatt_triggered
            if flag_before:
                decision, reason = "ignored", "one-shot already fired"
            elif self._clean_state:
                decision, reason = "ignored", "clean-state (-cst)"
            elif not bool(getattr(self._gatt_settings, "allow", True)):
                decision, reason = "ignored", "GATT Allow is false"
            elif not self._asha_is_running():
                # A trigger that cannot run must NOT consume the
                # one-shot -- the next transition of this session (or the
                # reconnect after the ASHA restart completes) still gets
                # its shot.
                decision, reason = "suppressed", "ASHA subprocess not running (left armed)"
            else:
                try:
                    devices = list(self.device_manager.list_connected())
                except Exception:
                    devices = []
                if not devices:
                    decision, reason = "suppressed", "no connected devices (left armed)"
                else:
                    self.gatt_triggered = True
                    flag_consumed = True
                    decision, reason = "fired", "first eligible STREAMING of this session"
                    fired = True
        self.logger.debug(
            "[GATT-TRIGGER] new=%s decision=%s reason=%s flag_before=%s flag_after=%s "
            "devices=%d thread=%s",
            new_state, decision, reason,
            "fired" if flag_before else "armed",
            "fired" if (flag_consumed or flag_before) else "armed",
            len(devices), thread_name)
        if not fired:
            report(self.event_bus, self.logger, Outcome.NOT_ATTEMPTED,
                   source='asha-streaming', operation='write', request_id=request_id('asha-trigger'),
                   backend='bluetoothctl-script', message=reason)
            if decision == "ignored" and reason == "one-shot already fired":
                # Historical message, kept verbatim for log greppers.
                self.logger.debug(
                    "[GATT-TRIGGER] state change (new: %s) ignored: one-shot already fired",
                    new_state)
            elif decision == "ignored" and reason == "GATT Allow is false":
                self.logger.debug(
                    "[GATT-TRIGGER] state change (new: %s) ignored: GATT Allow is false",
                    new_state)
            elif decision == "suppressed":
                self.logger.warning(
                    "[GATT-TRIGGER] state change (new: %s) suppressed: %s -- one-shot "
                    "left ARMED for the next transition/session",
                    new_state, reason)
            return

        self.logger.info("Detected audio state change")
        self.logger.gatt("Triggering GATT operations concurrently...")
        started = self.fire_gatt_for_all_devices()
        if started == 0:
            # Race fallback: state changed between the pre-check and the
            # spawn (device dropped, ASHA died).  Leave the session ARMED
            # instead of burned -- the next transition retries.
            self._rearm_gatt("trigger produced no pokes (post-check)")

    def on_device_connected(self, mac=''):
        """DeviceConnected subscriber: invalidate outstanding poke reattempts.

        Field direction (2026-10-16): "invalidate the reattempts on new
        asha".  A new ASHA connection ends the previous connection set's
        outstanding volume-poke reattempts: remaining repetitions of a
        running sequence stop before their next poke (_run_device_sequence_
        locked) and a pending RETRY.VOLUME_* retry loop ends at its next
        cancellation check (_perform_poke_with_retries).  Pokes already in
        flight cannot be recalled (each is an independent bluetoothctl
        child whose remote write may already be accepted); only the
        OUTSTANDING reattempts are invalidated.  Sequences started after
        this bump carry the new epoch and run normally, and the one-shot
        flag's own lifecycle (re-arm boundaries, session scoping) is
        untouched.  Runs on the publisher's thread (ConnectionMonitor);
        never raises.
        """
        try:
            with self._gatt_lock:
                self._gatt_conn_epoch += 1
                epoch = self._gatt_conn_epoch
            self.logger.info(
                "[GATT-TRIGGER] new ASHA connection %s; outstanding volume-poke "
                "reattempts invalidated (connection epoch %d)",
                mac or '?', epoch)
        except Exception:
            self.logger.debug(
                "DeviceConnected reattempt invalidation failed", exc_info=True)

    def _gatt_connection_epoch(self):
        """Current poke-path connection epoch (lock-consistent read).

        getattr-guarded like every late-wired collaborator: bare/minimal
        instances (shutdown-hazard tests construct AshaMonitor.__new__ with
        only the attributes a sequence touches) read the counter directly
        and default to 0; the bump path always runs on a fully constructed
        monitor, where the lock orders it against the reader thread."""
        lock = getattr(self, '_gatt_lock', None)
        if lock is None:
            return getattr(self, '_gatt_conn_epoch', 0)
        with lock:
            return self._gatt_conn_epoch

    def rearm_on_device_disconnected(self, event):
        """DeviceDisconnected subscriber: re-arm the one-shot.

        Task 22 reliability fix.  The one-shot guards ONE poke sequence
        per DEVICE CONNECTION session; its previous re-arm paths were
        two sink stdout markers ("Connected: false" / "Removing
        bluetooth device") that the real sink does not print for every
        disconnect shape, so a reconnect the sink SURVIVED left the
        flag consumed and the new session never triggered.  The
        manager already publishes DeviceDisconnected for every
        authoritatively-detected loss (ConnectionMonitor), so re-arming
        here implements the intended per-connection-session semantics
        on a channel that cannot be missed.  The stdout markers stay
        wired as additional re-arm paths.  Runs on the publisher's
        thread (ConnectionMonitor) -- hence the flag's lock.  Never
        raises.
        """
        try:
            name = getattr(event, "device_name", "") or "?"
            mac = getattr(event, "mac", "") or "?"
            self._rearm_gatt("device %s (%s) disconnected" % (name, mac))
        except Exception:
            self.logger.debug(
                "DeviceDisconnected re-arm failed", exc_info=True)

    def _rearm_gatt(self, reason):
        """Re-arm the one-shot (flag -> False).  Logs only on transition
        to avoid spam from repeated re-arm lines."""
        with self._gatt_lock:
            was = self.gatt_triggered
            self.gatt_triggered = False
        if was:
            self.logger.info("GATT one-shot re-armed (%s)", reason)

    def _handle_state_change_sink_restart(self, evt, pid):
        """Configurable sink restart on the sink's own PAUSED -> STREAMING
        report (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION, default False).

        Silent by design when disabled: the disabled feature must leave the
        historical behavior and its log shape completely untouched.

        The qualifying transition is the one the SINK reports
        ("on_change_state old: PAUSED  new: STREAMING", surfaced by
        AshaStreamParser as a structured state_change event); consecutive
        reported states are compared here, so raw word occurrences in
        unrelated output can never qualify.

        Decision matrix (when enabled, every state_change emits one
        [SINK-RESTART] DEBUG line answering WHY a transition did or did not
        schedule a restart):
          triggered                    -> one AshaRestart published; the
                                          existing subscriber runs
                                          restart() synchronously
          ignored: startup transition  -> the resume right after the FIRST
                                          PAUSED report of this sink
                                          process never triggers (loop
                                          guard: a replacement's own
                                          init/resume reports cannot cause
                                          an uncontrolled restart chain)
          ignored: pause too short     -> the pause that just ended held
                                          for less than
                                          ASHA.RESTART_SINK_MIN_PAUSE_SECONDS
                                          seconds: stream flapping never
                                          restarts the sink
          coalesced: already pending   -> a duplicate report while a
                                          request is pending adds nothing
          ignored: restart in progress -> _restarting owns the lifecycle
          suppressed: shutdown begun   -> no replacement after
                                          begin_shutdown()
          suppressed: sink not running -> nothing to restart; the death
                                          path owns a dead child (the
                                          tracking state is left as-is)
        """
        if not self._restart_sink_on_streaming:
            return
        st = self._sink_restart_state
        if st is None or st["pid"] != pid:
            # Output associated with a superseded process generation (the
            # reader-join timeout overlap window): a terminated process's
            # reports must never affect the replacement's tracking state.
            self.logger.debug(
                "[SINK-RESTART] stale state report pid=%s ignored "
                "(current generation pid=%s)", pid, st["pid"] if st else None)
            return
        new_state = evt.get("new_state") if isinstance(evt, dict) else None
        if new_state == "PAUSED":
            # The FIRST PAUSED observation of this process is recorded but
            # never triggers (the resume that follows it is consumed as the
            # startup transition below).  Repeated PAUSED reports are
            # idempotent here, never separate transitions.  The pause
            # interval's start timestamp is taken on the FIRST report of a
            # new pause (the previous reported state was not PAUSED) and is
            # preserved across repeated PAUSED reports, so the measured
            # PAUSED -> STREAMING duration always covers the whole pause.
            st["first_paused_seen"] = True
            if st.get("last") != "PAUSED":
                st["paused_at"] = time.monotonic()
        last = st["last"]
        st["last"] = new_state
        if last != "PAUSED" or new_state != "STREAMING":
            # Not a reported PAUSED -> STREAMING transition: first reports
            # of a session, STREAMING -> STREAMING and STREAMING -> PAUSED
            # all land here.
            return
        if not st["startup_consumed"]:
            st["startup_consumed"] = True
            self.logger.debug(
                "[SINK-RESTART] new=STREAMING ignored: startup resume after "
                "the first PAUSED of pid=%s", pid)
            return
        if self._restart_sink_min_pause > 0:
            # ASHA.RESTART_SINK_MIN_PAUSE_SECONDS: only a pause that held at
            # least this long qualifies.  A shorter PAUSED -> STREAMING
            # duration is flapping; restarting over it would tear down a
            # transport that just resumed.
            paused_at = st.get("paused_at")
            if paused_at is None:
                self.logger.debug(
                    "[SINK-RESTART] new=STREAMING ignored: no PAUSED timestamp "
                    "for pid=%s (transition without a recorded pause start)", pid)
                return
            pause_duration = time.monotonic() - paused_at
            if pause_duration < self._restart_sink_min_pause:
                self.logger.debug(
                    "[SINK-RESTART] new=STREAMING ignored: pause lasted %.1fs "
                    "(< ASHA.RESTART_SINK_MIN_PAUSE_SECONDS %.1fs) for pid=%s",
                    pause_duration, self._restart_sink_min_pause, pid)
                return
        if self._sink_restart_pending:
            self.logger.debug(
                "[SINK-RESTART] new=STREAMING coalesced: restart already "
                "pending")
            return
        if self._restarting:
            self.logger.debug(
                "[SINK-RESTART] new=STREAMING ignored: restart already in "
                "progress")
            return
        if self._process_exit_pending:
            self.logger.debug(
                "[SINK-RESTART] new=STREAMING suppressed: application "
                "shutdown has begun")
            return
        if not self._asha_is_running():
            self.logger.debug(
                "[SINK-RESTART] new=STREAMING suppressed: ASHA subprocess "
                "not running")
            return
        self._sink_restart_pending = True
        self.logger.info(
            "[SINK-RESTART] PAUSED -> STREAMING reported by sink pid=%s: "
            "scheduling sink restart through the existing lifecycle owner",
            pid)
        # The event bus calls the AshaRestart subscriber (BluetoothManager)
        # synchronously on this reader thread, so monitor.restart() runs here;
        # _read_output's supersession check stops this session resuming after it.
        self.event_bus.publish(AshaRestart())

    def _asha_is_running(self) -> bool:
        """True only when the ASHA subprocess is tracked AND its pid is
        alive.  This is the hard ordering guard: GATT operations must
        never run before (or after) ASHA is actually up.

        kill(pid, 0) semantics: ProcessLookupError means the pid is gone;
        EPERM would mean the process EXISTS but signal delivery is denied
        (never the case for the manager's own child, but treated as alive
        for correctness rather than scheduling a false restart)."""
        try:
            with self.runtime.asha_lock:
                started = self.runtime.asha_started
                handle = self.runtime.asha_handle
        except Exception:
            return False
        if not started or not handle:
            return False
        try:
            os.kill(handle[0], 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            # EPERM on signal 0: the process exists (owned by another uid).
            pass
        except OSError:
            return False
        return True

    def fire_gatt_for_all_devices(self):
        """Spawn one policy-controlled thread per connected device, concurrently.

        Returns the number of device sequences actually spawned; 0 when
        suppressed (ASHA not running / no connected devices) -- the
        caller uses this to un-consume the one-shot via the post-check
        re-arm so a suppressed trigger never burns the session's shot.
        """
        if not self._asha_is_running():
            self.logger.warning(
                "GATT trigger suppressed: ASHA subprocess not running "
                "(GATT must never run before ASHA)")
            return 0
        # Process-terminal shutdown: no NEW poke sequence may start once
        # begin_shutdown() has been called.  The one-shot flag is left
        # armed; a later session re-decides.  Without this gate a trigger
        # racing the shutdown could spawn sequences that keep writing
        # volume to devices while the teardown (and, with
        # ASHA.PERSIST_ON_EXIT=true, the still-alive ASHA subprocess that
        # keeps _asha_is_running() true) is already being torn down.
        if self._process_exit_pending:
            self.logger.debug(
                "GATT trigger suppressed: process shutdown in progress")
            return 0
        devices = self.device_manager.list_connected()
        if not devices:
            self.logger.gatt("GATT trigger: no connected devices")
            return 0
        spawned = 0
        for mac, name, dtype in devices:
            threading.Thread(
                target=self.run_device_sequence,
                args=(mac, name, dtype),
                daemon=self._thread_settings.use_daemon_threads,
                name="gatt-seq-%s" % mac,
            ).start()
            spawned += 1
        return spawned

    def run_device_sequence(self, mac, name, dtype):
        """Frequency_int pokes spaced by Trigger.Duration_s; mode
        "increment" scales the delay per poke (0.3/0.6/0.9 for the
        defaults), anything else pokes at a constant interval.

        Runs on its own gatt-seq-<mac> worker thread.  Task 22: an
        unexpected exception here used to vanish into threading's
        excepthook (stderr only) -- now logged through the application
        logger with full traceback so GATT failures are observable.
        """
        self._gatt_operation_context.request_id = request_id('asha-sequence')
        try:
            self._run_device_sequence_locked(mac, name, dtype)
        except Exception:
            self.logger.error(
                "GATT device sequence crashed for %s (%s)", name, mac,
                exc_info=True)
        finally:
            self._gatt_operation_context.__dict__.clear()

    def _run_device_sequence_locked(self, mac, name, dtype):
        frequency = getattr(self._gatt_settings, "frequency_int", None)
        frequency = DEFAULTS["GATT"]["FREQUENCY_INT"] if frequency is None else int(frequency)
        duration = getattr(self._gatt_settings, "trigger_duration", None)
        duration = DEFAULTS["GATT"]["TRIGGER_DURATION"] if duration is None else float(duration)
        mode = str(getattr(self._gatt_settings, "trigger_mode", DEFAULTS["GATT"]["TRIGGER_MODE"])
                   or DEFAULTS["GATT"]["TRIGGER_MODE"])
        # This sequence's connection epoch: a new ASHA connection
        # (on_device_connected) invalidates the outstanding reattempts of
        # the previous connection set -- the remaining repetitions stop
        # before their next poke.  A sequence started after that call
        # captures the new epoch and runs normally.
        epoch = self._gatt_connection_epoch()
        for i in range(1, frequency + 1):
            # Process-terminal shutdown between repetitions: a RUNNING poke
            # cannot be recalled (it is an independent bluetoothctl child
            # whose remote write may already be accepted), but no further
            # repetition is issued once teardown has been declared.  Checked
            # BEFORE the inter-poke delay so the thread returns promptly.
            if self._process_exit_pending:
                self.logger.debug(
                    "GATT sequence for %s stopped before repetition %d: "
                    "process shutdown in progress", name, i)
                return
            # New-ASHA invalidation between repetitions: the remaining
            # repetitions were decided for the previous connection set.
            if self._gatt_connection_epoch() != epoch:
                self.logger.info(
                    "GATT sequence for %s stopped before repetition %d: "
                    "outstanding reattempts invalidated by a new ASHA connection",
                    name, i)
                return
            delay = duration * i if mode == "increment" else duration
            time.sleep(delay)
            self._gatt_operation_context.repetition = i
            outcome = self._perform_poke_with_retries(mac, name, dtype)
            if outcome == Outcome.UNCONFIRMED:
                return # never repeat an operation whose result is unconfirmed

    def _perform_poke_with_retries(self, mac, name, dtype):
        """One volume poke, retried per the independent RETRY.VOLUME_* policy.

        Default configuration (RETRY.VOLUME_ENABLED=false) and minimal wiring
        both take the first branch: the poke runs exactly once and its outcome
        is returned unchanged -- byte-identical to the pre-policy behaviour.
        With the policy enabled, an unconfirmed poke may repeat after
        RETRY.VOLUME_DELAY_S when ON_UNCERTAIN='retry' explicitly authorizes
        it; the write sets the same configured volume level again (a level,
        not a step).  A suppressed poke (ASHA subprocess gone) is never
        retried: the one-shot stays armed for the next transition.
        """
        # This retry loop's connection epoch, captured BEFORE the initial
        # poke: a new ASHA connection (on_device_connected) landing during
        # or after that poke ends the loop at its next cancellation check,
        # so no outstanding reattempt of the previous connection set ever
        # fires.  A loop that starts after that call captures the new
        # epoch and runs normally.
        epoch = self._gatt_connection_epoch()
        outcome = self.perform_gatt_operations(mac, name, dtype)
        policy = self._volume_retry
        if (policy is None or not policy.enabled
                or outcome in (Outcome.BACKEND_CONFIRMED, Outcome.NOT_ATTEMPTED)):
            return outcome

        class _PokeNotAttempted(Exception):
            pass

        # The initial poke ALREADY ran above.  It enters the retry engine as
        # attempt 1 so the engine's counting contract holds exactly: one
        # initial attempt plus at most RETRY.VOLUME_MAX_RETRIES additional
        # pokes (a finite N never re-issues the initial poke a second time,
        # which would repeat a non-idempotent write).
        if outcome == Outcome.UNCONFIRMED:
            first = AttemptResult(FINAL_UNCERTAIN)
        else:
            first = AttemptResult(FINAL_FAILED)

        def perform(attempt):
            if attempt == 1:
                return first
            out = self.perform_gatt_operations(mac, name, dtype)
            if out == Outcome.BACKEND_CONFIRMED:
                return AttemptResult(FINAL_CONFIRMED)
            if out == Outcome.NOT_ATTEMPTED:
                raise _PokeNotAttempted()
            # Classification: rc!=0, fail markers and
            # timeouts are all 'no confirmed script result' -> uncertain,
            # and only the explicit ON_UNCERTAIN='retry' opt-in repeats one.
            return AttemptResult(FINAL_UNCERTAIN)

        self.logger.debug(
            "Volume poke for %s ended %s; retry policy enabled (max=%s unlimited=%s delay=%.3fs on_uncertain=%s)",
            name, outcome, policy.max_retries, policy.unlimited,
            policy.delay_s, policy.on_uncertain)
        try:
            final, _attempts = execute_with_retries(
                perform, policy,
                cancelled=lambda: (not self._asha_is_running()
                                   or self._gatt_connection_epoch() != epoch),
                label='volume poke %s' % mac,
                logger=self.logger)
        except _PokeNotAttempted:
            return Outcome.NOT_ATTEMPTED
        return Outcome.BACKEND_CONFIRMED if final == FINAL_CONFIRMED else Outcome.UNCONFIRMED

    # bluetoothctl interactive mode commonly exits 0 even when a
    # gatt.write / connect FAILED (the error lands on stdout); without
    # an output check, "GATT operations completed" logged on rc==0 was
    # a lie.  These lowercase markers cover the known failure shapes.
    # Configurable via GATT.FAIL_MARKERS: instances use the frozen
    # GattManagerSettings.fail_markers snapshot (lowercased); this class
    # attribute is the registered default used only when that is None.
    _GATT_FAIL_MARKERS = tuple(DEFAULTS["GATT"]["FAIL_MARKERS"])

    def perform_gatt_operations(self, mac, name, dtype):
        """One poke: connect + gatt.select-attribute + gatt.write via a
        bluetoothctl script fed over stdin (exact reference mechanism).

        Task 22 honesty fix: bounded subprocess timeout (a hung
        bluetoothctl used to block this thread forever) and completion
        decided on rc AND the output -- bluetoothctl exits 0 even when
        the write failed, so rc alone made "completed" unreliable.
        Success/failure/timeout are now three distinct, logged outcomes.
        """
        started = time.monotonic()
        rid = getattr(self._gatt_operation_context, 'request_id', None) or request_id('asha-poke')
        repetition = getattr(self._gatt_operation_context, 'repetition', 1)
        def record(outcome, uuid='', vol='', message=''):
            report(self.event_bus, self.logger, outcome, source='asha-streaming', operation='write',
                   request_id=rid, mac=mac, uuid=uuid, requested_value=vol,
                   backend='bluetoothctl-script', elapsed=time.monotonic()-started,
                   repetition=repetition, message=message)
            return outcome
        # Ordering guard: never GATT before (or after) ASHA is up.
        if not self._asha_is_running():
            self.logger.warning(
                "GATT operations skipped for %s: ASHA subprocess not running "
                "(GATT must never run before ASHA)", name)
            return record(Outcome.NOT_ATTEMPTED, message='ASHA subprocess not running')
        # Field direction (2026-10-16): the last volume requested through
        # the GTK UI (ManualGattTrigger -> RequestedVolumeState) overrides
        # the configured automatic byte for BOTH device roles; the UUID
        # selection below is unchanged (the manual GTK write sends the
        # same byte to both roles' UUIDs).  A later request replaces the
        # override before the next poke; no request keeps the configured
        # values byte-identical.  getattr-guarded like every late-wired
        # collaborator: bare/minimal instances (shutdown-hazard tests
        # construct AshaMonitor.__new__ with only the attributes a
        # sequence touches) read the configured byte.
        gui_volume = (self._requested_volume.volume()
                      if getattr(self, "_requested_volume", None) is not None else None)
        if dtype == "secondary":
            uuid = getattr(self._gatt_settings, "volume_sec_id", DEFAULTS["GATT"]["VOLUME_SEC_ID"])
            configured = getattr(self._gatt_settings, "volume_sec_value", DEFAULTS["GATT"]["VOLUME_SEC_VALUE"])
        else:
            uuid = getattr(self._gatt_settings, "volume_id", GATT_DEFAULT_UUID)
            configured = getattr(self._gatt_settings, "volume_value", GATT_DEFAULT_VOLUME)
        vol = gui_volume if gui_volume is not None else configured
        if gui_volume is not None:
            self.logger.gatt(
                "GATT volume for %s: last GUI-requested %s overrides configured automatic %s",
                name, gui_volume, configured)
        self.logger.gatt(
            "Starting GATT operations for %s with volume %s, UUID %s", name, vol, uuid)
        # One-shot script template (GATT.SCRIPT_TEMPLATE via
        # GattManagerSettings.script_template).  Exactly three %s placeholders: (mac, uuid, value).
        script_template = (getattr(self._gatt_settings, "script_template", None)
                           or DEFAULTS["GATT"]["SCRIPT_TEMPLATE"])
        script = script_template % (mac, uuid, vol)
        ctl_timeout = float(getattr(self._gatt_settings, "bluetoothctl_timeout",
                                    DEFAULTS["GATT"]["BLUETOOTHCTL_TIMEOUT"]))
        # bluetoothctl argv (BTP.BLUETOOTHCTL_CMD via
        # GattManagerSettings.bluetoothctl_cmd).
        ctl_cmd = list(getattr(self._gatt_settings, "bluetoothctl_cmd", None)
                       or DEFAULTS["BTP"]["BLUETOOTHCTL_CMD"])
        try:
            result = subprocess.run(ctl_cmd, input=script,
                                    capture_output=True, text=True,
                                    timeout=ctl_timeout, check=False,
                                    **helper_text.current().popen_kwargs())
        except subprocess.TimeoutExpired:
            self.logger.error(
                "GATT operations TIMED OUT for %s after %.1fs (mac=%s) -- "
                "write outcome unconfirmed; no retry", name, ctl_timeout, mac)
            return record(Outcome.UNCONFIRMED, uuid, vol, 'Timeout; remote outcome unknown')
        except Exception as e:
            self.logger.error("GATT operations unconfirmed for %s: %s", name, e, exc_info=True)
            return record(Outcome.UNCONFIRMED, uuid, vol, str(e))
        output = "\n".join(part for part in ((result.stdout or ""), (result.stderr or "")) if part)
        flat = output.lower()
        # None (minimal wiring) selects the registered markers; an explicitly
        # configured empty list disables the text checks, as documented.
        fail_markers = getattr(self._gatt_settings, "fail_markers", None)
        fail_markers = self._GATT_FAIL_MARKERS if fail_markers is None else tuple(fail_markers)
        fail_hit = next((m for m in fail_markers if m in flat), None)
        if result.returncode == 0 and fail_hit is None:
            self.logger.gatt(
                "GATT operations completed with volume %s and UUID %s", vol, uuid)
            return record(Outcome.BACKEND_CONFIRMED, uuid, vol,
                          'Existing script success criterion; not device readback')
        else:
            excerpt_chars = int(getattr(self._gatt_settings, "fail_log_excerpt_chars",
                                        DEFAULTS["GATT"]["FAIL_LOG_EXCERPT_CHARS"]))
            excerpt = " ".join(output.split())[:excerpt_chars]
            self.logger.error(
                "GATT operations FAILED for %s (mac=%s): rc=%s marker=%s output=%s",
                name, mac, result.returncode, fail_hit or "none", excerpt or "<empty>")
            return record(Outcome.UNCONFIRMED, uuid, vol, excerpt or 'No confirmed script result')

    @property
    def _mode_override(self):
        return self._context.mode_override

    def start(self):
        # Cheap pre-check so a redundant start() (e.g. from the
        # AshaStarted event when a reader is already running, or from
        # BluetoothManager.start() before ASHA exists) does NOT recreate
        # the wake pipe out from under the live reader thread, whose
        # select() is blocked on the old pipe's read end.
        with self.runtime.asha_lock:
            handle = self.runtime.asha_handle
            if not handle or self._reader_thread is not None:
                # Duplicate-reader guard: if a reader thread object is
                # still registered AND alive, refuse to create a second
                # one -- there must never be two readers consuming one
                # ASHA session.
                t = self._reader_thread
                if handle and t is not None and t.is_alive():
                    self.logger.warning(
                        "[SINK-LIFECYCLE] ASHA_READER_DUPLICATE_REFUSED existing=%s#%s",
                        t.name, t.ident)
                return
        with self.runtime.asha_lock:
            handle = self.runtime.asha_handle
            if not handle or self._reader_thread is not None:
                return
            # New reader session.  Decided under the same lock as the duplicate
            # check: a start() that lost the race to a concurrent one must not
            # recreate the wake pipe (closing the descriptors the live reader is
            # selecting on) or clear the stop flag of the reader that won.
            # Clear the graceful-shutdown flag from any previous session so the
            # new reader runs in normal mode.
            self._shutdown_requested = False
            self._reader_stop.clear()
            self._create_wake_pipe()
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_READER_CREATED pid=%s", handle[0])
            t = threading.Thread(target=self._read_output, daemon=self._thread_settings.use_daemon_threads, name="asha-reader")
            t.start()
            self._reader_thread = t
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_READER_STARTED thread=%s#%s pid=%s",
                t.name, t.ident, handle[0])
            self._last_lifecycle.update(
                detached=False, detached_pid=None,
                reader_joined=False, sigint_sent=False, process_exited=None,
            )

    def _stop_reader(self, join: bool = True):
        """Ask the Python reader thread to stop, and (optionally) join it.

        Wake order: set the stop event FIRST, then write to the wake
        pipe so a reader blocked in select() returns immediately.  The
        reader is never left running past this method's join unless it
        misses the (logged, bounded) join deadline.

        The reader may already have exited on its own (graceful-drain
        EOF, process death) and self-deregistered; that still counts as
        joined and is logged as such -- the lifecycle record must show
        the reader was accounted for either way.
        """
        self.logger.debug("[SINK-LIFECYCLE] ASHA_READER_STOP_REQUESTED")
        self._reader_stop.set()
        if self._wake_w is not None:
            try:
                os.write(self._wake_w, b"\x00")
            except (OSError, ValueError, BrokenPipeError):
                pass
        t = self._reader_thread
        if t is None:
            self._last_lifecycle["reader_joined"] = True
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_READER_JOINED (reader already exited "
                "and self-deregistered)")
            return
        if not join or t is threading.current_thread():
            return
        t.join(timeout=self._reader_join_timeout)
        if t.is_alive():
            self.logger.warning(
                "[SINK-LIFECYCLE] ASHA_READER_JOIN_TIMEOUT thread=%s#%s after %.1fs "
                "(bounded fallback; NOT daemonized away silently)",
                t.name, t.ident, self._reader_join_timeout)
        else:
            self._last_lifecycle["reader_joined"] = True
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_READER_JOINED thread=%s#%s", t.name, t.ident)

    def _await_reader_drain(self):
        """Bounded wait for the reader to finish consuming the exited
        child's final output (it returns on EOF/EIO by itself).  Never
        waits on the reader's own thread; never longer than drain_timeout.
        """
        t = self._reader_thread
        if t is None or t is threading.current_thread() or not t.is_alive():
            return
        t.join(timeout=self._drain_timeout)

    def _clear_reader_ref_if_stopped(self):
        """Clear the reader registration under asha_lock, but only when
        the registered thread has actually finished (or is unset).

        Required for race-safety with start(): a dead reader's
        registration must be dropped atomically with respect to a
        concurrent start(), or a redundant reader could be refused (or
        worse, created while an old one lingers).  A still-alive reader
        (join deadline missed) is deliberately left registered so
        start()'s duplicate guard keeps refusing new readers.
        """
        t = self._reader_thread
        if t is None or not t.is_alive():
            with self.runtime.asha_lock:
                if self._reader_thread is t:
                    self._reader_thread = None

    def stop(self):
        """Tear down the current ASHA session.

        Two lifecycle modes, selected ONLY for process-terminal
        application shutdown (begin_shutdown() called):

        persist (PERSIST_ON_EXIT=true):
            The asha_pipewire_sink subprocess intentionally survives the
            Python application.  The Python reader thread is stopped and
            joined, Python-owned PTY/fd resources are released, and the
            session is recorded as intentionally detached -- the child
            is NEVER signaled here.

        graceful (PERSIST_ON_EXIT=false, or any stop() without
        begin_shutdown() -- e.g. partial restarts):
            The child receives SHUTDOWN_SIGNAL (SIGINT -- the C++ sink's
            graceful path) and the reader keeps CONSUMING its final
            output until EOF.  Bounded escalation (TERMINATE_SIGNAL then
            FORCE_KILL_SIGNAL) only if the child refuses to exit.  Then:
            reader stopped and joined, fds closed, process reaped, all
            session state cleared.

        In BOTH modes no Python reader thread and no Python-owned fd
        survives this call.
        """
        acquired = self._lifecycle_lock.acquire(blocking=True)
        try:
            persist = self._persist_on_exit and self._process_exit_pending
            with self.runtime.asha_lock:
                handle = self.runtime.asha_handle
            pid = proc = master_fd = is_pty = None
            if handle:
                pid, proc, master_fd, is_pty = handle

            if not handle:
                # Nothing running: make sure no stale reader thread
                # object survives either.
                self._stop_reader(join=True)
                self._clear_reader_ref_if_stopped()
                with self.runtime.asha_lock:
                    self.runtime.asha_handle = None
                    self.runtime.asha_started = False
                return

            if persist:
                self.logger.debug(
                    "[SINK-LIFECYCLE] ASHA_PERSISTING_ON_EXIT pid=%s "
                    "(subprocess will intentionally survive Python exit)", pid)
                # 1. Stop the PYTHON reader only -- never signal the child.
                self._stop_reader(join=True)
                self._clear_reader_ref_if_stopped()
                # 2. Release Python-owned descriptors (PTY master or pipe).
                self._asha_proc.close_session_fds(proc, master_fd, is_pty)
                # 3. Clear ownership; record the intentional detach.
                with self.runtime.asha_lock:
                    self.runtime.asha_handle = None
                    self.runtime.asha_started = False
                self._last_lifecycle.update(detached=True, detached_pid=pid)
                self.logger.debug(
                    "[SINK-LIFECYCLE] ASHA_PROCESS_DETACHED pid=%s "
                    "(reader stopped+joined, Python fds released, child left running)",
                    pid)
                self.logger.debug(
                    "[SINK-LIFECYCLE] ASHA_RESOURCES_CLEARED mode=persistent pid=%s", pid)
                return

            # ---- graceful teardown (default / partial restart) ----
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_SHUTDOWN_REQUESTED pid=%s signal=%s grace=%.1fs",
                pid, self._shutdown_signal, self._shutdown_grace)
            # The reader keeps consuming the child's final output until
            # EOF; it suppresses death/restart events while this flag is
            # set (it is reset by the next reader session's start()).
            self._shutdown_requested = True
            sig_sent = False
            if self._shutdown_signal:
                sig_sent = self._asha_proc.send_signal(pid, self._termination_signal_settings.shutdown_signum)
                if sig_sent:
                    self.logger.debug(
                        "[SINK-LIFECYCLE] ASHA_SIGINT_SENT pid=%s signal=%s",
                        pid, self._shutdown_signal)
            t_sd = time.monotonic()
            exited = self._asha_proc.wait_exit(proc, self._shutdown_grace)
            if not exited and pid is not None:
                # Bounded escalation 1: the sink's configured terminate
                # signal (SIGTERM by default).
                self.logger.debug(
                    "[SINK-LIFECYCLE] ASHA_ESCALATION pid=%s signal=%s (no exit within %.1fs)",
                    pid, self._terminate_signal_name, self._shutdown_grace)
                self._asha_proc.send_signal(pid, self._termination_signal_settings.terminate_signum)
                exited = self._asha_proc.wait_exit(proc, self._terminate_wait)
            if not exited and pid is not None:
                # Bounded escalation 2 (last resort): force kill.
                self.logger.debug(
                    "[SINK-LIFECYCLE] ASHA_FORCE_KILL pid=%s signal=%s",
                    pid, self._force_kill_signal_name)
                self._asha_proc.send_signal(pid, self._termination_signal_settings.force_kill_signum)
                exited = self._asha_proc.wait_exit(proc, self._post_sigkill_wait)
            if exited:
                self._last_lifecycle["process_exited"] = True
                rc = None
                try:
                    rc = proc.poll() if proc is not None else None
                except Exception:
                    rc = "unknown"
                self.logger.debug(
                    "[SINK-LIFECYCLE] ASHA_PROCESS_EXITED pid=%s returncode=%s after %.1fs",
                    pid, rc, time.monotonic() - t_sd)
            else:
                self._last_lifecycle["process_exited"] = False
                self.logger.warning(
                    "[SINK-LIFECYCLE] ASHA_PROCESS_EXIT_UNCONFIRMED pid=%s "
                    "(ignored every signal; leaving it to the OS)", pid)
            # Child is exiting/exited (or every signal was ignored): stop
            # the reader.  It has normally already finished draining to
            # EOF and exited on its own; the join is then immediate.
            # That is NOT guaranteed: a reader delayed by a stalled log
            # sink / scheduling can still hold unread final output when the
            # child's exit is observed here, and setting _reader_stop first
            # would cut the drain short and drop the sink's shutdown lines.
            # Give it the existing bounded drain budget to reach EOF on its
            # own (only when the child actually exited -- otherwise no EOF
            # is coming and the reader is stopped as before).
            if exited:
                self._await_reader_drain()
            self._stop_reader(join=True)
            self._clear_reader_ref_if_stopped()
            self._asha_proc.close_session_fds(proc, master_fd, is_pty)
            self._asha_proc.reap(proc, self._post_sigkill_wait)
            with self.runtime.asha_lock:
                self.runtime.asha_handle = None
                self.runtime.asha_started = False
            self._last_lifecycle.update(sigint_sent=bool(sig_sent))
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_RESOURCES_CLEARED mode=graceful pid=%s exited=%s",
                pid, exited)
        finally:
            self._close_wake_pipe()
            if acquired:
                self._lifecycle_lock.release()

    def _drain_until_eof(self, fd):
        """Consume the child's final output until EOF/EIO, a reader-stop
        request, or the bounded drain cap.

        Used by the reader thread when a graceful shutdown has been
        requested (stop() with PERSIST_ON_EXIT=false, or a partial-
        restart teardown that still terminates the child): the C++
        sink's SIGINT output ("Stopping...", "Stopping asynchronous
        buffer thread", "Requesting Stream Stop", "Sending ACP stop")
        must be consumed and logged BEFORE the reader is considered
        finished.  EOF detection:

          * pipe mode  -- os.read() returns b"" after the child exits;
          * PTY mode   -- os.read() raises OSError (EIO on Linux) on the
                          master once the child has exited and closed
                          the slave.

        Parser events are deliberately NOT published during the drain:
        the application is shutting down, and stats/restart reactions
        are neither wanted nor safe there.  Every byte is still routed
        through _log_raw so the final lines remain observable.
        """
        cap_deadline = time.monotonic() + self._drain_timeout
        total = 0
        self.logger.debug(
            "[SINK-LIFECYCLE] ASHA_READER_DRAIN_START cap=%.1fs", self._drain_timeout)
        try:
            while not self._reader_stop.is_set() and time.monotonic() < cap_deadline:
                try:
                    remaining = cap_deadline - time.monotonic()
                    if remaining <= 0:
                        break
                    r, _, _ = select.select([fd], [], [], min(self._select_timeout, self._drain_select_cap, remaining))
                except (OSError, ValueError):
                    break
                if self._reader_stop.is_set():
                    break
                if not r:
                    continue
                try:
                    data = os.read(fd, self._read_buf_size)
                except (OSError, ValueError):
                    break  # EOF/EIO (PTY master after child exit) or fd closed
                if not data:
                    break  # EOF (pipe closed by child exit)
                total += len(data)
                self._log_raw(data)
        finally:
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_READER_DRAIN_DONE bytes=%d stop_requested=%s",
                total, self._reader_stop.is_set())

    def _on_state_change_event(self, evt, pid):
        """Reader-thread handling of one parser ``state_change`` event.

        Returns True when the session was superseded while dispatching (the
        reader must exit), False otherwise.  Extracted unchanged from
        ``_read_output``; every consumer is individually guarded so none can
        take the reader down.
        """
        # The reader thread owns death/restart
        # detection; a failure inside the GATT
        # trigger path (logging backend, config
        # object, device registry -- anything) must
        # never take the reader down.  Same
        # philosophy as _log_raw above.
        try:
            self._handle_state_change_gatt(evt)
        except Exception:
            self.logger.error(
                "State-change GATT trigger failed",
                exc_info=True)
        # Stream-state tracking for the ASHA
        # Start/Stop control: the same parser event,
        # an independent consumer.  The engine's
        # on_stream_state is cheap (lock + notify);
        # every GATT write runs on the engine's own
        # worker thread, never here.
        self._stream_control_state(evt.get("new_state"))
        # Configurable sink restart on a reported
        # PAUSED -> STREAMING transition (ASHA.
        # RESTART_SINK_ON_STREAMING_TRANSITION).
        # Same reader-thread safety philosophy as the
        # two consumers above: a failure here must
        # never take the reader down.  The request is
        # published to the lifecycle owner's existing
        # AshaRestart subscriber; the event bus runs
        # that subscriber synchronously on THIS
        # thread, so the supersession check below is
        # what keeps this session from resuming its
        # loop over a deliberately terminated pid.
        try:
            self._handle_state_change_sink_restart(evt, pid)
        except Exception:
            self.logger.error(
                "State-change sink-restart trigger failed",
                exc_info=True)
        # The dispatch above may have run a full restart()
        # ON THIS THREAD (synchronous event bus): the
        # remaining buffered events belong to the
        # terminated generation and must not be published.
        return self._session_superseded(pid)

    def _finish_reader_session(self, restart_needed):
        """Session-state cleanup when the read loop ends (see the ownership
        rules below).  Extracted unchanged from ``_read_output``.
        """
        # Only tear the session down if we are still the registered
        # reader; restart() may have already started a new process
        # and reader.  A REQUESTED stop (_reader_stop set, no death)
        # must NOT kill anything from here: stop() owns the session
        # and PERSIST_ON_EXIT mode intentionally keeps the child
        # alive.  An UNEXPECTED death is reaped HERE so the child
        # can never linger as an unreaped zombie with leaked fds.
        # A REQUESTED stop also means a lifecycle owner owns the
        # session state: stop()/restart() set _reader_stop BEFORE
        # reading/terminating/clearing the handle (restart() clears
        # this reader's registration only AFTER joining it, so we
        # are still registered at exit).  The owner clears the
        # handle itself; this cleanup must never race it.  A clear
        # landing between restart()'s handle read and its
        # replacement start made restart() log ASHA_RESTART_NO_
        # SESSION, skip terminate and spawn a spurious replacement
        # with the old sink still alive (orphaned audio transport);
        # a clear landing after the replacement start nulled the
        # replacement's own session handle.
        requested_stop = self._reader_stop.is_set()
        if self._reader_thread is threading.current_thread():
            if restart_needed:
                self._kill_current_session("process-death")
            elif requested_stop:
                # Session state belongs to the lifecycle owner that
                # requested this stop (stop() or restart()).
                pass
            elif not self._shutdown_requested:
                with self.runtime.asha_lock:
                    self.runtime.asha_started = False
                    self.runtime.asha_handle = None

    def _read_output(self):
        _lc_pid = None
        try:
            # One-shot GATT trigger flag is PER READER SESSION (same as
            # the reference mechanism initializing it at read_asha_output
            # entry): a fresh session always starts armed.
            # Under _gatt_lock: a DeviceDisconnected re-arm (event-bus
            # subscriber thread) can race a session start.
            with self._gatt_lock:
                self.gatt_triggered = False
            # Stream-control baseline: a fresh reader session means a
            # (re)created sink stream whose state is unknown until its first
            # reported transition.  Cheap; never raises.
            self._stream_control_started()
            with self.runtime.asha_lock:
                handle = self.runtime.asha_handle
                if not handle:
                    return
            pid, _proc, fd, _is_pty = handle
            _lc_pid = pid
            # Sink-restart tracking is PER PROCESS GENERATION (one reader
            # session == one sink process): the resume right after the first
            # PAUSED report of this process never triggers, and the tracking
            # state never bridges into a replacement's session.  Clearing the
            # pending request here also guarantees a request that never got
            # dispatched cannot suppress the replacement's own future
            # triggers.
            self._sink_restart_state = {
                "pid": pid,
                "first_paused_seen": False,
                "startup_consumed": False,
                "last": None,
                "paused_at": None,
            }
            self._sink_restart_pending = False
            restart_needed = False
            timer_started = False
            deadline = 0.0

            while not self._reader_stop.is_set():
                # Supersession guard FIRST: a synchronous AshaRestart dispatch
                # (event bus runs subscribers on the publisher's thread) can
                # have replaced this session between two iterations; the
                # probe/select below belong to a dead generation then.
                if self._session_superseded(pid):
                    return
                if self._shutdown_requested:
                    # Graceful shutdown in progress: keep consuming the
                    # child's final output until EOF (or the bounded
                    # cap), then exit QUIETLY -- no AshaDied/AshaRestart
                    # publication.  stop() owns the state cleanup.
                    self._drain_until_eof(fd)
                    return

                if timer_started and time.monotonic() > deadline:
                    self._on_session_timeout()
                    return

                # Child-liveness probe (the historical mechanism, pinned by
                # the reader-profile/restart-suppression contracts): a dead
                # pid raises ProcessLookupError here, a managed stop is seen
                # via _reader_stop above, and EOF/EIO below owns the rest.
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    if self._shutdown_requested:
                        # Child exited during a coordinated graceful
                        # shutdown; drain whatever it wrote last, then
                        # exit quietly.
                        self._drain_until_eof(fd)
                        return
                    restart_needed = True
                    break

                # The wake pipe exists only in production wiring (start()
                # creates it; minimal/test wiring leaves both ends None):
                # select only the fds that exist.
                watch_fds = [fd] if self._wake_r is None else [fd, self._wake_r]
                r, _, _ = select.select(watch_fds, [], [], self._select_timeout)
                if self._wake_r is not None and self._wake_r in r:
                    try:
                        os.read(self._wake_r, self._read_buf_size)
                    except (OSError, ValueError):
                        pass
                    if self._reader_stop.is_set():
                        break
                    continue
                if fd in r:
                    try:
                        data = os.read(fd, self._read_buf_size)
                    except (OSError, ValueError):
                        data = None
                    if not data:
                        if self._shutdown_requested:
                            # EOF during graceful shutdown: final output
                            # has been consumed up to EOF; exit quietly.
                            self.logger.debug(
                                "[SINK-LIFECYCLE] ASHA_READER_EOF pid=%s "
                                "(clean EOF during graceful shutdown)", pid)
                            return
                        restart_needed = True
                        break
                    # Route every byte the ASHA subprocess writes into the
                    # DEBUG log, ahead of and independent from parser
                    # interpretation below.  Previously only bytes the
                    # parser recognized as a specific event (stats,
                    # critical, ready, ...) had any observable effect;
                    # anything else -- codec negotiation detail, GATT
                    # progress, warnings the binary itself prints -- was
                    # read and silently discarded.  This does not change
                    # parsing/event behavior: the same `data` is still fed
                    # to self.parser.feed() right after, unchanged.
                    self._log_raw(data)
                    for evt in self.parser.feed(data):
                        if evt["type"] == "stats":
                            if self._on_stats(evt["data"]):
                                return
                        elif evt["type"] == "critical":
                            self._on_process_critical()
                            return
                        elif evt["type"] == "ready":
                            timer_started = True
                            deadline = time.monotonic() + self._timeout_qs
                        elif evt["type"] == "props_read":
                            timer_started = False
                        elif evt["type"] == "state_change":
                            timer_started = False
                            if self._on_state_change_event(evt, pid):
                                return
                        elif evt["type"] == "connected_false":
                            self._rearm_gatt("Connected: false")
                        elif evt["type"] == "remove":
                            self.event_bus.publish(AshaRemoveDevice(device_name=evt["name"]))
                            self._rearm_gatt("Removing bluetooth device")

            self._finish_reader_session(restart_needed)
            if restart_needed:
                self._on_process_death()
        except Exception as e:
            self.logger.error("Unhandled error in ASHA reader thread: %s", e, exc_info=True)
        finally:
            # Runs on every exit path (EOF, stop requested, process
            # death, or an exception above) -- the one place that can
            # guarantee a trailing partial line (no terminating "\n" yet)
            # is not silently lost.  See _flush_raw's docstring.
            self._flush_raw()
            # The reader session is over wherever it ended: drop the
            # stream-control baseline and invalidate its pending work.
            # Only when this session was SUPERSEDED (a replacement reader is
            # registered in our place -- the synchronous AshaRestart dispatch
            # already started the replacement's session) must the engine
            # session be left alone: stopping it here would discard the
            # replacement's baseline and pending work.  A registered reader
            # and an unregistered one (direct _read_output start, or a
            # registration already cleared after our exit) both own their
            # session's teardown exactly as before.
            _reg = self._reader_thread
            if _reg is None or _reg is threading.current_thread():
                self._stream_control_stopped()
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_READER_EXITED thread=%s pid=%s",
                threading.current_thread().name, _lc_pid)
            # Only clear our thread reference if we are still the registered
            # reader.  restart() may have already started a new reader thread
            # and assigned _reader_thread to it; we must not overwrite that.
            if self._reader_thread is threading.current_thread():
                self._reader_thread = None

    def _on_session_timeout(self):
        """Timeout_qs expired after a ready event (reader thread).

        The reader exits after this returns."""
        if self._restarting:
            self.logger.debug("Old reader thread noticed timeout during active restart(); suppressing")
            return
        self.logger.warning("ASHA Timeout_qs exceeded - triggering reconnect")
        if self._timeout_teardown:
            self._teardown_all_devices()
        # The sink is unresponsive but may still be ALIVE:
        # killing (not just dropping the handle) is what
        # prevents an orphaned child holding the PipeWire
        # sink while a replacement is started.
        self._kill_current_session("timeout")
        self.event_bus.publish(AshaRestart())
        if self._reconnect:
            self.event_bus.publish(AshaCritical(reason="timeout"))

    def _on_stats(self, data):
        """Publish one stats event and apply the packet-loss policy (reader
        thread).  True when the loss threshold ended the session and the
        reader must exit."""
        self.event_bus.publish(AshaStats(data=data))
        if self.packet_loss and self.packet_loss.feed(data):
            cur1, cur2 = self.runtime.get_latencies()
            new_lat1, new_lat2 = self.packet_loss.compute_new(cur1, cur2)
            self.event_bus.publish(
                LatencyAdjusted(asha_latency=new_lat1, bt_latency=new_lat2, reason="auto")
            )
        if self.packet_loss and self.packet_loss.should_reconnect_on_loss():
            self.logger.warning("Packet loss reconnect threshold reached, triggering restart")
            self.event_bus.publish(AshaCritical(reason="packet_loss"))
            self.packet_loss.reset()
            return True
        return False

    def _on_process_critical(self):
        """The sink reported a critical condition (reader thread).

        The reader exits after this returns."""
        if self._restarting:
            self.logger.debug("Old reader thread saw critical during active restart(); suppressing")
            return
        # Real-hardware incident (02:18 log): the sink
        # printed one CRIT_PATTERN line ("Timeout was
        # reached" -- a GATT ReadValue timeout against
        # the aid that was not connected YET) and this
        # branch tore the session down with ZERO log
        # output.  State what happened, kill the child
        # (it is usually still alive here -- dropping
        # the handle orphaned it), then tear down and
        # re-open the dispatch gate.
        self.logger.debug(
            "[SINK-LIFECYCLE] ASHA_CRITICAL process reported a "
            "critical condition (kill + teardown follow)")
        self._kill_current_session("critical")
        if self._critical_restart:
            self._teardown_all_devices()
        if self._restart_on_critical:
            self.event_bus.publish(AshaRestart())
        if self._reconnect:
            self.event_bus.publish(AshaCritical(reason="process_critical"))

    def _on_process_death(self):
        """The child died unexpectedly (reader thread, after the
        ownership-guarded session teardown in _read_output)."""
        if self._restarting:
            self.logger.debug("Old reader thread noticed process death during active restart(); suppressing")
            return
        if self._suppress_restart_during_partial and self._in_partial_restart:
            self.logger.debug("ASHA process died during partial restart, not scheduling extra restart")
            return
        self.logger.warning("ASHA process died unexpectedly - scheduling restart")
        # Publish events outside asha_lock to avoid deadlock with event handlers
        self.event_bus.publish(AshaDied())
        if self._restart_on_critical:
            self.event_bus.publish(AshaRestart())
        if self._reconnect:
            self.event_bus.publish(AshaCritical(reason="process_died"))

    def _teardown_all_devices(self):
        torn = list(self.device_manager.list_connected())
        for mac, _name, _dtype in torn:
            try:
                self.backend.disconnect(mac)
            except OSError as e:
                self.logger.debug("Disconnect failed for %s: %s", mac, e)
            except Exception as e:
                self.logger.warning("Unexpected error disconnecting %s: %s", mac, e)
        self.device_manager.clear_all()
        if torn:
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_TEARDOWN_DEVICES count=%d macs=%s",
                len(torn), [m for m, _, _ in torn])
        # Recovery lever ("restart when needed"): the scanner's processed
        # set holds every successfully-dispatched mac effectively forever
        # (APP.PROCESSED_TTL=0, success never releases).  Without this
        # release the torn-down devices are rejected from every future
        # rediscovery ("deduplicated: already in scanner processed set"),
        # so they can never reconnect, post-connect can never run, and
        # ASHA can never be started again -- the silent dead end from the
        # 02:18 real-hardware log.  Releasing re-opens the dispatch gate;
        # the scanner's own is_connected/tracer gates still prevent
        # double-dispatch of a device that is genuinely still connected.
        scanner = self._scanner
        if scanner is not None:
            for mac, _name, _dtype in torn:
                try:
                    scanner.release_processed(mac)
                except Exception as e:
                    self.logger.debug(
                        "Processed-set release failed for %s: %s", mac, e)

    def restart(self):
        if self._process_exit_pending:
            # Process-terminal shutdown has begun (begin_shutdown): a restart
            # request must never launch a replacement now.  This guard closes
            # the publish/dispatch race for every AshaRestart source (death,
            # timeout, critical and the sink-restart feature alike).
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_RESTART_SUPPRESSED shutdown has begun; "
                "not restarting")
            return
        # Authoritative restart decision point: the stream-control engine's
        # outstanding work (pending deferred Stop, queued dispatches, retry
        # loops, the fallback authorization of in-flight writes) is
        # invalidated for EVERY restart source (sink-restart feature, death,
        # timeout, critical) BEFORE any teardown begins.  A write already
        # submitted cannot be recalled, but from here it can neither fall
        # back to another transport, retry, nor publish its result into the
        # replacement lifecycle.  The replacement reader session
        # re-baselines through on_reader_session_started() as before.
        self._stream_control_restart_scheduled()
        # Whichever restart runs consumes a pending sink-restart request:
        # the coalescing token must not outlive the lifecycle operation it
        # asked for.
        self._sink_restart_pending = False
        self._restarting = True
        if not self._lifecycle_lock.acquire(timeout=self._lifecycle_join_timeout):
            self.logger.error("Could not acquire ASHA lifecycle lock for restart")
            self._restarting = False
            return
        try:
            old_thread = self._reader_thread
            # Observability for the dispatch topology: the event bus invokes
            # subscribers on the publisher's thread, so a restart triggered
            # from the reader thread runs HERE (reader_thread_dispatch=True)
            # and the superseded-reader guard in _read_output owns the old
            # session's quiet exit afterwards.
            self.logger.debug(
                "[SINK-LIFECYCLE] ASHA_RESTART_BEGIN reader_thread_dispatch=%s",
                old_thread is threading.current_thread())

            # Signal the old reader to stop BEFORE terminating the process.
            # This prevents the old reader from taking the process-death code
            # path and publishing AshaDied/AshaRestart after we clear
            # self._restarting.
            self._reader_stop.set()
            if self._wake_w is not None:
                try:
                    os.write(self._wake_w, b"\x00")
                except (OSError, ValueError, BrokenPipeError):
                    pass

            with self.runtime.asha_lock:
                handle = self.runtime.asha_handle
                if handle:
                    pid, proc, master_fd, is_pty = handle
                    self.logger.debug(
                        "[SINK-LIFECYCLE] ASHA_RESTART_TERMINATING old_pid=%s "
                        "(terminate + reap before any replacement starts)", pid)
                    self._asha_proc.terminate(pid, proc, master_fd, is_pty, self._wake_w)
                    self.logger.debug(
                        "[SINK-LIFECYCLE] ASHA_RESTART_REAPED old_pid=%s", pid)
                    self.runtime.asha_handle = None
                    self.runtime.asha_started = False
                else:
                    self.logger.debug(
                        "[SINK-LIFECYCLE] ASHA_RESTART_NO_SESSION "
                        "(no running sink session to terminate)")

            if old_thread and old_thread is not threading.current_thread():
                old_thread.join(timeout=self._lifecycle_join_timeout)
                if old_thread.is_alive():
                    self.logger.warning("Old ASHA reader thread did not exit within timeout; proceeding anyway")
            elif old_thread and old_thread is threading.current_thread():
                pass

            # Always clear the old thread reference so start() can create a
            # new reader.  The old thread will set it to None again in its
            # finally block, but doing it here ensures start() sees None.
            self._reader_thread = None

            # Only clear _reader_stop if we are NOT the reader thread.
            # If we are the reader thread, _reader_stop stays set so the
            # current thread exits its loop naturally.
            if old_thread is not threading.current_thread():
                self._reader_stop.clear()

            with self.runtime.asha_lock:
                if self.device_manager.primary_count() > 0 and self._mode_override != "secondary_only":
                    result = self._asha_proc.start()
                    if result:
                        pid, proc, fd, is_pty = result
                        self.runtime.asha_handle = (pid, proc, fd, is_pty)
                        self.runtime.asha_started = True
                        if self.packet_loss and self.packet_loss.should_reset_on_reconnect():
                            self.packet_loss.reset()
        finally:
            self._lifecycle_lock.release()
            self._restarting = False

        if self.runtime.asha_started:
            self.start()
