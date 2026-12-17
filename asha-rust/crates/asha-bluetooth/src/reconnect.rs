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

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::adapter_power::{AdapterPower, AdapterPowerSnapshot};
use crate::connect_failure::{retry_wait, ConnectFailureKind, RetryWait};
use crate::pairing::PairBeforeConnectGate;
use crate::recovery_timeline::{TimelineEvent, TimelineSource};

mod worker;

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
    woken: bool,
}

/// What a wait returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// The full delay elapsed (the normal backoff path).
    Elapsed,
    /// A poke interrupted the wait: retry at once, at the reset delay.
    Poked,
    /// Adapter power transition or an explicit wake: re-evaluate state
    /// without consuming/resetting the retry history.
    Woken,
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

    /// Interrupt the wait for re-evaluation (adapter power transition)
    /// WITHOUT consuming/resetting the retry history. One-shot latch
    /// like poke; cancellation still wins.
    pub fn wake(&self) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.woken = true;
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
            if st.woken {
                st.woken = false;
                return WaitOutcome::Woken;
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

    /// Block until stop/poke/adapter-change wake (no timeout). Used
    /// while suspended on an OFF adapter so the backoff timer does not
    /// elapse and the retry history is preserved untouched.
    pub fn wait_event(&self) -> WaitOutcome {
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
            if st.woken {
                st.woken = false;
                return WaitOutcome::Woken;
            }
            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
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
    /// r17: total free-wait budget for an adapter that stays off
    /// (`RECONN.ADAPTER_OFF_BUDGET_S`, default 600.0; `<= 0` is the
    /// UNBOUNDED sentinel — the worker waits as long as the adapter
    /// takes, still ended by cancellation at once).
    pub adapter_off_budget_s: f64,
    /// r17: consecutive in-flight answers retried for free
    /// (`RECONN.IN_PROGRESS_FREE_RETRIES`, default 3; `0` unbounded).
    pub in_progress_free_retries: u32,
    /// r17: the missed-signal safety slice of the adapter wait
    /// (`RECONN.WAIT_SAFETY_SLICE_S`, default 30.0 — the r16 slice
    /// per `wait_adapter_powered` call; `0` = pure event-driven: no
    /// slice at all, every wake comes from the adapter latch).
    pub wait_safety_slice_s: f64,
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
            adapter_off_budget_s: ADAPTER_OFF_BUDGET_S,
            in_progress_free_retries: IN_PROGRESS_FREE_RETRIES,
            wait_safety_slice_s: ADAPTER_WAIT_SLICE_S,
        }
    }
}

impl ReconnectBackoff {
    /// Normalize the r17 sentinels for the worker loop's
    /// comparisons: budget `<= 0` → +inf (never exceeded), free
    /// retries `0` → u32::MAX (never spent). The slice keeps its raw
    /// value (0 genuinely means "no slice").
    fn normalized(&self) -> Self {
        Self {
            adapter_off_budget_s: if self.adapter_off_budget_s <= 0.0 {
                f64::INFINITY
            } else {
                self.adapter_off_budget_s
            },
            in_progress_free_retries: if self.in_progress_free_retries == 0 {
                u32::MAX
            } else {
                self.in_progress_free_retries
            },
            wait_safety_slice_s: self.wait_safety_slice_s.max(0.0),
            ..self.clone()
        }
    }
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
    /// The adapter is off / not ready: no attempt can succeed until it
    /// is powered. NOT a failure of the device — waited out without
    /// spending an attempt (bounded by [`ADAPTER_OFF_BUDGET_S`]).
    AdapterNotReady,
    /// An earlier Connect is still resolving (already waited the
    /// monitor's longer window): a short free retry, bounded by
    /// [`IN_PROGRESS_FREE_RETRIES`], before it counts as a failure.
    InProgress,
}

/// The result of one connect call as the worker needs it: connected, or
/// failed for a TYPED reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectAttempt {
    Connected,
    Failed(crate::connect_failure::ConnectFailureKind),
}

/// How long one adapter wait slice lasts (the wait is event-driven; this
/// only bounds one call so cancellation is observed).
pub const ADAPTER_WAIT_SLICE_S: f64 = 30.0;
/// Total time a worker waits for an adapter that stays off before the
/// attempts start counting again (so an adapter left off for good ends
/// in `dormant`, never an endless wait).
pub const ADAPTER_OFF_BUDGET_S: f64 = 600.0;
/// Consecutive "earlier attempt still in flight" answers retried for free.
pub const IN_PROGRESS_FREE_RETRIES: u32 = 3;

/// The connection attempts (injected: Connect + is_connected over the
/// authoritative backend, plus device-removal checks).
pub trait ReconnectTransport: Send + Sync {
    /// One inner attempt: Connect then verify Connected. Returns false
    /// when the connect did not take.
    fn try_connect(&self, mac: &str) -> bool;

