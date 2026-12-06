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

/// The legacy `pactl` backend: wraps any [`PactlRunner`] and maps each
/// [`RoutingBackend`] operation onto the SAME argv the combiner issued
/// Before (wire-compatible — the scripted-runner tests keep
/// Asserting the exact command strings). Generic over the runner so
/// Tests can wrap `&mut ScriptedRunner` while production owns a
/// `SubprocessRunner` (or creates one per dual-side thread).
///
/// Every instance carries a [`LegacyBranchTable`]: `new` gives it a
/// PRIVATE one (single-instance usage), while
/// [`PactlBackend::with_branches`] shares one across the session's
/// factory so the combiner's loopbacks and the barrier's gates meet in
/// the same table. The per-branch operations touch the backend's OWN
/// objects only — the branch's null sink (the loopback source) —
/// never the loopback targets (the user's devices).
pub struct PactlBackend<R: PactlRunner> {
    runner: R,
    protocol: PactlProtocol,
    branches: Arc<Mutex<LegacyBranchTable>>,
    /// The channel maps a live channel-selection apply recreates the
    /// loopback with (`left` / `right`; `both` omits the argument) —
    /// the same `AUDIO.CHANNEL_MAP_*` strings the combiner seeds.
    channel_maps: (String, String),
}

/// The TYPED outcome of a verified legacy-pactl mute operation (and
/// of the observed-mute listing it reads back). The classification is
/// carried by the VARIANT — no consumer matches error display text
/// (the pre-typing shape pruned "vanished" branches by `contains`
/// over the error string, which a wording change or an unrelated
/// failure carrying the same words would silently reroute).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuteVerifyError {
    /// The listing itself FAILED (pactl missing, the audio server
    /// unreachable, a non-zero exit): the sink's presence is UNKNOWN,
    /// never "gone". `verb` keeps the diagnostic context (which
    /// command failed).
    ListingFailed { verb: String },
    /// A SUCCESSFUL listing does not name the sink: it is PROVEN gone
    /// from the server graph (its route left with it). This is the
    /// only evidence on which a vanished-branch prune may act.
    SinkNotListed { sink: String },
    /// The listing answered, but the observed state disagrees with the
    /// requested one (the write did not land).
    Disagreement {
        sink: String,
        asked: bool,
        observed: bool,
    },
}

impl std::fmt::Display for MuteVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The HISTORICAL strings, preserved verbatim: logs, the
        // combiner's error reports and the tests that assert user-
        // visible wording keep reading exactly as before.
        match self {
            MuteVerifyError::ListingFailed { verb } => {
                write!(f, "the audio server is unreachable: `{verb}` failed")
            }
            MuteVerifyError::SinkNotListed { sink } => write!(
                f,
                "set-sink-mute on '{sink}' is unverifiable: the sink is not in the \
                 server's listing"
            ),
            MuteVerifyError::Disagreement {
                sink,
                asked,
                observed,
            } => write!(
                f,
                "set-sink-mute on '{sink}' did not land (asked {}, observed {})",
                if *asked { "mute" } else { "unmute" },
                if *observed { "mute" } else { "unmute" },
            ),
        }
    }
}

impl std::error::Error for MuteVerifyError {}

impl<R: PactlRunner> PactlBackend<R> {
    /// The branch table, POISON-TOLERANT: the table is plain
    /// bookkeeping data (a list plus two scalars); a panic in one
    /// caller must not cascade into panics in every later gate
    /// operation — the audio path keeps running on the last
    /// consistent contents.
    fn table(&self) -> std::sync::MutexGuard<'_, LegacyBranchTable> {
        self.branches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The topology TRANSACTION lock handle (see
    /// [`LegacyBranchTable::txn`]). An Arc clone is taken through the
    /// table (one short access), so a guard held for a whole
    /// transaction never pins the table lock — lock order is always
    /// txn first, table second.
    fn txn_lock(&self) -> std::sync::Arc<std::sync::Mutex<()>> {
        self.branches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .txn
            .clone()
    }

    pub fn new(runner: R, protocol: PactlProtocol) -> Self {
        PactlBackend {
            runner,
            protocol,
            branches: Arc::new(Mutex::new(LegacyBranchTable::default())),
            channel_maps: (
                "front-left,front-left".to_owned(),
                "front-right,front-right".to_owned(),
            ),
        }
    }

    /// The branch-aware constructor: one SHARED table (every instance
    /// the session's factory hands out sees the same branches) and
    /// the topology's channel maps.
    pub fn with_branches(
        runner: R,
        protocol: PactlProtocol,
        channel_map_left: &str,
        channel_map_right: &str,
        branches: Arc<Mutex<LegacyBranchTable>>,
    ) -> Self {
        PactlBackend {
            runner,
            protocol,
            branches,
            channel_maps: (channel_map_left.to_owned(), channel_map_right.to_owned()),
        }
    }

    /// Recover the wrapped runner (test assertions).
    pub fn into_inner(self) -> R {
        self.runner
    }

    /// The verified rollback both failure paths share: drive every
    /// branch named in `targets` to `muted`, VERIFYING each, and
    /// return whether the whole set ended verified in that state.
    /// `all_branches` is the full snapshot — when the rollback drives
    /// a branch the failed pass had left UNKNOWN, that branch counts
    /// toward the verified outcome only if it verifies here.
    fn rollback_to(
        &mut self,
        targets: &[&LegacyBranch],
        muted: bool,
        all_branches: &[LegacyBranch],
    ) -> bool {
        let mut verified_all = true;
        for branch in all_branches {
            let needs_rollback = targets.iter().any(|t| t.source == branch.source);
            if !needs_rollback {
                continue;
            }
            // A sink PROVEN absent from a successful listing needs no
            // rollback at all — its route left the graph with it, so
            // its mute state is moot (and an unmute attempt on it
            // could never verify). A sink already in the target state
            // (verified) needs none either. Only a listed sink in the
            // wrong state — or one whose state is UNKNOWN (the listing
            // itself failed) — is driven and verified.
            match self.observed_mute(&branch.source) {
                Ok(None) => continue, // proven gone: nothing to roll back
                Ok(Some(observed)) if observed == muted => continue, // already there
                _ => {}
            }
            if self.mute_sink_verified(&branch.source, muted).is_err() {
                verified_all = false;
            }
        }
        verified_all
    }

    fn argv(&self, prefix: &[String], rest: &[String]) -> Vec<String> {
        let mut argv = Vec::with_capacity(prefix.len() + rest.len());
        argv.extend(prefix.iter().cloned());
        argv.extend(rest.iter().cloned());
        argv
    }

    /// The full (non-short) `pactl list sinks` argv — the observation
    /// path (name + mute) for [`RoutingBackend::routing_gate_state`]
    /// and [`RoutingBackend::observe_sink`].
    fn list_sinks_full_argv(&self) -> Vec<String> {
        let mut full = self.protocol.list_short_sinks.clone();
        full.retain(|arg| arg != "short");
        full
    }

    /// `set-sink-mute name 1|0` through the configured protocol.
    fn mute_sink(&mut self, name: &str, muted: bool) -> Result<(), String> {
        if self.protocol.set_sink_mute.is_empty() {
            return Err("the protocol carries no set-sink-mute verb".into());
        }
        self.runner.run(&self.argv(
            &self.protocol.set_sink_mute,
            &[
                name.to_owned(),
                if muted { "1".into() } else { "0".to_owned() },
            ],
        ));
        Ok(())
    }

    /// [`Self::mute_sink`] VERIFIED: the legacy runner returns only the
    /// command's stdout (no exit status, no spawn-success signal -
    /// `pactl` refusing to run, a missing server or an unknown sink
    /// all look identical to success), so the OBSERVED mute state is
    /// the only truth a hold/release can be built on. The read-back
    /// walks the same full listing [`Self::observed_mute`] uses for
    /// the gate's state report; a mute that did not land - or a sink
    /// that left the graph - is an error, never a silent "held".
    ///
    /// The error is TYPED ([`MuteVerifyError`]): the caller that
    /// needs to distinguish "the sink is proven gone from a
    /// successful listing" (the vanished-sink prune) from "the
    /// listing itself failed" (an unreachable server) matches the
    /// VARIANT — never the error's display text.
    fn mute_sink_verified(&mut self, name: &str, muted: bool) -> Result<(), MuteVerifyError> {
        // The WRITE's own failures (a protocol without the verb) cross
        // into the typed error here — the one conversion point; the
        // runner's legacy shape reports write failures through the
        // read-back below (a command that cannot run reads as "no
        // output", which the listing's success/failure distinguishes).
        self.mute_sink(name, muted)
            .map_err(|e| MuteVerifyError::ListingFailed {
                verb: format!("set-sink-mute ({e})"),
            })?;
        match self.observed_mute(name)? {
            Some(observed) if observed == muted => Ok(()),
            Some(observed) => Err(MuteVerifyError::Disagreement {
                sink: name.to_owned(),
                asked: muted,
                observed,
            }),
            None => Err(MuteVerifyError::SinkNotListed {
                sink: name.to_owned(),
            }),
        }
    }

    /// One sink's OBSERVED state from the full listing: `Some((present,
    /// muted))` for a listed sink, `None` when it is not in the graph.
    /// The parse walks `Name:`/`Mute:` lines the same way
    /// [`RoutingBackend::describe_sinks`] walks `Name:`/`Description:`.
    fn observed_mute(&mut self, name: &str) -> Result<Option<bool>, MuteVerifyError> {
        // A FAILED listing (pactl missing, audio server unreachable,
        // non-zero exit) is an ERROR — never "the sink is gone". Only
        // a SUCCESSFUL listing that does not name the sink means
        // absent (the pre-try_run shape read a dead server as "every
        // sink vanished", which the release path then pruned for).
        let out = self
            .runner
            .try_run(&self.list_sinks_full_argv())
            .map_err(|_| MuteVerifyError::ListingFailed {
                verb: "pactl list sinks".to_owned(),
            })?;
        let mut current: Option<String> = None;
        let mut found: Option<bool> = None;
        for line in out.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("Name:") {
                current = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("Mute:") {
                let muted = rest.trim().eq_ignore_ascii_case("yes");
                if current.as_deref() == Some(name) {
                    found = Some(muted);
                }
            }
        }
        Ok(found)
    }
}

impl<R: PactlRunner> RoutingBackend for PactlBackend<R> {
    fn id(&self) -> &'static str {
        "legacy-pactl"
    }

