// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The transport-independent hardware-volume architecture.
//!
//! # Position
//!
//! ASHA Manager grew around one transport (ASHA over GATT) and one
//! volume protocol (the ASHA Volume characteristic, one signed byte
//! -128..=0). This module is the transport-independent layer the
//! other Bluetooth audio families plug into:
//!
//! * [`DeviceCategory`] — what KIND of audio device this is (ASHA
//!   hearing aid, Classic Bluetooth A2DP/AVRCP, Bluetooth LE Audio
//!   BAP/VCS, or unknown) — discovered from BlueZ's own data, never
//!   from names.
//! * [`VolumeCapability`] — the DISCOVERED volume-control capability
//!   of one device: which protocol, which range, whether readback and
//!   notifications exist, and the explicit state (Supported /
//!   Unsupported / Unknown / TemporarilyUnavailable / Failed). A
//!   temporary failure is NEVER recorded as permanent unsupported.
//! * [`HardwareVolumeBackend`] — the per-protocol operation surface.
//!   Each implementation keeps its own command semantics, range,
//!   quantization, error/timeout/retry behavior; normalization to the
//!   application's logical scale happens ONLY at this boundary
//!   ([`VolumeScale::to_logical`] / [`VolumeScale::from_logical`]).
//! * [`VolumeScale`] — a device's own raw range (min, max, step),
//!   never assumed 0-255 or 0-100 or the ASHA -128..=0.
//!
//! # What BlueZ actually exposes (the implementation constraints)
//!
//! All findings verified against the BlueZ 5.88 sources and D-Bus
//! documentation (see docs/BLUEZ_VOLUME_CAPABILITIES.md for the full
//! matrix with citations):
//!
//! * **Classic A2DP/AVRCP**: `org.bluez.MediaTransport1.Volume`
//!   (uint16, 0-127) backed by AVRCP SetAbsoluteVolume. Remote-
//!   initiated changes arrive as D-Bus PropertiesChanged. The
//!   property is OPTIONAL per transport (absent = no absolute-volume
//!   support: the capability is Unsupported, not zero) and writable
//!   only by the transport's acquirer — on a desktop the audio server
//!   (PipeWire/WirePlumber) holds the acquire, so an application-side
//!   AVRCP backend MUST read volume and subscribe to changes, but
//!   writes are only possible when it owns the transport. BlueZ
//!   returns an error when SetAbsoluteVolume is unsupported
//!   (`ENOTSUP` from avrcp.c).
//! * **LE Audio BAP/VCS**: `MediaTransport1.Volume` maps 0-255 to
//!   VCS via bt_audio_vcp_set_volume (experimental flag). The mic
//!   path (MICP) is a TODO upstream.
//! * **MediaControl1's VolumeUp/VolumeDown**: deprecated, relative
//!   steps only — never used here.
//!
//! The ASHA GATT backend remains the reference implementation; the
//! AVRCP and VCS backends implement the VERIFIED subset of their
//! protocols (read/subscribe always; write per the acquire
//! constraint) and report their capabilities honestly.

use std::fmt;

/// What kind of Bluetooth audio device this is. Discovered from
/// BlueZ's advertised interfaces and services (UUIDs), never inferred
/// from names or manufacturers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceCategory {
    /// An ASHA hearing aid: the RAA/provided GATT services (Audio
    /// Stream Control endpoint, the ASHA Volume characteristic). The
    /// legacy, fully supported path.
    AshaHearingAid,
    /// Classic Bluetooth audio (A2DP sink, possibly with AVRCP and
    /// HFP/HSP). Volume control: AVRCP absolute volume via
    /// MediaTransport1.Volume (0-127), when the remote supports it.
    ClassicAudio,
    /// Bluetooth LE Audio (BAP unicast sink, ASCS/PACS; VCS for
    /// volume). Volume control: VCS via MediaTransport1.Volume
    /// (0-255) — experimental in BlueZ.
    LeAudio,
    /// An audio device whose category is not (yet) determined: the
    /// discovery is still running or the advertised services were
    /// inconclusive. NEVER treated as "no volume support".
    Unknown,
}

/// The discovered volume-control capability of one device. This is a
/// SNAPSHOT: refreshed on (re)connection, profile change and service
/// discovery; a stale snapshot is never trusted past its refresh.
#[derive(Debug, Clone, PartialEq)]
pub struct VolumeCapability {
    /// The protocol that provides hardware volume for this device.
    pub protocol: VolumeProtocol,
    /// The protocol's own raw range on this device.
    pub scale: VolumeScale,
    /// Whether the CURRENT volume can be read back.
    pub readback: FeatureSupport,
    /// Whether volume CHANGES initiated on the remote device can be
    /// observed (subscribe/notify).
    pub notifications: FeatureSupport,
    /// Whether MUTE is a supported operation (ASHA has none; AVRCP
    /// and VCS do not map mute onto the volume value either).
    pub mute: FeatureSupport,
    /// The overall state of this capability record.
    pub state: CapabilityState,
}

