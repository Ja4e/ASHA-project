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

/// The legacy `pactl` backend: wraps any [`PactlRunner`] and maps each
/// [`RoutingBackend`] operation onto the SAME argv the combiner issued
/// Before (wire-compatible — the scripted-runner tests keep
/// Asserting the exact command strings). Generic over the runner so
/// Tests can wrap `&mut ScriptedRunner` while production owns a
/// `SubprocessRunner` (or creates one per dual-side thread).
pub struct PactlBackend<R: PactlRunner> {
    runner: R,
    protocol: PactlProtocol,
}

impl<R: PactlRunner> PactlBackend<R> {
    pub fn new(runner: R, protocol: PactlProtocol) -> Self {
        PactlBackend { runner, protocol }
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
        parse_module_id(&out)
            .ok_or_else(|| "pactl load-module module-loopback returned no module id".to_owned())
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
        Ok(())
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