    /// `try_connect` with the failure's typed reason. The default keeps
    /// every existing transport working (any failure is a plain
    /// refusal); the manager overrides it with the real classification.
    fn try_connect_outcome(&self, mac: &str) -> ConnectAttempt {
        if self.try_connect(mac) {
            ConnectAttempt::Connected
        } else {
            ConnectAttempt::Failed(crate::connect_failure::ConnectFailureKind::Refused)
        }
    }

    /// Cancellable form of [`Self::try_connect_outcome`]: workers pass
    /// their stop latch so cancellation wakes a parked connect wait
    /// promptly without discarding the single-flight guard. Default
    /// delegates for transports with non-blocking/fake connects.
    fn try_connect_outcome_cancellable(
        &self,
        mac: &str,
        _stop: &dyn Fn() -> bool,
    ) -> ConnectAttempt {
        self.try_connect_outcome(mac)
    }

    /// Wait (read-only: never powers the adapter on) until the adapter is
    /// powered, up to `timeout_s`; `stop` is polled. The default says
    /// "ready" (a transport without adapter knowledge never blocks).
    fn wait_adapter_powered(&self, _timeout_s: f64, _stop: &dyn Fn() -> bool) -> bool {
        true
    }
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

    /// The shared authoritative adapter power state, when the
    /// transport knows it. Transports without adapter knowledge return
    /// `None` (existing fake transports keep their old behavior).
    fn adapter_power(&self) -> Option<Arc<AdapterPower>> {
        None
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
    /// Authoritative adapter power state (when the transport exposes
    /// one). Workers suspend/resume on its transitions without losing
    /// retry history.
    adapter_power: Option<Arc<AdapterPower>>,
    /// Published on a successful, non-stale reconnect (mac).
    #[allow(clippy::type_complexity)]
    on_reconnected: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    /// Published recovery-timeline events (attempt started/failed,
    /// dormancy, presence poke, dormant restart). A callback keeps the
    /// engine free of any storage or I/O: the app routes it to its
    /// `RecoveryTimeline`, and the timeline's own writer coalesces the
    /// diagnostic mirror off this thread. Never invoked under a manager
    /// lock.
    #[allow(clippy::type_complexity)]
    on_timeline: Mutex<
        Option<
            Arc<
                dyn Fn(TimelineEvent, &str, Option<u32>, Option<f64>, TimelineSource, &str)
                    + Send
                    + Sync,
            >,
        >,
    >,
}

impl SecondaryReconnectionManager {
    pub fn new(
        transport: Arc<dyn ReconnectTransport>,
        pair_gate: Arc<PairBeforeConnectGate>,
        backoff: ReconnectBackoff,
    ) -> Arc<Self> {
        let adapter_power = transport.adapter_power();
        let manager = Arc::new(Self {
            transport,
            pair_gate,
            backoff,
            workers: Mutex::new(HashMap::new()),
            next_generation: std::sync::atomic::AtomicU64::new(1),
            poke_last: Mutex::new(HashMap::new()),
            presence: Mutex::new(PresencePolicy::default()),
            adapter_power: adapter_power.clone(),
            on_reconnected: Mutex::new(None),
            on_timeline: Mutex::new(None),
        });
        if let Some(power) = adapter_power {
            let weak = Arc::downgrade(&manager);
            power.subscribe(move |snapshot| {
                if let Some(manager) = weak.upgrade() {
                    manager.on_adapter_power_changed(snapshot);
                }
            });
        }
        manager
    }

    /// The shared adapter power coordinator, when wired.
    pub fn adapter_power(&self) -> Option<Arc<AdapterPower>> {
        self.adapter_power.clone()
    }

    fn on_adapter_power_changed(&self, snapshot: &AdapterPowerSnapshot) {
        let waiters: Vec<Arc<Waiter>> = self
            .workers
            .lock_recover()
            .values()
            .filter(|w| w.state == WorkerState::Active)
            .map(|w| Arc::clone(&w.waiter))
            .collect();
        if waiters.is_empty() {
            return;
        }
        tracing::info!(
            "[RECONN] adapter power state={} generation={}: waking {} reconnect worker(s) \
             for suspension/resumption",
            snapshot.state,
            snapshot.generation,
            waiters.len()
        );
        for waiter in waiters {
            waiter.wake();
        }
    }

    fn notify_adapter_waiters(&self) {
        if let Some(power) = &self.adapter_power {
            power.notify_all();
        }
    }

    /// Configure the presence-driven behaviors. Defaults:
    /// 3 s per-MAC poke rate limit, persistent recovery ON.
    pub fn configure_presence(&self, poke_min_interval_s: f64, persistent_recovery: bool) {
        let mut pc = self.presence.lock_recover();
        pc.poke_min_interval_s = poke_min_interval_s.max(0.0);
        pc.persistent_recovery = persistent_recovery;
    }