    fn describe(&self) -> String {
        "legacy pactl subprocess backend (program via AUDIO.PACTL_CMD, protocol from AUDIO.PACTL_*)"
            .to_owned()
    }

    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        let out = self.runner.run(&self.protocol.list_short_sinks);
        Ok(crate::combiner::short_sink_names(&out)
            .into_iter()
            .map(|name| SinkInfo {
                name,
                description: None,
            })
            .collect())
    }

    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        // The full (non-short) listing carries Name: and Description:.
        // Derived from the configured list-short argv by dropping the
        // "short" token, so a customized spelling stays consistent.
        let mut full = self.protocol.list_short_sinks.clone();
        full.retain(|arg| arg != "short");
        let out = self.runner.run(&full);
        if out.is_empty() {
            return Err("pactl list sinks returned no output".into());
        }
        let mut sinks = Vec::new();
        let mut name: Option<String> = None;
        let mut description: Option<String> = None;
        for line in out.lines() {
            // The full listing indents property lines with a tab.
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("Name:") {
                if let (Some(n), Some(d)) = (name.take(), description.take()) {
                    sinks.push(SinkInfo {
                        name: n,
                        description: Some(d),
                    });
                }
                name = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("Description:") {
                description = Some(rest.trim().to_owned());
            }
        }
        if let (Some(n), d) = (name.take(), description.take()) {
            sinks.push(SinkInfo {
                name: n,
                description: d,
            });
        }
        Ok(sinks)
    }

    fn default_sink(&mut self) -> Result<Option<String>, String> {
        let out = self.runner.run(&self.protocol.get_default_sink);
        let name = out.trim();
        if name.is_empty() {
            return Ok(None);
        }
        Ok(Some(name.to_owned()))
    }

    fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
        let out = self.runner.run(&self.protocol.list_short_modules);
        let mut modules = Vec::new();
        for line in out.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 2 {
                continue;
            }
            modules.push(ForeignModule {
                id: cols[0].trim().to_owned(),
                name: cols[1].trim().to_owned(),
                argument: cols.get(2).copied().unwrap_or("").trim().to_owned(),
            });
        }
        Ok(modules)
    }

    fn create_null(&mut self, spec: &NullSpec) -> Result<String, String> {
        let argv = self.argv(
            &self.protocol.load_module,
            &[
                self.protocol.module_null_sink.clone(),
                format!("{}={}", self.protocol.param_sink_name, spec.name),
                description_property(&self.protocol.param_description, &spec.description),
            ],
        );
        let out = self.runner.run(&argv);
        parse_module_id(&out)
            .ok_or_else(|| "pactl load-module module-null-sink returned no module id".to_owned())
    }

    fn create_loopback(&mut self, spec: &LoopbackSpec) -> Result<String, String> {
        // A topology TRANSACTION: registered (and possibly born-held
        // muted) as one step against hold/release (LegacyBranchTable::txn).
        let _txn_arc = self.txn_lock();
        let _txn = _txn_arc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rest = vec![
            self.protocol.module_loopback.clone(),
            // The spec carries the null-sink name; the legacy wire
            // Format appends the protocol's monitor suffix.
            format!(
                "{}={}{}",
                self.protocol.param_source, spec.source, self.protocol.source_monitor_suffix
            ),
            format!("{}={}", self.protocol.param_sink, spec.sink),
            format!("{}={}", self.protocol.param_latency_msec, spec.latency_msec),
        ];
        if let Some(volume) = &spec.volume {
            // Empty LOOPBACK_VOLUME (the default) omits the argument:
            // PulseAudio's module-loopback and newer PipeWire reject an
            // Unknown 'volume' key.
            rest.push(format!("{}={}", self.protocol.param_volume, volume));
        }
        if let Some(map) = &spec.channel_map {
            rest.push(format!("{}={}", self.protocol.param_channel_map, map));
        }
        let argv = self.argv(&self.protocol.load_module, &rest);
        let out = self.runner.run(&argv);
        match parse_module_id(&out) {
            Some(lid) => {
                // The branch registration: every per-branch operation
                // (the gate's mute, the software gain, the channel
                // selection) resolves the branch through the table.
                let was_held;
                {
                    let mut table = self.table();
                    was_held = table.held();
                    table.branches.retain(|b| b.loopback_id != lid);
                    table.branches.push(LegacyBranch {
                        source: spec.source.clone(),
                        target: spec.sink.clone(),
                        latency_msec: spec.latency_msec,
                        volume: spec.volume.clone(),
                        channel_map: spec.channel_map.clone(),
                        loopback_id: lid.clone(),
                    });
                }
                if was_held {
                    // A branch materialized while the gate is held is
                    // BORN held: without this the new route ran open
                    // until the next hold/release pass reached it (the
                    // 0% null-sink creation volume is the backstop that
                    // kept it silent, but the GATE's own invariant — a
                    // held gate mutes every branch — is restored here).
                    // VERIFIED, and a failure is FATAL to the branch:
                    // the caller opens the null sink to 100% once
                    // create returns Ok — a branch whose mute could not
                    // be verified must never reach that (it would run
                    // open under a held gate). The branch registration
                    // is rolled back and the fresh loopback unloaded:
                    // no route, no silent claim, the start reports the
                    // failure and the recovery path retries.
                    if let Err(e) = self.mute_sink_verified(&spec.source, true) {
                        {
                            let mut table = self.table();
                            table.branches.retain(|b| b.loopback_id != lid);
                        }
                        let _ = self.unload(&lid);
                        return Err(format!(
                            "branch '{}' was created under a held gate but its mute \
                             could not be verified: {e}",
                            spec.source
                        ));
                    }
                }
                Ok(lid)
            }
            None => Err("pactl load-module module-loopback returned no module id".to_owned()),
        }
    }

    fn create_combined(&mut self, spec: &CombineSpec) -> Result<String, String> {
        let argv = self.argv(
            &self.protocol.load_module,
            &[
                self.protocol.module_combine_sink.clone(),
                format!("{}={}", self.protocol.param_sink_name, spec.name),
                format!("{}={}", self.protocol.param_slaves, spec.slaves.join(",")),
                description_property(&self.protocol.param_description, &spec.description),
            ],
        );
        let out = self.runner.run(&argv);
        parse_module_id(&out)
            .ok_or_else(|| "pactl load-module module-combine-sink returned no module id".to_owned())
    }

    fn set_default_sink(&mut self, sink: &str) -> Result<(), String> {
        self.runner
            .run(&self.argv(&self.protocol.set_default_sink, &[sink.to_owned()]));
        Ok(())
    }

    fn sink_volume_percent(&mut self, sink: &str) -> Result<Option<u32>, String> {
        let argv = self.argv(&self.protocol.get_sink_volume, &[sink.to_owned()]);
        let out = self.runner.run(&argv);
        Ok(extract_volume_percent(&out).and_then(|v| v.parse().ok()))
    }

    fn set_sink_volume_percent(&mut self, sink: &str, percent: u32) -> Result<(), String> {
        let argv = self.argv(
            &self.protocol.set_sink_volume,
            &[
                sink.to_owned(),
                format!("{percent}{}", self.protocol.volume_suffix),
            ],
        );
        self.runner.run(&argv);
        Ok(())
    }

    fn unload(&mut self, id: &str) -> Result<(), String> {
        self.runner
            .run(&self.argv(&self.protocol.unload_module, &[id.to_owned()]));
        // The route is gone: the branch leaves the table (a stale
        // entry would keep the gate muting a dead sink and the
        // channel apply recreating a dead route).
        self.branches
            .lock()
            .unwrap()
            .branches
            .retain(|b| b.loopback_id != id);
        Ok(())
    }

    // -- the per-branch surface (the legacy implementations) ---------

    /// HOLD: mute every branch's null sink (the loopback source) — the
    /// monitor then delivers silence while the route stays up, the
    /// legacy equivalent of the native frame gate. MUTE, not volume
    /// 0: the flag composes with the branch software gain (a release
    /// never stomps a user attenuation). Every mute is VERIFIED by
    /// read-back; a hold that did not fully land commits NOTHING (no
    /// generation bump, `held` stays false) and returns the first
    /// failure — the barrier logs it and the next hold/release can
    /// retry onto the branches that did take the mute.
    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        // A topology TRANSACTION: the snapshot-mute-commit sequence is
        // atomic against branch creation (LegacyBranchTable::txn).
        let _txn_arc = self.txn_lock();
        let _txn = _txn_arc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The INTENT publishes at transaction START, not at commit: a
        // create_loopback serialized INSIDE this window must see the
        // hold and mute its branch at creation. Committing `held` only
        // at the end left exactly that racing branch OPEN under a
        // committed hold. A failed hold rolls the intent back with its
        // mutes.
        self.table().status = GateStatus::Held; // the intent (rolled back below on failure)
        let branches: Vec<LegacyBranch> = self.table().branches.clone();
        // The rollback candidate set: a branch goes in when a mute MAY
        // have landed — either verified (the `Ok` arm) or UNKNOWN (the
        // set-sink-mute ran and the VERIFICATION failed: the audio
        // server became unreachable between the write and the listing,
        // or the read-back disagreed for a reason the listing could
        // not clarify). Treating an unverified mute as "did not
        // happen" (the pre-round-4 shape) left branch C muted forever
        // while the table said Released.
        let mut maybe_muted: Vec<&LegacyBranch> = Vec::new();
        let mut first_err = None;
        for branch in &branches {
            match self.mute_sink_verified(&branch.source, true) {
                Ok(()) => maybe_muted.push(branch),
                Err(e) => {
                    maybe_muted.push(branch); // UNKNOWN, not unchanged
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            // ROLLBACK — verified, and over EVERY branch whose mute
            // may have landed. A rollback unmute that itself cannot be
            // VERIFIED is not papered over: the gate lands in
            // Degraded (never a silent Released), the barrier logs it,
            // and the next gate operation re-verifies every branch.
            let rollback_ok = self.rollback_to(&maybe_muted, false, &branches);
            let mut table = self.table();
            table.status = if rollback_ok {
                GateStatus::Released
            } else {
                GateStatus::Degraded
            };
            return Err(format!(
                "hold failed: {e}; rollback {}verified",
                if rollback_ok { "" } else { "could NOT be " }
            ));
        }
        let mut table = self.table();
        table.generation += 1;
        table.status = GateStatus::Held;
        Ok(table.generation)
    }

    /// RELEASE: unmute every branch's null sink — the route's gain is
    /// whatever the software volume last left it at. The same
    /// verified-commit discipline as the hold: a failed UNMUTE (which
    /// would leave the audio muted with no error) is reported, and
    /// the table keeps `held=true` so the next release retries.
    fn routing_gate_release(&mut self) -> Result<u64, String> {
        // A topology TRANSACTION: the unmute-prune-commit sequence is
        // atomic against branch creation (LegacyBranchTable::txn) —
        // a create racing a release cannot be born into a gate that
        // stopped existing mid-unmute.
        let _txn_arc = self.txn_lock();
        let _txn = _txn_arc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let branches: Vec<LegacyBranch> = self.table().branches.clone();
        let mut dead: Vec<&str> = Vec::new();
        // The rollback candidate set: every branch whose unmute MAY
        // have landed — verified (the `Ok` arm) or UNKNOWN (the write
        // ran, the verification failed). The pre-round-4 shape kept
        // `held=true` and returned, leaving branches A and B AUDIBLE
        // while the gate claimed a hold.
        let mut maybe_unmuted: Vec<&LegacyBranch> = Vec::new();
        let mut first_err = None;
        for branch in &branches {
            match self.mute_sink_verified(&branch.source, false) {
                Ok(()) => maybe_unmuted.push(branch),
                // A null sink that LEFT the server graph — PROVEN by a
                // successful listing that does not name it — is not a
                // failed release: its loopback route is gone with it
                // (an unload, an audio-server rebuild). Prune the
                // branch so the table matches reality. An UNREACHABLE
                // server (`ListingFailed`, its own arm below) is NOT
                // this case: it must not prune (the sinks are
                // presumably still there and still muted). The match
                // is on the TYPED variant — a wording change or an
                // unrelated failure can never reroute this decision
                // (the pre-typing shape matched `contains` over the
                // error's display text).
                Err(MuteVerifyError::SinkNotListed { .. }) => {
                    dead.push(&branch.source);
                }
                Err(e) => {
                    maybe_unmuted.push(branch); // UNKNOWN, not unchanged
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !dead.is_empty() {
            let mut table = self.table();
            table
                .branches
                .retain(|b| !dead.contains(&b.source.as_str()));
        }
        let mut table = self.table();
        match first_err {
            Some(e) => {
                // ROLLBACK — verified re-mute of every branch the
                // release may have opened. Verified: the gate honestly
                // reports Held again. Unverifiable: Degraded, never a
                // silent "held" (the barrier retries the release and
                // the next hold/release re-verifies every branch).
                drop(table);
                let rollback_ok = self.rollback_to(&maybe_unmuted, true, &branches);
                let mut table = self.table();
                table.status = if rollback_ok {
                    GateStatus::Held
                } else {
                    GateStatus::Degraded
                };
                Err(format!(
                    "release failed: {e}; rollback {}verified",
                    if rollback_ok { "" } else { "could NOT be " }
                ))
            }
            None => {
                table.generation += 1;
                table.status = GateStatus::Released;
                Ok(table.generation)
            }
        }
    }

    /// The observed branch state: `present` = the null sink is in the
    /// server graph, `streaming` = the route is registered (the
    /// loopback exists — the legacy stream), `gated` = the null
    /// sink's OBSERVED mute flag. The frame counters stay 0 — pactl
    /// has no per-route counters.
    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        // The branch list and the generation are read under ONE lock
        // acquisition - with two, a hold/release could slip between
        // them and pair the new generation with the old branch list
        // (an inconsistent snapshot).
        let (branches, generation) = {
            let table = self.table();
            (table.branches.clone(), table.generation)
        };
        let mut reports = Vec::with_capacity(branches.len());
        for branch in &branches {
            // One listing read answers both: None = the null sink is
            // gone (not present), Some(muted) = present + the gate's
            // observed state. The typed listing failure crosses the
            // trait's String boundary HERE (one conversion point).
            let observed = self
                .observed_mute(&branch.source)
                .map_err(|e| e.to_string())?;
            reports.push(BranchReport {
                id: branch.loopback_id.clone(),
                source: branch.source.clone(),
                target: branch.target.clone(),
                present: observed.is_some(),
                streaming: observed.is_some(),
                frames_in: 0,
                frames_out: 0,
                frames_gated: 0,
                frames_starved: 0,
                frames_dropped: 0,
                gated: observed.unwrap_or(false),
                generation,
            });
        }
        Ok(RoutingGateSnapshot {
            generation,
            branches: reports,
        })
    }

    /// The branch software gain: ONE linear amplitude applied to every
    /// branch's null sink (the loopback source). The pulse CLI percent
    /// is the CUBIC display scale, so the linear converts through the
    /// cube root before it is written (`0.6` linear ≈ `84%` pulse).
    /// The loopback targets (the user's devices) are never touched —
    /// the legacy fallback that wrote them was the audible-artifact
    /// source (the Python original only ever saves/restores their
    /// original percent around the session).
    fn set_branch_volume(&mut self, linear: f32) -> Result<(), String> {
        let percent = linear_to_cubic_percent(linear.clamp(0.0, 1.0));
        let branches: Vec<LegacyBranch> = self.table().branches.clone();
        if branches.is_empty() {
            // No live branches: no audible path carries the gain — a
            // no-op, NOT a refusal (a refusal would send the caller
            // down the legacy sink-volume fallback, which writes the
            // combined sink on every slider move: the combine-module
            // rebalance is the audible artifact). The routing start
            // re-applies the percent once branches exist.
            return Ok(());
        }
        for branch in &branches {
            self.set_sink_volume_percent(&branch.source, percent)?;
        }
        Ok(())
    }

    /// The LIVE channel selection: recreate the branch's loopback with
    /// the new channel map (unload + load — the same shape a latency
    /// change takes; one brief quiet transition, no ASHA restart).
    fn set_branch_channel(&mut self, source: &str, mode: ChannelMode) -> Result<(), String> {
        let branch = {
            let table = self.table();
            table
                .branches
                .iter()
                .find(|b| b.source == source)
                .cloned()
                .ok_or_else(|| format!("no live branch routes from {source}"))?
        };
        let channel_map = match mode {
            ChannelMode::LeftOnly => Some(self.channel_maps.0.clone()),
            ChannelMode::RightOnly => Some(self.channel_maps.1.clone()),
            ChannelMode::Both => None,
        };
        let spec = LoopbackSpec {
            source: branch.source.clone(),
            sink: branch.target.clone(),
            latency_msec: branch.latency_msec,
            volume: branch.volume.clone(),
            channel_map,
        };
        // unload() deregisters the old route; create_loopback()
        // re-registers the recreated one with the new map.
        self.unload(&branch.loopback_id)?;
        self.create_loopback(&spec).map(|_| ())
    }

    /// Observe one sink's effective volume state from the full
    /// listing: the pulse percent (cubic scale) converted to the
    /// linear amplitude, the mute flag, and `hardware: false` — pactl
    /// cannot see the device-route hardware marker, so the claim is
    /// never made through it. The parse collects whole sink blocks
    /// first (`Sink #N` headers flush), then matches the name.
    fn observe_sink(&mut self, name: &str) -> Result<Option<SinkObservation>, String> {
        let out = self.runner.run(&self.list_sinks_full_argv());
        if out.is_empty() {
            return Ok(None);
        }
        // (name, muted, percent, channels) per sink block.
        let mut blocks: Vec<(String, bool, Option<u32>, usize)> = Vec::new();
        let mut current: Option<(String, bool, Option<u32>, usize)> = None;
        for line in out.lines() {
            let line = line.trim();
            if line.starts_with("Sink #") {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
            } else if let Some(rest) = line.strip_prefix("Name:") {
                if current.is_none() {
                    current = Some((rest.trim().to_owned(), false, None, 0));
                }
            } else if let Some(block) = current.as_mut() {
                if let Some(rest) = line.strip_prefix("Mute:") {
                    block.1 = rest.trim().eq_ignore_ascii_case("yes");
                } else if let Some(rest) = line.strip_prefix("Volume:") {
                    // "Volume: front-left: 65536 / 100% / -0.00 dB, ..."
                    block.3 = rest.matches("front-").count().max(1);
                    if let Some(percent) = extract_volume_percent(rest) {
                        block.2 = percent.parse().ok();
                    }
                }
            }
        }
        if let Some(block) = current.take() {
            blocks.push(block);
        }
        Ok(blocks.into_iter().find(|(sink, _, _, _)| sink == name).map(
            |(_, muted, percent, channels)| SinkObservation {
                linear: cubic_percent_to_linear(percent.unwrap_or(100)),
                channels,
                muted,
                hardware: false,
            },
        ))
    }

    /// `set-sink-mute name 1|0` (the mirroring path's mute
    /// propagation).
    fn set_sink_mute(&mut self, name: &str, muted: bool) -> Result<(), String> {
        self.mute_sink(name, muted)
    }

    /// The LINEAR amplitude through the pulse CLI: the cubic display
    /// percent is the wire format, so the linear converts through the
    /// cube root first — the observed linear and the written linear
    /// stay the same number across the boundary.
    fn set_sink_volume_linear(&mut self, name: &str, linear: f32) -> Result<(), String> {
        let percent = linear_to_cubic_percent(linear.clamp(0.0, 1.0));
        self.set_sink_volume_percent(name, percent)
    }

    /// The legacy volume probe: `node_verified` = the sink is in the
    /// server graph (the full listing); `hardware` = false — pactl
    /// cannot verify a hardware-flagged device route, so the probe
    /// never claims it and Auto mode falls to the (now working)
    /// branch software gain.
    fn probe_output_volume(&mut self, targets: &[String]) -> Result<VolumeProbeReport, String> {
        let out = self.runner.run(&self.list_sinks_full_argv());
        let listed: Vec<String> = out
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("Name:")
                    .map(|n| n.trim().to_owned())
            })
            .collect();
        let caps = targets
            .iter()
            .map(|target| TargetVolumeCaps {
                target: target.clone(),
                node_verified: listed.iter().any(|name| name == target),
                hardware: false,
            })
            .collect();
        Ok(VolumeProbeReport { targets: caps })
    }
}