/// Which protocol a device's hardware volume speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VolumeProtocol {
    /// ASHA GATT Volume characteristic: one signed byte -128..=0 per
    /// device (0 = the aid's base/max gain). Fully implemented.
    AshaGatt,
    /// AVRCP absolute volume via org.bluez.MediaTransport1.Volume:
    /// uint16 0-127 (A2DP). Read/subscribe implemented; writes are
    /// constrained by the transport-acquire ownership.
    AvrcpAbsolute,
    /// LE Audio VCS via org.bluez.MediaTransport1.Volume: uint16
    /// 0-255 (BAP). Experimental in BlueZ; read/subscribe
    /// implemented; writes constrained like AVRCP.
    LeAudioVcs,
    /// No usable hardware-volume protocol: the device is still a
    /// full audio OUTPUT — software attenuation serves it.
    None,
}

impl VolumeProtocol {
    /// The default (specification) scale of this protocol. Devices
    /// may not deviate from these, but the code never assumes them
    /// blindly: discovery fills the real scale.
    pub fn default_scale(self) -> VolumeScale {
        match self {
            VolumeProtocol::AshaGatt => VolumeScale::asha(),
            VolumeProtocol::AvrcpAbsolute => VolumeScale::new(0, 127, 1),
            VolumeProtocol::LeAudioVcs => VolumeScale::new(0, 255, 1),
            VolumeProtocol::None => VolumeScale::new(0, 0, 1),
        }
    }
}

/// One device's own raw volume range. Values are the PROTOCOL's
/// native units (never assumed 0-255/0-100): ASHA's signed byte is
/// carried as -128..=0, AVRCP's absolute volume as 0..=127, VCS as
/// 0..=255.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeScale {
    /// The protocol's minimum raw value (silence/minimum gain).
    pub min: i32,
    /// The protocol's maximum raw value (maximum gain).
    pub max: i32,
    /// The protocol's step size (quantum) between representable
    /// values.
    pub step: i32,
}

impl VolumeScale {
    /// The ASHA scale: signed byte -128..=0.
    pub fn asha() -> Self {
        VolumeScale {
            min: -128,
            max: 0,
            step: 1,
        }
    }

    /// A scale with explicit bounds (validated: max >= min, step >= 1).
    pub fn new(min: i32, max: i32, step: i32) -> Self {
        let (min, max) = if max >= min { (min, max) } else { (max, min) };
        VolumeScale {
            min,
            max,
            step: step.max(1),
        }
    }

    /// The number of representable steps (>= 1: a degenerate single-
    /// value scale is legal, it just cannot change).
    pub fn steps(&self) -> u32 {
        ((self.max - self.min) / self.step.max(1))
            .unsigned_abs()
            .max(1)
    }

    /// Clamp a raw value into the scale.
    pub fn clamp_raw(&self, raw: i32) -> i32 {
        raw.clamp(self.min, self.max)
    }

    /// Translate a raw value to the application's LOGICAL scale
    /// (0.0..=1.0, linear in the protocol's own steps — the ONLY
    /// place normalization happens; equal step counts across devices
    /// mean equal logical positions, which is the best available
    /// cross-device correspondence without calibration data).
    pub fn to_logical(&self, raw: i32) -> f32 {
        let raw = self.clamp_raw(raw);
        if self.max == self.min {
            return 1.0;
        }
        (raw - self.min) as f32 / (self.max - self.min) as f32
    }

    /// Translate the application's LOGICAL scale (0.0..=1.0) to this
    /// scale's nearest representable raw value. The REQUESTED and the
    /// REPRESENTABLE values differ when the logical position falls
    /// between steps: the caller keeps both (the coordinator reports
    /// what each device can actually hold).
    pub fn from_logical(&self, logical: f32) -> i32 {
        if self.max == self.min {
            return self.max;
        }
        let l = logical.clamp(0.0, 1.0);
        let continuous = self.min as f32 + l * (self.max - self.min) as f32;
        // Quantize to the step grid anchored at min.
        let steps_from_min = ((continuous - self.min as f32) / self.step as f32).round();
        self.clamp_raw(self.min + steps_from_min as i32 * self.step)
    }

    /// The logical position of one step up/down from a raw value
    /// (returns the new RAW value, clamped; None when the raw value
    /// is already at the boundary — a stepper's "no further" answer).
    pub fn step_raw(&self, raw: i32, up: bool) -> Option<i32> {
        let raw = self.clamp_raw(raw);
        let next = if up {
            raw.checked_add(self.step)
        } else {
            raw.checked_sub(self.step)
        };
        match next {
            Some(next) if (self.min..=self.max).contains(&next) => Some(next),
            _ => None,
        }
    }
}

