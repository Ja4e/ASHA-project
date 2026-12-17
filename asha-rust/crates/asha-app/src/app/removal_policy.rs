// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The BlueZ device-removal policies (`REMOVAL.*`) — the port of
//! `bluetooth/removal_policy.py`'s `DeviceRemovalPolicy`.
//!
//! Python contract (removal_policy.py, verified line by line):
//! * five INDEPENDENT policies (each method checks exactly one frozen
//!   flag, all defaulting to false): `ON_EXIT` (every connected
//!   device at terminal shutdown), `ON_ASHA_FAILURE` (the session's
//!   devices on an unrecoverable ASHA session failure, before the
//!   restart request), `ON_CONNECT_FAILURE` (terminal
//!   device-not-available) and `ON_RETRY_EXHAUSTED` (a full attempt
//!   ended without a connection), `ON_UNEXPECTED_DISCONNECT`
//!   (a monitor-reported loss while the application keeps running);
//! * the BlueZ call is the canonical backend remove path — here
//!   [`RemovalBackend`], implemented over the ONE bluetooth manager's
//!   `remove_device` (Disconnect + Device1.Remove);
//! * every removal is addressed to ONE device by its actual MAC; a
//!   failure on one device never prevents the others or the caller;
//! * idempotency: an already-absent device is a completed goal, and a
//!   mac already in the register is never removed twice;
//! * loop prevention: a successful policy removal records the MAC in
//!   the session-scoped intentionally-removed register — the
//!   coordinator's dispatch gate and the secondary-reconnect guard
//!   consult `is_intentionally_removed()` so the scanner cannot
//!   rediscover the unpaired device into a
//!   reconnect/pair/remove loop; the register lives only in this
//!   process (an application restart clears it);
//! * shutdown safety: `begin_shutdown()` freezes the failure-path
//!   policies (the exit path stays available — it IS the shutdown
//!   path); a failed removal is logged and the caller continues.

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::logging::Logger;

/// The canonical backend remove path (`backend.remove(mac)`).
pub trait RemovalBackend: Send + Sync {
    /// One removal; false when it failed (the device stays paired).
    fn remove(&self, mac: &str) -> bool;
}

/// `REMOVAL.*` (all default false — the existing behavior is
/// preserved unless a policy is explicitly enabled).
#[derive(Debug, Clone, Copy, Default)]
pub struct RemovalSettings {
    pub on_exit: bool,
    pub on_asha_failure: bool,
    pub on_connect_failure: bool,
    pub on_retry_exhausted: bool,
    pub on_unexpected_disconnect: bool,
}

impl RemovalSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let getb = |k: &str| {
            resolver
                .get(k, asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(false)
        };
        Self {
            on_exit: getb("REMOVAL.ON_EXIT"),
            on_asha_failure: getb("REMOVAL.ON_ASHA_FAILURE"),
            on_connect_failure: getb("REMOVAL.ON_CONNECT_FAILURE"),
            on_retry_exhausted: getb("REMOVAL.ON_RETRY_EXHAUSTED"),
            on_unexpected_disconnect: getb("REMOVAL.ON_UNEXPECTED_DISCONNECT"),
        }
    }
}

/// One register record (`{'policy', 'reason', 'ts'}`).
#[derive(Debug, Clone)]
pub struct RemovedRecord {
    pub policy: &'static str,
    pub reason: String,
    pub ts: Instant,
}

pub struct RemovalPolicy {
    settings: RemovalSettings,
    backend: Arc<dyn RemovalBackend>,
    /// mac (lowercase) → record; session-scoped runtime state.
    removed: Mutex<HashMap<String, RemovedRecord>>,
    shutdown: AtomicBool,
    logger: Logger,
}

