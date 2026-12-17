// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The native PipeWire routing backend.
//!
//! The native replacement for the pactl operations the combiner needs,
//! in-process through the same vendored `pipewire` crate asha-sink
//! uses (feature `pipewire`; needs the system libpipewire-0.3 to
//! build). Compile-verified against libpipewire 1.4.2 / pipewire-rs
//! 0.10.1; the registry/event path and the server-acknowledged
//! object lifecycle are exercised by the live tests
//! (`tests/pw_live_registry.rs`, `tests/pw_live_routes.rs` — they
//! need a PipeWire daemon).
//!
//! # Implementation status
//!
//! DONE, with SERVER-ACKNOWLEDGED semantics — every create/destroy/
//! write is confirmed by a `pw_core_sync` round trip plus a graph
//! observation before the operation's `Ok` leaves this file (a
//! successful local API submission is never proof the server acted):
//! * the connection, the registry listener (sink snapshot, add/remove
//!   events, the `ServerRestarted` marker on connection loss), and
//!   full graph bookkeeping (nodes, ports, links, devices);
//! * `create_null` — a REAL null-sink node through the adapter
//!   factory, present in the registry before `Ok`;
//! * `create_loopback` — the in-process branch
//!   ([`crate::pw_branch::Branch`]): a capture stream from the side
//!   null-sink's monitor + a playback stream into the target, a
//!   lock-free ring and the CLOSED-by-default branch gate;
//! * `create_combined` — the combined virtual sink node plus
//!   `link-factory` links into every slave null sink, links present
//!   before `Ok`;
//! * `set_default_sink` — the `default.audio.sink` metadata write,
//!   verified by the metadata listener's readback;
//! * `sink_volume_percent` / `set_sink_volume_percent` — node Props
//!   read / write+readback (`channelVolumes`), plus the hardware
//!   capability probe ([`crate::pw_branch`], [`crate::pw_pod`]);
//! * the routing gate (hold/release/state) and the branch software
//!   volume — the strict dual-output barrier's enforcement points.
//!
//! Every route's objects live exactly as long as the backend's
//! connection (no `object.linger`): a dropped backend tears its graph
//! down the same way a pactl client's modules die with their client.
//!
//! # Architecture (mirrors asha-sink's `pw.rs` discipline)
//!
//! * ONE `MainLoopRc` + `ContextRc` + core connection, created ON a
//!   dedicated loop thread that runs the loop; every other thread
//!   goes through a `pw::channel` of [`Cmd`]s attached to that loop
//!   (the bindings' objects are not `Send`).
//! * A registry listener (the `pactl subscribe` replacement) tracks
//!   the WHOLE graph: sink snapshot + events, node ids by name (the
//!   bind surface), ports and links (the topology), devices and
//!   metadata (the volume + default-sink surfaces).
//! * A core listener serves BOTH ends of every acknowledgement: the
//!   `done` events dispatch the pending continuations (the queue of
//!   [`Pending`] steps), `error` with `PW_ID_CORE`/`-EPIPE` is the
//!   `ServerRestarted` marker.
//! * `shared_handle`: every handle shares this ONE context (the
//!   dual start's per-side instances are views, not connections).
//! * No G.722 anywhere: this layer routes PCM; the codec is the ASHA
//!   sink application's concern.

use asha_core::poison::PoisonPolicy;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pipewire as pw;

use crate::pulse_subscribe::{PulseEvent, PulseEventKind, PulseEventSource};
use crate::pw_branch::Branch;
use crate::pw_pod::{parse_props, parse_route_props, props_pod, ParsedVolumes};
use crate::routing::{linear_to_percent, percent_to_linear};
use crate::routing::{
    CombineSpec, LoopbackSpec, NullSpec, RoutingBackend, RoutingGateSnapshot, SinkInfo,
    TargetVolumeCaps, VolumeProbeReport,
};

