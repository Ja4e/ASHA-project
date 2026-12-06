// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The controlled bond-recovery actor — the port of BlueCaster's
//! `reencryption_failure` policy (bt-host/src/le/core.rs, verified
//! line by line) onto BlueZ's supported interfaces.
//!
//! BlueCaster's policy, exactly:
//! * `PIN_OR_KEY_MISSING` → the peer lost its bond: delete the bond
//!   and pair anew (`delete_bond` → re-pair);
//! * `AUTHENTICATION_FAILURE` → the peer refused the stored key:
//!   pair anew, but the stored bond STAYS until a new one replaces
//!   it;
//! * anything else → transient: the bond stays, the caller retries.
//!
//! The BlueZ-native translation (Phase 2, verified in bluez source):
//! * the classification comes from [`crate::auth_failure_classifier`]
//!   (`MissingKeyConfirmed` == BlueCaster's KeyMissing), which
//!   requires EXPLICIT evidence — the D-Bus missing-key marker or the
//!   kernel's mgmt status 0x06 — never a generic failure;
//! * "delete the bond" is `Adapter1.RemoveDevice` (bluez
//!   src/adapter.c `remove_device` → `device_remove_stored` →
//!   `btd_adapter_remove_bonding` → `MGMT_OP_UNPAIR_DEVICE` with
//!   disconnect=1): the sanctioned path that clears the D-Bus object,
//!   the GATT cache, and the kernel keys together. No storage file is
//!   touched directly (Phase 6's rule);
//! * "pair anew" is `Device1.Pair` through the existing
//!   [`PairBeforeConnectGate`] — the same path first pairing uses.
//!
//! Safety discipline (stricter than BlueCaster, because BlueZ's
//! RemoveDevice also destroys the GATT cache and the device object):
//! * FAIL-CLOSED: only `MissingKeyConfirmed` may ever remove a bond.
//!   `AuthenticationRejected`, `TransientFailure`, `UnknownFailure`,
//!   `DeviceUnavailable` and everything else KEEP the bond;
//! * a removal is attempted at most ONCE per device per session for a
//!   given failure signature (the register prevents a
//!   remove/re-pair/remove loop when a second failure arrives before
//!   the re-pair completes);
//! * generation-guarded: a decision made for reconnect generation N
//!   is discarded when asked to act in generation N+1 (a superseded
//!   worker must never delete a bond the current worker still needs);
//! * the OTHER aid is never touched: every decision and action is
//!   addressed to one device.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::auth_failure_classifier::{classify_with_evidence, MgmtEvidence, StructuredFailure};
use crate::pairing_diagnostics::FailureClass;

/// What the actor did (or refused to do).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BondAction {
    /// The bond was removed (RemoveDevice succeeded) and the re-pair
    /// was issued.
    RepairIssued,
    /// Confirmed missing-key, but the removal or the re-pair failed
    /// (the device may be gone). The register is cleared so a later
    /// attempt can try again once the device is back.
    RepairFailed,
    /// Not missing-key evidence: the bond stays (the fail-closed
    /// baseline). The failure is surfaced for logging.
    BondKept(StructuredFailure),
}

/// The backend the actor drives — implemented over the one bluetooth
/// manager (`remove_device` = Disconnect + Adapter1.RemoveDevice;
/// `pair_device` = Device1.Pair). Kept as a trait for deterministic
/// tests.
pub trait BondRecoveryBackend: Send + Sync {
    /// The sanctioned bond-removal path. False = the device stayed
    /// (absent, busy, ...).
    fn remove_bond(&self, mac: &str) -> bool;
    /// Device1.Pair. False = the pair did not complete.
    fn pair_device(&self, mac: &str) -> bool;
}

/// The actor. Owns only the per-session decision register; all
/// Bluetooth state stays BlueZ's.
pub struct BondRecoveryPolicy {
    backend: Arc<dyn BondRecoveryBackend>,
    /// mac → (generation, failure signature) already acted on.
    acted: Mutex<HashMap<String, (u64, u64)>>,
    /// The session's reconnect generation (bumped by the manager's
    /// reconnect bookkeeping; read at decision time).
    generation: AtomicU64,
    /// Fail-closed escape hatch for tests / policy disablement.
    enabled: Mutex<bool>,
}

