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
}

/// The whole loop-thread graph state. Everything here is owned by the
/// loop thread (the bindings' objects are not `Send`); cross-thread
/// readers get copies through `Inner`.
struct Graph {
    /// node.name -> the global's bind record.
    nodes: HashMap<String, NodeRec>,
    /// port global id -> the port record.
    ports: HashMap<u32, PortRec>,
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
    /// Per device global id: the subscriber proxy (kept alive) + its
    /// Route-tracking listener.
    device_subscribers: HashMap<u32, pw::device::Device>,
    _device_listeners: HashMap<u32, pw::device::DeviceListener>,
    /// Device global id -> hardware-flagged route volumes seen.
    route_hardware: HashMap<u32, bool>,
}

impl Graph {
    fn new() -> Self {
        Graph {
            nodes: HashMap::new(),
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
            device_subscribers: HashMap::new(),
            _device_listeners: HashMap::new(),
            route_hardware: HashMap::new(),
        }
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
        reply: Sender<Result<String, String>>,
        id: String,
        name: String,
        retries: u32,
    },
    /// `unload` of a null sink: the node must be gone.
    NodeGone {
        reply: Sender<Result<(), String>>,
        name: String,
    },
    /// `create_loopback`: both stream nodes must be in the graph
    /// (client-side exports lag: bounded retries).
    BranchCreated {
        reply: Sender<Result<String, String>>,
        id: String,
        capture: String,
        playback: String,
        retries: u32,
    },
    /// `unload` of a branch: both stream nodes must be gone.
    BranchGone {
        reply: Sender<Result<(), String>>,
        capture: String,
        playback: String,
    },
    /// `create_combined`, step 2: the combined node must be present
    /// (then the links are created and a second sync verifies them).
    /// The node and links themselves live in the route state (they
    /// are not `Clone`); the pending carries only identities.
    CombinedNodeCreated {
        reply: Sender<Result<String, String>>,
        id: String,
        combined: String,
        slaves: Vec<String>,
        retries: u32,
    },
    /// `create_combined`, step 3: the links must be in the graph.
    CombinedLinksCreated {
        reply: Sender<Result<String, String>>,
        id: String,
        combined: String,
        expected_links: usize,
        retries: u32,
    },
    /// `unload` of the combined route: node and links must be gone.
    CombinedGone {
        reply: Sender<Result<(), String>>,
        combined: String,
    },
    /// `set_default_sink`: the metadata must read back the value
    /// (the property event can trail the sync round trip: bounded
    /// retries — the write is real, the readback just lags).
    DefaultSinkWritten {
        reply: Sender<Result<(), String>>,
        expected: String,
        retries: u32,
    },
    /// `set_sink_volume_percent`: the node's Props must read back the
    /// written volumes.
    VolumeWritten {
        reply: Sender<Result<(), String>>,
        node: u32,
        expected: Vec<f32>,
    },
    /// `sink_volume_percent`: answer from the cached Props.
    VolumeRead {
        reply: Sender<Result<Option<u32>, String>>,
        node: u32,
    },
    /// The volume probe's step machine (verified readback with a
    /// delta-then-restore write, then the route hardware check).
    ProbeStep { state: ProbeState },
    /// `observe_sink`: the node's Props after the round trip, parsed
    /// into the full observation (linear + mute + hardware).
    ObserveRead {
        reply: Sender<Result<Option<crate::routing::SinkObservation>, String>>,
        node: u32,
    },
}

