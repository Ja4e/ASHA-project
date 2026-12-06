// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R9: the structured authentication-failure classifier — correlating
//! a failed BlueZ D-Bus operation with supplementary MGMT evidence
//! (from [`crate::mgmt_observer`]) to classify the failure precisely,
//! without ever weakening the R6 fail-closed baseline.
//!
//! The problem R9 solves: BlueZ D-Bus errors carry human-readable
//! text ("br-connection-authentication-failed"), never the HCI/mgmt
//! status code. The R6 classifier therefore treats a plain
//! authentication failure as "keep the bond" — correct, but it also
//! means an aid that genuinely lost its bond can never be
//! auto-recovered. The MGMT observer (R8) sees what the kernel saw:
//! `Authentication Failed (0x0011)` carries the mgmt status code
//! (0x06 PIN or Key Missing versus 0x04 Authentication Failed), and
//! `Device Disconnected (0x000C)` carries reason 0x04 (terminated
//! due to authentication failure). Correlating the two gives an
//! evidence-backed classification.
//!
//! Correlation discipline (the security-critical part):
//! * an MGMT event correlates ONLY when the address matches the
//!   device the D-Bus failure named — AND the event's observation
//!   falls inside the attempt's correlation window (the D-Bus failure
//!   and the kernel event must be about the same attempt);
//! * a stale event (observed BEFORE the attempt began, or arriving
//!   tagged with an older reconnect generation) NEVER counts;
//! * ambiguous or missing evidence NEVER upgrades a classification:
//!   [`FailureClass::MissingKey`] requires the explicit mgmt status
//!   0x06 (or an explicit missing-key marker in the D-Bus text) —
//!   everything else keeps the R6 fail-closed behavior exactly.
//!
//! BlueZ remains the bond owner: the classifier only DECIDES; the
//! caller (if it chooses to act) unpairs/re-pairs through BlueZ.

use crate::mgmt_observer::{
    MgmtAddressType, MgmtEvent, MGMT_STATUS_AUTH_FAILED, MGMT_STATUS_PIN_OR_KEY_MISSING,
};
use crate::pairing_diagnostics::{classify_failure, FailureClass};

/// One piece of MGMT evidence tied to a device and a moment. Built by
/// the app from [`MgmtObserver`] events (the observer itself stays
/// device-agnostic; correlating to a device is this module's job).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgmtEvidence {
    /// The device address the event carried (as the kernel resolved
    /// it: the IDENTITY for known IRKs, the RPA otherwise).
    pub address: String,
    /// The address type (LE Random for RPAs).
    pub address_type: MgmtAddressType,
    /// What kind of evidence this is.
    pub kind: EvidenceKind,
    /// The reconnect generation the app was in when it OBSERVED the
    /// event (events observed during generation N belong to
    /// generation N; an attempt in generation N+1 must not use them).
    pub generation: u64,
}

/// What the MGMT event said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceKind {
    /// MGMT Authentication Failed with the given mgmt status code.
    AuthFailed { status: u8 },
    /// MGMT Device Disconnected with reason 0x04 (terminated due to
    /// authentication failure).
    DisconnectedAuthFailure,
    /// MGMT Connect Failed with the given mgmt status code.
    ConnectFailed { status: u8 },
    /// MGMT Device Disconnected with a non-auth reason (timeout,
    /// local, remote...): context, not key evidence.
    DisconnectedOther { reason: u8 },
}

