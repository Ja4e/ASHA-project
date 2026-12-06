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

use crate::logging::Logger;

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

/// The barrier's observable state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarrierStatus {
    /// The current mode.
    pub mode: BarrierMode,
    /// The barrier epoch (bumped by every hold/release and by every
    /// invalidation).
    pub epoch: u64,
    /// Whether the barrier currently holds the routing gates.
    pub held: bool,
    /// The last gate generation seen.
    pub generation: u64,
    /// The last verification verdict (for logs/GUI).
    pub last_verdict: String,
}

/// One per-call backend factory (the session's `make_backend`).
type Factory = Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync>;

/// The combined-output barrier: the strict routing-gate owner. Not a
/// recovery coordinator — it has no timers, no reconnection policy;
/// the StreamControlEngine drives it inside its own serialized jobs.
pub struct CombinedOutputBarrier {
    mode: BarrierMode,
    make_backend: Factory,
    logger: Logger,
    state: Mutex<BarrierState>,
}

#[derive(Debug)]
struct BarrierState {
    epoch: u64,
    held: bool,
    generation: u64,
    last_verdict: String,
    /// Whether the backend's refusal (legacy) was already logged.
    refusal_logged: bool,
}

impl CombinedOutputBarrier {
    /// Build the barrier. `mode` comes from AUDIO.DUAL_BARRIER; the
    /// constructor only resolves and stores.
    pub fn from_resolver(
        resolver: &asha_config::ConfigResolver,
        make_backend: Factory,
        logger: Logger,
    ) -> Arc<Self> {
        let mode = resolver
            .get("AUDIO.DUAL_BARRIER", TypeHint::Str, None, None, None)
            .as_str()
            .and_then(BarrierMode::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.DUAL_BARRIER has an invalid value; using 'strict' (choices: strict, independent, off)",
                );
                BarrierMode::Strict
            });
        if mode == BarrierMode::Independent {
            // The logger's tag is the section (DUAL-BARRIER); the
            // message text never repeats it (no doubled prefix).
            logger.warn(
                "independent mode: the strict two-device invariant is NOT enforced (a branch may forward while its twin is held)",
            );
        } else if mode == BarrierMode::Off {
            logger.warn(
                "off mode: the branch gates are never engaged (legacy routing semantics — whatever is linked, plays)",
            );
        }
        Arc::new(CombinedOutputBarrier {
            mode,
            make_backend,
            logger,
            state: Mutex::new(BarrierState {
                epoch: 0,
                held: false,
                generation: 0,
                last_verdict: "created (gates default closed)".into(),
                refusal_logged: false,
            }),
        })
    }

    /// Test-only constructor (a scripted backend factory + a mode;
    /// no resolver).
    pub fn for_tests(mode: BarrierMode, make_backend: Factory, logger: Logger) -> Arc<Self> {
        Arc::new(CombinedOutputBarrier {
            mode,
            make_backend,
            logger,
            state: Mutex::new(BarrierState {
                epoch: 0,
                held: false,
                generation: 0,
                last_verdict: "created (gates default closed)".into(),
                refusal_logged: false,
            }),
        })
    }

    pub fn mode(&self) -> BarrierMode {
        self.mode
    }

    /// The barrier's status (the GUI/diagnostic view).
    pub fn status(&self) -> BarrierStatus {
        let st = self.state.lock().unwrap();
        BarrierStatus {
            mode: self.mode,
            epoch: st.epoch,
            held: st.held,
            generation: st.generation,
            last_verdict: st.last_verdict.clone(),
        }
    }

    /// HOLD every routing branch gate (the strict barrier's global
    /// close). Idempotent; returns whether the routing side is
    /// enforceable at all (a legacy refusal is logged once and
    /// reported false — the sink-side gate remains the only gate).
    pub fn hold_all(&self, reason: &str) -> bool {
        if self.mode == BarrierMode::Off {
            return false;
        }
        let mut backend = (self.make_backend)();
        let mut st = self.state.lock().unwrap();
        st.epoch += 1;
        match backend.routing_gate_hold() {
            Ok(generation) => {
                st.held = true;
                st.generation = generation;
                st.last_verdict = format!("held ({reason}, generation {generation})");
                self.logger.info(&format!(
                    "routing gates held ({reason}, generation {generation})"
                ));
                true
            }
            Err(e) => {
                if !st.refusal_logged {
                    st.refusal_logged = true;
                    self.logger.warn(&format!(
                        "routing branch gates unavailable on this backend ({e}); the sink-side gate remains the only forwarding gate"
                    ));
                }
                st.last_verdict = format!("hold refused ({e})");
                false
            }
        }
    }

    /// Verify EVERY branch (present + streaming; the strict mode)
    /// and only then release the routing gates. A failed verification
    /// keeps the gates closed and reports false — the caller never
    /// proceeds to the (sink-side) release.
    pub fn verify_and_release(&self, reason: &str) -> bool {
        if self.mode == BarrierMode::Off {
            return true;
        }
        if self.mode == BarrierMode::Independent {
            // Per-branch flow control: release without the strict
            // verification (the documented invariant violation).
            let mut backend = (self.make_backend)();
            let mut st = self.state.lock().unwrap();
            st.epoch += 1;
            if let Ok(generation) = backend.routing_gate_release() {
                st.held = false;
                st.generation = generation;
                st.last_verdict = format!("released without verification ({reason})");
            }
            return true;
        }
        // Strict: the branch set must be uniformly ready.
        let verdict = self.verify_branches();
        let mut backend = (self.make_backend)();
        let mut st = self.state.lock().unwrap();
        st.epoch += 1;
        match verdict {
            Ok(()) => match backend.routing_gate_release() {
                Ok(generation) => {
                    st.held = false;
                    st.generation = generation;
                    st.last_verdict = format!("released ({reason}, generation {generation})");
                    self.logger.info(&format!(
                        "routing gates released ({reason}, generation {generation})"
                    ));
                    true
                }
                Err(e) => {
                    st.last_verdict = format!("release refused ({e})");
                    self.logger.warn(&format!("release refused: {e}"));
                    false
                }
            },
            Err(e) => {
                st.last_verdict = format!("verification failed ({e})");
                self.logger.warn(&format!(
                    "release denied ({reason}): {e} — the gates stay closed"
                ));
                false
            }
        }
    }

    /// The strict branch verification: every branch present AND
    /// streaming. An empty branch set is trivially ready (the single-
    /// output session); readiness of the frame DELIVERY is monitored
    /// through the same snapshot (a Streaming branch that never
    /// delivers while audio plays is a failure signal for the
    /// recovery policy, not a release blocker — silence may be the
    /// actual content).
    fn verify_branches(&self) -> Result<(), String> {
        let mut backend = (self.make_backend)();
        let snapshot: RoutingGateSnapshot = backend
            .routing_gate_state()
            .map_err(|e| format!("gate state unavailable: {e}"))?;
        for branch in &snapshot.branches {
            if !branch.present {
                return Err(format!(
                    "branch {} -> {} is not present in the graph",
                    branch.id, branch.target
                ));
            }
            if !branch.streaming {
                return Err(format!(
                    "branch {} -> {} is not streaming",
                    branch.id, branch.target
                ));
            }
        }
        Ok(())
    }

    /// Note a backend without branch gates (the legacy degradation):
    /// logged once, never swallowed, never fatal.
    pub fn note_unavailable(&self, why: &str) {
        let mut st = self.state.lock().unwrap();
        if !st.refusal_logged {
            st.refusal_logged = true;
            self.logger.warn(&format!(
                "branch state unavailable on this backend ({why}); the sink-side gate remains the only forwarding gate"
            ));
        }
    }

    /// The routing graph restarted (ServerRestarted): every epoch and
    /// gate state is stale — the gates died with the connection (the
    /// reconstruction path re-materializes and re-arms them).
    pub fn on_routing_restarted(&self) {
        let mut st = self.state.lock().unwrap();
        st.epoch += 1;
        st.held = false;
        st.generation = 0;
        st.last_verdict = "invalidated (audio server restarted)".into();
    }

    /// The raw snapshot passthrough (diagnostics/GUI).
    pub fn snapshot(&self) -> Result<RoutingGateSnapshot, String> {
        let mut backend = (self.make_backend)();
        backend.routing_gate_state()
    }
}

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

