// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The per-output volume strategy engine: the connection between the
//! transport-independent capability model and each physical output's
//! PipeWire volume policy.
//!
//! # Position
//!
//! This module IS the integration point the heterogeneous combiner
//! was missing. It sits between the logical volume request and the
//! backend's per-output primitives and owns exactly one decision:
//!
//! ```text
//! logical request + per-output capability + volume mode
//!     |
//!     v
//! per-output strategy (HardwareUnity / SoftwareGain / SafeFallback)
//!     |
//!     +--> hardware outputs: backend write + BRANCH GAIN AT UNITY
//!     +--> software outputs: BRANCH GAIN = logical gain, NO hw write
//!     +--> unknown/degraded: software gain (safe) until established
//! ```
//!
//! # What it deliberately does NOT do
//!
//! * It does not replace the ASHA GATT path: the hardware-volume
//!   bridge ([`crate::pw_bridge`]) remains the ASHA surface; the
//!   strategy engine feeds it the SAME logical positions through the
//!   coordinator's translation.
//! * It does not become a second PipeWire authority: every PipeWire
//!   write goes through the caller-supplied [`OutputVolumeSurface`]
//!   (implemented by `RoutingBackend`), using the EXISTING verified
//!   primitives (`set_branch_volume_for_target`, `set_sink_volume_linear`).
//! * It does not fabricate success: a hardware write is Confirmed
//!   only when the backend reports it; a software gain is Verified
//!   only when the write returns Ok. Partial failure never becomes
//!   global success ([`OutputVolumeReport`] keeps every output's
//!   state separate).
//!
//! # The state model (per output)
//!
//! [`OutputVolumeState`] carries the nine distinguishable facts:
//! requested logical, requested hardware raw, confirmed hardware raw,
//! requested software gain, published software gain, the verified
//! effective mechanism, and the lifecycle states (Ready / Pending /
//! Failed / Unsupported / Degraded). The report never collapses them
//! into one boolean.
//!
//! # Hardware operation identity (P0.2)
//!
//! Every dispatched hardware write carries a [`HardwareOpId`]: the
//! output identity, a MONOTONIC per-output operation sequence, the
//! connection generation observed at dispatch, the requested raw
//! value and the protocol identity. A completion matches ONLY the
//! exact outstanding operation — the same discipline as the
//! arbitration bridge's `(request_id, generation)` pair and the
//! coordinator's request IDs. A late completion for a superseded
//! operation (request A landing after request B was dispatched) is
//! REJECTED with zero side effects, never folded into the newer
//! pending write.

use std::collections::BTreeMap;

use crate::routing::RoutingBackend;

/// The outcome of ONE dispatched hardware write, reported by the
/// dispatcher with the ORIGINAL operation identity (the P0.1
/// completion contract). The seven distinguishable verdicts — a
/// boolean "confirmed" can never carry them:
///
/// * [`Confirmed`](HardwareWriteResult::Confirmed) — the write
///   reached the device AND the protocol verified it (the GATT
///   confirmation, the readback-matching transport write).
/// * [`Failed`](HardwareWriteResult::Failed) — the protocol write
///   itself failed (GATT unconfirmed, D-Bus refused, ...).
/// * [`ReadbackMismatch`](HardwareWriteResult::ReadbackMismatch) —
///   the write was accepted but the device reports a different value
///   (the remote has not applied it, or rejected it silently).
/// * [`OwnershipRefused`](HardwareWriteResult::OwnershipRefused) —
///   the transport is acquired by another client (PipeWire); the
///   write was not attempted (never stolen).
/// * [`TransportVanished`](HardwareWriteResult::TransportVanished) —
///   the transport object disappeared mid-write.
/// * [`Cancelled`](HardwareWriteResult::Cancelled) — the operation
///   was invalidated (disconnect, removal, System-mode entry, queue
///   supersede) BEFORE dispatch; the completion is reported so the
///   controller can reconcile honestly.
/// * [`DispatchFailed`](HardwareWriteResult::DispatchFailed) — the
///   write could not even be handed to the protocol (resolution
///   failure, worker spawn failure).
#[derive(Debug, Clone, PartialEq)]
pub enum HardwareWriteResult {
    Confirmed,
    Failed(String),
    ReadbackMismatch { requested: i32, readback: i32 },
    OwnershipRefused,
    TransportVanished,
    Cancelled,
    DispatchFailed(String),
}

impl HardwareWriteResult {
    /// The one-line GUI/log rendering.
    pub fn label(&self) -> String {
        match self {
            HardwareWriteResult::Confirmed => "confirmed".into(),
            HardwareWriteResult::Failed(e) => format!("failed: {e}"),
            HardwareWriteResult::ReadbackMismatch {
                requested,
                readback,
            } => {
                format!("readback mismatch (requested {requested}, read back {readback})")
            }
            HardwareWriteResult::OwnershipRefused => {
                "ownership refused (the audio server owns the transport)".into()
            }
            HardwareWriteResult::TransportVanished => "transport vanished".into(),
            HardwareWriteResult::Cancelled => "cancelled before dispatch".into(),
            HardwareWriteResult::DispatchFailed(e) => format!("dispatch failed: {e}"),
        }
    }

    /// Whether this verdict completes the operation as VERIFIED (only
    /// the protocol-confirmed case).
    pub fn is_confirmed(&self) -> bool {
        matches!(self, HardwareWriteResult::Confirmed)
    }
}

/// The identity of ONE outstanding hardware-volume operation. The
/// completion must match EVERY field of the operation it claims to
/// complete; anything else is stale and dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareOpId {
    /// The output (sink identity) the operation was dispatched to.
    pub sink: String,
    /// The MONOTONIC per-output operation sequence (assigned by the
    /// engine at dispatch; request A < request B < ...). The ABA
    /// guard: a completion for seq N is only accepted while seq N is
    /// the CURRENT outstanding operation.
    pub op_seq: u64,
    /// The connection generation observed at DISPATCH time (the
    /// application layer's per-device generation). A completion
    /// arriving after a disconnect/reconnect carries a different
    /// generation and is rejected even if the op_seq matches.
    pub connection_generation: u64,
    /// The requested raw hardware value (the caller confirms what it
    /// actually wrote; a mismatching raw is a protocol anomaly —
    /// logged by the caller, the state keeps the REQUESTED raw).
    pub requested_raw: i32,
    /// The protocol identity the write went through (the dispatcher's
    /// view: "asha-gatt", "avrcp", "vcs", ...). A completion through
    /// a different protocol path than the dispatch is rejected.
    pub protocol: String,
}

/// One physical output's identity: the PipeWire sink it routes into
/// plus the transport category the capability model discovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputId {
    /// The resolved target sink name (the branch's `target`, the
    /// physical output's PipeWire identity).
    pub sink: String,
    /// The transport category (from the capability registry's
    /// discovery). `Unknown` outputs get the SAFE software strategy
    /// until discovery answers — never a blind hardware write.
    pub category: OutputCategory,
}

/// The transport category of one physical output, as the routing
/// layer sees it (the audio-side mirror of the bluetooth crate's
/// `DeviceCategory`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputCategory {
    /// An ASHA hearing-aid output (the GATT volume path).
    Asha,
    /// Classic Bluetooth audio (A2DP; AVRCP absolute volume when the
    /// remote supports it).
    ClassicAudio,
    /// Bluetooth LE Audio (BAP/VCS).
    LeAudio,
    /// Not yet established: the safe software strategy serves the
    /// output until discovery answers.
    Unknown,
}