/// How long a caller waits for the loop thread's answer before the
/// operation fails (the pactl runner's 30 s subprocess bound).
/// [Task 10-C justification] One PipeWire method-call timeout: a
/// wedged pw node must not hang the audio path forever. 30 s is the
/// shipped bound (a healthy graph answers in <10 ms); it is a
/// production liveness bound, not a test wait — lowering it risks
/// aborting legitimately slow graph reconfigurations on cold start.
mod backend;
mod bindings;
mod commands;
mod operations;
mod registry;
#[cfg(test)]
mod tests;

pub use backend::native_topology_plan;
use bindings::*;
use commands::*;
use operations::*;
use registry::*;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Verification retries before a creation acknowledgement fails.
/// Client-side node exports and adapter port registration lag the
/// round trips by REAL time (measured: up to ~2 s for port globals),
/// so each retry yields the loop briefly — the loop thread only
/// serves commands and registry events (the branch data threads are
/// separate), and the yield is bounded: RETRIES x RETRY_YIELD.
const VERIFY_RETRIES: u32 = 600;
const RETRY_YIELD: Duration = Duration::from_millis(5);

/// Re-arm one verification continuation (bounded). Returns true when
/// re-armed, false when out of retries.
fn rearm(ctx: &LoopCtx, retries: u32, make: impl FnOnce(u32) -> Pending) -> bool {
    if retries >= VERIFY_RETRIES {
        return false;
    }
    std::thread::sleep(RETRY_YIELD);
    let pending = make(retries + 1);
    match sync_then(ctx, pending) {
        Ok(()) => true,
        Err((e, pending)) => {
            pending.fail(e);
            false
        }
    }
}

/// `EPIPE`: the core's error code when the server connection drops.
const EPIPE: i32 = 32;

/// The `default.audio.sink` metadata key.
const DEFAULT_SINK_KEY: &str = "default.audio.sink";

/// One native backend handle. `Clone`-cheap: every clone shares the
/// ONE [`Inner`] (context, loop thread, registry state) — the dual
/// start's per-side instances share the connection instead of opening
/// their own.
#[derive(Clone)]
pub struct NativeBackend {
    inner: Arc<Inner>,
    /// Stops the loop thread when the LAST clone drops.
    _loop_guard: Arc<LoopGuard>,
    /// r17: the per-call answer deadline (`Duration::MAX` = the
    /// unbounded 0 sentinel).
    call_timeout: Duration,
}

/// Sends `Shutdown` to the loop thread on drop (the loop thread holds
/// its own `Arc<Inner>`, so `Inner`'s refcount cannot signal this).
struct LoopGuard(pw::channel::Sender<Cmd>);

impl Drop for LoopGuard {
    fn drop(&mut self) {
        let _ = self.0.send(Cmd::Shutdown);
    }
}

struct Inner {
    cmd_tx: pw::channel::Sender<Cmd>,
    /// The latest registry snapshot (name -> description) of
    /// `media.class = Audio/Sink` nodes.
    sinks: Mutex<Vec<SinkInfo>>,
    /// The default sink (the `default.audio.sink` metadata), when seen.
    default_sink: Mutex<Option<String>>,
    /// Event listeners (the `pactl subscribe` replacement's fans).
    listeners: Mutex<Vec<Sender<PulseEvent>>>,
    /// Set when the loop ended (the server went away, or an explicit
    /// Shutdown); operations then report it and a fresh `connect`
    /// re-establishes.
    disconnected: AtomicBool,
}

/// One sink snapshot entry (the registry view).
struct SinkGlobal {
    info: SinkInfo,
}

/// One port global (the link surface).
#[derive(Debug, Clone)]
struct PortRec {
    node_id: u32,
    out: bool,
    channel: String,
}

/// One node global (the bind surface: id, interface version, owning
/// device).
#[derive(Debug, Clone)]
struct NodeRec {
    id: u32,
    version: u32,
    device_id: Option<u32>,
    /// The incarnation assigned when THIS node entered the graph: the
    /// identity its callbacks must still match to be accepted.
    incarnation: u64,
}

/// The pipewire node state, reduced to what the volume paths need:
/// whether the node's audio processing graph is instantiated (a
/// SUSPENDED adapter has no channelmix — its Props normalizes
/// channelVolumes, so a hardware-volume publication verifies through
/// the soft-volume carrier there instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRunState {
    /// Not instantiated: Props normalization applies.
    Suspended,
    /// Instantiated (running or idle between streams): channelVolumes
    /// read back verbatim.
    Live,
}

