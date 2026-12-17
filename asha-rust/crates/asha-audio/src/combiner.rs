// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pactl sink-topology state machine.
//!
//! Port of the control flow of `asha_manager/audio/combiner.py`
//! (`Sink`, `CombinedSink`, `AudioCombinerManager`) — the part that
//! Is POLICY: the lifecycle guards, the module bookkeeping, the
//! Start/stop ordering, the monitor's reconciliation decisions and
//! The latency application with its rollback/reconcile behavior.
//! Every pactl subprocess call sits behind the [`PactlRunner`] trait
//! (the narrow boundary): the Python implementation runs the real
//! `pactl` through the cached command layer; tests run a scripted
//! Runner. The wire arguments themselves (module names, parameter
//! Spellings, the quoting rules for `sink_properties`) are ported
//! Verbatim.
//!
//! Lock model (the Python's documented order, kept):
//! `loopback_lock -> state_lock`, never the reverse; each lock is
//! Also used singly. The monitor's per-iteration policy is a pure
//! Function ([`Combiner::monitor_decide`]) so it is testable without
//! A thread.
//!
//! What deliberately stays in the Python layer until the process
//! Migration: the default-sink save/restore, the zombie-module
//! Scanner (it greps `pactl list short modules` output — representable
//! Through the runner but its consumers are the Python lock manager),
//! And the threading wrappers. This crate provides the decisions and
//! The bookkeeping they drive.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::routing::{CombineSpec, LoopbackSpec, NullSpec, RoutingBackend, RoutingMode};

mod dual;
mod engine;

use dual::{wait_target_events, wait_target_poll};
pub use dual::{DualStartReport, DualStopReport, SideOutcome, SideReport, SideStopReport};

/// `sink_properties` argument carrying a description that may contain
/// Spaces. pactl joins module arguments with spaces and the server
/// Splits them again, so an unquoted "ASHA Null" failed on PulseAudio
/// And was cut to "ASHA" on PipeWire. The outer double quotes survive
/// The module-argument parser and the inner single quotes the
/// Property-list parser of both servers. (Topology settings forbid
/// Quotes and backslashes in descriptions.)
pub fn description_property(key: &str, description: &str) -> String {
    format!("sink_properties=\"{key}='{description}'\"")
}

/// Exact sink names (column 2) of a `pactl list short sinks` listing.
pub fn short_sink_names(output: &str) -> std::collections::BTreeSet<String> {
    output
        .split('\n')
        .filter_map(|line| line.split('\t').nth(1))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parse a `pactl load-module` reply into the module id.
pub fn parse_module_id(output: &str) -> Option<String> {
    // The Python's parse_pactl_module_id: the first integer in the
    // Reply text.
    let token = output
        .split(|c: char| !(c.is_ascii_digit()))
        .find(|t| !t.is_empty())?;
    Some(token.to_owned())
}

/// The pactl protocol snapshot (the argument spellings; the Python's
/// `PactlProtocolSettings`). All defaults as captured from the
/// Registry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct PactlProtocol {
    pub load_module: Vec<String>,
    pub unload_module: Vec<String>,
    pub module_null_sink: String,
    pub module_loopback: String,
    pub module_combine_sink: String,
    pub list_short_sinks: Vec<String>,
    pub list_short_modules: Vec<String>,
    pub get_sink_volume: Vec<String>,
    pub set_sink_volume: Vec<String>,
    /// The mute write verb (`set-sink-mute name 1|0`); empty disables
    /// the legacy routing gate (the hold/release calls then refuse).
    pub set_sink_mute: Vec<String>,
    pub get_default_sink: Vec<String>,
    pub set_default_sink: Vec<String>,
    pub volume_percent: String, // the regex source, kept as text
    pub volume_suffix: String,
    pub param_sink_name: String,
    pub param_description: String,
    pub param_source: String,
    pub param_sink: String,
    pub param_latency_msec: String,
    pub param_volume: String,
    pub param_channel_map: String,
    pub param_slaves: String,
    pub source_monitor_suffix: String,
}

