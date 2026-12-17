// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The combined-output barrier and the physical-output volume
//! controller — the application layer over the native routing
//! backend's branch gates and verified volume surface.
//!
//! # The barrier (AUDIO.DUAL_BARRIER)
//!
//! The strict two-device invariant:
//!
//! ```text
//! FORWARDING = READY_A && READY_B && !HOLD_A && !HOLD_B && GLOBAL_RELEASED
//! ```
//!
//! is ENFORCED, not hoped for: the branch gates default closed, the
//! barrier is the ONLY code path that opens them, and it opens them
//! only after every branch reports present + streaming. Safety comes
//! from the gate predicate (server-side + branch-side state), never
//! from two messages being sent back-to-back.
//!
//! Modes (the FORWARDING_HOLD.ENABLED precedent — hold/release stays
//! optional):
//! * `strict` — the invariant above. The default for native sessions.
//! * `independent` — per-branch flow control only; a branch may
//!   forward while its twin is held. This DELIBERATELY violates the
//!   strict invariant (logged loudly at startup, never silently).
//! * `off` — the branch gates are never engaged: the routing behaves
//!   like the legacy pactl topology (documented audio-leak
//!   semantics: whatever is linked, plays).
//!
//! On the LEGACY backend the branch gates do not exist: the hold and
//! release calls REFUSE, the refusal is logged once and the barrier
//! degrades to the sink-side gate alone (the engine's existing
//! behavior, unchanged). A refusal is never swallowed and never
//! treated as success.
//!
//! # The volume controller (AUDIO.OUTPUT_VOLUME_*)
//!
//! Three domains stay separate by construction (the GATT stream
//! volume and the GATT microphone volume are untouched):
//!
//! * hardware mode — identical, VERIFIED node volume on both
//!   physical targets (the probe's route-props hardware marker, never
//!   a successful submission alone);
//! * software mode — the identical branch gain on every branch
//!   (in-process, verifiable by construction);
//! * the combined sink node and the application streams stay at
//!   unity in both modes.
//!
//! If EITHER target lacks verified hardware volume, BOTH outputs use
//! the software gain — hardware and software are never mixed. A
//! failed hardware write mid-session transitions to software by
//! applying the software gain FIRST, then dropping the hardware
//! volumes (no branch can get louder during the transition).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_audio::routing::{RoutingBackend, RoutingGateSnapshot, VolumeProbeReport};
use asha_config::TypeHint;
use asha_core::poison::PoisonPolicy;

use crate::logging::Logger;

mod barrier;
mod controller;
mod system_volume;

pub use barrier::{
    engine_hold, engine_release, wait_branches_ready, BarrierStatus, BranchWait,
    CombinedOutputBarrier,
};
pub use system_volume::{
    probe_failure_text, DefaultSinkOutcome, ObservationOutcome, RouteProbeDiagnostic,
    SystemVolumeAuthority, SystemVolumeSnapshot,
};

/// The barrier mode (AUDIO.DUAL_BARRIER).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierMode {
    /// The strict two-device invariant (the default).
    Strict,
    /// Per-branch flow control only — the strict invariant is
    /// deliberately NOT enforced.
    Independent,
    /// No branch gating at all (the legacy routing semantics).
    Off,
}

impl BarrierMode {
    /// Resolve from the config value; unknown spellings fall back to
    /// `strict` with a warning (the caller logs it).
    pub fn resolve(value: &str) -> Option<Self> {
        match value {
            "strict" => Some(BarrierMode::Strict),
            "independent" => Some(BarrierMode::Independent),
            "off" => Some(BarrierMode::Off),
            _ => None,
        }
    }
}

