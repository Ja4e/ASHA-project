"""Forwarding-gate coordinator: the manager's single client of the
asha_pipewire_sink control socket.

This module reuses the sink's own control interface (the vendored asyncio
client in asha_forwarding_control.py, protocol HOLD/RELEASE/STATE/PING plus the
STREAM/RESTART stream-control commands of the bundled sink).  It never creates
a second control socket, never talks the ASHA protocol itself, and never
touches the PipeWire stream: its whole job is to execute acknowledged requests
on behalf of the ASHA stream-control engine and to report what the sink
actually acknowledged.

Gate ordering guarantee: hold() and release() are serialized by one operation
lock, and every acknowledged hold starts a new epoch.  release_if_current()
refuses (without touching the sink) when a newer hold began after the token
was taken, and re-checks the caller's own guard under that lock immediately
before the RELEASE is sent, so an obsolete recovery can never open the gate
that a newer close has already closed.

Native readiness: when the sink supports stream control the stream is ready
only when the sink reports STREAMING with a stream generation greater than
the baseline captured at the hold (wait_stream_ready); an acknowledged GATT
write is never mistaken for readiness on such a sink.  Readiness is
observed EVENT-DRIVEN by default (READY_MODE='events'): the coordinator
subscribes to the sink's persistent stream-state notifications on a
dedicated control-socket connection and wakes when the sink itself reports
the transition -- no periodic STREAM queries.  The legacy polling behavior
survives only as the explicitly selected READY_MODE='poll'.

Threading model (matches the engine's expectations):
  * Every method is safe to call from any thread, including the engine worker
    thread and the GTK main loop.  No method blocks unbounded: each request is
    bounded by FORWARDING_HOLD.REQUEST_TIMEOUT (the client's own per-request
    bound) plus the connect bound, and the outer future wait adds the same
    bound again as a safety net.
  * The asyncio client runs on a private event loop owned by one daemon
    worker thread (started lazily on first use).  Callers bridge to it with
    run_coroutine_threadsafe + a bounded result wait, the established pattern
    of core/async_loop.py kept deliberately private and tiny here.
  * Failure handling is explicit, never silent: every request outcome is
    logged (acknowledged / rejected / unavailable / timeout) with the
    [FORWARDING-HOLD] prefix, and the boolean return value is the caller's
    contract.  A failed request never updates the local held-knowledge.

Reconnect policy: connections are established lazily per operation, and a
broken or missing socket is retried only when the next operation arrives, at
most once per RECONNECT_COOLDOWN window.  There is no background polling and
no tight reconnect loop by construction.

State knowledge (kept honest):
  * held_by_us() reports only what the sink has ACKNOWLEDGED to this
    coordinator: True after an acknowledged hold, False after an
    acknowledged release or an observed open state, None when unknown
    (never contacted, or the last request failed).  It is local knowledge,
    not a query of the sink; query_state() performs the real round trip.
  * The knowledge resets to None whenever a request fails, because the sink
    side may have changed (process restart, stale socket takeover) in ways
    this process cannot observe.
  * begin_shutdown() rejects new work; shutdown() performs one best-effort
    release when the last known state is held-by-us
    (FORWARDING_HOLD.RELEASE_ON_SHUTDOWN): the manager is leaving, and a gate
    left held would keep the sink muted with nobody to release it.  The
    release runs on the shutdown caller's thread through the still-running
    private loop, strictly bounded, before the loop stops -- so teardown
    never deadlocks on it.
"""

import asyncio
import concurrent.futures
import os
import threading
import time

from ..config.settings import ForwardingHoldSettings, ThreadSettings

from .asha_forwarding_control import (
    StreamControlUnsupportedError,
    StreamEventSubscriber,
    AshaForwardingController,
    ControlError,
    ControlUnavailableError,
    GateState,
)

__all__ = ['ForwardingGateCoordinator']


class _CooldownActive(ControlUnavailableError):
    """The reconnect cooldown after a real failure is still running."""