impl Default for PactlProtocol {
    fn default() -> Self {
        let v = |s: &str| vec![s.to_owned()];
        PactlProtocol {
            load_module: v("load-module"),
            unload_module: v("unload-module"),
            module_null_sink: "module-null-sink".into(),
            module_loopback: "module-loopback".into(),
            module_combine_sink: "module-combine-sink".into(),
            list_short_sinks: vec!["list".into(), "short".into(), "sinks".into()],
            list_short_modules: vec!["list".into(), "short".into(), "modules".into()],
            get_sink_volume: v("get-sink-volume"),
            set_sink_volume: v("set-sink-volume"),
            set_sink_mute: v("set-sink-mute"),
            get_default_sink: vec!["get-default-sink".into()],
            set_default_sink: v("set-default-sink"),
            volume_percent: r"Volume:\s*front-left:\s*\d+\s*/\s*(\d+)".into(),
            volume_suffix: "%".into(),
            param_sink_name: "sink_name".into(),
            param_description: "device.description".into(),
            param_source: "source".into(),
            param_sink: "sink".into(),
            param_latency_msec: "latency_msec".into(),
            param_volume: "volume".into(),
            param_channel_map: "channel_map".into(),
            param_slaves: "slaves".into(),
            source_monitor_suffix: ".monitor".into(),
        }
    }
}

/// The audio topology (names, targets, channels; the Python's
/// `AudioTopologySettings` defaults).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Topology {
    pub sink1: String,
    pub target1: String,
    pub desc1: String,
    pub chan1: String,
    pub sink2: String,
    pub target2: String,
    pub desc2: String,
    pub chan2: String,
    pub comb: String,
    pub desc3: String,
    pub channel_map_left: String,
    pub channel_map_right: String,
    pub loopback_volume: String,
    /// Whether the combiner ROUTES the main audio through itself:
    /// a successful start moves the default sink to the combined
    /// sink (remembering the prior default for the restore on
    /// stop). `AUDIO.COMBINER_TAKE_DEFAULT`.
    pub take_default: bool,
}

impl Default for Topology {
    fn default() -> Self {
        Topology {
            sink1: "asha_null".into(),
            target1: "asha_sink".into(),
            desc1: "ASHA Null".into(),
            chan1: "both".into(),
            sink2: "bt_null".into(),
            target2: "bt_sink".into(),
            desc2: "BT Null".into(),
            chan2: "both".into(),
            comb: "combined_asha".into(),
            desc3: "Combined".into(),
            channel_map_left: "front-left,front-left".into(),
            channel_map_right: "front-right,front-right".into(),
            loopback_volume: String::new(),
            take_default: true,
        }
    }
}

/// The narrow pactl boundary: run one pactl command, return its
/// Stdout. Implementations: the real subprocess (the Python side's
/// Cached command layer) or a scripted runner in tests.: the
/// Combiner no longer consumes this directly — [`crate::routing::
/// PactlBackend`] adapts it to [`RoutingBackend`] — but the trait
/// Stays public (tests wrap `&mut ScriptedRunner` backends).
pub trait PactlRunner: Send {
    /// Run one pactl command, returning its stdout. The LEGACY shape:
    /// a command that could not run reads as "no output" — callers
    /// that must distinguish a FAILED command from an EMPTY answer
    /// use [`PactlRunner::try_run`] instead.
    fn run(&mut self, args: &[String]) -> String {
        self.try_run(args).unwrap_or_default()
    }
    /// Run one pactl command, distinguishing a FAILED execution
    /// (the program is missing, the child was killed on timeout, a
    /// non-zero exit — an UNAVAILABLE audio server) from a successful
    /// one (whose stdout may legitimately be empty or not contain the
    /// sink asked about). The gate's verified commits and its
    /// vanished-sink pruning REQUIRE this distinction: an unavailable
    /// listing must never be read as "the sink left the graph".
    #[allow(clippy::result_unit_err)] // the failure carries no detail: callers log their own context
    fn try_run(&mut self, args: &[String]) -> Result<String, ()>;
}

impl<R: PactlRunner> PactlRunner for &mut R {
    fn run(&mut self, args: &[String]) -> String {
        (**self).run(args)
    }
    fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
        (**self).try_run(args)
    }
}

/// The recorded bookkeeping side effects (what the Python lock
/// Manager tracks). The combiner appends here; the caller applies
/// Them to whatever registry owns the ids.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ModuleBookkeeping {
    pub module_ids: Vec<String>,
    pub loopback_ids: Vec<String>,
}

