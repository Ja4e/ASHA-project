// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R12: the full-session recovery verification — "Connected" on
//! D-Bus is NOT recovery.
//!
//! The recovery lifecycle declares success only when the WHOLE ASHA
//! session is back, mirroring what BlueCaster's stack guarantees
//! implicitly (one stack owns the link, the SM bond, the GATT client
//! and the L2CAP CoC, so a connected handle means the session is
//! alive). On Linux those are THREE owners (BlueZ link/GATT, the
//! kernel L2CAP, the app's session), and any one of them can be
//! stale while the others look fine:
//!
//! * D-Bus Connected=true with the WRONG device behind the address
//!   (an RPA re-used after rotation) — verified identity must match;
//! * Connected=true but ServicesResolved never re-flipped after the
//!   reconnect (stale GATT cache) — [`ServicesResolution::Fresh`] /
//!   `AlreadyResolved` only;
//! * GATT services present but the five ASHA characteristics absent
//!   (partial discovery) — the monitor's 5/5 filter, re-checked;
//! * the LE CoC socket established but stale from the previous
//!   connection — the R12 CocFacts generation guard;
//! * everything green but the audio branch still held (a recovery
//!   that never released the HOLD barrier is not streaming).
//!
//! The gate is PURE: the caller gathers the facts (each component
//! already owns its own truth) and the gate composes them into one
//! verdict with the first failing requirement named — the same shape
//! as the R7/R12 `StreamReadiness` gate, one level up.

use crate::gatt::ServicesResolution;

/// One side's full-session facts at verification time. Every field
/// comes from the component that owns that truth; `None`/`false`
/// means "not established / not verified", never "unknown but OK".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryFacts {
    /// The device address the session was re-established with.
    pub address: String,
    /// The VERIFIED identity (HiSyncId + side from the GATT
    /// ReadOnlyProperties read) matches the known aid: identity from
    /// R1's store, not the advertisement's probable match.
    pub identity_verified: bool,
    /// The side (left/right) this device was re-established as —
    /// must match the known association (R4).
    pub side_correct: bool,
    /// The ServicesResolved verdict of the GATT re-establishment:
    /// `Fresh` or `AlreadyResolved` pass; `Unresolved` fails;
    /// `Unknown` fails (fail-closed: no evidence is not readiness).
    pub services_resolution: ServicesResolution,
    /// The five ASHA characteristics are present (the monitor's
    /// 5/5 filter re-checked after the reconnect).
    pub asha_characteristics_present: bool,
    /// The LE CoC transport facts: connected, MTU adequate, and the
    /// CURRENT socket's generation (R12's stale-socket guard).
    pub coc: Option<asha_sink::side::CocFacts>,
    /// The sink reports the side in a streaming-capable state
    /// (Stopped/Streaming — not Init/Pending).
    pub streaming_state_ready: bool,
    /// The generation this recovery belongs to (the reconnect
    /// worker's); a verdict for an older generation is discarded by
    /// the caller, and the gate double-checks it against
    /// `current_generation`.
    pub recovery_generation: u64,
}

/// The current generation the caller is acting in.
pub const CURRENT_GENERATION: u64 = u64::MAX;

/// The composed verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryVerdict {
    pub recovered: bool,
    /// The first failing requirement (empty when recovered).
    pub missing: &'static str,
}

