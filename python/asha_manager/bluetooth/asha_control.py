"""Event-driven ASHA AudioControlPoint Start/Stop control, driven by the
observed asha_pipewire_sink PipeWire stream state.

Integration contract (nothing here duplicates an existing mechanism):
  * The state signal is the sink's own stdout state transition, already parsed
    by AshaStreamParser into `state_change` events with new_state STREAMING /
    PAUSED.  AshaMonitor's reader thread forwards those events to
    on_stream_state(); this engine never polls PipeWire and never blocks the
    reader thread (the reader-side path is a locked dict update plus a
    Condition notify; every GATT write happens on the engine worker thread).
  * The writes reuse the single canonical GATT transport,
    backend.write_characteristic(mac, uuid, value, timeout), which is the
    Write-with-response path the ASHA AudioControlPoint requires.  No second
    GATT implementation is introduced.
  * Retry behaviour is executed by bluetooth/retry_policy.py against the frozen
    RETRY.START_* / RETRY.STOP_* policies; the volume trigger keeps its own
    RETRY.VOLUME_* policy and the two never share counters or loops.

State model (kept distinct on purpose; see AshaStreamControlState):
  observed    the sink's last reported PipeWire stream state; None until the
              first transition is seen (unknown is not PAUSED).
  requested   the latest valid desired command ('start'/'stop'); repeated
              identical notifications are coalesced, so the same state never
              issues a duplicate command.  The claim is RELEASED (back to
              none) whenever the observed state moves on without a new
              command being issued -- a resume with Start dispatch disabled,
              or a deferred Stop discarded by a short pause -- so every new
              pause interval is decided on its own merits instead of being
              coalesced against a command that no longer stands.  The flag's
              re-arm lifecycle is configurable (ASHA_CONTROL.STOP_FLAG_REARM):
              'per-pause-episode' (the default) re-arms it every time a pause
              enters the minimum-pause window, scoped per connection session;
              'once-per-session' arms it at most once per connection session
              (the legacy rollback mode).
  outcome     the per-device GATT write result of the latest dispatch.
  confirmed   always absent: this application does not subscribe to ASHA
              AudioStatus notifications, so no code path here claims a
              hearing aid's real stream state is confirmed.

Staleness: every transition bumps a generation counter.  The worker drains its
queue to the newest generation and re-checks staleness before every attempt and
before scheduling any retry, so a delayed Start never executes after a newer
paused event (and vice versa), and shutdown or device removal invalidates all
pending work.  An in-flight WriteValue cannot be recalled; reconciliation is
therefore convergence-based -- the newest desired state is dispatched after the
obsolete write completes, without deduplicating against a remote state nobody
can observe.

Reattempt invalidation on a new ASHA: when a new ASHA device connection
arrives (on_device_connected), every additional attempt still scheduled by an
in-flight command's retry loop was decided for the PREVIOUS connection set and
is invalidated -- each such loop ends 'cancelled' with no further write.  The
invalidation never touches the desired action, the observed state, a pending
deferred Stop or the stop-flag lifecycle (each has its own pinned or
configurable lifecycle); the next real stream transition re-decides with the
full new connection set.  First attempts are not reattempts: an attempt that
already left, and the initial attempt of a loop that has not finished, are
not recalled.
"""
import threading
import time

from ..config.settings import (
    AshaControlSettings,
    OperationRetryPolicy,
    RetryPolicySettings,
    ThreadSettings,
)
from ..core.events import AshaStreamControlState
from .gatt_outcome import GattOutcome as Outcome, report, request_id
from .retry_policy import (
    FINAL_CANCELLED,
    FINAL_CONFIRMED,
    FINAL_FAILED,
    FINAL_UNCERTAIN,
    AttemptResult,
    execute_with_retries,
)

# Internal state tokens produced and consumed by this engine (and its tests).
STREAMING = 'STREAMING'
PAUSED = 'PAUSED'
ACTION_START = 'start'
ACTION_STOP = 'stop'
# Internal token for the coordinated stream-recovery operation
# (request_stream_recovery): hold -> stop -> start -> release-on-confirmed.
# Never a payload action; _dispatch_recovery maps it onto the two real
# AudioControlPoint commands.
ACTION_RECOVERY = 'recovery'

# ASHA_CONTROL.STOP_FLAG_REARM values: the lifecycle of the stop flag (the
# outstanding 'stop' desire plus its deferred minimum-pause window arm).
# 'per-pause-episode' (the registered default) is the implicit case -- every
# comparison here tests only the explicit 'once-per-session' rollback mode --
# so no module constant is kept for it (2026-10 audit: the previous
# STOP_FLAG_REARM_PER_EPISODE constant had zero references).
STOP_FLAG_REARM_ONCE_PER_SESSION = 'once-per-session'


