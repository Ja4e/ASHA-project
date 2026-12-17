// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the routing-backend boundary — the native replacement
//! Surface for the `pactl` subprocess operations.
//!
//! The combiner's POLICY (state machine, bookkeeping, ordering) stays
//! In [`crate::combiner`]; every server operation it needs is one
//! Method of [`RoutingBackend`]:
//!
//! * [`PactlBackend`] — the LEGACY backend: the same `pactl` argv, byte
//!   for byte, the existing [`PactlRunner`] implementations execute
//!   today (the production [`crate::combiner::SubprocessRunner`], the
//!   scripted runner in tests). It remains available forever behind
//!   `AUDIO.BACKEND = legacy`.
//! * `crate::pw::NativeBackend` (feature `pipewire`) — the native
//!   pipeWire backend: one in-process `pipewire` context with a
//!   registry listener (the replacement for the long-lived `pactl
//!   subscribe` process) and a native virtual-sink/route topology (the
//!   replacement for module-null-sink / module-loopback /
//!   module-combine-sink). It cannot be compiled in this sandbox (no
//!   libpipewire headers); see the report.
//!
//! Selection and fallback policy ([`BackendMode`], [`FallbackPolicy`],
//! [`select_backend`]): resolved ONCE per session. `native-preferred`
//! Falls back to the legacy backend exactly once at selection time
//! (never per operation — an ambiguous operation result is surfaced as
//! The operation's error, never as a silent backend switch); `fail`
//! (and `native-only`) refuse instead of falling back.
//!
//! No G.722, no [`crate::g722`] dependency: this layer routes PCM
//! Audio; codec selection is the ASHA sink application's concern and
//! Stays independent of output routing.

use std::sync::{Arc, Mutex};

use crate::combiner::{
    description_property, extract_volume_percent, parse_module_id, PactlProtocol, PactlRunner,
};
use crate::pulse_subscribe::PulseEventSource;

mod pactl;
mod selection;
#[cfg(test)]
mod tests;

pub use pactl::{MuteVerifyError, PactlBackend};

pub use selection::{
    cubic_percent_to_linear, linear_to_cubic_percent, linear_to_percent, percent_to_linear,
    select_backend, BackendMode, FallbackPolicy, RoutingMode, SelectionNote,
};

/// One sink as the routing layer sees it (the identity resolution
/// Surface,).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkInfo {
    /// The sink's NAME — the pactl-level identity (`pactl list short
    /// Sinks` column 2; PipeWire `node.name`).
    pub name: String,
    /// The human description (`pactl list sinks` `Description:`;
    /// PipeWire `node.description`) when the backend can enumerate it.
    pub description: Option<String>,
}

/// One foreign (not owned by us) topology module — the zombie
/// Reconciliation surface. `argument` is the module's argument text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignModule {
    pub id: String,
    pub name: String,
    pub argument: String,
}

/// The null-sink creation request (one per routing side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NullSpec {
    pub name: String,
    pub description: String,
}

/// The loopback creation request (one per routing side): route
/// `source` (a null sink's monitor) into `sink` (the target device).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackSpec {
    /// Full source name INCLUDING the `.monitor` suffix (legacy
    /// Spelling; native backends interpret it as the virtual side).
    pub source: String,
    /// Target sink name.
    pub sink: String,
    pub latency_msec: i64,
    /// The raw `AUDIO.LOOPBACK_VOLUME` value; `None` omits the
    /// Argument (the documented default).
    pub volume: Option<String>,
    /// The channel-map restriction (`front-left,front-left` /
    /// `front-right,front-right`) for one-channel routing; `None` =
    /// Both channels.
    pub channel_map: Option<String>,
}

/// The combined-sink creation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombineSpec {
    pub name: String,
    pub slaves: Vec<String>,
    pub description: String,
}