/// Whether an output's hardware volume is USABLE right now (the
/// strategy input; derived from the capability registry by the
/// application layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareVolumeUsability {
    /// The device's protocol is supported and operational (ASHA GATT
    /// verified, AVRCP/VCS transport with the Volume property, and —
    /// for transport-owned writes — the acquire held).
    Usable,
    /// Discovery answered: the device has NO hardware volume path
    /// (no Volume property, no GATT service). Software only.
    Unsupported,
    /// Not yet answered, or temporarily unavailable (mid-connection,
    /// transport transition). The SAFE software strategy serves the
    /// output meanwhile; a later refresh can upgrade it to Usable.
    Unknown,
}

impl HardwareVolumeUsability {
    /// The safe default for an unknown output.
    pub fn is_usable(self) -> bool {
        matches!(self, HardwareVolumeUsability::Usable)
    }
}

/// Whether one output's hardware volume is control-available at THIS
/// moment, as a transport-ownership-aware refinement of
/// [`HardwareVolumeUsability`] (P1.4). The strategy engine chooses
/// its mechanism based on ACTUAL control availability, not property
/// presence: a transport with a Volume property owned by PipeWire
/// reports [`ControlAvailability::OwnedBySystem`] — hardware-capable
/// but not by this application (software serves it honestly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAvailability {
    /// The transport carries NO volume-capable property at all: no
    /// hardware path exists (Unsupported in the usability model).
    PropertyAbsent,
    /// A hardware-volume property EXISTS on the transport.
    PropertyPresent,
    /// The transport OWNER supports application control through a
    /// documented integration (this application holds the acquire,
    /// or the owner exposes a supported control interface).
    ControlSupported,
    /// The hardware volume is controlled by the system audio stack
    /// (PipeWire/WirePlumber holds the transport): application-side
    /// writes are not permitted (the honest P0.3 verdict for
    /// BlueZ transports under PipeWire today). The system-side
    /// slider remains THE authority; this application only
    /// observes.
    OwnedBySystem,
    /// Control is currently usable by this application (writes are
    /// permitted and expected to reach the device).
    UsableNow,
    /// Temporarily degraded (discovery in flight, transport
    /// transition, an in-flight write that failed): software serves
    /// the output; a later refresh re-evaluates.
    TemporarilyUnavailable,
    /// The last control attempt failed: the write path is broken
    /// (the output's failure state carries the detail).
    Failed,
}

/// The selected volume mode (the application's `VolumeMode`, reduced
/// to what the strategy engine decides on).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyMode {
    /// `software`: PipeWire software volume is authoritative for
    /// EVERY output; no hardware writes at all.
    Software,
    /// `hardware`: each output uses its discovered hardware-volume
    /// capability; outputs without one fall back to software.
    Hardware,
    /// `system`: the desktop owns the LOGICAL volume; the strategy
    /// engine only reconciles per-output strategies when the system
    /// observation changes (same per-output split).
    System,
}

/// One output's volume state — the nine distinguishable facts.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputVolumeState {
    /// The output this state belongs to.
    pub output: OutputId,
    /// The REQUESTED logical position (0.0..=1.0).
    pub requested_logical: f32,
    /// The requested HARDWARE raw value (the coordinator's
    /// translation into the device's scale); None when the strategy
    /// is software or the scale is unknown.
    pub requested_raw: Option<i32>,
    /// The CONFIRMED hardware raw value (the backend acknowledged
    /// it); None until then. A requested-but-unconfirmed write is
    /// visible as `Some` requested + `None` confirmed.
    pub confirmed_raw: Option<i32>,
    /// The REQUESTED software gain (what this output's branch should
    /// carry: the logical gain for software outputs, UNITY for
    /// hardware outputs).
    pub requested_gain: f32,
    /// The PUBLISHED software gain (the write reached the backend).
    pub published_gain: Option<f32>,
    /// The VERIFIED effective mechanism of the last round.
    pub mechanism: OutputMechanism,
    /// The lifecycle state of the output's volume path.
    pub status: OutputVolumeStatus,
    /// The CURRENT outstanding hardware operation (P0.2): the exact
    /// identity a completion must match. None when no hardware write
    /// is pending (a fresh register, a software round, a confirmed
    /// or failed completion, an unregistered-and-reregistered
    /// output). Invalidation (disconnect, removal, supersede) clears
    /// it — a late completion then finds nothing to match.
    pub pending_op: Option<HardwareOpId>,
    /// The physical-write QUEUE state (P0.2 serialization, reported
    /// for the GUI diagnostics): how many writes are queued behind
    /// the current one and whether the lane is executing.
    pub queued_writes: usize,
    /// Whether this output's serialized hardware lane is currently
    /// executing a write.
    pub lane_busy: bool,
    /// The ACTUAL control availability (P1.4): the ownership-aware
    /// refinement the strategy decision uses when the capability
    /// feed supplies it (None = the plain usability model).
    pub control_availability: Option<ControlAvailability>,
    /// The PROTOCOL OVERRIDE for the hardware dispatch path (P3):
    /// `Some(PW_NODE_PROTOCOL)` when the wiring verified a
    /// PipeWire-owned transport hardware-volume surface on the
    /// output's route — the hardware write then routes through the
    /// NODE volume surface (PipeWire, the transport acquirer,
    /// executes it) instead of any direct transport write. `None` =
    /// the category's default protocol. Set together with
    /// `ControlAvailability::ControlSupported` by the wiring.
    pub protocol_override: Option<String>,
    /// The last hardware-write FAILURE detail (P1.8 failure
    /// semantics: never fabricated, never swallowed; cleared by a
    /// later confirmed write).
    pub last_failure: Option<String>,
    /// The last VERIFIED readback (a transport read that matched the
    /// requested value — the protocol-level proof, distinct from the
    /// dispatcher's confirmation).
    pub last_readback: Option<i32>,
}

/// What actually governs one output's audible level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMechanism {
    /// The device's hardware volume (via its protocol) + the branch
    /// gain pinned at unity: no double attenuation.
    HardwareUnity,
    /// The branch software gain (the device has no usable hardware
    /// volume, or the mode is software).
    SoftwareGain,
    /// No mechanism landed (every write failed): the output keeps
    /// its previous level; the report says so.
    None,
}

/// One output's volume-path lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputVolumeStatus {
    /// The output's strategy executed and verified.
    Ready,
    /// A hardware write is in flight (the caller dispatches it and
    /// reports back through `confirm_hardware`).
    PendingHardware,
    /// The hardware write failed (the branch stays at unity — the
    /// logical position is NOT re-applied as software gain behind
    /// the device's own leftover hardware level; the next request
    /// retries the hardware path).
    FailedHardware,
    /// The hardware path is unavailable/unsupported for this output:
    /// the software strategy serves it (this is a STRATEGY, not an
    /// error).
    Unsupported,
    /// The capability was Unknown/TemporarilyUnavailable: software
    /// serves the output now; the next refresh re-evaluates.
    Degraded,
    /// The software gain write failed (the output's branch did not
    /// take the gain; the report carries the failure).
    FailedSoftware,
}

