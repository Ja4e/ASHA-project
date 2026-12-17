// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The manual-pairing workflow: explicit, bounded, single-attempt
//! Manual-style pairing; no bond removal.
//!
//! Preserved contract:
//! * ONE attempt per mac (`attempted`): a pairing request is never
//!   duplicated, even across concurrent callers;
//! * the workflow lock is acquired with a bounded poll so that
//!   `cancelled` stays observable while waiting — no unbounded
//!   blocking, no busy loop;
//! * UNKNOWN pairing state fails CLOSED (DBUS.PAIR_UNKNOWN_STATE_POLICY
//!   = fail_closed): a lost/ambiguous proxy reply sets a sticky
//!   unknown flag and every later attempt is refused — a request may
//!   have been submitted that this process cannot observe;
//! * a 'success' reply still requires `is_connected(mac)` to confirm
//!   the actual device state (identity/actuality check) before
//!   reporting success;
//! * cancellation (GUI, shutdown) propagates to the actual operation:
//!   It is checked before the attempt, while waiting for the lock, and
//!   the backend's own bounded timeouts bound the wire time.
use asha_bluetooth::manager::BluetoothManager;
use asha_core::poison::PoisonPolicy;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::logging::Logger;
use crate::pair_trust::PairTrustPolicy;

/// The pairing backend boundary: implemented over the ONE Bluetooth
/// Manager (no second manager).
pub trait ManualPairProxy: Send + Sync {
    /// One manual pairing round trip. Ok(true) = the backend reported
    /// Success; Ok(false) = a definitive refusal; Err = the outcome is
    /// UNKNOWN (lost reply, ambiguous result) — the fail-closed case.
    fn manual_pair_device(&self, mac: &str) -> Result<bool, String>;
    /// Cancellation-aware variant: the default preserves the exact
    /// synchronous proxy behavior (test proxies don't need to change);
    /// the application proxy observes shutdown while waiting for the
    /// bounded D-Bus reply so a hung Pair cannot block teardown.
    fn manual_pair_device_cancellable(
        &self,
        mac: &str,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        self.manual_pair_device(mac)
    }
    /// The actual connection state of the device.
    fn is_connected(&self, mac: &str) -> bool;
}

#[derive(Debug, Clone)]
pub struct ManualPairingSettings {
    pub lock_poll_interval: f64,
    pub initial_delay: f64,
}

impl Default for ManualPairingSettings {
    fn default() -> Self {
        Self {
            lock_poll_interval: 0.1,
            initial_delay: 0.0,
        }
    }
}

impl ManualPairingSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let get = |k: &str, h: TypeHint| resolver.get(k, h, None, None, None);
        let d = Self::default();
        Self {
            // MANUAL_PAIR.LOCK_POLL_INTERVAL (0.1): the cancellation
            // Re-check slice while blocked on the workflow lock
            // (; the legacy spin poll). The legacy wiring
            // Read DBUS.MANUAL_PAIR_PROXY_TIMEOUT and discarded it —
            // Fixed: the key is actually consumed now.
            lock_poll_interval: get("MANUAL_PAIR.LOCK_POLL_INTERVAL", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.lock_poll_interval)
                .max(0.001),
            // MANUAL_PAIR.INITIAL_DELAY (3.54): the settle before the
            // Manual Pair operation begins.
            initial_delay: get("MANUAL_PAIR.INITIAL_DELAY", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.initial_delay)
                .max(0.0),
        }
    }
}

/// RAII release for the workflow lock : drop re-frees and
/// Notifies the waiters.
struct PairingLockGuard<'a> {
    lock: &'a (Mutex<bool>, std::sync::Condvar),
}

impl Drop for PairingLockGuard<'_> {
    fn drop(&mut self) {
        let (m, c) = self.lock;
        *m.lock_recover() = true;
        c.notify_all();
    }
}

/// The application-side proxy over the ONE Bluetooth manager. The
/// manager's pair gate provides the actual Pair/Connect submission and
/// the authoritative Connected probe verifies the outcome; no second
/// pairing implementation exists.
pub struct AppManualPairProxy {
    pub manager: Arc<Mutex<Option<Arc<BluetoothManager>>>>,
    pub pair_trust: PairTrustPolicy,
}