/// The routing-backend boundary: every server operation the combiner
/// Policy needs, behind ONE trait so the state machine is shared by
/// The legacy and native implementations (no duplicated topology
/// Logic). Implementations must be `Send` (dual-device operations run
/// Per-side threads,).
pub trait RoutingBackend: Send {
    /// Stable backend id ("legacy-pactl" / "native-pipewire") for logs.
    fn id(&self) -> &'static str;
    /// One-line human description for the startup wiring log.
    fn describe(&self) -> String;
    /// Enumerate visible sinks (name identity). Legacy: `pactl list
    /// Short sinks`. Native: the PipeWire registry snapshot of
    /// `Audio/Sink` nodes.
    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String>;
    /// P1.3 — resolve one BlueZ device MAC to its VERIFIED PipeWire
    /// playback sink node names (the graph's authoritative device
    /// identity: `device.api = bluez5` + `api.bluez5.address` + the
    /// node's `device.id` edge). `Ok(None)` = no such node; more
    /// than one name = AMBIGUOUS (the caller fails the capability
    /// explicitly). The LEGACY backend answers None (pactl exposes
    /// no identity graph — the correlation is native-only).
    fn resolve_bluez_sink(&mut self, _mac: &str) -> Result<Option<Vec<String>>, String> {
        Ok(None)
    }
    /// Enumerate sinks WITH descriptions (identity resolution for the
    /// `description` selector). Legacy: the full `pactl list sinks`
    /// Parse. Native: the registry snapshot.
    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String>;
    /// The server's current default sink name, when knowable.
    fn default_sink(&mut self) -> Result<Option<String>, String>;
    /// Foreign topology modules for the zombie reconciliation.
    fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String>;
    /// Whether this backend HAS module semantics to reconcile (native:
    /// False — the zombie pass becomes a no-op instead of an error).
    fn supports_module_reconcile(&self) -> bool {
        true
    }
    /// Create one null sink; returns the backend's route/module id.
    fn create_null(&mut self, spec: &NullSpec) -> Result<String, String>;
    /// Create one loopback route; returns the backend's route/module id.
    fn create_loopback(&mut self, spec: &LoopbackSpec) -> Result<String, String>;
    /// Create the combined sink over the slave null sinks; returns the
    /// Module/route id. Setting the default sink is a SEPARATE
    /// Operation ([`RoutingBackend::set_default_sink`]) so the policy
    /// Controls the ordering.
    fn create_combined(&mut self, spec: &CombineSpec) -> Result<String, String>;
    /// Make `sink` the server default.
    fn set_default_sink(&mut self, sink: &str) -> Result<(), String>;
    /// Read a sink's volume in percent (None = unknown/unparsed).
    fn sink_volume_percent(&mut self, sink: &str) -> Result<Option<u32>, String>;
    /// Set a sink's volume in percent.
    fn set_sink_volume_percent(&mut self, sink: &str, percent: u32) -> Result<(), String>;
    /// Tear down one route/module by id.
    fn unload(&mut self, id: &str) -> Result<(), String>;
    /// A cheaply-shared handle for backends that support it (the
    /// Native backend: the same PipeWire context and registry, safe
    /// For per-side instances). The legacy backend answers `None` —
    /// Its instances are constructed fresh by the application's
    /// Factory (a `SubprocessRunner` is stateless).
    fn shared_handle(&self) -> Option<Box<dyn RoutingBackend>> {
        None
    }
    /// A per-caller event source when this backend PROVIDES events
    /// (native: the registry listener — the `pactl subscribe`
    /// Replacement). Legacy: `None` (the application owns the
    /// Long-lived `pactl subscribe` subscriber).
    fn event_source(&self) -> Option<Box<dyn PulseEventSource>> {
        None
    }

