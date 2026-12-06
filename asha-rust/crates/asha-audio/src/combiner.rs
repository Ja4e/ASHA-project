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

impl Combiner {
    /// `(lat1, lat2)` are the validated initial latencies
    /// (AUDIO.LAT1 / AUDIO.LAT2; the Python validates range and
    /// Non-negative before here).
    pub fn new(topology: Topology, protocol: PactlProtocol, lat1: i64, lat2: i64) -> Self {
        // sharing_count defaults to the dual topology: every existing
        // caller keeps byte-identical behavior until the application
        // explicitly arms a single-output topology.
        let sharing_count = 2;
        let sink1 = Sink::new(
            &topology.sink1,
            &topology.target1,
            &topology.desc1,
            &topology.chan1,
            lat1,
        );
        let sink2 = Sink::new(
            &topology.sink2,
            &topology.target2,
            &topology.desc2,
            &topology.chan2,
            lat2,
        );
        let comb = CombinedSink::new(
            &topology.comb,
            vec![sink1.name.clone(), sink2.name.clone()],
            &topology.desc3,
        );
        Combiner {
            sharing_count,
            sink1,
            sink2,
            comb,
            protocol,
            topology,
            bookkeeping: ModuleBookkeeping::default(),
            running: false,
            starting: false,
            stopping: false,
            lat1,
            lat2,
            latency_reconcile_pending: Default::default(),
            shutdown_pending: AtomicBool::new(false),
            start_abort: AtomicBool::new(false),
            prior_default: None,
        }
    }

    pub fn latencies(&self) -> (i64, i64) {
        (self.lat1, self.lat2)
    }

    pub fn is_running(&self) -> bool {
        self.running || self.starting
    }

    pub fn health(&self) -> CombinerHealth {
        CombinerHealth {
            running: self.running,
            starting: self.starting,
            stopping: self.stopping,
            combined_sink_loaded: self.comb.module_id.is_some(),
        }
    }

    /// The process-terminal shutdown signal (idempotent, never
    /// Cleared): any queued or in-flight start refuses to run.
    pub fn begin_shutdown(&self) {
        self.shutdown_pending.store(true, Ordering::SeqCst);
        self.start_abort.store(true, Ordering::SeqCst);
    }

    /// The wait-for-target poll (bounded; aborts on stop/shutdown).
    pub fn wait_target(
        &self,
        backend: &mut dyn RoutingBackend,
        target: &str,
        timeout: f64,
        poll_interval: f64,
        sleep: impl Fn(f64),
    ) -> bool {
        wait_target_poll(
            backend,
            target,
            timeout,
            poll_interval,
            &self.start_abort,
            &sleep,
        )
    }

    ///: the event-driven target wait. The subscription is
    /// Live BEFORE this runs (the caller started it), so the ordering
    /// Is subscribe -> snapshot -> wait: conditions already satisfied
    /// Are caught by the snapshot; later ones arrive as events and
    /// Each relevant event triggers an authoritative re-read (a
    /// Queued burst is coalesced into ONE re-read). The abort slice
    /// Keeps the legacy `poll_interval` cancellation latency (a
    /// Futex-grade wait, not a CPU spin) while the pactl
    /// Spawn-per-tick is gone: a spawn happens on the snapshot, on
    /// Relevant events and on the 2 s missed-event re-verify.
    pub fn wait_target_with_events(
        &self,
        backend: &mut dyn RoutingBackend,
        target: &str,
        timeout: f64,
        poll_interval: f64,
        events: &dyn crate::pulse_subscribe::PulseEventSource,
    ) -> bool {
        wait_target_events(
            backend,
            target,
            timeout,
            poll_interval,
            events,
            &self.start_abort,
        )
    }

    /// Zombie reconciliation: unload topology modules left
    /// Behind by a dead manager — foreign module-loopback /
    /// Module-combine-sink / module-null-sink entries whose arguments
    /// Reference OUR sink names but whose index is not in our
    /// Bookkeeping (the Python scanner's grep semantics). Returns the
    /// Number of zombies reaped.
    pub fn reconcile_foreign_modules(&mut self, backend: &mut dyn RoutingBackend) -> usize {
        let modules = match backend.list_modules() {
            Ok(modules) => modules,
            Err(_) => return 0,
        };
        let mut owned = std::collections::BTreeSet::new();
        for id in self
            .bookkeeping
            .module_ids
            .iter()
            .chain(self.bookkeeping.loopback_ids.iter())
            .chain(self.sink1.module_id.iter())
            .chain(self.sink1.loopback_id.iter())
            .chain(self.sink2.module_id.iter())
            .chain(self.sink2.loopback_id.iter())
            .chain(self.comb.module_id.iter())
        {
            owned.insert(id.clone());
        }
        // The topology's own names: the null sinks, the combined sink
        // And the targets the loopbacks point at.
        let markers = [
            self.topology.sink1.clone(),
            self.topology.sink2.clone(),
            self.topology.comb.clone(),
            self.topology.target1.clone(),
            self.topology.target2.clone(),
        ];
        // The module names are the PROTOCOL's (registered spellings),
        // So a customized MODULE_LOOPBACK is still recognized.
        let topology_modules = [
            self.protocol.module_loopback.as_str(),
            self.protocol.module_combine_sink.as_str(),
            self.protocol.module_null_sink.as_str(),
        ];
        let mut zombies = 0;
        for module in modules {
            let is_topology_module = topology_modules.contains(&module.name.as_str())
                && markers
                    .iter()
                    .any(|m| !m.is_empty() && module.argument.contains(m.as_str()));
            if is_topology_module && !module.id.is_empty() && !owned.contains(&module.id) {
                let _ = backend.unload(&module.id);
                zombies += 1;
            }
        }
        zombies
    }