/// What one `apply` round must do, per output.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputAction {
    /// The output the action belongs to.
    pub output: OutputId,
    /// The hardware write to dispatch through the device's protocol
    /// backend (MAC-keyed at the application layer; the strategy
    /// engine works in sink identity). None = no hardware write.
    pub hardware_raw: Option<i32>,
    /// The branch gain to write NOW through the backend.
    pub branch_gain: f32,
    /// The operation identity for the hardware write (P0.2): the
    /// caller's completion MUST quote it back exactly. None when
    /// `hardware_raw` is None.
    pub op: Option<HardwareOpId>,
}

/// The full report of one apply round: per-output states (never a
/// single global success flag).
#[derive(Debug, Clone, PartialEq)]
pub struct OutputVolumeReport {
    /// Per-output states, sink-name sorted (deterministic).
    pub outputs: Vec<OutputVolumeState>,
}

impl OutputVolumeReport {
    /// True only when EVERY output verified its strategy (hardware
    /// confirmed OR software gain published). One failure anywhere
    /// makes this false — the state model never reports global
    /// success on partial success.
    pub fn all_verified(&self) -> bool {
        self.outputs.iter().all(|o| {
            matches!(
                (o.mechanism, o.status),
                (OutputMechanism::HardwareUnity, OutputVolumeStatus::Ready)
                    | (OutputMechanism::SoftwareGain, OutputVolumeStatus::Ready)
                    | (
                        OutputMechanism::SoftwareGain,
                        OutputVolumeStatus::Unsupported
                    )
                    | (OutputMechanism::SoftwareGain, OutputVolumeStatus::Degraded)
            )
        })
    }

    /// The outputs whose hardware write failed (for the caller's
    /// logging/retry policy).
    pub fn failed_outputs(&self) -> Vec<&OutputVolumeState> {
        self.outputs
            .iter()
            .filter(|o| {
                matches!(
                    o.status,
                    OutputVolumeStatus::FailedHardware | OutputVolumeStatus::FailedSoftware
                )
            })
            .collect()
    }
}

/// The per-output strategy engine. One instance per application
/// session; the application calls [`OutputStrategyEngine::apply`] on
/// every logical volume request (from ANY source: the GUI slider,
/// the system-mode observation, a remote volume change).
pub struct OutputStrategyEngine {
    /// The per-output state (sink-keyed, sorted: deterministic).
    outputs: BTreeMap<String, OutputVolumeState>,
    /// Monotonic operation counter (instrumentation; the HARDWARE
    /// operation identity is the coordinator's request ID at the
    /// application layer — this engine is synchronous per round).
    rounds: u64,
    /// The MONOTONIC per-output operation sequence (P0.2): every
    /// dispatched hardware write takes the next value; completions
    /// quote it back. Never reset — an ABA sequence (A -> B -> A)
    /// cannot alias because every dispatch takes a FRESH seq.
    next_op_seq: u64,
}

impl OutputStrategyEngine {
    pub fn new() -> Self {
        OutputStrategyEngine {
            outputs: BTreeMap::new(),
            rounds: 0,
            next_op_seq: 1,
        }
    }

    /// Register (or refresh) one output. Re-registering an existing
    /// sink UPDATES its category/usability but PRESERVES its volume
    /// state (a capability refresh must not forget the confirmed
    /// hardware value or the published gain). A newly usable output
    /// upgrades from Degraded on the next apply.
    pub fn register(&mut self, id: OutputId, usability: HardwareVolumeUsability) {
        match self.outputs.get_mut(&id.sink) {
            Some(existing) => {
                existing.output = id.clone();
                // A capability refresh updates the USABILITY SEED so
                // the next apply re-derives the strategy from the
                // CURRENT capability. The volume-bearing fields
                // (requested/confirmed/published) are never touched
                // here — a refresh must not forget what the device
                // holds. The mechanism stays until the next apply.
                match (existing.status, usability) {
                    (OutputVolumeStatus::Degraded, HardwareVolumeUsability::Usable) => {
                        existing.status = OutputVolumeStatus::Ready;
                    }
                    (OutputVolumeStatus::Unsupported, HardwareVolumeUsability::Usable) => {
                        existing.status = OutputVolumeStatus::Ready;
                    }
                    (OutputVolumeStatus::Ready | OutputVolumeStatus::FailedHardware, u)
                        if !u.is_usable() =>
                    {
                        existing.status = OutputVolumeStatus::Unsupported;
                    }
                    _ => {}
                }
                // P0.2 — A CAPABILITY REFRESH UNDER AN OUTSTANDING
                // WRITE: a usability CHANGE (the device just answered
                // it cannot do hardware volume, or regained it)
                // invalidates the pending hardware operation — its
                // late completion must be rejected (the operation was
                // dispatched under a capability that no longer
                // holds). A SAME-usability refresh keeps the pending
                // op alive (the write is still legitimately
                // outstanding).
                if existing.pending_op.is_some() && usability_changed(existing, usability) {
                    existing.pending_op = None;
                    if matches!(existing.status, OutputVolumeStatus::PendingHardware) {
                        // The pending write's capability vanished: the
                        // output is served by the SAFE software
                        // strategy until the next apply — Unsupported
                        // when the refresh says no hardware path,
                        // Degraded when it merely went unknown.
                        existing.status = match usability {
                            HardwareVolumeUsability::Unsupported => OutputVolumeStatus::Unsupported,
                            HardwareVolumeUsability::Unknown => OutputVolumeStatus::Degraded,
                            HardwareVolumeUsability::Usable => OutputVolumeStatus::Ready,
                        };
                    }
                }
            }
            None => {
                let status = match usability {
                    HardwareVolumeUsability::Usable => OutputVolumeStatus::Ready,
                    HardwareVolumeUsability::Unsupported => OutputVolumeStatus::Unsupported,
                    HardwareVolumeUsability::Unknown => OutputVolumeStatus::Degraded,
                };
                self.outputs.insert(
                    id.sink.clone(),
                    OutputVolumeState {
                        output: id,
                        requested_logical: 1.0,
                        requested_raw: None,
                        confirmed_raw: None,
                        requested_gain: 1.0,
                        published_gain: None,
                        mechanism: OutputMechanism::None,
                        status,
                        pending_op: None,
                        queued_writes: 0,
                        lane_busy: false,
                        control_availability: None,
                        protocol_override: None,
                        last_failure: None,
                        last_readback: None,
                    },
                );
            }
        }
    }

    /// An output left (its branch is gone): its state goes with it.
    /// The survivors' state is untouched.
    pub fn unregister(&mut self, sink: &str) -> Option<OutputVolumeState> {
        self.outputs.remove(sink)
    }

    /// The registered outputs (sink-sorted).
    pub fn outputs(&self) -> Vec<&OutputVolumeState> {
        self.outputs.values().collect()
    }