    /// Hold EVERY branch gate at once (the strict dual-output
    /// barrier's global close). Returns the new gate generation.
    ///
    /// Backends without branch gates (the pactl backend) refuse: the
    /// barrier then degrades to the sink-side gate alone and the
    /// refusal is logged, never swallowed.
    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        Err("branch gates are not supported by this backend".into())
    }

    /// Release every branch gate. Opening is the CALLER's verified
    /// decision (both branches ready, current-generation, release
    /// requirements met); the gate is only the enforcement point, so
    /// this never checks readiness itself.
    fn routing_gate_release(&mut self) -> Result<u64, String> {
        Err("branch gates are not supported by this backend".into())
    }

    /// The whole routing-gate state: one report per created branch
    /// (existence, streaming, ACTUAL frame delivery, gate state) plus
    /// the gate generation.
    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        Err("branch gates are not supported by this backend".into())
    }

    /// The software volume fallback: one linear gain (0.0 = silence,
    /// 1.0 = unity) applied identically to every branch's data path.
    fn set_branch_volume(&mut self, _linear: f32) -> Result<(), String> {
        Err("branch volume is not supported by this backend".into())
    }

    /// The PER-OUTPUT software gain: one branch's linear gain, the
    /// branch named by its TARGET sink (the physical output). This is
    /// the per-output volume strategy's write: a hardware-served
    /// output holds UNITY here while a software-served output carries
    /// its own gain — never one blanket gain across mixed outputs.
    /// A missing target is an explicit error, never a silent no-op.
    fn set_branch_volume_for_target(&mut self, _target: &str, _linear: f32) -> Result<(), String> {
        Err("per-target branch volume is not supported by this backend".into())
    }

    /// Set ONE branch's channel-selection mode (the branch is named by
    /// its null-sink source, e.g. `asha_null`). The change is live:
    /// the capture path applies it at the next buffer — no restart, no
    /// ASHA interruption.
    fn set_branch_channel(&mut self, _source: &str, _mode: ChannelMode) -> Result<(), String> {
        Err("branch channel selection is not supported by this backend".into())
    }

    /// Observe one sink's effective volume state (linear + mute + the
    /// hardware flag) WITHOUT writing anything — the system-mode
    /// volume authority's read.
    fn observe_sink(&mut self, _name: &str) -> Result<Option<SinkObservation>, String> {
        Err("sink observation is not supported by this backend".into())
    }

    /// Set one sink's mute flag (volumes preserved). The mirroring
    /// path's mute propagation.
    fn set_sink_mute(&mut self, _name: &str, _muted: bool) -> Result<(), String> {
        Err("sink muting is not supported by this backend".into())
    }

    /// Set one sink's volume as the LINEAR amplitude (the mirroring
    /// path: the default sink's observed linear, unchanged — never a
    /// percentage round trip between incompatible scales).
    fn set_sink_volume_linear(&mut self, _name: &str, _linear: f32) -> Result<(), String> {
        Err("linear sink volume is not supported by this backend".into())
    }

    /// Probe the physical targets' volume capabilities. `hardware` is
    /// claimed ONLY from a device route carrying hardware-flagged
    /// `channelVolumes`; a successful parameter submission alone
    /// never qualifies (node gain may be adapter software).
    fn probe_output_volume(&mut self, _targets: &[String]) -> Result<VolumeProbeReport, String> {
        Err("volume probing is not supported by this backend".into())
    }
}

/// One output branch's state as the routing layer reports it — the
/// strict dual-output barrier's per-branch view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchReport {
    /// The route id (`create_loopback`'s return value).
    pub id: String,
    /// The side's null-sink name (the loopback source, `.monitor`
    /// stripped).
    pub source: String,
    /// The resolved target sink name.
    pub target: String,
    /// The branch's stream nodes exist in the server graph.
    pub present: bool,
    /// The playback stream is in the Streaming state.
    pub streaming: bool,
    /// Frames pulled from the side's monitor.
    pub frames_in: u64,
    /// Frames of REAL audio delivered toward the target (silence fed
    /// during starvation does not count: Streaming state alone is not
    /// frame delivery).
    pub frames_out: u64,
    /// Frames dropped while the branch gate was held.
    pub frames_gated: u64,
    /// Frames of silence the playback path starved in.
    pub frames_starved: u64,
    /// Frames dropped by ring overrun (the target fell behind).
    pub frames_dropped: u64,
    /// Whether the branch gate is held (forwarding suppressed).
    pub gated: bool,
    /// The branch gate's generation.
    pub generation: u64,
}

/// The whole routing-gate state — every branch at once plus the
/// generation of the last hold/release transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingGateSnapshot {
    /// The gate generation (bumped by every hold/release).
    pub generation: u64,
    /// One report per created branch, in creation order.
    pub branches: Vec<BranchReport>,
}

/// One physical target's verified volume capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetVolumeCaps {
    /// The target sink name that was probed.
    pub target: String,
    /// The node exists AND a Props write read back the written
    /// volumes (server-confirmed).
    pub node_verified: bool,
    /// A device route carried hardware-flagged `channelVolumes` (the
    /// hardware-mixer marker). False means unverified.
    pub hardware: bool,
}

/// The probe result the combined-output volume controller decides on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeProbeReport {
    /// One entry per probed target, in probe order.
    pub targets: Vec<TargetVolumeCaps>,
}

// The channel-selection mode lives in the core crate (the GUI and
// the configuration name it too); re-exported here for the backend
// call sites.
pub use asha_core::channel::ChannelMode;