/// The volume mode (AUDIO.OUTPUT_VOLUME_MODE).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeMode {
    /// Probe both targets: hardware when both verify, software
    /// otherwise.
    Auto,
    /// Force identical hardware volume on both targets (fails if
    /// unverifiable).
    Hardware,
    /// Force the identical branch software gain (the inactive
    /// hardware stage is set to its maximum).
    Software,
    /// the desktop owns the volume: the application observes the
    /// default sink (never writes it), mirrors its linear volume to
    /// every additional shared output, keeps the software gain at
    /// unity and exposes the observed level read-only. No software
    /// attenuation fallback exists in this mode.
    System,
}

impl VolumeMode {
    /// The u8 round trip for the atomic runtime mode.
    pub fn from_u8(bits: u8) -> Self {
        match bits {
            1 => VolumeMode::Hardware,
            2 => VolumeMode::Software,
            3 => VolumeMode::System,
            _ => VolumeMode::Auto,
        }
    }

    pub fn resolve(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(VolumeMode::Auto),
            "hardware" => Some(VolumeMode::Hardware),
            "software" => Some(VolumeMode::Software),
            "system" => Some(VolumeMode::System),
            _ => None,
        }
    }
}

/// How the last apply actually reached the outputs (the GUI's mode
/// display).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeMechanism {
    /// Verified node volumes on both physical targets.
    HardwareBoth,
    /// The identical in-process branch gain on both branches.
    SoftwareBoth,
    /// PER-OUTPUT strategies (the heterogeneous topology): each
    /// physical output carries its own hardware-or-software policy —
    /// hardware-usable outputs hold verified device volume with the
    /// branch gain at unity, software-served outputs carry their own
    /// branch gain. The per-output detail lives in the strategy
    /// engine's report ([`OutputVolumeController::output_report`]).
    Mixed {
        hardware: Vec<String>,
        software: Vec<String>,
    },
    /// The legacy pactl sink-volume path (verified per call by the
    /// backend's readback; hardware vs software is not
    /// distinguishable through pactl).
    LegacySinkVolume,
    /// The last apply failed (no change reached the outputs).
    Failed(String),
}

/// THE HARDWARE DISPATCH SEAM (P0.1): the per-output strategy
/// path's hardware actions must reach their PHYSICAL devices. The
/// controller cannot know a sink's MAC or protocol — the application
/// wiring does (the device lifecycle registry and the bluetooth
/// manager). This trait is that wiring: one call per dispatched
/// hardware write, keyed by the SINK identity the strategy engine
/// works in.
///
/// The implementation OWNS the asynchronous protocol operation:
///   * it resolves the sink to its physical device (MAC),
///   * executes the write through the device's protocol backend
///     (ASHA GATT / AVRCP / VCS),
///   * reports the result back through
///     [`OutputVolumeController::confirm_output_hardware`] quoting
///     the operation identity it was handed (the strict P0.2 match
///     rejects a late or mismatched completion),
///   * a dispatch failure (unknown sink, no device, spawn failure)
///     resolves as a FAILED completion — the pending operation is
///     never left dangling.
///
/// There is deliberately NO second volume authority here: the
/// dispatcher executes what the strategy engine computed, nothing
/// more (requirement P0.1 #10).
/// The dispatcher's completion channel type (the boxed twin the
/// controller stores alongside the dispatcher): the EXACT ORIGINAL
/// operation identity plus the protocol verdict (P0.1) — never a
/// sink name the controller would have to resolve back to the
/// CURRENT pending operation.
pub type DispatcherCompletion = Box<
    dyn Fn(
            &asha_audio::output_strategy::HardwareOpId,
            &asha_audio::output_strategy::HardwareWriteResult,
        ) + Send
        + Sync,
>;

pub trait HardwareDispatcher: Send + Sync {
    /// Dispatch one hardware write. Called OFF the controller's
    /// caller thread is NOT required (the apply path is already on a
    /// worker); the implementation may block for the protocol write
    /// or hand it to its own workers — but it MUST eventually report
    /// the completion (or resolve it failed).
    ///
    /// Returns Err when the sink cannot even be resolved to a device
    /// (the controller resolves that dispatch as failed immediately
    /// — a logged action is not a dispatched operation).
    fn dispatch(&self, action: &asha_audio::output_strategy::OutputAction) -> Result<(), String>;
}