/// Whether one optional operation is available on a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureSupport {
    /// The operation is supported (verified by discovery).
    Supported,
    /// The operation is NOT part of the protocol on this device.
    Unsupported,
    /// Discovery has not answered yet — never read as Unsupported.
    Unknown,
}

impl FeatureSupport {
    pub fn is_supported(self) -> bool {
        matches!(self, FeatureSupport::Supported)
    }
}

/// The lifecycle state of one capability record. The distinction that
/// matters: a TEMPORARY failure (the D-Bus call timed out, the
/// transport was mid-transition) must never be recorded as a PERMANENT
/// protocol limitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityState {
    /// Discovery completed and the protocol is usable.
    Supported,
    /// Discovery completed and the device has no usable
    /// hardware-volume protocol (software attenuation serves it).
    Unsupported,
    /// Discovery has not completed (first connection, services still
    /// resolving). The coordinator treats the device as software-
    /// volume-only UNTIL the refresh answers — never as permanently
    /// unsupported.
    Unknown,
    /// Discovery hit a TRANSIENT failure (transport not yet created,
    /// D-Bus timeout). Retry on the next lifecycle hook; never cache
    /// as Unsupported.
    TemporarilyUnavailable,
    /// Discovery failed in a way that looks permanent (the device
    /// answered "not supported"). Recorded per-protocol; a later
    /// profile change re-runs discovery.
    Failed,
}

/// The result of one hardware-volume operation, protocol-agnostic at
/// this boundary: each backend maps its own outcomes onto these, and
/// NEVER reports Verified for an unverified write acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeOpResult {
    /// The operation verified (readback matched, or the protocol's
    /// own confirmation came back — ASHA's write-with-response ack is
    /// a CONFIRMED write, not a readback).
    Verified { raw: i32 },
    /// The write was accepted but could not be verified (no readback
    /// in the protocol). Reported honestly, never as success.
    Unverified { raw: i32 },
    /// The operation failed; retry per the caller's policy.
    Failed { reason: String },
    /// The operation could not even start on this backend (write
    /// constrained by transport ownership, device disconnected...).
    Unavailable { reason: String },
}

impl VolumeOpResult {
    pub fn is_verified(&self) -> bool {
        matches!(self, VolumeOpResult::Verified { .. })
    }
}

impl fmt::Display for VolumeOpResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VolumeOpResult::Verified { raw } => write!(f, "verified at raw {raw}"),
            VolumeOpResult::Unverified { raw } => write!(f, "unverified at raw {raw}"),
            VolumeOpResult::Failed { reason } => write!(f, "failed: {reason}"),
            VolumeOpResult::Unavailable { reason } => write!(f, "unavailable: {reason}"),
        }
    }
}

/// The per-protocol hardware-volume operation surface. One
/// implementation per protocol; the ASHA backend is the reference.
///
/// The trait deliberately does NOT force uniform semantics: an
/// implementation that cannot read back says so in its capability
/// record; one that cannot write (transport ownership) returns
/// [`VolumeOpResult::Unavailable`] — never a fake success.
pub trait HardwareVolumeBackend {
    /// The protocol this backend speaks.
    fn protocol(&self) -> VolumeProtocol;

    /// Discover the device's volume capability NOW (a fresh snapshot:
    /// range, readback, notifications, mute, state). Called on
    /// (re)connection, profile change and service discovery; the
    /// result FEEDS the capability registry.
    fn discover(&self, mac: &str) -> VolumeCapability;

    /// Read the current volume (raw units). [`VolumeOpResult::Failed`]
    /// when the protocol has no readback.
    fn read(&self, mac: &str) -> VolumeOpResult;

    /// Set the volume (raw units, already quantized by the caller
    /// through the device's scale). The operation identity is the
    /// CALLER's (the coordinator assigns request IDs; the backend
    /// only executes).
    fn set(&self, mac: &str, raw: i32) -> VolumeOpResult;

