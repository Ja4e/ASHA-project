// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The reconnection worker loop, attempt engine and ownership-gated cleanup.

use super::*;

/// Outcome of a wait that may be interrupted by adapter power changes.
enum PauseOutcome {
    Elapsed,
    Stopped,
    AdapterNotReady,
}

impl SecondaryReconnectionManager {
    fn adapter_ready(&self) -> bool {
        self.adapter_power
            .as_ref()
            .is_none_or(|power| power.is_ready())
    }

    /// Wait while the adapter is not READY (OFF/DISABLING/RESTORING).
    /// Emits the structured suspension/resumption logs and preserves
    /// the caller's retry history (attempts/delay are passed only for
    /// the logs). Returns true when the adapter is READY, false on
    /// cancellation; a presence poke during suspension is consumed and
    /// reported through `poked`.
    fn suspend_until_adapter_ready(
        &self,
        mac: &str,
        stop: &Arc<AtomicBool>,
        waiter: &Arc<Waiter>,
        attempts: u32,
        delay: f64,
    ) -> (bool, bool) {
        let Some(power) = &self.adapter_power else {
            return (true, false);
        };
        let snapshot = power.snapshot();
        if snapshot.state.is_ready() {
            return (true, false);
        }
        tracing::info!(
            "[RECONN] {mac}: suspended while adapter state={} generation={} \
             (retry history preserved: attempts={attempts}, delay={delay:.3}s)",
            snapshot.state,
            snapshot.generation
        );
        self.emit_timeline(
            TimelineEvent::ReconnectAttemptFailed,
            mac,
            Some(attempts),
            None,
            TimelineSource::ReconnectWorker,
            "adapter off: reconnect worker suspended (retry history preserved)",
        );
        let mut poked = false;
        loop {
            if stop.load(Ordering::Relaxed) {
                return (false, poked);
            }
            if power.is_ready() {
                let snapshot = power.snapshot();
                tracing::info!(
                    "[RECONN] {mac}: resuming after adapter state={} generation={} \
                     (attempts={attempts}, delay={delay:.3}s preserved)",
                    snapshot.state,
                    snapshot.generation
                );
                self.emit_timeline(
                    TimelineEvent::ReconnectAttemptStarted,
                    mac,
                    Some(attempts),
                    None,
                    TimelineSource::ReconnectWorker,
                    "adapter ready: reconnect worker resumed",
                );
                return (true, poked);
            }
            match waiter.wait_event() {
                WaitOutcome::Stopped => return (false, poked),
                WaitOutcome::Poked => {
                    poked = true;
                }
                WaitOutcome::Woken | WaitOutcome::Elapsed => {}
            }
        }
    }

    /// Event-driven inter-attempt wait. Time spent while the adapter is
    /// not READY is excluded from the backoff timer: the remaining
    /// delay is preserved (NOT reset) across adapter OFF/ON cycles.
    fn wait_backoff_or_suspend(
        &self,
        mac: &str,
        stop: &Arc<AtomicBool>,
        waiter: &Arc<Waiter>,
        delay_s: f64,
        attempts: u32,
    ) -> WaitOutcome {
        let mut remaining = delay_s.max(0.0);
        loop {
            if stop.load(Ordering::Relaxed) {
                return WaitOutcome::Stopped;
            }
            if let Some(power) = &self.adapter_power {
                if !power.is_ready() {
                    let (ready, poked) =
                        self.suspend_until_adapter_ready(mac, stop, waiter, attempts, remaining);
                    if !ready {
                        return WaitOutcome::Stopped;
                    }
                    if poked {
                        return WaitOutcome::Poked;
                    }
                    // Resume the originally remaining delay from now.
                }
            }
            if remaining <= 0.0 {
                return WaitOutcome::Elapsed;
            }
            let deadline = Instant::now() + Duration::from_secs_f64(remaining);
            loop {
                if stop.load(Ordering::Relaxed) {
                    return WaitOutcome::Stopped;
                }
                if let Some(power) = &self.adapter_power {
                    if !power.is_ready() {
                        remaining = deadline
                            .saturating_duration_since(Instant::now())
                            .as_secs_f64();
                        break;
                    }
                }
                let now = Instant::now();
                if now >= deadline {
                    return WaitOutcome::Elapsed;
                }
                let rem_s = deadline.saturating_duration_since(now).as_secs_f64();
                match waiter.wait(rem_s) {
                    WaitOutcome::Stopped => return WaitOutcome::Stopped,
                    WaitOutcome::Poked => return WaitOutcome::Poked,
                    WaitOutcome::Elapsed => {
                        if let Some(power) = &self.adapter_power {
                            if !power.is_ready() {
                                remaining = 0.0;
                                break;
                            }
                        }
                        return WaitOutcome::Elapsed;
                    }
                    WaitOutcome::Woken => {
                        let now = Instant::now();
                        remaining = deadline.saturating_duration_since(now).as_secs_f64();
                        if let Some(power) = &self.adapter_power {
                            if !power.is_ready() {
                                break;
                            }
                        }
                        // Spurious/re-evaluation wake while still
                        // READY: continue waiting the remaining time.
                    }
                }
            }
        }
    }

