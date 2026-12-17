// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The central volume coordinator: the ONE authority that translates
//! a logical volume request into per-device operations.
//!
//! # The eight volumes (never conflated)
//!
//! 1. **Requested user volume** — the logical 0.0..=1.0 the user
//!    asked for. Stays authoritative even when devices fail.
//! 2. **Normalized logical volume** — the same position on the
//!    logical scale (the coordinator works in this one currency).
//! 3. **Per-device requested hardware volume** — each device's OWN
//!    raw value for the logical position (its scale quantizes).
//! 4. **Per-device confirmed hardware volume** — what the device
//!    actually acknowledged (may differ from #3 by quantization).
//! 5. **Per-device software compensation** — for software-served
//!    devices, the PipeWire gain that serves the same logical
//!    position (a hardware-capable device gets UNITY — never double
//!    attenuation).
//! 6. **Per-device effective volume** — #4 for hardware devices, #5
//!    for software devices.
//! 7. **Operation status** — per device: pending/confirmed/failed/
//!    unavailable, with the request ID that owns it.
//! 8. **Publication status** — what the shared surface may display:
//!    only agreed positions, never a fabricated consensus.
//!
//! # The translation rule
//!
//! The same logical position maps onto each device's OWN scale
//! ([`VolumeScale::from_logical`]): device A (0-255) and device B
//! (0-127) both hold "half" at their own midpoint. When the
//! quantized positions disagree in logical terms (coarse scales),
//! the AGREEMENT test compares logical positions, not raw bytes —
//! heterogeneous devices never need identical raw values.
//!
//! # Partial failure
//!
//! One device failing NEVER discards the user's request (the
//! requested volume stays), NEVER blocks the healthy device's
//! operation, and NEVER publishes a shared confirmed volume as if
//! everyone agreed. The failed device keeps its requested intent
//! (re-applied on reconnect) and the shared state reports the
//! disagreement honestly.
//!
//! # No double attenuation
//!
//! Hardware-served outputs publish unity software gain (the PipeWire
//! bridge's guard); software-served outputs carry the logical gain.
//! The strategy is computed PER OUTPUT from the capability registry —
//! never one blanket gain across mixed outputs.

use asha_core::poison::PoisonPolicy;
use std::collections::BTreeMap;

use crate::hw_volume::{VolumeOpResult, VolumeProtocol, VolumeScale};

/// One device's volume state under the coordinator.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceVolumeView {
    /// The device's MAC (the stable identity).
    pub mac: String,
    /// The protocol serving this device's hardware volume (None =
    /// software attenuation serves it).
    pub protocol: Option<VolumeProtocol>,
    /// The device's own raw scale (informational for software
    /// devices).
    pub scale: VolumeScale,
    /// The last REQUESTED logical position (0.0..=1.0).
    pub requested_logical: f32,
    /// The REQUESTED raw value (quantized into the device's scale).
    pub requested_raw: i32,
    /// The CONFIRMED raw value (what the device acknowledged), when
    /// one exists.
    pub confirmed_raw: Option<i32>,
    /// The confirmed position in logical terms.
    pub confirmed_logical: Option<f32>,
    /// The SOFTWARE compensation for this device (1.0 for hardware-
    /// served devices — no double attenuation; the logical gain for
    /// software-served ones).
    pub software_gain: f32,
    /// The last operation's outcome.
    pub status: DeviceVolumeStatus,
}

/// Where one device's last operation stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceVolumeStatus {
    /// No operation was issued yet.
    Idle,
    /// An operation is in flight (its request ID).
    Pending(u64),
    /// The device confirmed the current requested raw value.
    Confirmed,
    /// The operation failed (re-applied on reconnect).
    Failed,
    /// The backend could not start the operation (write constrained,
    /// device gone) — the device is served by software meanwhile.
    Unavailable,
}

/// The shared, published state: only agreement, never fabrication.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedVolumeState {
    /// The logical position every hardware-served device confirmed
    /// (None during a disagreement — the display keeps the last
    /// agreed value; stale-but-true).
    pub agreed_logical: Option<f32>,
    /// The per-device views, MAC-sorted (the deterministic order).
    pub devices: Vec<DeviceVolumeView>,
    /// The logical position the USER last requested (authoritative
    /// even during partial failure).
    pub requested_logical: f32,
}