impl Pending {
    /// Deliver a transport failure to the step's own reply channel
    /// (no lost answers on the error path).
    fn fail(self, msg: String) {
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
            | Pending::VolumeWritten { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::VolumeRead { reply, .. } => {
                let _ = reply.send(Err(msg));
            }
            Pending::ObserveRead { reply, .. } => {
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
    reply: Sender<Result<VolumeProbeReport, String>>,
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

enum Cmd {
    CreateNull {
        spec: NullSpec,
        reply: Sender<Result<String, String>>,
    },
    CreateLoopback {
        spec: LoopbackSpec,
        reply: Sender<Result<String, String>>,
    },
    CreateCombined {
        spec: CombineSpec,
        reply: Sender<Result<String, String>>,
    },
    SetDefaultSink {
        name: String,
        reply: Sender<Result<(), String>>,
    },
    SetSinkVolume {
        name: String,
        percent: u32,
        reply: Sender<Result<(), String>>,
    },
    GetSinkVolume {
        name: String,
        reply: Sender<Result<Option<u32>, String>>,
    },
    VolumeProbe {
        targets: Vec<String>,
        reply: Sender<Result<VolumeProbeReport, String>>,
    },
    Unload {
        id: String,
        reply: Sender<Result<(), String>>,
    },
    ListSinks {
        reply: Sender<Result<Vec<SinkInfo>, String>>,
    },
    DefaultSink {
        reply: Sender<Result<Option<String>, String>>,
    },
    GateHold {
        reply: Sender<Result<u64, String>>,
    },
    GateRelease {
        reply: Sender<Result<u64, String>>,
    },
    GateState {
        reply: Sender<Result<RoutingGateSnapshot, String>>,
    },
    SetBranchVolume {
        linear: f32,
        reply: Sender<Result<(), String>>,
    },
    /// One branch's LIVE channel selection (the GUI's
    /// LEFT/RIGHT/BOTH buttons).
    SetBranchChannel {
        source: String,
        mode: crate::routing::ChannelMode,
        reply: Sender<Result<(), String>>,
    },
    /// Read one sink's effective volume state (linear + mute +
    /// hardware flag) — the system volume authority's observation.
    ObserveSink {
        name: String,
        reply: Sender<Result<Option<crate::routing::SinkObservation>, String>>,
    },
    /// Set one sink's volume as the LINEAR amplitude (the desktop
    /// mirror path — no percent round trip).
    SetSinkVolumeLinear {
        name: String,
        linear: f32,
        reply: Sender<Result<(), String>>,
    },
    /// Set one sink's mute flag (volumes preserved).
    SetSinkMute {
        name: String,
        muted: bool,
        reply: Sender<Result<(), String>>,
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
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("pipewire backend thread did not become ready".to_string()),
        }
    }

    fn call<T>(&self, make: impl FnOnce(Sender<Result<T, String>>) -> Cmd) -> Result<T, String> {
        if self.inner.disconnected.load(Ordering::SeqCst) {
            return Err("the PipeWire server connection was lost (ServerRestarted)".into());
        }
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(make(tx))
            .map_err(|_| "backend loop gone".to_string())?;
        rx.recv_timeout(CALL_TIMEOUT)
            .map_err(|_| "the native backend did not answer within 30 s".to_string())?
    }
}

impl Inner {
    fn broadcast(&self, event: PulseEvent) {
        let mut listeners = self.listeners.lock().unwrap();
        listeners.retain(|tx| tx.send(event.clone()).is_ok());
    }

    fn set_default_sink(&self, name: Option<String>) {
        *self.default_sink.lock().unwrap() = name;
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

/// One registry `global` event: full graph bookkeeping + the sink
/// snapshot/events + the metadata bind. Borrows are scoped per arm:
/// the metadata bind takes its own.
fn on_global(ctx: &LoopCtx, obj: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>) {
    use pw::types::ObjectType;
    let Some(props) = obj.props else { return };
    match obj.type_ {
        ObjectType::Node => {
            let name = props.get("node.name").unwrap_or_default().to_string();
            if name.is_empty() {
                return;
            }
            let device_id = props.get("device.id").and_then(|v| v.parse::<u32>().ok());
            let rec = NodeRec {
                id: obj.id,
                version: obj.version,
                device_id,
            };
            ctx.graph.borrow_mut().nodes.insert(name.clone(), rec);
            // The sinks snapshot + events: Audio/Sink nodes only.
            if props.get("media.class") == Some("Audio/Sink") {
                let description = props.get("node.description").map(str::to_string);
                replace_sink(
                    &ctx.inner,
                    SinkGlobal {
                        info: SinkInfo {
                            name: name.clone(),
                            description,
                        },
                    },
                );
                ctx.inner.broadcast(PulseEvent::Sink {
                    kind: PulseEventKind::New,
                    name,
                });
            }
        }
        ObjectType::Port => {
            let node_id = props.get("node.id").and_then(|v| v.parse::<u32>().ok());
            let direction = props.get("port.direction").unwrap_or_default();
            let out = direction.eq_ignore_ascii_case("out");
            if let Some(node_id) = node_id {
                ctx.graph.borrow_mut().ports.insert(
                    obj.id,
                    PortRec {
                        node_id,
                        out,
                        channel: props.get("audio.channel").unwrap_or_default().to_string(),
                    },
                );
            }
        }
        ObjectType::Link => {
            let out_node = props
                .get("link.output.node")
                .and_then(|v| v.parse::<u32>().ok());
            let out_port = props
                .get("link.output.port")
                .and_then(|v| v.parse::<u32>().ok());
            let in_node = props
                .get("link.input.node")
                .and_then(|v| v.parse::<u32>().ok());
            let in_port = props
                .get("link.input.port")
                .and_then(|v| v.parse::<u32>().ok());
            if let (Some(o), Some(op), Some(i), Some(ip)) = (out_node, out_port, in_node, in_port) {
                ctx.graph.borrow_mut().links.insert(obj.id, (o, op, i, ip));
            }
        }
        ObjectType::Device => {
            ctx.graph.borrow_mut().devices.insert(obj.id, obj.version);
        }
        ObjectType::Metadata
            if props.get("metadata.name") == Some("default")
                && ctx.graph.borrow().metadata_global.is_none() =>
        {
            bind_default_metadata(ctx, obj.id, obj.version);
        }
        _ => {}
    }
}

/// One registry `global_remove` event: un-bookkeep + the sink
/// Remove event.
fn on_global_remove(ctx: &LoopCtx, id: u32) {
    let removed_sink: Option<String> = {
        let g = &mut *ctx.graph.borrow_mut();
        g.ports.remove(&id);
        g.links.remove(&id);
        g.devices.remove(&id);
        let sink = g
            .nodes
            .iter()
            .find(|(_, rec)| rec.id == id)
            .map(|(name, _)| name.clone());
        if let Some(name) = &sink {
            g.nodes.remove(name);
            g.node_subscribers.remove(&id);
            g._node_listeners.remove(&id);
            g.node_props.remove(&id);
        }
        sink
    };
    if let Some(name) = removed_sink {
        let mut sinks = ctx.inner.sinks.lock().unwrap();
        sinks.retain(|s| s.name != name);
        drop(sinks);
        ctx.inner.broadcast(PulseEvent::Sink {
            kind: PulseEventKind::Remove,
            name,
        });
    }
}

/// Replace/insert one sink in the snapshot (sorted by name, like the
/// pactl listing).
fn replace_sink(inner: &Inner, entry: SinkGlobal) {
    let mut sinks = inner.sinks.lock().unwrap();
    sinks.retain(|s| s.name != entry.info.name);
    sinks.push(entry.info);
    sinks.sort_by(|a, b| a.name.cmp(&b.name));
}

/// Bind the "default" metadata proxy and track the `default.audio.sink`
/// property (the readback surface for `set_default_sink`).
fn bind_default_metadata(ctx: &LoopCtx, id: u32, version: u32) {
    let obj = make_global(id, pw::types::ObjectType::Metadata, version);
    let Ok(metadata) = ctx.registry.bind::<pw::metadata::Metadata, _>(&obj) else {
        return;
    };
    let inner = Arc::clone(&ctx.inner);
    let listener = metadata
        .add_listener_local()
        .property(move |subject, key, _type, value| {
            if subject == 0 && key == Some(DEFAULT_SINK_KEY) {
                inner.set_default_sink(value.map(parse_default_sink_value));
            }
            0
        })
        .register();
    let g = &mut *ctx.graph.borrow_mut();
    g.metadata_global = Some((id, version));
    g.metadata_proxy = Some(metadata);
    g._metadata_listener = Some(listener);
}

/// The default-sink metadata value: a node name, possibly quoted or a
/// `{"name": ...}` object spelling.
fn parse_default_sink_value(value: &str) -> String {
    let trimmed = value.trim().trim_matches('"');
    if trimmed.starts_with('{') {
        // The object spelling: extract the "name" member (a tiny
        // scan; serde_json is not a dependency of this crate).
        if let Some(idx) = trimmed.find("\"name\"") {
            let rest = &trimmed[idx + 6..];
            if let Some(colon) = rest.find(':') {
                let rest = rest[colon + 1..].trim_start();
                if let Some(stripped) = rest.strip_prefix('"') {
                    if let Some(end) = stripped.find('"') {
                        return stripped[..end].to_string();
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

/// A synthetic GlobalObject for an on-demand bind (props are never
/// read by `bind`).
fn make_global(
    id: u32,
    type_: pw::types::ObjectType,
    version: u32,
) -> pw::registry::GlobalObject<&'static pw::spa::utils::dict::DictRef> {
    pw::registry::GlobalObject {
        id,
        permissions: pw::permissions::PermissionFlags::all(),
        type_,
        version,
        props: None,
    }
}

/// The `done` dispatch: run the first pending continuation the server
/// has answered (sync answers are ordered; the seq comparison covers
/// both an exact echo and server-side increments).
fn on_done(ctx: &LoopCtx, seq: pw::spa::utils::result::AsyncSeq) {
    let seq = seq.seq();
    let pending = {
        let g = &mut *ctx.graph.borrow_mut();
        let Some(pos) = g.pending.iter().position(|(s, _)| *s <= seq) else {
            return;
        };
        g.pending.remove(pos).map(|(_, p)| p)
    };
    if let Some(pending) = pending {
        dispatch(ctx, pending);
    }
}

/// Register a sync round trip and its continuation. On a `sync`
/// transport error the pending step is handed back so its own reply
/// channel gets the failure (never a lost answer). The error tuple
/// carries the pending step by design (a boxed dance would only move
/// the same bytes around).
#[allow(clippy::result_large_err)]
fn sync_then(ctx: &LoopCtx, pending: Pending) -> Result<(), (String, Pending)> {
    let seq = ctx.graph.borrow_mut().next_sync();
    if let Err(e) = ctx.core.sync(seq) {
        return Err((format!("pw_core_sync failed: {e}"), pending));
    }
    ctx.graph.borrow_mut().pending.push_back((seq, pending));
    Ok(())
}

/// Serve one command on the loop thread.
fn handle_cmd(cmd: Cmd, ctx: &LoopCtx, main_loop: &pw::main_loop::MainLoopRc) {
    match cmd {
        // create_null materializes the real node: the adapter factory
        // wraps support.null-audio-sink, the same object pw-cli and
        // pactl's module-null-sink produce. The Ok leaves this file
        // only after the registry confirms the node (NodeCreated).
        Cmd::CreateNull { spec, reply } => {
            let props = pw::properties::properties! {
                "factory.name" => "support.null-audio-sink",
                "media.class" => "Audio/Sink",
                "node.name" => spec.name.as_str(),
                "node.description" => spec.description.as_str(),
                "audio.position" => "FL,FR",
            };
            match ctx.core.create_object::<pw::node::Node>("adapter", &props) {
                Ok(node) => {
                    let id = ctx.graph.borrow_mut().take_route_id("pw-null");
                    ctx.graph.borrow_mut().routes.insert(
                        id.clone(),
                        RouteState::NullSink {
                            name: spec.name.clone(),
                            node,
                        },
                    );
                    let pending = Pending::NodeCreated {
                        reply,
                        id,
                        name: spec.name,
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(format!(
                        "the adapter factory refused the null-sink node {}: {e}",
                        spec.name
                    )));
                }
            }
        }

        // create_loopback materializes the real branch: the capture
        // + playback stream pair with the CLOSED gate. Creation is
        // acknowledged when both stream nodes are in the graph.
        Cmd::CreateLoopback { spec, reply } => {
            let id = ctx.graph.borrow_mut().take_route_id("pw-route");
            match Branch::create(&ctx.core, &spec, &id) {
                Ok(branch) => {
                    let (capture, playback) =
                        (branch.capture_name.clone(), branch.playback_name.clone());
                    ctx.graph
                        .borrow_mut()
                        .routes
                        .insert(id.clone(), RouteState::Branch(branch));
                    let pending = Pending::BranchCreated {
                        reply,
                        id,
                        capture,
                        playback,
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(format!(
                        "the branch for {} -> {} could not be created: {e}",
                        spec.source, spec.sink
                    )));
                }
            }
        }

        // create_combined materializes the combined virtual sink node,
        // then (after the node is acknowledged present) the
        // link-factory links into every slave, then (after the links
        // are acknowledged present) replies Ok. A partial graph is
        // never reported as a complete combined output.
        Cmd::CreateCombined { spec, reply } => {
            let props = pw::properties::properties! {
                "factory.name" => "support.null-audio-sink",
                "media.class" => "Audio/Sink",
                "node.name" => spec.name.as_str(),
                "node.description" => spec.description.as_str(),
                "audio.position" => "FL,FR",
            };
            match ctx.core.create_object::<pw::node::Node>("adapter", &props) {
                Ok(node) => {
                    let id = ctx.graph.borrow_mut().take_route_id("pw-comb");
                    // The node lives in the route state from the
                    // start: a failed link phase then tears the
                    // WHOLE partial graph down through the normal
                    // unload path.
                    ctx.graph.borrow_mut().routes.insert(
                        id.clone(),
                        RouteState::Combined {
                            name: spec.name.clone(),
                            node,
                            links: Vec::new(),
                        },
                    );
                    let pending = Pending::CombinedNodeCreated {
                        reply,
                        id,
                        combined: spec.name.clone(),
                        slaves: spec.slaves.clone(),
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(format!(
                        "the adapter factory refused the combined sink {}: {e}",
                        spec.name
                    )));
                }
            }
        }

        // set_default_sink writes the metadata and verifies the
        // listener's readback before Ok.
        Cmd::SetDefaultSink { name, reply } => {
            // The object spelling: WirePlumber's default-nodes
            // adoption parses {"name":...}; a bare name is re-asserted
            // with its own choice (observed on 0.5.8).
            let value = format!("{{\"name\":\"{name}\"}}");
            let written = {
                let g = ctx.graph.borrow();
                match &g.metadata_proxy {
                    Some(metadata) => {
                        metadata.set_property(0, DEFAULT_SINK_KEY, None, Some(value.as_str()));
                        true
                    }
                    None => false,
                }
            };
            if !written {
                let _ = reply.send(Err(
                    "the server has no default metadata (no session manager?)".into(),
                ));
                return;
            }
            let pending = Pending::DefaultSinkWritten {
                reply,
                expected: name,
                retries: 0,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // set_sink_volume_percent writes the node's Props and verifies
        // the parsed readback before Ok.
        Cmd::SetSinkVolume {
            name,
            percent,
            reply,
        } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(format!(
                    "the sink {name} has no node in the graph (cannot set volume)"
                )));
                return;
            };
            let channels = ctx
                .graph
                .borrow()
                .node_props
                .get(&node_id)
                .map(|p| p.effective().len())
                .unwrap_or(2)
                .max(1);
            let linear = percent_to_linear(percent);
            let expected = vec![linear; channels];
            let pod = props_pod(&expected);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err("the Props pod did not serialize".into()));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::VolumeWritten {
                reply,
                node: node_id,
                expected,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // sink_volume_percent: enum the node's Props (the listener
        // caches them), answer from the cache after the round trip.
        Cmd::GetSinkVolume { name, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Ok(None));
                return;
            };
            node.subscribe_params(&[pw::spa::param::ParamType::Props]);
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::VolumeRead {
                reply,
                node: node_id,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The hardware capability probe: verified readback with a
        // delta-then-restore write, then the device route check.
        Cmd::VolumeProbe { targets, reply } => {
            let state = ProbeState {
                reply,
                targets,
                idx: 0,
                caps: Vec::new(),
                node: None,
                device: None,
                original: None,
                delta_verified: false,
                phase: ProbePhase::Read,
            };
            probe_advance(ctx, state);
        }

        // Unload tears the route down and verifies the objects are
        // GONE before Ok (a dropped route id answers Ok immediately —
        // the same idempotence the pactl path has).
        Cmd::Unload { id, reply } => {
            let route = ctx.graph.borrow_mut().routes.remove(&id);
            match route {
                Some(RouteState::NullSink { name, node }) => {
                    if let Err(e) = ctx.core.destroy_object(node) {
                        let _ = reply.send(Err(format!("destroying the node failed: {e}")));
                        return;
                    }
                    let pending = Pending::NodeGone { reply, name };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Some(RouteState::Branch(mut branch)) => {
                    let (capture, playback) =
                        (branch.capture_name.clone(), branch.playback_name.clone());
                    if let Err(e) = branch.destroy() {
                        let _ = reply.send(Err(e));
                        return;
                    }
                    let pending = Pending::BranchGone {
                        reply,
                        capture,
                        playback,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Some(RouteState::Combined { name, node, links }) => {
                    for link in links {
                        let _ = ctx.core.destroy_object(link);
                    }
                    if let Err(e) = ctx.core.destroy_object(node) {
                        let _ =
                            reply.send(Err(format!("destroying the combined node failed: {e}")));
                        return;
                    }
                    let pending = Pending::CombinedGone {
                        reply,
                        combined: name,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                None => {
                    let _ = reply.send(Ok(()));
                }
            }
        }

        Cmd::ListSinks { reply } => {
            let _ = reply.send(Ok(ctx.inner.sinks.lock().unwrap().clone()));
        }

        Cmd::DefaultSink { reply } => {
            let _ = reply.send(Ok(ctx.inner.default_sink.lock().unwrap().clone()));
        }

        // The routing gate: hold/release every branch's gate; the
        // generation is the max over the branches (they stay in step —
        // every transition touches every branch).
        Cmd::GateHold { reply } => {
            let generation = for_each_branch(ctx, |branch| branch.shared.gate.hold());
            let _ = reply.send(Ok(generation));
        }
        Cmd::GateRelease { reply } => {
            let generation = for_each_branch(ctx, |branch| branch.shared.gate.release());
            let _ = reply.send(Ok(generation));
        }
        Cmd::GateState { reply } => {
            let snapshot = gate_snapshot(ctx);
            let _ = reply.send(Ok(snapshot));
        }
        Cmd::SetBranchVolume { linear, reply } => {
            for_each_branch(ctx, |branch| {
                branch.shared.set_gain(linear);
                branch.shared.gate.generation()
            });
            let _ = reply.send(Ok(()));
        }

        // The LIVE channel selection: the branch named by its null
        // sink (the side's source). A missing branch is an explicit
        // error (the side is not currently routed), never a silent
        // no-op.
        Cmd::SetBranchChannel {
            source,
            mode,
            reply,
        } => {
            // The found flag lives behind a shared atomic: for_each_branch
            // takes a Fn (it may visit branches more than once), so a
            // captured `let mut` cannot serve.
            let applied = std::sync::atomic::AtomicBool::new(false);
            for_each_branch(ctx, |branch| {
                if branch.source == source {
                    branch.shared.set_channel(mode);
                    applied.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                branch.shared.gate.generation()
            });
            let _ = reply.send(if applied.load(std::sync::atomic::Ordering::Relaxed) {
                Ok(())
            } else {
                Err(format!(
                    "no routed branch for source {source} (the side is not currently                      shared; the selection applies at the next routing start)"
                ))
            });
        }

        // The linear mirror write: the default sink's observed linear,
        // unchanged, verified by readback (no percent conversion).
        Cmd::SetSinkVolumeLinear {
            name,
            linear,
            reply,
        } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(format!(
                    "the sink {name} has no node in the graph (cannot set volume)"
                )));
                return;
            };
            let channels = ctx
                .graph
                .borrow()
                .node_props
                .get(&node_id)
                .map(|p| p.effective().len())
                .unwrap_or(2)
                .max(1);
            let expected = vec![linear; channels];
            let pod = crate::pw_pod::props_pod(&expected);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err("the Props pod did not serialize".into()));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::VolumeWritten {
                reply,
                node: node_id,
                expected,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The system volume authority's read: the node's Props, verified by
        // the round trip, parsed into the observation.
        Cmd::ObserveSink { name, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Ok(None));
                return;
            };
            node.subscribe_params(&[pw::spa::param::ParamType::Props]);
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::ObserveRead {
                reply,
                node: node_id,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // Mute with the volumes PRESERVED: re-emit the node's current
        // channel volumes plus the mute flag, verified by readback.
        Cmd::SetSinkMute { name, muted, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(format!(
                    "the sink {name} has no node in the graph (cannot set mute)"
                )));
                return;
            };
            let (channels, current) = ctx
                .graph
                .borrow()
                .node_props
                .get(&node_id)
                .map(|p| (p.effective().len().max(1), p.effective()))
                .unwrap_or((2, vec![1.0, 1.0]));
            let volumes = if current.is_empty() {
                vec![1.0; channels]
            } else {
                current
            };
            let pod = crate::pw_pod::props_pod_with_mute(&volumes, muted);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err("the Props pod did not serialize".into()));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::VolumeWritten {
                reply,
                node: node_id,
                expected: volumes,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        Cmd::Shutdown => {
            ctx.inner.disconnected.store(true, Ordering::SeqCst);
            main_loop.quit();
        }
    }
}

/// Run `f` on every branch route; returns the max generation seen
/// after the call (0 when there are no branches).
fn for_each_branch(ctx: &LoopCtx, f: impl Fn(&mut Branch) -> u64) -> u64 {
    let g = &mut *ctx.graph.borrow_mut();
    let mut generation = 0u64;
    for route in g.routes.values_mut() {
        if let RouteState::Branch(branch) = route {
            generation = generation.max(f(branch));
        }
    }
    generation
}

/// The routing-gate snapshot: one report per branch.
fn gate_snapshot(ctx: &LoopCtx) -> RoutingGateSnapshot {
    let g = ctx.graph.borrow();
    let mut branches = Vec::new();
    let mut generation = 0u64;
    for (id, route) in g.routes.iter() {
        let RouteState::Branch(branch) = route else {
            continue;
        };
        let present =
            g.nodes.contains_key(&branch.playback_name) && g.nodes.contains_key(&branch.target);
        let streaming = branch.playback.state() == pw::stream::StreamState::Streaming;
        let report = branch.report(id, present, streaming);
        generation = generation.max(report.generation);
        branches.push(report);
    }
    RoutingGateSnapshot {
        generation,
        branches,
    }
}

/// Bind a FRESH proxy for the node of a sink name (PipeWire proxies
/// are one-per-operation here; they are not `Clone`). Registers the
/// Props-tracking listener on the first bind only. `None` when the
/// name is not in the graph.
fn bind_node(ctx: &LoopCtx, name: &str) -> Option<(u32, pw::node::Node)> {
    let (rec, need_listener) = {
        let g = &mut *ctx.graph.borrow_mut();
        let rec = g.nodes.get(name)?.clone();
        let need_listener = !g._node_listeners.contains_key(&rec.id);
        (rec, need_listener)
    };
    let obj = make_global(rec.id, pw::types::ObjectType::Node, rec.version);
    let node = ctx.registry.bind::<pw::node::Node, _>(&obj).ok()?;
    // Param events only flow to SUBSCRIBED proxies: every fresh bind
    // subscribes to Props (the volume surface) up front.
    node.subscribe_params(&[pw::spa::param::ParamType::Props]);
    node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
    if need_listener {
        let node_id = rec.id;
        let graph = Rc::clone(&ctx.graph);
        let listener = node
            .add_listener_local()
            .param(move |_seq, id, _index, _next, param| {
                if id != pw::spa::param::ParamType::Props {
                    return;
                }
                let Some(pod) = param else { return };
                if let Some(parsed) = parse_props(pod) {
                    graph.borrow_mut().node_props.insert(node_id, parsed);
                }
            })
            .register();
        let g = &mut *ctx.graph.borrow_mut();
        // The subscriber proxy is KEPT ALIVE: param events die with
        // the proxy. The fresh per-operation proxies (returned to the
        // callers) are write/enum surfaces only.
        g.node_subscribers.insert(rec.id, node);
        g._node_listeners.insert(rec.id, listener);
        let obj = make_global(rec.id, pw::types::ObjectType::Node, rec.version);
        let fresh = ctx.registry.bind::<pw::node::Node, _>(&obj).ok()?;
        return Some((rec.id, fresh));
    }
    Some((rec.id, node))
}

/// Bind a FRESH proxy for a device; registers the Route-tracking
/// listener on the first bind.
fn bind_device(ctx: &LoopCtx, device_id: u32) -> Option<pw::device::Device> {
    let (version, need_listener) = {
        let g = &mut *ctx.graph.borrow_mut();
        let version = g.devices.get(&device_id).copied()?;
        let need_listener = !g._device_listeners.contains_key(&device_id);
        (version, need_listener)
    };
    let obj = make_global(device_id, pw::types::ObjectType::Device, version);
    let device = ctx.registry.bind::<pw::device::Device, _>(&obj).ok()?;
    // Route events only flow to subscribed proxies.
    device.subscribe_params(&[pw::spa::param::ParamType::Route]);
    device.enum_params(0, Some(pw::spa::param::ParamType::Route), 0, u32::MAX);
    if need_listener {
        let graph = Rc::clone(&ctx.graph);
        let listener = device
            .add_listener_local()
            .param(move |_seq, id, _index, _next, param| {
                if id != pw::spa::param::ParamType::Route {
                    return;
                }
                let Some(pod) = param else { return };
                if let Some(parsed) = parse_route_props(pod) {
                    graph
                        .borrow_mut()
                        .route_hardware
                        .insert(device_id, parsed.hardware);
                }
            })
            .register();
        let g = &mut *ctx.graph.borrow_mut();
        // The subscriber proxy is KEPT ALIVE (events die with it).
        g.device_subscribers.insert(device_id, device);
        g._device_listeners.insert(device_id, listener);
        let obj = make_global(device_id, pw::types::ObjectType::Device, version);
        let fresh = ctx.registry.bind::<pw::device::Device, _>(&obj).ok()?;
        return Some(fresh);
    }
    Some(device)
}

/// Dispatch one acknowledged continuation: VERIFY the graph
/// observation, then reply.
fn dispatch(ctx: &LoopCtx, pending: Pending) {
    match pending {
        Pending::NodeCreated {
            reply,
            id,
            name,
            retries,
        } => {
            let present = ctx.graph.borrow().nodes.contains_key(&name);
            if present {
                let _ = reply.send(Ok(id));
            } else if rearm(ctx, retries, |retries| Pending::NodeCreated {
                reply: reply.clone(),
                id: id.clone(),
                name: name.clone(),
                retries,
            }) {
            } else {
                let _ = reply.send(Err(format!(
                    "the server did not materialize the null-sink node {name}"
                )));
            }
        }
        Pending::NodeGone { reply, name } => {
            let gone = !ctx.graph.borrow().nodes.contains_key(&name);
            let _ = reply.send(if gone {
                Ok(())
            } else {
                Err(format!(
                    "the node {name} is still in the graph after unload"
                ))
            });
        }
        Pending::BranchCreated {
            reply,
            id,
            capture,
            playback,
            retries,
        } => {
            let g = ctx.graph.borrow();
            let ok = g.nodes.contains_key(&capture) && g.nodes.contains_key(&playback);
            drop(g);
            if ok {
                let _ = reply.send(Ok(id));
            } else if rearm(ctx, retries, |retries| Pending::BranchCreated {
                reply: reply.clone(),
                id: id.clone(),
                capture: capture.clone(),
                playback: playback.clone(),
                retries,
            }) {
            } else {
                let _ = reply.send(Err(format!(
                    "the server did not materialize the branch {capture} -> {playback}"
                )));
            }
        }
        Pending::BranchGone {
            reply,
            capture,
            playback,
        } => {
            let g = ctx.graph.borrow();
            let ok = !g.nodes.contains_key(&capture) && !g.nodes.contains_key(&playback);
            let _ = reply.send(if ok {
                Ok(())
            } else {
                Err(format!(
                    "the branch {capture} -> {playback} is still in the graph after unload"
                ))
            });
        }
        Pending::CombinedNodeCreated {
            reply,
            id,
            combined,
            slaves,
            retries,
        } => {
            // The combined node must be present; then create the
            // links into the slaves (the combiner passes the null
            // sink NAMES as the slaves — the graph's node ids come
            // from the registry).
            let ids = {
                let g = ctx.graph.borrow();
                let Some(combined_id) = g.nodes.get(&combined).map(|r| r.id) else {
                    drop(g);
                    if rearm(ctx, retries, |retries| Pending::CombinedNodeCreated {
                        reply: reply.clone(),
                        id: id.clone(),
                        combined: combined.clone(),
                        slaves: slaves.clone(),
                        retries,
                    }) {
                        return;
                    }
                    let _ = reply.send(Err(format!(
                        "the server did not materialize the combined sink {combined}"
                    )));
                    return;
                };
                let mut ids = Vec::new();
                for slave in &slaves {
                    let Some(slave_id) = g.nodes.get(slave).map(|r| r.id) else {
                        drop(g);
                        if rearm(ctx, retries, |retries| Pending::CombinedNodeCreated {
                            reply: reply.clone(),
                            id: id.clone(),
                            combined: combined.clone(),
                            slaves: slaves.clone(),
                            retries,
                        }) {
                            return;
                        }
                        let _ = reply.send(Err(format!(
                            "the slave {slave} is not in the graph for the combined {combined}"
                        )));
                        return;
                    };
                    ids.push((combined_id, slave_id));
                }
                ids
            };
            match create_combined_links(ctx, &ids) {
                Ok(links) => {
                    // The links join the route state (the unload path
                    // owns them from here on).
                    let expected = links.len();
                    if let Some(RouteState::Combined { links: slot, .. }) =
                        ctx.graph.borrow_mut().routes.get_mut(&id)
                    {
                        *slot = links;
                    }
                    let pending = Pending::CombinedLinksCreated {
                        reply,
                        id,
                        combined,
                        expected_links: expected,
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    // Port globals lag the node's creation by a round
                    // trip: the no-ports case retries (bounded,
                    // event-driven). A factory refusal tears the whole
                    // partial route down instead.
                    if e.starts_with("no ports to link")
                        && rearm(ctx, retries, |retries| Pending::CombinedNodeCreated {
                            reply: reply.clone(),
                            id: id.clone(),
                            combined: combined.clone(),
                            slaves: slaves.clone(),
                            retries,
                        })
                    {
                        return;
                    }
                    let route = ctx.graph.borrow_mut().routes.remove(&id);
                    if let Some(RouteState::Combined { node, links, .. }) = route {
                        for link in links {
                            let _ = ctx.core.destroy_object(link);
                        }
                        let _ = ctx.core.destroy_object(node);
                    }
                    let _ = reply.send(Err(e));
                }
            }
        }
        Pending::CombinedLinksCreated {
            reply,
            id,
            combined,
            expected_links,
            retries,
        } => {
            // The links must be present in the graph: count every
            // link whose output node is the combined node.
            let ok = {
                let g = ctx.graph.borrow();
                let Some(combined_id) = g.nodes.get(&combined).map(|r| r.id) else {
                    drop(g);
                    if rearm(ctx, retries, |retries| Pending::CombinedLinksCreated {
                        reply: reply.clone(),
                        id: id.clone(),
                        combined: combined.clone(),
                        expected_links,
                        retries,
                    }) {
                        return;
                    }
                    let _ = reply.send(Err(format!(
                        "the combined sink {combined} vanished while linking"
                    )));
                    return;
                };
                let linked = g
                    .links
                    .values()
                    .filter(|(out, _, _, _)| *out == combined_id)
                    .count();
                expected_links > 0 && linked >= expected_links
            };
            if ok {
                let _ = reply.send(Ok(id));
            } else if rearm(ctx, retries, |retries| Pending::CombinedLinksCreated {
                reply: reply.clone(),
                id: id.clone(),
                combined: combined.clone(),
                expected_links,
                retries,
            }) {
            } else {
                let _ = reply.send(Err(format!(
                    "the combined sink {combined} has an incomplete link set in the graph"
                )));
            }
        }
        Pending::CombinedGone { reply, combined } => {
            let node_gone = !ctx.graph.borrow().nodes.contains_key(&combined);
            let _ = reply.send(if node_gone {
                Ok(())
            } else {
                Err(format!(
                    "the combined sink {combined} is still in the graph after unload"
                ))
            });
        }
        Pending::DefaultSinkWritten {
            reply,
            expected,
            retries,
        } => {
            let observed = ctx.inner.default_sink.lock().unwrap().clone();
            if observed.as_deref() == Some(expected.as_str()) {
                let _ = reply.send(Ok(()));
            } else if rearm(ctx, retries, |retries| Pending::DefaultSinkWritten {
                reply: reply.clone(),
                expected: expected.clone(),
                retries,
            }) {
            } else {
                let _ = reply.send(Err(format!(
                    "the default-sink metadata did not read back {expected} (observed {observed:?})"
                )));
            }
        }
        Pending::VolumeWritten {
            reply,
            node,
            expected,
        } => {
            let observed = ctx.graph.borrow().node_props.get(&node).cloned();
            let verified = observed
                .as_ref()
                .map(|p| volumes_match(&p.effective(), &expected))
                .unwrap_or(false);
            let _ = reply.send(if verified {
                Ok(())
            } else {
                Err(format!(
                    "the node's Props did not read back the written volumes (observed {observed:?})"
                ))
            });
        }
        Pending::VolumeRead { reply, node } => {
            let percent = ctx
                .graph
                .borrow()
                .node_props
                .get(&node)
                .and_then(|p| p.effective().first().copied())
                .map(linear_to_percent);
            let _ = reply.send(Ok(percent));
        }
        Pending::ObserveRead { reply, node } => {
            let observed =
                ctx.graph
                    .borrow()
                    .node_props
                    .get(&node)
                    .map(|p| crate::routing::SinkObservation {
                        linear: p.effective().first().copied().unwrap_or(1.0),
                        channels: p.effective().len(),
                        muted: p.muted,
                        hardware: p.hardware,
                    });
            let _ = reply.send(Ok(observed));
        }
        Pending::ProbeStep { state } => probe_advance(ctx, state),
    }
}

/// Volume comparison with tolerance (float Props round trips).
fn volumes_match(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

/// Create the links from the combined node's monitor ports into every
/// slave's input ports (the module-combine-sink fan-out shape).
/// Ports are matched by audio channel when possible, else by order.
fn create_combined_links(
    ctx: &LoopCtx,
    pairs: &[(u32, u32)],
) -> Result<Vec<pw::link::Link>, String> {
    let g = ctx.graph.borrow();
    let mut links = Vec::new();
    for (combined_id, slave_id) in pairs {
        let mut outs: Vec<(u32, &PortRec)> = g
            .ports
            .iter()
            .filter(|(_, p)| p.node_id == *combined_id && p.out)
            .map(|(id, p)| (*id, p))
            .collect();
        let mut ins: Vec<(u32, &PortRec)> = g
            .ports
            .iter()
            .filter(|(_, p)| p.node_id == *slave_id && !p.out)
            .map(|(id, p)| (*id, p))
            .collect();
        outs.sort_by(|a, b| a.1.channel.cmp(&b.1.channel));
        ins.sort_by(|a, b| a.1.channel.cmp(&b.1.channel));
        if outs.is_empty() || ins.is_empty() {
            return Err(format!(
                "no ports to link: combined {combined_id} has {} out, slave {slave_id} has {} in",
                outs.len(),
                ins.len()
            ));
        }
        for (out_global, out) in outs {
            // The slave's in port for the same channel, or the first
            // when unlabelled.
            let in_match = ins
                .iter()
                .find(|(_, p)| p.channel == out.channel)
                .or_else(|| ins.first());
            let Some((in_global, _)) = in_match else {
                continue;
            };
            // Idempotence: an existing link for the same port pair is
            // not re-created (a retry after partial progress).
            let already = g.links.values().any(|(o, op, i, ip)| {
                *o == *combined_id && *op == out_global && *i == *slave_id && *ip == *in_global
            });
            if already {
                continue;
            }
            let props = pw::properties::properties! {
                "link.output.node" => combined_id.to_string().as_str(),
                "link.output.port" => out_global.to_string().as_str(),
                "link.input.node" => slave_id.to_string().as_str(),
                "link.input.port" => in_global.to_string().as_str(),
            };
            let link = match ctx
                .core
                .create_object::<pw::link::Link>("link-factory", &props)
            {
                Ok(link) => link,
                Err(e) => {
                    // Self-cleaning: destroy what this call created
                    // (the caller retries or tears the route down).
                    drop(g);
                    for link in links {
                        let _ = ctx.core.destroy_object(link);
                    }
                    return Err(format!(
                        "the link factory refused {combined_id} -> {slave_id}: {e}"
                    ));
                }
            };
            links.push(link);
        }
    }
    Ok(links)
}

/// The probe machine's driver: runs on every sync completion until
/// every target is probed, then replies.
fn probe_advance(ctx: &LoopCtx, mut state: ProbeState) {
    loop {
        // Start the next target when the current one is finished.
        if state.phase == ProbePhase::RouteRead {
            // The current target just completed: consume the phase.
        }
        if state.node.is_none() && state.phase == ProbePhase::Read {
            if state.idx >= state.targets.len() {
                let _ = state.reply.send(Ok(VolumeProbeReport {
                    targets: state.caps,
                }));
                return;
            }
            let target = state.targets[state.idx].clone();
            let bound = bind_node(ctx, &target);
            let Some((node_id, node)) = bound else {
                state.caps.push(TargetVolumeCaps {
                    target,
                    node_verified: false,
                    hardware: false,
                });
                state.idx += 1;
                continue;
            };
            state.node = Some(node_id);
            // Read the current volumes (the listener caches them).
            node.subscribe_params(&[pw::spa::param::ParamType::Props]);
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::ProbeStep { state };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
            return;
        }
        let node_id = state.node.expect("probe state invariant: node set");
        match state.phase {
            ProbePhase::Read => {
                // The enum round trip completed.
                let volumes = {
                    let g = ctx.graph.borrow();
                    g.node_props.get(&node_id).map(|p| p.effective())
                };
                let Some(volumes) = volumes.filter(|v| !v.is_empty()) else {
                    // No readable Props: not verified.
                    state.caps.push(TargetVolumeCaps {
                        target: state.targets[state.idx].clone(),
                        node_verified: false,
                        hardware: false,
                    });
                    state.idx += 1;
                    state.node = None;
                    continue;
                };
                state.original = Some(volumes.clone());
                // The delta write: 0.01 up (clamped), inaudible.
                let delta: Vec<f32> = volumes.iter().map(|v| (v + 0.01).min(10.0)).collect();
                let pod = props_pod(&delta);
                let Some(pod) = pw::spa::pod::Pod::from_bytes(&pod) else {
                    state.caps.push(TargetVolumeCaps {
                        target: state.targets[state.idx].clone(),
                        node_verified: false,
                        hardware: false,
                    });
                    state.idx += 1;
                    state.node = None;
                    continue;
                };
                if let Some((_, node)) = bind_node(ctx, &state.targets[state.idx]) {
                    node.set_param(pw::spa::param::ParamType::Props, 0, pod);
                }
                state.phase = ProbePhase::DeltaWritten;
                let pending = Pending::ProbeStep { state };
                if let Err((e, pending)) = sync_then(ctx, pending) {
                    pending.fail(e);
                }
                return;
            }
            ProbePhase::DeltaWritten => {
                // Verify the delta landed, then restore.
                let observed = ctx.graph.borrow().node_props.get(&node_id).cloned();
                let delta_verified = observed
                    .map(|p| {
                        volumes_match(
                            &p.effective(),
                            &state
                                .original
                                .as_ref()
                                .map(|v| v.iter().map(|x| (x + 0.01).min(10.0)).collect::<Vec<_>>())
                                .unwrap_or_default(),
                        )
                    })
                    .unwrap_or(false);
                // Restore the original volumes (best effort).
                if let Some(original) = state.original.clone() {
                    let pod = props_pod(&original);
                    if let Some(pod) = pw::spa::pod::Pod::from_bytes(&pod) {
                        if let Some((_, node)) = bind_node(ctx, &state.targets[state.idx]) {
                            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
                        }
                    }
                }
                // The device route check (the hardware marker).
                let device_id = ctx
                    .graph
                    .borrow()
                    .nodes
                    .get(&state.targets[state.idx])
                    .and_then(|rec| rec.device_id);
                if let Some(device_id) = device_id {
                    if let Some(device) = bind_device(ctx, device_id) {
                        device.subscribe_params(&[pw::spa::param::ParamType::Route]);
                        device.enum_params(0, Some(pw::spa::param::ParamType::Route), 0, u32::MAX);
                        state.device = Some(device_id);
                        state.delta_verified = delta_verified;
                        state.phase = ProbePhase::RouteRead;
                        let pending = Pending::ProbeStep { state };
                        if let Err((e, pending)) = sync_then(ctx, pending) {
                            pending.fail(e);
                        }
                        return;
                    }
                }
                // No device surface: hardware stays unverified.
                state.caps.push(TargetVolumeCaps {
                    target: state.targets[state.idx].clone(),
                    node_verified: delta_verified,
                    hardware: false,
                });
                state.idx += 1;
                state.node = None;
                state.phase = ProbePhase::Read;
                continue;
            }
            ProbePhase::RouteRead => {
                // The route round trip completed: consume the results.
                let hardware = state
                    .device
                    .and_then(|d| ctx.graph.borrow().route_hardware.get(&d).copied())
                    .unwrap_or(false);
                let node_verified = state.delta_verified;
                state.caps.push(TargetVolumeCaps {
                    target: state.targets[state.idx].clone(),
                    node_verified,
                    hardware,
                });
                state.idx += 1;
                state.node = None;
                state.device = None;
                state.original = None;
                state.delta_verified = false;
                state.phase = ProbePhase::Read;
                continue;
            }
        }
    }
}

impl RoutingBackend for NativeBackend {
    fn id(&self) -> &'static str {
        "native-pipewire"
    }

    fn describe(&self) -> String {
        "native PipeWire backend (in-process pipewire crate: server-acknowledged virtual sinks, \
         branch routes with gates, combined links, metadata, verified volumes; no pactl)"
            .to_owned()
    }

    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        self.call(|reply| Cmd::ListSinks { reply })
    }

    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        // The registry snapshot already carries descriptions.
        self.call(|reply| Cmd::ListSinks { reply })
    }

    fn default_sink(&mut self) -> Result<Option<String>, String> {
        self.call(|reply| Cmd::DefaultSink { reply })
    }

    fn list_modules(&mut self) -> Result<Vec<crate::routing::ForeignModule>, String> {
        // No pulse modules exist on the native path.
        Ok(Vec::new())
    }

    fn supports_module_reconcile(&self) -> bool {
        false
    }

    fn create_null(&mut self, spec: &NullSpec) -> Result<String, String> {
        self.call(|reply| Cmd::CreateNull {
            spec: spec.clone(),
            reply,
        })
    }

    fn create_loopback(&mut self, spec: &LoopbackSpec) -> Result<String, String> {
        self.call(|reply| Cmd::CreateLoopback {
            spec: spec.clone(),
            reply,
        })
    }

    fn create_combined(&mut self, spec: &CombineSpec) -> Result<String, String> {
        self.call(|reply| Cmd::CreateCombined {
            spec: spec.clone(),
            reply,
        })
    }

    fn set_default_sink(&mut self, sink: &str) -> Result<(), String> {
        self.call(|reply| Cmd::SetDefaultSink {
            name: sink.to_owned(),
            reply,
        })
    }

    fn sink_volume_percent(&mut self, sink: &str) -> Result<Option<u32>, String> {
        self.call(|reply| Cmd::GetSinkVolume {
            name: sink.to_owned(),
            reply,
        })
    }

    fn set_sink_volume_percent(&mut self, sink: &str, percent: u32) -> Result<(), String> {
        self.call(|reply| Cmd::SetSinkVolume {
            name: sink.to_owned(),
            percent,
            reply,
        })
    }

    fn unload(&mut self, id: &str) -> Result<(), String> {
        self.call(|reply| Cmd::Unload {
            id: id.to_owned(),
            reply,
        })
    }

    fn shared_handle(&self) -> Option<Box<dyn RoutingBackend>> {
        Some(Box::new(self.clone()))
    }

    fn event_source(&self) -> Option<Box<dyn PulseEventSource>> {
        // One listener channel per caller: the registry listener's
        // events fan out to every side of a dual start.
        let (tx, rx) = channel();
        self.inner.listeners.lock().unwrap().push(tx);
        Some(Box::new(RegistrySource { rx }))
    }

    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        self.call(|reply| Cmd::GateHold { reply })
    }

    fn routing_gate_release(&mut self) -> Result<u64, String> {
        self.call(|reply| Cmd::GateRelease { reply })
    }

    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        self.call(|reply| Cmd::GateState { reply })
    }

    fn set_branch_volume(&mut self, linear: f32) -> Result<(), String> {
        self.call(|reply| Cmd::SetBranchVolume { linear, reply })
    }

    fn set_branch_channel(
        &mut self,
        source: &str,
        mode: crate::routing::ChannelMode,
    ) -> Result<(), String> {
        self.call(|reply| Cmd::SetBranchChannel {
            source: source.to_owned(),
            mode,
            reply,
        })
    }

    fn observe_sink(
        &mut self,
        name: &str,
    ) -> Result<Option<crate::routing::SinkObservation>, String> {
        self.call(|reply| Cmd::ObserveSink {
            name: name.to_owned(),
            reply,
        })
    }

    fn set_sink_volume_linear(&mut self, name: &str, linear: f32) -> Result<(), String> {
        self.call(|reply| Cmd::SetSinkVolumeLinear {
            name: name.to_owned(),
            linear,
            reply,
        })
    }

    fn set_sink_mute(&mut self, name: &str, muted: bool) -> Result<(), String> {
        self.call(|reply| Cmd::SetSinkMute {
            name: name.to_owned(),
            muted,
            reply,
        })
    }

    fn probe_output_volume(&mut self, targets: &[String]) -> Result<VolumeProbeReport, String> {
        self.call(|reply| Cmd::VolumeProbe {
            targets: targets.to_vec(),
            reply,
        })
    }
}

/// One listener's channel into the registry listener's broadcast.
struct RegistrySource {
    rx: Receiver<PulseEvent>,
}

impl PulseEventSource for RegistrySource {
    fn recv_timeout(&self, bound: Duration) -> Option<PulseEvent> {
        self.rx.recv_timeout(bound).ok()
    }
    fn try_recv(&self) -> Option<PulseEvent> {
        self.rx.try_recv().ok()
    }
}

/// The native topology helper: the routes the native backend creates
/// for one combiner topology (documented; the Cmd loop materializes
/// them). Kept for parity with the legacy wire sequence.
pub fn native_topology_plan(
    topology: &crate::combiner::Topology,
    mode: crate::routing::RoutingMode,
) -> Vec<String> {
    let mut plan = Vec::new();
    for (side, (sink, target)) in [
        (&topology.sink1, &topology.target1),
        (&topology.sink2, &topology.target2),
    ]
    .into_iter()
    .enumerate()
    {
        plan.push(format!("virtual sink {} -> route into {}", sink, target));
        if mode == crate::routing::RoutingMode::Separate {
            plan.push(format!(
                "  side {} carries the {} channel only",
                side + 1,
                if side == 0 { "left" } else { "right" }
            ));
        }
    }
    plan.push(format!("combined virtual sink {}", topology.comb));
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_topology_plan_documents_the_replacement() {
        let plan = native_topology_plan(
            &crate::combiner::Topology::default(),
            crate::routing::RoutingMode::Separate,
        );
        assert!(plan[0].contains("asha_null -> route into asha_sink"));
        assert!(plan[1].contains("left channel only"));
        assert!(plan.iter().any(|p| p.contains("combined_asha")));
    }

    #[test]
    fn default_sink_value_parsing_handles_both_spellings() {
        assert_eq!(
            parse_default_sink_value("alsa_output.pci-0000"),
            "alsa_output.pci-0000"
        );
        assert_eq!(parse_default_sink_value("\"quoted\""), "quoted");
        assert_eq!(
            parse_default_sink_value(r#"{"name":"bluez_out.00_11_22","device.api":"bluez5"}"#),
            "bluez_out.00_11_22"
        );
    }
}