    ///: the audio server restarted — every server-side
    /// Module this combiner tracked is GONE. Drop the bookkeeping
    /// WITHOUT issuing unloads (there is nothing to unload on a fresh
    /// Server) and leave the state ready for a fresh start; the app
    /// Re-runs the combiner start on the next (event-triggered)
    /// Opportunity. `stopping` deliberately persists (the Python
    /// Contract clears it only at the top of start).
    pub fn reset_server_state(&mut self) {
        // The remembered prior default died with the server; the next
        // take re-observes it.
        self.prior_default = None;
        self.bookkeeping.module_ids.clear();
        self.bookkeeping.loopback_ids.clear();
        self.sink1.module_id = None;
        self.sink1.loopback_id = None;
        self.sink2.module_id = None;
        self.sink2.loopback_id = None;
        self.comb.module_id = None;
        self.running = false;
        self.starting = false;
    }

    /// The full start sequence (the Python start's control flow,
    /// Including the stop-during-start re-check inside the final
    /// Transition) — the LEGACY form: the target wait polls.
    /// Keeps it as the documented fallback when no subscription is
    /// Available (pactl missing, server down).
    pub fn start(
        &mut self,
        backend: &mut dyn RoutingBackend,
        wait_timeout: f64,
        poll_interval: f64,
        sleep: impl Fn(f64),
    ) -> StartOutcome {
        self.start_opt(backend, wait_timeout, poll_interval, None, &sleep)
    }

    ///: the event-driven start — the target waits ride a live
    /// `pactl subscribe` subscription (subscribe -> snapshot ->
    /// Event wait); every other step is byte-identical to [`start`].
    pub fn start_with_events(
        &mut self,
        backend: &mut dyn RoutingBackend,
        wait_timeout: f64,
        poll_interval: f64,
        events: &dyn crate::pulse_subscribe::PulseEventSource,
        sleep: impl Fn(f64),
    ) -> StartOutcome {
        self.start_opt(backend, wait_timeout, poll_interval, Some(events), &sleep)
    }