class AshaStreamControlEngine:
    """Serializes PipeWire-driven Start/Stop commands for all connected devices.

    One worker thread owns every AudioControlPoint write for this feature, so
    Start and Stop can never race into overlapping GATT operations, and the
    reader thread that reports stream transitions is never blocked by BLE work.
    """

    def __init__(self, settings: AshaControlSettings, retry_settings: RetryPolicySettings,
                 backend, device_manager, event_bus, logger, thread_settings=None,
                 forwarding_gate=None):
        if not isinstance(settings, AshaControlSettings):
            raise ValueError('AshaStreamControlEngine requires an AshaControlSettings snapshot')
        if not isinstance(retry_settings, RetryPolicySettings):
            raise ValueError('AshaStreamControlEngine requires a RetryPolicySettings snapshot')
        self.settings = settings
        self.retries = retry_settings
        self.backend = backend
        self.device_manager = device_manager
        self.event_bus = event_bus
        self.logger = logger
        # Optional ForwardingGateCoordinator (process/forwarding_gate.py):
        # the acknowledged bridge to the asha_pipewire_sink control socket.
        # None (the default, minimal wiring and FORWARDING_HOLD.ENABLED=false)
        # keeps the gate entirely out of every dispatch path.
        self._gate = forwarding_gate
        # Restart mode ('native' | 'gatt') resolved when the gate was last held
        # for a stop; the Start that releases it must use the same mode.  Only
        # the worker thread reads or writes it.
        self._gate_restart_mode = None
        # Automatic-recovery episode bookkeeping (FORWARDING_HOLD.AUTO_RECOVER):
        # attempts made in the current episode and the pending delayed trigger.
        # Both guarded by self._wakeup's lock.
        self._auto_attempts = 0
        self._auto_timer = None
        # Cached APP.USE_DAEMON_THREADS policy (the static worker-policy test
        # executes the Thread creation expression against this attribute).
        self._thread_settings = ThreadSettings.capture(thread_settings)
        # ASHA_CONTROL.WORKER_JOIN_TIMEOUT: the shutdown() join bound for this
        # engine's worker (the same lifecycle knob class as every other component
        # join timeout in the project). An explicit shutdown(join_timeout=...)
        # argument still takes precedence; None (the manager's call) uses this.
        self._worker_join_timeout = settings.worker_join_timeout
        # ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS: a Stop command is dispatched
        # only after the pause has held this long; a PAUSED -> STREAMING
        # duration shorter than the minimum never sends Stop (rapid
        # PAUSED/STREAMING flapping must not churn the aid's control point
        # or land a Stop on a freshly resumed stream).  0.0 dispatches
        # immediately (the historical behavior).
        self._stop_min_pause = settings.stop_min_pause_seconds
        # Deferred Stop decision: (generation, deadline monotonic) while a
        # pause is inside its minimum-hold window.  The worker fires it at
        # the deadline if the pause still holds; a resume, a newer decision,
        # a session boundary or shutdown discards it without a write.
        self._deferred_stop = None
        self._pause_started_at = None
        # ASHA_CONTROL.STOP_FLAG_REARM: the stop flag's lifecycle.  The flag
        # is the stop desire plus its window arm; its scope is always per
        # connection session (reset at every reader-session boundary and at
        # shutdown).  'per-pause-episode' (the default) re-arms it every time
        # a pause enters the minimum-pause window -- each qualifying pause is
        # decided on its own merits.  'once-per-session' arms it at most once
        # per connection session (legacy rollback semantics: after the first
        # window entry, fired or discarded, later pauses of the same session
        # no longer re-arm).  Repeated PAUSED reports of the same pause never
        # re-arm it in either mode, and STOP_MIN_PAUSE_SECONDS == 0.0 never
        # arms or consults it (no window, immediate dispatch).
        self._stop_flag_rearm = settings.stop_flag_rearm
        self._stop_flag_used = False

        self._lock = threading.RLock()
        self._wakeup = threading.Condition(self._lock)
        # (generation, action, macs or None); the newest entry wins after a drain.
        self._queue = []
        self._generation = 0
        self._observed = None
        self._desired = None
        # Stream-recovery operation (request_stream_recovery): the generation
        # of the recovery that is queued or dispatching, else None.  The
        # worker and the reader-thread hooks use it to keep the observed-
        # transition path and the explicit recovery path from duplicating
        # each other's Start commands (see on_stream_state and the drain in
        # _run_worker).
        self._recovery_inflight = None
        # The (action, macs) the worker is currently dispatching, for the
        # explicit-request dedup in request_start/request_stream_recovery.
        self._dispatching = None
        # Session baseline: a fresh reader session's startup reports are
        # stream-creation artifacts, not user-facing transitions, and never
        # issue a command.  Stop side: the initial PAUSED report (unknown ->
        # CONNECTING -> PAUSED, before any streaming was observed) is the
        # sink's baseline advertisement -- there is no stream to stop yet,
        # and in the field such a Stop raced the stream creation (its write
        # completed only after the first STREAMING had already begun).
        # Start side: the FIRST reported STREAMING (the startup resume,
        # typically right after that initial PAUSED) never issues a Start.
        # The same session scoping as the GATT one-shot trigger's armed flag
        # and the sink-restart feature's startup-resume grace; reset with the
        # rest of the baseline at every reader-session start/stop.
        self._first_streaming_seen = False
        # A STREAMING -> PAUSED restart (ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED)
        # was requested for the current pause episode; repeated PAUSED reports
        # of that pause coalesce instead of falling through to a plain Stop.
        self._pause_restart_claimed = False
        self._dispatch_running = False
        self._shutdown = False
        # Cancellation for retry loops, keyed (mac, action): a newer desired
        # state or a device removal sets the event, ending that device's
        # additional attempts without touching any other device's loop.
        self._attempt_cancels = {}
        # Reattempt epoch: bumped by every new-ASHA invalidation
        # (on_device_connected).  Each retry loop captures the epoch when it
        # registers and its cancellation predicate ends the loop once the
        # epoch has moved on.  This is the airtight end for policies with
        # delay_s == 0, where a set cancel event alone would not stop the
        # next additional attempt (the event is only consulted during the
        # inter-attempt wait).
        self._reattempt_epoch = 0
        self._worker = None

    # ------------------------------------------------------------------
    # Lifecycle
    # ------------------------------------------------------------------
    def start(self):
        """Start the single worker thread (idempotent)."""
        with self._lock:
            if self._worker is not None and self._worker.is_alive():
                return
            self._shutdown = False
            self._worker = threading.Thread(
                target=self._run_worker,
                daemon=self._thread_settings.use_daemon_threads,
                name='asha-stream-ctl')
            self._worker.start()
        self.logger.info(
            '[ASHA-CONTROL] recovery triggers: restart-after-stop=%s, '
            'restart-on-streaming-to-paused=%s',
            self.settings.restart_after_stop,
            self.settings.restart_on_streaming_to_paused)

    def begin_shutdown(self):
        """Reject all new work; in-flight attempts observe this on their next
        cancellation check.  Idempotent; never clears."""
        with self._wakeup:
            self._shutdown = True
            self._queue.clear()
            self._deferred_stop = None
            self._pause_started_at = None
            self._stop_flag_used = False
            self._pause_restart_claimed = False
            self._recovery_inflight = None
            self._cancel_auto_timer_locked()
            for event in self._attempt_cancels.values():
                event.set()
            self._wakeup.notify_all()
        self.logger.debug('[ASHA-CONTROL] shutdown: pending work discarded')
        # The forwarding gate follows the engine: once this engine rejects
        # new work, no further hold/release will be issued through it.  The
        # coordinator stays owned by shutdown() (release + join there).
        gate = self._gate
        if gate is not None:
            try:
                gate.begin_shutdown()
            except Exception:
                self.logger.warning(
                    '[ASHA-CONTROL] forwarding-gate begin_shutdown forward '
                    'failed', exc_info=True)

    def shutdown(self, join_timeout: float | None = None):
        """Begin shutdown and stop the worker; idempotent.

        Without an explicit join_timeout the frozen
        ASHA_CONTROL.WORKER_JOIN_TIMEOUT snapshot decides (registered
        default 5.0); expiry only logs, like every other component join.
        After the worker is joined, the forwarding-gate coordinator (when
        wired) performs its bounded best-effort shutdown release and loop
        join -- after the worker join so a recovery dispatch can still finish
        its own release first.
        """
        self.begin_shutdown()
        if join_timeout is None:
            join_timeout = self._worker_join_timeout
        worker = self._worker
        if worker is not None and worker is not threading.current_thread():
            worker.join(timeout=join_timeout)
            if worker.is_alive():
                self.logger.warning(
                    '[ASHA-CONTROL] worker did not exit within %.1fs', join_timeout)
        gate = self._gate
        if gate is not None:
            try:
                gate.shutdown()
            except Exception:
                self.logger.warning(
                    '[ASHA-CONTROL] forwarding-gate shutdown failed', exc_info=True)

    # ------------------------------------------------------------------
    # Explicit requests (any thread): Start dispatch and stream recovery
    # without waiting for a PipeWire playback-state transition
    # ------------------------------------------------------------------
    def request_start(self, macs=None, source='manual'):
        """Dispatch the ASHA Start command WITHOUT an observed stream
        transition.

        This is the direct replacement for the manual
        STREAMING -> PAUSED -> STREAMING round trip: when the hearing aids'
        ASHA streams need to be (re)started while the sink remains STREAMING
        (the player never paused, so no transition will ever be reported),
        the caller asks the engine explicitly and the SAME worker, payload,
        retry and staleness machinery runs as for an observed transition.
        No fake PAUSED/STREAMING notification is generated anywhere.

        Returns True when the request was accepted (queued for the worker);
        False when it was rejected because the engine is shut down, disabled,
        start dispatch is disabled, or an overlapping Start dispatch is
        already queued or running for the requested device set (idempotent
        dedup: the stream is already starting as far as this engine knows --
        confirmed hearing-aid state is not observable, see the module
        docstring).

        ``macs`` (optional) restricts the dispatch to specific devices, the
        same semantics as the reconnect retrigger; None means all currently
        connected devices at dispatch time.
        """
        return self._submit_explicit(ACTION_START, macs, source)

    def request_stream_recovery(self, source='manual'):
        """Run the coordinated ASHA stream recovery: hold forwarding, stop,
        start, release on confirmed readiness.

        One worker operation, serialized through the same generation queue as
        every other dispatch:
          1. hold the asha_pipewire_sink forwarding gate (acknowledged) --
             audio stops reaching the aids while the stream is closed;
          2. write the ASHA Stop command per connected device (the existing
             RETRY.STOP_* policy);
          3. write the ASHA Start command per connected device (the existing
             RETRY.START_* policy) -- the real startup sequence, without any
             synthetic PipeWire state change;
          4. when every targeted device's Start write was acknowledged
             (write-with-response accepted, the strongest readiness signal
             this application has -- no AudioStatus subscription exists),
             release the gate.  Any other outcome keeps the gate held.

        Returns True when accepted (one recovery queued or already owning the
        current generation), False when rejected: engine shut down, disabled,
        Stop or Start dispatch disabled (a recovery without its stop or its
        start half is meaningless), or a recovery already queued/running.
        Idempotent under repetition and under concurrent callers.
        """
        return self._submit_explicit(ACTION_RECOVERY, None, source)

    def _submit_explicit(self, action, macs, source, supersede=False):
        """Shared accept/dedup/queue path for the explicit request APIs.

        ``supersede`` (recovery only): a recovery already queued or running
        belongs to an earlier event, so it is replaced instead of absorbing
        this request.  The worker is single-threaded and the older recovery
        stops at its next staleness check without releasing the gate."""
        if macs is not None:
            macs = [m.lower() for m in macs]
        with self._wakeup:
            if self._shutdown:
                self.logger.info(
                    '[ASHA-CONTROL] %s from %s rejected: engine is shut down',
                    action, source)
                return False
            if not self.settings.enabled:
                self.logger.info(
                    '[ASHA-CONTROL] %s from %s rejected: ASHA_CONTROL.ENABLED '
                    'is false', action, source)
                return False
            if action == ACTION_START and not self.settings.start_dispatch_enabled:
                self.logger.info(
                    '[ASHA-CONTROL] %s from %s rejected: start dispatch disabled',
                    action, source)
                return False
            if action == ACTION_STOP and not self.settings.stop_dispatch_enabled:
                self.logger.info(
                    '[ASHA-CONTROL] %s from %s rejected: stop dispatch disabled',
                    action, source)
                return False
            if action == ACTION_RECOVERY and not (
                    self.settings.start_dispatch_enabled
                    and self.settings.stop_dispatch_enabled):
                self.logger.info(
                    '[ASHA-CONTROL] recovery from %s rejected: it needs both '
                    'start and stop dispatch enabled', source)
                return False
            if action == ACTION_RECOVERY:
                if self._recovery_inflight is not None and supersede:
                    self.logger.info(
                        '[ASHA-CONTROL] recovery from %s supersedes the one '
                        'queued or running (generation %d)',
                        source, self._recovery_inflight)
                    for event in self._attempt_cancels.values():
                        event.set()
                    self._attempt_cancels.clear()
                elif self._recovery_inflight is not None:
                    self.logger.info(
                        '[ASHA-CONTROL] recovery from %s deduplicated: one is '
                        'already queued or running (generation %d)',
                        source, self._recovery_inflight)
                    return True
            else:
                if self._explicit_start_overlaps_locked(action, macs):
                    self.logger.info(
                        '[ASHA-CONTROL] %s from %s deduplicated: an overlapping '
                        'dispatch is already queued or running', action, source)
                    return True
            self._generation += 1
            generation = self._generation
            if action == ACTION_RECOVERY:
                self._recovery_inflight = generation
            else:
                self._desired = action
                for event in self._attempt_cancels.values():
                    event.set()
                self._attempt_cancels.clear()
            self._queue.append((generation, action, macs))
            self._wakeup.notify_all()
        self.logger.info(
            '[ASHA-CONTROL] explicit %s accepted from %s (generation %d)',
            action, source, generation)
        self._publish_state(
            requested=(action if action != ACTION_RECOVERY else 'stop'),
            outcome='',
            message='explicit %s requested by %s' % (action, source))
        return True

    def _explicit_start_overlaps_locked(self, action, macs):
        """True when a queued or running dispatch already covers the requested
        device set (caller holds self._wakeup)."""
        def _covers(job_macs):
            if job_macs is None or macs is None:
                return True
            return bool(set(macs) & set(job_macs))
        for _gen, queued_action, queued_macs in self._queue:
            if queued_action == action and _covers(queued_macs):
                return True
        running = self._dispatching
        if running is not None and running[0] == action and _covers(running[1]):
            return True
        return False

    def recovery_in_flight(self):
        """Generation of the queued/running stream recovery, else None."""
        with self._wakeup:
            return self._recovery_inflight

    # ------------------------------------------------------------------
    # Reader-thread entry points (cheap: no I/O, no sleeps, no BLE work)
    # ------------------------------------------------------------------
    def on_stream_state(self, new_state, source='sink'):
        """One observed sink stream transition (AshaMonitor reader thread)."""
        if new_state not in (STREAMING, PAUSED):
            self.logger.debug(
                '[ASHA-CONTROL] ignored unknown stream state %r from %s', new_state, source)
            return
        action = ACTION_START if new_state == STREAMING else ACTION_STOP
        with self._wakeup:
            previous = self._observed
            self._observed = new_state
            if new_state == STREAMING:
                self._pause_restart_claimed = False
            # A real playback transition ends any automatic-recovery episode:
            # it re-decides everything (the newer generation also makes a
            # pending delayed trigger drop itself when it fires).
            self._auto_attempts = 0
            self._cancel_auto_timer_locked()
            if (new_state == STREAMING
                    and self._deferred_stop is not None):
                # The pause ended before ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS
                # elapsed: the PAUSED -> STREAMING duration was shorter than
                # the configured minimum, so the deferred Stop is discarded
                # and never sent.
                duration = time.monotonic() - self._pause_started_at
                self._deferred_stop = None
                self._pause_started_at = None
                # Release the desired-action claim the deferred decision made
                # at arm time: this Stop never left the engine, so no
                # outstanding 'stop' desire may remain.  Field incident
                # (2026-10-16 01:21 hardware log): keeping the claim made
                # every later PAUSED of the session coalesce as a duplicate
                # of a stop that was never sent -- pause tracking ran exactly
                # once and a real minimum-holding pause never dispatched.
                self._desired = None
                self._publish_state(
                    requested='', outcome='',
                    message='short pause (%.1fs < ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'
                            ' %.1fs): stop not sent' % (duration, self._stop_min_pause))
                self.logger.info(
                    '[ASHA-CONTROL] pause lasted %.1fs (< ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'
                    ' %.1fs); stop not sent', duration, self._stop_min_pause)
            if self._shutdown:
                self.logger.debug(
                    '[ASHA-CONTROL] observed %s during shutdown; no command', new_state)
                return
            if not self.settings.enabled:
                self._publish_state(requested='', outcome='', message='automatic control disabled')
                self.logger.debug(
                    '[ASHA-CONTROL] observed %s; automatic control disabled, no command', new_state)
                return
            if (new_state == STREAMING
                    and self._recovery_inflight is not None
                    and self._recovery_inflight == self._generation):
                # A stream-recovery operation owns the Start dispatch for the
                # current generation: it is already driving the explicit
                # Start path for exactly this situation, so an observed
                # STREAMING report (the sink staying or re-entering STREAMING
                # while the player keeps playing) must not queue a duplicate
                # Start on top of it.  The report still updates the observed
                # state; a real PAUSED report is never suppressed (a genuine
                # pause supersedes the recovery through the normal path).
                self.logger.info(
                    '[ASHA-CONTROL] observed %s during stream recovery '
                    '(generation %d); the recovery owns the start dispatch',
                    new_state, self._recovery_inflight)
                self._publish_state(
                    requested='start', outcome='',
                    message='observed STREAMING during recovery; start owned by recovery')
                return
            if (new_state == STREAMING
                    and not self._first_streaming_seen):
                # Session baseline: the first reported STREAMING of a fresh
                # reader session is the sink's startup resume (the aid just
                # (re)attached to a newly created stream), exactly the
                # transition class the GATT one-shot arms on and the
                # sink-restart feature gives a free pass.  It must not
                # issue a Start command; later STREAMING transitions after
                # a real pause dispatch normally.
                self._first_streaming_seen = True
                self._publish_state(requested='', outcome='',
                                    message='startup baseline: no start command')
                self.logger.debug(
                    '[ASHA-CONTROL] new=STREAMING skipped: first STREAMING of '
                    'this reader session (startup baseline, no command)')
                return
            if (new_state == PAUSED
                    and not self._first_streaming_seen):
                # Session baseline, Stop side: a PAUSED report that arrives
                # before this reader session's first STREAMING is the sink's
                # startup advertisement (unknown -> CONNECTING -> PAUSED),
                # not a user-facing pause -- no stream exists to stop yet.
                # Dispatching Stop here raced the stream creation in the
                # field: the write completed only after the first STREAMING
                # had already begun.  Mirrors the GATT one-shot trigger's
                # "waiting for STREAMING" ignore.
                self._publish_state(requested='', outcome='',
                                    message='startup baseline: no stop command')
                self.logger.debug(
                    '[ASHA-CONTROL] new=PAUSED skipped: no STREAMING observed '
                    'yet in this reader session (startup baseline, no command)')
                return
            if new_state == PAUSED and previous == PAUSED and self._pause_restart_claimed:
                self.logger.debug(
                    '[ASHA-CONTROL] observed PAUSED (was PAUSED); restart already '
                    'requested for this pause, ignored')
                return
            if new_state == PAUSED and self.settings.restart_on_streaming_to_paused:
                if previous != STREAMING:
                    self.logger.debug(
                        '[ASHA-CONTROL] observed PAUSED (was %s); not a STREAMING -> '
                        'PAUSED transition, no restart', previous or 'unknown')
                elif self._submit_explicit(
                        ACTION_RECOVERY, None, 'streaming-to-paused', supersede=True):
                    self._pause_restart_claimed = True
                    self.logger.info(
                        '[ASHA-CONTROL] observed PAUSED (was STREAMING); stream '
                        'recovery requested (ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED)')
                    return
            if new_state == STREAMING and not self.settings.start_dispatch_enabled:
                # The stream (re)entered STREAMING but no Start command will
                # be issued: release any outstanding Stop desire.  The pause
                # that desire belonged to has ended, and keeping the claim
                # would make the NEXT real pause of this reader session
                # coalesce as a duplicate of the already dispatched (or
                # discarded) Stop -- at most one Stop per session.  With
                # Start dispatch enabled the Start dispatch below performs
                # the same release by overwriting the desire.
                self._desired = None
                self._publish_state(requested='', outcome='',
                                    message='start dispatch disabled')
                self.logger.debug(
                    '[ASHA-CONTROL] observed %s; start dispatch disabled, no command',
                    new_state)
                return
            if new_state == PAUSED and not self.settings.stop_dispatch_enabled:
                self._publish_state(requested='', outcome='',
                                    message='stop dispatch disabled')
                self.logger.debug(
                    '[ASHA-CONTROL] observed %s; stop dispatch disabled, no command',
                    new_state)
                return
            if self._desired == action:
                # Same-state notification (or a rapid flip-flop back onto the
                # already-desired action): never a duplicate command.
                self.logger.debug(
                    '[ASHA-CONTROL] observed %s; %s already desired, no duplicate command',
                    new_state, action)
                return
            deferred = (action == ACTION_STOP
                        and self._stop_min_pause > 0.0)
            if (deferred
                    and self._stop_flag_rearm == STOP_FLAG_REARM_ONCE_PER_SESSION
                    and self._stop_flag_used):
                # ASHA_CONTROL.STOP_FLAG_REARM=once-per-session: this
                # connection session's flag was already consumed by an
                # earlier window entry (fired or discarded); this later
                # pause does not re-arm it.  No state changes here: the
                # currently desired action stands until the state moves on.
                self._publish_state(
                    requested='', outcome='',
                    message='stop flag already used this connection session '
                            '(ASHA_CONTROL.STOP_FLAG_REARM=once-per-session): '
                            'not re-arming')
                self.logger.info(
                    '[ASHA-CONTROL] observed %s (was %s); stop flag already used '
                    'this connection session (ASHA_CONTROL.STOP_FLAG_REARM='
                    'once-per-session); not re-arming',
                    new_state, previous or 'unknown')
                return
            self._desired = action
            self._generation += 1
            generation = self._generation
            if deferred:
                # ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS: the pause must hold
                # this long before the Stop command is written.  A pause
                # whose PAUSED -> STREAMING duration ends up shorter than
                # the minimum never sends Stop.  Repeated PAUSED reports
                # return at the duplicate check above and never re-arm the
                # deadline; the worker fires it when it elapses.  This
                # window entry consumes the stop flag for
                # ASHA_CONTROL.STOP_FLAG_REARM bookkeeping: in the default
                # 'per-pause-episode' mode the next pause episode re-arms
                # it (after a release point set the desire free), in
                # 'once-per-session' mode it stays consumed for this
                # connection session.
                self._stop_flag_used = True
                now = time.monotonic()
                self._pause_started_at = now
                self._deferred_stop = (generation, now + self._stop_min_pause)
                # The newest desired state (stop) still obsoletes every
                # in-flight retry loop even though the write itself waits.
                for event in self._attempt_cancels.values():
                    event.set()
                self._attempt_cancels.clear()
            else:
                self._queue.append((generation, action, None))
                # Obsolete every in-flight retry loop: the newest desired
                # state wins.
                for event in self._attempt_cancels.values():
                    event.set()
                self._attempt_cancels.clear()
            self._wakeup.notify_all()
        if deferred:
            self.logger.info(
                '[ASHA-CONTROL] observed %s (was %s); stop deferred %.1fs '
                '(ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS, generation %d)',
                new_state, previous or 'unknown', self._stop_min_pause, generation)
            self._publish_state(
                requested=ACTION_STOP, outcome='',
                message='stop deferred %.1fs (ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS)'
                        % (self._stop_min_pause,))
        else:
            self.logger.info(
                '[ASHA-CONTROL] observed %s (was %s); dispatching %s (generation %d)',
                new_state, previous or 'unknown', action, generation)

    def on_reader_session_started(self):
        """A new sink reader session began: the stream object was (re)created.

        Baseline resynchronisation policy: the new stream's state is UNKNOWN
        until its first reported transition; nothing is issued on a guess, so
        subscription setup or an unavailable stream is never misread as a
        confirmed pause.  A stream that was already streaming reports its
        first transition as the baseline: the first PAUSED (before any
        STREAMING) and the first STREAMING itself are both swallowed, and
        commands begin with the first pause that follows an observed
        STREAMING.
        """
        with self._wakeup:
            self._observed = None
            self._desired = None
            self._first_streaming_seen = False
            self._pause_restart_claimed = False
            self._deferred_stop = None
            self._pause_started_at = None
            self._stop_flag_used = False
            self._generation += 1
            # A recovery queued for the previous session dies here with its
            # claim; a dispatching one observes the generation bump on its
            # next staleness check and its finally block sees a cleared claim.
            self._recovery_inflight = None
            self._queue.clear()
            for event in self._attempt_cancels.values():
                event.set()
            self._attempt_cancels.clear()
            self._wakeup.notify_all()
        self.logger.info(
            '[ASHA-CONTROL] reader session started; stream state unknown, '
            'baseline reset (no command until the first observed transition)')

    def on_reader_session_stopped(self):
        """The reader session ended (sink stop, shutdown, death): drop the
        baseline and invalidate pending work.  Never misclassified as a pause;
        no Stop command is issued for a destroyed stream."""
        with self._wakeup:
            self._observed = None
            self._desired = None
            self._first_streaming_seen = False
            self._pause_restart_claimed = False
            self._deferred_stop = None
            self._pause_started_at = None
            self._stop_flag_used = False
            self._generation += 1
            # Same claim release as the session start: a queued recovery dies
            # with the reader session that requested it.
            self._recovery_inflight = None
            self._queue.clear()
            for event in self._attempt_cancels.values():
                event.set()
            self._attempt_cancels.clear()
            self._wakeup.notify_all()
        self.logger.info(
            '[ASHA-CONTROL] reader session stopped; pending stream control discarded')

    def on_sink_restart_scheduled(self):
        """A sink restart was decided by the lifecycle owner (AshaMonitor).

        Every operation authorized by the current generation loses its
        authorization NOW, at the restart decision point -- not only when
        the replacement reader session re-baselines.  Between the restart
        decision and the new session's baseline reset the old generation is
        obsolete, and a deferred Stop, a queued dispatch or a retry loop
        authorized by it must never begin an external write against the
        replacement lifecycle (field incident 2026-10-22 00:50: a deferred
        Stop's bluetoothctl attempt was still in flight across the restart;
        its D-Bus fallback completed after the replacement session had
        already started streaming and stopped the fresh stream).

        Queued jobs, a pending deferred Stop, the recovery claim and every
        retry loop are discarded here.  A write already submitted to a
        backend cannot be recalled; its fallback and retry paths revalidate
        (write_characteristic(authorize=...) at the composite fallback
        boundary, the per-attempt staleness checks and the retry-loop
        cancellation predicate), and its late completion is not published
        for the current session (completion isolation in _dispatch and
        _dispatch_recovery).  The replacement reader session re-baselines
        through on_reader_session_started() exactly as before.
        """
        with self._wakeup:
            if self._shutdown:
                return
            self._generation += 1
            self._observed = None
            self._desired = None
            self._pause_restart_claimed = False
            self._deferred_stop = None
            self._pause_started_at = None
            self._queue.clear()
            self._recovery_inflight = None
            for event in self._attempt_cancels.values():
                event.set()
            self._attempt_cancels.clear()
            self._wakeup.notify_all()
        self.logger.info(
            '[ASHA-CONTROL] sink restart scheduled; outstanding stream control '
            'invalidated (in-flight writes cannot be recalled; no fallback, '
            'retry or deferred dispatch will follow)')

    def on_device_disconnected(self, mac):
        """End this device's retry loops; other devices are unaffected."""
        key_prefix = (mac or '').lower()
        with self._wakeup:
            for key, event in list(self._attempt_cancels.items()):
                if key[0] == key_prefix:
                    event.set()
                    self._attempt_cancels.pop(key, None)
        self.logger.debug('[ASHA-CONTROL] %s disconnected; its attempts cancelled', mac)

    def _invalidate_reattempts_locked(self):
        """Invalidate every outstanding reattempt (caller holds self._wakeup).

        Bumps the reattempt epoch and sets+clears every pending
        attempt-cancel event, so every in-flight retry loop ends 'cancelled'
        before its next ADDITIONAL attempt.  The epoch is what makes this
        airtight for delay_s == 0 policies (the event alone only interrupts
        the inter-attempt wait); the event is what interrupts a loop parked
        in that wait immediately.  Returns how many PENDING loops were ended
        (an already-cancelled loop is not counted)."""
        self._reattempt_epoch += 1
        pending = 0
        for event in self._attempt_cancels.values():
            if not event.is_set():
                event.set()
                pending += 1
        self._attempt_cancels.clear()
        return pending

    def on_device_connected(self, mac):
        """A new ASHA device connection arrived (DeviceConnected subscriber).

        Field direction (2026-10-16): invalidate the outstanding reattempts
        on a new ASHA.  Every additional attempt still scheduled by an
        in-flight command's retry loop was decided for the PREVIOUS
        connection set, so a new connection ends each of those loops
        ('cancelled', no further write).  The invalidation does NOT touch
        the desired action, the observed state, a pending deferred Stop or
        the stop-flag lifecycle: those have their own pinned or configurable
        lifecycles, and the next real stream transition re-decides with the
        full new connection set (convergence).

        First attempts are not reattempts: a write already in flight cannot
        be recalled, and a loop that STARTS after this call captures the new
        epoch and runs its policy normally.

        The optional re-trigger (ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT,
        default false) keeps its exact semantics and runs after the
        invalidation: with desired state 'start' and the stream still
        STREAMING it re-issues Start for this device only; a deliberate Stop
        is never undone.  A disabled or shut-down engine does nothing here
        (no loop of it can be in flight).
        """
        with self._wakeup:
            if self._shutdown or not self.settings.enabled:
                return
            invalidated = self._invalidate_reattempts_locked()
            retrigger = False
            if self.settings.retrigger_after_reconnect:
                if self._desired == ACTION_START and self._observed == STREAMING:
                    self._generation += 1
                    generation = self._generation
                    self._queue.append((generation, ACTION_START, [(mac or '').lower()]))
                    retrigger = True
                    self._wakeup.notify_all()
            else:
                self.logger.debug(
                    '[ASHA-CONTROL] %s connected; retrigger disabled, waiting for the '
                    'next stream transition', mac)
        if invalidated:
            self.logger.info(
                '[ASHA-CONTROL] %s connected; %d outstanding reattempt loop(s) '
                'invalidated (new ASHA; later attempts were decided for the '
                'previous connection set)', mac, invalidated)
        if retrigger:
            self.logger.info(
                '[ASHA-CONTROL] %s reconnected while streaming; re-issuing Start '
                '(RETRIGGER_AFTER_RECONNECT, generation %d)', mac, generation)

    # ------------------------------------------------------------------
    # Worker
    # ------------------------------------------------------------------
    def _run_worker(self):
        while True:
            with self._wakeup:
                while not self._queue and not self._shutdown:
                    # A deferred Stop parks the worker until its deadline:
                    # the pause must hold for ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS
                    # before the command is dispatched.
                    timeout = None
                    if self._deferred_stop is not None:
                        deadline = self._deferred_stop[1]
                        timeout = max(0.0, deadline - time.monotonic())
                    if timeout is None:
                        self._wakeup.wait()
                    else:
                        self._wakeup.wait(timeout)
                    self._fire_due_deferred_stop_locked()
                if self._shutdown:
                    return
                # Latest-wins: drain to the newest job; superseded ones die
                # here without a single write.  A recovery job that died in
                # the drain releases its inflight claim, exactly as a
                # completed or superseded dispatch would.
                job = self._queue[-1]
                dropped = self._queue[:-1]
                self._queue.clear()
                for d_generation, d_action, _d_macs in dropped:
                    if (d_action == ACTION_RECOVERY
                            and d_generation == self._recovery_inflight):
                        self._recovery_inflight = None
                generation, action, macs = job
                if action == ACTION_RECOVERY \
                        and generation != self._recovery_inflight:
                    # This recovery was superseded while queued (the claim
                    # already moved or was cleared); nothing to dispatch.
                    continue
                if generation != self._generation:
                    continue
                self._dispatching = (action, macs)
                self._dispatch_running = True
            try:
                if action == ACTION_RECOVERY:
                    self._dispatch_recovery(generation)
                else:
                    self._dispatch(generation, action, macs)
            except Exception:
                # The worker must survive any backend failure: the next real
                # state transition re-decides.  A failed write never stops
                # stream monitoring and never corrupts the observed state.
                self.logger.error(
                    '[ASHA-CONTROL] dispatch failed for generation %d (%s)',
                    generation, action, exc_info=True)
            finally:
                with self._wakeup:
                    self._dispatching = None
                    if (action == ACTION_RECOVERY
                            and self._recovery_inflight == generation):
                        self._recovery_inflight = None
                    self._dispatch_running = False
                    self._wakeup.notify_all()

    def _fire_due_deferred_stop_locked(self):
        """Dispatch a deferred Stop whose minimum-pause deadline elapsed.

        Caller holds self._wakeup.  The deferred decision is re-validated
        against the live state: a resume, a newer decision, a session
        boundary or shutdown supersede it without a single write.
        """
        if self._deferred_stop is None:
            return
        generation, deadline = self._deferred_stop
        if time.monotonic() < deadline:
            return
        self._deferred_stop = None
        self._pause_started_at = None
        if (self._shutdown
                or self._observed != PAUSED
                or self._desired != ACTION_STOP
                or self._generation != generation
                or not self.settings.stop_dispatch_enabled):
            return
        self._queue.append((generation, ACTION_STOP, None))
        self.logger.debug(
            '[ASHA-CONTROL] pause held the minimum %.1fs; dispatching '
            'deferred stop (generation %d)', self._stop_min_pause, generation)

    def _dispatch(self, generation, action, macs):
        policy = self.retries.policy_for(action)  # 'start'/'stop' -> RETRY.START_*/STOP_*
        devices = self.device_manager.list_connected()
        if macs is not None:
            wanted = set(macs)
            devices = [d for d in devices if d[0].lower() in wanted]
        if not devices:
            self.logger.warning(
                '[ASHA-CONTROL] %s (generation %d): no connected device to command',
                action, generation)
            self._publish_state(requested=action, outcome=FINAL_FAILED,
                                message='no connected device')
            return
        self.logger.info(
            '[ASHA-CONTROL] %s (generation %d) -> %d device(s): %s',
            action, generation, len(devices), [mac for mac, _, _ in devices])
        if action == ACTION_START and self._gate_native_start_applies():
            # The gate is held for a stop and the sink restarts streams through
            # its own lifecycle: that single native Start replaces the GATT
            # Start (never both), and readiness is the sink's acknowledgement.
            self._dispatch_native_start(generation, 'start-confirmed')
            return
        if not self._gate_hold_for_stop(action):
            # The hold failed and FORWARDING_HOLD.ON_HOLD_FAILURE=abort:
            # deliberate refusal to write the Stop command while audio may
            # still be flowing.  Reported, never silently retried here; the
            # next real transition (or an explicit recovery request) re-decides.
            self._publish_state(
                requested=action, outcome=FINAL_FAILED,
                message='forwarding hold not acknowledged; stop not sent '
                        '(FORWARDING_HOLD.ON_HOLD_FAILURE=abort)')
            return
        outcomes = []
        invalidated_any = False
        gate_token = self._gate.hold_token() if (
            action == ACTION_START and self._gate_active() is not None) else None
        for mac, name, _dtype in devices:
            if self._stale(generation, action):
                self.logger.debug(
                    '[ASHA-CONTROL] generation %d superseded before %s (%s)',
                    generation, action, mac)
                return
            if not self.device_manager.is_connected(mac):
                # A disconnected or removed device never receives a stale write.
                self.logger.warning(
                    '[ASHA-CONTROL] %s skipped for %s: device no longer connected',
                    action, mac)
                self._report(Outcome.NOT_ATTEMPTED, generation, action, mac, '',
                             'device no longer connected')
                outcomes.append((mac, Outcome.NOT_ATTEMPTED))
                continue
            outcome, attempts, invalidated = self._command_one(
                generation, action, mac, name, policy)
            outcomes.append((mac, outcome))
            message = '%s after %d attempt(s)' % (outcome, attempts)
            if outcome == FINAL_CONFIRMED:
                # Honest reporting: a completed write is a sent command, not a
                # confirmed hearing-aid stream state (no AudioStatus
                # subscription exists in this application).
                message += '; aid status not confirmed'
            if invalidated:
                invalidated_any = True
                # Completion isolation: the operation was invalidated while
                # its write was in flight (restart, session replacement,
                # shutdown, a newer desired state).  The write's backend fact
                # is already recorded in the GATT-OUTCOME report; the
                # observable stream-control state belongs to the operation
                # that owns the current generation, so this result is logged
                # but never published for the current session.
                self.logger.info(
                    '[ASHA-CONTROL] %s to %s finished %s after %d attempt(s) '
                    'but the operation was invalidated mid-flight; result not '
                    'published for the current generation', action, mac,
                    outcome, attempts)
                continue
            self._publish_state(requested=action, outcome=outcome, mac=mac,
                                message=message)
        if action == ACTION_START:
            self._gate_release_if_ready(
                'start-confirmed', outcomes, token=gate_token,
                guard=lambda: not self._stale(generation, ACTION_START))
            self._auto_recover_after_start(generation, outcomes)
        else:
            self._restart_after_stop(generation, outcomes, invalidated_any)

    def _restart_after_stop(self, generation, outcomes, invalidated):
        """ASHA_CONTROL.RESTART_AFTER_STOP: one coordinated recovery after a
        pause-driven Stop dispatch that every targeted device acknowledged.

        Only this dispatch path calls it, never the recovery's own Stop, so a
        restart cannot re-trigger itself."""
        if not self.settings.restart_after_stop:
            return
        if invalidated or not outcomes or any(
                outcome != FINAL_CONFIRMED for _mac, outcome in outcomes):
            self.logger.info(
                '[ASHA-CONTROL] restart after stop not triggered: stop not '
                'acknowledged on every device (%s)',
                ', '.join('%s=%s' % (mac, outcome) for mac, outcome in outcomes)
                or 'no device attempted')
            return
        with self._wakeup:
            if (self._shutdown or self._generation != generation
                    or self._observed != PAUSED):
                self.logger.info(
                    '[ASHA-CONTROL] restart after stop dropped: the stop was '
                    'superseded (generation %d)', generation)
                return
            self._submit_explicit(ACTION_RECOVERY, None, 'after-stop')

    # ------------------------------------------------------------------
    # Forwarding-gate coordination hooks (FORWARDING_HOLD)
    # ------------------------------------------------------------------
    def _gate_hold_for_stop(self, action) -> bool:
        """Hold forwarding before a Stop dispatch when configured.

        Returns True when the dispatch may proceed: the hold was acknowledged,
        the policy is 'proceed', or no hold is warranted (no gate wired, gate
        disabled, or ENGAGE='recovery' for a plain observed stop).  A recovery
        dispatch holds in _dispatch_recovery before its own stop phase.
        """
        gate = self._gate
        if gate is None or action != ACTION_STOP:
            return True
        settings = getattr(gate, 'settings', None)
        if settings is None or not getattr(settings, 'enabled', False):
            return True
        if getattr(settings, 'engage', 'recovery') != 'all-stops':
            return True
        if gate.held_by_us() is True:
            # Already holding from an earlier operation in this lifecycle
            # (e.g. a superseded recovery): keep the strongest guarantee and
            # do not churn the sink with another request.
            self.logger.info(
                '[FORWARDING-HOLD] stop dispatch: gate already held by us; '
                'proceeding without a new hold request')
            return True
        mode = gate.resolve_restart_mode()
        ok = mode is not None and gate.hold('stop-dispatch')
        if ok:
            self._gate_restart_mode = mode
            self.logger.info(
                '[FORWARDING-HOLD] hold acknowledged before stop dispatch '
                '(restart via %s)', mode)
            return True
        if mode is None:
            self.logger.warning(
                '[FORWARDING-HOLD] FORWARDING_HOLD.RESTART_VIA=%s cannot be '
                'honoured: the sink does not answer STREAM (no stream control '
                'or unreachable)', getattr(settings, 'restart_via', '?'))
        proceed = getattr(settings, 'on_hold_failure', 'abort') == 'proceed'
        self.logger.warning(
            '[FORWARDING-HOLD] hold NOT acknowledged before stop dispatch '
            '(%s policy)', 'proceed' if proceed else 'abort')
        return proceed

    def _gate_release_if_ready(self, reason, outcomes, token=None, guard=None):
        """Release the gate after a GATT Start dispatch when readiness was reached.

        Readiness = every targeted device's Start write completed with
        response (FINAL_CONFIRMED), the strongest signal this application
        has; anything else (failed, uncertain, cancelled, not attempted,
        nothing attempted) keeps the gate held.  The release itself must also
        be acknowledged; a failed release leaves the held knowledge unknown
        and the next acknowledged Start re-decides.
        """
        gate = self._gate
        if gate is None or not outcomes:
            return
        if any(outcome != FINAL_CONFIRMED for _mac, outcome in outcomes):
            self.logger.info(
                '[FORWARDING-HOLD] start dispatch not fully confirmed (%s); '
                'forwarding stays held',
                ', '.join('%s=%s' % (mac, outcome) for mac, outcome in outcomes))
            return
        if gate.held_by_us() is not True:
            # Nothing this coordinator holds; an external hold owner (or no
            # hold at all) is not ours to release.
            return
        result = gate.release_if_current(token, guard, reason)
        if result == 'released':
            self.logger.info(
                '[FORWARDING-HOLD] release acknowledged after confirmed start; '
                'fresh audio resumes')
            with self._wakeup:
                self._auto_attempts = 0
        elif result == 'stale':
            self.logger.info(
                '[FORWARDING-HOLD] release not sent: a newer operation owns '
                'the gate decision')
        else:
            self.logger.warning(
                '[FORWARDING-HOLD] release NOT acknowledged after confirmed '
                'start; the gate stays held until the next acknowledged start')

    def _recovery_stale(self, generation) -> bool:
        """True when this recovery may not write anymore."""
        with self._wakeup:
            if self._shutdown:
                return True
            if self._generation != generation:
                return True
            if self._recovery_inflight != generation:
                return True
            return False

    def _gate_active(self):
        """The wired coordinator when FORWARDING_HOLD is enabled, else None."""
        gate = self._gate
        if gate is None:
            return None
        settings = getattr(gate, 'settings', None)
        if settings is None or not getattr(settings, 'enabled', False):
            return None
        return gate

    def _gate_native_start_applies(self) -> bool:
        """True when this Start must run as the sink's native restart: the gate
        is held by us and the sink restarts streams through its own lifecycle."""
        gate = self._gate_active()
        return (gate is not None and self._gate_restart_mode == 'native'
                and gate.held_by_us() is True)

    def _dispatch_native_start(self, generation, reason, recovery=False) -> bool:
        """Restart the stream through the sink's own lifecycle and release the
        gate only when the sink reports a NEW stream ready.

        The sink performs ACP Stop then ACP Start (AudioStatus acknowledged,
        encoder and sequence reset): no Start is written from here, so there is
        never a duplicate, and no PipeWire state change is involved.  Readiness
        is the sink reporting STREAMING with a generation newer than the
        baseline taken at the hold -- awaited EVENT-DRIVEN: the coordinator's
        readiness wait subscribes to the sink's persistent stream-state
        notifications and evaluates the atomic snapshot and every event
        against the baseline.  Subscribing after the restart is race-free by
        construction: the snapshot is taken atomically with the subscription,
        so a transition that already happened is IN the snapshot and a later
        one arrives as an event; nothing between the Start and the
        subscription can be lost.  Every other outcome (restart not
        acknowledged, no device, timeout, unreachable sink, unsupported event
        protocol, superseded) leaves the gate held; only a 'ready' reaches
        release_if_current(), which re-checks the hold epoch and this
        operation's own currency under the gate's operation lock.
        Returns True when the gate was released.
        """
        gate = self._gate
        if recovery:
            def stale():
                return self._recovery_stale(generation)
        else:
            def stale():
                return self._stale(generation, ACTION_START)
        token = gate.hold_token()
        baseline = gate.stream_baseline()
        if baseline is None:
            # Taken BEFORE the restart is requested, so readiness must still
            # beat it (a stale STREAMING state can never satisfy it).
            baseline = gate.mark_stream_baseline()
        if baseline is None:
            return self._native_start_failed(
                generation, 'no stream baseline from the sink (unreachable or '
                'no stream control); forwarding stays held')
        outcome = gate.restart_stream()
        if stale():
            self.logger.info(
                '[FORWARDING-HOLD] native restart (generation %d) superseded; '
                'the gate decision belongs to the newer operation', generation)
            return False
        if outcome is None:
            return self._native_start_failed(
                generation, 'native stream restart not acknowledged; '
                'forwarding stays held')
        if outcome.result == 'NONE':
            return self._native_start_failed(
                generation, 'the sink has no connected ASHA device to restart; '
                'forwarding stays held')
        self.logger.info(
            '[FORWARDING-HOLD] native stream restart %s (stream generation %d); '
            'waiting for the sink to report the stream ready',
            outcome.result, outcome.generation)
        if recovery:
            with self._wakeup:
                if self._generation == generation:
                    self._desired = ACTION_START
        status = gate.wait_stream_ready(baseline, cancelled=stale)
        if status == 'cancelled':
            self.logger.info(
                '[FORWARDING-HOLD] native restart wait (generation %d) '
                'superseded; forwarding stays held', generation)
            return False
        if status != 'ready':
            why = {'timeout': 'the sink did not report the stream ready in time',
                   'unavailable': 'the sink could not be queried',
                   'unsupported': 'the sink has no stream-event protocol; set '
                                  'FORWARDING_HOLD.READY_MODE=poll for the '
                                  'explicit legacy polling behavior'}.get(status, status)
            return self._native_start_failed(
                generation, '%s; forwarding stays held' % why)
        result = gate.release_if_current(token, lambda: not stale(), reason)
        if result == 'released':
            self.logger.info(
                '[FORWARDING-HOLD] stream confirmed ready by the sink; '
                'forwarding released, fresh audio resumes')
            self._publish_state(
                requested='start', outcome=FINAL_CONFIRMED,
                message='native restart: stream ready (sink acknowledged ASHA '
                        'Start); forwarding released')
            with self._wakeup:
                self._auto_attempts = 0
            return True
        if result == 'stale':
            self.logger.info(
                '[FORWARDING-HOLD] stream ready but a newer operation owns the '
                'gate; release not sent')
            return False
        return self._native_start_failed(
            generation, 'release not acknowledged after the stream became '
            'ready; forwarding stays held')

    def _native_start_failed(self, generation, message) -> bool:
        self.logger.warning('[FORWARDING-HOLD] native start (generation %d): %s',
                            generation, message)
        self._publish_state(requested='start', outcome=FINAL_FAILED,
                            message='native restart: ' + message)
        self._auto_recover_note_failure(generation, message)
        return False

    # ------------------------------------------------------------------
    # Automatic recovery (FORWARDING_HOLD.AUTO_RECOVER)
    # ------------------------------------------------------------------
    def _cancel_auto_timer_locked(self):
        timer, self._auto_timer = self._auto_timer, None
        if timer is not None:
            timer.cancel()

    def _auto_recover_after_start(self, generation, outcomes):
        """A GATT Start that ended unconfirmed while PipeWire is still
        STREAMING leaves the aid closed with no transition coming."""
        if outcomes and any(o != FINAL_CONFIRMED for _mac, o in outcomes):
            self._auto_recover_note_failure(
                generation, 'start dispatch not confirmed')

    def _auto_recover_note_failure(self, generation, why):
        """Schedule one delayed automatic recovery, bounded per episode.

        Only when the observed state is still STREAMING and nothing newer
        happened (the generation is unchanged) -- exactly the situation in
        which the stream stays closed and no PipeWire transition will ever
        arrive.  The recovery itself runs through request_stream_recovery()
        (same queue, same dedup, same hold/stop/restart/release sequence)."""
        gate = self._gate_active()
        if gate is None or not getattr(gate.settings, 'auto_recover', False):
            return
        delay = gate.settings.auto_recover_delay
        limit = gate.settings.auto_recover_max_attempts
        with self._wakeup:
            if (self._shutdown or self._generation != generation
                    or self._observed != STREAMING):
                return
            if self._auto_attempts >= limit:
                self.logger.warning(
                    '[FORWARDING-HOLD] automatic recovery exhausted after %d '
                    'attempt(s) (%s); the gate stays held until the next '
                    'playback transition or an explicit recovery request',
                    self._auto_attempts, why)
                return
            self._cancel_auto_timer_locked()
            timer = threading.Timer(delay, self._auto_recover_fire, args=(generation,))
            timer.daemon = True
            self._auto_timer = timer
        timer.start()
        self.logger.info(
            '[FORWARDING-HOLD] automatic recovery scheduled in %.1fs (%s)',
            delay, why)

    def _auto_recover_fire(self, generation):
        with self._wakeup:
            self._auto_timer = None
            # The failure that scheduled this attempt is reported from inside
            # a worker dispatch that may still be finishing: a request made
            # now would be deduplicated against it and silently lost.  Wait
            # until the worker is idle (shutdown wakes this wait as well).
            self._wakeup.wait_for(
                lambda: self._shutdown or not self._dispatch_running)
            if (self._shutdown or self._generation != generation
                    or self._observed != STREAMING
                    or self._recovery_inflight is not None):
                self.logger.debug(
                    '[FORWARDING-HOLD] automatic recovery dropped: superseded')
                return
            self._auto_attempts += 1
            attempt = self._auto_attempts
        gate = self._gate_active()
        limit = gate.settings.auto_recover_max_attempts if gate is not None else attempt
        self.logger.info(
            '[FORWARDING-HOLD] automatic stream recovery attempt %d/%d',
            attempt, limit)
        self.request_stream_recovery(source='auto-recover')

    def _dispatch_recovery(self, generation):
        """The coordinated ASHA stream recovery (request_stream_recovery).

        Sequence: acknowledged forwarding hold -> existing Stop dispatch per
        device -> restart -> release only on confirmed readiness.  The restart
        is the sink's native lifecycle restart when the sink supports it
        (FORWARDING_HOLD.RESTART_VIA), confirmed by the sink's own STREAM
        report; otherwise the existing Start dispatch per device, confirmed
        only by the write.  The gate stays held through any other outcome; a
        superseded recovery (a real pause, a newer request, shutdown) stops
        where it stands without releasing, because the newest operation owns
        the gate decision from there.
        """
        gate = self._gate
        policy_stop = self.retries.policy_for(ACTION_STOP)
        policy_start = self.retries.policy_for(ACTION_START)
        devices = self.device_manager.list_connected()
        if not devices:
            self.logger.warning(
                '[ASHA-CONTROL] recovery (generation %d): no connected device '
                'to recover', generation)
            self._publish_state(requested='stop', outcome=FINAL_FAILED,
                                message='recovery: no connected device')
            return
        self.logger.info(
            '[ASHA-CONTROL] stream recovery (generation %d) -> %d device(s): %s',
            generation, len(devices), [mac for mac, _, _ in devices])
        # ---- Phase H: acknowledged forwarding hold -----------------------
        mode = 'gatt'
        if gate is not None:
            settings = getattr(gate, 'settings', None)
            gate_enabled = (settings is not None
                            and getattr(settings, 'enabled', False))
            if gate_enabled:
                resolved = gate.resolve_restart_mode()
                held_ok = False
                if resolved is not None:
                    if gate.held_by_us() is True:
                        held_ok = True
                        # A fresh baseline for THIS attempt: readiness must beat
                        # the stream state as it is now, before the restart.
                        if resolved == 'native':
                            gate.mark_stream_baseline()
                    else:
                        held_ok = gate.hold('recovery-stop')
                if not held_ok:
                    proceed = (getattr(settings, 'on_hold_failure', 'abort')
                               == 'proceed')
                    self.logger.warning(
                        '[FORWARDING-HOLD] recovery hold NOT acknowledged '
                        '(%s policy)%s', 'proceed' if proceed else 'abort',
                        '' if resolved is not None else
                        ': RESTART_VIA cannot be honoured by this sink')
                    if not proceed:
                        self._publish_state(
                            requested='stop', outcome=FINAL_FAILED,
                            message='recovery aborted: forwarding hold not '
                                    'acknowledged')
                        return
                    gate = None            # proceed WITHOUT the gate, GATT Start
                else:
                    mode = resolved
                    self._gate_restart_mode = resolved
            else:
                self.logger.info(
                    '[FORWARDING-HOLD] recovery proceeds without the gate '
                    '(FORWARDING_HOLD.ENABLED is false on the wired coordinator)')
                gate = None
        else:
            self.logger.info(
                '[FORWARDING-HOLD] recovery proceeds without a gate '
                '(no coordinator wired)')
        # ---- Phase S: the existing Stop path per device -------------------
        for mac, name, _dtype in devices:
            if self._recovery_stale(generation):
                self.logger.info(
                    '[ASHA-CONTROL] recovery generation %d superseded before '
                    'stop (%s); the gate decision belongs to the newer '
                    'operation now', generation, mac)
                return
            if not self.device_manager.is_connected(mac):
                self.logger.warning(
                    '[ASHA-CONTROL] recovery stop skipped for %s: device no '
                    'longer connected', mac)
                self._report(Outcome.NOT_ATTEMPTED, generation, ACTION_STOP,
                             mac, '', 'device no longer connected')
                continue
            outcome, attempts, invalidated = self._command_one(
                generation, ACTION_STOP, mac, name, policy_stop)
            if invalidated:
                # Completion isolation (see _dispatch): the recovery was
                # superseded while this stop was in flight; its backend fact
                # stays in the GATT-OUTCOME report, its state never reaches
                # the current session.
                self.logger.info(
                    '[ASHA-CONTROL] recovery stop to %s finished %s after %d '
                    'attempt(s) but the recovery was invalidated mid-flight; '
                    'result not published for the current generation',
                    mac, outcome, attempts)
                continue
            self._publish_state(
                requested='stop', outcome=outcome, mac=mac,
                message='recovery stop: %s after %d attempt(s)' % (outcome, attempts))
        # ---- Phase R (native): the sink's own restart + readiness ---------
        if gate is not None and mode == 'native':
            if self._recovery_stale(generation):
                return
            self._dispatch_native_start(generation, 'recovery-complete', recovery=True)
            return
        # ---- Phase R (gatt): the existing Start path per device -----------
        gate_token = gate.hold_token() if gate is not None else None
        start_outcomes = []
        for mac, name, _dtype in devices:
            if self._recovery_stale(generation):
                self.logger.info(
                    '[ASHA-CONTROL] recovery generation %d superseded before '
                    'start (%s); the gate decision belongs to the newer '
                    'operation now', generation, mac)
                return
            if not self.device_manager.is_connected(mac):
                self.logger.warning(
                    '[ASHA-CONTROL] recovery start skipped for %s: device no '
                    'longer connected', mac)
                self._report(Outcome.NOT_ATTEMPTED, generation, ACTION_START,
                             mac, '', 'device no longer connected')
                start_outcomes.append((mac, Outcome.NOT_ATTEMPTED))
                continue
            outcome, attempts, invalidated = self._command_one(
                generation, ACTION_START, mac, name, policy_start)
            start_outcomes.append((mac, outcome))
            message = 'recovery start: %s after %d attempt(s)' % (outcome, attempts)
            if outcome == FINAL_CONFIRMED:
                message += '; aid status not confirmed'
            if invalidated:
                # Completion isolation (see _dispatch).
                self.logger.info(
                    '[ASHA-CONTROL] recovery start to %s finished %s after %d '
                    'attempt(s) but the recovery was invalidated mid-flight; '
                    'result not published for the current generation',
                    mac, outcome, attempts)
                continue
            self._publish_state(
                requested='start', outcome=outcome, mac=mac, message=message)
        if self._recovery_stale(generation):
            return
        # Newest command issued was the recovery's Start: keep the desired
        # action consistent so a later observed STREAMING coalesces instead
        # of duplicating it.
        with self._wakeup:
            if self._generation == generation:
                self._desired = ACTION_START
        self._gate_release_if_ready(
            'recovery-complete', start_outcomes, token=gate_token,
            guard=lambda: not self._recovery_stale(generation))
        self._auto_recover_after_start(generation, start_outcomes)

    def _stale(self, generation, action):
        """True when this dispatch may not write anymore."""
        with self._wakeup:
            if self._shutdown:
                return True
            if self._generation != generation:
                return True
            if self._recovery_inflight == generation:
                # A recovery owns this generation: its stop and start phases
                # are not governed by the observed-transition desired action
                # (which the recovery deliberately leaves untouched).
                return False
            if self._desired != action:
                return True
            return False

    def _command_one(self, generation, action, mac, name, policy: OperationRetryPolicy):
        """One device's command with its operation's retry policy."""
        cancel_event = threading.Event()
        with self._wakeup:
            self._attempt_cancels[(mac.lower(), action)] = cancel_event
            # This loop's connection epoch: a later new-ASHA invalidation
            # (on_device_connected) ends the loop before its next additional
            # attempt; loops registered after that call capture the new epoch
            # and run their policy normally.
            epoch = self._reattempt_epoch
        started = time.monotonic()
        rid = request_id('asha-control')

        def authorize_write():
            """Authorization predicate for this operation's external writes.

            Consulted once immediately before each attempt below, and --
            for backends that declare ``supports_write_authorization`` --
            inside the composite backend at its fallback boundary, so an
            operation invalidated while a slow primary attempt was in
            flight (sink restart, reader-session replacement, shutdown, a
            newer desired state, device removal) can never BEGIN an
            external write through another transport.
            """
            return not (
                self._stale(generation, action)
                or not self.device_manager.is_connected(mac)
                or self._reattempt_epoch != epoch)

        def perform(attempt):
            if not authorize_write():
                return AttemptResult(FINAL_FAILED, 'operation obsolete or device gone')
            payload = self._payload(action, mac)
            hex_value = ''.join('%02x' % byte for byte in payload)
            write_kwargs = (
                {'authorize': authorize_write}
                if getattr(self.backend, 'supports_write_authorization', False)
                else {})
            try:
                ok = bool(self.backend.write_characteristic(
                    mac, self.settings.control_id, hex_value,
                    timeout=self.settings.write_timeout, **write_kwargs))
            except Exception as exc:
                # A timeout means the remote outcome is UNKNOWN, not that the
                # write failed; classify it uncertain so only an explicit
                # ON_UNCERTAIN='retry' policy repeats it.
                if self._outcome_is_timeout(exc):
                    self.logger.warning(
                        '[ASHA-CONTROL] %s write to %s timed out (attempt %d): remote '
                        'outcome unknown', action, mac, attempt)
                    return AttemptResult(FINAL_UNCERTAIN, str(exc))
                self.logger.warning(
                    '[ASHA-CONTROL] %s write to %s failed (attempt %d): %s',
                    action, mac, attempt, exc)
                return AttemptResult(FINAL_FAILED, str(exc))
            if ok:
                self.logger.info(
                    '[ASHA-CONTROL] %s written to %s (%s) (attempt %d); aid status not '
                    'confirmed (no AudioStatus subscription)', action, name, mac, attempt)
                return AttemptResult(FINAL_CONFIRMED, 'write with response accepted')
            self.logger.warning(
                '[ASHA-CONTROL] %s write to %s returned failure (attempt %d)',
                action, mac, attempt)
            return AttemptResult(FINAL_FAILED, 'backend reported failure')

        def record(outcome, attempt, message):
            outcome_map = {
                FINAL_CONFIRMED: Outcome.BACKEND_CONFIRMED,
                FINAL_FAILED: Outcome.UNCONFIRMED,
                FINAL_UNCERTAIN: Outcome.UNCONFIRMED,
                FINAL_CANCELLED: Outcome.NOT_ATTEMPTED,
            }
            report(self.event_bus, self.logger, outcome_map[outcome],
                   source='asha-stream-control', operation='write', request_id=rid,
                   mac=mac, uuid=self.settings.control_id,
                   requested_value=self._payload_hex(action),
                   backend=type(self.backend).__name__,
                   elapsed=time.monotonic() - started,
                   repetition=attempt, message=message)

        final_outcome = FINAL_FAILED
        attempts_used = 0
        try:
            def perform_with_report(attempt):
                result = perform(attempt)
                record(result.outcome, attempt, result.message)
                return result

            final_outcome, attempts_used = execute_with_retries(
                perform_with_report, policy,
                cancelled=lambda: not authorize_write(),
                cancel_event=cancel_event,
                label='ASHA %s %s' % (action, mac),
                logger=self.logger)
        finally:
            with self._wakeup:
                self._attempt_cancels.pop((mac.lower(), action), None)
        if final_outcome == FINAL_CANCELLED:
            self.logger.info(
                '[ASHA-CONTROL] %s to %s cancelled after %d attempt(s) '
                '(newer state, shutdown or device removal)', action, mac, attempts_used)
        self.logger.debug(
            '[ASHA-CONTROL] %s to %s finished: %s after %d attempt(s)',
            action, mac, final_outcome, attempts_used)
        # Completion isolation: was this operation invalidated while its
        # (last) write was in flight?  A confirmed backend write whose
        # authorization died mid-flight is a backend fact (already recorded
        # in the GATT-OUTCOME report) but never current-session state; the
        # callers publish the observable stream-control state only when the
        # operation still owns its generation here.
        invalidated_midflight = self._stale(generation, action)
        return final_outcome, attempts_used, invalidated_midflight

    def _payload_hex(self, action, mac=None):
        return ''.join('%02x' % byte for byte in self._payload(action, mac or ''))

    def _payload(self, action, mac):
        """Protocol payload for one command (ASHA AudioControlPoint)."""
        if action == ACTION_START:
            return self.settings.start_payload(self._other_state(mac))
        return self.settings.stop_payload()

    def _other_state(self, mac):
        """Otherstate byte: 'auto' derives it from the current session."""
        mode = self.settings.other_state
        if mode == 'connected':
            return 1
        if mode == 'not_connected':
            return 0
        try:
            others = sum(1 for m, _n, _d in self.device_manager.list_connected()
                         if m.lower() != (mac or '').lower())
        except Exception:
            others = 0
        return 1 if others >= 1 else 0

    @staticmethod
    def _outcome_is_timeout(exc):
        name = type(exc).__name__
        text = str(exc).lower()
        return name in ('TimeoutError', 'TimeoutExpired') or 'timeout' in text

    def _report(self, outcome, generation, action, mac, value, message):
        report(self.event_bus, self.logger, outcome,
               source='asha-stream-control', operation='write',
               request_id=request_id('asha-control'),
               mac=mac, uuid=self.settings.control_id, requested_value=value,
               backend=type(self.backend).__name__, message=message)

    def _publish_state(self, requested='', outcome='', mac='', message=''):
        """Observability event (gated by REPORT_STATE_EVENTS).  The confirmed
        aid state is never claimed: this application has no AudioStatus
        subscription, so that layer is always reported as absent."""
        if not self.settings.report_state_events:
            return
        with self._wakeup:
            observed = self._observed or ''
            generation = self._generation
        try:
            self.event_bus.publish(AshaStreamControlState(
                observed=observed, requested=requested, outcome=outcome,
                mac=mac, message=message, generation=generation))
        except Exception:
            self.logger.debug('[ASHA-CONTROL] state event publish failed', exc_info=True)

    # ------------------------------------------------------------------
    # Introspection (tests / snapshot)
    # ------------------------------------------------------------------
    def observed_state(self):
        with self._lock:
            return self._observed

    def desired_action(self):
        with self._lock:
            return self._desired

    def pending_deferred_stop(self):
        """(generation, remaining_seconds) of a deferred Stop, or None."""
        with self._wakeup:
            if self._deferred_stop is None:
                return None
            generation, deadline = self._deferred_stop
            return (generation, max(0.0, deadline - time.monotonic()))

    def stop_flag_used(self):
        """True when this connection session's stop flag
        (ASHA_CONTROL.STOP_FLAG_REARM bookkeeping) has been consumed by a
        window entry.  Introspection for tests/diagnostics."""
        with self._wakeup:
            return self._stop_flag_used

    def idle(self):
        """True when no dispatch is running and nothing is queued."""
        with self._wakeup:
            return (not self._queue and not self._dispatch_running)

    def wait_idle(self, deadline: float = 3.0):
        """Block until the worker has nothing queued and no dispatch running
        (test/diagnostic helper; bounded by deadline)."""
        end = time.monotonic() + deadline
        with self._wakeup:
            while (self._queue or self._dispatch_running) and not self._shutdown:
                remaining = end - time.monotonic()
                if remaining <= 0:
                    return False
                self._wakeup.wait(remaining)
            return not (self._queue or self._dispatch_running)