/// The DEFAULT-SINK lookup's distinct outcomes — failure is never
/// conflated with a genuine absence (the audit's finding 3: a backend
/// error must not masquerade as "no default sink").
#[derive(Debug, Clone, PartialEq)]
pub enum DefaultSinkOutcome {
    /// The default sink was discovered (its name).
    Discovered(String),
    /// The backend answered: there IS no default sink.
    Absent,
    /// The backend lookup itself failed (the error, preserved).
    Failed(String),
}

/// The default sink OBSERVATION's distinct outcomes.
#[derive(Debug, Clone, PartialEq)]
pub enum ObservationOutcome {
    /// Observed (the full observation).
    Observed(asha_audio::routing::SinkObservation),
    /// The backend answered: the sink carries no observable volume
    /// surface (a legitimate no-observation).
    Unavailable,
    /// The observation itself failed (the error, preserved).
    Failed(String),
    /// No observation was attempted (no default sink was resolved).
    NotAttempted,
}

/// One system-authority observation: what the default sink carries and
/// how the mirroring to the additional shared outputs went.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemVolumeSnapshot {
    /// The observed default sink's name.
    pub default_sink: Option<String>,
    /// The default-sink LOOKUP outcome (discovered / genuinely absent
    /// / failed) — failure is distinguishable from absence.
    pub default_sink_outcome: DefaultSinkOutcome,
    /// The observation itself (linear + mute + hardware flag).
    pub observation: Option<asha_audio::routing::SinkObservation>,
    /// The OBSERVATION outcome (observed / unavailable / failed / not
    /// attempted) — the full six-state contract of one pass.
    pub observation_outcome: ObservationOutcome,
    /// The effective percent on the PULSE CUBIC display scale (what
    /// the desktop's own slider would show for this linear).
    pub cubic_percent: Option<u32>,
    /// Per-additional-target mirror outcome (Ok = the linear + mute
    /// were applied and verified; Err = the target is reported
    /// unsupported — never a silent software fallback).
    pub mirrors: Vec<(String, Result<(), String>)>,
}

/// The system-mode volume authority: OBSERVES the default sink (never
/// writes it), mirrors its effective linear volume and mute state to
/// every additional shared physical output, and keeps the
/// application's own software gain at unity. Event-driven by the
/// caller (the pulse event loop pokes `observe_and_mirror` on sink
/// change/server-change events; epoch-guarded so a stale observation
/// cannot overwrite a newer one after a target change).
pub struct SystemVolumeAuthority {
    make_backend: Factory,
    logger: Logger,
    state: Mutex<SystemAuthorityState>,
}

#[derive(Debug)]
struct SystemAuthorityState {
    /// Bumped by every target-set change; an observation taken under
    /// an older epoch is discarded.
    epoch: u64,
    targets: Vec<String>,
    last: Option<SystemVolumeSnapshot>,
    /// Whether the branch unity gain was (re-)enforced for the
    /// current epoch.
    unity_epoch: u64,
    /// The route probe's user-visible degradation notice (None =
    /// healthy): set when a probe genuinely FAILED, cleared by the
    /// next successful probe, never set for an absent default sink.
    /// See [`SystemVolumeAuthority::note_probe_outcome`].
    route_probe_diagnostic: Option<RouteProbeDiagnostic>,
}

/// The route probe's user-facing diagnostic state: the notice text
/// (stable wording — ordinary users see this, never a Rust debug
/// dump), the epoch it was recorded under (a stale async completion
/// of an older epoch can neither overwrite nor resurrect it) and
/// whether it was already PUBLISHED (an identical persistent failure
/// is logged again for troubleshooting but not re-notified — the
/// anti-spam guard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteProbeDiagnostic {
    /// The user-visible notice (no internal debug representations).
    pub message: String,
    /// The observation epoch the notice was recorded under.
    pub epoch: u64,
    /// Whether the notice was already surfaced to the user (the
    /// anti-spam guard: an identical repeat stays visible but is not
    /// re-published).
    pub published: bool,
}

impl SystemVolumeAuthority {
    pub fn new(make_backend: Factory, logger: Logger) -> Arc<Self> {
        Arc::new(SystemVolumeAuthority {
            make_backend,
            logger,
            state: Mutex::new(SystemAuthorityState {
                epoch: 0,
                targets: Vec::new(),
                last: None,
                unity_epoch: u64::MAX,
                route_probe_diagnostic: None,
            }),
        })
    }

    /// The wiring refreshes the shared-output targets; every change
    /// bumps the epoch (stale in-flight observations are dropped).
    pub fn set_targets(&self, targets: Vec<String>) {
        let mut st = self.state.lock().unwrap();
        st.epoch += 1;
        st.targets = targets;
    }

    /// The epoch (the caller guards async results with it).
    pub fn epoch(&self) -> u64 {
        self.state.lock().unwrap().epoch
    }

    /// The last observation (the GUI's read model).
    pub fn snapshot(&self) -> Option<SystemVolumeSnapshot> {
        self.state.lock().unwrap().last.clone()
    }