impl MgmtEvidence {
    /// Build from an observer event when it is relevant to
    /// authentication failures; None for events that carry no
    /// failure evidence (Index Added, Device Found, ...).
    pub fn from_event(event: &MgmtEvent, generation: u64) -> Option<Self> {
        let (address, address_type, kind) = match event {
            MgmtEvent::AuthenticationFailed {
                address,
                address_type,
                status,
                ..
            } => (
                address.clone(),
                *address_type,
                EvidenceKind::AuthFailed { status: *status },
            ),
            MgmtEvent::DeviceDisconnected {
                address,
                address_type,
                reason,
                ..
            } => {
                let kind = match reason {
                    crate::mgmt_observer::DisconnectReason::TerminatedByAuthFailure => {
                        EvidenceKind::DisconnectedAuthFailure
                    }
                    crate::mgmt_observer::DisconnectReason::ConnectionTimeout => {
                        EvidenceKind::DisconnectedOther { reason: 0x01 }
                    }
                    crate::mgmt_observer::DisconnectReason::TerminatedByLocalHost => {
                        EvidenceKind::DisconnectedOther { reason: 0x02 }
                    }
                    crate::mgmt_observer::DisconnectReason::TerminatedByRemoteHost => {
                        EvidenceKind::DisconnectedOther { reason: 0x03 }
                    }
                    crate::mgmt_observer::DisconnectReason::Unspecified => {
                        EvidenceKind::DisconnectedOther { reason: 0x00 }
                    }
                    crate::mgmt_observer::DisconnectReason::Other(r) => {
                        EvidenceKind::DisconnectedOther { reason: *r }
                    }
                    crate::mgmt_observer::DisconnectReason::TerminatedByLocalHostForSuspend => {
                        EvidenceKind::DisconnectedOther { reason: 0x05 }
                    }
                };
                (address.clone(), *address_type, kind)
            }
            MgmtEvent::ConnectFailed {
                address,
                address_type,
                status,
                ..
            } => (
                address.clone(),
                *address_type,
                EvidenceKind::ConnectFailed { status: *status },
            ),
            _ => return None,
        };
        Some(Self {
            address,
            address_type,
            kind,
            generation,
        })
    }
}

/// The full structured classification (R9). Extends the R6 four with
/// the evidence-backed refinements; [`FailureClass`] remains the
/// decision vocabulary (should_repair still gates on MissingKey).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredFailure {
    /// CONFIRMED missing key: mgmt status 0x06 observed for this
    /// device in this generation, or the explicit D-Bus marker. The
    /// only class that authorizes a controlled re-pair.
    MissingKeyConfirmed { source: EvidenceSource },
    /// The peer rejected the stored key/procedure (mgmt 0x04
    /// authentication failed, no missing-key evidence): keep the
    /// bond, surface the failure.
    AuthenticationRejected { source: EvidenceSource },
    /// Encryption failed after a successful pairing (disconnected
    /// with reason 0x04 while encryption was expected): keep the
    /// bond; the aid may be retrying.
    EncryptionFailure { source: EvidenceSource },
    /// A pairing procedure was refused (mgmt 0x05 pairing-not-allowed
    /// class / D-Bus refused markers): keep the bond (there may be
    /// none yet), surface the failure.
    PairingRejected { source: EvidenceSource },
    /// Timeouts / busy / "in progress" (R6 Transient).
    TransientFailure,
    /// The device is not around (BlueZ reports the object missing /
    /// not available): not an authentication fact at all.
    DeviceUnavailable,
    /// No classification possible. Keep the bond, keep failing.
    UnknownFailure,
}

/// Where a classification's evidence came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceSource {
    /// The kernel's MGMT event (the authoritative status code).
    Mgmt,
    /// The D-Bus error text (a marker match).
    Dbus,
    /// Both agree.
    Both,
}

impl StructuredFailure {
    /// The R6 decision equivalent: does this authorize deleting the
    /// bond and re-pairing? ONLY `MissingKeyConfirmed`.
    pub fn authorizes_repair(&self) -> bool {
        matches!(self, Self::MissingKeyConfirmed { .. })
    }

    /// The R6 [`FailureClass`] mapping (so existing callers keep
    /// working unchanged).
    pub fn failure_class(&self) -> FailureClass {
        match self {
            Self::MissingKeyConfirmed { .. } => FailureClass::MissingKey,
            Self::AuthenticationRejected { .. } => FailureClass::AuthFailure,
            Self::EncryptionFailure { .. } => FailureClass::AuthFailure,
            Self::PairingRejected { .. } => FailureClass::AuthFailure,
            Self::TransientFailure => FailureClass::Transient,
            Self::DeviceUnavailable => FailureClass::Transient,
            Self::UnknownFailure => FailureClass::Unknown,
        }
    }
}