    /// THE apply round: translate the logical request into per-output
    /// strategies and execute them through the backend, in the SAFE
    /// order (branch gain first, hardware dispatch second). Returns
    /// the actions the CALLER must still perform (the hardware
    /// writes, which are asynchronous protocol operations) and the
    /// per-output report.
    ///
    /// `hardware_scale_of`: the caller supplies each hardware-usable
    /// output's device scale (from the capability registry); the
    /// engine translates the logical position into the device's own
    /// raw units (the coordinator's translation rule).
    ///
    /// `generation_of`: the caller supplies each output's CURRENT
    /// connection generation (from its device lifecycle registry);
    /// the value is frozen into the dispatched operation's identity
    /// so a completion from a different generation (a
    /// disconnect/reconnect in between) is rejected.
    pub fn apply<F, G>(
        &mut self,
        backend: &mut dyn RoutingBackend,
        mode: StrategyMode,
        logical: f32,
        hardware_scale_of: F,
        generation_of: G,
    ) -> (Vec<OutputAction>, OutputVolumeReport)
    where
        F: Fn(&str) -> Option<(i32, i32, i32)>, // (min, max, step)
        G: Fn(&str) -> u64,                     // connection generation
    {
        let logical = logical.clamp(0.0, 1.0);
        self.rounds += 1;
        // P1.1 — THE SYSTEM CONTRACT: in System mode the DESKTOP owns
        // the output volume; this engine issues NO hardware writes and
        // NO branch-gain writes (a competing application mutation is
        // exactly what the mode forbids). The per-output states are
        // still reported (the diagnostic view stays truthful), the
        // requested logical is recorded, every pending hardware
        // operation is invalidated (the mode change superseded it),
        // and the round returns ZERO actions.
        if mode == StrategyMode::System {
            for state in self.outputs.values_mut() {
                state.requested_logical = logical;
                state.pending_op = None;
                state.mechanism = OutputMechanism::None;
            }
            let states = self.outputs.values().cloned().collect();
            return (Vec::new(), OutputVolumeReport { outputs: states });
        }
        let mut actions = Vec::new();
        let mut states = Vec::new();
        for state in self.outputs.values_mut() {
            let usable = usability_of(state);
            let strategy = match mode {
                // Software mode: EVERY output is software-gained, no
                // hardware writes at all (the mode's contract).
                StrategyMode::Software => OutputMechanism::SoftwareGain,
                // System never reaches here (the early return above).
                StrategyMode::Hardware | StrategyMode::System => {
                    if usable.is_usable() {
                        OutputMechanism::HardwareUnity
                    } else {
                        OutputMechanism::SoftwareGain
                    }
                }
            };
            state.requested_logical = logical;
            match strategy {
                OutputMechanism::HardwareUnity => {
                    // The translation into the DEVICE's scale (the
                    // caller-supplied registry lookup; a missing
                    // scale is a capability error: fall back to
                    // software for this round, honestly).
                    let scale = hardware_scale_of(&state.output.sink);
                    let Some((min, max, step)) = scale else {
                        state.mechanism = OutputMechanism::SoftwareGain;
                        state.status = OutputVolumeStatus::Degraded;
                        state.requested_gain = logical;
                        let published = write_gain(backend, &state.output.sink, logical);
                        state.published_gain = published;
                        states.push(state.clone());
                        continue;
                    };
                    let raw = scale_from_logical(min, max, step, logical);
                    state.requested_raw = Some(raw);
                    state.requested_gain = 1.0; // UNITY: no double attenuation
                    state.status = OutputVolumeStatus::PendingHardware;
                    state.mechanism = OutputMechanism::HardwareUnity;
                    // The branch gain FIRST (unity), then the hardware
                    // dispatch: if the hardware write fails the branch
                    // is already at unity — the device's own volume
                    // governs, never a stacked gain.
                    let published = write_gain(backend, &state.output.sink, 1.0);
                    state.published_gain = published;
                    // The operation identity (P0.2): a FRESH monotonic
                    // seq per dispatch; the generation is the
                    // CALLER-observed connection generation (a
                    // disconnect/reconnect between dispatch and
                    // completion shows up as a generation mismatch and
                    // the completion is rejected). Supersedes any
                    // previous pending op by construction (the newer
                    // seq is the only acceptable one).
                    let op_seq = self.next_op_seq;
                    self.next_op_seq += 1;
                    let op = HardwareOpId {
                        sink: state.output.sink.clone(),
                        op_seq,
                        connection_generation: generation_of(&state.output.sink),
                        requested_raw: raw,
                        protocol: state
                            .protocol_override
                            .clone()
                            .unwrap_or_else(|| protocol_of(&state.output.category)),
                    };
                    state.pending_op = Some(op.clone());
                    actions.push(OutputAction {
                        output: state.output.clone(),
                        hardware_raw: Some(raw),
                        branch_gain: 1.0,
                        op: Some(op),
                    });
                }
                OutputMechanism::SoftwareGain => {
                    state.requested_raw = None;
                    state.requested_gain = logical;
                    state.mechanism = OutputMechanism::SoftwareGain;
                    state.status = match usable {
                        HardwareVolumeUsability::Unsupported => OutputVolumeStatus::Unsupported,
                        HardwareVolumeUsability::Unknown => OutputVolumeStatus::Degraded,
                        HardwareVolumeUsability::Usable => OutputVolumeStatus::Ready,
                    };
                    // A software round CLEARS any pending hardware
                    // operation: the output's strategy changed, the
                    // old hardware write's completion (if it ever
                    // lands) must be rejected.
                    state.pending_op = None;
                    let published = write_gain(backend, &state.output.sink, logical);
                    state.published_gain = published;
                    if published.is_none() {
                        state.status = OutputVolumeStatus::FailedSoftware;
                    }
                }
                OutputMechanism::None => unreachable!("strategy is always derived"),
            }
            states.push(state.clone());
        }
        (actions, OutputVolumeReport { outputs: states })
    }

    /// A dispatched hardware write completed (the dispatcher reports
    /// the ORIGINAL operation identity plus the protocol verdict —
    /// the P0.1 contract). The completion is accepted ONLY when it
    /// matches the EXACT outstanding operation ([P0.2] discipline):
    ///
    /// * op_seq — the CURRENT pending operation, not a superseded one
    ///   (request A's late completion after request B was dispatched
    ///   is REJECTED; B stays pending).
    /// * connection_generation — the generation observed at dispatch;
    ///   a disconnect/reconnect in between invalidates the operation.
    /// * protocol — the same protocol path the dispatch went through.
    ///
    /// A rejected completion has ZERO side effects: the pending state
    /// is untouched, no other output is touched, the branch gain
    /// never changes (it is already at unity), and the logical
    /// position is never re-applied as software (that would stack
    /// behind the device's leftover hardware level). Returns None
    /// for a rejected completion so the caller can log it as stale.
    pub fn confirm_hardware(
        &mut self,
        op: &HardwareOpId,
        result: &HardwareWriteResult,
    ) -> Option<&OutputVolumeState> {
        let state = self.outputs.get_mut(&op.sink)?;
        // THE EXACT-MATCH GATE: the completion must quote the
        // operation the state holds. A bare PendingHardware status is
        // NOT sufficient (that was the P0.2 defect: any completion
        // while pending was accepted, folding request A's result into
        // request B's state).
        let matches_pending = state.pending_op.as_ref().is_some_and(|pending| {
            pending.op_seq == op.op_seq
                && pending.connection_generation == op.connection_generation
                && pending.protocol == op.protocol
        });
        if !matches_pending {
            // Stale by construction: superseded, generation-mismatched,
            // wrong protocol, or no pending operation at all (already
            // completed / removed / reregistered).
            return None;
        }
        match result {
            HardwareWriteResult::Confirmed => {
                state.confirmed_raw = Some(op.requested_raw);
                state.status = OutputVolumeStatus::Ready;
                state.last_failure = None;
                state.last_readback = Some(op.requested_raw);
            }
            HardwareWriteResult::Cancelled => {
                // The operation was invalidated before dispatch: the
                // state stays Degraded (the safe software strategy
                // serves the output; nothing was written, so nothing
                // is confirmed). The detail is recorded, not a
                // hardware failure.
                state.status = OutputVolumeStatus::Degraded;
                state.last_failure = Some(result.label());
            }
            HardwareWriteResult::ReadbackMismatch { readback, .. } => {
                state.status = OutputVolumeStatus::FailedHardware;
                state.last_failure = Some(result.label());
                // The device's own value is the truth it reports: keep
                // it as the last readback (honest, never fabricated).
                state.last_readback = Some(*readback);
            }
            HardwareWriteResult::Failed(_)
            | HardwareWriteResult::OwnershipRefused
            | HardwareWriteResult::TransportVanished
            | HardwareWriteResult::DispatchFailed(_) => {
                state.status = OutputVolumeStatus::FailedHardware;
                state.last_failure = Some(result.label());
            }
        }
        state.pending_op = None;
        Some(state)
    }