/// One sink's OBSERVED volume state — the system-mode authority's read
/// model: the effective LINEAR volume (the same number PipeWire's
/// node Props carry; never a UI percentage), the mute flag, and
/// whether the surface that carried it is the device's hardware
/// route. Conversion to any display scale (the pulse cubic percent)
/// is the CONTROLLER's job, so no raw percentage ever crosses an
/// incompatible boundary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SinkObservation {
    /// The effective linear amplitude (first channel volume; 1.0 =
    /// unity).
    pub linear: f32,
    /// How many channel volumes the node reported.
    pub channels: usize,
    /// The Props `mute` flag.
    pub muted: bool,
    /// True when the volumes came from a hardware-flagged surface
    /// (the device route marker — see `TargetVolumeCaps`).
    pub hardware: bool,
}

// ----------------------------------------------------------- legacy backend

/// One LIVE branch the legacy backend created (a loopback route the
/// branch table tracks so the per-branch operations — the gate, the
/// software gain, the channel selection — can reach it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyBranch {
    /// The branch's null-sink name (the loopback source, the monitor
    /// suffix stripped).
    pub source: String,
    /// The resolved target sink name.
    pub target: String,
    /// The loopback's `latency_msec` (a recreation carries it).
    pub latency_msec: i64,
    /// The raw `AUDIO.LOOPBACK_VOLUME` argument, when one was given.
    pub volume: Option<String>,
    /// The channel-map restriction, when one was given.
    pub channel_map: Option<String>,
    /// The loopback's module id.
    pub loopback_id: String,
}

/// The shared branch table + gate generation: every `PactlBackend`
/// the session's factory constructs sees the SAME table (the combiner
/// creates loopbacks through one instance, the barrier gates through
/// another). The gate generation and the held flag live here so
/// hold/release pairs agree across instances.
/// The gate's COMMITTED state, as the table records it. The barrier
/// (combined_output.rs) treats a hold/release `Err` as "not achieved,
/// retry" and an `Ok` as "fully achieved" — this status is what makes
/// that contract honest when individual pactl operations fail: a
/// rollback that could not be VERIFIED lands in [`GateStatus::Degraded`]
/// (never silently claimed as Released or Held), where the next hold
/// or release attempt re-establishes a known state and moves it back
/// to a committed one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GateStatus {
    /// No hold: every branch's mute state was verified open (or the
    /// rollback to open was verified) at commit time.
    #[default]
    Released,
    /// Held: every branch's mute state was verified muted at commit
    /// time (including a verified rollback re-mute after a failed
    /// release).
    Held,
    /// NEITHER claim survived its own failure path: a release
    /// partially unmuted and the re-mute rollback could not be
    /// verified, or a hold failed and the unmute rollback could not
    /// be verified. The per-branch truth is UNKNOWN for at least one
    /// branch; the barrier logs it and the next gate operation
    /// (either direction) re-verifies every branch and restores a
    /// committed status.
    Degraded,
}

#[derive(Debug, Default)]
pub struct LegacyBranchTable {
    branches: Vec<LegacyBranch>,
    generation: u64,
    /// The gate's committed state (see [`GateStatus`]). The legacy
    /// `held()` view maps `Held` to true and everything else to
    /// false; [`RoutingBackend::routing_gate_state`] reports the
    /// OBSERVED per-branch mute state from the server.
    status: GateStatus,
    /// The TOPOLOGY TRANSACTION lock: create_loopback, hold and
    /// release are multi-step operations on this table (a load-module,
    /// per-branch mutes, then a commit) — the per-field `Mutex` on the
    /// table keeps each ACCESS consistent but not the INVARIANT
    /// ("a held gate has every branch muted"). A branch registered
    /// between a hold's branch snapshot and its commit was born into a
    /// held gate without a mute. The three mutators serialize on this
    /// lock for their whole duration, making each a transaction:
    /// a create either sees held=false (mutes nothing, correct) or
    /// runs entirely inside the hold's window (its born-held mute is
    /// part of the hold's commit). Poison-tolerant like the table.
    txn: std::sync::Arc<std::sync::Mutex<()>>,
}

impl LegacyBranchTable {
    /// The registered branches, in creation order.
    pub fn branches(&self) -> &[LegacyBranch] {
        &self.branches
    }

    /// The current gate generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the gate is held (the legacy view: `Held` only — a
    /// `Degraded` gate is NOT reported held, its branches may be
    /// open).
    pub fn held(&self) -> bool {
        self.status == GateStatus::Held
    }

    /// The committed gate status (see [`GateStatus`]).
    pub fn status(&self) -> GateStatus {
        self.status
    }
}
