// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pairing and bonding diagnostics (R4) + the lost-bond failure
//! classifier (R6) of the BlueCaster reconnection investigation.
//!
//! R4 — observability: one log line per pairing event carrying what a
//! diagnosis actually needs: the outcome, BlueZ's `Paired`/`Trusted`
//! state, whether the app can CONFIRM a persistent bond exists, and
//! the device's identity/object-path addresses. BlueCaster's
//! "paired and bonded (identity key received, N bonds stored)" line
//! reports BTstack's internals; BlueZ owns that information on Linux
//! and does NOT expose the IRK/LTK over D-Bus, so the honest
//! equivalent is what [`bond_log_line`] renders: the paired/trusted
//! state (a bond the kernel stored) WITHOUT claiming key material.
//!
//! R6 — classification: given a failed Pair/Connect's D-Bus error
//! name+message, [`classify_failure`] decides whether the evidence
//! JUSTIFIES deleting the stored bond and re-pairing (BlueCaster's
//! "key missing" triage). The contract is FAIL-CLOSED: only an error
//! that explicitly carries a missing-key marker classifies as
//! [`FailureClass::MissingKey`]; an authentication failure without
//! that marker is [`FailureClass::AuthFailure`] (keep the bond); a
//! timeout or transport error is [`FailureClass::Transient`] (keep
//! the bond); anything unmappable is [`FailureClass::Unknown`] (keep
//! the bond). [`should_repair`] is true ONLY for `MissingKey`.
//!
//! Documented BlueZ limitation (R6): `org.bluez.Error` replies carry
//! human-readable messages (`br-connection-authentication-failed`,
//! "Operation already in progress", ...), never the HCI reason code
//! (0x06 PIN or Key Missing) that BlueCaster's own stack sees. The
//! markers below are the only strings a Linux app can key on; a
//! device that lost its bond may therefore surface as a plain
//! authentication failure — in that case the bond is KEPT and the
//! failure is retried/reported, never auto-deleted. Deleting a valid
//! bond on weak evidence is the worse failure.

use crate::settings::DbusSettings;

/// One pairing event's outcome (R4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairOutcome {
    /// A Pair request was issued.
    Initiated,
    /// Pairing completed (BlueZ reports the transition).
    Completed,
    /// Pairing failed — the string is the rendered D-Bus error.
    Failed(String),
}

/// The bond-relevant state of a device, as BlueZ reports it (R4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BondSnapshot {
    /// Device1.Paired — the kernel holds a bond for this device.
    pub paired: bool,
    /// Device1.Trusted, when the app reads it (None = not read).
    pub trusted: Option<bool>,
    /// Whether the app can CONFIRM a persistent bond: BlueZ exposes
    /// Paired but never the keys themselves — this flag is Paired as
    /// observed on a live Device1 object (not a cache).
    pub bonded_confirmed: bool,
    /// The identity address the device is known by (Device1.Address).
    pub address: Option<String>,
    /// The Device1 object path (encodes the current RPA when one is
    /// in use).
    pub object_path: Option<String>,
}

/// The R4 log line. One line, all facts, no key-material claims:
/// `[PAIR-DIAG] AA:..: pair completed; Paired=true Trusted=true bond=confirmed; addr AA:.. (path /org/bluez/hci0/dev_..)`.
pub fn bond_log_line(mac: &str, outcome: &PairOutcome, snapshot: &BondSnapshot) -> String {
    let outcome_text = match outcome {
        PairOutcome::Initiated => "pair initiated".to_owned(),
        PairOutcome::Completed => "pair completed".to_owned(),
        PairOutcome::Failed(e) => format!("pair FAILED ({e})"),
    };
    let trusted = snapshot
        .trusted
        .map(|t| t.to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    let bond = if snapshot.bonded_confirmed {
        "confirmed"
    } else {
        "not confirmed"
    };
    let addr = snapshot.address.clone().unwrap_or_else(|| mac.to_owned());
    let path = snapshot.object_path.as_deref().unwrap_or("<no object>");
    format!(
        "[PAIR-DIAG] {mac}: {outcome_text}; Paired={} Trusted={trusted} bond={bond}; \
         addr {addr} (path {path}) — key material is owned by BlueZ and not exposed",
        snapshot.paired
    )
}

/// The R6 failure classification. FAIL-CLOSED: only an explicit
/// missing-key marker repairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// The error explicitly says the peer lost the key (a missing-key
    /// marker in the message). The ONLY class that justifies deleting
    /// the bond and re-pairing.
    MissingKey,
    /// An authentication failure WITHOUT the missing-key marker: the
    /// device refused the stored key or the procedure; keep the bond.
    AuthFailure,
    /// Timeouts, transport errors, "in progress": says nothing about
    /// the bond. Keep it.
    Transient,
    /// Unmappable. Keep the bond (fail closed).
    Unknown,
}

/// The message markers of a peer that lost its key. BlueZ does not
/// send HCI reason codes over D-Bus; these spellings (bluetoothd's
/// and the kernel's log texts) are the only evidence available.
pub const MISSING_KEY_MARKERS: [&str; 3] = ["pin or key missing", "pinorkeymissing", "key missing"];

/// Authentication-failure markers (without a missing-key marker).
pub const AUTH_MARKERS: [&str; 2] = ["authentication-failed", "authentication failed"];