// -------------------------------------------------------- selection policy

/// `AUDIO.BACKEND` — the routing backend selection .
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    /// The pactl subprocess backend (the legacy implementation).
    Legacy,
    /// Native first; on native INITIALIZATION failure fall back to
    /// Legacy exactly once per session (per-operation failures are
    /// Surfaced, never switched).
    NativePreferred,
    /// Native only; a failure to initialize is a hard error.
    NativeOnly,
}

impl BackendMode {
    /// Resolve the registry spelling (`legacy` / `native-preferred` /
    /// `native-only`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "legacy" => Some(BackendMode::Legacy),
            "native-preferred" => Some(BackendMode::NativePreferred),
            "native-only" => Some(BackendMode::NativeOnly),
            _ => None,
        }
    }
}

/// `AUDIO.NATIVE_FALLBACK_POLICY` — what `native-preferred` does when
/// The native backend cannot initialize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackPolicy {
    /// Fall back to the legacy backend ONCE for the whole session
    /// (default; logged with the reason).
    Once,
    /// Refuse: no routing backend (the combiner stays disabled with an
    /// Error log; no silent fallback).
    Fail,
}

impl FallbackPolicy {
    /// Resolve the registry spelling (`once` / `fail`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "once" => Some(FallbackPolicy::Once),
            "fail" => Some(FallbackPolicy::Fail),
            _ => None,
        }
    }
}