    /// One observation-and-mirror pass. Runs OFF the GUI and OFF the
    /// real-time audio threads (the caller's worker). Reads the
    /// default sink's effective state, mirrors the LINEAR value (no
    /// percentage conversion — the same number the node carries) and
    /// the mute flag to every additional shared output, and enforces
    /// the branch software gain at unity once per epoch.
    pub fn observe_and_mirror(&self) -> Option<SystemVolumeSnapshot> {
        let (epoch, targets) = {
            let st = self.state.lock().unwrap();
            (st.epoch, st.targets.clone())
        };
        let snapshot = self.observe_inner(epoch, &targets)?;
        let mut st = self.state.lock().unwrap();
        // A target-set change raced us: the observation is stale.
        if st.epoch != epoch {
            self.logger
                .debug("[system-VOLUME] stale observation dropped (targets changed)");
            return None;
        }
        st.last = Some(snapshot.clone());
        self.note_probe_outcome_locked(&mut st, &snapshot);
        Some(snapshot)
    }

    /// Record the route probe's diagnostic outcome from one
    /// committed snapshot. A genuine failure (the default-sink lookup
    /// errored, or the observation of a resolved sink errored) sets
    /// the user-visible notice; a healthy pass — including a genuine
    /// ABSENT default sink, which is an expected condition, not a
    /// failure — clears it. The notice is deduplicated: an identical
    /// persistent failure keeps the visible state but is not marked
    /// for re-publication (the anti-spam guard); a CHANGED failure
    /// or a fresh failure after a healthy pass is published again.
    fn note_probe_outcome_locked(
        &self,
        st: &mut SystemAuthorityState,
        snapshot: &SystemVolumeSnapshot,
    ) {
        let failure = probe_failure_text(snapshot);
        match failure {
            None => {
                if st.route_probe_diagnostic.is_some() {
                    self.logger
                        .info("[system-VOLUME] route probe healthy again; clearing the notice");
                }
                st.route_probe_diagnostic = None;
            }
            Some(message) => {
                let unchanged = st
                    .route_probe_diagnostic
                    .as_ref()
                    .is_some_and(|d| d.message == message);
                if unchanged {
                    // Still visible (the field stays), NOT re-notified.
                    // The log keeps the troubleshooting trail.
                    self.logger.warn(&format!(
                        "[system-VOLUME] route probe still failing: {message}"
                    ));
                } else {
                    self.logger.warn(&format!(
                        "[system-VOLUME] route probe failed: {message} — surfacing the notice"
                    ));
                    st.route_probe_diagnostic = Some(RouteProbeDiagnostic {
                        message,
                        epoch: st.epoch,
                        published: false,
                    });
                }
            }
        }
    }

    /// The current route-probe diagnostic (the GUI's read model):
    /// `None` when the probe is healthy (or nothing was probed yet).
    pub fn probe_diagnostic(&self) -> Option<RouteProbeDiagnostic> {
        self.state.lock().unwrap().route_probe_diagnostic.clone()
    }

    /// Mark the current diagnostic as published (the anti-spam
    /// guard's consumption side): the caller publishes the notice
    /// once per distinct failure; a repeat of the SAME failure is not
    /// re-published. A no-op when the diagnostic was already
    /// published or was cleared in the meantime.
    pub fn mark_probe_diagnostic_published(&self) {
        let mut st = self.state.lock().unwrap();
        if let Some(d) = st.route_probe_diagnostic.as_mut() {
            d.published = true;
        }
    }

    fn observe_inner(&self, epoch: u64, targets: &[String]) -> Option<SystemVolumeSnapshot> {
        let mut backend = (self.make_backend)();
        // The software gain stays at unity — enforced once per epoch
        // (the branches are re-materialized per routing start).
        {
            let mut st = self.state.lock().unwrap();
            if st.unity_epoch != epoch {
                st.unity_epoch = epoch;
                drop(st);
                if let Err(e) = backend.set_branch_volume(1.0) {
                    // The legacy backend has no branch gain: its only
                    // surface IS the sink volume, which the mirror
                    // writes cover. Not a software fallback.
                    self.logger.debug(&format!(
                        "[system-VOLUME] branch unity not enforceable on this backend ({e})"
                    ));
                }
            }
        }
        // The audit's finding 3: a backend FAILURE is never conflated
        // with a genuine ABSENCE. Both lookups keep their three
        // outcomes distinct; failures are logged (once per pass — the
        // caller pokes on events, not on a timer) and carried into
        // the snapshot for the consumers to see.
        let default_sink_outcome = match backend.default_sink() {
            Ok(Some(name)) => DefaultSinkOutcome::Discovered(name),
            Ok(None) => DefaultSinkOutcome::Absent,
            Err(e) => {
                self.logger.warn(&format!(
                    "[system-VOLUME] default-sink lookup failed: {e} — reported as a failure, not as an absence"
                ));
                DefaultSinkOutcome::Failed(e)
            }
        };
        let default_sink = match &default_sink_outcome {
            DefaultSinkOutcome::Discovered(name) => Some(name.clone()),
            _ => None,
        };
        let observation_outcome = match &default_sink {
            Some(name) => match backend.observe_sink(name) {
                Ok(Some(obs)) => ObservationOutcome::Observed(obs),
                Ok(None) => ObservationOutcome::Unavailable,
                Err(e) => {
                    self.logger.warn(&format!(
                        "[system-VOLUME] observation of {name} failed: {e} — reported as a failure, not as an absence"
                    ));
                    ObservationOutcome::Failed(e)
                }
            },
            // No default sink resolved (absent or failed): nothing to
            // observe. The two remain distinguishable through
            // `default_sink_outcome`.
            None => ObservationOutcome::NotAttempted,
        };
        let observation = match &observation_outcome {
            ObservationOutcome::Observed(obs) => Some(*obs),
            _ => None,
        };
        let mut mirrors = Vec::new();
        if let Some(obs) = observation.as_ref() {
            // Mirror to every ADDITIONAL shared output (the default
            // sink itself is the authority — never written).
            for target in targets {
                if Some(target) == default_sink.as_ref() {
                    continue;
                }
                let volume = backend.set_sink_volume_linear(target, obs.linear);
                let mute = backend.set_sink_mute(target, obs.muted);
                let combined = match (volume, mute) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                };
                if let Err(e) = &combined {
                    // Reported explicitly; NOT a software-attenuation
                    // fallback.
                    self.logger.warn(&format!(
                        "[system-VOLUME] mirror to {target} failed: {e} — the output is reported unsupported for hardware volume mirroring"
                    ));
                }
                mirrors.push((target.clone(), combined));
            }
        }
        let cubic_percent = observation
            .as_ref()
            .map(|o| asha_audio::routing::linear_to_cubic_percent(o.linear));
        Some(SystemVolumeSnapshot {
            default_sink,
            default_sink_outcome,
            observation,
            observation_outcome,
            cubic_percent,
            mirrors,
        })
    }
}