/// The coordinator's outcome for one request: what to dispatch NOW.
#[derive(Debug, Clone, PartialEq)]
pub struct CoordinatorActions {
    /// Hardware writes to dispatch: (mac, raw, request ID).
    pub dispatch: Vec<(String, i32, u64)>,
    /// Software gains to apply per output: (mac, linear gain).
    pub software: Vec<(String, f32)>,
    /// The request ID of this round (shared by the dispatches).
    pub request_id: u64,
}

/// The central volume coordinator. One instance per application
/// session; all volume requests flow through it.
pub struct VolumeCoordinator {
    /// The per-device state (MAC-sorted BTreeMap: deterministic).
    devices: BTreeMap<String, DeviceVolumeView>,
    /// The next request ID (monotonic; ABA-proof operation identity
    /// like the arbitration bridge).
    next_request_id: u64,
    /// The last user-requested logical position.
    requested_logical: f32,
    /// The last AGREED logical position the surface published
    /// (interior mutability: the read-model accessor caches).
    last_agreed: std::sync::Mutex<Option<f32>>,
}

impl VolumeCoordinator {
    pub fn new() -> Self {
        VolumeCoordinator {
            devices: BTreeMap::new(),
            next_request_id: 1,
            requested_logical: 1.0,
            last_agreed: std::sync::Mutex::new(None),
        }
    }

    /// Register (or re-register) a device with its DISCOVERED
    /// capability. A hardware-capable device keeps its confirmed raw
    /// value across re-registration (a capability refresh must not
    /// forget what the device holds); a newly software-served device
    /// drops stale hardware state.
    pub fn register(&mut self, mac: &str, hardware: bool, scale: VolumeScale) {
        let existing = self.devices.get(mac).cloned();
        let (protocol, status, confirmed) = if hardware {
            (
                Some(match scale {
                    s if s == VolumeScale::asha() => VolumeProtocol::AshaGatt,
                    s if s == VolumeScale::new(0, 127, 1) => VolumeProtocol::AvrcpAbsolute,
                    s if s == VolumeScale::new(0, 255, 1) => VolumeProtocol::LeAudioVcs,
                    _ => VolumeProtocol::None,
                }),
                existing
                    .as_ref()
                    .map(|v| v.status.clone())
                    .unwrap_or(DeviceVolumeStatus::Idle),
                existing.as_ref().and_then(|v| v.confirmed_raw),
            )
        } else {
            (None, DeviceVolumeStatus::Idle, None)
        };
        let view = DeviceVolumeView {
            mac: mac.to_owned(),
            protocol: if hardware { protocol } else { None },
            scale,
            requested_logical: existing
                .as_ref()
                .map(|v| v.requested_logical)
                .unwrap_or(1.0),
            requested_raw: existing
                .as_ref()
                .map(|v| v.requested_raw)
                .unwrap_or(scale.max),
            confirmed_raw: confirmed,
            confirmed_logical: confirmed.map(|raw| scale.to_logical(raw)),
            software_gain: 1.0,
            status,
        };
        self.devices.insert(mac.to_owned(), view);
    }

    /// A device left: its state goes; the survivors' operations are
    /// untouched (the same discipline as the arbitration bridge).
    pub fn unregister(&mut self, mac: &str) -> Option<DeviceVolumeView> {
        self.devices.remove(mac)
    }

    /// The participants (MAC-sorted).
    pub fn participants(&self) -> Vec<String> {
        self.devices.keys().cloned().collect()
    }