/// The selection outcome the application logs and wires (:
/// "clear logging identifying the selected backend and fallback
/// Reason").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionNote {
    /// The chosen backend's id.
    pub chosen: &'static str,
    /// The backend we fell back FROM, when a fallback happened.
    pub fell_back_from: Option<&'static str>,
    /// Why (init failure text or "not compiled in"), when relevant.
    pub reason: Option<String>,
}

/// The audio routing mode  — how the combiner maps
/// Channels onto the two routing sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingMode {
    /// Exactly the configured chan1/chan2 behavior (legacy).
    Legacy,
    /// Both channels to every routing side.
    Combined,
    /// Left channel to routing side A (target 1), right channel to
    /// Side B (target 2) — the separate physical outputs.
    Separate,
}

impl RoutingMode {
    /// Resolve the registry spelling (`legacy` / `combined` /
    /// `separate`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "legacy" => Some(RoutingMode::Legacy),
            "combined" => Some(RoutingMode::Combined),
            "separate" => Some(RoutingMode::Separate),
            _ => None,
        }
    }
}

/// Select the session's backend, ONCE ('s fallback policy).
///
/// `attempt_native` is called only when the mode asks for native; it
/// Returns the connected native backend or the init-failure reason
/// (an application built without the `pipewire` feature passes a
/// Closure answering the "not compiled in" error). `make_legacy`
/// Constructs the legacy backend with the CONFIGURED program and
/// Protocol (never a hardcoded `pactl`). `Err` means the selected
/// Mode could not be satisfied and NO fallback is allowed
/// (`native-only`, or `native-preferred` with the `fail` policy) —
/// The caller then keeps audio routing disabled and logs the error;
/// It must NOT retry in a loop.
pub fn select_backend(
    mode: BackendMode,
    policy: FallbackPolicy,
    make_legacy: impl FnOnce() -> Box<dyn RoutingBackend>,
    attempt_native: impl FnOnce() -> Result<Box<dyn RoutingBackend>, String>,
) -> Result<(Box<dyn RoutingBackend>, SelectionNote), String> {
    match mode {
        BackendMode::Legacy => Ok((
            make_legacy(),
            SelectionNote {
                chosen: "legacy-pactl",
                fell_back_from: None,
                reason: Some("AUDIO.BACKEND=legacy (explicit selection)".to_owned()),
            },
        )),
        BackendMode::NativePreferred => match attempt_native() {
            Ok(backend) => {
                let note = SelectionNote {
                    chosen: backend.id(),
                    fell_back_from: None,
                    reason: None,
                };
                Ok((backend, note))
            }
            Err(reason) => match policy {
                FallbackPolicy::Once => {
                    // The ONE session-level fallback, with the reason
                    // Logged by the caller from the note.
                    Ok((
                        make_legacy(),
                        SelectionNote {
                            chosen: "legacy-pactl",
                            fell_back_from: Some("native-pipewire"),
                            reason: Some(reason),
                        },
                    ))
                }
                FallbackPolicy::Fail => Err(format!(
                    "native backend failed to initialize and AUDIO.NATIVE_FALLBACK_POLICY=fail: {reason}"
                )),
            },
        },
        BackendMode::NativeOnly => match attempt_native() {
            Ok(backend) => {
                let note = SelectionNote {
                    chosen: backend.id(),
                    fell_back_from: None,
                    reason: None,
                };
                Ok((backend, note))
            }
            Err(reason) => Err(format!(
                "AUDIO.BACKEND=native-only and the native backend failed to initialize: {reason}"
            )),
        },
    }
}

/// The PulseAudio/system display scale is CUBIC: the interface's 50%
/// is the linear amplitude 0.5³ = 0.125 (−18.06 dB), not 0.5. A
/// volume observed on a PipeWire node (linear) must be converted with
/// the cube root before it is shown as a system percentage, and a
/// system percentage must be cubed before it is written as a linear
/// amplitude. Copying raw percentages between the scales misrepresents
/// the level by up to a factor of 8.
pub fn linear_to_cubic_percent(linear: f32) -> u32 {
    (linear.clamp(0.0, 1.0).powf(1.0 / 3.0) * 100.0).round() as u32
}

/// The inverse of [`linear_to_cubic_percent`] (the write direction:
/// a system/pulse percentage to the linear amplitude PipeWire stores).
pub fn cubic_percent_to_linear(percent: u32) -> f32 {
    (percent.min(100) as f32 / 100.0).powi(3)
}

/// Percent (the pactl level: 100 = unity) to linear volume.
pub fn percent_to_linear(percent: u32) -> f32 {
    percent as f32 / 100.0
}