/// Verify the full session. Facts in, verdict out — pure, no I/O.
pub fn verify_recovery(facts: &RecoveryFacts, current_generation: u64) -> RecoveryVerdict {
    // Generation first: a stale recovery's facts must never declare
    // success (the caller also guards, this is defense in depth).
    if facts.recovery_generation != current_generation {
        return RecoveryVerdict {
            recovered: false,
            missing: "the recovery belongs to a superseded generation",
        };
    }
    if !facts.identity_verified {
        return RecoveryVerdict {
            recovered: false,
            missing: "the device identity was not verified against the known aid (GATT ReadOnlyProperties)",
        };
    }
    if !facts.side_correct {
        return RecoveryVerdict {
            recovered: false,
            missing: "the left/right association does not match the known aid",
        };
    }
    match facts.services_resolution {
        ServicesResolution::Fresh | ServicesResolution::AlreadyResolved => {}
        ServicesResolution::Unresolved => {
            return RecoveryVerdict {
                recovered: false,
                missing:
                    "ServicesResolved never re-flipped after the reconnect (stale or partial GATT)",
            };
        }
        ServicesResolution::Unknown => {
            return RecoveryVerdict {
                recovered: false,
                missing: "ServicesResolved could not be read (no evidence of GATT readiness)",
            };
        }
    }
    if !facts.asha_characteristics_present {
        return RecoveryVerdict {
            recovered: false,
            missing: "the five ASHA characteristics are not all present",
        };
    }
    match facts.coc {
        None => {
            return RecoveryVerdict {
                recovered: false,
                missing: "the LE CoC transport facts are unavailable",
            };
        }
        Some(coc) => {
            // The socket's generation must be the recovery's OWN
            // generation: both are stamped by the same reconnect
            // worker (the socket is rebuilt inside the recovery), so
            // a socket from an EARLIER recovery names an older
            // generation — the stale-socket guard. (The facts carry
            // their socket's generation atomically; comparing it
            // against a second "current" field inside the same
            // snapshot would be tautological.)
            if coc.generation != current_generation {
                return RecoveryVerdict {
                    recovered: false,
                    missing: "the LE CoC socket is stale (a superseded connection's socket)",
                };
            }
            if !coc.connected {
                return RecoveryVerdict {
                    recovered: false,
                    missing: "the LE CoC socket never completed its connect",
                };
            }
            if let Some(mtu) = coc.snd_mtu {
                if (mtu as usize) < coc.frame_bytes {
                    return RecoveryVerdict {
                        recovered: false,
                        missing: "the negotiated CoC MTU is smaller than one audio frame",
                    };
                }
            }
        }
    }
    if !facts.streaming_state_ready {
        return RecoveryVerdict {
            recovered: false,
            missing: "the sink side is not in a streaming-capable state",
        };
    }
    RecoveryVerdict {
        recovered: true,
        missing: "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "5C:09:B0:21:F6:95";

    fn ok_facts() -> RecoveryFacts {
        RecoveryFacts {
            address: DEV.to_owned(),
            identity_verified: true,
            side_correct: true,
            services_resolution: ServicesResolution::Fresh,
            asha_characteristics_present: true,
            coc: Some(asha_sink::side::CocFacts {
                connected: true,
                snd_mtu: Some(512),
                frame_bytes: 167,
                generation: 7,
            }),
            streaming_state_ready: true,
            recovery_generation: 7,
        }
    }

    #[test]
    fn the_full_green_path_recovers() {
        let v = verify_recovery(&ok_facts(), 7);
        assert!(v.recovered, "{}", v.missing);
    }

    #[test]
    fn a_stale_generation_never_recovers() {
        let mut f = ok_facts();
        f.recovery_generation = 6;
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered);
        assert!(v.missing.contains("generation"));
    }

    #[test]
    fn unverified_identity_never_recovers() {
        // The session came back at SOME address — but the GATT
        // identity read did not match the known aid.
        let mut f = ok_facts();
        f.identity_verified = false;
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("identity"));
    }

    #[test]
    fn a_wrong_side_never_recovers() {
        let mut f = ok_facts();
        f.side_correct = false;
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("left/right"));
    }

    #[test]
    fn unresolved_and_unknown_services_never_recover() {
        for r in [ServicesResolution::Unresolved, ServicesResolution::Unknown] {
            let mut f = ok_facts();
            f.services_resolution = r;
            let v = verify_recovery(&f, 7);
            assert!(!v.recovered, "{r:?} must not pass");
        }
        // AlreadyResolved (a healthy re-entry) does pass.
        let mut f = ok_facts();
        f.services_resolution = ServicesResolution::AlreadyResolved;
        assert!(verify_recovery(&f, 7).recovered);
    }

    #[test]
    fn missing_characteristics_and_coc_never_recover() {
        let mut f = ok_facts();
        f.asha_characteristics_present = false;
        assert!(!verify_recovery(&f, 7).recovered);
        let mut f = ok_facts();
        f.coc = None;
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("CoC"));
    }

    #[test]
    fn a_stale_or_broken_coc_never_recovers() {
        let mut f = ok_facts();
        f.coc = Some(asha_sink::side::CocFacts {
            connected: true,
            snd_mtu: Some(512),
            frame_bytes: 167,
            generation: 6,
        });
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("stale"));
        let mut f = ok_facts();
        f.coc = Some(asha_sink::side::CocFacts {
            connected: false,
            snd_mtu: Some(512),
            frame_bytes: 167,
            generation: 7,
        });
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("never completed"));
        let mut f = ok_facts();
        f.coc = Some(asha_sink::side::CocFacts {
            connected: true,
            snd_mtu: Some(100),
            frame_bytes: 167,
            generation: 7,
        });
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("MTU"));
    }

    #[test]
    fn a_missing_mtu_report_still_recovers() {
        // The kernel may not expose BT_SNDMTU: absence of the OPTION
        // is not evidence of a broken transport (the R12 gate's
        // contract — never block on unavailable evidence).
        let mut f = ok_facts();
        f.coc = Some(asha_sink::side::CocFacts {
            connected: true,
            snd_mtu: None,
            frame_bytes: 167,
            generation: 7,
        });
        assert!(verify_recovery(&f, 7).recovered);
    }

    #[test]
    fn a_not_streaming_state_never_recovers() {
        let mut f = ok_facts();
        f.streaming_state_ready = false;
        let v = verify_recovery(&f, 7);
        assert!(!v.recovered && v.missing.contains("streaming"));
    }

    #[test]
    fn the_requirements_fail_in_a_deterministic_order() {
        // Everything wrong at once names identity first (the most
        // fundamental), and each single-fault case names its own.
        let mut f = ok_facts();
        f.identity_verified = false;
        f.side_correct = false;
        f.services_resolution = ServicesResolution::Unresolved;
        let v = verify_recovery(&f, 7);
        assert!(v.missing.contains("identity"));
    }
}