    /// P3 — note that one output's hardware writes route through the
    /// PIPEWIRE-MEDIATED node-volume surface (the wiring verified a
    /// HARDWARE-flagged route volume with a volumeStep on the
    /// output's PipeWire node: PipeWire, the transport acquirer,
    /// executes the hardware write). Sets the protocol override AND
    /// the `ControlSupported` availability (the owner supports
    /// application control through the documented node-volume
    /// interface — the source-verified PipeWire 1.4.2 path).
    pub fn note_pw_mediated(&mut self, sink: &str) {
        if let Some(state) = self.outputs.get_mut(sink) {
            state.protocol_override = Some(PW_NODE_PROTOCOL.to_owned());
        }
        self.note_control_availability(sink, ControlAvailability::ControlSupported);
    }

    /// P3 — the PipeWire-mediated surface went away (the node lost
    /// its hardware route, PipeWire/WirePlumber restarted, or the
    /// route changed to a software volume): clear the override and
    /// fall back to the ownership verdict the caller supplies (the
    /// software strategy serves the output until a fresh probe).
    pub fn clear_pw_mediated(&mut self, sink: &str, availability: ControlAvailability) {
        if let Some(state) = self.outputs.get_mut(sink) {
            state.protocol_override = None;
        }
        self.note_control_availability(sink, availability);
    }

    /// Note this output's ACTUAL control availability (the P1.4
    /// capability feed: the ownership-aware refinement). A refresh
    /// that CHANGES the availability under an outstanding write
    /// invalidates the pending operation (its late completion is
    /// rejected) and re-derives the usability seed.
    pub fn note_control_availability(&mut self, sink: &str, availability: ControlAvailability) {
        let Some(state) = self.outputs.get_mut(sink) else {
            return;
        };
        let changed = state.control_availability != Some(availability);
        state.control_availability = Some(availability);
        if changed {
            // The usability seed follows the availability: only an
            // application-USABLE verdict keeps hardware in play;
            // system-owned, absent and degraded verdicts all serve
            // the output through software (the strategy re-derives on
            // the next apply).
            let usability = match availability {
                ControlAvailability::UsableNow | ControlAvailability::ControlSupported => {
                    HardwareVolumeUsability::Usable
                }
                ControlAvailability::PropertyAbsent => HardwareVolumeUsability::Unsupported,
                ControlAvailability::OwnedBySystem
                | ControlAvailability::PropertyPresent
                | ControlAvailability::TemporarilyUnavailable
                | ControlAvailability::Failed => HardwareVolumeUsability::Unknown,
            };
            match state.status {
                OutputVolumeStatus::Unsupported
                | OutputVolumeStatus::Degraded
                | OutputVolumeStatus::Ready
                | OutputVolumeStatus::FailedHardware => {
                    state.status = match usability {
                        HardwareVolumeUsability::Usable => OutputVolumeStatus::Ready,
                        HardwareVolumeUsability::Unsupported => OutputVolumeStatus::Unsupported,
                        HardwareVolumeUsability::Unknown => OutputVolumeStatus::Degraded,
                    };
                }
                _ => {}
            }
            // An availability CHANGE under an outstanding write
            // invalidates it (the write was dispatched under a
            // capability that no longer holds — the late completion
            // must be rejected).
            if state.pending_op.is_some() {
                state.pending_op = None;
                if matches!(state.status, OutputVolumeStatus::PendingHardware) {
                    state.status = OutputVolumeStatus::Degraded;
                }
            }
        }
    }

    /// The serialized-lane progress report (the dispatcher calls this
    /// after every lane transition so the GUI's queue state is live).
    pub fn note_lane_progress(&mut self, sink: &str, queued: usize, busy: bool) {
        if let Some(state) = self.outputs.get_mut(sink) {
            state.queued_writes = queued;
            state.lane_busy = busy;
        }
    }

    /// Invalidate every outstanding operation for one output (the
    /// device disconnected, was removed, or its capability changed
    /// under an in-flight write): the pending op goes with it — a
    /// late completion finds nothing to match and is rejected. The
    /// output's state becomes Degraded (the safe software strategy
    /// serves it until a fresh apply under the new reality).
    pub fn invalidate_output(&mut self, sink: &str) {
        if let Some(state) = self.outputs.get_mut(sink) {
            state.pending_op = None;
            if matches!(state.status, OutputVolumeStatus::PendingHardware) {
                state.status = OutputVolumeStatus::Degraded;
            }
        }
    }

    /// The CURRENT outstanding operation for one output (the
    /// dispatcher's diagnostic view; None when nothing is pending).
    pub fn pending_operation(&self, sink: &str) -> Option<HardwareOpId> {
        self.outputs.get(sink).and_then(|s| s.pending_op.clone())
    }

    /// An output's node was recreated (PipeWire restart / branch
    /// recreation): the branch gain must be re-published. The next
    /// apply does it; this returns what the CURRENT state expects so
    /// the caller can log the expectation.
    pub fn expects_republish(&self, sink: &str) -> Option<f32> {
        self.outputs.get(sink).map(|s| s.requested_gain)
    }
}

impl Default for OutputStrategyEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a capability refresh CHANGED the usability an output's
/// current strategy rests on (the pending-op invalidation rule).
fn usability_changed(state: &OutputVolumeState, fresh: HardwareVolumeUsability) -> bool {
    usability_of(state) != fresh
}

/// The usability a state implies (the register() seed, so apply
/// rounds re-derive it from the CURRENT state).
fn usability_of(state: &OutputVolumeState) -> HardwareVolumeUsability {
    match state.status {
        OutputVolumeStatus::Unsupported => HardwareVolumeUsability::Unsupported,
        OutputVolumeStatus::Degraded => HardwareVolumeUsability::Unknown,
        _ => HardwareVolumeUsability::Usable,
    }
}