impl ModuleBookkeeping {
    fn add_module(&mut self, id: &str) {
        self.module_ids.push(id.to_owned());
    }
    fn remove_module(&mut self, id: &str) {
        self.module_ids.retain(|i| i != id);
    }
    fn add_loopback(&mut self, id: &str) {
        self.loopback_ids.push(id.to_owned());
    }
    fn remove_loopback(&mut self, id: &str) {
        self.loopback_ids.retain(|i| i != id);
    }
    ///: merge one side thread's scratch bookkeeping (dual
    /// Start/stop run per-side backends on separate threads).
    fn merge(&mut self, other: ModuleBookkeeping) {
        self.module_ids.extend(other.module_ids);
        self.loopback_ids.extend(other.loopback_ids);
    }
}

/// One null sink + its loopback (the Python `Sink`).
#[derive(Debug)]
pub struct Sink {
    pub name: String,
    pub target: String,
    pub desc: String,
    pub channel: String,
    pub latency: i64,
    pub module_id: Option<String>,
    pub loopback_id: Option<String>,
}

impl Sink {
    fn new(name: &str, target: &str, desc: &str, channel: &str, latency: i64) -> Self {
        Sink {
            name: name.to_owned(),
            target: target.to_owned(),
            desc: desc.to_owned(),
            channel: channel.to_owned(),
            latency,
            module_id: None,
            loopback_id: None,
        }
    }

    pub fn create_null(
        &mut self,
        backend: &mut dyn RoutingBackend,
        bookkeeping: &mut ModuleBookkeeping,
    ) -> Option<String> {
        if self.module_id.is_some() {
            return self.module_id.clone();
        }
        let spec = NullSpec {
            name: self.name.clone(),
            description: self.desc.clone(),
        };
        match backend.create_null(&spec) {
            Ok(mid) => {
                self.module_id = Some(mid.clone());
                bookkeeping.add_module(&mid);
                // The attach state: the null (the loopback's source)
                // starts at 0% — the side is not routed yet, nothing
                // can burst through a half-built topology. The
                // loopback's successful attach opens it to 100%.
                let _ = backend.set_sink_volume_percent(&self.name, 0);
                Some(mid)
            }
            Err(_) => None,
        }
    }

    pub fn create_loopback(
        &mut self,
        backend: &mut dyn RoutingBackend,
        topology: &Topology,
        bookkeeping: &mut ModuleBookkeeping,
    ) -> Option<String> {
        if let Some(old) = self.loopback_id.clone() {
            bookkeeping.remove_loopback(&old);
            let _ = backend.unload(&old);
        }
        let channel_map = if self.channel == "left" {
            Some(topology.channel_map_left.clone())
        } else if self.channel == "right" {
            Some(topology.channel_map_right.clone())
        } else {
            None
        };
        let spec = LoopbackSpec {
            // The null-sink name; the legacy backend appends the
            // Protocol's `.monitor` suffix, the native backend treats
            // It as the virtual routing side.
            source: self.name.clone(),
            sink: self.target.clone(),
            latency_msec: self.latency,
            // Empty LOOPBACK_VOLUME (the default) omits the argument:
            // PulseAudio's module-loopback and newer PipeWire reject an
            // Unknown 'volume' key.
            volume: if topology.loopback_volume.is_empty() {
                None
            } else {
                Some(topology.loopback_volume.clone())
            },
            channel_map,
        };
        match backend.create_loopback(&spec) {
            Ok(lid) => {
                self.loopback_id = Some(lid.clone());
                bookkeeping.add_loopback(&lid);
                // The side is ROUTED: the loopback's source (the null
                // sink) opens to 100% — the last side's attach is the
                // "all sorted" moment, so audio flows only through a
                // complete topology. The loopback TARGET's volume (the
                // user's output device) is never written.
                let _ = backend.set_sink_volume_percent(&self.name, 100);
                Some(lid)
            }
            Err(_) => None,
        }
    }

    pub fn cleanup_loopback(
        &mut self,
        backend: &mut dyn RoutingBackend,
        bookkeeping: &mut ModuleBookkeeping,
    ) {
        if let Some(lid) = self.loopback_id.clone() {
            bookkeeping.remove_loopback(&lid);
            let _ = backend.unload(&lid);
            self.loopback_id = None;
        }
    }