impl RemovalPolicy {
    pub fn new(
        settings: RemovalSettings,
        backend: Arc<dyn RemovalBackend>,
        logger: Logger,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            backend,
            removed: Mutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
            logger,
        })
    }

    /// `begin_shutdown()`: freeze the failure-path removals; the exit
    /// path stays available.
    pub fn begin_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    /// `is_intentionally_removed(mac)` (manager.py:893's guard).
    pub fn is_intentionally_removed(&self, mac: &str) -> bool {
        self.removed
            .lock_recover()
            .contains_key(&mac.trim().to_ascii_lowercase())
    }

    /// `removed_devices()`: a register snapshot (diagnostics/tests).
    pub fn removed_devices(&self) -> HashMap<String, RemovedRecord> {
        self.removed.lock_recover().clone()
    }

    /// `remove_for_exit()`: every connected device at terminal
    /// shutdown (the caller supplies the connected list — the Python's
    /// `device_manager.list_connected()`). Returns the number of
    /// attempted removals; never fails the caller.
    pub fn remove_for_exit(&self, connected: &[String]) -> usize {
        if !self.settings.on_exit {
            return 0;
        }
        let mut attempted = 0;
        for mac in connected {
            if self.remove(mac, "ON_EXIT", "application exit") {
                attempted += 1;
            }
        }
        attempted
    }

    /// `remove_for_asha_failure(macs)`: the session's devices on an
    /// unrecoverable ASHA session failure, before the restart request.
    pub fn remove_for_asha_failure(&self, macs: &[String]) -> usize {
        if !self.settings.on_asha_failure {
            return 0;
        }
        let mut attempted = 0;
        for mac in macs {
            if self.remove(mac, "ON_ASHA_FAILURE", "unrecoverable ASHA session failure") {
                attempted += 1;
            }
        }
        attempted
    }

    /// `remove_for_connection_failure(mac, permanent, retry_exhausted)`:
    /// the two separate classifications; a permanently classified
    /// failure never consumes the retry-exhausted policy and vice
    /// versa.
    pub fn remove_for_connection_failure(
        &self,
        mac: &str,
        permanent: bool,
        retry_exhausted: bool,
    ) -> bool {
        let (policy, enabled) = if permanent {
            ("ON_CONNECT_FAILURE", self.settings.on_connect_failure)
        } else if retry_exhausted {
            ("ON_RETRY_EXHAUSTED", self.settings.on_retry_exhausted)
        } else {
            return false;
        };
        if !enabled {
            return false;
        }
        self.remove(mac, policy, "connection attempt failed")
    }

    /// `remove_for_unexpected_disconnect(mac)` (manager.py:864-878):
    /// a monitor-reported device loss while the application keeps
    /// running. The echo check: a mac already removed by an earlier
    /// policy decision this session is the monitor's echo, not a new
    /// decision.
    pub fn remove_for_unexpected_disconnect(&self, mac: &str) -> bool {
        if !self.settings.on_unexpected_disconnect {
            return false;
        }
        if self.is_intentionally_removed(mac) {
            return false;
        }
        self.remove(mac, "ON_UNEXPECTED_DISCONNECT", "unexpected disconnect")
    }

    /// `_remove(mac, policy, reason)`: one policy-gated backend
    /// removal — the shutdown barrier (except the exit path), the
    /// per-mac dedup, the backend call, the register write.
    fn remove(&self, mac: &str, policy: &'static str, reason: &str) -> bool {
        let mac = mac.trim();
        if mac.is_empty() {
            return false;
        }
        {
            let removed = self.removed.lock_recover();
            if self.shutdown.load(Ordering::SeqCst) && policy != "ON_EXIT" {
                self.logger.debug(&format!(
                    "[REMOVAL] {policy} skipped for {mac}: shutdown barrier"
                ));
                return false;
            }
            if removed.contains_key(&mac.to_ascii_lowercase()) {
                return false;
            }
        }
        if !self.backend.remove(mac) {
            // A failed removal never prevents shutdown or the caller's
            // flow; the device stays paired and the failure is visible.
            self.logger.warn(&format!(
                "[REMOVAL] {policy}: removing {mac} failed; device left paired"
            ));
            return false;
        }
        self.removed.lock_recover().insert(
            mac.to_ascii_lowercase(),
            RemovedRecord {
                policy,
                reason: reason.to_string(),
                ts: Instant::now(),
            },
        );
        self.logger.info(&format!(
            "[REMOVAL] {policy}: device {mac} removed from BlueZ ({reason}); it will not be \
             reconnected until the application restarts"
        ));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingBackend {
        fail: Mutex<Vec<String>>,
        calls: Mutex<Vec<String>>,
    }

    impl RemovalBackend for RecordingBackend {
        fn remove(&self, mac: &str) -> bool {
            self.calls.lock().unwrap().push(mac.to_string());
            !self.fail.lock().unwrap().iter().any(|m| m == mac)
        }
    }

    fn backend() -> Arc<RecordingBackend> {
        Arc::new(RecordingBackend {
            fail: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
        })
    }

    fn policy(settings: RemovalSettings, backend: Arc<RecordingBackend>) -> Arc<RemovalPolicy> {
        RemovalPolicy::new(settings, backend, Logger::new("REMOVAL"))
    }

    #[test]
    fn every_policy_is_independent_and_default_off() {
        // DeviceRemovalSettings: every policy defaults to false;
        // enabling one never enables another.
        let b = backend();
        let p = policy(RemovalSettings::default(), Arc::clone(&b));
        assert_eq!(p.remove_for_exit(&["AA".into()]), 0);
        assert_eq!(p.remove_for_asha_failure(&["AA".into()]), 0);
        assert!(!p.remove_for_connection_failure("AA", true, false));
        assert!(!p.remove_for_connection_failure("AA", false, true));
        assert!(!p.remove_for_unexpected_disconnect("AA"));
        assert!(b.calls.lock().unwrap().is_empty());

        let p = policy(
            RemovalSettings {
                on_unexpected_disconnect: true,
                ..RemovalSettings::default()
            },
            Arc::clone(&b),
        );
        assert!(p.remove_for_unexpected_disconnect("AA"));
        // The other policies stay off.
        assert_eq!(p.remove_for_exit(&["AA".into()]), 0);
    }

    #[test]
    fn removal_registers_dedups_and_normalizes() {
        let b = backend();
        let p = policy(
            RemovalSettings {
                on_unexpected_disconnect: true,
                ..RemovalSettings::default()
            },
            Arc::clone(&b),
        );
        assert!(p.remove_for_unexpected_disconnect("AA:BB"));
        // The echo: a second call for the same (case-insensitive) mac
        // is the monitor's echo, not a new decision.
        assert!(!p.remove_for_unexpected_disconnect("aa:bb"));
        assert_eq!(b.calls.lock().unwrap().len(), 1);
        // The register is keyed by the LOWERCASED mac.
        assert!(p.is_intentionally_removed("AA:bb"));
        assert!(p.removed_devices().contains_key("aa:bb"));
        // Device-specific: another mac is untouched.
        assert!(!p.is_intentionally_removed("CC:DD"));
    }

    #[test]
    fn backend_failure_never_registers_or_fails_the_caller() {
        let b = backend();
        b.fail.lock().unwrap().push("AA".into());
        let p = policy(
            RemovalSettings {
                on_unexpected_disconnect: true,
                ..RemovalSettings::default()
            },
            Arc::clone(&b),
        );
        assert!(!p.remove_for_unexpected_disconnect("AA"));
        assert!(!p.is_intentionally_removed("AA"));
        // A later successful removal still works.
        assert!(p.remove_for_unexpected_disconnect("BB"));
    }

    #[test]
    fn shutdown_barrier_freezes_failure_paths_but_not_exit() {
        let b = backend();
        let p = policy(
            RemovalSettings {
                on_exit: true,
                on_unexpected_disconnect: true,
                ..RemovalSettings::default()
            },
            Arc::clone(&b),
        );
        p.begin_shutdown();
        assert!(!p.remove_for_unexpected_disconnect("AA"));
        // The exit path IS the shutdown path: it stays available.
        assert_eq!(p.remove_for_exit(&["AA".into(), "BB".into()]), 2);
    }

    #[test]
    fn connection_failure_classifications_are_separate() {
        let b = backend();
        let p = policy(
            RemovalSettings {
                on_connect_failure: true,
                ..RemovalSettings::default()
            },
            Arc::clone(&b),
        );
        // A permanently classified failure consumes ON_CONNECT_FAILURE.
        assert!(p.remove_for_connection_failure("AA", true, false));
        // The retry-exhausted policy stays off.
        assert!(!p.remove_for_connection_failure("BB", false, true));
        // Neither classification without one of the flags set.
        assert!(!p.remove_for_connection_failure("CC", false, false));
    }
}
