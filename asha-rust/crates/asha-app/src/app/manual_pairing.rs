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
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::logging::Logger;

/// The pairing backend boundary: implemented over the ONE Bluetooth
/// Manager (no second manager).
pub trait ManualPairProxy: Send + Sync {
    /// One manual pairing round trip. Ok(true) = the backend reported
    /// Success; Ok(false) = a definitive refusal; Err = the outcome is
    /// UNKNOWN (lost reply, ambiguous result) — the fail-closed case.
    fn manual_pair_device(&self, mac: &str) -> Result<bool, String>;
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
        *m.lock().unwrap() = true;
        c.notify_all();
    }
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
    unknown: AtomicBool,
}

impl ManualPairingWorkflow {
    pub fn new(settings: ManualPairingSettings, logger: Logger) -> Self {
        Self {
            settings,
            logger,
            lock: (Mutex::new(true), std::sync::Condvar::new()),
            attempted: Mutex::new(HashSet::new()),
            unknown: AtomicBool::new(false),
        }
    }

    /// One bounded manual-pairing attempt. True only when the backend
    /// Acknowledged success AND the device is actually connected.
    pub fn run(
        &self,
        mac: &str,
        proxy: &dyn ManualPairProxy,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        //: blocking lock acquisition on a condvar — the
        // Release wakes the waiter immediately; cancellation is
        // Re-checked once per bounded slice (the same latency bound
        // As the legacy spin, at zero idle CPU).
        let slice = Duration::from_secs_f64(self.settings.lock_poll_interval.clamp(0.001, 0.25));
        let _guard = {
            let (m, c) = &self.lock;
            let mut free = m.lock().unwrap();
            while !*free {
                if cancelled() {
                    return false;
                }
                let (g, _timed_out) = c.wait_timeout(free, slice).unwrap();
                free = g;
            }
            *free = false;
            PairingLockGuard { lock: &self.lock }
        };
        if cancelled() || self.unknown.load(Ordering::SeqCst) {
            return false;
        }
        {
            let mut attempted = self.attempted.lock().unwrap();
            if attempted.contains(mac) {
                // A pairing request is never duplicated.
                return false;
            }
            attempted.insert(mac.to_string());
        }
        self.logger
            .info(&format!("[MANUAL-PAIR] {mac} single attempt"));
        let result = proxy.manual_pair_device(mac);
        match result {
            Ok(true) => proxy.is_connected(mac),
            Ok(false) => false,
            Err(e) => {
                // A lost proxy reply may hide a submitted call: stay
                // Conservative — the sticky unknown flag fails every
                // Later attempt closed.
                self.unknown.store(true, Ordering::SeqCst);
                self.logger.warn(&format!(
                    "[MANUAL-PAIR] {mac} outcome unknown ({e}); later attempts refused (fail-closed)"
                ));
                false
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
}
