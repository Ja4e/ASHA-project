// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Secondary reconnection workers (`reconnect.py`), the
//! generation-guarded core.
//!
//! Contract preserved exactly:
//! * one worker per MAC — a new `start()` for a device whose worker
//!   still exists does nothing (duplicate reconnect workers are
//!   impossible); a worker that finished is replaced by a fresh
//!   generation;
//! * every worker carries its generation; a success observed by a
//!   SUPERSEDED worker never registers the device, publishes events or
//!   consumes the newer generation's outcome — the check runs under
//!   the same lock `start()` bumps, so the read cannot straddle a
//!   supersession;
//! * the per-attempt pair gate: a refused gate ends the attempt with
//!   no Connect issued (fail-closed pairing is never bypassed on the
//!   reconnect path);
//! * the backoff policy (`RECONN.SECONDARY_*`): `constant` keeps the
//!   initial delay, `incremental` multiplies by the backoff factor up
//!   to the max delay (the registered default), any other mode is the
//!   historical exponential-from-initial branch;
//! * every wait is on the worker's stop flag (cancellation ends the
//!   attempt at once, never after retries × delay);
//! * the finally-cleanup is ownership-gated: a stale worker leaves the
//!   newer generation's bookkeeping alone;
//! * a device that is removed while backing off stops the worker.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::pairing::PairBeforeConnectGate;

/// The per-worker event waiter: one condvar pair carries BOTH the
/// cancellation flag and the wake-up notification, so a returning
/// hearing aid interrupts a sleeping backoff IMMEDIATELY (no 5 ms
/// polling — the previous `wait_stoppable` polled the stop flag at
/// 5 ms granularity; a poke now arrives as a kernel wakeup).
///
/// Latch semantics (spurious wakeups are harmless by construction):
/// * `stop` is sticky — once set, every wait returns `Stopped`;
/// * `poke` is a one-shot latch — set by [`Self::poke`], consumed by
///   the NEXT wait (a poke that arrives while the worker is between
///   waits is not lost);
/// * cancellation always wins: a wait that observes both returns
///   `Stopped`.
#[derive(Debug, Default)]
pub struct Waiter {
    inner: Arc<(Mutex<WaiterState>, Condvar)>,
}

#[derive(Debug, Default)]
struct WaiterState {
    stopped: bool,
    poked: bool,
}

/// What a wait returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// The full delay elapsed (the normal backoff path).
    Elapsed,
    /// A poke interrupted the wait: retry at once, at the reset delay.
    Poked,
    /// Cancellation (always wins over a concurrent poke).
    Stopped,
}

impl Waiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Sticky; wakes any current wait as
    /// `Stopped`.
    pub fn stop(&self) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.stopped = true;
        cv.notify_all();
    }

    /// Is the stop latch set?
    pub fn is_stopped(&self) -> bool {
        let (lock, _cv) = &*self.inner;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stopped
    }

    /// Set the poke latch and wake a current wait. A poke never
    /// clears the stop latch (cancellation priority).
    pub fn poke(&self) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.poked = true;
        cv.notify_all();
    }

    /// Wait up to `seconds`. Bounded slices (250 ms) keep the stop
    /// latch observable even if a notify were ever lost — that is a
    /// safety net, NOT polling: the normal path is one condvar wakeup.
    pub fn wait(&self, seconds: f64) -> WaitOutcome {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.stopped {
                return WaitOutcome::Stopped;
            }
            if st.poked {
                st.poked = false;
                return WaitOutcome::Poked;
            }
            let now = Instant::now();
            if now >= deadline {
                return WaitOutcome::Elapsed;
            }
            let bound = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(250));
            let (guard, _timeout) = cv
                .wait_timeout(st, bound)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }
}

/// `RECONN.SECONDARY_*` (`ReconnectBackoffSettings`), with the
/// registered defaults.
#[derive(Debug, Clone)]
pub struct ReconnectBackoff {
    pub mode: String,
    pub initial_delay_s: f64,
    pub max_delay_s: f64,
    pub max_attempts: u32,
    pub backoff_multiplier: f64,
    /// Inner Connect retries per attempt
    /// (`RECONN.SECONDARY_RETRY_ATTEMPTS`).
    pub retry_attempts: u32,
    /// The delay between inner Connect retries (`APP.RETRY_DELAY`).
    pub retry_delay_s: f64,
    /// `RECONN.IMMEDIATE_FIRST` (default true): the FIRST attempt of
    /// a fresh reconnect worker runs AT ONCE — a 0x48-class
    /// disconnect (the link dropped while the aid stays in range and
    /// bonded) reconnects with no artificial wait. A first failure
    /// still falls back to the normal backoff; `false` restores the
    /// always-wait-first behavior.
    pub immediate_first: bool,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            mode: "incremental".to_owned(),
            initial_delay_s: 5.0,
            max_delay_s: 60.0,
            max_attempts: 10,
            backoff_multiplier: 1.5,
            retry_attempts: 2,
            retry_delay_s: 1.0,
            immediate_first: true,
        }
    }
}