/// The route probe's USER-FACING failure text for one committed
/// snapshot: `None` when the probe is healthy — including a genuinely
/// ABSENT default sink (an expected condition, never a failure) and a
/// resolved sink that carries no volume surface (a legitimate
/// no-observation). A genuine failure produces one stable,
/// user-readable sentence: the underlying backend text is quoted as
/// the detail (it already reads as a plain message — "connection
/// refused", "no such sink" — never a Rust debug dump), and the
/// sentence tells the user what actually stopped working.
pub fn probe_failure_text(snapshot: &SystemVolumeSnapshot) -> Option<String> {
    match &snapshot.default_sink_outcome {
        DefaultSinkOutcome::Failed(detail) => Some(format!(
            "The default audio output could not be looked up ({detail}); \
             the output volume is not being tracked. Switching outputs or \
             restarting the audio server should clear this."
        )),
        // An absent default sink is EXPECTED (a fresh audio server, a
        // headless session): not a failure, no notice.
        DefaultSinkOutcome::Absent => None,
        DefaultSinkOutcome::Discovered(name) => match &snapshot.observation_outcome {
            ObservationOutcome::Failed(detail) => Some(format!(
                "The default audio output '{name}' could not be read ({detail}); \
                 its volume state is unknown until the next audio event."
            )),
            // A listed sink with no volume surface and a successful
            // observation are both healthy.
            ObservationOutcome::Observed(_) | ObservationOutcome::Unavailable => None,
            // Not attempted only happens when no default sink resolved —
            // the Discovered arm cannot reach it, but stay honest: no
            // notice without a failure.
            ObservationOutcome::NotAttempted => None,
        },
    }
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

impl OutputVolumeController {
    pub fn from_resolver(
        resolver: &asha_config::ConfigResolver,
        make_backend: Factory,
        logger: Logger,
    ) -> Arc<Self> {
        let mode = resolver
            .get("AUDIO.OUTPUT_VOLUME_MODE", TypeHint::Str, None, None, None)
            .as_str()
            .and_then(VolumeMode::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.OUTPUT_VOLUME_MODE has an invalid value; using 'auto' (choices: auto, hardware, software)",
                );
                VolumeMode::Auto
            });
        let percent = resolver
            .get(
                "AUDIO.OUTPUT_VOLUME_DEFAULT",
                TypeHint::Int,
                None,
                None,
                None,
            )
            .as_i64()
            .unwrap_or(100)
            .clamp(0, 150) as u32;
        Arc::new(OutputVolumeController {
            mode: AtomicU8::new(mode as u8),
            make_backend,
            targets: Mutex::new(Vec::new()),
            state: Mutex::new(VolumeState {
                percent,
                mechanism: VolumeMechanism::SoftwareBoth,
                probe: None,
                system: None,
            }),
            logger,
            legacy_noted: Mutex::new(false),
            strategy: Mutex::new(asha_audio::output_strategy::OutputStrategyEngine::new()),
            capabilities: Mutex::new(std::collections::BTreeMap::new()),
            generations: Mutex::new(std::collections::BTreeMap::new()),
            hardware_dispatcher: Mutex::new(None),
            completion_sink: Mutex::new(None),
        })
    }

    /// Test-only constructor (a scripted backend factory + a mode;
    /// no resolver).
    pub fn for_tests(mode: VolumeMode, make_backend: Factory, logger: Logger) -> Arc<Self> {
        Arc::new(OutputVolumeController {
            mode: AtomicU8::new(mode as u8),
            make_backend,
            targets: Mutex::new(Vec::new()),
            state: Mutex::new(VolumeState {
                percent: 100,
                mechanism: VolumeMechanism::SoftwareBoth,
                probe: None,
                system: None,
            }),
            logger,
            legacy_noted: Mutex::new(false),
            strategy: Mutex::new(asha_audio::output_strategy::OutputStrategyEngine::new()),
            capabilities: Mutex::new(std::collections::BTreeMap::new()),
            generations: Mutex::new(std::collections::BTreeMap::new()),
            hardware_dispatcher: Mutex::new(None),
            completion_sink: Mutex::new(None),
        })
    }

    /// Report one output's capability (the application's lifecycle
    /// hook: DeviceReady / capability refresh / disconnect). The
    /// per-output strategy follows on the NEXT apply — capabilities
    /// are input, never applied mid-round. A sink not (yet) in the
    /// targets still gets its note (it may join later).
    pub fn note_output(&self, sink: &str, note: OutputCapabilityNote) {
        let mut caps = self.capabilities.lock().unwrap();
        let first = !caps.contains_key(sink);
        caps.insert(sink.to_owned(), note.clone());
        if first {
            self.logger.info(&format!(
                "[OUTPUT-VOLUME] output {sink} capability: {:?} / {:?}",
                note.category, note.usability
            ));
        }
        // Register with the strategy engine (idempotent; a refresh
        // preserves the volume state).
        self.strategy.lock().unwrap().register(
            asha_audio::output_strategy::OutputId {
                sink: sink.to_owned(),
                category: note.category,
            },
            note.usability,
        );
    }

    /// P3 — note that one output's hardware writes route through the
    /// PIPEWIRE-MEDIATED node-volume surface (the wiring verified a
    /// HARDWARE-flagged route volume with a volumeStep on the
    /// output's node): sets the pw-node protocol override AND the
    /// ControlSupported availability on the engine.
    pub fn note_pw_mediated(&self, sink: &str) {
        self.strategy.lock().unwrap().note_pw_mediated(sink);
    }

    /// P3 — the PipeWire-mediated surface went away (node lost its
    /// hardware route / PipeWire restart): clear the override and
    /// apply the caller's ownership verdict.
    pub fn clear_pw_mediated(
        &self,
        sink: &str,
        availability: asha_audio::output_strategy::ControlAvailability,
    ) {
        self.strategy
            .lock()
            .unwrap()
            .clear_pw_mediated(sink, availability);
    }

    /// Note one output's ACTUAL control availability (the P1.4
    /// capability feed: the ownership-aware refinement — the strategy
    /// engine re-derives its mechanism from ACTUAL control
    /// availability, not property presence). A CHANGING availability
    /// under an outstanding write invalidates it (the engine's
    /// pending-op gate).
    pub fn note_control_availability(
        &self,
        sink: &str,
        availability: asha_audio::output_strategy::ControlAvailability,
    ) {
        self.strategy
            .lock()
            .unwrap()
            .note_control_availability(sink, availability);
    }

    /// An output left the topology (its branch is gone): drop its
    /// capability note and its strategy state. The survivors are
    /// untouched.
    pub fn forget_output(&self, sink: &str) {
        self.capabilities.lock().unwrap().remove(sink);
        self.generations.lock().unwrap().remove(sink);
        self.strategy.lock().unwrap().unregister(sink);
    }

    /// Record one output's CURRENT connection generation (the
    /// device lifecycle's per-device counter, keyed by the sink the
    /// device's audio routes into). Every dispatched hardware
    /// operation freezes the generation at dispatch time; a
    /// completion from a different generation (a disconnect/reconnect
    /// in between) is rejected by the strict identity match (P0.2).
    ///
    /// A generation CHANGE under an outstanding operation INVALIDATES
    /// it (the device disconnected and reconnected between dispatch
    /// and completion — the operation belongs to the dead
    /// connection): the pending op is cleared, so the late completion
    /// finds nothing to match and is rejected with zero side effects.
    pub fn note_output_generation(&self, sink: &str, generation: u64) {
        let changed = {
            let mut generations = self.generations.lock().unwrap();
            let changed = generations.get(sink).copied() != Some(generation);
            generations.insert(sink.to_owned(), generation);
            changed
        };
        if changed {
            let pending = self.strategy.lock().unwrap().pending_operation(sink);
            if pending.is_some() {
                self.strategy.lock().unwrap().invalidate_output(sink);
                self.logger.info(&format!(
                    "[OUTPUT-VOLUME] {sink} connection generation moved to {generation}: the \
                     outstanding hardware operation (gen {}) is invalidated — its late \
                     completion will be rejected",
                    pending
                        .map(|op| op.connection_generation)
                        .unwrap_or(generation)
                ));
            }
        }
    }

    /// Drop one output's generation note (the device left: its
    /// generation mapping goes with it, exactly like the capability
    /// note in [`Self::forget_output`]).
    pub fn forget_output_generation(&self, sink: &str) {
        self.generations.lock().unwrap().remove(sink);
    }

    /// Install the HARDWARE DISPATCHER (P0.1): the wiring's seam for
    /// turning per-output hardware actions into real protocol writes
    /// (ASHA GATT / AVRCP / VCS). `completion` is the reporting
    /// channel back into this controller — the dispatcher calls it
    /// with `(sink, confirmed)`; the controller completes the
    /// CURRENT pending operation for that sink through the strict
    /// identity match.
    pub fn install_hardware_dispatcher(
        &self,
        dispatcher: Arc<dyn HardwareDispatcher>,
        completion: DispatcherCompletion,
    ) {
        *self.completion_sink.lock().unwrap() = Some(completion);
        *self.hardware_dispatcher.lock().unwrap() = Some(dispatcher);
    }

    /// The per-output strategy report (the GUI/diagnostic view: every
    /// output's mechanism, status, requested/confirmed values).
    pub fn output_report(&self) -> Vec<asha_audio::output_strategy::OutputVolumeState> {
        self.strategy
            .lock()
            .unwrap()
            .outputs()
            .into_iter()
            .cloned()
            .collect()
    }

    /// The current targets (the wiring sets them after every
    /// resolution refresh).
    pub fn set_targets(&self, targets: Vec<String>) {
        *self.targets.lock().unwrap() = targets;
    }

    /// The last status (the GUI view).
    pub fn status(&self) -> OutputVolumeStatus {
        let st = self.state.lock().unwrap();
        let mode = self.mode();
        OutputVolumeStatus {
            percent: st.percent,
            mechanism: st.mechanism.clone(),
            read_only: mode == VolumeMode::System,
            observed_muted: st
                .system
                .as_ref()
                .and_then(|g| g.observation.as_ref().map(|o| o.muted)),
        }
    }

    /// Apply one logical percent (0..=100; >100 = amplification, the
    /// pactl level). Off the GUI thread (the caller's worker).
    pub fn apply(&self, percent: u32) -> OutputVolumeStatus {
        if self.mode() == VolumeMode::System {
            // the desktop owns the physical volume in this mode: the
            // application never writes it (the GUI's slider is
            // read-only; an automation path that still calls apply is
            // refused loudly rather than silently competing).
            let st = self.state.lock().unwrap();
            return OutputVolumeStatus {
                percent: st.percent,
                mechanism: VolumeMechanism::Failed(
                    "the desktop owns the output volume (AUDIO.OUTPUT_VOLUME_MODE=system); the application does not write it"
                        .into(),
                ),
                read_only: true,
                observed_muted: st
                    .system
                    .as_ref()
                    .and_then(|g| g.observation.as_ref().map(|o| o.muted)),
            };
        }
        let percent = percent.min(150);
        let targets = self.targets.lock().unwrap().clone();
        let mechanism = self.apply_inner(percent, &targets);
        let mut st = self.state.lock().unwrap();
        st.percent = percent;
        st.mechanism = mechanism.clone();
        OutputVolumeStatus {
            percent,
            mechanism,
            read_only: false,
            observed_muted: None,
        }
    }

    /// Record a system observation into the status view (the authority
    /// calls this after every `observe_and_mirror`): the observed
    /// cubic percent becomes the status percent — the GUI shows what
    /// system actually set, never a stale requested value.
    pub fn note_system_observation(&self, snapshot: &SystemVolumeSnapshot) {
        let mut st = self.state.lock().unwrap();
        st.system = Some(snapshot.clone());
        if let Some(percent) = snapshot.cubic_percent {
            st.percent = percent;
        }
    }

    /// Transition the volume-control mode at RUNTIME, transactionally:
    /// validate every participating device first (hardware requires
    /// the verified probe on ALL targets), prepare the inactive
    /// stage, apply, and only commit the new mode when the whole
    /// transition reached a consistent state — otherwise the previous
    /// mode and volume are restored and the failure is returned.
    pub fn set_mode(&self, new_mode: VolumeMode) -> Result<OutputVolumeStatus, String> {
        if new_mode == self.mode() {
            return Ok(self.status());
        }
        let targets = self.targets.lock().unwrap().clone();
        if targets.is_empty() {
            return Err("no physical output targets resolved".into());
        }
        let mut backend = (self.make_backend)();
        if new_mode == VolumeMode::Hardware {
            // Validation BEFORE any change: every target must carry a
            // verified hardware surface. One unsupported device fails
            // the whole transition (mixed modes are never created).
            let probe = backend
                .probe_output_volume(&targets)
                .map_err(|e| format!("the volume probe failed: {e}"))?;
            let unsupported: Vec<String> = probe
                .targets
                .iter()
                .filter(|t| !(t.node_verified && t.hardware))
                .map(|t| t.target.clone())
                .collect();
            if !unsupported.is_empty() {
                return Err(format!(
                    "hardware volume is not verified on {} (all shared devices must \
                     support it; the mode is not applied)",
                    unsupported.join(", ")
                ));
            }
        }
        let previous_percent = self.state.lock().unwrap().percent;
        // P1.1 — THE SYSTEM TRANSITION: entering System mode must
        // issue NO hardware writes, NO branch-volume writes and NO
        // competing application volume mutation. The transition is
        // therefore NOT an apply: the desktop's own control already
        // governs the outputs (nothing to move), the strategy
        // engine's pending hardware operations are invalidated (the
        // mode change superseded them — a late completion is
        // rejected), and the mode commits directly. Leaving System
        // (to Software/Hardware/Auto) is a normal apply under the
        // new mode (the transition below).
        if new_mode == VolumeMode::System {
            {
                let caps = self.capabilities.lock().unwrap().clone();
                let generations = self.generations.lock().unwrap().clone();
                let mut backend = (self.make_backend)();
                let mut engine = self.strategy.lock().unwrap();
                // The engine's System round: zero writes, pending ops
                // invalidated, the diagnostic states refreshed.
                let _ = engine.apply(
                    backend.as_mut(),
                    asha_audio::output_strategy::StrategyMode::System,
                    asha_audio::routing::percent_to_linear(previous_percent),
                    |sink| caps.get(sink).and_then(|c| c.scale),
                    |sink| generations.get(sink).copied().unwrap_or(0),
                );
            }
            self.mode.store(new_mode as u8, Ordering::Relaxed);
            self.logger.info(
                "volume-control mode transitioned to System: the desktop owns the output \
                 volume; the application writes nothing (pending hardware operations \
                 invalidated)",
            );
            let st = self.state.lock().unwrap();
            return Ok(OutputVolumeStatus {
                percent: st.percent,
                mechanism: st.mechanism.clone(),
                read_only: true,
                observed_muted: st
                    .system
                    .as_ref()
                    .and_then(|g| g.observation.as_ref().map(|o| o.muted)),
            });
        }
        // The transition applies the LAST volume under the NEW mode;
        // only a fully consistent result commits the mode — a failure
        // rolls back to the previous mode's volume state.
        let mechanism = self.apply_with(new_mode, previous_percent, &targets);
        if matches!(mechanism, VolumeMechanism::Failed(_)) {
            let rollback = self.apply_with(self.mode(), previous_percent, &targets);
            self.logger.warn(&format!(
                "mode transition to {new_mode:?} failed ({mechanism:?}); \
                 rolled back to {:?} ({rollback:?})",
                self.mode()
            ));
            return Err(format!(
                "the transition failed and was rolled back: {mechanism:?}"
            ));
        }
        // Commit: the state now describes the NEW mode's consistent
        // state; the probe cache belongs to the old mode and is
        // dropped.
        {
            let mut st = self.state.lock().unwrap();
            st.mechanism = mechanism.clone();
            st.percent = previous_percent;
            st.probe = None;
        }
        self.mode.store(new_mode as u8, Ordering::Relaxed);
        self.logger
            .info(&format!("volume-control mode transitioned to {new_mode:?}"));
        Ok(OutputVolumeStatus {
            percent: previous_percent,
            mechanism,
            read_only: new_mode == VolumeMode::System,
            observed_muted: None,
        })
    }

    /// The controller's mode (read-only view).
    pub fn mode(&self) -> VolumeMode {
        VolumeMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    fn apply_inner(&self, percent: u32, targets: &[String]) -> VolumeMechanism {
        self.apply_with(self.mode(), percent, targets)
    }

    /// The application step, parameterised by the mode (the
    /// transactional transition applies under the CANDIDATE mode
    /// before committing it).
    fn apply_with(&self, mode: VolumeMode, percent: u32, targets: &[String]) -> VolumeMechanism {
        if targets.is_empty() {
            return VolumeMechanism::Failed("no physical output targets resolved".into());
        }
        let mut backend = (self.make_backend)();
        let linear = asha_audio::routing::percent_to_linear(percent);
        // THE PER-OUTPUT STRATEGY PATH: when the capability feed knows
        // about the outputs (the heterogeneous topology — any mix of
        // ASHA, Classic and LE Audio), each output gets its OWN
        // policy through the strategy engine instead of the identical
        // both-targets policy below. Outputs WITHOUT a note keep the
        // legacy path (no behavioral change for the pure-ASHA default
        // and the legacy backend, which has no per-target branch
        // gain anyway).
        let caps = self.capabilities.lock().unwrap().clone();
        let known: Vec<&String> = targets.iter().filter(|t| caps.contains_key(*t)).collect();
        if !caps.is_empty() && known.len() == targets.len() {
            return self.apply_mixed(mode, &mut *backend, linear, percent, &caps);
        }
        match mode {
            VolumeMode::Hardware => self.apply_hardware(&mut *backend, targets, linear, percent),
            VolumeMode::Software => self.apply_software(&mut *backend, targets, linear),
            VolumeMode::Auto => {
                let hardware_ok = self.probe_says_hardware(&mut *backend, targets);
                if hardware_ok {
                    self.apply_hardware(&mut *backend, targets, linear, percent)
                } else {
                    self.apply_software(&mut *backend, targets, linear)
                }
            }
            VolumeMode::System => VolumeMechanism::Failed(
                "the desktop owns the output volume; the application does not write it".into(),
            ),
        }
    }

    /// The probe decision: hardware mode ONLY when EVERY target's
    /// probe reports node_verified AND hardware. The probe is cached
    /// until invalidated (restart / re-materialization).
    fn probe_says_hardware(&self, backend: &mut dyn RoutingBackend, targets: &[String]) -> bool {
        let cached = self.state.lock().unwrap().probe.clone();
        let probe = match cached {
            Some(probe) if probe.targets.len() == targets.len() => probe,
            _ => match backend.probe_output_volume(targets) {
                Ok(probe) => {
                    self.state.lock().unwrap().probe = Some(probe.clone());
                    probe
                }
                Err(_) => return false,
            },
        };
        probe.targets.iter().all(|t| t.node_verified && t.hardware)
    }

    /// The PER-OUTPUT apply path (the heterogeneous topology). The
    /// strategy engine computes each output's policy; the branch
    /// gains land synchronously and verifiably; the hardware writes
    /// are dispatched through the installed
    /// [`HardwareDispatcher`] (P0.1) — a REAL protocol operation per
    /// action, never a log line. Without a dispatcher the hardware
    /// actions resolve FAILED immediately (honest reporting, never a
    /// silent no-op). The mechanism reports the per-output split
    /// honestly — partial failure is never global success.
    fn apply_mixed(
        &self,
        mode: VolumeMode,
        backend: &mut dyn asha_audio::routing::RoutingBackend,
        linear: f32,
        percent: u32,
        caps: &std::collections::BTreeMap<String, OutputCapabilityNote>,
    ) -> VolumeMechanism {
        use asha_audio::output_strategy::StrategyMode;
        // P1.1 — THE SYSTEM CONTRACT at the controller level: System
        // mode never reaches this point (apply() refuses it and
        // set_mode(System) never calls apply_with); if a future
        // caller routes it here anyway, the engine's System early
        // return guarantees ZERO writes. The mapping below therefore
        // has exactly two arms.
        let strategy_mode = match mode {
            VolumeMode::Software => StrategyMode::Software,
            VolumeMode::Hardware | VolumeMode::Auto => StrategyMode::Hardware,
            VolumeMode::System => StrategyMode::System,
        };
        let generations = self.generations.lock().unwrap().clone();
        let (actions, report) = {
            let mut engine = self.strategy.lock().unwrap();
            engine.apply(
                backend,
                strategy_mode,
                linear,
                |sink| caps.get(sink).and_then(|c| c.scale),
                |sink| generations.get(sink).copied().unwrap_or(0),
            )
        };
        // THE DISPATCH (P0.1): every hardware action goes to the
        // installed dispatcher — the application's protocol seam
        // that resolves the sink to its physical device and executes
        // the write (ASHA GATT / AVRCP / VCS). A dispatch that
        // cannot even be handed off (no dispatcher, a resolution
        // error) resolves as a FAILED completion NOW: the pending
        // operation is never left dangling and the mechanism never
        // reports an un-dispatched action as success.
        if !actions.is_empty() {
            let dispatcher = self.hardware_dispatcher.lock().unwrap().clone();
            match dispatcher {
                Some(dispatcher) => {
                    for action in &actions {
                        if let Some(op) = &action.op {
                            match dispatcher.dispatch(action) {
                                Ok(()) => {
                                    self.logger.info(&format!(
                                        "[OUTPUT-VOLUME] {} dispatched: hardware raw {} via \
                                         {} (op #{}, generation {}) — branch gain held at unity",
                                        op.sink,
                                        op.requested_raw,
                                        op.protocol,
                                        op.op_seq,
                                        op.connection_generation
                                    ));
                                }
                                Err(e) => {
                                    // Resolve the dispatch as FAILED:
                                    // the write never happened; the
                                    // output's state must say so.
                                    self.logger.warn(&format!(
                                        "[OUTPUT-VOLUME] {} hardware dispatch FAILED ({}): \
                                         the write never happened; the branch stays at unity \
                                         and the device's own level governs",
                                        op.sink, e
                                    ));
                                    self.complete_op(
                                        op,
                                        &asha_audio::output_strategy::HardwareWriteResult::DispatchFailed(e),
                                    );
                                }
                            }
                        }
                    }
                }
                None => {
                    // No dispatcher installed (the legacy
                    // configuration): the actions resolve FAILED —
                    // logged-but-not-dispatched is a defect the
                    // mechanism reports honestly, never a silent
                    // success (requirement P0.1).
                    let sinks: Vec<String> = actions
                        .iter()
                        .filter_map(|a| a.op.as_ref().map(|op| op.sink.clone()))
                        .collect();
                    self.logger.warn(&format!(
                        "[OUTPUT-VOLUME] no hardware dispatcher installed: {} hardware \
                         action(s) cannot reach their devices ({}) — resolving them failed",
                        sinks.len(),
                        sinks.join(", ")
                    ));
                    for action in &actions {
                        if let Some(op) = &action.op {
                            self.complete_op(
                                op,
                                &asha_audio::output_strategy::HardwareWriteResult::DispatchFailed(
                                    "no hardware dispatcher installed".into(),
                                ),
                            );
                        }
                    }
                }
            }
        }
        let hardware: Vec<String> = report
            .outputs
            .iter()
            .filter(|o| o.mechanism == asha_audio::output_strategy::OutputMechanism::HardwareUnity)
            .map(|o| o.output.sink.clone())
            .collect();
        let software: Vec<String> = report
            .outputs
            .iter()
            .filter(|o| o.mechanism == asha_audio::output_strategy::OutputMechanism::SoftwareGain)
            .map(|o| o.output.sink.clone())
            .collect();
        let failed = report.failed_outputs();
        if !failed.is_empty() {
            let names: Vec<String> = failed.iter().map(|o| o.output.sink.clone()).collect();
            self.logger.warn(&format!(
                "[OUTPUT-VOLUME] per-output volume failed on {} (the other outputs keep their \
                 levels; no global fallback)",
                names.join(", ")
            ));
        }
        self.logger.info(&format!(
            "{percent}% applied as per-output strategies: {} hardware ({}), {} software ({})",
            hardware.len(),
            hardware.join(","),
            software.len(),
            software.join(",")
        ));
        VolumeMechanism::Mixed { hardware, software }
    }

    /// Complete one dispatched hardware operation through the strict
    /// identity match (the dispatcher's reporting channel and the
    /// failed-dispatch resolution both land here). The completion
    /// carries the EXACT ORIGINAL operation identity (P0.1) — the
    /// engine's gate rejects a superseded, generation-mismatched,
    /// wrong-protocol or removed operation with zero side effects.
    fn complete_op(
        &self,
        op: &asha_audio::output_strategy::HardwareOpId,
        result: &asha_audio::output_strategy::HardwareWriteResult,
    ) {
        let verdict = result.clone();
        if let Some(state) = self.strategy.lock().unwrap().confirm_hardware(op, result) {
            if result.is_confirmed() {
                self.logger.info(&format!(
                    "[OUTPUT-VOLUME] {} hardware volume confirmed at raw {} (op #{})",
                    op.sink, op.requested_raw, op.op_seq
                ));
            } else {
                self.logger.warn(&format!(
                    "[OUTPUT-VOLUME] {} hardware volume write NOT confirmed (raw {}, op #{}): \
                     {} — the branch gain stays at unity and the device's own level governs; \
                     the next request retries",
                    op.sink,
                    op.requested_raw,
                    op.op_seq,
                    verdict.label()
                ));
            }
            let _ = state;
        } else {
            // A stale completion (superseded, generation-mismatched,
            // wrong protocol, or no pending operation): rejected
            // with zero side effects — logged so the operator can
            // see the late write happened at the protocol level.
            self.logger.debug(&format!(
                "[OUTPUT-VOLUME] {} stale hardware completion dropped (op #{}, generation {}) — \
                 it matches no outstanding operation",
                op.sink, op.op_seq, op.connection_generation
            ));
        }
    }

    /// A dispatched per-output hardware write completed (the
    /// dispatcher's reporting channel calls this with the ORIGINAL
    /// operation identity and the protocol verdict — the P0.1
    /// completion contract). The controller NEVER looks up the
    /// current pending operation: the old
    /// `confirm_output_hardware(sink, confirmed)` reconstruction let
    /// an old completion confirm a newer request; that path is gone.
    pub fn on_hardware_completion(
        &self,
        op: &asha_audio::output_strategy::HardwareOpId,
        result: &asha_audio::output_strategy::HardwareWriteResult,
    ) {
        self.complete_op(op, result);
    }

    /// The dispatcher's lane-progress report (P0.2 serialization
    /// diagnostics): the engine's per-output queue state, for the
    /// GUI's Output Volume frame.
    pub fn on_lane_progress(&self, sink: &str, queued: usize, busy: bool) {
        self.strategy
            .lock()
            .unwrap()
            .note_lane_progress(sink, queued, busy);
    }

    /// Hardware mode: identical VERIFIED node volume on both targets.
    /// A failure on EITHER output transitions BOTH to software (the
    /// safe ordering: the software gain lands first, then the node
    /// volumes drop — no branch can get louder mid-transition).
    fn apply_hardware(
        &self,
        backend: &mut dyn RoutingBackend,
        targets: &[String],
        linear: f32,
        percent: u32,
    ) -> VolumeMechanism {
        // The INACTIVE stage first: the branch software gain goes to
        // UNITY (1.0, 0 dB) so hardware mode never stacks a software
        // attenuation on top of the mixer level. A branch-gain-capable
        // backend that fails here is reported (the native path's
        // in-process gain cannot fail silently).
        if let Err(e) = backend.set_branch_volume(1.0) {
            // The legacy backend has no branch gain — its sink-volume
            // path IS the surface; nothing to neutralise.
            self.logger.debug(&format!(
                "branch unity not enforceable on this backend ({e})"
            ));
        }
        let mut failures = Vec::new();
        for target in targets {
            if let Err(e) = backend.set_sink_volume_percent(target, percent) {
                failures.push(format!("{target}: {e}"));
            }
        }
        if failures.is_empty() {
            self.logger.info(&format!(
                "{percent}% applied as verified hardware volume on both outputs (linear {linear:.3})"
            ));
            return VolumeMechanism::HardwareBoth;
        }
        // The safe fallback transition: software FIRST, then the
        // hardware attempts are simply not repeated (their partial
        // state is left alone — the software gain now governs the
        // audible level on both branches; dropping the node volume
        // would only attenuate further, never amplify).
        self.logger.warn(&format!(
            "hardware volume failed ({}) — transitioning BOTH outputs to software",
            failures.join("; ")
        ));
        self.apply_software(backend, targets, linear)
    }

    /// Software mode: the identical branch gain on every branch. On
    /// the native backend this is in-process and verifiable; the
    /// legacy backend has no branch gain (its sink-volume path IS
    /// its only surface — documented as the legacy mechanism).
    fn apply_software(
        &self,
        backend: &mut dyn RoutingBackend,
        targets: &[String],
        linear: f32,
    ) -> VolumeMechanism {
        match backend.set_branch_volume(linear) {
            Ok(()) => {
                // The INACTIVE stage: the physical targets' node volume
                // goes to its MAXIMUM (100%), so software mode never
                // double-attenuates through a leftover hardware level.
                // GAIN FIRST, then the node maximum: raising a node
                // volume before the new gain lands could only make the
                // output louder than either the old or the new level.
                // The write happens ONLY when the observed level is not
                // already the maximum — an unconditional pactl write on
                // every slider move makes the combine module rebalance
                // its slave routes (an audible artifact); a no-op write
                // is never issued.
                let mut max_failures = Vec::new();
                for target in targets {
                    // Skip ONLY on a CONFIRMED maximum: an unknown or
                    // failed read still writes (the enforcement never
                    // assumes the level).
                    let already_max = matches!(backend.sink_volume_percent(target), Ok(Some(100)));
                    if already_max {
                        continue;
                    }
                    if let Err(e) = backend.set_sink_volume_percent(target, 100) {
                        max_failures.push(format!("{target}: {e}"));
                    }
                }
                if !max_failures.is_empty() {
                    self.logger.warn(&format!(
                        "hardware-stage maximum enforcement failed ({}) — the software gain governs, but a leftover hardware level may double-attenuate",
                        max_failures.join("; ")
                    ));
                }
                self.logger.info(&format!(
                    "software gain {linear:.3} applied identically to both branches"
                ));
                VolumeMechanism::SoftwareBoth
            }
            Err(e) => {
                // The legacy path: pactl sink volume on both targets.
                {
                    let mut noted = self.legacy_noted.lock().unwrap();
                    if !*noted {
                        *noted = true;
                        self.logger.info(&format!(
                            "branch gain unavailable ({e}); using the pactl sink-volume path on both targets"
                        ));
                    }
                }
                let mut failures = Vec::new();
                for target in targets {
                    // The pactl path is percent-level.
                    let percent = asha_audio::routing::linear_to_percent(linear);
                    if let Err(e) = backend.set_sink_volume_percent(target, percent) {
                        failures.push(format!("{target}: {e}"));
                    }
                }
                if failures.is_empty() {
                    VolumeMechanism::LegacySinkVolume
                } else {
                    VolumeMechanism::Failed(failures.join("; "))
                }
            }
        }
    }

    /// The audio server restarted: the probe cache and any node
    /// volume state are stale (the reconstruction path re-applies).
    pub fn on_routing_restarted(&self) {
        self.state.lock().unwrap().probe = None;
    }
}