    pub fn cleanup(
        &mut self,
        backend: &mut dyn RoutingBackend,
        bookkeeping: &mut ModuleBookkeeping,
    ) {
        self.cleanup_loopback(backend, bookkeeping);
        if let Some(mid) = self.module_id.clone() {
            let _ = backend.unload(&mid);
            bookkeeping.remove_module(&mid);
            self.module_id = None;
        }
    }
}

pub(crate) fn extract_volume_percent(output: &str) -> Option<String> {
    // "Volume: front-left: 65536 / 100% / -0.00 dB" → "100"
    for line in output.lines() {
        if let Some(rest) = line.split_once("front-left:") {
            let rest = rest.1.trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}

/// The combined sink (the Python `CombinedSink`).
#[derive(Debug)]
pub struct CombinedSink {
    pub name: String,
    pub slaves: Vec<String>,
    pub desc: String,
    pub module_id: Option<String>,
}

impl CombinedSink {
    fn new(name: &str, slaves: Vec<String>, desc: &str) -> Self {
        CombinedSink {
            name: name.to_owned(),
            slaves,
            desc: desc.to_owned(),
            module_id: None,
        }
    }

    pub fn create(
        &mut self,
        backend: &mut dyn RoutingBackend,
        bookkeeping: &mut ModuleBookkeeping,
    ) -> Option<String> {
        let spec = CombineSpec {
            name: self.name.clone(),
            slaves: self.slaves.clone(),
            description: self.desc.clone(),
        };
        match backend.create_combined(&spec) {
            Ok(mid) => {
                self.module_id = Some(mid.clone());
                bookkeeping.add_module(&mid);
                Some(mid)
            }
            Err(_) => None,
        }
    }

    pub fn update_slaves(
        &mut self,
        slaves: Vec<String>,
        backend: &mut dyn RoutingBackend,
        bookkeeping: &mut ModuleBookkeeping,
    ) {
        self.slaves = slaves;
        if let Some(mid) = self.module_id.clone() {
            let _ = backend.unload(&mid);
            bookkeeping.remove_module(&mid);
            self.module_id = None;
        }
        self.create(backend, bookkeeping);
    }

    pub fn cleanup(
        &mut self,
        backend: &mut dyn RoutingBackend,
        bookkeeping: &mut ModuleBookkeeping,
    ) {
        if let Some(mid) = self.module_id.clone() {
            let _ = backend.unload(&mid);
            bookkeeping.remove_module(&mid);
            self.module_id = None;
        }
    }
}

/// The monitor's per-iteration decision (a pure function of the
/// Observed sink set and the current loopback state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorDecision {
    pub create_sink1_loopback: bool,
    pub create_sink2_loopback: bool,
    /// The combined sink's new slave list (Some = update needed).
    pub update_slaves: Option<Vec<String>>,
}

/// The combiner state machine (the Python `AudioCombinerManager`'s
/// Policy core). Mutation takes `&mut self`: the integration point
/// Owns the serialization (a single owner, exactly the Python's
/// Documented single-lock discipline); the atomic shutdown/abort
/// Signals stay atomic so a shutdown observer on another thread can
/// Always set them.
pub struct Combiner {
    pub sink1: Sink,
    pub sink2: Sink,
    pub comb: CombinedSink,
    pub protocol: PactlProtocol,
    /// How many shared output branches the topology materializes at
    /// the next start (1 = one shared output — side 1's branch only,
    /// the combined sink slaves list is side 1 alone; 2 = the dual
    /// topology, the historical default). `AUDIO.SHARING_COUNT` —
    /// read by the APPLICATION at each combiner start (the recovery
    /// lifecycle owns the transition; a running topology is never
    /// torn down mid-stream for a spinner change).
    pub sharing_count: u32,
    topology: Topology,
    pub bookkeeping: ModuleBookkeeping,
    running: bool,
    starting: bool,
    stopping: bool,
    lat1: i64,
    lat2: i64,
    /// Sinks whose authoritative restoration is still pending after a
    /// Rejected latency application (the Python's
    /// `_latency_reconcile_pending`).
    latency_reconcile_pending: std::collections::BTreeSet<usize>,
    /// The process-terminal shutdown signal (begin_shutdown); never
    /// Cleared once set.
    shutdown_pending: AtomicBool,
    /// The default sink observed BEFORE the topology took it over:
    /// stop restores it, so the session's default never points at an
    /// unloaded combined sink after the combiner goes away.
    prior_default: Option<String>,
    /// The abort signal for an in-flight start's sink-wait poll.
    start_abort: AtomicBool,
}

/// Why a start attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOutcome {
    Running,
    AlreadyRunning,
    RefusedShutdownPending,
    TargetMissing,
    ModuleCreationFailed,
    AbortedDuringStart,
}