/// The address comparison for correlation: case-insensitive MAC
/// equality. (The kernel resolves the identity for known IRKs, so an
/// RPA in the D-Bus failure and an identity in the MGMT event CAN
/// legitimately differ — in that case the event simply does not
/// correlate, and the classification degrades to the R6 baseline.
/// Wrongly correlating two different devices would be far worse.)
fn address_matches(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Classify a failed D-Bus operation (error name + message) against
/// the MGMT evidence collected for the SAME device during the SAME
/// reconnect generation. The R6 baseline decides first; MGMT evidence
/// can only CONFIRM missing-key (0x06) — it can never, on its own,
/// upgrade any other D-Bus failure to a repair authorization.
///
/// `device_address`: the address the D-Bus failure was about.
/// `attempt_generation`: the current reconnect generation.
pub fn classify_with_evidence(
    error_name: &str,
    message: &str,
    device_address: &str,
    attempt_generation: u64,
    evidence: &[MgmtEvidence],
) -> StructuredFailure {
    // The device-not-available family needs no MGMT evidence: the
    // BlueZ classification is authoritative. (Checked first: the
    // marker text is not an R6 marker, so it would otherwise fall
    // through to Unknown.)
    if message.contains("not available") || message.contains("not found") {
        return StructuredFailure::DeviceUnavailable;
    }
    let dbus_class = classify_failure(error_name, message);
    if dbus_class == FailureClass::MissingKey {
        // Explicit D-Bus evidence; MGMT may corroborate.
        let mgmt_confirms = evidence.iter().any(|e| {
            e.generation == attempt_generation
                && address_matches(&e.address, device_address)
                && matches!(
                    e.kind,
                    EvidenceKind::AuthFailed {
                        status: MGMT_STATUS_PIN_OR_KEY_MISSING
                    } | EvidenceKind::ConnectFailed {
                        status: MGMT_STATUS_PIN_OR_KEY_MISSING
                    }
                )
        });
        return StructuredFailure::MissingKeyConfirmed {
            source: if mgmt_confirms {
                EvidenceSource::Both
            } else {
                EvidenceSource::Dbus
            },
        };
    }

    // From here: the D-Bus failure is NOT explicit missing-key
    // evidence. MGMT evidence for THIS device in THIS generation is
    // the only other route to a precise classification — and the ONLY
    // thing it may establish is missing-key CONFIRMATION (status
    // 0x06). Everything else refines the label without touching the
    // decision.
    let relevant: Vec<&MgmtEvidence> = evidence
        .iter()
        .filter(|e| {
            e.generation == attempt_generation && address_matches(&e.address, device_address)
        })
        .collect();

    // Missing-key confirmed by the kernel alone still authorizes
    // repair: the kernel SAW the peer say the key is gone. This is
    // the R9 addition — but only on an exact status match, exact
    // device, exact generation.
    if relevant.iter().any(|e| {
        matches!(
            e.kind,
            EvidenceKind::AuthFailed {
                status: MGMT_STATUS_PIN_OR_KEY_MISSING
            } | EvidenceKind::ConnectFailed {
                status: MGMT_STATUS_PIN_OR_KEY_MISSING
            }
        )
    }) {
        return StructuredFailure::MissingKeyConfirmed {
            source: EvidenceSource::Mgmt,
        };
    }

    // mgmt 0x04 (plain auth failed) on the same attempt: the peer
    // rejected the procedure — but WITHOUT 0x06 evidence this NEVER
    // authorizes repair.
    if relevant.iter().any(|e| {
        matches!(
            e.kind,
            EvidenceKind::AuthFailed {
                status: MGMT_STATUS_AUTH_FAILED
            } | EvidenceKind::ConnectFailed {
                status: MGMT_STATUS_AUTH_FAILED
            }
        )
    }) {
        return StructuredFailure::AuthenticationRejected {
            source: EvidenceSource::Mgmt,
        };
    }

    // A link that died of an authentication failure (reason 0x04)
    // while the D-Bus failure said something generic: encryption
    // trouble. Still no repair authorization.
    if relevant
        .iter()
        .any(|e| matches!(e.kind, EvidenceKind::DisconnectedAuthFailure))
    {
        return StructuredFailure::EncryptionFailure {
            source: EvidenceSource::Mgmt,
        };
    }

    // The R6 baseline for everything else (transient / unknown /
    // D-Bus-only auth text).
    match dbus_class {
        FailureClass::AuthFailure => StructuredFailure::AuthenticationRejected {
            source: EvidenceSource::Dbus,
        },
        FailureClass::Transient => StructuredFailure::TransientFailure,
        _ => StructuredFailure::UnknownFailure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mgmt_observer::DisconnectReason;

    const DEV: &str = "5C:09:B0:21:F6:95";
    const OTHER: &str = "AA:BB:CC:DD:EE:11";

    fn ev(kind: EvidenceKind, address: &str, generation: u64) -> MgmtEvidence {
        MgmtEvidence {
            address: address.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            kind,
            generation,
        }
    }

    #[test]
    fn dbus_missing_key_marker_confirms_with_or_without_mgmt() {
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed: PIN or Key Missing",
            DEV,
            7,
            &[],
        );
        assert!(matches!(
            c,
            StructuredFailure::MissingKeyConfirmed {
                source: EvidenceSource::Dbus
            }
        ));
        assert!(c.authorizes_repair());

        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed: PIN or Key Missing",
            DEV,
            7,
            &[ev(
                EvidenceKind::AuthFailed {
                    status: MGMT_STATUS_PIN_OR_KEY_MISSING,
                },
                DEV,
                7,
            )],
        );
        assert!(matches!(
            c,
            StructuredFailure::MissingKeyConfirmed {
                source: EvidenceSource::Both
            }
        ));
    }

    #[test]
    fn mgmt_missing_key_alone_confirms_the_kernel_saw_it() {
        // The R9 addition: the kernel's 0x06 status for this device,
        // this generation — even when the D-Bus text is generic.
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed",
            DEV,
            3,
            &[ev(
                EvidenceKind::AuthFailed {
                    status: MGMT_STATUS_PIN_OR_KEY_MISSING,
                },
                DEV,
                3,
            )],
        );
        assert!(matches!(
            c,
            StructuredFailure::MissingKeyConfirmed {
                source: EvidenceSource::Mgmt
            }
        ));
        assert!(c.authorizes_repair());
    }

    #[test]
    fn mgmt_plain_auth_failure_never_authorizes_repair() {
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed",
            DEV,
            3,
            &[ev(
                EvidenceKind::AuthFailed {
                    status: MGMT_STATUS_AUTH_FAILED,
                },
                DEV,
                3,
            )],
        );
        assert!(matches!(
            c,
            StructuredFailure::AuthenticationRejected {
                source: EvidenceSource::Mgmt
            }
        ));
        assert!(!c.authorizes_repair(), "0x04 is NOT missing-key evidence");
    }

    #[test]
    fn a_disconnect_from_auth_failure_classifies_encryption_without_repair() {
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "something failed",
            DEV,
            9,
            &[ev(EvidenceKind::DisconnectedAuthFailure, DEV, 9)],
        );
        assert!(matches!(c, StructuredFailure::EncryptionFailure { .. }));
        assert!(!c.authorizes_repair());
    }

    #[test]
    fn evidence_from_another_device_never_counts() {
        // The same status 0x06 — but for a DIFFERENT aid. The
        // classification must stay at the D-Bus baseline (and this is
        // exactly the two-aids-concurrent case).
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed",
            DEV,
            3,
            &[ev(
                EvidenceKind::AuthFailed {
                    status: MGMT_STATUS_PIN_OR_KEY_MISSING,
                },
                OTHER,
                3,
            )],
        );
        assert!(!c.authorizes_repair());
        assert!(matches!(
            c,
            StructuredFailure::AuthenticationRejected { .. }
        ));
    }

    #[test]
    fn evidence_from_an_older_generation_never_counts() {
        // Missing-key evidence observed during generation 2; the
        // attempt is generation 3 (a reconnect superseded the old
        // worker). Stale — must not authorize anything.
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed",
            DEV,
            3,
            &[ev(
                EvidenceKind::AuthFailed {
                    status: MGMT_STATUS_PIN_OR_KEY_MISSING,
                },
                DEV,
                2,
            )],
        );
        assert!(!c.authorizes_repair());
    }

    #[test]
    fn transient_and_unavailable_map_precisely() {
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "Operation already in progress",
            DEV,
            1,
            &[],
        );
        assert_eq!(c, StructuredFailure::TransientFailure);
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-device-not-available: the device is not available",
            DEV,
            1,
            &[],
        );
        assert_eq!(c, StructuredFailure::DeviceUnavailable);
        assert!(!c.authorizes_repair());
    }

    #[test]
    fn uncorrelated_events_leave_the_unknown_baseline() {
        // Empty evidence, an unmappable D-Bus error: unknown, closed.
        let c = classify_with_evidence("org.bluez.Error.Failed", "weird failure", DEV, 1, &[]);
        assert_eq!(c, StructuredFailure::UnknownFailure);
        assert!(!c.authorizes_repair());
        // Non-failure events produce no evidence at all.
        assert!(MgmtEvidence::from_event(&MgmtEvent::IndexAdded { controller: 0 }, 1).is_none());
        assert!(MgmtEvidence::from_event(
            &MgmtEvent::DeviceFound {
                controller: 0,
                address: DEV.to_owned(),
                address_type: MgmtAddressType::LeRandom,
                rssi: -50,
                eir: vec![],
            },
            1
        )
        .is_none());
    }

    #[test]
    fn evidence_builds_from_the_observer_events() {
        // The full pipeline: an observer AuthenticationFailed event
        // becomes evidence carrying its generation.
        let event = MgmtEvent::AuthenticationFailed {
            controller: 0,
            address: DEV.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            status: MGMT_STATUS_PIN_OR_KEY_MISSING,
        };
        let e = MgmtEvidence::from_event(&event, 12).expect("evidence");
        assert_eq!(e.generation, 12);
        assert!(matches!(
            e.kind,
            EvidenceKind::AuthFailed {
                status: MGMT_STATUS_PIN_OR_KEY_MISSING
            }
        ));

        let disc = MgmtEvent::DeviceDisconnected {
            controller: 0,
            address: DEV.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            reason: DisconnectReason::TerminatedByAuthFailure,
        };
        assert!(matches!(
            MgmtEvidence::from_event(&disc, 12).map(|e| e.kind),
            Some(EvidenceKind::DisconnectedAuthFailure)
        ));

        let cf = MgmtEvent::ConnectFailed {
            controller: 0,
            address: DEV.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            status: 0x06,
        };
        assert!(matches!(
            MgmtEvidence::from_event(&cf, 12).map(|e| e.kind),
            Some(EvidenceKind::ConnectFailed { status: 0x06 })
        ));
    }

    #[test]
    fn the_failure_class_mapping_keeps_r6_callers_working() {
        // MissingKeyConfirmed -> MissingKey; everything else keeps
        // the R6 vocabulary (AuthFailure/Transient/Unknown).
        assert_eq!(
            StructuredFailure::MissingKeyConfirmed {
                source: EvidenceSource::Mgmt
            }
            .failure_class(),
            FailureClass::MissingKey
        );
        assert_eq!(
            StructuredFailure::AuthenticationRejected {
                source: EvidenceSource::Dbus
            }
            .failure_class(),
            FailureClass::AuthFailure
        );
        assert_eq!(
            StructuredFailure::TransientFailure.failure_class(),
            FailureClass::Transient
        );
        assert_eq!(
            StructuredFailure::DeviceUnavailable.failure_class(),
            FailureClass::Transient
        );
        assert_eq!(
            StructuredFailure::UnknownFailure.failure_class(),
            FailureClass::Unknown
        );
    }

    #[test]
    fn address_matching_is_case_and_whitespace_insensitive() {
        assert!(address_matches(" 5c:09:b0:21:f6:95 ", "5C:09:B0:21:F6:95"));
        assert!(!address_matches("5C:09:B0:21:F6:95", OTHER));
    }

    #[test]
    fn duplicate_evidence_is_harmless() {
        let e = ev(
            EvidenceKind::AuthFailed {
                status: MGMT_STATUS_PIN_OR_KEY_MISSING,
            },
            DEV,
            3,
        );
        let c = classify_with_evidence(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed",
            DEV,
            3,
            &[e.clone(), e.clone(), e],
        );
        assert!(c.authorizes_repair());
    }
}
