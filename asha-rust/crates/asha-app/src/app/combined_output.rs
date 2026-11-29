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
    /// The legacy pactl sink-volume path (verified per call by the
    /// backend's readback; hardware vs software is not
    /// distinguishable through pactl).
    LegacySinkVolume,
    /// The last apply failed (no change reached the outputs).
    Failed(String),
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
}

/// One system-authority observation: what the default sink carries and
/// how the mirroring to the additional shared outputs went.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemVolumeSnapshot {
    /// The observed default sink's name.
    pub default_sink: Option<String>,
    /// The observation itself (linear + mute + hardware flag).
    pub observation: Option<asha_audio::routing::SinkObservation>,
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
        Some(snapshot)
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
        let default_sink = backend.default_sink().ok().flatten();
        let observation = match &default_sink {
            Some(name) => backend.observe_sink(name).ok().flatten(),
            None => None,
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
            observation,
            cubic_percent,
            mirrors,
        })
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
        })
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