impl ManualPairProxy for AppManualPairProxy {
    fn manual_pair_device(&self, mac: &str) -> Result<bool, String> {
        let manager = self.manager.lock_recover().clone();
        match manager {
            Some(m) => m.manual_pair_device(mac, self.pair_trust.allowed(mac)),
            None => Ok(false),
        }
    }

    fn manual_pair_device_cancellable(
        &self,
        mac: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        let manager = self.manager.lock_recover().clone();
        match manager {
            Some(m) => {
                m.manual_pair_device_cancellable(mac, self.pair_trust.allowed(mac), cancelled)
            }
            None => Ok(false),
        }
    }

    fn is_connected(&self, mac: &str) -> bool {
        let manager = self.manager.lock_recover().clone();
        manager
            .as_ref()
            .is_some_and(|m| m.is_device_connected_probe(mac) == Some(true))
    }
}

/// The explicit outcome of one setup manual-pairing attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualPairOutcome {
    /// The backend acknowledged success AND the Connected probe
    /// confirmed the link (a new submission happened).
    Success,
    /// This MAC already succeeded earlier: no duplicate submission was
    /// made.
    AlreadySucceeded,
    /// A definitive refusal (known backend error, or a device already
    /// present in history under the legacy one-attempt path).
    Refused,
    /// The backend acknowledged success but the authoritative Connected
    /// probe did not confirm the link.
    NotConnected,
    /// The backend reply was unresolved (or the sticky unknown state
    /// was already set): fail-closed.
    Unknown(String),
    /// Cancellation was observed before/while waiting for the attempt.
    Cancelled,
}

/// The manual-pairing workflow.
pub struct ManualPairingWorkflow {
    pub settings: ManualPairingSettings,
    logger: Logger,
    ///: (free flag, condvar). Acquisition is a futex-grade
    /// Wait — the unlocking holder notifies, the waiter wakes at once,
    /// And the bounded slice only re-checks cancellation (the legacy
    /// Try_lock spin woke the CPU every interval while contended).
    lock: (Mutex<bool>, std::sync::Condvar),
    attempted: Mutex<HashSet<String>>,
    /// Setup-path pairing successes: once a device is paired and the
    /// authoritative Connected probe confirmed it, a retry NEVER
    /// submits another Pair/Connect for that MAC.
    succeeded: Mutex<HashSet<String>>,
    unknown: AtomicBool,
}

impl ManualPairingWorkflow {
    pub fn new(settings: ManualPairingSettings, logger: Logger) -> Self {
        Self {
            settings,
            logger,
            lock: (Mutex::new(true), std::sync::Condvar::new()),
            attempted: Mutex::new(HashSet::new()),
            succeeded: Mutex::new(HashSet::new()),
            unknown: AtomicBool::new(false),
        }
    }

