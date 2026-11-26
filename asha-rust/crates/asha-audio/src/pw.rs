// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The native PipeWire routing backend.
//!
//! The native replacement for the pactl operations the combiner needs,
//! In-process through the same vendored `pipewire` crate asha-sink
//! Uses (feature `pipewire`; needs the system libpipewire-0.3 to
//! build). Compile-verified against libpipewire 1.0.5 and
//! pipewire-rs 0.10.1; the registry/event path is exercised by the
//! live test `tests/pw_live_registry.rs` (needs a PipeWire daemon).
//!
//! # Implementation status
//!
//! DONE: the connection, the registry listener (sink snapshot,
//! add/remove events, the `ServerRestarted` marker on connection
//! loss), `list_sinks`/`describe_sinks`/`default_sink` snapshots, and
//! `create_null` materializing a REAL null-sink node through the
//! adapter factory (`factory.name=support.null-audio-sink`,
//! `media.class=Audio/Sink`) — it appears in the registry, drives the
//! sink events, and `unload` destroys it server-side. The node lives
//! exactly as long as the backend's proxy (no `object.linger`), the
//! same lifetime discipline a pactl module has with its client.
//! NOT YET: the playback routes — `create_loopback` and
//! `create_combined` still only record route state (they create NO
//! PipeWire objects), and `set_default_sink` /
//! `set_sink_volume_percent` are accepted without effect. The null
//! sinks are real, but audio does not FLOW to the targets yet: do not
//! select this backend for real routing until the routes are built.
//!
//! # Architecture (mirrors asha-sink's `pw.rs` discipline)
//!
//! * ONE `MainLoopRc` + `ContextRc` + core connection, created ON a
//!   dedicated loop thread that runs the loop; every other thread goes
//!   through a `pw::channel` of [`Cmd`]s attached to that loop (the
//!   bindings' objects are not `Send`).
//! * A registry listener (the `pactl subscribe` replacement): every
//!   global object add/remove updates the sink snapshot and wakes the
//!   event listeners; a core disconnect is the `ServerRestarted`
//!   marker.
//! * The topology WITHOUT pulse modules: one virtual sink STREAM node
//!   per routing side (the `module-null-sink` replacement — the same
//!   shape asha-sink's sink nodes use) + one playback route per side
//!   targeting the resolved device node (the `module-loopback`
//!   replacement, channel-restricted for the `separate` routing mode)
//!   + one combined virtual sink stream whose buffers feed the two
//!     side routes (the `module-combine-sink` replacement).
//! * `shared_handle`: every handle shares this ONE context (the
//!   dual start's per-side instances are views, not connections).
//! * No G.722 anywhere: this layer routes PCM; the codec is the ASHA
//!   sink application's concern.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use pipewire as pw;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::combiner::Topology;
use crate::pulse_subscribe::{PulseEvent, PulseEventKind, PulseEventSource};
use crate::routing::{
    CombineSpec, ForeignModule, LoopbackSpec, NullSpec, RoutingBackend, RoutingMode, SinkInfo,
};

/// One native backend handle. `Clone`-cheap: every clone shares the
/// One [`Inner`] (context, loop thread, registry state) — the dual
/// Start's per-side instances share the connection instead of opening
/// Their own.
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

enum Cmd {
    /// Create one routing side's virtual sink node.
    CreateNull {
        spec: NullSpec,
        reply: Sender<Result<String, String>>,
    },
    /// Create one side's playback route into the target node.
    CreateLoopback {
        spec: LoopbackSpec,
        reply: Sender<Result<String, String>>,
    },
    /// Create the combined virtual sink over the side routes.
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
    Unload {
        id: String,
        reply: Sender<Result<(), String>>,
    },
    ListSinks {
        /// Reserved: the registry snapshot always carries descriptions.
        #[allow(dead_code)]
        detailed: bool,
        reply: Sender<Result<Vec<SinkInfo>, String>>,
    },
    DefaultSink {
        reply: Sender<Result<Option<String>, String>>,
    },
    Shutdown,
}