    /// Inner pause wait (between inner Connect retries): interrupted by
    /// adapter power loss so no further Connect is issued while off.
    fn wait_pause_or_adapter(
        &self,
        stop: &Arc<AtomicBool>,
        waiter: &Arc<Waiter>,
        pause_s: f64,
    ) -> PauseOutcome {
        let pause = pause_s.max(0.0);
        if stop.load(Ordering::Relaxed) {
            return PauseOutcome::Stopped;
        }
        if let Some(power) = &self.adapter_power {
            if !power.is_ready() {
                return PauseOutcome::AdapterNotReady;
            }
        }
        if pause <= 0.0 {
            return PauseOutcome::Elapsed;
        }
        let deadline = Instant::now() + Duration::from_secs_f64(pause);
        loop {
            if stop.load(Ordering::Relaxed) {
                return PauseOutcome::Stopped;
            }
            if let Some(power) = &self.adapter_power {
                if !power.is_ready() {
                    return PauseOutcome::AdapterNotReady;
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return PauseOutcome::Elapsed;
            }
            let rem_s = deadline.saturating_duration_since(now).as_secs_f64();
            match waiter.wait(rem_s) {
                WaitOutcome::Stopped => return PauseOutcome::Stopped,
                WaitOutcome::Poked | WaitOutcome::Elapsed => return PauseOutcome::Elapsed,
                WaitOutcome::Woken => {
                    if let Some(power) = &self.adapter_power {
                        if !power.is_ready() {
                            return PauseOutcome::AdapterNotReady;
                        }
                    }
                }
            }
        }
    }

    /// The worker body (`_run_worker`), the generation-guarded loop.
    /// Stage A: the inter-attempt wait is EVENT-DRIVEN — a poke (a
    /// returning aid) interrupts it at once and resets the delay; a
    /// cancel/stop wins over a poke. Adapter power transitions suspend
    /// the worker without counting attempts or resetting retry history.
    pub(super) fn run_worker(
        &self,
        mac: &str,
        name: &str,
        generation: u64,
        stop: Arc<AtomicBool>,
        waiter: Arc<Waiter>,
    ) {
        let policy = &self.backoff;
        // r17: the free-lane bounds are settings (sentinels already
        // normalized: `<= 0` budget = never exceeded, `0` retries =
        // never spent).
        let adapter_off_budget_s = policy.normalized().adapter_off_budget_s;
        let in_progress_free_max = policy.normalized().in_progress_free_retries;
        let wait_safety_slice_s = policy.normalized().wait_safety_slice_s;
        let mut delay = policy.initial_delay_s;
        let mut attempts: u32 = 0;
        // The adapter-off wait spent so far, the free in-progress retries
        // used, and "the adapter just came up: no backoff wait".
        let mut adapter_wait_total = std::time::Duration::ZERO;
        let mut in_progress_free: u32 = 0;
        let mut retry_now = false;

        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if attempts >= policy.max_attempts {
                // A device REMOVED from the manager has nothing to
                // recover: clean up (do not linger dormant).
                if !self.transport.device_present(mac) {
                    break;
                }
                // Exhausted: transition to DORMANT (the device stays
                // registered; presence can restart it — Stage A's
                // persistent recovery). Only the CURRENT generation's
                // worker may set the dormant state.
                let became_dormant = {
                    let mut workers = self.workers.lock_recover();
                    if let Some(w) = workers.get_mut(mac) {
                        if w.generation == generation {
                            w.state = WorkerState::Dormant;
                            w.handle = None; // this thread is ending
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if became_dormant {
                    tracing::info!(
                        "[RECONN] recovery for {mac} dormant after {attempts} attempt(s) \
                         (presence can restart it)"
                    );
                    self.emit_timeline(
                        TimelineEvent::ReconnectDormant,
                        mac,
                        Some(attempts),
                        None,
                        TimelineSource::ReconnectWorker,
                        &format!("recovery dormant after {attempts} attempt(s)"),
                    );
                }
                // Superseded: the newer worker owns the entry; leave
                // everything to it.
                return;
            }

            // Adapter OFF/DISABLING/RESTORING: suspend before any
            // attempt or backoff consumption. Retry history is
            // preserved; resumption is event-driven on READY.
            if let Some(power) = &self.adapter_power {
                if !power.is_ready() {
                    let (ready, poked) =
                        self.suspend_until_adapter_ready(mac, &stop, &waiter, attempts, delay);
                    if !ready {
                        break;
                    }
                    if poked {
                        delay = policy.initial_delay_s;
                    }
                }
            }

            // The inter-attempt wait: event-driven. A poke interrupts
            // the backoff AND resets the next delay to the initial
            // one (the aid came back — the failure history that grew
            // the backoff is obsolete). Cancellation always wins.
            //
            // RECONN.IMMEDIATE_FIRST (the default): the worker's
            // FIRST attempt skips this wait entirely — a 0x48-class
            // disconnect (the link dropped; the aid is still in
            // range, still bonded) reconnects the moment the
            // disconnect event lands, not one initial-delay later.
            // Every subsequent attempt waits normally.
            let first_immediate = policy.immediate_first && attempts == 0;
            let skip_wait = std::mem::take(&mut retry_now);
            if skip_wait {
                tracing::debug!("[RECONN] {mac} retrying at once (no backoff wait)");
            } else if !first_immediate {
                match self.wait_backoff_or_suspend(mac, &stop, &waiter, delay, attempts) {
                    WaitOutcome::Stopped => break,
                    WaitOutcome::Poked => {
                        tracing::debug!(
                            "[RECONN] {mac} presence poke: retrying at once \
                             (delay reset {}s -> {}s)",
                            delay,
                            policy.initial_delay_s
                        );
                        delay = policy.initial_delay_s;
                        // Do NOT count a poke as an attempt: the next
                        // loop pass re-checks the stop flag, then waits
                        // the (reset) delay before attempting. The aid is
                        // back — attempt immediately instead of sleeping:
                        // fall through to the attempt below.
                    }
                    WaitOutcome::Elapsed | WaitOutcome::Woken => {}
                }
            } else {
                tracing::debug!("[RECONN] {mac} immediate first attempt (RECONN.IMMEDIATE_FIRST)");
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
            // Adapter could have transitioned while waking; never
            // dispatch an attempt while it is not READY.
            if !self.adapter_ready() {
                continue;
            }
            // The device may have been removed during the backoff.
            if !self.transport.device_present(mac) {
                tracing::debug!("[RECONN] {mac} removed during backoff; worker ends");
                break;
            }
            let attempt_no = attempts + 1;
            let attempt_generation = self.adapter_power.as_ref().map(|power| power.generation());
            self.emit_timeline(
                TimelineEvent::ReconnectAttemptStarted,
                mac,
                Some(attempt_no),
                None,
                TimelineSource::ReconnectWorker,
                &format!("reconnect attempt {attempt_no} started"),
            );
            let failure_note: &'static str;
            let outcome = self.reconnect_attempt(mac, &stop, &waiter);
            // Cancellation/shutdown wins even if the in-flight connect
            // completed concurrently: never publish a reconnect event
            // after stop was requested.
            if stop.load(Ordering::Relaxed) {
                break;
            }
            match outcome {
                AttemptOutcome::Connected => {
                    // A newer start() supersedes this worker the moment
                    // it bumps the generation. A stale success must not
                    // publish events or mutate state: the newer worker
                    // owns the outcome now. The check runs under the
                    // workers lock (the same lock the generation
                    // bookkeeping lives under), so the read cannot
                    // straddle a supersession.
                    let still_current = {
                        let workers = self.workers.lock_recover();
                        workers.get(mac).is_some_and(|w| w.generation == generation)
                    };
                    if !still_current {
                        tracing::debug!(
                            "[RECONN] suppressing stale reconnect success for {mac}: \
                             superseded by a newer generation"
                        );
                        return;
                    }
                    // Adapter generation staleness: a pending Connect
                    // completing after an adapter OFF/ON cycle must not
                    // publish a reconnect success for the new generation.
                    if let (Some(power), Some(generation_at_attempt)) =
                        (&self.adapter_power, attempt_generation)
                    {
                        let snapshot = power.snapshot();
                        if snapshot.generation != generation_at_attempt
                            || !snapshot.state.is_ready()
                        {
                            tracing::warn!(
                                "[RECONN] stale reconnect success rejected for {mac}: \
                                 adapter generation changed {generation_at_attempt}->{} \
                                 state={} (event suppressed)",
                                snapshot.generation,
                                snapshot.state
                            );
                            // Do not count this as a connected outcome;
                            // suspend/resume on the new generation.
                            retry_now = snapshot.state.is_ready();
                            continue;
                        }
                    }
                    tracing::info!("[RECONN] reconnected {mac} ({name})");
                    let cb = self.on_reconnected.lock_recover().clone();
                    if let Some(cb) = cb {
                        cb(mac);
                    }
                    self.cleanup_owned(mac, generation);
                    return;
                }
                AttemptOutcome::Refused => {
                    // The pair gate refused (fail-closed): the attempt
                    // ends with no Connect issued.
                    failure_note = "pair gate refused";
                }
                AttemptOutcome::AdapterNotReady
                    if adapter_wait_total.as_secs_f64() < adapter_off_budget_s =>
                {
                    self.emit_timeline(
                        TimelineEvent::ReconnectAttemptFailed,
                        mac,
                        Some(attempt_no),
                        None,
                        TimelineSource::ReconnectWorker,
                        "adapter not ready (waiting for power; attempt not counted)",
                    );
                    tracing::info!(
                        "[RECONN] {mac}: the adapter is not ready; waiting for it to power on \
                         (this attempt is not counted)"
                    );
                    let started = std::time::Instant::now();
                    let powered = self
                        .transport
                        .wait_adapter_powered(wait_safety_slice_s, &|| {
                            stop.load(Ordering::Relaxed)
                        });
                    adapter_wait_total += started.elapsed();
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    // Powered: retry at once. Still off: wait again (the
                    // budget bounds the total — or the unbounded
                    // sentinel never does) — never a backoff step.
                    retry_now = powered;
                    continue;
                }
                AttemptOutcome::InProgress if in_progress_free < in_progress_free_max => {
                    in_progress_free += 1;
                    self.emit_timeline(
                        TimelineEvent::ReconnectAttemptFailed,
                        mac,
                        Some(attempt_no),
                        Some(1.0),
                        TimelineSource::ReconnectWorker,
                        &format!(
                            "earlier Connect still in flight (free retry \
                             {in_progress_free}/{in_progress_free_max})"
                        ),
                    );
                    tracing::debug!(
                        "[RECONN] {mac}: an earlier Connect is still in flight \
                         (free retry {in_progress_free}/{in_progress_free_max})"
                    );
                    match self.wait_pause_or_adapter(&stop, &waiter, 1.0) {
                        PauseOutcome::Stopped => break,
                        PauseOutcome::AdapterNotReady => {
                            retry_now = false;
                            continue;
                        }
                        PauseOutcome::Elapsed => {}
                    }
                    retry_now = true;
                    continue;
                }
                // The adapter-off budget / free retries are spent: from
                // here the failure counts like any other.
                AttemptOutcome::AdapterNotReady => {
                    failure_note = "adapter not ready (budget spent)";
                }
                AttemptOutcome::InProgress => {
                    failure_note = "earlier Connect still in flight (free retries spent)";
                }
                AttemptOutcome::Failed => {
                    in_progress_free = 0;
                    failure_note = "connect failed";
                }
            }
            attempts += 1;
            // R5: an attempt that failed against a device that was
            // not observed advertising is UNAVAILABLE, not a refusal:
            // widen the wait (x2, still capped by the policy max) so
            // the LE connection slot is not burned against a device
            // that is not there. A device that IS around (or was
            // refused) keeps the configured pace.
            let unavailable = self.transport.last_failure_not_available();
            delay = if unavailable {
                (policy.next_delay(delay, attempts) * 2.0).min(policy.max_delay_s)
            } else {
                policy.next_delay(delay, attempts)
            };
            self.emit_timeline(
                TimelineEvent::ReconnectAttemptFailed,
                mac,
                Some(attempts),
                Some(delay),
                TimelineSource::ReconnectWorker,
                failure_note,
            );
            if unavailable {
                tracing::debug!(
                    "[RECONN] {mac} not observed advertising; next attempt in {delay:.1}s"
                );
            }
        }
        tracing::debug!("[RECONN] worker for {mac} ending (cancelled or device removed)");
        self.cleanup_owned(mac, generation);
    }

    /// One attempt (`_reconnect_attempt`): the pair gate once, then
    /// the inner Connect retries.
    fn reconnect_attempt(
        &self,
        mac: &str,
        stop: &Arc<AtomicBool>,
        waiter: &Arc<Waiter>,
    ) -> AttemptOutcome {
        if !self.adapter_ready() {
            return AttemptOutcome::AdapterNotReady;
        }
        // R5: re-find the device's CURRENT address before connecting
        // (an aid whose RPA rotated during the outage is not at the
        // stored address; connecting it would only burn the LE
        // slot). The transport decides what "re-find" means (the
        // manager's monitor: a scan observation, the R2 advert, or
        // the BlueZ object path); the default keeps the pre-R5
        // stored-address behavior.
        let (current, observed) = self.transport.find_current_address(mac);
        if current != mac {
            tracing::info!("[RECONN] {mac} was re-found at its current address {current}");
        }
        if !observed {
            tracing::debug!(
                "[RECONN] {mac} was not observed nearby; attempting the known address anyway"
            );
        }
        // The secondary reconnection worker is a normal connection
        // path and cannot bypass the pair-before-connect prerequisite.
        if !self.pair_gate.gate(&current) {
            tracing::info!(
                "[RECONN] reconnect to {mac} withheld: pair-before-connect did not \
                 establish a paired/bonded state"
            );
            return AttemptOutcome::Refused;
        }
        let mut last_kind: Option<ConnectFailureKind> = None;
        for retry in 0..self.backoff.retry_attempts.max(1) {
            if stop.load(Ordering::Relaxed) {
                return AttemptOutcome::Failed; // cancelled: no further connect attempts
            }
            if !self.adapter_ready() {
                return AttemptOutcome::AdapterNotReady;
            }
            let kind = match self
                .transport
                .try_connect_outcome_cancellable(&current, &|| stop.load(Ordering::Relaxed))
            {
                ConnectAttempt::Connected => return AttemptOutcome::Connected,
                // The adapter, not the device: stop immediately, the
                // worker waits for power instead of retrying into it.
                ConnectAttempt::Failed(ConnectFailureKind::NotReady) => {
                    return AttemptOutcome::AdapterNotReady;
                }
                ConnectAttempt::Failed(kind) => kind,
            };
            last_kind = Some(kind);
            if retry + 1 < self.backoff.retry_attempts.max(1) {
                let pause = match retry_wait(kind, self.backoff.retry_delay_s, retry + 1) {
                    RetryWait::Delay(d) => d,
                    RetryWait::AdapterPower => self.backoff.retry_delay_s,
                };
                match self.wait_pause_or_adapter(stop, waiter, pause) {
                    PauseOutcome::Stopped => return AttemptOutcome::Failed,
                    PauseOutcome::AdapterNotReady => return AttemptOutcome::AdapterNotReady,
                    PauseOutcome::Elapsed => {}
                }
            }
        }
        if last_kind == Some(ConnectFailureKind::InProgress) {
            return AttemptOutcome::InProgress;
        }
        AttemptOutcome::Failed
    }

    /// The ownership-gated finally (`finally` in the Python): only the
    /// current generation's worker removes its own bookkeeping.
    fn cleanup_owned(&self, mac: &str, generation: u64) {
        let mut workers = self.workers.lock_recover();
        if workers.get(mac).is_some_and(|w| w.generation == generation) {
            workers.remove(mac);
            // The device's poke timestamp follows its worker out: the
            // rate-limit bookkeeping must not outlive the tracking it
            // throttles (repeated discovery cycles would otherwise
            // grow the map without bound).
            self.poke_last
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(mac);
        }
    }
}