    /// Wait the configured `MANUAL_PAIR.INITIAL_DELAY` before a manual
    /// attempt, cancellation-aware. True when the delay completed (or
    /// was zero) and cancellation is not set.
    pub fn wait_initial_delay(&self, cancelled: &dyn Fn() -> bool) -> bool {
        if self.settings.initial_delay <= 0.0 {
            return !cancelled();
        }
        let slice = Duration::from_secs_f64(self.settings.lock_poll_interval.clamp(0.001, 0.25));
        let deadline = Instant::now() + Duration::from_secs_f64(self.settings.initial_delay);
        while Instant::now() < deadline {
            if cancelled() {
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(slice.min(remaining));
        }
        !cancelled()
    }

    /// One bounded manual-pairing attempt. True only when the backend
    /// Acknowledged success AND the device is actually connected.
    pub fn run(
        &self,
        mac: &str,
        proxy: &dyn ManualPairProxy,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        matches!(
            self.run_inner(mac, proxy, cancelled, false),
            ManualPairOutcome::Success
        )
    }

    /// The first-run setup retry entry: a device whose pairing already
    /// succeeded (backend acknowledged AND the authoritative Connected
    /// probe confirmed the link) is returned as [`ManualPairOutcome::
    /// AlreadySucceeded`] WITHOUT another Pair/Connect submission. A
    /// device whose earlier attempt was a definitive refusal may be
    /// retried explicitly; an UNKNOWN outcome remains sticky
    /// fail-closed and refuses every later attempt.
    pub fn run_setup(
        &self,
        mac: &str,
        proxy: &dyn ManualPairProxy,
        cancelled: &dyn Fn() -> bool,
    ) -> ManualPairOutcome {
        self.run_inner(mac, proxy, cancelled, true)
    }

    /// Whether a setup-path pairing for this MAC already completed and
    /// passed the authoritative connection check.
    pub fn setup_succeeded(&self, mac: &str) -> bool {
        self.succeeded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(mac)
    }

    fn run_inner(
        &self,
        mac: &str,
        proxy: &dyn ManualPairProxy,
        cancelled: &dyn Fn() -> bool,
        allow_retry: bool,
    ) -> ManualPairOutcome {
        //: blocking lock acquisition on a condvar — the
        // Release wakes the waiter immediately; cancellation is
        // Re-checked once per bounded slice (the same latency bound
        // As the legacy spin, at zero idle CPU).
        let slice = Duration::from_secs_f64(self.settings.lock_poll_interval.clamp(0.001, 0.25));
        let _guard = {
            let (m, c) = &self.lock;
            let mut free = m.lock_recover();
            while !*free {
                if cancelled() {
                    return ManualPairOutcome::Cancelled;
                }
                let (g, _timed_out) = c
                    .wait_timeout(free, slice)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                free = g;
            }
            *free = false;
            PairingLockGuard { lock: &self.lock }
        };
        if cancelled() {
            return ManualPairOutcome::Cancelled;
        }
        if allow_retry
            && self
                .succeeded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(mac)
        {
            // The transport success is already established: setup
            // retry only re-checks/commits the verified result, never
            // submits a duplicate Pair/Connect.
            return ManualPairOutcome::AlreadySucceeded;
        }
        if self.unknown.load(Ordering::SeqCst) {
            return ManualPairOutcome::Unknown(
                "pairing outcome is unknown; later attempts are disabled (fail-closed)".to_owned(),
            );
        }
        {
            let mut attempted = self.attempted.lock_recover();
            if !allow_retry && attempted.contains(mac) {
                // Legacy one-attempt-per-MAC: a pairing request is
                // never duplicated.
                return ManualPairOutcome::Refused;
            }
            attempted.insert(mac.to_string());
        }
        self.logger.info(&format!("{mac} single attempt"));
        let result = proxy.manual_pair_device_cancellable(mac, cancelled);
        match result {
            Ok(true) => {
                if proxy.is_connected(mac) {
                    self.succeeded
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(mac.to_string());
                    if cancelled() {
                        ManualPairOutcome::Cancelled
                    } else {
                        ManualPairOutcome::Success
                    }
                } else {
                    ManualPairOutcome::NotConnected
                }
            }
            Ok(false) => ManualPairOutcome::Refused,
            Err(e) => {
                if cancelled() {
                    // Shutdown interrupted the bounded wire wait. The
                    // app is tearing down; report cancellation (not a
                    // retryable path) without corrupting another
                    // device's outcome.
                    return ManualPairOutcome::Cancelled;
                }
                // A lost proxy reply may hide a submitted call: stay
                // Conservative — the sticky unknown flag fails every
                // Later attempt closed.
                self.unknown.store(true, Ordering::SeqCst);
                self.logger.warn(&format!(
                    "{mac} outcome unknown ({e}); later attempts refused (fail-closed)"
                ));
                ManualPairOutcome::Unknown(e)
            }
        }
    }

    /// The sticky unknown-state flag (inspection/tests).
    pub fn unknown_state(&self) -> bool {
        self.unknown.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct FakeProxy {
        calls: AtomicUsize,
        result: Mutex<Result<bool, String>>,
        connected: AtomicBool,
    }

    impl ManualPairProxy for FakeProxy {
        fn manual_pair_device(&self, _mac: &str) -> Result<bool, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.lock().unwrap().clone()
        }
        fn is_connected(&self, _mac: &str) -> bool {
            self.connected.load(Ordering::SeqCst)
        }
    }

    fn wf() -> ManualPairingWorkflow {
        ManualPairingWorkflow::new(
            ManualPairingSettings {
                lock_poll_interval: 0.01,
                initial_delay: 0.0,
            },
            Logger::new("MANUAL-PAIR"),
        )
    }

    #[test]
    fn success_requires_actual_connection() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(true)),
            connected: AtomicBool::new(false),
        };
        assert!(
            !w.run("AA", &p, &|| false),
            "acknowledged success but not connected"
        );
        p.connected.store(true, Ordering::SeqCst);
        assert!(w.run("BB", &p, &|| false));
    }

    #[test]
    fn one_attempt_per_mac_never_duplicated() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(true)),
            connected: AtomicBool::new(true),
        };
        assert!(w.run("AA", &p, &|| false));
        assert!(!w.run("AA", &p, &|| false), "the second attempt is refused");
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unknown_state_fails_closed_for_every_later_attempt() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Err("lost reply".into())),
            connected: AtomicBool::new(true),
        };
        assert!(!w.run("AA", &p, &|| false));
        assert!(w.unknown_state());
        // Even a DIFFERENT mac is refused after the unknown state.
        let p2 = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(true)),
            connected: AtomicBool::new(true),
        };
        assert!(
            !w.run("BB", &p2, &|| false),
            "fail-closed: no attempt after unknown"
        );
        assert_eq!(
            p2.calls.load(Ordering::SeqCst),
            0,
            "the proxy was never called"
        );
    }

    #[test]
    fn cancellation_is_honored_before_and_during_the_wait() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(true)),
            connected: AtomicBool::new(true),
        };
        assert!(!w.run("AA", &p, &|| true), "cancelled before the attempt");
        assert_eq!(p.calls.load(Ordering::SeqCst), 0);
        // A cancelled wait while the lock is held by another caller.
        // Protocol: "held" is the free FLAG — the mutex
        // Itself is only held for microseconds per operation (the
        // Waiter must own it to condvar-wait), so the flag is forced
        // False under a SHORT lock and the guard is dropped before
        // Run contends.
        {
            *w.lock.0.lock().unwrap() = false;
        }
        let start = std::time::Instant::now();
        assert!(!w.run("BB", &p, &|| true));
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "the cancelled lock wait returns promptly"
        );
    }

    #[test]
    fn definitive_refusal_is_reported_and_not_sticky() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(false)),
            connected: AtomicBool::new(true),
        };
        assert!(!w.run("AA", &p, &|| false));
        assert!(
            !w.unknown_state(),
            "a definitive refusal is not an unknown state"
        );
        assert!(!w.run("BB", &p, &|| false));
        assert_eq!(p.calls.load(Ordering::SeqCst), 2, "other macs still pair");
    }

    #[test]
    fn setup_retry_skips_already_successful_mac_and_never_duplicates_pair() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(true)),
            connected: AtomicBool::new(true),
        };
        assert_eq!(w.run_setup("AA", &p, &|| false), ManualPairOutcome::Success);
        assert_eq!(
            w.run_setup("AA", &p, &|| false),
            ManualPairOutcome::AlreadySucceeded
        );
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        assert!(w.setup_succeeded("AA"));
        // Legacy run still refuses a duplicate attempt for an
        // already-attempted MAC (preserves the one-attempt contract).
        assert!(!w.run("AA", &p, &|| false));
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn setup_retry_can_retry_a_definitive_refusal_but_not_an_unknown_outcome() {
        let w = wf();
        let p = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Ok(false)),
            connected: AtomicBool::new(true),
        };
        assert_eq!(w.run_setup("AA", &p, &|| false), ManualPairOutcome::Refused);
        *p.result.lock().unwrap() = Ok(true);
        assert_eq!(w.run_setup("AA", &p, &|| false), ManualPairOutcome::Success);
        assert_eq!(p.calls.load(Ordering::SeqCst), 2);
        // A device with an unresolved outcome stays fail-closed; the
        // proxy is never called again and other MACs are refused too.
        let w2 = wf();
        let p2 = FakeProxy {
            calls: AtomicUsize::new(0),
            result: Mutex::new(Err("lost reply".into())),
            connected: AtomicBool::new(true),
        };
        assert!(matches!(
            w2.run_setup("AA", &p2, &|| false),
            ManualPairOutcome::Unknown(_)
        ));
        *p2.result.lock().unwrap() = Ok(true);
        assert!(matches!(
            w2.run_setup("AA", &p2, &|| false),
            ManualPairOutcome::Unknown(_)
        ));
        assert_eq!(p2.calls.load(Ordering::SeqCst), 1);
    }
}