/// The whole loop-thread graph state. Everything here is owned by the
/// loop thread (the bindings' objects are not `Send`); cross-thread
/// readers get copies through `Inner`.
struct Graph {
    /// node.name -> the global's bind record.
    nodes: HashMap<String, NodeRec>,
    /// port global id -> the port record.
    ports: HashMap<u32, PortRec>,
    /// device global id -> the device's BlueZ identity (P1.3: the
    /// correlation surface — `device.api == bluez5` and the
    /// `api.bluez5.address` MAC). Non-BlueZ devices record None.
    bluez_devices: HashMap<u32, Option<String>>,
    /// node global id -> the owning device global id (the node→device
    /// edge of the correlation).
    node_devices: HashMap<u32, u32>,
    /// link global id -> (output node, output port, input node,
    /// input port) — the port pairs make link creation idempotent.
    links: HashMap<u32, (u32, u32, u32, u32)>,
    /// device global id -> interface version (the route-probe binds).
    devices: HashMap<u32, u32>,
    /// The created routes by backend id.
    routes: HashMap<String, RouteState>,
    next_route_id: u64,
    /// The pending sync continuations, in issue order (the server
    /// answers in order).
    pending: VecDeque<(i32, Pending)>,
    sync_seq: i32,
    /// The "default" metadata global (id, version), the SUBSCRIBER
    /// proxy (param/property events die with the proxy — it is kept
    /// alive here) + its listener. Fresh proxies are bound per WRITE.
    metadata_global: Option<(u32, u32)>,
    metadata_proxy: Option<pw::metadata::Metadata>,
    _metadata_listener: Option<pw::metadata::MetadataListener>,
    /// Per node global id: the SUBSCRIBER proxy (kept alive: events
    /// die with the proxy) + its listener. Fresh proxies are bound
    /// per operation (set_param / enum_params).
    node_subscribers: HashMap<u32, pw::node::Node>,
    _node_listeners: HashMap<u32, pw::node::NodeListener>,
    /// Last-read Props per node global id.
    node_props: HashMap<u32, ParsedVolumes>,
    /// Last-read Route param's nested Props per node global id (the
    /// route's mixer surface — the P3 detection probe's cache; the
    /// node listener refreshes it on every Route param event).
    node_routes: HashMap<u32, ParsedVolumes>,
    /// Last-observed node STATE per node global id (the pipewire
    /// NodeInfo state: suspended nodes normalize channelVolumes —
    /// the hardware-volume publication verifier needs to know).
    node_states: HashMap<u32, NodeRunState>,
    /// Node global ids whose Props events are BROADCAST (the
    /// hardware-volume bridge's watched nodes — the GNOME request
    /// receive surface).
    watched_nodes: std::collections::HashSet<u32>,
    /// Per device global id: the subscriber proxy (kept alive) + its
    /// Route-tracking listener.
    device_subscribers: HashMap<u32, pw::device::Device>,
    _device_listeners: HashMap<u32, pw::device::DeviceListener>,
    /// Device global id -> hardware-flagged route volumes seen.
    route_hardware: HashMap<u32, bool>,
    /// Node global id -> INCARNATION: the identity of the current
    /// occupant of the id. PipeWire reuses global ids: a removed
    /// node's id can come back as a different node while a callback
    /// captured by the OLD proxy is still in flight. Numeric-id
    /// membership cannot distinguish them — the incarnation can.
    node_incarnations: HashMap<u32, u64>,
    /// Device global id -> incarnation (the same identity contract
    /// for device Route callbacks).
    device_incarnations: HashMap<u32, u64>,
    /// The monotonically increasing incarnation source: every global
    /// ADD of a node or device draws a fresh value, so a reused id
    /// ALWAYS carries a new incarnation (never a reset or a repeat).
    next_incarnation: u64,
}

