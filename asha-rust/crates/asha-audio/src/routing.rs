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
#[derive(Debug, Default)]
pub struct LegacyBranchTable {
    branches: Vec<LegacyBranch>,
    generation: u64,
    /// Whether the routing gate is currently held — the INTENDED
    /// state the hold/release calls set; [`RoutingBackend::routing_gate_state`]
    /// reports the OBSERVED per-branch mute state from the server.
    held: bool,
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

    /// Whether the gate is held.
    pub fn held(&self) -> bool {
        self.held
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

impl<R: PactlRunner> PactlBackend<R> {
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

    /// One sink's OBSERVED state from the full listing: `Some((present,
    /// muted))` for a listed sink, `None` when it is not in the graph.
    /// The parse walks `Name:`/`Mute:` lines the same way
    /// [`RoutingBackend::describe_sinks`] walks `Name:`/`Description:`.
    fn observed_mute(&mut self, name: &str) -> Result<Option<bool>, String> {
        let out = self.runner.run(&self.list_sinks_full_argv());
        if out.is_empty() {
            return Ok(None);
        }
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
                let mut table = self.branches.lock().unwrap();
                table.branches.retain(|b| b.loopback_id != lid);
                table.branches.push(LegacyBranch {
                    source: spec.source.clone(),
                    target: spec.sink.clone(),
                    latency_msec: spec.latency_msec,
                    volume: spec.volume.clone(),
                    channel_map: spec.channel_map.clone(),
                    loopback_id: lid.clone(),
                });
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
    /// never stomps a user attenuation).
    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        let branches: Vec<LegacyBranch> = self.branches.lock().unwrap().branches.clone();
        for branch in &branches {
            self.mute_sink(&branch.source, true)?;
        }
        let mut table = self.branches.lock().unwrap();
        table.generation += 1;
        table.held = true;
        Ok(table.generation)
    }

    /// RELEASE: unmute every branch's null sink — the route's gain is
    /// whatever the software volume last left it at.
    fn routing_gate_release(&mut self) -> Result<u64, String> {
        let branches: Vec<LegacyBranch> = self.branches.lock().unwrap().branches.clone();
        for branch in &branches {
            self.mute_sink(&branch.source, false)?;
        }
        let mut table = self.branches.lock().unwrap();
        table.generation += 1;
        table.held = false;
        Ok(table.generation)
    }

    /// The observed branch state: `present` = the null sink is in the
    /// server graph, `streaming` = the route is registered (the
    /// loopback exists — the legacy stream), `gated` = the null
    /// sink's OBSERVED mute flag. The frame counters stay 0 — pactl
    /// has no per-route counters.
    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        let branches: Vec<LegacyBranch> = self.branches.lock().unwrap().branches.clone();
        let generation = self.branches.lock().unwrap().generation;
        let mut reports = Vec::with_capacity(branches.len());
        for branch in &branches {
            // One listing read answers both: None = the null sink is
            // gone (not present), Some(muted) = present + the gate's
            // observed state.
            let observed = self.observed_mute(&branch.source)?;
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
        let branches: Vec<LegacyBranch> = self.branches.lock().unwrap().branches.clone();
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
            let table = self.branches.lock().unwrap();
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
    struct BranchRunner {
        commands: Vec<String>,
        sinks: Vec<(String, bool)>,
        next_id: u32,
    }

    impl BranchRunner {
        fn new() -> Self {
            BranchRunner {
                commands: Vec::new(),
                sinks: vec![
                    ("asha_null".to_owned(), false),
                    ("bt_null".to_owned(), false),
                ],
                next_id: 1,
            }
        }
    }

    impl PactlRunner for BranchRunner {
        fn run(&mut self, args: &[String]) -> String {
            let line = args.join(" ");
            self.commands.push(line.clone());
            if line == "list sinks" {
                let mut out = String::new();
                for (index, (name, muted)) in self.sinks.iter().enumerate() {
                    out.push_str(&format!(
                        "Sink #{index}\n\tState: RUNNING\n\tName: {name}\n\t\
                         Description: {name} desc\n\tMute: {}\n\t\
                         Volume: front-left: 65536 / 100% / -0.00 dB, \
                         front-right: 65536 / 100% / -0.00 dB\n",
                        if *muted { "yes" } else { "no" }
                    ));
                }
                return out;
            }
            if line.starts_with("set-sink-mute") {
                let name = args.get(1).cloned().unwrap_or_default();
                let muted = args.get(2).is_some_and(|v| v == "1");
                if let Some(entry) = self.sinks.iter_mut().find(|(n, _)| *n == name) {
                    entry.1 = muted;
                }
                return String::new();
            }
            if line.starts_with("load-module") {
                let id = self.next_id;
                self.next_id += 1;
                return format!("Module \"{id}\" loaded.");
            }
            if line.starts_with("get-sink-volume") {
                return "Volume: front-left: 65536 / 100% / -0.00 dB".into();
            }
            String::new()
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
        let after_create = runner.commands.len();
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
        let gate_writes: Vec<String> = runner.commands[after_create..]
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
        let writes: Vec<&String> = runner
            .commands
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
            .commands
            .iter()
            .any(|c| c == "set-sink-volume asha_null 79%"));
        // No live branches: a NO-OP, never a refusal (a refusal would
        // send the controller down the legacy sink-volume fallback,
        // which writes the combined sink on every slider move).
        let empty = Arc::new(Mutex::new(LegacyBranchTable::default()));
        let before = runner.commands.len();
        {
            let mut b = branch_backend(&mut runner, &empty);
            b.set_branch_volume(0.8).unwrap();
        }
        assert_eq!(
            runner.commands.len(),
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
        assert!(runner.commands.iter().any(|c| c == "unload-module 1"));
        assert!(runner.commands.iter().any(|c| c.contains(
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
            .commands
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
        let before = runner.commands.len();
        {
            let mut b = branch_backend(&mut runner, &table);
            assert_eq!(b.routing_gate_hold().unwrap(), 1);
            assert_eq!(b.routing_gate_release().unwrap(), 2);
        }
        assert!(!runner.commands[before..]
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
}