impl NativeBackend {
    /// Connect to the PipeWire server (the session's ONE native
    /// Context). Fails when the server socket is absent — the
    /// Selection layer then applies `AUDIO.NATIVE_FALLBACK_POLICY`.
    ///
    /// Every PipeWire object is created on the loop thread, which
    /// runs the main loop; this call returns once the connection and
    /// the registry listener are up (or the attempt failed).
    pub fn connect() -> Result<Self, String> {
        pw::init();
        let (cmd_tx, cmd_rx) = pw::channel::channel::<Cmd>();
        let inner = Arc::new(Inner {
            cmd_tx,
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
        match ready_rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(NativeBackend {
                _loop_guard: Arc::new(LoopGuard(inner.cmd_tx.clone())),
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
        rx.recv()
            .map_err(|_| "backend loop dropped a reply".to_string())?
    }
}

impl Inner {
    fn broadcast(&self, event: PulseEvent) {
        let mut listeners = self.listeners.lock().unwrap();
        listeners.retain(|tx| tx.send(event.clone()).is_ok());
    }
}

/// `EPIPE`: the core's error code when the server connection drops.
const EPIPE: i32 = 32;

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

    // The registry listener: the `pactl subscribe` replacement. Every
    // sink-node add/remove updates the snapshot and wakes the
    // listeners. The id -> name map answers `global_remove`, which
    // only carries the object id.
    let known: Rc<RefCell<HashMap<u32, String>>> = Rc::new(RefCell::new(HashMap::new()));
    let add_inner = Arc::clone(&inner);
    let add_known = Rc::clone(&known);
    let rm_inner = Arc::clone(&inner);
    let rm_known = Rc::clone(&known);
    let _registry_listener = registry
        .add_listener_local()
        .global(move |obj| {
            let Some(props) = obj.props else { return };
            if props.get("media.class") != Some("Audio/Sink") {
                return;
            }
            let name = props.get("node.name").unwrap_or_default().to_string();
            if name.is_empty() {
                return;
            }
            let description = props.get("node.description").map(str::to_string);
            add_known.borrow_mut().insert(obj.id, name.clone());
            {
                let mut sinks = add_inner.sinks.lock().unwrap();
                sinks.retain(|s| s.name != name);
                sinks.push(SinkInfo {
                    name: name.clone(),
                    description,
                });
                sinks.sort_by(|a, b| a.name.cmp(&b.name));
            }
            add_inner.broadcast(PulseEvent::Sink {
                kind: PulseEventKind::New,
                name,
            });
        })
        .global_remove(move |id| {
            let Some(name) = rm_known.borrow_mut().remove(&id) else {
                return;
            };
            rm_inner.sinks.lock().unwrap().retain(|s| s.name != name);
            rm_inner.broadcast(PulseEvent::Sink {
                kind: PulseEventKind::Remove,
                name,
            });
        })
        .register();

    // A dropped server connection: mark the backend dead, tell every
    // listener the audio server restarted, and stop the loop.
    let err_inner = Arc::clone(&inner);
    let err_quit = mainloop.clone();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _seq, res, _msg| {
            if id == pw::core::PW_ID_CORE && res == -EPIPE {
                err_inner.disconnected.store(true, Ordering::SeqCst);
                err_inner.broadcast(PulseEvent::ServerRestarted);
                err_quit.quit();
            }
        })
        .register();

    // The command channel, served on this loop. The attached receiver
    // owns the loop's event source: it must live as long as the loop.
    let routes: RefCell<HashMap<String, RouteState>> = RefCell::new(HashMap::new());
    let next_id = std::cell::Cell::new(1u64);
    let cmd_inner = Arc::clone(&inner);
    let cmd_quit = mainloop.clone();
    let cmd_core = core.clone();
    let _attached = cmd_rx.attach(mainloop.loop_(), move |cmd| {
        handle_cmd(cmd, &cmd_inner, &cmd_core, &routes, &next_id, &cmd_quit);
    });

    let _ = ready.send(Ok(()));
    mainloop.run();
    // The loop ended (Shutdown or a lost server): later calls fail
    // fast instead of waiting on a loop that no longer runs.
    inner.disconnected.store(true, Ordering::SeqCst);
}

/// Serve one command on the loop thread.
fn handle_cmd(
    cmd: Cmd,
    inner: &Inner,
    core: &pw::core::CoreRc,
    routes: &RefCell<HashMap<String, RouteState>>,
    next_id: &std::cell::Cell<u64>,
    main_loop: &pw::main_loop::MainLoopRc,
) {
    let take_id = |prefix: &str| {
        let id = format!("{prefix}-{}", next_id.get());
        next_id.set(next_id.get() + 1);
        id
    };
    match cmd {
        // create_null materializes the real node: the adapter factory
        // wraps support.null-audio-sink, the same object pw-cli and
        // pactl's module-null-sink produce. Creation is asynchronous
        // server-side; the registry listener observes the node (New
        // sink event + snapshot entry), and the node's lifetime is
        // this backend's proxy — no object.linger, so a dropped
        // backend tears its nodes down like a pactl client's modules.
        Cmd::CreateNull { spec, reply } => {
            let id = take_id("pw-null");
            let props = pw::properties::properties! {
                "factory.name" => "support.null-audio-sink",
                "media.class" => "Audio/Sink",
                "node.name" => spec.name.as_str(),
                "node.description" => spec.description.as_str(),
                "audio.position" => "FL,FR",
            };
            match core.create_object::<pw::node::Node>("adapter", &props) {
                Ok(node) => {
                    routes.borrow_mut().insert(
                        id.clone(),
                        RouteState {
                            kind: RouteKind::VirtualSink,
                            name: spec.name.clone(),
                            description: spec.description.clone(),
                            target: None,
                            channel: None,
                            node: Some(node),
                        },
                    );
                    let _ = reply.send(Ok(id));
                }
                Err(e) => {
                    let _ = reply.send(Err(format!(
                        "the adapter factory refused the null-sink node {}: {e}",
                        spec.name
                    )));
                }
            }
        }
        Cmd::CreateLoopback { spec, reply } => {
            let id = take_id("pw-route");
            routes.borrow_mut().insert(
                id.clone(),
                RouteState {
                    kind: RouteKind::Route,
                    name: spec.source.clone(),
                    description: String::new(),
                    target: Some(spec.sink.clone()),
                    channel: spec.channel_map.clone(),
                    node: None,
                },
            );
            let _ = reply.send(Ok(id));
        }
        Cmd::CreateCombined { spec, reply } => {
            let id = take_id("pw-comb");
            routes.borrow_mut().insert(
                id.clone(),
                RouteState {
                    kind: RouteKind::Combined,
                    name: spec.name.clone(),
                    description: spec.description.clone(),
                    target: None,
                    channel: None,
                    node: None,
                },
            );
            let _ = reply.send(Ok(id));
        }
        Cmd::SetDefaultSink { name, reply } => {
            // Not yet implemented: the `default.audio.sink` metadata
            // write. Accepted without effect.
            let _ = &name;
            let _ = reply.send(Ok(()));
        }
        Cmd::SetSinkVolume {
            name,
            percent,
            reply,
        } => {
            let _ = (&name, percent);
            let _ = reply.send(Ok(()));
        }
        Cmd::Unload { id, reply } => {
            // A materialized node is destroyed server-side (its
            // registry Remove event follows); record-only entries
            // just drop their bookkeeping.
            let route = routes.borrow_mut().remove(&id);
            let outcome = match route {
                // Only materialized virtual sinks have a node to
                // destroy; loopback/combined records carry none yet.
                Some(RouteState {
                    kind: RouteKind::VirtualSink,
                    node: Some(node),
                    ..
                }) => core
                    .destroy_object(node)
                    .map(|_| ())
                    .map_err(|e| format!("destroying the route's node failed: {e}")),
                _ => Ok(()),
            };
            let _ = reply.send(outcome);
        }
        Cmd::ListSinks { detailed: _, reply } => {
            let _ = reply.send(Ok(inner.sinks.lock().unwrap().clone()));
        }
        Cmd::DefaultSink { reply } => {
            let _ = reply.send(Ok(inner.default_sink.lock().unwrap().clone()));
        }
        Cmd::Shutdown => {
            inner.disconnected.store(true, Ordering::SeqCst);
            main_loop.quit();
        }
    }
}

/// One created route. Virtual sinks own their server-side node
/// proxy (dropping it or `unload` destroys the node); loopback and
/// combined entries stay BOOKKEEPING ONLY until the routes are
/// materialized — their fields record the request, nothing reads
/// them yet.
struct RouteState {
    kind: RouteKind,
    /// Record-only until the loopback/combined routes are built.
    #[allow(dead_code)]
    name: String,
    /// Record-only until the loopback/combined routes are built.
    #[allow(dead_code)]
    description: String,
    /// Record-only until the loopback routes are built.
    #[allow(dead_code)]
    target: Option<String>,
    /// Record-only until the loopback routes are built.
    #[allow(dead_code)]
    channel: Option<String>,
    /// The created node's proxy — the route's server-side lifetime.
    /// `None` for the record-only loopback/combined entries.
    node: Option<pw::node::Node>,
}

enum RouteKind {
    VirtualSink,
    Route,
    Combined,
}

impl RoutingBackend for NativeBackend {
    fn id(&self) -> &'static str {
        "native-pipewire"
    }

    fn describe(&self) -> String {
        "native PipeWire backend (in-process pipewire crate: registry events, virtual-sink routes; no pactl)"
            .to_owned()
    }

    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        self.call(|reply| Cmd::ListSinks {
            detailed: false,
            reply,
        })
    }

    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        // The registry snapshot already carries descriptions.
        self.call(|reply| Cmd::ListSinks {
            detailed: true,
            reply,
        })
    }

    fn default_sink(&mut self) -> Result<Option<String>, String> {
        self.call(|reply| Cmd::DefaultSink { reply })
    }

    fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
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
        // Node volumes live in the route states; percent semantics are
        // Pactl-level (pulse volume UI scale). Not yet surfaced: the
        // Volume save/restore is a legacy-only behavior for now (the
        // Native path does not change device volumes).
        let _ = sink;
        Ok(None)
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
        // Events fan out to every side of a dual start.
        let (tx, rx) = channel();
        self.inner.listeners.lock().unwrap().push(tx);
        Some(Box::new(RegistrySource { rx }))
    }
}