def _default_socket_path() -> str:
    """The sink's default control socket location, resolved lazily."""
    xdg = os.environ.get('XDG_RUNTIME_DIR')
    if not xdg:
        return ''
    return os.path.join(xdg, 'asha_pipewire_sink', 'control.sock')


class ForwardingGateCoordinator:
    """Acknowledged forwarding-gate requests for the ASHA stream-control engine.

    Injected into AshaStreamControlEngine (constructor argument
    ``forwarding_gate``).  The engine decides WHEN to hold and release; this
    class owns HOW the request reaches the sink and whether the sink
    acknowledged it.
    """

    def __init__(self, settings: ForwardingHoldSettings, logger, thread_settings=None):
        if not isinstance(settings, ForwardingHoldSettings):
            raise ValueError(
                'ForwardingGateCoordinator requires a ForwardingHoldSettings snapshot')
        self.settings = settings
        self.logger = logger
        # Cached APP.USE_DAEMON_THREADS policy (the static worker-policy test
        # executes the Thread creation expression against this attribute).
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self._socket_path = self._resolve_path(settings.socket_path)
        self._timeout = settings.request_timeout
        self._cooldown = settings.reconnect_cooldown
        self._loop = None
        self._thread = None
        self._controller = None
        # Coordinator handles and held-knowledge; the controller has its own
        # request lock, this one protects the loop/controller handles.
        self._lock = threading.Lock()
        # None = unknown, True/False = last sink-acknowledged state.
        self._held = None
        self._last_failed_connect = 0.0
        self._shutdown = False
        self._release_on_shutdown = settings.release_on_shutdown
        # Serializes hold()/release() round trips and their epoch checks so a
        # release can never be sent after a newer hold began (see module doc).
        self._op_lock = threading.Lock()
        self._epoch = 0
        # Epoch of the last acknowledged hold, and the stream generation the
        # sink reported at that hold (the baseline native readiness must beat).
        self._hold_token = None
        self._hold_baseline = None
        # None = unknown, True/False = whether the sink answered STREAM/RESTART.
        self._stream_supported = None

    # ------------------------------------------------------------------
    # Path / lifecycle
    # ------------------------------------------------------------------
    @staticmethod
    def _resolve_path(configured: str) -> str:
        path = (configured or '').strip()
        if path:
            return path
        return _default_socket_path()

    @property
    def socket_path(self) -> str:
        return self._socket_path

    def _ensure_started_locked(self):
        """Start the private loop thread on demand; caller holds self._lock.

        Returns the loop, or None when the coordinator is shut down."""
        if self._loop is not None and not self._loop.is_closed():
            return self._loop
        if self._shutdown:
            return None
        loop = asyncio.new_event_loop()
        self._loop = loop
        self._thread = threading.Thread(
            target=self._run_loop, args=(loop,),
            daemon=self._thread_settings.use_daemon_threads,
            name='forwarding-gate')
        self._thread.start()
        return loop

    def _run_loop(self, loop):
        asyncio.set_event_loop(loop)
        try:
            loop.run_forever()
        finally:
            try:
                pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
                for task in pending:
                    task.cancel()
                if pending:
                    loop.run_until_complete(
                        asyncio.gather(*pending, return_exceptions=True))
            except Exception:
                pass
            finally:
                loop.close()

    # ------------------------------------------------------------------
    # Request execution (any caller thread)
    # ------------------------------------------------------------------
    # Command -> the vendored client's public coroutine (one place, so the
    # wire protocol is exercised through the client's own API only).
    _CORO = {
        'HOLD': lambda controller: controller.hold_forwarding(True),
        'RELEASE': lambda controller: controller.hold_forwarding(False),
        'STATE': lambda controller: controller.query_state(),
        'STREAM': lambda controller: controller.query_stream(),
        'RESTART': lambda controller: controller.restart_stream(),
    }

    def _submit_on(self, loop, coro, timeout: float):
        """Run one coroutine on the given loop, bounded, converting asyncio
        failures into ControlError (the engine's expected failure value).
        Deliberately lock-free: the coordinator lock never spans network I/O
        (the client's own request lock serializes the wire exchanges)."""
        try:
            future = asyncio.run_coroutine_threadsafe(coro, loop)
            return future.result(timeout=timeout)
        except concurrent.futures.TimeoutError:
            raise ControlError(
                'request exceeded the %.1fs outer bound' % timeout) from None
        except asyncio.CancelledError:
            raise ControlError('request cancelled during shutdown') from None

    def _connect_locked(self, loop) -> AshaForwardingController:
        """Return a connected controller, enforcing the reconnect cooldown.

        Caller holds self._lock (the connect itself runs lock-free on the
        given loop once this method validated the attempt against the
        cooldown).  Raises ControlUnavailableError when the socket is
        missing/refused or the cooldown is still running; the cooldown makes
        repeated operations against a dead socket cheap instead of a tight
        connect loop."""
        if self._controller is not None and self._controller.connected:
            return self._controller
        now = time.monotonic()
        remaining = self._cooldown - (now - self._last_failed_connect)
        if self._cooldown > 0 and remaining > 0:
            raise _CooldownActive(
                'connect cooldown after the previous failure (%.1fs remaining)'
                % remaining)
        # Connect here so failures are attributed and rate-limited in one
        # place (the controller would otherwise connect lazily per request).
        controller = AshaForwardingController(
            self._socket_path, timeout=self._timeout)
        self._submit_on(loop, controller.connect(), timeout=self._timeout * 2.0)
        self._controller = controller
        return controller

    def _request(self, command: str, reason: str) -> GateState:
        """One acknowledged request; returns the acknowledged GateState.

        Raises ControlError subclasses on every failure path; callers decide
        the policy.  Every outcome is logged exactly once here."""
        try:
            with self._lock:
                if self._shutdown:
                    raise ControlError('coordinator is shut down')
                loop = self._ensure_started_locked()
                if loop is None:
                    raise ControlError('coordinator is shut down')
                controller = self._connect_locked(loop)
            # Network I/O happens outside the coordinator lock; the vendored
            # client's request lock serializes concurrent exchanges.
            state = self._submit_on(loop, self._CORO[command](controller),
                                    timeout=self._timeout * 2.0)
        except StreamControlUnsupportedError as exc:
            # The sink is reachable and well-behaved; it just has no stream
            # control.  Not a transport failure: keep the connection and the
            # held-knowledge, remember the capability.
            with self._lock:
                self._stream_supported = False
            self.logger.info(
                '[FORWARDING-HOLD] %s (%s) not supported by this sink: %s',
                command, reason, exc)
            raise
        except ControlUnavailableError as exc:
            real_failure = not isinstance(exc, _CooldownActive)
            with self._lock:
                if real_failure:
                    self._last_failed_connect = time.monotonic()
                    self._held = None
                    self._hold_token = None
                    self._hold_baseline = None
                    self._drop_controller_locked()
            self.logger.info(
                '[FORWARDING-HOLD] %s (%s) not acknowledged: control socket '
                'unavailable: %s', command, reason, exc)
            raise
        except ControlError as exc:
            with self._lock:
                self._held = None
                self._hold_token = None
                self._hold_baseline = None
                self._drop_controller_locked()
            self.logger.info(
                '[FORWARDING-HOLD] %s (%s) not acknowledged: %s',
                command, reason, exc)
            raise
        with self._lock:
            if command in ('HOLD', 'RELEASE', 'STATE'):
                self._held = bool(state.held)
            elif command in ('STREAM', 'RESTART'):
                self._stream_supported = True
        self.logger.debug(
            '[FORWARDING-HOLD] %s (%s) acknowledged: %s', command, reason, state)
        return state

    def _drop_controller_locked(self):
        # A new connection may reach a different (restarted) sink: its stream
        # capability is re-probed.
        self._stream_supported = None
        controller, self._controller = self._controller, None
        if controller is not None and self._loop is not None \
                and not self._loop.is_closed():
            try:
                asyncio.run_coroutine_threadsafe(controller.close(), self._loop)
            except Exception:
                pass

    # ------------------------------------------------------------------
    # Public API (engine-facing; bounded, thread-safe)
    # ------------------------------------------------------------------
    def hold(self, reason: str = 'stop-dispatch') -> bool:
        """Request HOLD and require the sink's acknowledgement.

        True only when the sink answered OK HELD (or was already held and
        acknowledged it).  Never raises for expected control failures; a
        failure logs and returns False.  Every call starts a new epoch, which
        invalidates the release token of any older operation; on success the
        sink's stream generation is recorded as the readiness baseline when
        the sink supports stream control."""
        with self._op_lock:
            self._epoch += 1
            epoch = self._epoch
            try:
                state = self._request('HOLD', reason)
            except ControlError:
                return False
            if not state.held:
                return False
            with self._lock:
                self._hold_token = epoch
        # Baseline for native readiness (outside the op lock: a bounded query
        # that may not delay a concurrent release decision).  RESTART_VIA=gatt
        # never uses native readiness, so it never queries the stream.
        if self.settings.restart_via != 'gatt':
            self.mark_stream_baseline()
        return True

    def hold_token(self):
        """Epoch of the last acknowledged hold (None when not held by us).
        Pass it to release_if_current(): a newer hold makes it stale."""
        with self._lock:
            return self._hold_token

    def stream_baseline(self):
        """Stream generation the sink reported at the hold, or None."""
        with self._lock:
            return self._hold_baseline

    def mark_stream_baseline(self):
        """(Re)capture the sink's current stream generation as the readiness
        baseline.  Returns it, or None when the sink has no stream control or
        is unreachable (readiness is then decided by the caller's fallback)."""
        state = self.query_stream()
        generation = state.generation if state is not None else None
        with self._lock:
            self._hold_baseline = generation
        return generation

    def release(self, reason: str = 'start-confirmed') -> bool:
        """Request RELEASE and require the sink's acknowledgement.

        True only when the sink answered OK OPEN (or was already open and
        acknowledged it).  Unconditional by epoch; engine paths that must not
        open a gate for a newer close use release_if_current()."""
        return self.release_if_current(None, None, reason) == 'released'

    def release_if_current(self, token, guard=None,
                           reason: str = 'start-confirmed') -> str:
        """RELEASE only if ``token`` is still the current hold epoch and
        ``guard`` (a no-argument callable, re-evaluated under the operation
        lock right before the wire request) still returns True.

        Returns 'released' (sink acknowledged OPEN), 'stale' (a newer hold or
        the guard refused; nothing was sent) or 'failed' (not acknowledged).
        A token of None skips the epoch check."""
        with self._op_lock:
            if token is not None:
                with self._lock:
                    current = self._hold_token
                if current != token or self._epoch != token:
                    self.logger.info(
                        '[FORWARDING-HOLD] release (%s) refused: a newer hold '
                        'superseded this operation (token %s, current %s)',
                        reason, token, current)
                    return 'stale'
            if guard is not None:
                try:
                    still_current = bool(guard())
                except Exception:
                    self.logger.warning(
                        '[FORWARDING-HOLD] release guard raised; treated as '
                        'stale', exc_info=True)
                    still_current = False
                if not still_current:
                    self.logger.info(
                        '[FORWARDING-HOLD] release (%s) refused: the operation '
                        'was superseded before the release was sent', reason)
                    return 'stale'
            try:
                state = self._request('RELEASE', reason)
            except ControlError:
                return 'failed'
            if state.held:
                return 'failed'
            with self._lock:
                self._hold_token = None
                self._hold_baseline = None
            return 'released'

    # ------------------------------------------------------------------
    # Stream control (bundled sink only): state, restart, readiness
    # ------------------------------------------------------------------
    @property
    def stream_supported(self):
        """True/False once the sink answered (or refused) STREAM; None while
        unknown (never contacted, or the connection was lost)."""
        with self._lock:
            return self._stream_supported

    def query_stream(self):
        """One acknowledged STREAM round trip, or None when the sink is
        unreachable or has no stream control (see stream_supported)."""
        try:
            return self._request('STREAM', 'query')
        except ControlError:
            return None

    def restart_stream(self):
        """Ask the sink to restart the ASHA stream through its own lifecycle.
        Returns the RestartOutcome, or None when not acknowledged.  Idempotent
        on the sink: a restart already in flight answers ALREADY."""
        try:
            return self._request('RESTART', 'stream-restart')
        except ControlError:
            return None

    def resolve_restart_mode(self):
        """'native' or 'gatt' per FORWARDING_HOLD.RESTART_VIA and the sink's
        actual capability; None when the configured mode cannot be honoured
        (RESTART_VIA=native on a sink without stream control, or the sink is
        unreachable): the caller applies the hold-failure policy."""
        want = self.settings.restart_via
        if want == 'gatt':
            return 'gatt'
        if self.query_stream() is not None:
            return 'native'
        if want == 'auto' and self.stream_supported is False:
            return 'gatt'
        return None

    def wait_stream_ready(self, baseline, cancelled=None, timeout=None):
        """Wait until the sink reports a NEW ready stream, without polling.

        Ready = state STREAMING and generation > baseline.  Returns one of
        'ready', 'timeout' (READY_TIMEOUT elapsed), 'cancelled' (the caller's
        ``cancelled()`` turned true, or shutdown began), 'unavailable' (the
        sink could not be reached reliably within the deadline) or
        'unsupported' (the sink has no stream-event protocol and
        READY_MODE='events'; never silently polled).  Never opens the gate:
        the caller decides, with release_if_current(), after a 'ready'.

        Event-driven (READY_MODE='events', the default): the private loop
        runs one subscription job -- subscribe on a dedicated connection,
        take the atomic snapshot, then wake on the sink's stream-state
        events.  A transient disconnect reconnects within the remaining
        deadline (paced by the existing reconnect cooldown) and always
        re-evaluates against a FRESH snapshot; state from a dead
        subscription is never trusted.  The caller's thread bridges
        cancellation in bounded slices: the slices perform no sink I/O and
        drive no readiness decision -- readiness comes exclusively from the
        subscription.  The legacy STREAM polling loop survives only as the
        explicitly selected READY_MODE='poll'.
        """
        if self.settings.ready_mode == 'poll':
            return self._wait_stream_ready_poll(baseline, cancelled, timeout)
        ready_timeout = (self.settings.ready_timeout if timeout is None
                         else timeout)
        deadline = time.monotonic() + ready_timeout
        with self._lock:
            if self._shutdown:
                return 'cancelled'
            loop = self._ensure_started_locked()
            if loop is None:
                return 'cancelled'
        job = asyncio.run_coroutine_threadsafe(
            self._ready_events_job(baseline, deadline), loop)
        # Cancellation bridge: bounded result waits on the caller's thread
        # (the established threading model of this coordinator).  A slice
        # NEVER queries the sink and NEVER decides readiness; it only
        # re-checks the engine's currency and the deadline.
        slice_s = 0.5
        while True:
            if cancelled is not None and cancelled():
                job.cancel()
                return 'cancelled'
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                # Let the job report its own, more precise verdict: it
                # distinguishes a readiness timeout (it had a working
                # subscription) from unavailable control communication (the
                # sink never answered). It finishes promptly after the
                # deadline; the grace only covers an in-flight attempt.
                try:
                    return job.result(timeout=self._timeout * 2.0 + 0.5)
                except concurrent.futures.TimeoutError:
                    job.cancel()
                    return 'timeout'
                except Exception:
                    return 'unavailable'
            try:
                result = job.result(timeout=min(slice_s, max(remaining, 0.001)))
            except concurrent.futures.TimeoutError:
                continue
            except asyncio.CancelledError:
                return 'cancelled'
            except ControlError as exc:
                self.logger.info(
                    '[FORWARDING-HOLD] event readiness wait failed: %s', exc)
                return 'unavailable'
            except Exception as exc:
                self.logger.warning(
                    '[FORWARDING-HOLD] event readiness wait broke: %s', exc)
                return 'unavailable'
            self.logger.debug(
                '[FORWARDING-HOLD] event readiness wait: %s', result)
            return result

    @staticmethod
    def _event_qualifies(event, baseline) -> bool:
        """The readiness condition, unchanged from the polling era: state
        STREAMING and a generation strictly newer than the recovery
        baseline.  A stale STREAMING event (generation <= baseline) never
        satisfies it."""
        return (event is not None and event.ready
                and (baseline is None or (event.generation or 0) > baseline))

    async def _ready_events_job(self, baseline, deadline):
        """The event-driven readiness wait; runs on the private loop.

        One subscription attempt at a time: subscribe (atomic snapshot),
        evaluate the snapshot against the baseline, then wake on events.
        Transient failures (connection refused, EOF, SHUTDOWN event, broken
        pipe) reconnect within the remaining deadline, paced by the existing
        reconnect cooldown, and ALWAYS re-establish a fresh snapshot before
        trusting readiness again.  Cancellation propagates (the finally
        closes the subscription; no callback from a dead connection can
        touch recovery state afterwards)."""
        reconnect_pause = max(self._cooldown, 0.05)
        ever_connected = False
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                # Distinguish the failure modes: a sink that never answered
                # at all is unavailable control communication, not a
                # readiness timeout.
                return 'timeout' if ever_connected else 'unavailable'
            subscriber = StreamEventSubscriber(self._socket_path,
                                               timeout=self._timeout)
            try:
                try:
                    snapshot = await asyncio.wait_for(
                        subscriber.subscribe(),
                        timeout=min(remaining, self._timeout * 2.0))
                except StreamControlUnsupportedError:
                    # Explicit, never a silent poll fallback: the caller
                    # decides (READY_MODE='poll' is the explicit legacy).
                    return 'unsupported'
                except (asyncio.TimeoutError, ControlError, OSError):
                    raise  # transient: paced retry below
                ever_connected = True
                # The snapshot is a trustworthy state taken atomically at
                # subscription time.  It can already be the readiness we are
                # waiting for (the stream may have become ready between the
                # restart and this subscription); it is never readiness just
                # because the subscription succeeded.
                if self._event_qualifies(snapshot, baseline):
                    return 'ready'
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return 'timeout'
                    try:
                        event = await asyncio.wait_for(
                            subscriber.next_event(), timeout=remaining)
                    except asyncio.TimeoutError:
                        return 'timeout'   # deadline expired while waiting
                    if event.shutdown:
                        # The sink is going away (best-effort terminal
                        # event; EOF follows).  Unavailability, never
                        # readiness: reconnect with a fresh snapshot.
                        raise ControlError('sink reported SHUTDOWN')
                    if self._event_qualifies(event, baseline):
                        return 'ready'
                    # Not STREAMING, or STREAMING at a generation that does
                    # not beat the baseline: stale, keep waiting.
            except asyncio.CancelledError:
                raise
            except (ControlError, OSError):
                pass    # transient: reconnect below, within the deadline
            finally:
                await subscriber.close()
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return 'timeout'
            await asyncio.sleep(min(reconnect_pause, remaining))

    def _wait_stream_ready_poll(self, baseline, cancelled=None, timeout=None):
        """The legacy readiness wait: STREAM queries every
        READY_POLL_INTERVAL seconds.  Only reachable when READY_MODE='poll'
        was selected EXPLICITLY (never a silent fallback); the mode choice
        is reported in the log on every call."""
        self.logger.info(
            '[FORWARDING-HOLD] readiness by legacy STREAM polling '
            '(READY_MODE=poll, interval %.2fs)',
            self.settings.ready_poll_interval)
        deadline = time.monotonic() + (self.settings.ready_timeout
                                       if timeout is None else timeout)
        interval = self.settings.ready_poll_interval
        pause = threading.Event()
        while True:
            if cancelled is not None and cancelled():
                return 'cancelled'
            with self._lock:
                if self._shutdown:
                    return 'cancelled'
            state = self.query_stream()
            if state is None:
                return 'unavailable'
            if state.ready and (baseline is None or state.generation > baseline):
                return 'ready'
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return 'timeout'
            pause.wait(min(interval, remaining))

    def query_state(self):
        """One acknowledged STATE round trip, or None when unavailable."""
        try:
            return self._request('STATE', 'query')
        except ControlError:
            return None

    def held_by_us(self):
        """True/False per the last sink-acknowledged request; None unknown."""
        with self._lock:
            return self._held

    # ------------------------------------------------------------------
    # Shutdown
    # ------------------------------------------------------------------
    def begin_shutdown(self):
        """Reject all new work (hold/release/query).  Idempotent, cheap, never
        blocks: the deliberate release of a still-held gate happens in
        shutdown(), on the thread that owns teardown, before the loop stops."""
        with self._lock:
            self._shutdown = True
        self.logger.debug('[FORWARDING-HOLD] coordinator shutdown begun')

    def _final_release(self):
        """One bounded RELEASE for a gate this coordinator last knew as held.

        Runs on the shutdown caller's thread while the loop is still alive;
        bypasses the begin_shutdown() rejection on purpose: this IS the
        shutdown path, and leaving the sink held with no manager alive would
        mute it until the next manager run."""
        with self._lock:
            loop = self._loop
            controller = self._controller
            needed = self._release_on_shutdown and self._held is True
        if not needed or loop is None or loop.is_closed() or controller is None:
            return
        try:
            stream = None
            if self.settings.restart_via != 'gatt':
                try:
                    stream = self._submit_on(loop, controller.query_stream(),
                                             timeout=self._timeout * 2.0)
                except StreamControlUnsupportedError:
                    stream = None     # gate-only sink: readiness is not observable
            if stream is not None and not stream.ready:
                # A gate held for a stream that is not confirmed ready stays
                # held, as everywhere else: opening it would feed a closed
                # stream if the sink outlives this manager.
                self.logger.warning(
                    '[FORWARDING-HOLD] shutdown release skipped: the ASHA '
                    'stream is not confirmed ready (%s); the gate stays held',
                    stream)
                return
            state = self._submit_on(loop, controller.hold_forwarding(False),
                                    timeout=self._timeout * 2.0)
            with self._lock:
                self._held = not bool(state.held)
            self.logger.info(
                '[FORWARDING-HOLD] shutdown release acknowledged: %s', state)
        except Exception as exc:
            with self._lock:
                self._held = None
            self.logger.warning(
                '[FORWARDING-HOLD] shutdown release not acknowledged: %s', exc)

    def shutdown(self, join_timeout: float | None = None):
        """Best-effort release of a held gate, close the client connection,
        then stop and join the private loop thread.  Idempotent; bounded by
        FORWARDING_HOLD.REQUEST_TIMEOUT (release/close) and join_timeout
        (join).  Safe to call from any thread."""
        self.begin_shutdown()
        self._final_release()
        if join_timeout is None:
            join_timeout = self.settings.worker_join_timeout
        with self._lock:
            loop, thread = self._loop, self._thread
            controller, self._controller = self._controller, None
            self._loop = None
            self._thread = None
        if loop is not None and not loop.is_closed():
            if controller is not None:
                # Close the wire while the loop can still run the coroutine:
                # the sink's connection handler (and any real socket) must not
                # be left lingering after the manager is gone.
                try:
                    self._submit_on(loop, controller.close(),
                                    timeout=self._timeout)
                except Exception:
                    pass
            try:
                loop.call_soon_threadsafe(loop.stop)
            except RuntimeError:
                pass
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=join_timeout)
            if thread.is_alive():
                self.logger.warning(
                    '[FORWARDING-HOLD] loop thread did not exit within %.1fs',
                    join_timeout)