/// How long the engine waits for the branch verification polling
/// (bounded; the strict release is denied after it).
const BRANCH_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// The tri-state branch wait verdict: `Unavailable` is a backend
/// WITHOUT branch gates (the legacy pactl degradation), `NotReady` is
/// the strict refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchWait {
    /// Every branch is present + streaming.
    Ready,
    /// The backend cannot report branch state at all (no branch
    /// gates — the legacy path).
    Unavailable(String),
    /// Bounded wait expired with branches not uniformly ready.
    NotReady(String),
}

/// Wait (bounded) for every branch to be present + streaming. Used
/// by the engine's release phase through the barrier.
pub fn wait_branches_ready(barrier: &CombinedOutputBarrier, timeout: Duration) -> BranchWait {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match barrier.snapshot() {
            Ok(snapshot) => {
                let all_ready = snapshot.branches.iter().all(|b| b.present && b.streaming);
                if all_ready {
                    return BranchWait::Ready;
                }
                if std::time::Instant::now() >= deadline {
                    return BranchWait::NotReady(format!(
                        "branches not ready within {timeout:?}: {:?}",
                        snapshot
                            .branches
                            .iter()
                            .map(|b| (b.target.clone(), b.present, b.streaming))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            Err(e) => return BranchWait::Unavailable(format!("gate state unavailable: {e}")),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The default engine integration helper: hold the routing gates at
/// Phase H. Returns whether the routing side is enforceable.
pub fn engine_hold(barrier: &Option<Arc<CombinedOutputBarrier>>, reason: &str) -> bool {
    match barrier {
        Some(barrier) => barrier.hold_all(reason),
        None => false,
    }
}

/// The default engine integration helper: strict verification then
/// release at Phase R. A failed verification keeps the gates closed
/// and reports false (the caller logs and does not release the
/// sink-side gate either — the strict barrier stays shut). A backend
/// WITHOUT branch gates (the legacy path) degrades exactly like the
/// Phase H hold refusal: logged once, the sink-side gate remains the
/// only forwarding gate — the release proceeds.
pub fn engine_release(barrier: &Option<Arc<CombinedOutputBarrier>>, reason: &str) -> bool {
    match barrier {
        Some(barrier) => {
            if barrier.mode() == BarrierMode::Off {
                // No branch gating at all (the documented off mode).
                return true;
            }
            match wait_branches_ready(barrier, BRANCH_VERIFY_TIMEOUT) {
                BranchWait::Ready => barrier.verify_and_release(reason),
                BranchWait::Unavailable(e) => {
                    barrier.note_unavailable(&e);
                    true
                }
                BranchWait::NotReady(e) => {
                    barrier.hold_all(&format!("{reason} blocked: {e}"));
                    false
                }
            }
        }
        None => true,
    }
}