impl Graph {
    fn new() -> Self {
        Graph {
            nodes: HashMap::new(),
            bluez_devices: HashMap::new(),
            node_devices: HashMap::new(),
            ports: HashMap::new(),
            links: HashMap::new(),
            devices: HashMap::new(),
            routes: HashMap::new(),
            next_route_id: 0,
            pending: VecDeque::new(),
            sync_seq: 0,
            metadata_global: None,
            metadata_proxy: None,
            _metadata_listener: None,
            node_subscribers: HashMap::new(),
            _node_listeners: HashMap::new(),
            node_props: HashMap::new(),
            node_routes: HashMap::new(),
            node_states: HashMap::new(),
            watched_nodes: std::collections::HashSet::new(),
            device_subscribers: HashMap::new(),
            _device_listeners: HashMap::new(),
            route_hardware: HashMap::new(),
            node_incarnations: HashMap::new(),
            device_incarnations: HashMap::new(),
            next_incarnation: 0,
        }
    }

    /// Draw the next incarnation (monotonic across the connection's
    /// lifetime; never reused within one Graph).
    fn fresh_incarnation(&mut self) -> u64 {
        self.next_incarnation = self.next_incarnation.saturating_add(1);
        self.next_incarnation
    }

    fn take_route_id(&mut self, prefix: &str) -> String {
        self.next_route_id += 1;
        format!("{prefix}-{}", self.next_route_id)
    }

    fn next_sync(&mut self) -> i32 {
        self.sync_seq += 1;
        self.sync_seq
    }
}

/// One created route.
enum RouteState {
    /// A null-sink node (ours).
    NullSink { name: String, node: pw::node::Node },
    /// One routing branch (the loopback replacement).
    Branch(Branch),
    /// The combined virtual sink + its links into the slaves.
    Combined {
        name: String,
        node: pw::node::Node,
        links: Vec<pw::link::Link>,
    },
}

/// One pending continuation: what to do when the server answers the
/// outstanding `pw_core_sync` (the `done` event). Each arm VERIFIES a
/// graph observation and only then replies `Ok` — the
/// server-acknowledged contract.
enum Pending {
    /// `create_null`: the node must be in the graph. Client-side
    /// object export can lag one round trip, so verification retries
    /// (bounded, event-driven — never sleeps on the loop thread).
    NodeCreated {
        reply: Sender<Result<String, PwCallError>>,
        id: String,
        name: String,
        retries: u32,
    },
    /// `unload` of a null sink: the node must be gone.
    NodeGone {
        reply: Sender<Result<(), PwCallError>>,
        name: String,
    },
    /// `create_loopback`: both stream nodes must be in the graph
    /// (client-side exports lag: bounded retries).
    BranchCreated {
        reply: Sender<Result<String, PwCallError>>,
        id: String,
        capture: String,
        playback: String,
        retries: u32,
    },
    /// `unload` of a branch: both stream nodes must be gone.
    BranchGone {
        reply: Sender<Result<(), PwCallError>>,
        capture: String,
        playback: String,
    },
    /// `create_combined`, step 2: the combined node must be present
    /// (then the links are created and a second sync verifies them).
    /// The node and links themselves live in the route state (they
    /// are not `Clone`); the pending carries only identities.
    CombinedNodeCreated {
        reply: Sender<Result<String, PwCallError>>,
        id: String,
        combined: String,
        slaves: Vec<String>,
        retries: u32,
    },
    /// `create_combined`, step 3: the links must be in the graph.
    CombinedLinksCreated {
        reply: Sender<Result<String, PwCallError>>,
        id: String,
        combined: String,
        expected_links: usize,
        retries: u32,
    },
    /// `unload` of the combined route: node and links must be gone.
    CombinedGone {
        reply: Sender<Result<(), PwCallError>>,
        combined: String,
    },
    /// `set_default_sink`: the metadata must read back the value
    /// (the property event can trail the sync round trip: bounded
    /// retries — the write is real, the readback just lags).
    DefaultSinkWritten {
        reply: Sender<Result<(), PwCallError>>,
        expected: String,
        retries: u32,
    },
    /// `set_sink_volume_percent`: the node's Props must read back the
    /// written volumes.
    VolumeWritten {
        reply: Sender<Result<(), PwCallError>>,
        node: u32,
        expected: Vec<f32>,
    },
    /// `set_node_hardware_volume` (the bridge's publication): verified
    /// by the GUARD, not the channel vector — a suspended adapter
    /// (no ports linked) normalizes channelVolumes to 1.0, but the
    /// softVolumes = unity carrier still reads back, proving the write
    /// landed with the right shape. On a RUNNING node (the production
    /// asha_<hisync> stream) the channel vector matches as well and
    /// both proofs coincide.
    HardwareVolumeWritten {
        reply: Sender<Result<(), PwCallError>>,
        node: u32,
        expected: Vec<f32>,
    },
    /// `sink_volume_percent`: answer from the cached Props.
    VolumeRead {
        reply: Sender<Result<Option<u32>, PwCallError>>,
        node: u32,
    },
    /// The volume probe's step machine (verified readback with a
    /// delta-then-restore write, then the route hardware check).
    ProbeStep { state: ProbeState },
    /// `observe_sink`: the node's Props after the round trip, parsed
    /// into the full observation (linear + mute + hardware).
    ObserveRead {
        reply: Sender<Result<Option<crate::routing::SinkObservation>, PwCallError>>,
        node: u32,
    },
    /// `watch_node_props`: the node was bound, subscribed and marked
    /// watched; the sync round trip confirms the subscription took.
    Watched {
        reply: Sender<Result<(), PwCallError>>,
    },
    /// `read_node_route`: answer the node's CURRENT Route param's
    /// nested Props (the hardware-mixer surface of the route) after
    /// the enum round trip. `None` = the node carries no route with a
    /// volume surface.
    RoutePropsRead {
        reply: Sender<Result<Option<ParsedVolumes>, PwCallError>>,
        node: u32,
    },
    /// `read_node_props`: answer the node's FULL parsed Props from
    /// the listener cache.
    PropsRead {
        reply: Sender<Result<Option<ParsedVolumes>, PwCallError>>,
        node: u32,
    },
}