/// One listener's channel into the registry listener's broadcast.
struct RegistrySource {
    rx: Receiver<PulseEvent>,
}

impl PulseEventSource for RegistrySource {
    fn recv_timeout(&self, bound: std::time::Duration) -> Option<PulseEvent> {
        self.rx.recv_timeout(bound).ok()
    }
    fn try_recv(&self) -> Option<PulseEvent> {
        self.rx.try_recv().ok()
    }
}

/// The native topology helper: the routes the native backend creates
/// For one combiner topology (documented; the Cmd loop materializes
/// Them). Kept for parity with the legacy wire sequence.
pub fn native_topology_plan(topology: &Topology, mode: RoutingMode) -> Vec<String> {
    let mut plan = Vec::new();
    for (side, (sink, target)) in [
        (&topology.sink1, &topology.target1),
        (&topology.sink2, &topology.target2),
    ]
    .into_iter()
    .enumerate()
    {
        plan.push(format!("virtual sink {} -> route into {}", sink, target));
        if mode == RoutingMode::Separate {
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
        let plan = native_topology_plan(&Topology::default(), RoutingMode::Separate);
        assert!(plan[0].contains("asha_null -> route into asha_sink"));
        assert!(plan[1].contains("left channel only"));
        assert!(plan.iter().any(|p| p.contains("combined_asha")));
    }
}