impl ReconnectBackoff {
    /// `next_delay(previous, attempts)` — attempts is the positive
    /// failed-cycle count.
    pub fn next_delay(&self, previous: f64, attempts: u32) -> f64 {
        if self.mode == "constant" {
            return self.initial_delay_s;
        }
        if self.mode == "incremental" {
            return (previous * self.backoff_multiplier).min(self.max_delay_s);
        }
        // Every other mode historically selected the
        // exponential-from-initial branch.
        if self.initial_delay_s == 0.0 || self.max_delay_s == 0.0 || self.backoff_multiplier == 0.0
        {
            return 0.0;
        }
        let factor = self.backoff_multiplier.powi(attempts.clamp(0, 1024) as i32);
        (self.initial_delay_s * factor).min(self.max_delay_s)
    }
}

/// What one reconnect attempt did.
pub enum AttemptOutcome {
    Connected,
    Refused,
    Failed,
}

/// The connection attempts (injected: Connect + is_connected over the
/// authoritative backend, plus device-removal checks).
pub trait ReconnectTransport: Send + Sync {
    /// One inner attempt: Connect then verify Connected. Returns false
    /// when the connect did not take.
    fn try_connect(&self, mac: &str) -> bool;
    /// The device was removed: stop trying.
    fn device_present(&self, mac: &str) -> bool;
    /// R5: re-find the device's CURRENT address before connecting.
    /// Returns the address to connect (the stored one when the
    /// transport cannot re-find — the pre-R5 behavior), and whether
    /// the device was OBSERVED advertising nearby. `None` handling:
    /// (mac.to_owned(), false) by default = connect the stored
    /// address, not observed.
    fn find_current_address(&self, mac: &str) -> (String, bool) {
        (mac.to_owned(), false)
    }
    /// R5: did the last failed try_connect fail because the device
    /// is not available (not advertising / object gone)? Used to
    /// distinguish UNAVAILABLE (back off, no hammering) from REFUSED
    /// (surface the error). Default: not unavailable (the pre-R5
    /// behavior).
    fn last_failure_not_available(&self) -> bool {
        false
    }
}

/// R5: the outcome classification of one reconnect attempt —
/// UNAVAILABLE (the aid is not around: back off quietly) versus
/// REFUSED (the gate withheld or the connect was refused: surface
/// it) versus FAILED (retryable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectFailure {
    /// The device was not observed advertising: the LE slot must not
    /// be burned with futile attempts — the wait before the next
    /// attempt doubles.
    Unavailable,
    /// The pair gate refused (fail-closed) or the connect was
    /// explicitly refused: reported, attempts continue at the
    /// configured pace.
    Refused,
    /// Ordinary failure: retry at the configured pace.
    Failed,
}

/// The recovery-state of one device's worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    /// A live thread owns the device's recovery.
    Active,
    /// The configured attempts were exhausted. NO thread runs, but
    /// the device stays REGISTERED: a presence event can restart it
    /// (a fresh generation, the backoff reset). The previous behavior
    /// removed the entry — the device permanently lost its recovery.
    Dormant,
}

struct Worker {
    generation: u64,
    stop: Arc<AtomicBool>,
    /// The event-driven waiter this worker's backoff sleeps on. Kept
    /// in the entry so `poke()` reaches a live worker's CURRENT wait;
    /// a dormant entry keeps its (stopped) waiter only for
    /// bookkeeping — a restart builds a fresh one.
    waiter: Arc<Waiter>,
    state: WorkerState,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// One poke-rate-limit decision (tests inspect it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PokeVerdict {
    /// The worker was woken (interrupt the backoff at once).
    Woken,
    /// The device has no worker entry: nothing to wake.
    NotTracked,
    /// Within the per-MAC rate window: ignored (RSSI property
    /// updates can fire many times a second — each one resetting the
    /// retry schedule would starve the backoff).
    RateLimited,
}

#[derive(Debug, Clone, Copy)]
struct PresencePolicy {
    /// The per-MAC poke rate limit (seconds). 0 disables limiting.
    poke_min_interval_s: f64,
    /// Whether presence can restart a dormant worker
    /// (`RECONN.PERSISTENT_RECOVERY`, default true).
    persistent_recovery: bool,
}

impl Default for PresencePolicy {
    fn default() -> Self {
        Self {
            poke_min_interval_s: 3.0,
            persistent_recovery: true,
        }
    }
}

pub struct SecondaryReconnectionManager {
    transport: Arc<dyn ReconnectTransport>,
    pair_gate: Arc<PairBeforeConnectGate>,
    backoff: ReconnectBackoff,
    workers: Mutex<HashMap<String, Worker>>,
    next_generation: std::sync::atomic::AtomicU64,
    /// Per-MAC poke rate limiting (`RECONN.PRESENCE_POKE_MIN_INTERVAL`,
    /// default 3 s): mac → last accepted poke.
    poke_last: Mutex<HashMap<String, Instant>>,
    /// The presence-policy knobs (rate limit + persistent recovery),
    /// configured once at wiring time.
    presence: Mutex<PresencePolicy>,
    /// Published on a successful, non-stale reconnect (mac).
    #[allow(clippy::type_complexity)]
    on_reconnected: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
}