    /// Apply one logical volume request: translate per device,
    /// dispatch hardware writes, compute software compensations. The
    /// requested logical position is recorded FIRST (it survives any
    /// per-device failure).
    pub fn apply(&mut self, logical: f32) -> CoordinatorActions {
        let logical = logical.clamp(0.0, 1.0);
        self.requested_logical = logical;
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        let mut actions = CoordinatorActions {
            dispatch: Vec::new(),
            software: Vec::new(),
            request_id,
        };
        for view in self.devices.values_mut() {
            let raw = view.scale.from_logical(logical);
            view.requested_logical = logical;
            view.requested_raw = raw;
            if view.protocol.is_some() {
                // Hardware-served: dispatch the device's own raw value
                // and hold the software gain at UNITY (no double
                // attenuation — the PipeWire guard enforces the same
                // on the node).
                view.software_gain = 1.0;
                view.status = DeviceVolumeStatus::Pending(request_id);
                actions.dispatch.push((view.mac.clone(), raw, request_id));
            } else {
                // Software-served: the logical gain IS the device's
                // compensation; no hardware dispatch.
                view.software_gain = logical;
                view.status = DeviceVolumeStatus::Confirmed; // PipeWire verifies
                actions.software.push((view.mac.clone(), logical));
            }
        }
        actions
    }

    /// One dispatched hardware write completed (the worker thread
    /// reports back with the request ID it carried). A stale request
    /// ID (superseded by a newer `apply`) has ZERO side effects —
    /// same discipline as the arbitration bridge's completion path.
    pub fn on_completion(&mut self, mac: &str, request_id: u64, result: &VolumeOpResult) {
        // A removed device's late completion: stale, dropped.
        let Some(view) = self.devices.get_mut(mac) else {
            return;
        };
        // Only the CURRENT operation may update the device.
        if !matches!(view.status, DeviceVolumeStatus::Pending(id) if id == request_id) {
            return;
        }
        match result {
            VolumeOpResult::Verified { raw } | VolumeOpResult::Unverified { raw } => {
                view.confirmed_raw = Some(*raw);
                view.confirmed_logical = Some(view.scale.to_logical(*raw));
                view.status = DeviceVolumeStatus::Confirmed;
            }
            VolumeOpResult::Failed { .. } => {
                view.status = DeviceVolumeStatus::Failed;
            }
            VolumeOpResult::Unavailable { .. } => {
                view.status = DeviceVolumeStatus::Unavailable;
            }
        }
    }

    /// The shared state for the surface: the agreed logical position
    /// (every hardware device's CONFIRMED logical position matches,
    /// within half a quantization step — coarse scales agree on
    /// position, not raw bytes) and the per-device views.
    pub fn shared_state(&self) -> SharedVolumeState {
        let hardware: Vec<&DeviceVolumeView> = self
            .devices
            .values()
            .filter(|v| v.protocol.is_some())
            .collect();
        let agreed_logical = if hardware.is_empty() {
            // No hardware participants: the software outputs' gain is
            // the shared position.
            Some(self.requested_logical)
        } else if hardware.iter().any(|v| v.confirmed_logical.is_none()) {
            // Someone has not confirmed yet: no agreement (partial
            // confirmation is never consensus — one of two is not
            // "all").
            None
        } else {
            let mut agreed = true;
            let mut iter = hardware.iter().filter_map(|v| v.confirmed_logical);
            if let Some(first) = iter.next() {
                for other in iter {
                    // The tolerance: half a step of the COARSER scale
                    // (the coarsest quantization in the group bounds
                    // what "same position" can mean).
                    if (first - other).abs() > self.group_quantization_tolerance() {
                        agreed = false;
                        break;
                    }
                }
                if agreed {
                    Some(first)
                } else {
                    None
                }
            } else {
                None // nothing confirmed yet
            }
        };
        // Remember the last TRUE agreement: during a later
        // disagreement the display keeps the last agreed value
        // (stale-but-true, never fabricated). Interior mutability:
        // shared_state is a &self read-model accessor.
        if agreed_logical.is_some() {
            *self.last_agreed_slot().lock_recover() = agreed_logical;
        }
        SharedVolumeState {
            agreed_logical: agreed_logical.or(*self.last_agreed_slot().lock_recover()),
            devices: self.devices.values().cloned().collect(),
            requested_logical: self.requested_logical,
        }
    }