    fn start_opt(
        &mut self,
        backend: &mut dyn RoutingBackend,
        wait_timeout: f64,
        poll_interval: f64,
        events: Option<&dyn crate::pulse_subscribe::PulseEventSource>,
        sleep: &dyn Fn(f64),
    ) -> StartOutcome {
        if self.running || self.starting {
            // Routine, expected: the post-connect tail deliberately
            // Submits a second audio-start check.
            return StartOutcome::AlreadyRunning;
        }
        if self.shutdown_pending.load(Ordering::SeqCst) {
            return StartOutcome::RefusedShutdownPending;
        }
        self.stopping = false;
        self.start_abort.store(false, Ordering::SeqCst);
        self.starting = true;
        let finish = |me: &mut Self, outcome: StartOutcome, running: bool| -> StartOutcome {
            me.starting = false;
            me.running = running;
            outcome
        };
        // Start-side cleanup of every owned module (the Python runs
        // This under _loopback_lock; here the single backend
        // Serializes the pactl calls the same way).
        self.cleanup_owned_modules(backend);
        let target1 = self.sink1.target.clone();
        let ok1 = match events {
            Some(src) => {
                self.wait_target_with_events(backend, &target1, wait_timeout, poll_interval, src)
            }
            None => self.wait_target(backend, &target1, wait_timeout, poll_interval, sleep),
        };
        if !ok1 {
            return finish(self, StartOutcome::TargetMissing, false);
        }
        // The BT target is waited for but its absence only logs —
        // and is not waited for at all in a single-output topology
        // (side 2's branch will not be created).
        if self.sharing_count > 1 {
            let target2 = self.sink2.target.clone();
            let _ = match events {
                Some(src) => self.wait_target_with_events(
                    backend,
                    &target2,
                    wait_timeout,
                    poll_interval,
                    src,
                ),
                None => self.wait_target(backend, &target2, wait_timeout, poll_interval, sleep),
            };
        }

        if self
            .sink1
            .create_null(backend, &mut self.bookkeeping)
            .is_none()
        {
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        // The single-output topology materializes side 1's branch
        // only; the dual topology creates side 2's null too. The
        // combiner's slaves list follows the topology so the combined
        // sink never references a branch that was not created.
        if self.sharing_count > 1
            && self
                .sink2
                .create_null(backend, &mut self.bookkeeping)
                .is_none()
        {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        self.comb.slaves = if self.sharing_count > 1 {
            vec![self.sink1.name.clone(), self.sink2.name.clone()]
        } else {
            vec![self.sink1.name.clone()]
        };
        if self
            .sink1
            .create_loopback(backend, &self.topology, &mut self.bookkeeping)
            .is_none()
        {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            self.sink2.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        if self.sharing_count > 1
            && self
                .sink2
                .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                .is_none()
        {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            self.sink2.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        if self.comb.create(backend, &mut self.bookkeeping).is_none() {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            self.sink2.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }

        // Refuse to transition to running if a stop or a
        // Process-terminal shutdown began while we were creating
        // Modules above.
        if self.stopping || self.shutdown_pending.load(Ordering::SeqCst) {
            self.cleanup_owned_modules(backend);
            self.stopping = false;
            self.starting = false;
            self.running = false;
            return StartOutcome::AbortedDuringStart;
        }
        self.starting = false;
        // The topology is complete ("all sorted"): route the main
        // audio through it.
        self.take_default(backend);
        self.running = true;
        StartOutcome::Running
    }

    fn cleanup_owned_modules(&mut self, backend: &mut dyn RoutingBackend) {
        let known = self.bookkeeping.module_ids.clone();
        for mid in known {
            let _ = backend.unload(&mid);
        }
        self.bookkeeping.module_ids.clear();
        self.bookkeeping.loopback_ids.clear();
        self.sink1.module_id = None;
        self.sink1.loopback_id = None;
        self.sink2.module_id = None;
        self.sink2.loopback_id = None;
        self.comb.module_id = None;
    }

    /// The number of shared output branches the backend ACTUALLY
    /// materialized right now (an established loopback per side).
    /// This is the topology's LIVE truth — not the configured count:
    /// the application reports it as the ACTIVE sharing count and
    /// derives the pending state from the difference.
    pub fn active_shared_outputs(&self) -> u32 {
        u32::from(self.sink1.loopback_id.is_some()) + u32::from(self.sink2.loopback_id.is_some())
    }

    /// The monitor's one-iteration decision: which loopbacks need
    /// (re)creating given the currently visible sinks, and the
    /// Combined sink's resulting slave list.
    pub fn monitor_decide(
        &self,
        visible_sinks: &std::collections::BTreeSet<String>,
    ) -> MonitorDecision {
        if self.stopping {
            return MonitorDecision {
                create_sink1_loopback: false,
                create_sink2_loopback: false,
                update_slaves: None,
            };
        }
        let need1 = visible_sinks.contains(&self.sink1.target) && self.sink1.loopback_id.is_none();
        // A single-output topology never (re)creates side 2's branch:
        // the configured count is honored at every materialization.
        let need2 = self.sharing_count > 1
            && visible_sinks.contains(&self.sink2.target)
            && self.sink2.loopback_id.is_none();
        if need1 || need2 {
            let sink1_live = self.sink1.loopback_id.is_some() || need1;
            let sink2_live = self.sink2.loopback_id.is_some() || need2;
            let slaves = match (sink1_live, sink2_live) {
                (true, true) => Some(vec![self.sink1.name.clone(), self.sink2.name.clone()]),
                (true, false) => Some(vec![self.sink1.name.clone()]),
                (false, true) => Some(vec![self.sink2.name.clone()]),
                (false, false) => None,
            };
            return MonitorDecision {
                create_sink1_loopback: need1,
                create_sink2_loopback: need2,
                update_slaves: slaves,
            };
        }
        MonitorDecision {
            create_sink1_loopback: false,
            create_sink2_loopback: false,
            update_slaves: None,
        }
    }

    /// Apply one monitor decision (called by the monitor loop under
    /// The loopback lock in the Python; the backend serializes here).
    pub fn monitor_apply(&mut self, decision: &MonitorDecision, backend: &mut dyn RoutingBackend) {
        if self.stopping {
            return;
        }
        if decision.create_sink1_loopback && self.sink1.loopback_id.is_none() {
            self.sink1
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
        if decision.create_sink2_loopback && self.sink2.loopback_id.is_none() {
            self.sink2
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
        if !self.stopping {
            if let Some(slaves) = &decision.update_slaves {
                self.comb
                    .update_slaves(slaves.clone(), backend, &mut self.bookkeeping);
            }
        }
    }

    /// The latency application with its rollback/reconcile behavior
    /// (the Python set_latencies' control flow). Returns
    /// `Ok(applied)` or `Err(rejected)`; on rejection the sinks are
    /// Restored to the AUTHORITATIVE old values before any recovery
    /// Attempt, and a failed restoration stays pending for the
    /// Monitor to reconcile later.
    pub fn set_latencies(
        &mut self,
        lat1: i64,
        lat2: i64,
        backend: &mut dyn RoutingBackend,
    ) -> Result<LatencyApplication, LatencyRejection> {
        let old = (self.lat1, self.lat2);
        let unchanged = old == (lat1, lat2);
        let pending = self.latency_reconcile_pending.clone();
        let targets_match = self.sink1.latency == old.0 && self.sink2.latency == old.1;
        if unchanged && pending.is_empty() && targets_match {
            return Ok(LatencyApplication::NoOp);
        }
        let mut attempted = std::collections::BTreeSet::new();
        self.sink1.latency = lat1;
        self.sink2.latency = lat2;
        let mut failed_index = None;
        for index in 0..2usize {
            let live = if index == 0 {
                self.sink1.loopback_id.is_some()
            } else {
                self.sink2.loopback_id.is_some()
            };
            if live || pending.contains(&index) {
                attempted.insert(index);
                if index == 0 {
                    self.sink1.cleanup_loopback(backend, &mut self.bookkeeping);
                    if self
                        .sink1
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                        .is_none()
                    {
                        failed_index = Some(index);
                        break;
                    }
                } else {
                    self.sink2.cleanup_loopback(backend, &mut self.bookkeeping);
                    if self
                        .sink2
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                        .is_none()
                    {
                        failed_index = Some(index);
                        break;
                    }
                }
            }
        }
        if let Some(failed_index) = failed_index {
            // Restore desired state BEFORE any recovery operation:
            // Even if the backend remains unavailable, the monitor can
            // Only recreate authoritative OLD values, never the
            // Rejected request.
            self.sink1.latency = old.0;
            self.sink2.latency = old.1;
            let mut still_pending = pending;
            let mut restoration_failed = Vec::new();
            for &index in &attempted {
                still_pending.insert(index);
                let restored = if index == 0 {
                    self.sink1.cleanup_loopback(backend, &mut self.bookkeeping);
                    self.sink1
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                } else {
                    self.sink2.cleanup_loopback(backend, &mut self.bookkeeping);
                    self.sink2
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                };
                if restored.is_none() {
                    restoration_failed.push(index);
                } else {
                    still_pending.remove(&index);
                }
            }
            self.latency_reconcile_pending = still_pending;
            return Err(LatencyRejection {
                requested: (lat1, lat2),
                authoritative: old,
                failed_index,
                restoration_pending: restoration_failed,
            });
        }
        self.latency_reconcile_pending.clear();
        if unchanged {
            return Ok(LatencyApplication::Reconciled(old));
        }
        self.lat1 = lat1;
        self.lat2 = lat2;
        Ok(LatencyApplication::Applied((lat1, lat2)))
    }

    /// Force the current latencies through fresh loopbacks.
    pub fn force_reapply_latencies(&mut self, backend: &mut dyn RoutingBackend) {
        let (lat1, lat2) = self.latencies();
        self.sink1.latency = lat1;
        self.sink2.latency = lat2;
        if self.sink1.loopback_id.is_some() {
            self.sink1.cleanup_loopback(backend, &mut self.bookkeeping);
            self.sink1
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
        if self.sink2.loopback_id.is_some() {
            self.sink2.cleanup_loopback(backend, &mut self.bookkeeping);
            self.sink2
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
    }

    /// Override the topology's take-default policy (the tests and a
    /// future runtime control use it; the application seeds it from
    /// `AUDIO.COMBINER_TAKE_DEFAULT`).
    pub fn set_take_default(&mut self, take: bool) {
        self.topology.take_default = take;
    }

    /// ROUTE THE MAIN AUDIO: after a topology is fully up, the
    /// default sink moves to the combined sink — apps playing to the
    /// default now flow through the combiner's branches to the
    /// devices. The PRIOR default is remembered first (once, and
    /// never the combined sink itself) so [`Self::restore_default`]
    /// can put the session back exactly as it was.
    fn take_default(&mut self, backend: &mut dyn RoutingBackend) {
        if !self.topology.take_default {
            return;
        }
        let comb = self.topology.comb.clone();
        if self.prior_default.is_none() {
            if let Ok(Some(prior)) = backend.default_sink() {
                if prior != comb {
                    self.prior_default = Some(prior);
                }
            }
        }
        let _ = backend.set_default_sink(&comb);
    }

    /// The stop-side counterpart: the default sink returns to the
    /// remembered prior BEFORE the modules unload, so the session's
    /// default never points at a sink that is about to die.
    fn restore_default(&mut self, backend: &mut dyn RoutingBackend) {
        if let Some(prior) = self.prior_default.take() {
            let _ = backend.set_default_sink(&prior);
        }
    }

    /// The stop teardown (signal abort, teardown, clear state). The
    /// default sink returns FIRST — never unload the sink the session
    /// points at.
    pub fn stop(&mut self, backend: &mut dyn RoutingBackend) {
        self.start_abort.store(true, Ordering::SeqCst);
        if !self.running && !self.starting {
            return;
        }
        self.stopping = true;
        self.running = false;
        self.starting = false;
        // The default sink returns to the session's own sink FIRST:
        // unloading the combined sink while it is still the default
        // would leave the session pointing at a dead sink.
        self.restore_default(backend);
        self.comb.cleanup(backend, &mut self.bookkeeping);
        self.sink1.cleanup(backend, &mut self.bookkeeping);
        self.sink2.cleanup(backend, &mut self.bookkeeping);
        // _stopping PERSISTS after stop (the Python clears it only
        // At the top of start): the monitor stays muted until a new
        // Start explicitly resets it.
    }

    // -------------------------------------------------- dual-device

    ///: the CONCURRENT dual-device start. Side A and side B
    /// Run on separate threads, each with its own backend instance
    /// (constructed by `make_backend`; the legacy backend then has at
    /// Most one `pactl` child in flight per side, the native backend
    /// Shares its context). Each side waits for ITS OWN target
    /// (event-driven when the caller provides an event-source factory,
    /// Polling otherwise — never a fixed sleep as "readiness"), then
    /// Creates its own null sink and loopback and records its own
    /// Outcome.
    ///
    /// Partial success is per side : a side whose module creation
    /// Fails is torn down ON ITS OWN — the healthy side keeps its
    /// Routes and the combined sink is created over the ready sides
    /// Only. `min_sides` (AUDIO.START_MIN_SIDES, default 1) sets how
    /// Many sides must be ready for the combined start to succeed:
    /// 1 keeps the legacy contract (side 1 / the ASHA side is
    /// Required, side 2 is best-effort and its loopback is created
    /// Even while its target is pending); 2 requires BOTH.
    ///
    /// Stale-write protection: `stopping`/`shutdown_pending` are
    /// Re-checked after the sides join, and `start_abort` is read
    /// Inside each side's wait loops — an abort tears down whatever
    /// Was created and answers [`StartOutcome::AbortedDuringStart`].
    pub fn start_dual(
        &mut self,
        make_backend: impl Fn() -> Box<dyn RoutingBackend> + Send + Sync,
        wait_timeout: f64,
        poll_interval: f64,
        events: Option<&dyn crate::pulse_subscribe::EventSourceFactory>,
        sleep: &(dyn Fn(f64) + Sync),
        min_sides: usize,
    ) -> DualStartReport {
        let targets = (self.sink1.target.clone(), self.sink2.target.clone());
        if self.running || self.starting {
            return DualStartReport::pre_checked(
                StartOutcome::AlreadyRunning,
                targets.0,
                targets.1,
            );
        }
        if self.shutdown_pending.load(Ordering::SeqCst) {
            return DualStartReport::pre_checked(
                StartOutcome::RefusedShutdownPending,
                targets.0,
                targets.1,
            );
        }
        self.stopping = false;
        self.start_abort.store(false, Ordering::SeqCst);
        self.starting = true;
        // Start-side cleanup of every owned module (one backend
        // Serializes it before the sides fork out).
        {
            let mut backend = make_backend();
            self.cleanup_owned_modules(backend.as_mut());
        }
        let required2 = min_sides >= 2;
        let sink1 = &mut self.sink1;
        let sink2 = &mut self.sink2;
        let topology = &self.topology;
        let abort = &self.start_abort;
        let make = &make_backend;
        let (side1, side2) = std::thread::scope(|scope| {
            let ctx = DualSideCtx {
                required: true,
                wait_timeout,
                poll_interval,
                sleep,
                abort,
                topology,
            };
            let ctx2 = DualSideCtx {
                required: required2,
                wait_timeout,
                poll_interval,
                sleep,
                abort,
                topology,
            };
            let t1 = scope.spawn(move || {
                let mut backend = make();
                let source = events.map(|factory| factory.source());
                side_start(1, sink1, backend.as_mut(), source, &ctx)
            });
            let t2 = scope.spawn(move || {
                let mut backend = make();
                let source = events.map(|factory| factory.source());
                side_start(2, sink2, backend.as_mut(), source, &ctx2)
            });
            (
                t1.join().expect("dual start side-1 thread"),
                t2.join().expect("dual start side-2 thread"),
            )
        });
        // Merge each side's scratch bookkeeping under the owner.
        let (report1, book1) = side1;
        let (report2, book2) = side2;
        self.bookkeeping.merge(book1);
        self.bookkeeping.merge(book2);

        let finish = |me: &mut Self,
                      outcome: StartOutcome,
                      report1: SideReport,
                      report2: SideReport,
                      combined: bool,
                      slaves: Vec<String>|
         -> DualStartReport {
            me.starting = false;
            me.running = matches!(outcome, StartOutcome::Running);
            DualStartReport {
                outcome,
                side1: report1,
                side2: report2,
                combined_created: combined,
                slaves,
            }
        };

        // A REQUIRED side whose target never appeared: the documented
        // Legacy failure — nothing more to create for it, and
        // Anything the other side created is torn back down (start is
        // All-or-nothing at THIS level; the monitor reconciles later
        // Appearances).
        if report1.outcome == SideOutcome::TargetMissing
            || (required2 && report2.outcome == SideOutcome::TargetMissing)
        {
            let outcome = StartOutcome::TargetMissing;
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            return finish(self, outcome, report1, report2, combined, slaves);
        }
        let ready1 = matches!(
            report1.outcome,
            SideOutcome::Ready | SideOutcome::ReadyTargetPending
        );
        let ready2 = matches!(
            report2.outcome,
            SideOutcome::Ready | SideOutcome::ReadyTargetPending
        );
        // No side made it: module creation failed everywhere.
        if !ready1 && !ready2 {
            let outcome = if self.start_abort.load(Ordering::SeqCst) {
                StartOutcome::AbortedDuringStart
            } else {
                StartOutcome::ModuleCreationFailed
            };
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            return finish(self, outcome, report1, report2, combined, slaves);
        }
        // Refuse to transition to running if a stop or a
        // Process-terminal shutdown began while the sides were
        // Creating modules.
        if self.stopping || self.shutdown_pending.load(Ordering::SeqCst) {
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            self.stopping = false;
            return finish(
                self,
                StartOutcome::AbortedDuringStart,
                report1,
                report2,
                combined,
                slaves,
            );
        }
        // The combined sink over exactly the ready sides (order: side
        // 1 first — the ASHA primary — matching the legacy slave list
        // Whenever both are ready).
        let mut slaves = Vec::new();
        if ready1 {
            slaves.push(self.sink1.name.clone());
        }
        if ready2 {
            slaves.push(self.sink2.name.clone());
        }
        self.comb.slaves = slaves.clone();
        let combined = self
            .comb
            .create(make_backend().as_mut(), &mut self.bookkeeping)
            .is_some();
        if !combined {
            let outcome = StartOutcome::ModuleCreationFailed;
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            return finish(self, outcome, report1, report2, combined, slaves);
        }
        // The topology is complete ("all sorted"): route the main
        // audio through it.
        self.take_default(make_backend().as_mut());
        finish(self, StartOutcome::Running, report1, report2, true, slaves)
    }

    /// Teardown used by the dual failure paths: unloads whatever the
    /// Sides created (per-side backends, concurrently), clears the
    /// Bookkeeping and returns the final report values.
    fn teardown_dual_sides(
        &mut self,
        make_backend: &(impl Fn() -> Box<dyn RoutingBackend> + Send + Sync),
        report1: SideReport,
        report2: SideReport,
    ) -> (SideReport, SideReport, bool, Vec<String>) {
        // The per-side unloads ride the concurrent teardown path.
        self.stop_dual_sides(make_backend);
        (report1, report2, false, Vec::new())
    }

    ///: the concurrent per-side teardown (stop_dual's
    /// Inner half — the combined sink is already gone when the dual
    /// Start failure paths call this).
    fn stop_dual_sides(
        &mut self,
        make_backend: &(impl Fn() -> Box<dyn RoutingBackend> + Send + Sync),
    ) {
        let sink1 = &mut self.sink1;
        let sink2 = &mut self.sink2;
        let make = make_backend;
        let (side1_book, side2_book) = std::thread::scope(|scope| {
            // Each side thread gets its own scratch bookkeeping; the
            // Owner's table is rebuilt from the authoritative state
            // Afterwards (a scratch cannot remove from it).
            let t1 = scope.spawn(move || {
                let mut scratch = ModuleBookkeeping::default();
                let mut backend = make();
                sink1.cleanup(backend.as_mut(), &mut scratch);
                scratch
            });
            let t2 = scope.spawn(move || {
                let mut scratch = ModuleBookkeeping::default();
                let mut backend = make();
                sink2.cleanup(backend.as_mut(), &mut scratch);
                scratch
            });
            (
                t1.join().expect("side-1 teardown"),
                t2.join().expect("side-2 teardown"),
            )
        });
        let _ = (side1_book, side2_book);
        self.rebuild_bookkeeping_from_state();
        self.running = false;
        self.starting = false;
    }

    ///: the concurrent dual-device stop. The combined sink
    /// Is torn down first (one backend), then side A and side B are
    /// Unloaded on separate threads — each side's unload failures and
    /// Bounded timeouts are its own (the legacy backend bounds every
    /// `pactl` call individually) and never block or restart the
    /// Other side.
    pub fn stop_dual(
        &mut self,
        make_backend: impl Fn() -> Box<dyn RoutingBackend> + Send + Sync,
    ) -> DualStopReport {
        self.start_abort.store(true, Ordering::SeqCst);
        if !self.running && !self.starting {
            return DualStopReport {
                side1: SideStopReport::idle(1),
                side2: SideStopReport::idle(2),
            };
        }
        self.stopping = true;
        self.running = false;
        self.starting = false;
        {
            let mut backend = make_backend();
            self.restore_default(backend.as_mut());
            self.comb.cleanup(backend.as_mut(), &mut self.bookkeeping);
        }
        let sink1 = &mut self.sink1;
        let sink2 = &mut self.sink2;
        let book = &mut self.bookkeeping;
        let make = &make_backend;
        let ((_r1, _b1), (_r2, _b2)) = std::thread::scope(|scope| {
            let t1 = scope.spawn(move || {
                let mut backend = make();
                let mut scratch = ModuleBookkeeping::default();
                let r = side_stop(1, sink1, backend.as_mut(), &mut scratch);
                (r, scratch)
            });
            let t2 = scope.spawn(move || {
                let mut backend = make();
                let mut scratch = ModuleBookkeeping::default();
                let r = side_stop(2, sink2, backend.as_mut(), &mut scratch);
                (r, scratch)
            });
            (
                t1.join().expect("dual stop side-1 thread"),
                t2.join().expect("dual stop side-2 thread"),
            )
        });
        let _ = (book, _b1, _b2);
        // The side cleanups removed their ids from their own scratch,
        // So the owner's table is rebuilt from the authoritative
        // Remaining module ids (empty after a full teardown).
        self.rebuild_bookkeeping_from_state();
        // _stopping PERSISTS after stop (the Python contract clears it
        // Only at the top of start).
        DualStopReport {
            side1: _r1,
            side2: _r2,
        }
    }

    /// Rebuild the bookkeeping from the authoritative per-object module
    /// Ids (the dual stop paths tear down through per-side scratch
    /// Bookkeeping, which cannot remove from this table directly).
    fn rebuild_bookkeeping_from_state(&mut self) {
        let mut module_ids: Vec<String> = Vec::new();
        let mut loopback_ids: Vec<String> = Vec::new();
        for id in [
            self.comb.module_id.as_ref(),
            self.sink1.module_id.as_ref(),
            self.sink2.module_id.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            module_ids.push(id.clone());
        }
        for id in [
            self.sink1.loopback_id.as_ref(),
            self.sink2.loopback_id.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            loopback_ids.push(id.clone());
        }
        self.bookkeeping.module_ids = module_ids;
        self.bookkeeping.loopback_ids = loopback_ids;
    }

    ///: the monitor's per-side reconcile, applied
    /// Concurrently (each side that needs a loopback recreated gets
    /// Its own backend; the combined sink's slave update happens
    /// Afterwards on one backend).
    pub fn monitor_apply_dual(
        &mut self,
        decision: &MonitorDecision,
        make_backend: impl Fn() -> Box<dyn RoutingBackend> + Send + Sync,
    ) {
        if self.stopping {
            return;
        }
        if decision.create_sink1_loopback || decision.create_sink2_loopback {
            let sink1 = &mut self.sink1;
            let sink2 = &mut self.sink2;
            let topology = &self.topology;
            let book = &mut self.bookkeeping;
            let make = &make_backend;
            let (b1, b2) = std::thread::scope(|scope| {
                let need1 = decision.create_sink1_loopback && sink1.loopback_id.is_none();
                let need2 = decision.create_sink2_loopback && sink2.loopback_id.is_none();
                let t1 = scope.spawn(move || {
                    if !need1 {
                        return ModuleBookkeeping::default();
                    }
                    let mut backend = make();
                    let mut scratch = ModuleBookkeeping::default();
                    sink1.create_loopback(backend.as_mut(), topology, &mut scratch);
                    scratch
                });
                let t2 = scope.spawn(move || {
                    if !need2 {
                        return ModuleBookkeeping::default();
                    }
                    let mut backend = make();
                    let mut scratch = ModuleBookkeeping::default();
                    sink2.create_loopback(backend.as_mut(), topology, &mut scratch);
                    scratch
                });
                (
                    t1.join().expect("monitor side-1"),
                    t2.join().expect("monitor side-2"),
                )
            });
            book.merge(b1);
            book.merge(b2);
        }
        if !self.stopping {
            if let Some(slaves) = &decision.update_slaves {
                let mut backend = make_backend();
                self.comb
                    .update_slaves(slaves.clone(), backend.as_mut(), &mut self.bookkeeping);
            }
        }
    }
}

/// The polling target wait (bounded; aborts on stop/shutdown). Shared
/// By [`Combiner::wait_target`] and the dual start's per-side threads.
fn wait_target_poll(
    backend: &mut dyn RoutingBackend,
    target: &str,
    timeout: f64,
    poll_interval: f64,
    abort: &AtomicBool,
    sleep: &dyn Fn(f64),
) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed().as_secs_f64() < timeout {
        if abort.load(Ordering::SeqCst) {
            return false;
        }
        if let Ok(sinks) = backend.list_sinks() {
            if sinks.iter().any(|s| s.name == target) {
                return true;
            }
        }
        sleep(poll_interval);
    }
    false
}

/// The event-driven target wait (subscribe -> snapshot -> event
/// Wait; burst coalescing; the 2 s missed-event re-verify). Shared by
/// [`Combiner::wait_target_with_events`] and the dual start's
/// Per-side threads (each side consumes its OWN event source).
fn wait_target_events(
    backend: &mut dyn RoutingBackend,
    target: &str,
    timeout: f64,
    poll_interval: f64,
    events: &dyn crate::pulse_subscribe::PulseEventSource,
    abort: &AtomicBool,
) -> bool {
    let start = std::time::Instant::now();
    // The initial authoritative enumeration AFTER subscribing.
    let snapshot = |backend: &mut dyn RoutingBackend| -> bool {
        match backend.list_sinks() {
            Ok(sinks) => sinks.iter().any(|s| s.name == target),
            Err(_) => false,
        }
    };
    if snapshot(backend) {
        return true;
    }
    let reverify = std::time::Duration::from_secs(2);
    let mut last_list = std::time::Instant::now();
    loop {
        if abort.load(Ordering::SeqCst) {
            return false;
        }
        let elapsed = start.elapsed().as_secs_f64();
        if elapsed >= timeout {
            return false;
        }
        let slice = poll_interval.clamp(0.001, 1.0).min(timeout - elapsed);
        match events.recv_timeout(std::time::Duration::from_secs_f64(slice)) {
            Some(ev) => {
                if !ev.is_audio_relevant() {
                    continue;
                }
                // Coalesce an already-queued burst into one pass.
                while events.try_recv().is_some() {}
                if snapshot(backend) {
                    return true;
                }
                last_list = std::time::Instant::now();
            }
            None => {
                // No event within the slice: the abort flag was
                // Re-checked at the loop top; re-verify slowly
                // (the missed-event safety net).
                if last_list.elapsed() >= reverify {
                    if snapshot(backend) {
                        return true;
                    }
                    last_list = std::time::Instant::now();
                }
            }
        }
    }
}

/// One routing side's outcome in the dual start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideOutcome {
    /// Null sink + loopback created and the target was visible.
    Ready,
    /// Null sink + loopback created while the target is still pending
    /// (the legacy contract for the non-required side: the
    /// Loopback idles until the target appears, then flows).
    ReadyTargetPending,
    /// The target never appeared within the wait bound (for a
    /// REQUIRED side this fails the combined start).
    TargetMissing,
    /// This side's module creation failed — the side tore itself
    /// Down; the OTHER side is unaffected (partial success).
    ModuleFailed,
    /// The start was aborted (stop/shutdown) while this side was
    /// Waiting or creating.
    Aborted,
}

/// One routing side's dual-start record (the per-device lifecycle
/// Surface the application tracks;).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideReport {
    /// 1 = side A (the ASHA primary routing side), 2 = side B.
    pub side: usize,
    pub target: String,
    pub outcome: SideOutcome,
    pub null_module_id: Option<String>,
    pub loopback_module_id: Option<String>,
    pub error: Option<String>,
}

impl SideReport {
    fn pre_checked(side: usize, target: &str, outcome: SideOutcome) -> Self {
        SideReport {
            side,
            target: target.to_owned(),
            outcome,
            null_module_id: None,
            loopback_module_id: None,
            error: None,
        }
    }
}

/// The dual start's combined report: the overall outcome PLUS the
/// Per-side records (partial successes are visible here — the
/// Application's lifecycle tracker consumes both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualStartReport {
    pub outcome: StartOutcome,
    pub side1: SideReport,
    pub side2: SideReport,
    pub combined_created: bool,
    pub slaves: Vec<String>,
}

impl DualStartReport {
    fn pre_checked(outcome: StartOutcome, target1: String, target2: String) -> Self {
        DualStartReport {
            outcome,
            side1: SideReport::pre_checked(1, &target1, SideOutcome::Aborted),
            side2: SideReport::pre_checked(2, &target2, SideOutcome::Aborted),
            combined_created: false,
            slaves: Vec::new(),
        }
    }
}

/// One routing side's stop record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideStopReport {
    pub side: usize,
    /// Whether this side had routes to unload.
    pub had_routes: bool,
    /// Whether every unload call completed (each is individually
    /// Bounded by the backend; a failure here is this side's own).
    pub unloaded: bool,
}

impl SideStopReport {
    fn idle(side: usize) -> Self {
        SideStopReport {
            side,
            had_routes: false,
            unloaded: true,
        }
    }
}

/// The dual stop's combined report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualStopReport {
    pub side1: SideStopReport,
    pub side2: SideStopReport,
}

/// The per-side context the dual start passes down (the shared wait
/// Bounds, the abort flag, the topology and the `required` contract).
struct DualSideCtx<'a> {
    required: bool,
    wait_timeout: f64,
    poll_interval: f64,
    sleep: &'a (dyn Fn(f64) + Sync),
    abort: &'a AtomicBool,
    topology: &'a Topology,
}

/// One side's dual-start work: wait for the side's own target, then
/// Create the side's null sink + loopback with the side's own backend
/// And scratch bookkeeping. `required` selects the legacy
/// Contract: a REQUIRED side whose target is missing creates nothing;
/// A non-required side creates its loopback anyway (it idles until
/// The target appears).
fn side_start(
    side: usize,
    sink: &mut Sink,
    backend: &mut dyn RoutingBackend,
    events: Option<Box<dyn crate::pulse_subscribe::PulseEventSource>>,
    ctx: &DualSideCtx,
) -> (SideReport, ModuleBookkeeping) {
    let DualSideCtx {
        required,
        wait_timeout,
        poll_interval,
        sleep,
        abort,
        topology,
    } = *ctx;
    let mut bookkeeping = ModuleBookkeeping::default();
    let found = match events {
        Some(events) => wait_target_events(
            backend,
            &sink.target,
            wait_timeout,
            poll_interval,
            events.as_ref(),
            abort,
        ),
        None => wait_target_poll(
            backend,
            &sink.target,
            wait_timeout,
            poll_interval,
            abort,
            sleep,
        ),
    };
    if abort.load(Ordering::SeqCst) {
        return (
            SideReport::pre_checked(side, &sink.target, SideOutcome::Aborted),
            bookkeeping,
        );
    }
    if !found && required {
        return (
            SideReport::pre_checked(side, &sink.target, SideOutcome::TargetMissing),
            bookkeeping,
        );
    }
    let null = sink.create_null(backend, &mut bookkeeping);
    let Some(null_id) = null else {
        return (
            SideReport {
                side,
                target: sink.target.clone(),
                outcome: SideOutcome::ModuleFailed,
                null_module_id: None,
                loopback_module_id: None,
                error: Some("null sink creation failed".into()),
            },
            bookkeeping,
        );
    };
    let loopback = sink.create_loopback(backend, topology, &mut bookkeeping);
    match loopback {
        Some(loopback_id) => {
            let outcome = if found {
                SideOutcome::Ready
            } else {
                SideOutcome::ReadyTargetPending
            };
            (
                SideReport {
                    side,
                    target: sink.target.clone(),
                    outcome,
                    null_module_id: Some(null_id),
                    loopback_module_id: Some(loopback_id),
                    error: None,
                },
                bookkeeping,
            )
        }
        None => {
            // Per-side teardown : never take the healthy side down
            // With a failed one.
            sink.cleanup(backend, &mut bookkeeping);
            (
                SideReport {
                    side,
                    target: sink.target.clone(),
                    outcome: SideOutcome::ModuleFailed,
                    null_module_id: None,
                    loopback_module_id: None,
                    error: Some("loopback creation failed".into()),
                },
                bookkeeping,
            )
        }
    }
}

/// One side's dual-stop work.
fn side_stop(
    side: usize,
    sink: &mut Sink,
    backend: &mut dyn RoutingBackend,
    bookkeeping: &mut ModuleBookkeeping,
) -> SideStopReport {
    let had_routes = sink.module_id.is_some() || sink.loopback_id.is_some();
    sink.cleanup(backend, bookkeeping);
    SideStopReport {
        side,
        had_routes,
        unloaded: sink.module_id.is_none() && sink.loopback_id.is_none(),
    }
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
/// Capture stdout. Each call is bounded (default 30 s; a timed-out
/// Child is killed and the call answers empty text — a load-module
/// Then yields no module id, exactly like a failed pactl), so a hung
/// Pactl can never pin the combiner's lock indefinitely.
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
        let mut child = std::process::Command::new(&self.program)
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .spawn()
            .map_err(|_| ())?;
        //: the bounded wait is one poll(2) on a pidfd (zero
        // Intermediate wake-ups; the legacy shape spun try_wait
        // Every 20 ms). Kernels without pidfds keep that legacy slice
        // Loop as the documented fallback.
        let exited_in_time = match asha_core::pidfd::Pidfd::open(child.id()) {
            Some(fd) => fd.wait_exited(self.timeout),
            None => {
                let start = std::time::Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break true,
                        Ok(None) => {
                            if start.elapsed() >= self.timeout {
                                break false;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        Err(_) => break false,
                    }
                }
            }
        };
        if !exited_in_time {
            let _ = child.kill();
            let _ = child.wait();
            return Err(());
        }
        // Reap, then best-effort read of whatever the child wrote.
        // The exit status is part of the answer: a pactl that ran and
        // FAILED (connection refused, unknown argument) is a FAILED
        // command, not an empty listing.
        match child.wait() {
            Ok(status) if status.success() => {
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    use std::io::Read;
                    let _ = stdout.read_to_string(&mut out);
                }
                Ok(out)
            }
            Ok(_) => Err(()),
            Err(_) => Err(()),
        }
    }
}