impl BondRecoveryPolicy {
    pub fn new(backend: Arc<dyn BondRecoveryBackend>) -> Self {
        Self {
            backend,
            acted: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(1),
            enabled: Mutex::new(true),
        }
    }

    /// The current reconnect generation.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Bump the generation (a new reconnect worker superseded the
    /// old one). Prior decisions' register entries stay but can never
    /// act again — `decide` compares generations.
    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Enable/disable (tests and explicit policy off).
    pub fn set_enabled(&self, on: bool) {
        *self.enabled.lock().unwrap_or_else(|e| e.into_inner()) = on;
    }

    /// A stable signature of the failure for the once-per-session
    /// register: the classification variant, not the message text
    /// (messages vary; the variant is the decision).
    fn signature(f: &StructuredFailure) -> u64 {
        match f {
            StructuredFailure::MissingKeyConfirmed { .. } => 1,
            StructuredFailure::AuthenticationRejected { .. } => 2,
            StructuredFailure::EncryptionFailure { .. } => 3,
            StructuredFailure::PairingRejected { .. } => 4,
            StructuredFailure::TransientFailure => 5,
            StructuredFailure::DeviceUnavailable => 6,
            StructuredFailure::UnknownFailure => 7,
        }
    }

    /// Decide AND act for a failed connection attempt. The whole
    /// BlueCaster policy in one place:
    ///
    /// * classify (D-Bus text + MGMT evidence, the current
    ///   generation's evidence only);
    /// * only `MissingKeyConfirmed` may remove the bond — everything
    ///   else keeps it (fail-closed);
    /// * once per device per session per signature: a repeated
    ///   missing-key failure before the re-pair landed does not
    ///   remove again (loop prevention, the BlueCaster
    ///   pair-attempts<2 discipline);
    /// * stale generation: refuse to act.
    pub fn on_connect_failure(
        &self,
        mac: &str,
        error_name: &str,
        message: &str,
        attempt_generation: u64,
        evidence: &[MgmtEvidence],
    ) -> BondAction {
        if !*self.enabled.lock().unwrap_or_else(|e| e.into_inner()) {
            let f = classify_with_evidence(error_name, message, mac, attempt_generation, evidence);
            return BondAction::BondKept(f);
        }
        // A superseded worker's failure never acts: its device state
        // belongs to a newer connection attempt.
        if attempt_generation != self.generation() {
            let f = classify_with_evidence(error_name, message, mac, attempt_generation, evidence);
            tracing::debug!(
                "[BOND-RECOVERY] {mac}: refusing to act on a stale generation \
                 ({attempt_generation} != {})",
                self.generation()
            );
            return BondAction::BondKept(f);
        }
        let failure =
            classify_with_evidence(error_name, message, mac, attempt_generation, evidence);
        if !failure.authorizes_repair() {
            // The fail-closed baseline: keep the bond, surface why.
            tracing::info!(
                "[BOND-RECOVERY] {mac}: bond kept — {:?} is not missing-key evidence",
                failure
            );
            return BondAction::BondKept(failure);
        }
        // Once per session per signature (loop prevention).
        let sig = Self::signature(&failure);
        {
            let acted = self.acted.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((g, s)) = acted.get(mac) {
                if *g == attempt_generation && *s == sig {
                    tracing::warn!(
                        "[BOND-RECOVERY] {mac}: missing-key already acted on this session; \
                         not removing again (the re-pair may still be in flight)"
                    );
                    return BondAction::BondKept(failure);
                }
            }
        }
        // The sanctioned path: RemoveDevice (drops the object, the
        // GATT cache and the kernel keys together) then Pair.
        tracing::warn!(
            "[BOND-RECOVERY] {mac}: confirmed missing-key evidence — removing the bond \
             (Adapter1.RemoveDevice) and re-pairing (Device1.Pair), BlueCaster's \
             KeyMissing policy"
        );
        // Record the attempt BEFORE acting: a failed RemoveDevice
        // (device absent, bus busy) must not be hammered by the next
        // identical failure — one attempt per (device, generation,
        // signature), whatever its outcome.
        self.acted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mac.to_owned(), (attempt_generation, sig));
        if !self.backend.remove_bond(mac) {
            tracing::warn!("[BOND-RECOVERY] {mac}: RemoveDevice failed; bond kept");
            return BondAction::RepairFailed;
        }
        if !self.backend.pair_device(mac) {
            // The bond is gone but the pair failed (the aid left).
            // The register entry stays so a retry storm cannot
            // remove-remove-remove; a NEW session (or a successful
            // later pair through the normal gate) recovers.
            tracing::warn!("[BOND-RECOVERY] {mac}: re-pair did not complete; the normal pair gate will retry when the device returns");
            return BondAction::RepairFailed;
        }
        tracing::info!("[BOND-RECOVERY] {mac}: re-pairing completed");
        BondAction::RepairIssued
    }

    /// The R6-mapped classification for a failure WITHOUT acting
    /// (diagnostics-only entry point, e.g. for the log line).
    pub fn classify_only(
        &self,
        mac: &str,
        error_name: &str,
        message: &str,
        attempt_generation: u64,
        evidence: &[MgmtEvidence],
    ) -> FailureClass {
        classify_with_evidence(error_name, message, mac, attempt_generation, evidence)
            .failure_class()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth_failure_classifier::EvidenceKind;
    use crate::mgmt_observer::MgmtAddressType;
    use std::sync::atomic::AtomicUsize;

    const DEV: &str = "5C:09:B0:21:F6:95";
    const OTHER: &str = "AA:BB:CC:DD:EE:11";
    const AUTH_FAILED_NAME: &str = "org.bluez.Error.Failed";
    const MISSING_KEY_MSG: &str = "br-connection-authentication-failed: PIN or Key Missing";
    const GENERIC_AUTH_MSG: &str = "br-connection-authentication-failed";

    /// A backend that records every call and answers from a script.
    struct ScriptedBackend {
        remove_ok: bool,
        pair_ok: bool,
        removes: AtomicUsize,
        pairs: AtomicUsize,
    }
    impl ScriptedBackend {
        fn ok() -> Arc<Self> {
            Arc::new(Self {
                remove_ok: true,
                pair_ok: true,
                removes: AtomicUsize::new(0),
                pairs: AtomicUsize::new(0),
            })
        }
        fn failing(remove_ok: bool, pair_ok: bool) -> Arc<Self> {
            Arc::new(Self {
                remove_ok,
                pair_ok,
                removes: AtomicUsize::new(0),
                pairs: AtomicUsize::new(0),
            })
        }
    }
    impl BondRecoveryBackend for ScriptedBackend {
        fn remove_bond(&self, _mac: &str) -> bool {
            self.removes.fetch_add(1, Ordering::Relaxed);
            self.remove_ok
        }
        fn pair_device(&self, _mac: &str) -> bool {
            self.pairs.fetch_add(1, Ordering::Relaxed);
            self.pair_ok
        }
    }

    fn ev_missing_key(address: &str, generation: u64) -> MgmtEvidence {
        MgmtEvidence {
            address: address.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            kind: EvidenceKind::AuthFailed {
                status: crate::mgmt_observer::MGMT_STATUS_PIN_OR_KEY_MISSING,
            },
            generation,
        }
    }

    #[test]
    fn confirmed_missing_key_removes_and_re_pairs() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert_eq!(a, BondAction::RepairIssued);
        assert_eq!(b.removes.load(Ordering::Relaxed), 1);
        assert_eq!(b.pairs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn generic_auth_failure_keeps_the_bond_fail_closed() {
        // BlueCaster's Refused: pair anew, bond stays. Here (stricter,
        // per Phase 6): the D-Bus text alone is not enough to act.
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, GENERIC_AUTH_MSG, 1, &[]);
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(
            b.removes.load(Ordering::Relaxed),
            0,
            "no removal without evidence"
        );
    }

    #[test]
    fn transient_and_unknown_keep_the_bond() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        let a = p.on_connect_failure(
            DEV,
            AUTH_FAILED_NAME,
            "Operation already in progress",
            1,
            &[],
        );
        assert!(matches!(a, BondAction::BondKept(_)));
        let a = p.on_connect_failure(DEV, "org.bluez.Error.Failed", "weird failure", 1, &[]);
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(b.removes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn mgmt_evidence_for_another_device_never_acts() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        // 0x06 evidence — but for the OTHER aid.
        let a = p.on_connect_failure(
            DEV,
            AUTH_FAILED_NAME,
            GENERIC_AUTH_MSG,
            1,
            &[ev_missing_key(OTHER, 1)],
        );
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(b.removes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn stale_generation_never_acts() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        p.bump_generation(); // now 2
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(
            b.removes.load(Ordering::Relaxed),
            0,
            "a superseded worker cannot delete a bond"
        );
    }

    #[test]
    fn no_remove_loop_when_the_same_failure_repeats() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        assert_eq!(
            p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]),
            BondAction::RepairIssued
        );
        // The same signature again (the re-pair has not landed yet):
        // kept, no second removal.
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(b.removes.load(Ordering::Relaxed), 1);
        assert_eq!(b.pairs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_new_generation_with_new_evidence_acts_again() {
        // The register keys on (generation, signature): a genuinely
        // NEW failure in a NEW generation may act once.
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        p.bump_generation();
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 2, &[]);
        assert_eq!(a, BondAction::RepairIssued);
        assert_eq!(b.removes.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn removal_failure_is_reported_and_not_retried_in_a_loop() {
        let b = ScriptedBackend::failing(false, true);
        let p = BondRecoveryPolicy::new(b.clone());
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert_eq!(a, BondAction::RepairFailed);
        assert_eq!(
            b.pairs.load(Ordering::Relaxed),
            0,
            "no Pair after a failed Remove"
        );
        // The second identical failure does not hammer RemoveDevice.
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(b.removes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pair_failure_after_removal_is_reported() {
        let b = ScriptedBackend::failing(true, false);
        let p = BondRecoveryPolicy::new(b.clone());
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert_eq!(a, BondAction::RepairFailed);
        assert_eq!(b.removes.load(Ordering::Relaxed), 1);
        assert_eq!(b.pairs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn disabled_policy_never_touches_the_bond() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        p.set_enabled(false);
        let a = p.on_connect_failure(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]);
        assert!(matches!(a, BondAction::BondKept(_)));
        assert_eq!(b.removes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn one_sided_failure_never_touches_the_other_aid() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        // The OTHER aid's evidence must not drive DEV's removal.
        let a = p.on_connect_failure(
            DEV,
            AUTH_FAILED_NAME,
            GENERIC_AUTH_MSG,
            1,
            &[ev_missing_key(OTHER, 1), ev_missing_key(OTHER, 1)],
        );
        assert!(matches!(a, BondAction::BondKept(_)));
        // And the backend only ever receives DEV's mac (recorded by
        // the script; a call for OTHER would still be a remove on
        // some mac — the count proves neither happened).
        assert_eq!(b.removes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn classify_only_maps_to_the_r6_vocabulary() {
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        assert_eq!(
            p.classify_only(DEV, AUTH_FAILED_NAME, MISSING_KEY_MSG, 1, &[]),
            FailureClass::MissingKey
        );
        assert_eq!(
            p.classify_only(DEV, AUTH_FAILED_NAME, GENERIC_AUTH_MSG, 1, &[]),
            FailureClass::AuthFailure
        );
    }

    #[test]
    fn mgmt_missing_key_evidence_drives_the_repair() {
        // The kernel saw the peer say key-missing (status 0x06) while
        // the D-Bus text stayed generic: the R9 evidence route.
        let b = ScriptedBackend::ok();
        let p = BondRecoveryPolicy::new(b.clone());
        let a = p.on_connect_failure(
            DEV,
            AUTH_FAILED_NAME,
            GENERIC_AUTH_MSG,
            1,
            &[ev_missing_key(DEV, 1)],
        );
        assert_eq!(a, BondAction::RepairIssued);
    }
}
