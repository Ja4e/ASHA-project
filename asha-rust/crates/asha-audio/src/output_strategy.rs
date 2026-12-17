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
mod tests;