    /// The last-agreed cache (interior mutability: shared_state stays
    /// a &self reader).
    fn last_agreed_slot(&self) -> &std::sync::Mutex<Option<f32>> {
        &self.last_agreed
    }

    /// Half the coarsest step-width in logical terms across the
    /// hardware participants (the agreement tolerance).
    fn group_quantization_tolerance(&self) -> f32 {
        self.devices
            .values()
            .filter(|v| v.protocol.is_some())
            .map(|v| 0.5 / v.scale.steps().max(1) as f32)
            .fold(0.5, f32::max)
    }

    /// A device reconnected: re-apply its REQUESTED raw value as a
    /// FRESH operation (a new request ID; the old connection's late
    /// completion cannot match it). Returns the dispatch, or None
    /// when the device is software-served (nothing to re-apply — the
    /// software gain follows the next PipeWire write) or unknown.
    pub fn on_reconnect(&mut self, mac: &str) -> Option<(String, i32, u64)> {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        let view = self.devices.get_mut(mac)?;
        let protocol = view.protocol?;
        let _ = protocol;
        view.status = DeviceVolumeStatus::Pending(request_id);
        Some((mac.to_owned(), view.requested_raw, request_id))
    }
}

impl Default for VolumeCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THE HETEROGENEOUS TRANSLATION PROOF: one logical request,
    /// three devices with three DIFFERENT scales — each gets its OWN
    /// raw value, and the software-only device gets the gain.
    #[test]
    fn one_logical_request_translates_per_device() {
        let mut c = VolumeCoordinator::new();
        // Device A: ASHA byte (-128..=0). Device B: AVRCP (0..=127).
        // Device C: no hardware volume.
        c.register("AA", true, VolumeScale::asha());
        c.register("BB", true, VolumeScale::new(0, 127, 1));
        c.register("CC", false, VolumeScale::new(0, 0, 1));
        let actions = c.apply(0.5);
        // A and B dispatch THEIR OWN midpoints; C gets the gain.
        assert_eq!(
            actions.dispatch,
            vec![
                ("AA".to_owned(), -64, actions.request_id),
                ("BB".to_owned(), 64, actions.request_id),
            ]
        );
        assert_eq!(actions.software, vec![("CC".to_owned(), 0.5)]);
        // The hardware devices' software compensation is UNITY (no
        // double attenuation).
        let state = c.shared_state();
        for view in &state.devices[..2] {
            assert_eq!(
                view.software_gain, 1.0,
                "{} must not double-attenuate",
                view.mac
            );
        }
        assert_eq!(state.devices[2].software_gain, 0.5);
    }

    /// THE AGREEMENT TEST IS LOGICAL, NOT RAW: A confirms -64 (0.5 of
    /// ASHA) and B confirms 64 (0.5 of AVRCP) — different raw values,
    /// the SAME position: agreement holds. A coarse scale that cannot
    /// hit 0.5 exactly agrees within its step.
    #[test]
    fn agreement_compares_logical_positions_not_raw_bytes() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        c.register("BB", true, VolumeScale::new(0, 127, 1));
        let actions = c.apply(0.5);
        let (dispatch_a, dispatch_b) = (actions.dispatch[0].clone(), actions.dispatch[1].clone());
        c.on_completion(
            &dispatch_a.0,
            dispatch_a.2,
            &VolumeOpResult::Verified { raw: dispatch_a.1 },
        );
        // Not yet: one of two.
        assert_eq!(c.shared_state().agreed_logical, None);
        c.on_completion(
            &dispatch_b.0,
            dispatch_b.2,
            &VolumeOpResult::Verified { raw: dispatch_b.1 },
        );
        // Both confirmed different RAW values at the same position.
        let state = c.shared_state();
        assert!((state.agreed_logical.unwrap() - 0.5).abs() < 1e-6);
    }

    /// A coarse scale (10 steps) quantizes 0.55 to 0.6: within half a
    /// step of the fine device's 0.55 — agreement holds.
    #[test]
    fn coarse_quantization_still_agrees_within_half_step() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha()); // 128 steps
        c.register("BB", true, VolumeScale::new(0, 10, 1)); // 10 steps
        let actions = c.apply(0.55);
        for (mac, raw, id) in &actions.dispatch {
            c.on_completion(mac, *id, &VolumeOpResult::Verified { raw: *raw });
        }
        let state = c.shared_state();
        assert!(
            state.agreed_logical.is_some(),
            "quantization within half a step is agreement (state: {:?}",
            state
                .devices
                .iter()
                .map(|v| (v.mac.clone(), v.confirmed_raw))
                .collect::<Vec<_>>()
        );
    }

    /// PARTIAL FAILURE: B fails — the user's request survives, A's
    /// confirmation stands, the shared state reports NO agreement
    /// (never a fabricated consensus), and B's requested intent
    /// stays for the reconnect re-apply.
    #[test]
    fn partial_failure_never_fabricates_consensus() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        c.register("BB", true, VolumeScale::new(0, 127, 1));
        let actions = c.apply(0.5);
        let (a, b) = (actions.dispatch[0].clone(), actions.dispatch[1].clone());
        c.on_completion(&a.0, a.2, &VolumeOpResult::Verified { raw: a.1 });
        c.on_completion(
            &b.0,
            b.2,
            &VolumeOpResult::Failed {
                reason: "timeout".into(),
            },
        );
        let state = c.shared_state();
        assert_eq!(state.agreed_logical, None, "no fabricated consensus");
        assert!(
            (state.requested_logical - 0.5).abs() < 1e-6,
            "the request survives"
        );
        // A confirmed; B failed with intent retained.
        let view_b = state.devices.iter().find(|v| v.mac == "BB").unwrap();
        assert_eq!(view_b.status, DeviceVolumeStatus::Failed);
        assert_eq!(view_b.requested_raw, 64, "the requested intent stays");
        // B reconnects: the re-apply carries a FRESH request ID.
        let reapply = c.on_reconnect("BB").unwrap();
        assert_eq!(reapply.1, 64);
        assert_ne!(reapply.2, b.2);
        // And A's late duplicate completion (stale ID) changes nothing.
        c.on_completion(&a.0, a.2, &VolumeOpResult::Verified { raw: a.1 });
        assert_eq!(c.shared_state().agreed_logical, None);
    }

    /// A STALE completion (an older request ID) has zero side
    /// effects — the ABA discipline at the coordinator level.
    #[test]
    fn stale_request_completion_is_ignored() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        let first = c.apply(0.5); // request 1
        let second = c.apply(0.75); // request 2 supersedes
        assert_ne!(first.request_id, second.request_id);
        // The FIRST request's late completion arrives: dropped.
        c.on_completion(
            "AA",
            first.request_id,
            &VolumeOpResult::Verified {
                raw: first.dispatch[0].1,
            },
        );
        let view = c.shared_state().devices[0].clone();
        assert_eq!(
            view.status,
            DeviceVolumeStatus::Pending(second.request_id),
            "the stale completion must not resolve the newer operation"
        );
        assert_eq!(view.confirmed_raw, None);
        // The CURRENT request's completion lands.
        c.on_completion(
            "AA",
            second.request_id,
            &VolumeOpResult::Verified {
                raw: second.dispatch[0].1,
            },
        );
        assert_eq!(
            c.shared_state().devices[0].confirmed_raw,
            Some(second.dispatch[0].1)
        );
    }

    /// MIXED HARDWARE/SOFTWARE: the hardware failure does not touch
    /// the software output's gain, and vice versa.
    #[test]
    fn mixed_strategies_are_independent() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        c.register("CC", false, VolumeScale::new(0, 0, 1));
        let actions = c.apply(0.25);
        assert_eq!(actions.dispatch.len(), 1);
        assert_eq!(actions.software, vec![("CC".to_owned(), 0.25)]);
        c.on_completion(
            "AA",
            actions.request_id,
            &VolumeOpResult::Failed {
                reason: "gone".into(),
            },
        );
        // The software output is unaffected by the hardware failure.
        let state = c.shared_state();
        let cc = state.devices.iter().find(|v| v.mac == "CC").unwrap();
        assert_eq!(cc.software_gain, 0.25);
        assert_eq!(cc.status, DeviceVolumeStatus::Confirmed);
    }

    /// Single hardware device: its own confirmation IS the agreement
    /// (the degenerate group).
    #[test]
    fn single_device_agreement_is_its_confirmation() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        let actions = c.apply(0.5);
        assert_eq!(c.shared_state().agreed_logical, None);
        c.on_completion(
            "AA",
            actions.request_id,
            &VolumeOpResult::Verified {
                raw: actions.dispatch[0].1,
            },
        );
        assert!((c.shared_state().agreed_logical.unwrap() - 0.5).abs() < 1e-6);
    }

    /// All-software group: the shared position is the requested one.
    #[test]
    fn all_software_group_shares_the_request() {
        let mut c = VolumeCoordinator::new();
        c.register("CC", false, VolumeScale::new(0, 0, 1));
        c.register("DD", false, VolumeScale::new(0, 0, 1));
        let actions = c.apply(0.3);
        assert!(actions.dispatch.is_empty());
        assert_eq!(actions.software.len(), 2);
        assert!((c.shared_state().agreed_logical.unwrap() - 0.3).abs() < 1e-6);
    }

    /// Unverified results (a D-Bus ack with no readback) still update
    /// the confirmed value — reported honestly as Unverified in the
    /// op result, but the position is the best knowledge available.
    #[test]
    fn unverified_write_updates_position() {
        let mut c = VolumeCoordinator::new();
        c.register("BB", true, VolumeScale::new(0, 127, 1));
        let actions = c.apply(0.5);
        c.on_completion(
            "BB",
            actions.request_id,
            &VolumeOpResult::Unverified { raw: 64 },
        );
        let view = &c.shared_state().devices[0];
        assert_eq!(view.confirmed_raw, Some(64));
        assert_eq!(view.status, DeviceVolumeStatus::Confirmed);
    }

    /// Unregister: the survivor's state is untouched; a late
    /// completion for the removed device is dropped.
    #[test]
    fn unregister_isolates_survivors() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        c.register("BB", true, VolumeScale::new(0, 127, 1));
        let actions = c.apply(0.5);
        let (a, b) = (actions.dispatch[0].clone(), actions.dispatch[1].clone());
        assert!(c.unregister("BB").is_some());
        // BB's late completion: no state -> dropped.
        c.on_completion(&b.0, b.2, &VolumeOpResult::Verified { raw: b.1 });
        // AA stands alone now; its confirmation is the agreement.
        c.on_completion(&a.0, a.2, &VolumeOpResult::Verified { raw: a.1 });
        assert!((c.shared_state().agreed_logical.unwrap() - 0.5).abs() < 1e-6);
    }

    /// The participants stay MAC-sorted everywhere (the deterministic
    /// dispatch order, the same discipline as the bridge).
    #[test]
    fn participants_are_mac_sorted() {
        let mut c = VolumeCoordinator::new();
        for mac in ["CC", "AA", "BB"] {
            c.register(mac, true, VolumeScale::asha());
        }
        assert_eq!(c.participants(), vec!["AA", "BB", "CC"]);
        let actions = c.apply(0.5);
        let order: Vec<&str> = actions
            .dispatch
            .iter()
            .map(|(m, _, _)| m.as_str())
            .collect();
        assert_eq!(order, vec!["AA", "BB", "CC"]);
    }

    /// The requested logical position is CLAMPED (never out of
    /// range), and degenerate scales never divide by zero.
    #[test]
    fn clamping_and_degenerate_scales() {
        let mut c = VolumeCoordinator::new();
        c.register("AA", true, VolumeScale::asha());
        let actions = c.apply(7.5);
        assert_eq!(actions.dispatch[0].1, 0);
        let actions = c.apply(-3.0);
        assert_eq!(actions.dispatch[0].1, -128);
        let mut degenerate = VolumeCoordinator::new();
        degenerate.register("Z", true, VolumeScale::new(5, 5, 1));
        let actions = degenerate.apply(0.42);
        assert_eq!(actions.dispatch[0].1, 5);
    }
}