/// Linear volume to the pactl percent level (rounded).
pub fn linear_to_percent(linear: f32) -> u32 {
    (linear.clamp(0.0, 10.0) * 100.0).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combiner::SubprocessRunner;

    /// A legacy factory that is never EXECUTED in these tests —
    /// Constructing a SubprocessRunner spawns nothing until `run`.
    fn make_legacy() -> Box<dyn RoutingBackend> {
        Box::new(PactlBackend::new(
            SubprocessRunner::new("pactl"),
            PactlProtocol::default(),
        ))
    }

    // ---- the legacy branch surface (gates / gain / channels) ------

    /// A scripted pactl runner for the branch surface: records every
    /// command, keeps a STATEFUL sink table (name, muted) rendered as
    /// the full `pactl list sinks` listing, and hands out incrementing
    /// module ids (a fresh runner starts at 1).
    /// The shared, thread-safe state behind every BranchRunner handle
    /// (the concurrency test runs two handles from two threads).
    #[derive(Default)]
    struct SharedScript {
        commands: Vec<String>,
        sinks: Vec<(String, bool)>,
        next_id: u32,
        fail_prefixes: Vec<String>,
        /// The TRANSIENT outage: the NEXT `list sinks` fails once (the
        /// server blip between a mute write and its read-back), then
        /// recovers. Failure-injection for the round-4 rollback tests.
        fail_once_list_sinks: bool,
        /// The concurrency-test PAUSE hook: when `set-sink-mute <name> 1`
        /// runs, the calling thread blocks until the paired receiver
        /// answers — the test parks the HOLD mid-transaction (after its
        /// branch snapshot, before its commit) while ANOTHER thread
        /// runs a create against the same shared table. Cross-thread,
        /// so the txn lock is genuinely contended (a same-thread hook
        /// would deadlock the non-reentrant lock).
        pause_on_mute_of: Option<String>,
        pause_gate: Option<std::sync::mpsc::Receiver<()>>,
    }

    struct BranchRunner(Arc<Mutex<SharedScript>>);

    impl BranchRunner {
        fn new() -> Self {
            BranchRunner(Arc::new(Mutex::new(SharedScript {
                commands: Vec::new(),
                sinks: vec![
                    ("asha_null".to_owned(), false),
                    ("bt_null".to_owned(), false),
                    ("aux_null".to_owned(), false),
                ],
                next_id: 1,
                fail_prefixes: Vec::new(),
                fail_once_list_sinks: false,
                pause_on_mute_of: None,
                pause_gate: None,
            })))
        }

        /// A second handle on the SAME scripted server (the
        /// concurrency test's other thread).
        fn twin(&self) -> Self {
            BranchRunner(Arc::clone(&self.0))
        }

        fn sinks(&self) -> Vec<(String, bool)> {
            self.0.lock().unwrap().sinks.clone()
        }

        fn commands(&self) -> Vec<String> {
            self.0.lock().unwrap().commands.clone()
        }

        fn command_count(&self) -> usize {
            self.0.lock().unwrap().commands.len()
        }
    }

    impl PactlRunner for BranchRunner {
        /// The scripted double always "succeeds"; a command whose line
        /// starts with a scripted `fail_prefixes` entry FAILS (the
        /// unreachable-server shape `try_run` exists to distinguish).
        fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
            let line = args.join(" ");
            // The pause hook must fire OUTSIDE the shared-state lock
            // (parking with it held would freeze the other thread's
            // commands); probe it first, then take the lock once.
            let mut park: Option<std::sync::mpsc::Receiver<()>> = None;
            {
                let mut st = self.0.lock().unwrap();
                st.commands.push(line.clone());
                if st.fail_prefixes.iter().any(|p| line.starts_with(p)) {
                    return Err(());
                }
                if st.fail_once_list_sinks && line == "list sinks" {
                    st.fail_once_list_sinks = false; // the blip is over
                    return Err(());
                }
                if line.starts_with("set-sink-mute")
                    && args.get(2).is_some_and(|v| v == "1")
                    && st.pause_on_mute_of.as_deref() == args.get(1).map(String::as_str)
                {
                    park = st.pause_gate.take();
                }
            }
            if let Some(gate) = park {
                let _ = gate.recv(); // park until the test's other thread says go
            }
            let mut st = self.0.lock().unwrap();
            if line == "list sinks" {
                let mut out = String::new();
                for (index, (name, muted)) in st.sinks.iter().enumerate() {
                    out.push_str(&format!(
                        "Sink #{index}\n\tState: RUNNING\n\tName: {name}\n\t\
                         Description: {name} desc\n\tMute: {}\n\t\
                         Volume: front-left: 65536 / 100% / -0.00 dB, \
                         front-right: 65536 / 100% / -0.00 dB\n",
                        if *muted { "yes" } else { "no" }
                    ));
                }
                return Ok(out);
            }
            if line.starts_with("set-sink-mute") {
                let name = args.get(1).cloned().unwrap_or_default();
                let muted = args.get(2).is_some_and(|v| v == "1");
                if let Some(entry) = st.sinks.iter_mut().find(|(n, _)| *n == name) {
                    entry.1 = muted;
                }
                return Ok(String::new());
            }
            if line.starts_with("load-module") {
                let id = st.next_id;
                st.next_id += 1;
                return Ok(format!("Module \"{id}\" loaded."));
            }
            if line.starts_with("get-sink-volume") {
                return Ok("Volume: front-left: 65536 / 100% / -0.00 dB".into());
            }
            Ok(String::new())
        }
    }

    /// One branch-aware backend over the given shared table.
    fn branch_backend<'a>(
        runner: &'a mut BranchRunner,
        table: &Arc<Mutex<LegacyBranchTable>>,
    ) -> PactlBackend<&'a mut BranchRunner> {
        PactlBackend::with_branches(
            runner,
            PactlProtocol::default(),
            "front-left,front-left",
            "front-right,front-right",
            Arc::clone(table),
        )
    }

    fn spec(source: &str, sink: &str, latency: i64, channel_map: Option<String>) -> LoopbackSpec {
        LoopbackSpec {
            source: source.to_owned(),
            sink: sink.to_owned(),
            latency_msec: latency,
            volume: None,
            channel_map,
        }
    }

    #[test]
    fn legacy_gate_holds_and_releases_every_branch_through_the_shared_table() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        // Instance A (the combiner's) creates the routes.
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
        }
        assert_eq!(table.lock().unwrap().branches().len(), 2);
        let after_create = runner.command_count();
        // Instance B (the barrier's) holds and releases — the SAME
        // table, the way the session's factory hands out backends.
        let snapshots = {
            let mut b = branch_backend(&mut runner, &table);
            assert_eq!(b.routing_gate_hold().unwrap(), 1);
            // The state OBSERVES the mute flags from the listing.
            let held = b.routing_gate_state().unwrap();
            assert_eq!(b.routing_gate_release().unwrap(), 2);
            let released = b.routing_gate_state().unwrap();
            assert!(!table.lock().unwrap().held());
            (held, released)
        };
        // The hold muted both branches' null sinks; the release
        // unmuted them (one mute write per branch per transition).
        let gate_writes: Vec<String> = runner.commands()[after_create..]
            .iter()
            .filter(|c| c.starts_with("set-sink-mute"))
            .cloned()
            .collect();
        assert_eq!(
            gate_writes,
            vec![
                "set-sink-mute asha_null 1".to_owned(),
                "set-sink-mute bt_null 1".to_owned(),
                "set-sink-mute asha_null 0".to_owned(),
                "set-sink-mute bt_null 0".to_owned(),
            ],
            "hold mutes every branch source, release unmutes them: {gate_writes:?}"
        );
        // Held: present + streaming + gated; released: not gated.
        assert_eq!(snapshots.0.generation, 1);
        assert_eq!(snapshots.0.branches.len(), 2);
        assert!(snapshots
            .0
            .branches
            .iter()
            .all(|br| br.present && br.streaming && br.gated));
        assert!(snapshots.1.branches.iter().all(|br| !br.gated));
        // No write ever touched the user's devices: every volume/mute
        // write names a branch null sink.
        let commands = runner.commands();
        let writes: Vec<&String> = commands
            .iter()
            .filter(|c| c.starts_with("set-sink-volume") || c.starts_with("set-sink-mute"))
            .collect();
        assert!(
            writes
                .iter()
                .all(|c| c.contains("asha_null") || c.contains("bt_null")),
            "the gate writes the backend's own null sinks only: {writes:?}"
        );
    }

    #[test]
    fn legacy_branch_volume_writes_only_the_nulls_on_the_cubic_scale() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut b = branch_backend(&mut runner, &table);
            b.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            b.set_branch_volume(0.5).unwrap();
        }
        // 0.5 linear ≈ 0.7937 → 79% on the pulse cubic scale.
        assert!(runner
            .commands()
            .iter()
            .any(|c| c == "set-sink-volume asha_null 79%"));
        // No live branches: a NO-OP, never a refusal (a refusal would
        // send the controller down the legacy sink-volume fallback,
        // which writes the combined sink on every slider move).
        let empty = Arc::new(Mutex::new(LegacyBranchTable::default()));
        let before = runner.command_count();
        {
            let mut b = branch_backend(&mut runner, &empty);
            b.set_branch_volume(0.8).unwrap();
        }
        assert_eq!(
            runner.command_count(),
            before,
            "an empty branch set issues no writes"
        );
    }

    #[test]
    fn legacy_channel_selection_recreates_the_loopback_with_the_new_map() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        let left_map = "front-left,front-left".to_owned();
        // The whole live-apply sequence, then the assertions (the
        // backend borrows the runner while it lives).
        let unknown_refused = {
            let mut b = branch_backend(&mut runner, &table);
            b.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            // Left: the recreation carries the LEFT channel map and
            // the branch's latency.
            b.set_branch_channel("asha_null", ChannelMode::LeftOnly)
                .unwrap();
            let after_left = table.lock().unwrap().branches().to_vec();
            // Both: the channel_map argument disappears.
            b.set_branch_channel("asha_null", ChannelMode::Both)
                .unwrap();
            let after_both = table.lock().unwrap().branches().to_vec();
            // An unknown source refuses (nothing to recreate).
            let refused = b
                .set_branch_channel("nope_null", ChannelMode::Both)
                .is_err();
            (after_left, after_both, refused)
        };
        // Left: the old route unloaded; the recreation carries the
        // left map and the branch's latency.
        assert!(runner.commands().iter().any(|c| c == "unload-module 1"));
        assert!(runner.commands().iter().any(|c| c.contains(
            "source=asha_null.monitor sink=sink_asha latency_msec=34 channel_map=front-left,front-left"
        )));
        // The table re-registered the recreated route (the new module
        // id, the new map recorded).
        assert_eq!(unknown_refused.0.len(), 1);
        assert_eq!(unknown_refused.0[0].loopback_id, "2");
        assert_eq!(
            unknown_refused.0[0].channel_map.as_deref(),
            Some(left_map.as_str())
        );
        // Both: the map argument disappears from the last load.
        let last_load = runner
            .commands()
            .iter()
            .rev()
            .find(|c| c.starts_with("load-module"))
            .cloned()
            .unwrap();
        assert!(last_load.contains("latency_msec=34"));
        assert!(!last_load.contains("channel_map"));
        assert_eq!(unknown_refused.1[0].channel_map, None);
        assert!(unknown_refused.2, "an unknown source refuses");
    }

    #[test]
    fn legacy_unload_deregisters_and_an_empty_gate_stays_trivial() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut b = branch_backend(&mut runner, &table);
            b.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            b.unload("1").unwrap();
        }
        assert!(table.lock().unwrap().branches().is_empty());
        // The gate on an empty branch set still answers (a trivially
        // held barrier — the single-output session) without any mute
        // write.
        let before = runner.command_count();
        {
            let mut b = branch_backend(&mut runner, &table);
            assert_eq!(b.routing_gate_hold().unwrap(), 1);
            assert_eq!(b.routing_gate_release().unwrap(), 2);
        }
        assert!(!runner.commands()[before..]
            .iter()
            .any(|c| c.starts_with("set-sink-mute")));
    }

    #[test]
    fn legacy_probe_and_observe_report_pactl_visible_state_only() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        let mut b = branch_backend(&mut runner, &table);
        let observed = b.observe_sink("asha_null").unwrap().unwrap();
        // The canned listing's 100% (cubic) is linear 1.0; pactl never
        // claims the hardware route marker.
        assert!((observed.linear - 1.0).abs() < f32::EPSILON);
        assert_eq!(observed.channels, 2);
        assert!(!observed.muted);
        assert!(!observed.hardware);
        let probe = b
            .probe_output_volume(&["asha_null".to_owned(), "missing".to_owned()])
            .unwrap();
        assert!(probe.targets[0].node_verified);
        assert!(!probe.targets[0].hardware);
        assert!(!probe.targets[1].node_verified);
        assert!(!probe.targets[1].hardware);
    }

    #[test]
    fn backend_mode_and_fallback_spellings_resolve() {
        assert_eq!(BackendMode::resolve("legacy"), Some(BackendMode::Legacy));
        assert_eq!(
            BackendMode::resolve("native-preferred"),
            Some(BackendMode::NativePreferred)
        );
        assert_eq!(
            BackendMode::resolve("native-only"),
            Some(BackendMode::NativeOnly)
        );
        assert_eq!(BackendMode::resolve("nonsense"), None);
        assert_eq!(FallbackPolicy::resolve("once"), Some(FallbackPolicy::Once));
        assert_eq!(FallbackPolicy::resolve("fail"), Some(FallbackPolicy::Fail));
        assert_eq!(FallbackPolicy::resolve("loop"), None);
        assert_eq!(
            RoutingMode::resolve("separate"),
            Some(RoutingMode::Separate)
        );
        assert_eq!(
            RoutingMode::resolve("combined"),
            Some(RoutingMode::Combined)
        );
        assert_eq!(RoutingMode::resolve("legacy"), Some(RoutingMode::Legacy));
    }

    #[test]
    fn legacy_selection_is_explicit() {
        let (_, note) = select_backend(
            BackendMode::Legacy,
            FallbackPolicy::Once,
            make_legacy,
            || unreachable!("legacy mode never attempts native"),
        )
        .unwrap();
        assert_eq!(note.chosen, "legacy-pactl");
        assert!(note.fell_back_from.is_none());
        assert!(note.reason.unwrap().contains("explicit selection"));
    }

    #[test]
    fn native_preferred_falls_back_exactly_once_with_reason() {
        let (_, note) = select_backend(
            BackendMode::NativePreferred,
            FallbackPolicy::Once,
            make_legacy,
            || Err("connect failed".to_owned()),
        )
        .unwrap();
        assert_eq!(note.chosen, "legacy-pactl");
        assert_eq!(note.fell_back_from, Some("native-pipewire"));
        assert_eq!(note.reason.as_deref(), Some("connect failed"));
    }

    #[test]
    fn native_preferred_fail_policy_refuses_instead_of_falling_back() {
        let err = match select_backend(
            BackendMode::NativePreferred,
            FallbackPolicy::Fail,
            make_legacy,
            || Err("connect failed".to_owned()),
        ) {
            Ok(_) => panic!("fail policy must refuse"),
            Err(err) => err,
        };
        assert!(err.contains("NATIVE_FALLBACK_POLICY=fail"));
        assert!(err.contains("connect failed"));
    }

    #[test]
    fn native_only_refuses_on_failure() {
        let err = match select_backend(
            BackendMode::NativeOnly,
            FallbackPolicy::Once,
            make_legacy,
            || Err("no libpipewire".to_owned()),
        ) {
            Ok(_) => panic!("native-only must refuse on failure"),
            Err(err) => err,
        };
        assert!(err.contains("native-only"));
        assert!(err.contains("no libpipewire"));
    }

    #[test]
    fn native_selection_success_reports_the_native_id() {
        struct FakeNative;
        impl RoutingBackend for FakeNative {
            fn id(&self) -> &'static str {
                "native-pipewire"
            }
            fn describe(&self) -> String {
                "fake".into()
            }
            fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
                Ok(vec![])
            }
            fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
                Ok(vec![])
            }
            fn default_sink(&mut self) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
                Ok(vec![])
            }
            fn create_null(&mut self, _: &NullSpec) -> Result<String, String> {
                Err("unsupported".into())
            }
            fn create_loopback(&mut self, _: &LoopbackSpec) -> Result<String, String> {
                Err("unsupported".into())
            }
            fn create_combined(&mut self, _: &CombineSpec) -> Result<String, String> {
                Err("unsupported".into())
            }
            fn set_default_sink(&mut self, _: &str) -> Result<(), String> {
                Err("unsupported".into())
            }
            fn sink_volume_percent(&mut self, _: &str) -> Result<Option<u32>, String> {
                Ok(None)
            }
            fn set_sink_volume_percent(&mut self, _: &str, _: u32) -> Result<(), String> {
                Err("unsupported".into())
            }
            fn unload(&mut self, _: &str) -> Result<(), String> {
                Err("unsupported".into())
            }
        }
        let (backend, note) = select_backend(
            BackendMode::NativePreferred,
            FallbackPolicy::Once,
            make_legacy,
            || Ok(Box::new(FakeNative)),
        )
        .unwrap();
        assert_eq!(backend.id(), "native-pipewire");
        assert_eq!(note.chosen, "native-pipewire");
        assert!(note.fell_back_from.is_none());
    }

    // ---- the verified-commit edge cases (the review round of 2026-12) --

    #[test]
    fn a_failed_hold_rolls_back_the_branches_it_already_muted() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
        }
        // bt_null leaves the server graph BEFORE the hold: its mute
        // cannot be verified, the hold must fail — and asha_null (whose
        // mute DID land) must be UNMUTED again by the rollback.
        runner
            .0
            .lock()
            .unwrap()
            .sinks
            .retain(|(n, _)| n != "bt_null");
        let after_create = runner.command_count();
        let err = {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap_err()
        };
        assert!(
            err.contains("bt_null"),
            "the failure names the vanished sink: {err}"
        );
        let writes: Vec<String> = runner.commands()[after_create..]
            .iter()
            .filter(|c| c.starts_with("set-sink-mute"))
            .cloned()
            .collect();
        assert_eq!(
            writes,
            vec![
                "set-sink-mute asha_null 1".to_owned(),
                "set-sink-mute bt_null 1".to_owned(),
                // The round-4 rollback drives every possibly-muted
                // branch back open — and the drive itself first
                // OBSERVES: bt_null is PROVEN gone (a successful
                // listing without it), so it is skipped entirely (no
                // unverifiable write against a dead sink); asha_null
                // (whose mute landed) is unmuted, verified.
                "set-sink-mute asha_null 0".to_owned(),
            ],
            "the rollback un-mutes the landed branch, skips the proven-gone one: {writes:?}"
        );
        // Nothing committed: released (the rollback verified), generation unmoved.
        assert!(!table.lock().unwrap().held());
        assert_eq!(table.lock().unwrap().generation, 0);
        assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
        // And the landed mute really is undone.
        assert!(
            runner.sinks().iter().any(|(n, m)| n == "asha_null" && !m),
            "asha_null is unmuted after the rollback"
        );
    }

    #[test]
    fn a_release_skips_and_prunes_a_vanished_null_sink() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
        }
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap();
        }
        // bt_null vanishes while held (its loopback went with it).
        runner
            .0
            .lock()
            .unwrap()
            .sinks
            .retain(|(n, _)| n != "bt_null");
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        // The release SUCCEEDED: not held, the surviving branch unmuted.
        assert!(!table.lock().unwrap().held());
        assert!(
            runner.sinks().iter().any(|(n, m)| n == "asha_null" && !m),
            "the live branch is unmuted"
        );
        // The dead branch left the table: no sink that will never come
        // back keeps failing every later release.
        assert_eq!(table.lock().unwrap().branches().len(), 1);
        assert_eq!(table.lock().unwrap().branches()[0].source, "asha_null");
        // And a SECOND release is a clean no-op success (generation
        // advanced past the hold's).
        let gen = table.lock().unwrap().generation;
        let mut b = branch_backend(&mut runner, &table);
        assert!(b.routing_gate_release().unwrap() > gen);
    }

    #[test]
    fn a_branch_created_while_held_is_born_muted() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.routing_gate_hold().unwrap();
        }
        // A second route materializes while the gate is held.
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
        }
        // The new branch's null sink is muted AT CREATION (the gate's
        // own invariant), verified by the observed listing.
        assert!(
            runner.sinks().iter().any(|(n, m)| n == "bt_null" && *m),
            "the branch born under a held gate starts muted"
        );
        // The state snapshot reports it gated alongside the original.
        let mut b = branch_backend(&mut runner, &table);
        let snap = b.routing_gate_state().unwrap();
        assert_eq!(snap.branches.len(), 2);
        assert!(snap.branches.iter().all(|r| r.gated));
        // And a release unmutes BOTH (the born-held one included).
        b.routing_gate_release().unwrap();
        let opened: Vec<(String, bool)> = runner
            .sinks()
            .into_iter()
            .filter(|(n, _)| {
                table
                    .lock()
                    .unwrap()
                    .branches()
                    .iter()
                    .any(|b| &b.source == n)
            })
            .collect();
        assert!(
            opened.iter().all(|(_, m)| !m),
            "the release opens every branch, the born-held one included: {opened:?}"
        );
    }

    #[test]
    fn a_failed_hold_commits_nothing_not_even_the_generation() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
        }
        // EVERY sink vanishes: the hold fails on the only branch.
        runner.0.lock().unwrap().sinks.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            assert!(b.routing_gate_hold().is_err());
        }
        assert!(!table.lock().unwrap().held());
        assert_eq!(table.lock().unwrap().generation, 0);
        // The barrier's retry is not poisoned: the next hold attempt
        // runs fresh (and fails again cleanly if the sink is still
        // gone).
        {
            let mut b = branch_backend(&mut runner, &table);
            assert!(b.routing_gate_hold().is_err());
        }
        assert_eq!(table.lock().unwrap().generation, 0);
    }

    #[test]
    fn an_unreachable_audio_server_is_never_read_as_a_vanished_sink() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
        }
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap();
        }
        assert!(table.lock().unwrap().branches().len() == 1);
        // The audio server becomes UNREACHABLE (pactl fails / non-zero
        // exit): the release must NOT prune the branch — the sinks are
        // presumably still there and still muted — and must keep
        // `held=true` so the next release retries the unmute. The
        // pre-try_run shape read the failed listing as "the sink left
        // the graph", pruned the branch, and committed a release while
        // the null sink stayed muted forever.
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("list sinks".to_owned());
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("set-sink-mute".to_owned());
        {
            let mut b = branch_backend(&mut runner, &table);
            let err = b.routing_gate_release().unwrap_err();
            assert!(
                err.contains("unreachable"),
                "the failure names the unreachable server: {err}"
            );
        }
        // Round-4 honesty: the release failed AND its verified
        // rollback could not establish either state (every command and
        // listing fails) — the gate is DEGRADED, never silently
        // "held" (the unmuted-branch lie) nor "released" (the muted
        // lie). The branch is NOT pruned; the retry below re-verifies.
        assert_eq!(
            table.lock().unwrap().status(),
            GateStatus::Degraded,
            "an unreachable server degrades the gate instead of claiming a state"
        );
        assert_eq!(
            table.lock().unwrap().branches().len(),
            1,
            "the branch is NOT pruned on an unreachable server"
        );
        // The server comes back: the retry releases for real.
        runner.0.lock().unwrap().fail_prefixes.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        assert!(!table.lock().unwrap().held());
        assert!(
            runner.sinks().iter().any(|(n, m)| n == "asha_null" && !m),
            "the branch is unmuted after the server returns"
        );
    }

    #[test]
    fn a_failed_born_mute_aborts_the_branch_instead_of_opening_it() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.routing_gate_hold().unwrap();
        }
        // bt_null's mute REFUSES: the born-under-hold verification
        // fails. The branch must NOT come into existence as an open
        // route (the caller would raise it to 100% right after
        // create returns Ok).
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("set-sink-mute bt_null".to_owned());
        let err = {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap_err()
        };
        assert!(
            err.contains("held gate") && err.contains("bt_null"),
            "the error names the invariant and the sink: {err}"
        );
        // The branch was rolled back: not registered, nothing raised.
        assert_eq!(
            table.lock().unwrap().branches().len(),
            1,
            "only the original branch remains"
        );
        // The sink listing shows bt_null UNMUTED (the caller's 100%
        // raise never ran; the 0% creation backstop is the only reason
        // a born-held branch is ever silent, and this branch was never
        // allowed to be born).
        assert!(
            runner.sinks().iter().any(|(n, m)| n == "bt_null" && !m),
            "the refused branch is not muted-open or volume-raised"
        );
        // The gate itself is untouched: still held, the original
        // branch still muted, a release opens it.
        assert!(table.lock().unwrap().held());
        runner.0.lock().unwrap().fail_prefixes.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        assert!(!table.lock().unwrap().held());
    }

    /// THE gate-vs-create race, deterministically: the reviewer's
    /// interleaving — a create_loopback landing between the hold's
    /// branch snapshot and its commit — is recreated by parking the
    /// hold's mute (the shared-script pause hook) while a SECOND
    /// thread runs a create against the same shared table. The
    /// transaction lock (LegacyBranchTable::txn) serializes the two:
    /// the create cannot register mid-hold; it runs after the hold's
    /// commit and is born MUTED by the intent the hold published at
    /// its START. No interleaving leaves an un-muted branch under a
    /// committed hold. (No channel dance can PROVE the lock by
    /// breaking it — removing it turns this test into a deadlock, so
    /// the lock's presence is pinned by the deadock-free completion
    /// itself plus the invariant asserts below.)
    #[test]
    fn a_create_racing_the_holds_window_is_never_left_open() {
        let runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut setup_runner = runner.twin();
            let mut a = branch_backend(&mut setup_runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
        }
        // Park the HOLD's mute of asha_null; the main thread releases
        // it only after the racing create has been launched and has
        // had time to contend on the txn lock.
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        {
            let mut st = runner.0.lock().unwrap();
            st.pause_on_mute_of = Some("asha_null".to_owned());
            st.pause_gate = Some(go_rx);
        }
        let hold_table = Arc::clone(&table);
        let mut hold_runner = runner.twin();
        let hold = std::thread::spawn(move || {
            let mut b = branch_backend(&mut hold_runner, &hold_table);
            b.routing_gate_hold()
        });
        // Let the hold reach its parked mute (snapshot taken, intent
        // published, txn held).
        std::thread::sleep(std::time::Duration::from_millis(150));
        // The racing create from another thread: it BLOCKS on the txn
        // lock for as long as the hold is parked — which is exactly
        // the reviewer's window, closed by the lock.
        let create_table = Arc::clone(&table);
        let mut create_runner = runner.twin();
        let create = std::thread::spawn(move || {
            let mut c = branch_backend(&mut create_runner, &create_table);
            c.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .is_ok()
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        // Finish the hold; the create then takes the lock and runs.
        go_tx.send(()).expect("unpark the hold");
        let hold_gen = hold.join().expect("hold thread").expect("hold commits");
        let created = create.join().expect("create thread");
        assert!(created, "the racing create succeeded once serialized");
        assert_eq!(hold_gen, 1);
        // THE invariant: gate held, EVERY branch muted — the original
        // and the one that raced the hold's window.
        assert!(table.lock().unwrap().held());
        let branches = table.lock().unwrap().branches().to_vec();
        assert_eq!(branches.len(), 2, "both branches registered: {branches:?}");
        let branch_sinks: Vec<(String, bool)> = runner
            .sinks()
            .into_iter()
            .filter(|(n, _)| branches.iter().any(|b| &b.source == n))
            .collect();
        assert!(
            branch_sinks.iter().all(|(_, m)| *m),
            "every REGISTERED branch's null sink is muted (no open branch under a held gate): {:?}",
            branch_sinks
        );
        // The barrier's own state report agrees (observed mutes).
        let mut state_runner = runner.twin();
        let mut b = branch_backend(&mut state_runner, &table);
        let snap = b.routing_gate_state().unwrap();
        assert!(snap.branches.iter().all(|r| r.gated));
        // And a release opens every registered branch.
        b.routing_gate_release().unwrap();
        let open: Vec<(String, bool)> = runner
            .sinks()
            .into_iter()
            .filter(|(n, _)| branches.iter().any(|b| &b.source == n))
            .collect();
        assert!(open.iter().all(|(_, m)| !m));
    }

    /// The other half of the atomicity story: the create WINS the race
    /// (its transaction completes first), and the hold that follows
    /// must snapshot the NEW branch — muting it with the rest. This is
    /// the order that produced the reviewer's "held but one branch
    /// open" if the hold's snapshot were taken outside the
    /// transaction; with the lock it cannot be.
    #[test]
    fn a_hold_racing_a_completed_create_snapshots_it_into_the_mute() {
        let runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut setup_runner = runner.twin();
            let mut a = branch_backend(&mut setup_runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
        }
        // The create completes (its transaction closed)...
        {
            let mut other_runner = runner.twin();
            let mut c = branch_backend(&mut other_runner, &table);
            c.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
        }
        // ...then the hold runs: its snapshot must include bt_null.
        {
            let mut hold_runner = runner.twin();
            let mut b = branch_backend(&mut hold_runner, &table);
            b.routing_gate_hold().unwrap();
        }
        assert!(table.lock().unwrap().held());
        assert_eq!(table.lock().unwrap().branches().len(), 2);
        let muted_sinks: Vec<(String, bool)> = runner
            .sinks()
            .into_iter()
            .filter(|(n, _)| {
                table
                    .lock()
                    .unwrap()
                    .branches()
                    .iter()
                    .any(|b| &b.source == n)
            })
            .collect();
        assert!(
            muted_sinks.iter().all(|(_, m)| *m),
            "the late-created branch is muted with the rest: {:?}",
            muted_sinks
        );
    }

    /// [Round 4, N1] THE partial-release rollback: three branches
    /// held, the THIRD unmute fails — the two the release already
    /// opened must be RE-MUTED (verified) and the gate honestly Held
    /// again. The pre-round-4 shape returned the error and left A and
    /// B AUDIBLE under a gate claiming `held=true`.
    #[test]
    fn a_failed_release_re_mutes_the_branches_it_already_opened() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut setup = runner.twin();
            let mut a = branch_backend(&mut setup, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
            a.create_loopback(&spec("aux_null", "sink_aux", 20, None))
                .unwrap();
            a.routing_gate_hold().unwrap();
        }
        // The third branch's unmute REFUSES (the write lands on the
        // first two, the third fails outright).
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("set-sink-mute aux_null 0".to_owned());
        let err = {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap_err()
        };
        assert!(
            err.contains("release failed") && err.contains("rollback"),
            "the error reports the failure AND the rollback outcome: {err}"
        );
        assert!(
            err.contains("rollback verified") || err.contains("rollback could NOT be"),
            "{err}"
        );
        // The gate is HELD again — every branch muted (A and B by the
        // verified rollback, C because its unmute never landed).
        assert_eq!(table.lock().unwrap().status(), GateStatus::Held);
        let sinks = runner.sinks();
        for name in ["asha_null", "bt_null", "aux_null"] {
            assert!(
                sinks.iter().any(|(n, m)| n == name && *m),
                "{name} is muted after the failed release's rollback: {sinks:?}"
            );
        }
        // And the retry (the failure was transient) releases for real.
        runner.0.lock().unwrap().fail_prefixes.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
        assert!(runner.sinks().iter().all(|(_, m)| !m));
    }

    /// [Round 4, N1] The rollback itself cannot be verified (the
    /// server dies mid-rollback): the gate lands DEGRADED — never a
    /// silent "held" while branches may be open — and the next
    /// successful operation restores a committed state.
    #[test]
    fn an_unverifiable_release_rollback_degrades_the_gate_instead_of_lying() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut setup = runner.twin();
            let mut a = branch_backend(&mut setup, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
            a.routing_gate_hold().unwrap();
        }
        // The second branch's unmute fails AND the rollback's
        // re-observation fails too (the listing is gone): the rollback
        // cannot verify anything.
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("set-sink-mute bt_null 0".to_owned());
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("list sinks".to_owned());
        let err = {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap_err()
        };
        assert!(
            err.contains("rollback could NOT be"),
            "the error names the unverifiable rollback: {err}"
        );
        assert_eq!(
            table.lock().unwrap().status(),
            GateStatus::Degraded,
            "no silent 'held' while branches may be open"
        );
        // Recovery: the server returns; the next HOLD re-verifies
        // every branch and restores a committed state.
        runner.0.lock().unwrap().fail_prefixes.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap();
        }
        assert_eq!(table.lock().unwrap().status(), GateStatus::Held);
        let re_muted: Vec<(String, bool)> = runner
            .sinks()
            .into_iter()
            .filter(|(n, _)| {
                table
                    .lock()
                    .unwrap()
                    .branches()
                    .iter()
                    .any(|b| &b.source == n)
            })
            .collect();
        assert!(
            re_muted.iter().all(|(_, m)| *m),
            "the recovery hold re-mutes every registered branch: {re_muted:?}"
        );
    }

    /// [Round 4, N2] THE hold-rollback blind spot: branch C's mute
    /// WRITE lands, but the verification listing fails ONCE (the
    /// audio server blipped between the write and the read-back). The
    /// pre-round-4 shape treated C as "not muted" (it was in no
    /// rollback set) and left C MUTED FOREVER under a gate reporting
    /// Released. The round-4 rollback drives EVERY possibly-muted
    /// branch — C included — back open, verified.
    #[test]
    fn a_hold_failure_rolls_back_the_branch_whose_mute_landed_but_verify_blipped() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut setup = runner.twin();
            let mut a = branch_backend(&mut setup, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
            a.create_loopback(&spec("aux_null", "sink_aux", 20, None))
                .unwrap();
        }
        // The listing fails EXACTLY ONCE — the audio server blips on
        // the FIRST mute verification (asha_null's write has landed:
        // the scripted runner sets the mute state before the verify
        // listing runs, so the branch is muted but UNVERIFIED — the
        // reviewer's Problem B, on the first branch).
        runner.0.lock().unwrap().fail_once_list_sinks = true;
        let err = {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap_err()
        };
        let _ = err;
        // The exact failing verification is deterministic (the first
        // listing failure), so assert the OUTCOME contract: whatever
        // verification failed, every branch ends UNMUTED and the gate
        // reports Released (the rollback verified) — no branch left
        // muted under a released gate.
        let sinks = runner.sinks();
        for name in ["asha_null", "bt_null", "aux_null"] {
            assert!(
                sinks.iter().any(|(n, m)| n == name && !m),
                "{name} is unmuted after the failed hold's rollback: {sinks:?}"
            );
        }
        assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
        assert!(!table.lock().unwrap().held());
    }

    /// [Round 4, N2] The hold's rollback cannot be verified either
    /// (total outage mid-hold): Degraded — never a silent "released"
    /// while branches may be muted — and the next release restores a
    /// committed state.
    #[test]
    fn an_unverifiable_hold_rollback_degrades_the_gate_instead_of_lying() {
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut setup = runner.twin();
            let mut a = branch_backend(&mut setup, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
                .unwrap();
        }
        // Every listing fails: each mute VERIFY fails (writes land),
        // and the rollback's observations fail too.
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("list sinks".to_owned());
        let err = {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap_err()
        };
        assert!(
            err.contains("rollback could NOT be"),
            "the error names the unverifiable rollback: {err}"
        );
        assert_eq!(
            table.lock().unwrap().status(),
            GateStatus::Degraded,
            "no silent 'released' while branches may be muted"
        );
        // Recovery: the server returns; the next RELEASE re-verifies
        // every branch (unmuting whatever the failed hold muted) and
        // commits Released.
        runner.0.lock().unwrap().fail_prefixes.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
        assert!(runner.sinks().iter().all(|(_, m)| !m));
    }
    // ---- The TYPED mute-verification classification (the review's
    // finding: the legacy pactl `observed_mute` fallback must not
    // match error TEXT). The scripted BranchRunner stands in for
    // pactl (fake responses, injected failures — no real audio
    // server), exactly like the gate suites above. ----

    #[test]
    fn the_expected_fallback_condition_prunes_a_listed_absent_sink() {
        // A successful listing that does NOT name the sink is the ONE
        // evidence for "the sink left the graph" — the release's
        // vanished-branch prune. SinkNotListed is the typed shape.
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
        }
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap();
        }
        // The sink disappears from a SUCCESSFUL listing.
        runner
            .0
            .lock()
            .unwrap()
            .sinks
            .retain(|(n, _)| n != "asha_null");
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        // The branch was PRUNED (the typed SinkNotListed verdict —
        // never a text match): the table matches reality.
        assert_eq!(
            table.lock().unwrap().branches().len(),
            0,
            "the proven-gone branch is pruned"
        );
        assert!(!table.lock().unwrap().held());
    }

    #[test]
    fn an_unrelated_listing_failure_never_activates_the_prune() {
        // A FAILED listing (pactl missing / server unreachable /
        // non-zero exit) is NOT "the sink is gone" — the branch stays
        // and the gate degrades honestly. The pre-typing shape
        // matched error text; the typed shape cannot confuse the two.
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
        }
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_hold().unwrap();
        }
        // The listing FAILS (the unreachable-server shape).
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("list sinks".to_owned());
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("set-sink-mute".to_owned());
        {
            let mut b = branch_backend(&mut runner, &table);
            let err = b.routing_gate_release().unwrap_err();
            assert!(
                err.contains("unreachable"),
                "the failure names the unreachable server: {err}"
            );
        }
        // NOT pruned, and degraded (never a silent state).
        assert_eq!(
            table.lock().unwrap().branches().len(),
            1,
            "an unrelated failure does not activate the vanished-sink prune"
        );
        assert_eq!(table.lock().unwrap().status(), GateStatus::Degraded);
    }

    #[test]
    fn the_classification_is_by_variant_not_by_text() {
        // A DIFFERENT failure whose display text happens to contain
        // the old anchor phrase must NOT classify as SinkNotListed:
        // the prune decision matches the VARIANT. Proven by
        // constructing the typed values directly (a wording change in
        // Display can never reroute control flow).
        let listing = MuteVerifyError::ListingFailed {
            verb: "pactl list sinks failed hard: the sink is not in the server's listing (quote)"
                .to_owned(),
        };
        assert!(listing.to_string().contains("not in the server's listing"));
        assert!(!matches!(listing, MuteVerifyError::SinkNotListed { .. }));
        let disagreement = MuteVerifyError::Disagreement {
            sink: "sink that is not in the server's listing".to_owned(),
            asked: true,
            observed: false,
        };
        assert!(disagreement
            .to_string()
            .contains("not in the server's listing"));
        assert!(!matches!(
            disagreement,
            MuteVerifyError::SinkNotListed { .. }
        ));
        // The real verdict classifies by shape, not text.
        let gone = MuteVerifyError::SinkNotListed {
            sink: "asha_null".to_owned(),
        };
        assert!(matches!(gone, MuteVerifyError::SinkNotListed { .. }));
    }

    #[test]
    fn a_changed_error_message_cannot_change_the_classification() {
        // The Display wording is data for logs; the variant is the
        // contract. Rewrite every variant's text and the prune
        // decision is untouched (the mirror of the old bug: a
        // wording CHANGE in the unreachable-server error used to
        // silently break the not-prune guarantee).
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.routing_gate_hold().unwrap();
        }
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("list sinks".to_owned());
        runner
            .0
            .lock()
            .unwrap()
            .fail_prefixes
            .push("set-sink-mute".to_owned());
        {
            let mut b = branch_backend(&mut runner, &table);
            let err = b.routing_gate_release().unwrap_err();
            // Whatever the wording says, the branch was NOT pruned.
            assert_eq!(table.lock().unwrap().branches().len(), 1, "{err}");
        }
        // And the honest verdict on a proven-gone sink is unchanged
        // when the SINK ITSELF is absent from a successful listing.
        runner.0.lock().unwrap().fail_prefixes.clear();
        runner.0.lock().unwrap().sinks.clear();
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        assert_eq!(table.lock().unwrap().branches().len(), 0);
    }

    #[test]
    fn unexpected_listing_failures_keep_their_diagnostic_context() {
        // The typed ListingFailed carries WHICH verb failed; the
        // Display (the user-visible string the gate reports) keeps
        // the historical wording verbatim.
        let e = MuteVerifyError::ListingFailed {
            verb: "pactl list sinks".to_owned(),
        };
        assert_eq!(
            e.to_string(),
            "the audio server is unreachable: `pactl list sinks` failed"
        );
        let d = MuteVerifyError::Disagreement {
            sink: "asha_null".to_owned(),
            asked: true,
            observed: false,
        };
        assert_eq!(
            d.to_string(),
            "set-sink-mute on 'asha_null' did not land (asked mute, observed unmute)"
        );
        let g = MuteVerifyError::SinkNotListed {
            sink: "asha_null".to_owned(),
        };
        assert!(g
            .to_string()
            .starts_with("set-sink-mute on 'asha_null' is unverifiable: the sink is not in the"));
    }

    #[test]
    fn valid_mute_observations_preserve_the_existing_behavior() {
        // The happy path is untouched: a mute write that lands
        // verifies Ok; the observed listing answers Some(state).
        let mut runner = BranchRunner::new();
        let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
        {
            let mut a = branch_backend(&mut runner, &table);
            a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
                .unwrap();
            a.routing_gate_hold().unwrap();
        }
        assert!(
            runner.sinks().iter().any(|(n, m)| n == "asha_null" && *m),
            "the held gate muted the branch (the verified write)"
        );
        {
            let mut b = branch_backend(&mut runner, &table);
            let snap = b.routing_gate_state().unwrap();
            assert!(snap.branches.iter().all(|r| r.gated && r.present));
        }
        {
            let mut b = branch_backend(&mut runner, &table);
            b.routing_gate_release().unwrap();
        }
        assert!(
            runner.sinks().iter().all(|(_, m)| !m),
            "the release unmuted every branch (the verified read-back)"
        );
        assert!(!table.lock().unwrap().held());
    }
}