impl Topology {
    ///: apply the audio routing mode to the per-side
    /// Channel selection. `Legacy` keeps the configured chan1/chan2
    /// Values; `Combined` routes both channels on both sides;
    /// `Separate` routes the LEFT channel to side A (target 1) and
    /// The RIGHT channel to side B (target 2) through the existing
    /// Channel_map mechanism — independent of the ASHA G.722 codec
    /// (this layer never encodes anything).
    pub fn with_routing_mode(&mut self, mode: RoutingMode) {
        match mode {
            RoutingMode::Legacy => {}
            RoutingMode::Combined => {
                self.chan1 = "both".into();
                self.chan2 = "both".into();
            }
            RoutingMode::Separate => {
                self.chan1 = "left".into();
                self.chan2 = "right".into();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CombinerHealth {
    pub running: bool,
    pub starting: bool,
    pub stopping: bool,
    pub combined_sink_loaded: bool,
}

/// The outcome of an accepted latency application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyApplication {
    /// Nothing to do (the no-op persistence gate).
    NoOp,
    /// A pending reconciliation applied the authoritative values.
    Reconciled((i64, i64)),
    /// New latencies applied and committed.
    Applied((i64, i64)),
}

/// The outcome of a rejected latency application: the sinks were
/// Restored to the AUTHORITATIVE old values; `restoration_pending`
/// Lists sinks whose restoration itself failed (the monitor retries
/// Those).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatencyRejection {
    pub requested: (i64, i64),
    pub authoritative: (i64, i64),
    pub failed_index: usize,
    pub restoration_pending: Vec<usize>,
}

// ------------------------------------------------------- the production runner

/// The production [`PactlRunner`]: spawn the real `pactl` binary and
/// capture stdout. Each call is bounded (default 30 s; a timed-out
/// child is killed and reaped and the call answers `Err(())` — a
/// load-module then yields no module id, exactly like a failed pactl),
/// so a hung pactl can never pin the combiner's lock indefinitely.
/// Stdout is drained concurrently while the child runs and bounded to
/// 1 MiB; truncation or a stream that has not reached EOF when the
/// post-exit drain deadline expires is treated as a failed command,
/// never as a silently shortened listing.
///
/// This is the Phase-10 production wiring: the Rust combiner owns the
/// Module lifecycle, and the commands it issues execute here — the
/// Python cached-command layer no longer executes combiner lifecycle
/// Commands (it still serves the zombie scanner and the default-sink
/// Save/restore, which are not combiner lifecycle operations).
pub struct SubprocessRunner {
    program: String,
    timeout: std::time::Duration,
}

impl SubprocessRunner {
    pub fn new(program: impl Into<String>) -> Self {
        SubprocessRunner {
            program: program.into(),
            // [Task 10-C justification] The routed-graph negotiation
            // timeout: a full re-link of N sinks on a busy system can
            // legally take seconds; 30 s is the shipped upper bound
            // before the attempt is abandoned and retried by the
            // event-driven recovery path (never a poll). Production
            // value, not a test deadline.
            timeout: std::time::Duration::from_secs(30),
        }
    }

    pub fn with_timeout(program: impl Into<String>, timeout: std::time::Duration) -> Self {
        SubprocessRunner {
            program: program.into(),
            timeout,
        }
    }
}

impl PactlRunner for SubprocessRunner {
    #[allow(clippy::result_unit_err)]
    fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
        let mut command = std::process::Command::new(&self.program);
        command
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .stdin(std::process::Stdio::null());
        match asha_core::subprocess::run_command_bounded(
            &mut command,
            self.timeout,
            asha_core::subprocess::DEFAULT_CAPTURE_LIMIT,
        ) {
            Ok(out) if out.status.success() && !out.stdout.truncated && !out.stdout.incomplete => {
                // Preserve read_to_string's old invalid-UTF-8 result:
                // an invalid stream yielded an empty string.
                Ok(String::from_utf8(out.stdout.bytes).unwrap_or_default())
            }
            Ok(_) | Err(_) => Err(()),
        }
    }
}