/// Transient markers: timeouts / busy / transport.
pub const TRANSIENT_MARKERS: [&str; 4] =
    ["timeout", "timed out", "already in progress", "in progress"];

/// Classify a failed call's D-Bus error name + message (R6).
/// Order matters: missing-key wins over authentication (a real
/// key-missing failure is ALSO an authentication failure on the
/// wire); then authentication; then transient; else Unknown.
pub fn classify_failure(error_name: &str, message: &str) -> FailureClass {
    let hay = format!("{error_name} {message}").to_ascii_lowercase();
    if MISSING_KEY_MARKERS.iter().any(|m| hay.contains(m)) {
        return FailureClass::MissingKey;
    }
    if AUTH_MARKERS.iter().any(|m| hay.contains(m)) {
        return FailureClass::AuthFailure;
    }
    if TRANSIENT_MARKERS.iter().any(|m| hay.contains(m)) {
        return FailureClass::Transient;
    }
    FailureClass::Unknown
}

/// R6 policy: should the stored bond be deleted and the device
/// re-paired? ONLY on a CONFIRMED missing-key failure — one bounded
/// re-pair, exactly as BlueCaster's triage ("a bond the device lost
/// is deleted and pairing repeated once"). Everything else keeps the
/// bond.
pub fn should_repair(class: FailureClass) -> bool {
    matches!(class, FailureClass::MissingKey)
}

/// The full R6 recovery decision from a rendered failure. Convenience
/// wrapper: classify + policy. `Some(())` = delete bond, re-pair
/// once; `None` = keep the bond (retry/report instead).
pub fn recovery_action(error_name: &str, message: &str) -> Option<FailureClass> {
    let class = classify_failure(error_name, message);
    should_repair(class).then_some(class)
}

/// The marker list from settings (kept for a future
/// `DBUS.MISSING_KEY_MARKERS` registry key; today the constants
/// above are the contract). Reads nothing the settings do not carry.
pub fn markers_from_settings(_settings: &DbusSettings) -> [&'static str; 3] {
    MISSING_KEY_MARKERS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(paired: bool, trusted: Option<bool>) -> BondSnapshot {
        BondSnapshot {
            paired,
            trusted,
            bonded_confirmed: paired,
            address: Some("AA:BB:CC:DD:EE:11".to_owned()),
            object_path: Some("/org/bluez/hci0/dev_5C_09_B0_21_F6_95".to_owned()),
        }
    }

    #[test]
    fn the_log_line_carries_every_diagnostic_fact() {
        let line = bond_log_line(
            "AA:BB:CC:DD:EE:11",
            &PairOutcome::Completed,
            &snap(true, Some(true)),
        );
        assert!(line.contains("pair completed"));
        assert!(line.contains("Paired=true"));
        assert!(line.contains("Trusted=true"));
        assert!(line.contains("bond=confirmed"));
        assert!(line.contains("dev_5C_09_B0_21_F6_95"));
        // The honesty clause: never claim key material.
        assert!(line.contains("owned by BlueZ and not exposed"));
        // A failure keeps its error rendering.
        let line = bond_log_line(
            "AA:BB:CC:DD:EE:11",
            &PairOutcome::Failed("br-connection-authentication-failed".into()),
            &snap(false, None),
        );
        assert!(line.contains("FAILED"));
        assert!(line.contains("Trusted=unknown"));
        assert!(line.contains("bond=not confirmed"));
    }

    #[test]
    fn a_missing_key_marker_classifies_missing_key_and_repairs() {
        let class = classify_failure(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed: PIN or Key Missing",
        );
        assert_eq!(class, FailureClass::MissingKey);
        assert!(should_repair(class));
        assert_eq!(
            recovery_action(
                "org.bluez.Error.Failed",
                "le-connection-aborted-by-local-host: pin or key missing"
            ),
            Some(FailureClass::MissingKey)
        );
    }

    #[test]
    fn an_auth_failure_without_the_marker_keeps_the_bond() {
        let class = classify_failure(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed",
        );
        assert_eq!(class, FailureClass::AuthFailure);
        assert!(
            !should_repair(class),
            "no evidence of a lost key — fail closed"
        );
        assert_eq!(
            recovery_action(
                "org.bluez.Error.Failed",
                "br-connection-authentication-failed"
            ),
            None
        );
    }

    #[test]
    fn transient_failures_keep_the_bond() {
        for msg in [
            "Operation already in progress",
            "br-connection-profile-unavailable: timed out",
        ] {
            let class = classify_failure("org.bluez.Error.Failed", msg);
            assert_eq!(class, FailureClass::Transient, "{msg}");
            assert!(!should_repair(class));
        }
    }

    #[test]
    fn unmappable_errors_fail_closed() {
        let class = classify_failure("org.bluez.Error.Failed", "something odd happened");
        assert_eq!(class, FailureClass::Unknown);
        assert!(!should_repair(class));
        // Empty error, empty message: still fail closed.
        assert_eq!(classify_failure("", ""), FailureClass::Unknown);
    }

    #[test]
    fn the_marker_search_is_case_insensitive() {
        assert_eq!(
            classify_failure("x", "PIN OR KEY MISSING"),
            FailureClass::MissingKey
        );
    }
}