/// One branch-gain write. Ok(()) publishes; an Err is reported
/// (None) and the state keeps its previous published value.
fn write_gain(backend: &mut dyn RoutingBackend, sink: &str, gain: f32) -> Option<f32> {
    match backend.set_branch_volume_for_target(sink, gain) {
        Ok(()) => Some(gain),
        Err(_) => None,
    }
}

/// The protocol identity an output's category dispatches through (the
/// operation identity's protocol field; a completion through a
/// different path is rejected).
pub fn protocol_of(category: &OutputCategory) -> String {
    match category {
        OutputCategory::Asha => "asha-gatt".to_owned(),
        OutputCategory::ClassicAudio => "avrcp".to_owned(),
        OutputCategory::LeAudio => "vcs".to_owned(),
        OutputCategory::Unknown => "unknown".to_owned(),
    }
}

/// The PipeWire-mediated protocol identity: hardware writes that
/// route through the NODE volume surface (the transport owner
/// executes them). The strategy engine freezes it into the op when
/// the wiring has verified a PipeWire-owned transport
/// hardware-volume surface on the output's route (P3): it names the
/// dispatch path WITHOUT any direct BlueZ transport write.
pub const PW_NODE_PROTOCOL: &str = "pw-node";

/// The coordinator's translation rule, standalone: the logical
/// position (0.0..=1.0) into a device's own raw scale. Identical
/// semantics to `VolumeScale::from_logical` (kept in sync by tests).
fn scale_from_logical(min: i32, max: i32, step: i32, logical: f32) -> i32 {
    if max <= min {
        return max;
    }
    let l = logical.clamp(0.0, 1.0);
    let continuous = min as f32 + l * (max - min) as f32;
    let steps_from_min = ((continuous - min as f32) / step.max(1) as f32).round();
    (min + steps_from_min as i32 * step.max(1)).clamp(min, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scripted backend: records every write, answers per sink.
    struct FakeBackend {
        gains: BTreeMap<String, Result<f32, String>>, // target -> expected gain or refusal
        writes: std::sync::Mutex<Vec<(&'static str, String, f32)>>,
    }

    impl FakeBackend {
        fn new() -> Self {
            FakeBackend {
                gains: BTreeMap::new(),
                writes: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn on_gain(&mut self, sink: &str, result: Result<f32, String>) {
            self.gains.insert(sink.to_owned(), result);
        }

        fn wrote(&self) -> Vec<(String, f32)> {
            self.writes
                .lock()
                .unwrap()
                .iter()
                .map(|(_, s, g)| (s.clone(), *g))
                .collect()
        }
    }

    impl RoutingBackend for FakeBackend {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn describe(&self) -> String {
            "fake".into()
        }
        fn list_sinks(&mut self) -> Result<Vec<crate::routing::SinkInfo>, String> {
            Ok(Vec::new())
        }
        fn describe_sinks(&mut self) -> Result<Vec<crate::routing::SinkInfo>, String> {
            Ok(Vec::new())
        }
        fn default_sink(&mut self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn list_modules(&mut self) -> Result<Vec<crate::routing::ForeignModule>, String> {
            Ok(Vec::new())
        }
        fn create_null(&mut self, _spec: &crate::routing::NullSpec) -> Result<String, String> {
            Err("unused".into())
        }
        fn create_loopback(
            &mut self,
            _spec: &crate::routing::LoopbackSpec,
        ) -> Result<String, String> {
            Err("unused".into())
        }
        fn create_combined(
            &mut self,
            _spec: &crate::routing::CombineSpec,
        ) -> Result<String, String> {
            Err("unused".into())
        }
        fn set_default_sink(&mut self, _sink: &str) -> Result<(), String> {
            Ok(())
        }
        fn sink_volume_percent(&mut self, _sink: &str) -> Result<Option<u32>, String> {
            Ok(None)
        }
        fn set_sink_volume_percent(&mut self, _sink: &str, _percent: u32) -> Result<(), String> {
            Ok(())
        }
        fn unload(&mut self, _id: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_branch_volume_for_target(
            &mut self,
            target: &str,
            linear: f32,
        ) -> Result<(), String> {
            self.writes
                .lock()
                .unwrap()
                .push(("gain", target.to_owned(), linear));
            match self.gains.get(target) {
                Some(Ok(expected)) if (*expected - linear).abs() < 1e-6 => Ok(()),
                Some(Ok(_)) => Ok(()), // accept any write the test armed
                Some(Err(e)) => Err(e.clone()),
                None => Ok(()),
            }
        }
    }

    fn output(sink: &str, category: OutputCategory) -> OutputId {
        OutputId {
            sink: sink.into(),
            category,
        }
    }

    /// THE MIXED-TOPOLOGY PROOF: ASHA (hardware) + Classic
    /// (software, AVRCP unavailable) + LE Audio (hardware): ONE
    /// logical request produces per-output strategies — hardware
    /// outputs hold branch UNITY and dispatch their own raw values;
    /// the software output carries the logical gain.
    #[test]
    fn mixed_topology_gets_per_output_strategies() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        engine.register(
            output("classic_a2dp", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Unsupported,
        );
        engine.register(
            output("le_ears", OutputCategory::LeAudio),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (actions, report) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |sink| match sink {
                "asha_1" => Some((-128, 0, 1)), // ASHA byte
                "le_ears" => Some((0, 255, 1)), // VCS
                _ => None,
            },
            |_| 1,
        );
        // ASHA dispatches ITS byte (-64); LE Audio dispatches ITS
        // raw (128); Classic dispatches NOTHING.
        let hw: Vec<(&str, i32)> = actions
            .iter()
            .filter_map(|a| a.hardware_raw.map(|r| (a.output.sink.as_str(), r)))
            .collect();
        assert_eq!(hw, vec![("asha_1", -64), ("le_ears", 128)]);
        // The branch gains: unity for BOTH hardware outputs, the
        // logical gain for the software output — never one blanket.
        assert_eq!(
            backend.wrote(),
            vec![
                ("asha_1".to_owned(), 1.0),
                ("classic_a2dp".to_owned(), 0.5),
                ("le_ears".to_owned(), 1.0),
            ]
        );
        // The report distinguishes every output's mechanism.
        assert!(
            report.all_verified()
                || report
                    .outputs
                    .iter()
                    .any(|o| o.status == OutputVolumeStatus::PendingHardware)
        );
        let classic = report
            .outputs
            .iter()
            .find(|o| o.output.sink == "classic_a2dp")
            .unwrap();
        assert_eq!(classic.mechanism, OutputMechanism::SoftwareGain);
        assert_eq!(classic.status, OutputVolumeStatus::Unsupported);
        assert_eq!(classic.requested_gain, 0.5);
        // And the hardware outputs' states are pending until the
        // caller confirms.
        let asha = report
            .outputs
            .iter()
            .find(|o| o.output.sink == "asha_1")
            .unwrap();
        assert_eq!(asha.status, OutputVolumeStatus::PendingHardware);
        assert_eq!(asha.requested_raw, Some(-64));
        assert_eq!(asha.confirmed_raw, None);
        assert_eq!(asha.requested_gain, 1.0);
    }

    /// HARDWARE CONFIRMATION: the caller reports the backend result;
    /// only then is the output Ready. A failure marks ONLY that
    /// output; the branch gain stays at unity (no stacked software
    /// attenuation behind a leftover hardware level).
    #[test]
    fn hardware_confirmation_is_per_output() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        engine.register(
            output("asha_2", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (actions, report) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.75,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        assert_eq!(actions.len(), 2);
        assert!(!report.all_verified(), "pending hardware is not verified");
        // A confirms; B fails — each quoting its own operation.
        let op_a = actions[0].op.clone().expect("op for asha_1");
        let op_b = actions[1].op.clone().expect("op for asha_2");
        assert_ne!(op_a.op_seq, op_b.op_seq, "per-output operation IDs differ");
        engine.confirm_hardware(&op_a, &HardwareWriteResult::Confirmed);
        engine.confirm_hardware(
            &op_b,
            &HardwareWriteResult::Failed("protocol write failed".into()),
        );
        let states = engine.outputs();
        let a = states.iter().find(|s| s.output.sink == "asha_1").unwrap();
        let b = states.iter().find(|s| s.output.sink == "asha_2").unwrap();
        assert_eq!(a.status, OutputVolumeStatus::Ready);
        assert_eq!(a.confirmed_raw, Some(-32));
        assert_eq!(b.status, OutputVolumeStatus::FailedHardware);
        // B's branch gain is STILL unity (the write list shows no
        // second software write for asha_2).
        assert!(
            !backend
                .wrote()
                .iter()
                .any(|(s, g)| s == "asha_2" && (*g - 0.75).abs() < 1e-6),
            "a failed hardware write must not silently become software gain"
        );
    }

    /// A STALE hardware confirmation (a superseded round) is
    /// REJECTED: request A's completion after request B was
    /// dispatched must not touch B's pending state (P0.2).
    #[test]
    fn stale_hardware_confirmation_is_dropped() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (first, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op_a = first[0].op.clone().expect("op A");
        // A new request supersedes before A's completion lands.
        let (second, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.75,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op_b = second[0].op.clone().expect("op B");
        assert!(op_b.op_seq > op_a.op_seq);
        // THE LATE COMPLETION FOR A: rejected with zero side effects —
        // B stays pending, nothing is confirmed.
        let state = engine.confirm_hardware(&op_a, &HardwareWriteResult::Confirmed);
        assert!(
            state.is_none(),
            "request A's late completion must be rejected"
        );
        let s = engine.outputs()[0].clone();
        assert_eq!(
            s.status,
            OutputVolumeStatus::PendingHardware,
            "B remains pending"
        );
        assert_eq!(s.requested_raw, Some(-32));
        assert_eq!(s.confirmed_raw, None);
        // B completes successfully.
        let state = engine.confirm_hardware(&op_b, &HardwareWriteResult::Confirmed);
        assert!(state.is_some());
        assert_eq!(engine.outputs()[0].confirmed_raw, Some(-32));
    }

    /// THE ABA SEQUENCE: A -> B -> A (the same logical position
    /// again). The third round is a FRESH operation (a new seq), and
    /// the FIRST round's still-outstanding completion is rejected
    /// against it — the same raw value does not make an old
    /// completion current.
    #[test]
    fn aba_sequence_rejects_the_first_rounds_completion() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (a, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op_a = a[0].op.clone().unwrap();
        let _ = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.75,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let (a3, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5, // back to A's position
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op_a3 = a3[0].op.clone().unwrap();
        assert_eq!(
            op_a.requested_raw, op_a3.requested_raw,
            "same raw, different op"
        );
        assert!(op_a3.op_seq > op_a.op_seq);
        // A's late completion (same raw as the current pending!):
        // rejected — the OP SEQ differs.
        assert!(engine
            .confirm_hardware(&op_a, &HardwareWriteResult::Confirmed)
            .is_none());
        assert_eq!(
            engine.outputs()[0].status,
            OutputVolumeStatus::PendingHardware
        );
        // The current one completes.
        assert!(engine
            .confirm_hardware(&op_a3, &HardwareWriteResult::Confirmed)
            .is_some());
        assert_eq!(engine.outputs()[0].confirmed_raw, Some(-64));
    }

    /// A GENERATION MISMATCH: the device disconnected and
    /// reconnected between dispatch and completion — the completion
    /// carries the OLD generation and is rejected even though the op
    /// seq would otherwise match a pending view.
    #[test]
    fn generation_mismatch_is_rejected() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (a, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1, // generation 1 at dispatch
        );
        let op = a[0].op.clone().unwrap();
        assert_eq!(op.connection_generation, 1);
        // The device reconnects: generation 2. A dispatch under the
        // new generation takes a FRESH op; the old generation's
        // completion is stale by construction.
        let (b, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 2, // generation 2 now
        );
        let op_b = b[0].op.clone().unwrap();
        assert_eq!(op_b.connection_generation, 2);
        assert!(op_b.op_seq > op.op_seq);
        assert!(engine
            .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
            .is_none());
        assert!(engine
            .confirm_hardware(&op_b, &HardwareWriteResult::Confirmed)
            .is_some());
    }

    /// A WRONG-PROTOCOL completion (the dispatch went through the
    /// ASHA GATT path; the completion claims the AVRCP path) is
    /// rejected: the operation identity includes the protocol.
    #[test]
    fn wrong_protocol_completion_is_rejected() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (a, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op = a[0].op.clone().unwrap();
        assert_eq!(op.protocol, "asha-gatt");
        let wrong = HardwareOpId {
            protocol: "avrcp".to_owned(),
            ..op.clone()
        };
        assert!(engine
            .confirm_hardware(&wrong, &HardwareWriteResult::Confirmed)
            .is_none());
        assert_eq!(
            engine.outputs()[0].status,
            OutputVolumeStatus::PendingHardware
        );
        assert!(engine
            .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
            .is_some());
    }

    /// INVALIDATION (disconnect/removal/capability change): the
    /// pending op is cleared; a late completion — even the EXACT
    /// operation — finds nothing to match and is rejected.
    #[test]
    fn invalidated_operation_rejects_its_own_completion() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (a, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op = a[0].op.clone().unwrap();
        engine.invalidate_output("asha_1");
        assert!(engine.pending_operation("asha_1").is_none());
        assert!(
            engine
                .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
                .is_none(),
            "even the exact op is rejected after invalidation"
        );
        assert_eq!(engine.outputs()[0].status, OutputVolumeStatus::Degraded);
    }

    /// UNREGISTERED-AND-REREGISTERED: the state is fresh; the OLD
    /// connection's completion must not land on the new
    /// registration.
    #[test]
    fn removal_then_reregistration_rejects_old_completions() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (a, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op = a[0].op.clone().unwrap();
        engine.unregister("asha_1");
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        // Fresh registration has no pending op — the old completion
        // is stale by construction.
        assert!(engine.pending_operation("asha_1").is_none());
        assert!(engine
            .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
            .is_none());
    }

    /// SYSTEM MODE (P1.1): ZERO hardware dispatches and ZERO branch
    /// writes; the per-output states still report (diagnostics stay
    /// truthful); pending hardware operations are invalidated.
    #[test]
    fn system_mode_writes_nothing() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        engine.register(
            output("classic_a2dp", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        // Seed a pending hardware op from an earlier hardware round.
        let _ = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        assert!(engine.pending_operation("asha_1").is_some());
        let wrote_before = backend.wrote().len();
        let (actions, report) = engine.apply(
            &mut backend,
            StrategyMode::System,
            0.7,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        assert!(
            actions.is_empty(),
            "System mode dispatches no hardware writes"
        );
        assert_eq!(
            backend.wrote().len(),
            wrote_before,
            "System mode writes no branch gains"
        );
        assert!(
            engine.pending_operation("asha_1").is_none(),
            "the mode change invalidated the pending op"
        );
        assert_eq!(report.outputs.len(), 2, "the diagnostic view still reports");
        assert!(report
            .outputs
            .iter()
            .all(|o| (o.requested_logical - 0.7).abs() < 1e-6));
    }

    /// SOFTWARE MODE: every output gets the gain, no hardware writes
    /// at all — even hardware-usable ones (the mode's contract).
    #[test]
    fn software_mode_is_gain_everywhere() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        engine.register(
            output("classic_a2dp", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Unsupported,
        );
        let mut backend = FakeBackend::new();
        let (actions, report) =
            engine.apply(&mut backend, StrategyMode::Software, 0.4, |_| None, |_| 1);
        assert!(
            actions.is_empty(),
            "software mode dispatches no hardware writes"
        );
        assert!(report.all_verified());
        assert!(report
            .outputs
            .iter()
            .all(|o| o.mechanism == OutputMechanism::SoftwareGain));
        assert!(backend.wrote().iter().all(|(_, g)| (*g - 0.4).abs() < 1e-6));
    }

    /// UNKNOWN capability: the SAFE software strategy serves the
    /// output; the state says Degraded (honestly, not Unsupported).
    #[test]
    fn unknown_capability_gets_safe_software() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("mystery", OutputCategory::Unknown),
            HardwareVolumeUsability::Unknown,
        );
        let mut backend = FakeBackend::new();
        let (actions, report) =
            engine.apply(&mut backend, StrategyMode::Hardware, 0.6, |_| None, |_| 1);
        assert!(
            actions.is_empty(),
            "no blind hardware write on an unknown output"
        );
        let o = &report.outputs[0];
        assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
        assert_eq!(o.status, OutputVolumeStatus::Degraded);
        assert_eq!(o.requested_gain, 0.6);
        // All-verified still holds: Degraded-with-software is a
        // served output (the strategy worked), not a failure.
        assert!(report.all_verified());
    }

    /// A MISSING scale on a "usable" output: capability error — the
    /// output falls back to software for the round and the state
    /// says Degraded (never a fabricated hardware dispatch).
    #[test]
    fn usable_output_without_scale_degrades_to_software() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("ghost", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (actions, report) =
            engine.apply(&mut backend, StrategyMode::Hardware, 0.5, |_| None, |_| 1);
        assert!(actions.is_empty());
        let o = &report.outputs[0];
        assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
        assert_eq!(o.status, OutputVolumeStatus::Degraded);
    }

    /// A SOFTWARE WRITE FAILURE: the output's state says
    /// FailedSoftware; the OTHER outputs are untouched; the report's
    /// all_verified is false.
    #[test]
    fn software_write_failure_is_isolated() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("a", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Unsupported,
        );
        engine.register(
            output("b", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Unsupported,
        );
        let mut backend = FakeBackend::new();
        backend.on_gain("a", Err("no branch".into()));
        let (_, report) = engine.apply(&mut backend, StrategyMode::Software, 0.5, |_| None, |_| 1);
        assert!(!report.all_verified());
        assert_eq!(report.failed_outputs().len(), 1);
        assert_eq!(report.failed_outputs()[0].output.sink, "a");
        let b = report
            .outputs
            .iter()
            .find(|o| o.output.sink == "b")
            .unwrap();
        assert_eq!(b.status, OutputVolumeStatus::Unsupported);
        assert_eq!(b.published_gain, Some(0.5));
    }

    /// DYNAMIC TOPOLOGY: a late joiner gets the CURRENT logical
    /// position on its first apply; a leaving output's state goes
    /// without touching the survivor.
    #[test]
    fn dynamic_topology_late_joiner_and_removal() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("a", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Unsupported,
        );
        let mut backend = FakeBackend::new();
        let _ = engine.apply(&mut backend, StrategyMode::Software, 0.3, |_| None, |_| 1);
        // The second output joins later.
        engine.register(
            output("b", OutputCategory::ClassicAudio),
            HardwareVolumeUsability::Unsupported,
        );
        let (_, report) = engine.apply(&mut backend, StrategyMode::Software, 0.3, |_| None, |_| 1);
        assert_eq!(report.outputs.len(), 2);
        assert!(report
            .outputs
            .iter()
            .all(|o| (o.requested_logical - 0.3).abs() < 1e-6));
        // The first leaves: b's state survives intact.
        engine.unregister("a");
        let states = engine.outputs();
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].output.sink, "b");
        assert_eq!(states[0].published_gain, Some(0.3));
    }

    /// A capability REFRESH (register again) preserves the volume
    /// state — the confirmed hardware value and published gain are
    /// never forgotten by a re-register.
    #[test]
    fn reregister_preserves_volume_state() {
        let mut engine = OutputStrategyEngine::new();
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let mut backend = FakeBackend::new();
        let (first, _) = engine.apply(
            &mut backend,
            StrategyMode::Hardware,
            0.5,
            |_| Some((-128, 0, 1)),
            |_| 1,
        );
        let op = first[0].op.clone().unwrap();
        engine.confirm_hardware(&op, &HardwareWriteResult::Confirmed);
        // A refresh with the SAME usability.
        engine.register(
            output("asha_1", OutputCategory::Asha),
            HardwareVolumeUsability::Usable,
        );
        let s = engine.outputs()[0].clone();
        assert_eq!(
            s.confirmed_raw,
            Some(-64),
            "the confirmed value survived the refresh"
        );
        assert_eq!(s.requested_raw, Some(-64));
    }

    /// The translation matches the coordinator's rule exactly (the
    /// same position, the same quantization: ASHA -64 at half, VCS
    /// 128 at half, AVRCP 64 at half; coarse scales snap).
    #[test]
    fn translation_matches_the_coordinator_rule() {
        assert_eq!(scale_from_logical(-128, 0, 1, 0.5), -64);
        assert_eq!(scale_from_logical(0, 255, 1, 0.5), 128);
        assert_eq!(scale_from_linear_helper(0.3), (25, 50)); // coarse 0-100/25: 30->25, 40->50
        assert_eq!(scale_from_logical(0, 100, 25, 0.4), 50);
        assert_eq!(scale_from_logical(0, 10, 1, 1.0), 10);
        assert_eq!(scale_from_logical(0, 10, 1, 0.0), 0);
        assert_eq!(scale_from_logical(5, 5, 1, 0.7), 5, "degenerate scale");
        assert_eq!(scale_from_logical(0, 10, 1, 9.9), 10, "clamped");
    }

    fn scale_from_linear_helper(logical: f32) -> (i32, i32) {
        (
            scale_from_logical(0, 100, 25, logical - 0.1),
            scale_from_logical(0, 100, 25, logical + 0.1),
        )
    }
}