impl Pending {
    /// Deliver a transport failure to the step's own reply channel
    /// (no lost answers on the error path).
    fn fail(self, msg: PwCallError) {
        match self {
            Pending::NodeCreated { reply, .. }
            | Pending::BranchCreated { reply, .. }
            | Pending::CombinedNodeCreated { reply, .. }
            | Pending::CombinedLinksCreated { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::NodeGone { reply, .. }
            | Pending::BranchGone { reply, .. }
            | Pending::CombinedGone { reply, .. }
            | Pending::DefaultSinkWritten { reply, .. }
            | Pending::VolumeWritten { reply, .. }
            | Pending::HardwareVolumeWritten { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::VolumeRead { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::ObserveRead { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::Watched { reply } => {
                let _ = reply.send(Err(msg));
            }
            Pending::PropsRead { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::RoutePropsRead { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::ProbeStep { state } => {
                let _ = state.reply.send(Err(msg));
            }
        }
    }
}

/// The probe's per-target state machine.
struct ProbeState {
    reply: Sender<Result<VolumeProbeReport, PwCallError>>,
    targets: Vec<String>,
    idx: usize,
    caps: Vec<TargetVolumeCaps>,
    node: Option<u32>,
    device: Option<u32>,
    /// The original volumes (for the restore write).
    original: Option<Vec<f32>>,
    /// Whether the delta write verified (the write proof).
    delta_verified: bool,
    phase: ProbePhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbePhase {
    /// Waiting for the enum (read) round trip.
    Read,
    /// Waiting for the delta write's verification (the restore write
    /// is folded into this step's completion).
    DeltaWritten,
    /// Waiting for the device route round trip.
    RouteRead,
}

/// The TYPED error of every native-backend call (finding 4): the
/// control flow of the transport paths matches on these VARIANTS,
/// never on message text. `Display` reproduces the historical
/// human-readable strings verbatim (logs and diagnostics are
/// unchanged); only the classification is typed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PwCallError {
    /// The sink's node left the PipeWire graph (device departure,
    /// graph restart): the bind failed. TRANSIENT — the wiring's
    /// re-probe re-derives the capability when the surface returns.
    NodeGone {
        sink: String,
        operation: &'static str,
    },
    /// The transport MEDIUM is unavailable (the connection was lost,
    /// the backend loop is gone). Not per-write retryable; the
    /// refresh path re-establishes.
    BackendUnavailable(String),
    /// The operation itself failed (e.g. the 30 s answer timeout).
    OperationFailed(String),
    /// Anything else: an unexpected internal failure, carried
    /// verbatim (never silently retried, never a success).
    Other(String),
    /// The combined-sink link step found no ports yet (the port
    /// globals lag the node's creation): an internal bounded-retry
    /// condition, never surfaced to callers as a hard failure.
    NoPortsToLink(String),
}

impl std::fmt::Display for PwCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PwCallError::NodeGone { sink, operation } => write!(
                f,
                "the sink {sink} has no node in the graph (cannot {operation})"
            ),
            PwCallError::BackendUnavailable(msg)
            | PwCallError::OperationFailed(msg)
            | PwCallError::Other(msg)
            | PwCallError::NoPortsToLink(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for PwCallError {}

impl PwCallError {
    /// The historical string form (the boundary type used by
    /// `RoutingBackend`'s `Result<_, String>` surface).
    pub fn into_string(self) -> String {
        self.to_string()
    }
}

enum Cmd {
    /// P1.3 — resolve one BlueZ MAC to the device's ACTUAL playback
    /// sink node names, through the authoritative graph identity
    /// (the device global's `api.bluez5.address` + the node's
    /// `device.id` edge), NOT a name convention. The reply carries
    /// every matching Audio/Sink node (an ambiguity the caller must
    /// handle) or None (no BlueZ device node exists).
    ResolveBluezSink {
        mac: String,
        reply: Sender<Result<Option<Vec<String>>, PwCallError>>,
    },
    CreateNull {
        spec: NullSpec,
        reply: Sender<Result<String, PwCallError>>,
    },
    CreateLoopback {
        spec: LoopbackSpec,
        reply: Sender<Result<String, PwCallError>>,
    },
    CreateCombined {
        spec: CombineSpec,
        reply: Sender<Result<String, PwCallError>>,
    },
    SetDefaultSink {
        name: String,
        reply: Sender<Result<(), PwCallError>>,
    },
    SetSinkVolume {
        name: String,
        percent: u32,
        reply: Sender<Result<(), PwCallError>>,
    },
    GetSinkVolume {
        name: String,
        reply: Sender<Result<Option<u32>, PwCallError>>,
    },
    VolumeProbe {
        targets: Vec<String>,
        reply: Sender<Result<VolumeProbeReport, PwCallError>>,
    },
    Unload {
        id: String,
        reply: Sender<Result<(), PwCallError>>,
    },
    ListSinks {
        reply: Sender<Result<Vec<SinkInfo>, PwCallError>>,
    },
    DefaultSink {
        reply: Sender<Result<Option<String>, PwCallError>>,
    },
    GateHold {
        reply: Sender<Result<u64, PwCallError>>,
    },
    GateRelease {
        reply: Sender<Result<u64, PwCallError>>,
    },
    GateState {
        reply: Sender<Result<RoutingGateSnapshot, PwCallError>>,
    },
    SetBranchVolume {
        linear: f32,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// ONE branch's software gain (the per-output volume strategy:
    /// hardware-served outputs hold unity here while software-served
    /// outputs carry their own gain — never one blanket gain across
    /// mixed outputs). The branch is named by its TARGET sink (the
    /// physical output's identity).
    SetBranchVolumeForTarget {
        target: String,
        linear: f32,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// One branch's LIVE channel selection (the GUI's
    /// LEFT/RIGHT/BOTH buttons).
    SetBranchChannel {
        source: String,
        mode: crate::routing::ChannelMode,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// Read one sink's effective volume state (linear + mute +
    /// hardware flag) — the system volume authority's observation.
    ObserveSink {
        name: String,
        reply: Sender<Result<Option<crate::routing::SinkObservation>, PwCallError>>,
    },
    /// Set one sink's volume as the LINEAR amplitude (the desktop
    /// mirror path — no percent round trip).
    SetSinkVolumeLinear {
        name: String,
        linear: f32,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// Set one sink's mute flag (volumes preserved).
    SetSinkMute {
        name: String,
        muted: bool,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// Watch one node's Props FOREVER: every Props param event for the
    /// named node is broadcast to the event listeners as a
    /// [`PulseEvent::Sink`] change (the hardware-volume bridge's
    /// receive surface). Idempotent: an existing watch is a no-op.
    WatchNodeProps {
        name: String,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// Read one node's Props AS PARSED (the full ParsedVolumes,
    /// including softVolumes — the bridge's guard check needs the
    /// soft vector, which SinkObservation drops). Verified by the
    /// sync round trip (the listener's cache answers).
    ReadNodeProps {
        name: String,
        reply: Sender<Result<Option<ParsedVolumes>, PwCallError>>,
    },
    /// Publish the CONFIRMED hardware volume on one node: the Props
    /// pod carries channelVolumes (HARDWARE-flagged, the aid's linear
    /// volume) and softVolumes = UNITY (the software-attenuation
    /// guard). Verified by read-back like every write.
    SetNodeHardwareVolume {
        name: String,
        channel_volumes: Vec<f32>,
        muted: bool,
        reply: Sender<Result<(), PwCallError>>,
    },
    /// P3 (PipeWire-mediated volume) — probe one node's ROUTE for the
    /// transport hardware-volume surface: the node's `Route` param
    /// carries a nested Props object whose `channelVolumes` may be
    /// HARDWARE-flagged with a read-only `volumeStep` (PipeWire's
    /// bluez5 device exposes exactly this when the transport's volume
    /// property is active — the source-verified detection basis).
    /// The answer is a round-trip-verified enum of the CURRENT route.
    ReadNodeRoute {
        name: String,
        reply: Sender<Result<Option<ParsedVolumes>, PwCallError>>,
    },
    Shutdown,
}

impl NativeBackend {
    /// Connect to the PipeWire server (the session's ONE native
    /// context). Fails when the server socket is absent — the
    /// selection layer then applies `AUDIO.NATIVE_FALLBACK_POLICY`.
    ///
    /// Every PipeWire object is created on the loop thread, which
    /// runs the main loop; this call returns once the connection and
    /// the registry listener are up (or the attempt failed).
    pub fn connect() -> Result<Self, String> {
        Self::connect_with_call_timeout(CALL_TIMEOUT)
    }

    /// r17 (`AUDIO.PIPEWIRE_CALL_TIMEOUT_S`): the per-call answer
    /// deadline. `0` is the unbounded sentinel — the wait is
    /// `recv_timeout(Duration::MAX)` (no timeout arm; shutdown tears
    /// the channel down and errors at once).
    pub fn connect_with_call_timeout(call_timeout: Duration) -> Result<Self, String> {
        pw::init();
        let (cmd_tx, cmd_rx) = pw::channel::channel::<Cmd>();
        let inner = Arc::new(Inner {
            cmd_tx: cmd_tx.clone(),
            sinks: Mutex::new(Vec::new()),
            default_sink: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            disconnected: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();
        {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new()
                .name("asha-pw-backend".into())
                .spawn(move || run_backend(inner, cmd_rx, ready_tx))
                .map_err(|e| e.to_string())?;
        }
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(NativeBackend {
                _loop_guard: Arc::new(LoopGuard(cmd_tx)),
                inner,
                call_timeout: if call_timeout.is_zero() {
                    Duration::MAX
                } else {
                    call_timeout
                },
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("pipewire backend thread did not become ready".to_string()),
        }
    }

    fn call<T>(
        &self,
        make: impl FnOnce(Sender<Result<T, PwCallError>>) -> Cmd,
    ) -> Result<T, PwCallError> {
        if self.inner.disconnected.load(Ordering::SeqCst) {
            return Err(PwCallError::BackendUnavailable(
                "the PipeWire server connection was lost (ServerRestarted)".to_owned(),
            ));
        }
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(make(tx))
            .map_err(|_| PwCallError::BackendUnavailable("backend loop gone".to_owned()))?;
        rx.recv_timeout(self.call_timeout).map_err(|_| {
            PwCallError::OperationFailed(format!(
                "the native backend did not answer within {:.0} s",
                self.call_timeout.as_secs_f64()
            ))
        })?
    }
}

impl Inner {
    fn broadcast(&self, event: PulseEvent) {
        let mut listeners = self.listeners.lock_recover();
        listeners.retain(|tx| tx.send(event.clone()).is_ok());
    }

    fn set_default_sink(&self, name: Option<String>) {
        *self.default_sink.lock_recover() = name;
    }
}

/// Everything the loop thread's callbacks share.
struct LoopCtx {
    inner: Arc<Inner>,
    core: pw::core::CoreRc,
    registry: pw::registry::RegistryRc,
    graph: Rc<RefCell<Graph>>,
}

/// The loop thread body: builds every PipeWire object, registers the
/// registry/core listeners and the command channel, then RUNS the
/// loop until a Shutdown command or a lost connection.
fn run_backend(
    inner: Arc<Inner>,
    cmd_rx: pw::channel::Receiver<Cmd>,
    ready: Sender<Result<(), String>>,
) {
    let fail = |msg: String| {
        inner.disconnected.store(true, Ordering::SeqCst);
        let _ = ready.send(Err(msg));
    };
    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(m) => m,
        Err(e) => return fail(format!("pipewire main loop failed: {e}")),
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(c) => c,
        Err(e) => return fail(format!("pipewire context failed: {e}")),
    };
    let core = match context.connect_rc(None) {
        Ok(c) => c,
        Err(e) => return fail(format!("pipewire core connect failed: {e}")),
    };
    let registry = match core.get_registry_rc() {
        Ok(r) => r,
        Err(e) => return fail(format!("registry failed: {e}")),
    };

    let graph = Rc::new(RefCell::new(Graph::new()));
    let ctx = Rc::new(LoopCtx {
        inner: Arc::clone(&inner),
        core: core.clone(),
        registry: registry.clone(),
        graph: Rc::clone(&graph),
    });

    // The registry listener: the `pactl subscribe` replacement AND the
    // graph bookkeeping (nodes, ports, links, devices, metadata).
    {
        let ctx_global = Rc::clone(&ctx);
        let ctx_remove = Rc::clone(&ctx);
        let _registry_listener = registry
            .add_listener_local()
            .global(move |obj| on_global(&ctx_global, obj))
            .global_remove(move |id| on_global_remove(&ctx_remove, id))
            .register();
        // The attached listener must live as long as the loop.
        std::mem::forget(_registry_listener);
    }

    // The core listener: the error marker (EPIPE on PW_ID_CORE) and
    // the `done` dispatch (every server-acknowledged operation's
    // completion).
    {
        let ctx_error = Rc::clone(&ctx);
        let ctx_done = Rc::clone(&ctx);
        let err_quit = mainloop.clone();
        let _core_listener = core
            .add_listener_local()
            .error(move |id, _seq, res, _msg| {
                if id == pw::core::PW_ID_CORE && res == -EPIPE {
                    ctx_error.inner.disconnected.store(true, Ordering::SeqCst);
                    ctx_error.inner.broadcast(PulseEvent::ServerRestarted);
                    err_quit.quit();
                }
            })
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE {
                    on_done(&ctx_done, seq);
                }
            })
            .register();
        std::mem::forget(_core_listener);
    }

    // The command channel, served on this loop. The attached receiver
    // owns the loop's event source: it must live as long as the loop.
    let cmd_ctx = Rc::clone(&ctx);
    let cmd_quit = mainloop.clone();
    let _attached = cmd_rx.attach(mainloop.loop_(), move |cmd| {
        handle_cmd(cmd, &cmd_ctx, &cmd_quit);
    });
    std::mem::forget(_attached);

    let _ = ready.send(Ok(()));
    mainloop.run();
    // The loop ended (Shutdown or a lost server): later calls fail
    // fast instead of waiting on a loop that no longer runs.
    inner.disconnected.store(true, Ordering::SeqCst);
}