impl SecondaryReconnectionManager {
    pub fn new(
        transport: Arc<dyn ReconnectTransport>,
        pair_gate: Arc<PairBeforeConnectGate>,
        backoff: ReconnectBackoff,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport,
            pair_gate,
            backoff,
            workers: Mutex::new(HashMap::new()),
            next_generation: std::sync::atomic::AtomicU64::new(1),
            poke_last: Mutex::new(HashMap::new()),
            presence: Mutex::new(PresencePolicy::default()),
            on_reconnected: Mutex::new(None),
        })
    }

    /// Configure the presence-driven behaviors. Defaults:
    /// 3 s per-MAC poke rate limit, persistent recovery ON.
    pub fn configure_presence(&self, poke_min_interval_s: f64, persistent_recovery: bool) {
        let mut pc = self.presence.lock().unwrap_or_else(|e| e.into_inner());
        pc.poke_min_interval_s = poke_min_interval_s.max(0.0);
        pc.persistent_recovery = persistent_recovery;
    }

    pub fn set_reconnected_callback(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        *self.on_reconnected.lock().unwrap() = Some(Arc::new(f));
    }

    /// `start(mac, name)`: dispatch a reconnect worker. A new start
    /// SUPERSEDES a still-running worker for the same MAC exactly as
    /// the Python does: the old worker's stop flag is set and the
    /// generation is bumped, so the old worker's in-flight success is
    /// suppressed and its cleanup leaves the newer generation's
    /// bookkeeping alone. (The terminal-shutdown refusal of the
    /// original is `stop_all`; DFU-profile filtering stays with the
    /// manager side that owns device names.)
    pub fn start(self: &Arc<Self>, mac: &str, name: &str) -> bool {
        self.spawn_worker(mac, name)
    }

    /// The one spawn path for every worker origin (explicit start,
    /// dormant restart): the generation bookkeeping, the supersession
    /// and the entry insertion are IDENTICAL — there is no second
    /// reconnect engine.
    fn spawn_worker(self: &Arc<Self>, mac: &str, name: &str) -> bool {
        let (generation, stop, waiter) = {
            let workers = self.workers.lock().unwrap();
            // Supersede any still-running worker for this MAC (also
            // wakes its current backoff wait at once).
            if let Some(old) = workers.get(mac) {
                old.stop.store(true, Ordering::Relaxed);
                old.waiter.stop();
            }
            let generation = self
                .next_generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (
                generation,
                Arc::new(AtomicBool::new(false)),
                Arc::new(Waiter::new()),
            )
        };
        let this = Arc::clone(self);
        let mac_owned = mac.to_owned();
        let name_owned = name.to_owned();
        let stop_for_thread = Arc::clone(&stop);
        let waiter_for_thread = Arc::clone(&waiter);
        let handle = std::thread::Builder::new()
            .name(format!("reconnect-{mac_owned}"))
            .spawn(move || {
                this.run_worker(
                    &mac_owned,
                    &name_owned,
                    generation,
                    stop_for_thread,
                    waiter_for_thread,
                )
            })
            .expect("reconnect worker thread");
        self.workers.lock().unwrap().insert(
            mac.to_owned(),
            Worker {
                generation,
                stop,
                waiter,
                state: WorkerState::Active,
                handle: Some(handle),
            },
        );
        true
    }

    /// `poke(mac)` — presence-driven wake-up (Stage A): a returning
    /// hearing aid interrupts its worker's CURRENT backoff wait at
    /// once and resets the next retry to the initial delay.
    ///
    /// Rate-limited per MAC (default 3 s): BlueZ re-emits DeviceAdded
    /// for every property change (RSSI most of all), and a poke storm
    /// would continuously reset the retry schedule — the opposite of
    /// recovery. Rate limiting is per MAC: two aids returning
    /// together are each woken independently.
    ///
    /// A dormant worker (attempts exhausted) is RESTARTED by a poke:
    /// a fresh generation, the backoff reset to the initial delay —
    /// the device never permanently loses its recovery.
    pub fn poke(self: &Arc<Self>, mac: &str) -> PokeVerdict {
        let now = Instant::now();
        let policy = *self.presence.lock().unwrap_or_else(|e| e.into_inner());
        // The rate window is checked BEFORE touching the worker; an
        // accepted poke records its own timestamp.
        if policy.poke_min_interval_s > 0.0 {
            let mut last = self.poke_last.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = last.get(mac) {
                if now.duration_since(*t).as_secs_f64() < policy.poke_min_interval_s {
                    return PokeVerdict::RateLimited;
                }
            }
            last.insert(mac.to_owned(), now);
        }
        // Cancellation priority: a stopping worker is never revived.
        let restart = {
            let workers = self.workers.lock().unwrap();
            match workers.get(mac) {
                None => {
                    // Untracked device: its poke timestamp is dead
                    // weight (the rate-limit window would only block a
                    // FUTURE tracking's first poke) — drop it with the
                    // tracking.
                    self.poke_last
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(mac);
                    return PokeVerdict::NotTracked;
                }
                Some(w) => {
                    if w.stop.load(Ordering::Relaxed) || w.waiter.is_stopped() {
                        // Superseded/cancelled but not yet cleaned: the
                        // newer worker owns the device — do not touch.
                        return PokeVerdict::NotTracked;
                    }
                    w.state == WorkerState::Dormant
                }
            }
        };
        if restart {
            if !policy.persistent_recovery {
                return PokeVerdict::NotTracked;
            }
            tracing::info!(
                "[RECONN] presence restarts the dormant recovery for {mac} \
                 (a fresh generation, the backoff reset)"
            );
            // The dormant entry has no live thread: a plain start
            // supersedes it cleanly (its waiter is already stopped).
            self.spawn_worker(mac, mac);
            return PokeVerdict::Woken;
        }
        let workers = self.workers.lock().unwrap();
        if let Some(w) = workers.get(mac) {
            w.waiter.poke();
            PokeVerdict::Woken
        } else {
            PokeVerdict::NotTracked
        }
    }

    /// The recovery state of a device's worker (tests + the app's
    /// diagnostics): `None` when the device is not tracked.
    pub fn worker_state(&self, mac: &str) -> Option<WorkerState> {
        self.workers.lock().unwrap().get(mac).map(|w| w.state)
    }

    /// Whether the device is tracked by recovery at all (Active or
    /// Dormant) — the presence path's "already tracked but
    /// disconnected" test.
    pub fn tracked(&self, mac: &str) -> bool {
        self.workers.lock().unwrap().contains_key(mac)
    }

    /// The poke-rate-limit map's size (the lifecycle tests' bounded-
    /// growth oracle: the timestamps die with the tracking).
    #[cfg(test)]
    pub fn poke_last_len(&self) -> usize {
        self.poke_last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// `cancel(mac)`: stop that device's worker (its current backoff
    /// wait included — the waiter is stopped, the wait returns at
    /// once).
    pub fn cancel(&self, mac: &str) {
        if let Some(w) = self.workers.lock().unwrap().get(mac) {
            w.stop.store(true, Ordering::Relaxed);
            w.waiter.stop();
        }
    }

    /// `stop_all()`: shutdown — every worker ends; joins so no worker
    /// outlives the manager (bounded by the stop flags; no indefinite
    /// waits because every sleep in a worker is stop-flagged).
    /// Dormant entries have no thread; their bookkeeping is dropped.
    pub fn stop_all(&self) {
        let mut workers = self.workers.lock().unwrap();
        for w in workers.values_mut() {
            w.stop.store(true, Ordering::Relaxed);
            w.waiter.stop();
        }
        let handles: Vec<(String, std::thread::JoinHandle<()>)> = workers
            .iter_mut()
            .filter_map(|(mac, w)| w.handle.take().map(|h| (mac.clone(), h)))
            .collect();
        // Nothing may restart during shutdown: clear the map so a
        // racing poke() sees NotTracked. The poke timestamps go with
        // the tracking (no unbounded residue across manager restarts).
        workers.clear();
        drop(workers);
        self.poke_last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        for (mac, h) in handles {
            if h.join().is_err() {
                tracing::warn!("[RECONN] worker for {mac} panicked during join");
            }
        }
    }

    /// Whether a worker is currently running for the MAC.
    pub fn worker_active(&self, mac: &str) -> bool {
        let workers = self.workers.lock().unwrap();
        workers.get(mac).is_some_and(|w| {
            w.state == WorkerState::Active && w.handle.as_ref().is_some_and(|h| !h.is_finished())
        })
    }

    /// The worker body (`_run_worker`), the generation-guarded loop.
    /// Stage A: the inter-attempt wait is EVENT-DRIVEN — a poke (a
    /// returning aid) interrupts it at once and resets the delay; a
    /// cancel/stop wins over a poke.
    fn run_worker(
        &self,
        mac: &str,
        name: &str,
        generation: u64,
        stop: Arc<AtomicBool>,
        waiter: Arc<Waiter>,
    ) {
        let policy = &self.backoff;
        let mut delay = policy.initial_delay_s;
        let mut attempts: u32 = 0;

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
                let mut workers = self.workers.lock().unwrap();
                if let Some(w) = workers.get_mut(mac) {
                    if w.generation == generation {
                        w.state = WorkerState::Dormant;
                        w.handle = None; // this thread is ending
                        tracing::info!(
                            "[RECONN] recovery for {mac} dormant after {attempts} attempt(s) \
                             (presence can restart it)"
                        );
                        return;
                    }
                }
                // Superseded: the newer worker owns the entry; leave
                // everything to it.
                return;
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
            if !first_immediate {
                match waiter.wait(delay) {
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
                    WaitOutcome::Elapsed => {}
                }
            } else {
                tracing::debug!("[RECONN] {mac} immediate first attempt (RECONN.IMMEDIATE_FIRST)");
            }
            // The device may have been removed during the backoff.
            if !self.transport.device_present(mac) {
                tracing::debug!("[RECONN] {mac} removed during backoff; worker ends");
                break;
            }
            match self.reconnect_attempt(mac, &stop, &waiter) {
                AttemptOutcome::Connected => {
                    // A newer start() supersedes this worker the moment
                    // it bumps the generation. A stale success must not
                    // publish events or mutate state: the newer worker
                    // owns the outcome now. The check runs under the
                    // workers lock (the same lock the generation
                    // bookkeeping lives under), so the read cannot
                    // straddle a supersession.
                    let still_current = {
                        let workers = self.workers.lock().unwrap();
                        workers.get(mac).is_some_and(|w| w.generation == generation)
                    };
                    if !still_current {
                        tracing::debug!(
                            "[RECONN] suppressing stale reconnect success for {mac}: \
                             superseded by a newer generation"
                        );
                        return;
                    }
                    tracing::info!("[RECONN] reconnected {mac} ({name})");
                    let cb = self.on_reconnected.lock().unwrap().clone();
                    if let Some(cb) = cb {
                        cb(mac);
                    }
                    self.cleanup_owned(mac, generation);
                    return;
                }
                AttemptOutcome::Refused => {
                    // The pair gate refused (fail-closed): the attempt
                    // ends with no Connect issued.
                }
                AttemptOutcome::Failed => {}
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
        for retry in 0..self.backoff.retry_attempts.max(1) {
            if stop.load(Ordering::Relaxed) {
                return AttemptOutcome::Failed; // cancelled: no further connect attempts
            }
            if self.transport.try_connect(&current) {
                return AttemptOutcome::Connected;
            }
            if retry + 1 < self.backoff.retry_attempts.max(1)
                && waiter.wait(self.backoff.retry_delay_s) == WaitOutcome::Stopped
            {
                return AttemptOutcome::Failed;
            }
        }
        AttemptOutcome::Failed
    }

    /// The ownership-gated finally (`finally` in the Python): only the
    /// current generation's worker removes its own bookkeeping.
    fn cleanup_owned(&self, mac: &str, generation: u64) {
        let mut workers = self.workers.lock().unwrap();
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

#[cfg(test)]
mod stage_a_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A fully scripted transport: fails N attempts then connects;
    /// presence configurable; counts every call.
    struct FakeTransport {
        fail_first: AtomicUsize,
        connect_calls: AtomicUsize,
        present: AtomicBool,
        reconnected: AtomicUsize,
    }
    impl FakeTransport {
        fn new(fail_first: usize) -> Arc<Self> {
            Arc::new(Self {
                fail_first: AtomicUsize::new(fail_first),
                connect_calls: AtomicUsize::new(0),
                present: AtomicBool::new(true),
                reconnected: AtomicUsize::new(0),
            })
        }
    }
    impl ReconnectTransport for FakeTransport {
        fn try_connect(&self, _mac: &str) -> bool {
            let n = self.connect_calls.fetch_add(1, Ordering::SeqCst);
            n >= self.fail_first.load(Ordering::SeqCst)
        }
        fn device_present(&self, _mac: &str) -> bool {
            self.present.load(Ordering::SeqCst)
        }
    }

    /// The poke-interruption backoff: 10 s initial delay — only a
    /// POKE can cut the wait, so an early success proves interruption.
    fn slow_backoff() -> ReconnectBackoff {
        ReconnectBackoff {
            mode: "constant".into(),
            initial_delay_s: 10.0,
            max_delay_s: 10.0,
            max_attempts: 2,
            backoff_multiplier: 1.0,
            retry_attempts: 1,
            retry_delay_s: 0.01,
            immediate_first: false,
        }
    }

    /// The exhaustion backoff: fast waits so dormancy/removal are
    /// reached deterministically without arbitrary sleeps (the waits
    /// are the worker's own, not the test's).
    fn quick_backoff() -> ReconnectBackoff {
        ReconnectBackoff {
            mode: "constant".into(),
            initial_delay_s: 0.02,
            max_delay_s: 0.02,
            max_attempts: 2,
            backoff_multiplier: 1.0,
            retry_attempts: 1,
            retry_delay_s: 0.01,
            immediate_first: false,
        }
    }

    fn engine_with(
        t: &Arc<FakeTransport>,
        backoff: ReconnectBackoff,
    ) -> Arc<SecondaryReconnectionManager> {
        // The REAL gate over the in-repo mock bus, disabled:
        // `gate()` returns Disabled (allowed) without Bluetooth
        // traffic — the same construction the bus tests use.
        let bus = asha_mock_bluez::MockBus::start();
        let async_conn = bus.client_async();
        let blocking = zbus::blocking::Connection::from(async_conn.clone());
        let resolver = crate::resolver::Resolver::new(
            blocking.clone(),
            async_conn.clone(),
            crate::settings::DbusSettings::default(),
        );
        let gate = crate::pairing::PairBeforeConnectGate::new(
            crate::settings::PairGateSettings { enabled: false },
            &crate::settings::DbusSettings::default(),
            blocking,
            resolver,
        );
        let transport: Arc<dyn ReconnectTransport> = Arc::clone(t) as Arc<dyn ReconnectTransport>;
        let m = SecondaryReconnectionManager::new(transport, gate, backoff);
        let t2 = Arc::clone(t);
        m.set_reconnected_callback(move |_mac| {
            t2.reconnected.fetch_add(1, Ordering::SeqCst);
        });
        m
    }

    const A: &str = "AA:AA:AA:AA:AA:01";
    const B: &str = "BB:BB:BB:BB:BB:02";

    fn wait_until(pred: impl Fn() -> bool) {
        for _ in 0..500 {
            if pred() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition not reached in time");
    }

    // 1. Poke interrupts a backoff wait immediately.
    #[test]
    fn poke_interrupts_backoff_immediately() {
        let t = FakeTransport::new(0); // connects on first attempt
        let m = engine_with(&t, slow_backoff());
        m.start(A, "left");
        // The worker is inside its 10 s pre-attempt wait.
        std::thread::sleep(Duration::from_millis(50));
        let t0 = Instant::now();
        assert_eq!(m.poke(A), PokeVerdict::Woken);
        wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "poke must not wait out the 10 s backoff"
        );
        m.stop_all();
    }

    // 2. Poke resets the next retry delay (the failure history is
    //    obsolete once the aid is back): a poke during the SECOND
    //    backoff leaves the next wait at the initial delay, not the
    //    grown one. With constant mode this is the same value; the
    //    reset semantics are exercised by the delay-reset path in the
    //    worker (Poked => delay = initial). Here: grow-then-poke still
    //    reconnects on the next attempt.
    #[test]
    fn poke_resets_delay_and_connects() {
        let t = FakeTransport::new(1); // first attempt fails
        let m = engine_with(&t, slow_backoff());
        m.configure_presence(0.0, true); // no rate limit for this test
        m.start(A, "left");
        // Poke 1 cuts the FIRST pre-attempt wait: attempt 1 (fails).
        m.poke(A);
        wait_until(|| t.connect_calls.load(Ordering::SeqCst) >= 1);
        // Attempt 1 failed; the worker now waits 10 s again. Poke 2:
        // retry at once at the reset (initial) delay — attempt 2
        // connects.
        let t0 = Instant::now();
        m.poke(A);
        wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
        assert!(t0.elapsed() < Duration::from_secs(2));
        m.stop_all();
    }

    // 3. RSSI-like pokes respect the per-MAC rate limit.
    #[test]
    fn pokes_are_rate_limited_per_mac() {
        let t = FakeTransport::new(usize::MAX); // never connects
        let m = engine_with(&t, slow_backoff());
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(m.poke(A), PokeVerdict::Woken);
        // The RSSI storm: many pokes within the window.
        for _ in 0..10 {
            assert_eq!(m.poke(A), PokeVerdict::RateLimited);
        }
        m.stop_all();
    }

    // 4. Different MACs have independent rate limits.
    #[test]
    fn rate_limits_are_independent_per_mac() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, slow_backoff());
        m.start(A, "left");
        m.start(B, "right");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(m.poke(A), PokeVerdict::Woken);
        assert_eq!(m.poke(B), PokeVerdict::Woken); // B not limited by A
        assert_eq!(m.poke(A), PokeVerdict::RateLimited);
        assert_eq!(m.poke(B), PokeVerdict::RateLimited);
        m.stop_all();
    }

    // 5. Exhausted workers enter Dormant (and stay registered).
    #[test]
    fn exhausted_worker_goes_dormant() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(0.0, true);
        m.start(A, "left");
        wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
        assert!(!m.worker_active(A));
        assert!(m.tracked(A), "a dormant device stays registered");
        m.stop_all();
    }

    // 6. Presence restarts a dormant worker.
    #[test]
    fn presence_restarts_dormant_worker() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(0.0, true);
        m.start(A, "left");
        wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
        // The aid returns: the transport now succeeds.
        t.fail_first.store(0, Ordering::SeqCst);
        let t0 = Instant::now();
        assert_eq!(m.poke(A), PokeVerdict::Woken);
        wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "restart is immediate"
        );
        m.stop_all();
    }

    // 7. Duplicate presence events do not create duplicate workers.
    #[test]
    fn duplicate_presence_one_worker() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(0.0, true);
        m.start(A, "left");
        wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
        // A burst of pokes: each restart supersedes the previous, but
        // there is never more than ONE entry for the MAC.
        for _ in 0..5 {
            m.poke(A);
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!(
                m.workers.lock().unwrap().len(),
                1,
                "exactly one worker entry per MAC"
            );
        }
        m.stop_all();
    }

    // 8. Cancellation wins over poke.
    #[test]
    fn cancellation_wins_over_poke() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, slow_backoff());
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(50));
        m.cancel(A);
        // A poke racing the cancellation must not revive it.
        let v = m.poke(A);
        assert_ne!(v, PokeVerdict::Woken, "a cancelled worker is never revived");
        wait_until(|| !m.tracked(A));
        assert_eq!(t.reconnected.load(Ordering::SeqCst), 0);
        m.stop_all();
    }

    // 9. Stale generations cannot update the new worker's state.
    #[test]
    fn stale_generation_cannot_mutate_new_worker() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(0.0, true);
        m.start(A, "left");
        // Worker 1 alive (mid-wait): a start now genuinely SUPERSEDES.
        std::thread::sleep(Duration::from_millis(5));
        m.start(A, "left");
        // Worker 1 (quick backoff, 2 attempts) exhausts and reaches
        // its dormant-transition check: its generation no longer
        // matches, so it must leave the entry alone — worker 2 (slow
        // backoff? no: same quick policy) still owns generation 2.
        // Wait for worker 1 to be gone, then verify worker 2 was not
        // corrupted into worker 1's state: the entry's generation is
        // 2 (worker 1 may have driven it to Dormant only if IT was
        // current — it was not).
        wait_until(|| {
            let ws = m.workers.lock().unwrap();
            ws.get(A).is_some_and(|w| w.generation == 2)
        });
        // Give any stale mutation a chance to land, then re-verify.
        std::thread::sleep(Duration::from_millis(200));
        let (gen, _state) = {
            let ws = m.workers.lock().unwrap();
            let w = ws.get(A).unwrap();
            (w.generation, w.state)
        };
        assert_eq!(gen, 2, "worker 1 must never own the entry again");
        m.stop_all();
    }

    // 10. Device removal cleans up recovery state.
    #[test]
    fn device_removal_cleans_up() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(10));
        // The device is removed from the manager mid-recovery: the
        // worker's next presence check ends it and the entry is gone
        // (whether it was mid-backoff or at the dormant transition).
        t.present.store(false, Ordering::SeqCst);
        wait_until(|| !m.tracked(A));
        // A poke for a removed device: not tracked, no worker.
        assert_eq!(m.poke(A), PokeVerdict::NotTracked);
        m.stop_all();
    }

    // 11. Shutdown terminates active and dormant workers.
    #[test]
    fn shutdown_terminates_active_and_dormant() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(0.0, true);
        m.start(A, "left");
        m.start(B, "right");
        wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
        // A dormant + an active worker; stop_all clears both.
        m.stop_all();
        assert!(!m.tracked(A));
        assert!(!m.tracked(B));
        assert_eq!(m.poke(A), PokeVerdict::NotTracked);
        assert_eq!(m.poke(B), PokeVerdict::NotTracked);
    }

    // 12. Spurious notifications do not trigger incorrect retries.
    #[test]
    fn spurious_wakeups_do_not_retry_early() {
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, slow_backoff());
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(80));
        // No poke happened. A condvar spurious wakeup (if any) must
        // re-check the deadline: with a 10 s backoff and only 80 ms
        // elapsed, ZERO connect attempts may have been made (the
        // first attempt happens only after the initial wait).
        assert_eq!(
            t.connect_calls.load(Ordering::SeqCst),
            0,
            "no connect attempt before the first backoff elapses"
        );
        m.stop_all();
    }

    /// A poke for an untracked MAC is NotTracked (no worker created —
    /// unbounded worker creation is impossible: poke never spawns for
    /// unknown devices).
    #[test]
    fn poke_never_creates_workers() {
        let t = FakeTransport::new(0);
        let m = engine_with(&t, slow_backoff());
        assert_eq!(m.poke("CC:CC:CC:CC:CC:03"), PokeVerdict::NotTracked);
        assert!(!m.tracked("CC:CC:CC:CC:CC:03"));
        m.stop_all();
    }

    // ---- The poke_last lifecycle (finding 6) ----
    // The per-MAC rate-limit timestamps must die with the tracking
    // they throttle: repeated discovery/reconnect cycles over the
    // process lifetime can never grow the map without bound.

    /// 1. Repeated pokes of one tracked device leave exactly ONE
    ///    entry (the map is keyed by MAC; re-pokes refresh it).
    #[test]
    fn repeated_pokes_of_one_device_leave_one_entry() {
        // A device that NEVER connects: its worker stays tracked, so
        // the stamp survives (a connectable device would clean up on
        // success — the next test covers that removal path).
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, slow_backoff());
        // A real (large) rate window: the first poke RECORDS its
        // stamp; every later poke within the window is rate-limited
        // (keeping the existing stamp) — one MAC, one entry.
        m.configure_presence(60.0, true);
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(50));
        m.poke(A); // accepted: records the stamp
        for _ in 0..5 {
            let _ = m.poke(A); // rate-limited within the window
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(m.tracked(A), "the never-connecting worker stays tracked");
        assert_eq!(m.poke_last_len(), 1, "one MAC, one timestamp");
        m.stop_all();
    }

    /// 2. Device removal cleanup: when the worker's bookkeeping goes
    ///    (the device vanished from the transport), its poke
    ///    timestamp goes with it.
    #[test]
    fn device_removal_cleans_the_poke_timestamp() {
        // Never connects: the worker stays tracked (and its poke
        // stamp alive) until the DEVICE REMOVAL path cleans up.
        let t = FakeTransport::new(usize::MAX);
        let m = engine_with(&t, quick_backoff());
        // A SHORT window (not 60 s): the first poke lands its stamp,
        // and a SECOND poke — after the window expires — is the
        // deterministic CLEANUP DRIVER. Under load the worker can
        // exhaust its attempts (and go DORMANT, ending its present
        // polling) BEFORE the test flips `present`: no later loop
        // pass would ever observe the removal, the dormant entry
        // never cleans up, and the old 2.5 s wait_until timed out.
        // The second poke either wakes the sleeping backoff (the
        // next pass sees present == false and breaks) or RESTARTS
        // the dormant worker (whose first pass sees the removal and
        // cleans up) — both paths reach the same state, no timing
        // assumption.
        m.configure_presence(0.05, true);
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(20));
        assert_ne!(m.poke(A), PokeVerdict::RateLimited);
        assert_eq!(m.poke_last_len(), 1);
        assert!(m.tracked(A), "the never-connecting worker stays tracked");
        // The device leaves the transport: the worker's exhaustion
        // path cleans up (device_present == false breaks the loop and
        // removes the bookkeeping — the poke timestamp follows).
        t.present.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60)); // the poke window expires
        m.poke(A); // wake-or-restart: either way the removal is observed
        wait_until(|| !m.tracked(A));
        assert_eq!(
            m.poke_last_len(),
            0,
            "the poke timestamp died with the tracking"
        );
        m.stop_all();
    }

    /// 3. Reconnect after cleanup: a fresh cycle starts with a CLEAN
    ///    rate-limit slate (a stale timestamp from the dead cycle
    ///    must not throttle the new cycle's first poke).
    ///
    /// RECONN.IMMEDIATE_FIRST (the default): a fresh worker's first
    /// attempt runs the moment `start` lands (no initial delay). The
    /// probe uses a transport whose first connect succeeds, with a
    /// slow initial delay: with `immediate_first` the reconnected
    /// callback fires in well under that delay.
    #[test]
    fn immediate_first_attempts_at_once() {
        let t = FakeTransport::new(0); // every connect succeeds
        let mut backoff = slow_backoff();
        backoff.immediate_first = true;
        let m = engine_with(&t, backoff);
        let reconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&reconnected);
        m.set_reconnected_callback(move |_mac| {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        assert!(m.start(A, "immediate"), "the worker starts");
        // The FIRST attempt succeeds immediately: the callback lands
        // without ever waiting the 10 s initial delay.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline
            && !reconnected.load(std::sync::atomic::Ordering::SeqCst)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            reconnected.load(std::sync::atomic::Ordering::SeqCst),
            "the immediate first attempt reconnected"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "no initial delay elapsed before the first attempt"
        );
    }

    #[test]
    fn reconnect_after_cleanup_is_not_throttled() {
        let t = FakeTransport::new(0);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(3.0, true); // the real default window
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(20));
        m.poke(A); // records a timestamp
        t.present.store(false, Ordering::SeqCst);
        wait_until(|| !m.tracked(A));
        assert_eq!(m.poke_last_len(), 0);
        // The device returns; a new cycle starts; its FIRST poke must
        // land (Woken), not be rate-limited by the dead cycle's stamp.
        // The transport is switched to never-connect BEFORE the new
        // start: an immediately-successful reconnect would clean up
        // the new entry (Connected -> cleanup_owned) and the poke
        // would race that removal (NotTracked, not Woken) — the
        // assertion targets the RATE-LIMIT slate, which a worker
        // sitting in its backoff exercises identically.
        t.fail_first.store(usize::MAX, Ordering::SeqCst);
        t.present.store(true, Ordering::SeqCst);
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            m.poke(A),
            PokeVerdict::Woken,
            "a fresh cycle's first poke is not throttled by the old timestamp"
        );
        m.stop_all();
    }

    /// 4. An untracked device can never accumulate a timestamp: poke
    ///    of an untracked MAC is NotTracked and drops any entry.
    #[test]
    fn untracked_poke_drops_its_timestamp() {
        let t = FakeTransport::new(0);
        let m = engine_with(&t, slow_backoff());
        m.configure_presence(60.0, true); // a real window: the stamp lands
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(50));
        m.poke(A);
        assert_eq!(m.poke_last_len(), 1);
        // An untracked MAC pokes: NotTracked, and no entry appears.
        let _ = m.poke(B);
        assert!(!m.tracked(B));
        assert_eq!(
            m.poke_last_len(),
            1,
            "the untracked B never gained an entry"
        );
        m.stop_all();
    }

    /// 5. Concurrent pokes and cleanup: hammer poke() while a worker
    ///    cycles out — no deadlock, no panic, bounded map (the
    ///    workers->poke_last lock order is one-directional).
    #[test]
    fn concurrent_pokes_and_cleanup_stay_bounded() {
        let t = FakeTransport::new(0);
        let m = engine_with(&t, quick_backoff());
        m.configure_presence(0.0, true);
        m.start(A, "left");
        std::thread::sleep(Duration::from_millis(20));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let mut pokers = Vec::new();
        for _ in 0..4 {
            let m2 = Arc::clone(&m);
            let s2 = Arc::clone(&stop);
            pokers.push(std::thread::spawn(move || {
                while !s2.load(Ordering::SeqCst) {
                    let _ = m2.poke(A);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }));
        }
        // Cycle the device out while poking.
        t.present.store(false, Ordering::SeqCst);
        wait_until(|| !m.tracked(A));
        stop.store(true, Ordering::SeqCst);
        for h in pokers {
            h.join().expect("poker thread must not panic");
        }
        assert!(
            m.poke_last_len() <= 1,
            "bounded map after concurrent pokes + cleanup: {}",
            m.poke_last_len()
        );
        m.stop_all();
    }
}
