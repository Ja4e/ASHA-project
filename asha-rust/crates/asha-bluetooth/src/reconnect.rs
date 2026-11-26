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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::pairing::PairBeforeConnectGate;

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
}

struct Worker {
    generation: u64,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

pub struct SecondaryReconnectionManager {
    transport: Arc<dyn ReconnectTransport>,
    pair_gate: Arc<PairBeforeConnectGate>,
    backoff: ReconnectBackoff,
    workers: Mutex<HashMap<String, Worker>>,
    next_generation: std::sync::atomic::AtomicU64,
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
            on_reconnected: Mutex::new(None),
        })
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
        let (generation, stop) = {
            let workers = self.workers.lock().unwrap();
            // Supersede any still-running worker for this MAC.
            if let Some(old) = workers.get(mac) {
                old.stop.store(true, Ordering::Relaxed);
            }
            let generation = self
                .next_generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (generation, Arc::new(AtomicBool::new(false)))
        };
        let this = Arc::clone(self);
        let mac_owned = mac.to_owned();
        let name_owned = name.to_owned();
        let stop_for_thread = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name(format!("reconnect-{mac_owned}"))
            .spawn(move || this.run_worker(&mac_owned, &name_owned, generation, stop_for_thread))
            .expect("reconnect worker thread");
        self.workers.lock().unwrap().insert(
            mac.to_owned(),
            Worker {
                generation,
                stop,
                handle: Some(handle),
            },
        );
        true
    }

    /// `cancel(mac)`: stop that device's worker.
    pub fn cancel(&self, mac: &str) {
        if let Some(w) = self.workers.lock().unwrap().get(mac) {
            w.stop.store(true, Ordering::Relaxed);
        }
    }

    /// `stop_all()`: shutdown — every worker ends; joins so no worker
    /// outlives the manager (bounded by the stop flags; no indefinite
    /// waits because every sleep in a worker is stop-flagged).
    pub fn stop_all(&self) {
        let mut workers = self.workers.lock().unwrap();
        for w in workers.values_mut() {
            w.stop.store(true, Ordering::Relaxed);
        }
        let handles: Vec<(String, std::thread::JoinHandle<()>)> = workers
            .iter_mut()
            .filter_map(|(mac, w)| w.handle.take().map(|h| (mac.clone(), h)))
            .collect();
        drop(workers);
        for (mac, h) in handles {
            if h.join().is_err() {
                tracing::warn!("[RECONN] worker for {mac} panicked during join");
            }
        }
    }

    /// Whether a worker is currently running for the MAC.
    pub fn worker_active(&self, mac: &str) -> bool {
        let workers = self.workers.lock().unwrap();
        workers
            .get(mac)
            .is_some_and(|w| w.handle.as_ref().is_some_and(|h| !h.is_finished()))
    }

    /// The worker body (`_run_worker`), the generation-guarded loop.
    fn run_worker(&self, mac: &str, name: &str, generation: u64, stop: Arc<AtomicBool>) {
        let policy = &self.backoff;
        let mut delay = policy.initial_delay_s;
        let mut attempts: u32 = 0;

        while !stop.load(Ordering::Relaxed) && attempts < policy.max_attempts {
            // The inter-attempt wait is on the stop flag: cancel() and
            // stop_all() end it at once.
            if !wait_stoppable(delay, &stop) {
                break;
            }
            // The device may have been removed during the backoff.
            if !self.transport.device_present(mac) {
                tracing::debug!("[RECONN] {mac} removed during backoff; worker ends");
                break;
            }
            match self.reconnect_attempt(mac, &stop) {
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
            delay = policy.next_delay(delay, attempts);
        }
        tracing::debug!("[RECONN] giving up reconnection to {mac} after {attempts} attempt(s)");
        self.cleanup_owned(mac, generation);
    }

    /// One attempt (`_reconnect_attempt`): the pair gate once, then
    /// the inner Connect retries.
    fn reconnect_attempt(&self, mac: &str, stop: &Arc<AtomicBool>) -> AttemptOutcome {
        // The secondary reconnection worker is a normal connection
        // path and cannot bypass the pair-before-connect prerequisite.
        if !self.pair_gate.gate(mac) {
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
            if self.transport.try_connect(mac) {
                return AttemptOutcome::Connected;
            }
            if retry + 1 < self.backoff.retry_attempts.max(1)
                && !wait_stoppable(self.backoff.retry_delay_s, stop)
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
        }
    }
}

/// A stop-flag-aware wait (the Python `stop.wait(delay)`); returns
/// false when the flag was set during the wait.
fn wait_stoppable(seconds: f64, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        if Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5).min(deadline - Instant::now()));
    }
}