    /// Subscribe to remote-initiated volume changes (the device's own
    /// buttons). The callback receives the NEW raw value. Returns
    /// false when the protocol has no notifications.
    fn subscribe(&self, mac: &str, callback: Box<dyn Fn(i32) + Send + 'static>) -> bool;

    /// Cancel/invalidate every outstanding operation for a device
    /// (disconnection, generation change): late results must never
    /// land as completions.
    fn cancel(&self, mac: &str);

    /// The device reconnected: drop protocol-level caches for it (a
    /// fresh discover follows).
    fn on_reconnected(&self, mac: &str);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asha_scale_round_trips_at_every_step() {
        let s = VolumeScale::asha();
        for raw in (s.min..=s.max).step_by(s.step as usize) {
            let logical = s.to_logical(raw);
            let back = s.from_logical(logical);
            assert_eq!(
                back, raw,
                "raw {raw} round-tripped through logical {logical}"
            );
        }
    }

    #[test]
    fn avrcp_and_vcs_scales_round_trip() {
        for s in [VolumeScale::new(0, 127, 1), VolumeScale::new(0, 255, 1)] {
            for raw in (s.min..=s.max).step_by(s.step as usize) {
                assert_eq!(s.from_logical(s.to_logical(raw)), raw);
            }
        }
    }

    /// THE PER-DEVICE TRANSLATION PROOF: the same logical position
    /// maps onto each device's OWN range — 0.5 is the middle of the
    /// ASHA byte range AND of the AVRCP range AND of the VCS range,
    /// never one protocol's value pushed onto another.
    #[test]
    fn same_logical_position_translates_per_device() {
        let asha = VolumeScale::asha();
        let avrcp = VolumeScale::new(0, 127, 1);
        let vcs = VolumeScale::new(0, 255, 1);
        assert_eq!(asha.from_logical(0.5), -64);
        assert_eq!(avrcp.from_logical(0.5), 64);
        assert_eq!(vcs.from_logical(0.5), 128);
        // And the extremes agree in logical space.
        for s in [asha, avrcp, vcs] {
            assert_eq!(s.to_logical(s.from_logical(1.0)), 1.0);
            assert_eq!(s.to_logical(s.from_logical(0.0)), 0.0);
        }
    }

    /// Quantization: a logical position BETWEEN steps snaps to the
    /// NEAREST representable value, and the caller can see the
    /// difference between requested and representable.
    #[test]
    fn quantization_snaps_to_nearest_step() {
        let coarse = VolumeScale::new(0, 100, 25); // 0,25,50,75,100
        assert_eq!(coarse.from_logical(0.5), 50);
        assert_eq!(coarse.from_logical(0.3), 25); // 30 -> 25 (nearer than 50)
        assert_eq!(coarse.from_logical(0.4), 50); // 40 -> 50 (midpoint rounds up)
        assert_eq!(coarse.from_logical(0.99), 100);
        // A logical between 25 and 50 reports 25's or 50's position —
        // never an off-grid value.
        for l in [0.26, 0.3, 0.37, 0.49] {
            let raw = coarse.from_logical(l);
            assert!(raw == 25 || raw == 50, "logical {l} -> raw {raw} off-grid");
        }
    }

    #[test]
    fn step_boundaries_stop_at_the_edges() {
        let s = VolumeScale::new(0, 10, 2);
        assert_eq!(s.step_raw(8, true), Some(10));
        assert_eq!(s.step_raw(10, true), None, "already at max");
        assert_eq!(s.step_raw(2, false), Some(0));
        assert_eq!(s.step_raw(0, false), None, "already at min");
    }

    #[test]
    fn degenerate_scale_is_stable() {
        let s = VolumeScale::new(7, 7, 1);
        assert_eq!(s.to_logical(7), 1.0);
        assert_eq!(s.from_logical(0.0), 7);
        assert_eq!(s.from_logical(0.73), 7);
        assert_eq!(s.steps(), 1);
    }

    #[test]
    fn clamping_is_total() {
        let s = VolumeScale::asha();
        assert_eq!(s.clamp_raw(50), 0);
        assert_eq!(s.clamp_raw(-500), -128);
        let weird = VolumeScale::new(10, 5, 1); // constructor normalizes order
        assert_eq!(weird.min, 5);
        assert_eq!(weird.max, 10);
    }

    #[test]
    fn protocol_default_scales_match_the_specifications() {
        assert_eq!(
            VolumeProtocol::AshaGatt.default_scale(),
            VolumeScale::asha()
        );
        assert_eq!(
            VolumeProtocol::AvrcpAbsolute.default_scale(),
            VolumeScale::new(0, 127, 1)
        );
        assert_eq!(
            VolumeProtocol::LeAudioVcs.default_scale(),
            VolumeScale::new(0, 255, 1)
        );
    }

    /// The honest-result discipline: an Unverified result is never
    /// "verified" and vice versa — the distinction the coordinator's
    /// reporting relies on.
    #[test]
    fn op_result_honesty() {
        assert!(VolumeOpResult::Verified { raw: 1 }.is_verified());
        assert!(!VolumeOpResult::Unverified { raw: 1 }.is_verified());
        assert!(!VolumeOpResult::Failed {
            reason: String::new()
        }
        .is_verified());
        assert!(!VolumeOpResult::Unavailable {
            reason: String::new()
        }
        .is_verified());
    }
}