/// The controller's current status (the GUI reads this).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputVolumeStatus {
    /// The last applied logical percent (in system mode: the OBSERVED
    /// effective percent, converted to the pulse cubic display scale
    /// — never a linear amplitude shown as a percentage).
    pub percent: u32,
    /// The mechanism the last apply used.
    pub mechanism: VolumeMechanism,
    /// True when the desktop owns the volume: the GUI's Output slider is a
    /// READ-ONLY display and cannot issue competing writes.
    pub read_only: bool,
    /// The observed mute state (system mode; None = not observed).
    pub observed_muted: Option<bool>,
}

/// One per-call backend factory (the session's `make_backend`).
type Factory = Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync>;

/// The physical-output volume controller: one logical percent, the
/// hw/sw decision, and the safe hw→sw transition.
pub struct OutputVolumeController {
    /// The runtime-changeable mode (u8 bits of `VolumeMode`; see
    /// `set_mode` for the transactional transition).
    mode: AtomicU8,
    make_backend: Factory,
    /// The current resolved targets (the wiring refreshes them).
    targets: Mutex<Vec<String>>,
    state: Mutex<VolumeState>,
    logger: Logger,
    /// Whether the legacy mechanism was already noted.
    legacy_noted: Mutex<bool>,
    /// The PER-OUTPUT strategy engine (the heterogeneous topology's
    /// volume authority: one strategy per physical output, derived
    /// from the capability registry through [`Self::note_output`]).
    strategy: Mutex<asha_audio::output_strategy::OutputStrategyEngine>,
    /// The per-output capability feed the strategy reads (sink ->
    /// (category, usability, device scale)); refreshed by the
    /// application's lifecycle hooks, never by the strategy itself.
    capabilities: Mutex<std::collections::BTreeMap<String, OutputCapabilityNote>>,
    /// The per-sink CONNECTION GENERATION feed (sink -> the device
    /// lifecycle's generation): frozen into every dispatched
    /// hardware operation's identity (P0.2). A disconnect/reconnect
    /// bumps the generation; the stale completion is rejected.
    generations: Mutex<std::collections::BTreeMap<String, u64>>,
    /// THE HARDWARE DISPATCH SEAM (P0.1): how dispatched hardware
    /// actions reach their physical devices. None when the
    /// application wired no dispatcher (the legacy/backend-only
    /// configurations): hardware actions then resolve FAILED —
    /// logged-but-not-dispatched is a defect the mechanism reports
    /// honestly, never a silent no-op success.
    hardware_dispatcher: Mutex<Option<Arc<dyn HardwareDispatcher>>>,
    /// The per-output completion callback: how a dispatcher reports
    /// a finished hardware write back into THIS controller without
    /// needing a reference cycle (the controller hands the callback
    /// to the wiring when it installs the dispatcher). The default
    /// is None — no dispatcher installed, nothing to report.
    completion_sink: Mutex<Option<DispatcherCompletion>>,
}

/// One output's capability, as the application reports it to the
/// controller (from the bluetooth crate's CapabilityRegistry +
/// DeviceCategory discovery).
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCapabilityNote {
    /// The output's transport category.
    pub category: asha_audio::output_strategy::OutputCategory,
    /// Whether the device's hardware volume is usable NOW.
    pub usability: asha_audio::output_strategy::HardwareVolumeUsability,
    /// The device's own volume scale (min, max, step) — None when
    /// unknown or software-served.
    pub scale: Option<(i32, i32, i32)>,
}

#[derive(Debug)]
struct VolumeState {
    percent: u32,
    mechanism: VolumeMechanism,
    /// The cached probe (invalidated on restart / re-materialization).
    probe: Option<VolumeProbeReport>,
    /// The last system observation snapshot (System mode only): the
    /// authority's read, kept so `status()` answers without a bus
    /// round trip.
    system: Option<SystemVolumeSnapshot>,
}