    pub fn set_reconnected_callback(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        *self.on_reconnected.lock_recover() = Some(Arc::new(f));
    }

    /// Publish recovery-timeline events to the application's shared
    /// timeline. The callback is cloned out of the mutex before it runs,
    /// so the engine never holds a lock across tracing or I/O.
    pub fn set_timeline_callback(
        &self,
        f: impl Fn(TimelineEvent, &str, Option<u32>, Option<f64>, TimelineSource, &str)
            + Send
            + Sync
            + 'static,
    ) {
        *self.on_timeline.lock_recover() = Some(Arc::new(f));
    }

    fn emit_timeline(
        &self,
        event: TimelineEvent,
        mac: &str,
        attempt: Option<u32>,
        delay_s: Option<f64>,
        source: TimelineSource,
        note: &str,
    ) {
        let cb = { self.on_timeline.lock_recover().clone() };
        if let Some(cb) = cb {
            cb(event, mac, attempt, delay_s, source, note);
        }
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
            let workers = self.workers.lock_recover();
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
        self.notify_adapter_waiters();
        let this = Arc::clone(self);
        let mac_owned = mac.to_owned();
        let name_owned = name.to_owned();
        let stop_for_thread = Arc::clone(&stop);
        let waiter_for_thread = Arc::clone(&waiter);
        let handle = match std::thread::Builder::new()
            .name(format!("reconnect-{mac_owned}"))
            .spawn(move || {
                this.run_worker(
                    &mac_owned,
                    &name_owned,
                    generation,
                    stop_for_thread,
                    waiter_for_thread,
                )
            }) {
            Ok(handle) => handle,
            Err(e) => {
                tracing::error!("[RECONNECT] could not spawn worker for {mac}: {e}");
                return false;
            }
        };
        self.workers.lock_recover().insert(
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
            let workers = self.workers.lock_recover();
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
            self.emit_timeline(
                TimelineEvent::ReconnectPoked,
                mac,
                None,
                None,
                TimelineSource::ReconnectWorker,
                "presence poke (restarting dormant worker)",
            );
            tracing::info!(
                "[RECONN] presence restarts the dormant recovery for {mac} \
                 (a fresh generation, the backoff reset)"
            );
            self.emit_timeline(
                TimelineEvent::ReconnectWorkerRestarted,
                mac,
                None,
                None,
                TimelineSource::ReconnectWorker,
                "presence restarted the dormant recovery worker",
            );
            // The dormant entry has no live thread: a plain start
            // supersedes it cleanly (its waiter is already stopped).
            self.spawn_worker(mac, mac);
            return PokeVerdict::Woken;
        }
        let waiter = {
            let workers = self.workers.lock_recover();
            workers.get(mac).map(|w| Arc::clone(&w.waiter))
        };
        if let Some(waiter) = waiter {
            waiter.poke();
            self.notify_adapter_waiters();
            self.emit_timeline(
                TimelineEvent::ReconnectPoked,
                mac,
                None,
                None,
                TimelineSource::ReconnectWorker,
                "presence poke woke the reconnect backoff",
            );
            PokeVerdict::Woken
        } else {
            PokeVerdict::NotTracked
        }
    }

    /// The recovery state of a device's worker (tests + the app's
    /// diagnostics): `None` when the device is not tracked.
    pub fn worker_state(&self, mac: &str) -> Option<WorkerState> {
        self.workers.lock_recover().get(mac).map(|w| w.state)
    }

    /// Whether the device is tracked by recovery at all (Active or
    /// Dormant) — the presence path's "already tracked but
    /// disconnected" test.
    pub fn tracked(&self, mac: &str) -> bool {
        self.workers.lock_recover().contains_key(mac)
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
        if let Some(w) = self.workers.lock_recover().get(mac) {
            w.stop.store(true, Ordering::Relaxed);
            w.waiter.stop();
        }
        self.notify_adapter_waiters();
    }

    /// `stop_all()`: shutdown — every worker ends; joins so no worker
    /// outlives the manager (bounded by the stop flags; no indefinite
    /// waits because every sleep in a worker is stop-flagged).
    /// Dormant entries have no thread; their bookkeeping is dropped.
    pub fn stop_all(&self) {
        let mut workers = self.workers.lock_recover();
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
        self.notify_adapter_waiters();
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
        let workers = self.workers.lock_recover();
        workers.get(mac).is_some_and(|w| {
            w.state == WorkerState::Active && w.handle.as_ref().is_some_and(|h| !h.is_finished())
        })
    }
}

#[cfg(test)]
mod connect_kind_tests;
#[cfg(test)]
mod stage_a_tests;
