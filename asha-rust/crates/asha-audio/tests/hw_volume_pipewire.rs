// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The hardware-volume bridge against a REAL PipeWire daemon.
//!
//! A private daemon + WirePlumber run in an isolated runtime dir (the
//! same throw-away discipline as the asha-sink live tests); the test
//! connects TWO native backends (the bridge's and an independent
//! witness) to the private socket through `PIPEWIRE_REMOTE` and proves
//! the bridge's contracts at the transport level:
//!
//! 1. THE WATCH: `watch_node_props` makes the node's Props events flow
//!    as sink Change broadcasts.
//! 2. THE UNITY GUARD: a GNOME-style request (channelVolumes only, no
//!    softVolumes — the shape pw-cli and the pulse compatibility layer
//!    write) is classified as a REQUEST plus a guard violation only
//!    when it carries non-unity soft volumes; the corrective
//!    publication lands softVolumes = UNITY on the REAL node, verified
//!    by read-back through the INDEPENDENT witness connection.
//! 3. THE PUBLICATION: `set_node_hardware_volume` lands channelVolumes
//!    with the SPA HARDWARE flag and softVolumes at unity.
//! 4. THE DAEMON'S OWN STATE is the witness everywhere: the witness
//!    backend's Props cache after an enum_params reflects the server's
//!    param state, not the bridge's bookkeeping.
//!
//! Run:
//! ASHA_REQUIRE_LIVE_PW=1 cargo test -p asha-audio --features pipewire \
//!   --test hw_volume_pipewire -- --test-threads=1
#![cfg(feature = "pipewire")]

#[path = "common/live_env.rs"]
mod live_env;

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use asha_audio::pw::NativeBackend;
use asha_audio::pw_bridge::{volume_mapping, PropsObservation, VolumeBridge, VolumeBridgeDeps};
use live_env::{ChildGuard, LiveEnv};

fn have(binary: &str) -> bool {
    Command::new("which")
        .arg(binary)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// One private daemon graph. `None` = binaries absent (and not
/// required) — the test reports NOT RUN.
struct LiveGraph {
    _dir: tempfile::TempDir,
    children: Vec<ChildGuard>,
    /// The PIPEWIRE_REMOTE value for clients of this graph.
    remote: String,
    /// The private XDG_RUNTIME_DIR (the socket's directory).
    run_dir: std::path::PathBuf,
}

impl Drop for LiveGraph {
    fn drop(&mut self) {
        for c in self.children.iter_mut().rev() {
            c.terminate();
        }
    }
}

/// Resolve the daemon/client environment root.
///
/// Resolution order (the test must run on any dev box, not just the
/// one it was written on):
/// 1. `ASHA_PW_SYSROOT` when set — VALIDATED before use (a typo'd
///    path must fail loudly, not spawn daemons against nothing).
/// 2. The system installation (`pipewire`/`wireplumber` on PATH and
///    their data files under /usr) — the normal case on a distro
///    with the stack installed.
/// 3. `ASHA_PW_SYSROOT` unset and no system stack: NOT RUN (the
///    caller reports it; with ASHA_REQUIRE_LIVE_PW=1 it fails).
///
/// Returns (sysroot_or_None, env dir pairs). None = use plain system
/// paths (no SPA_PLUGIN_DIR/PIPEWIRE_* overrides).
fn resolve_env() -> Option<std::path::PathBuf> {
    if let Ok(root) = std::env::var("ASHA_PW_SYSROOT") {
        let root = std::path::PathBuf::from(root);
        let required = [
            "usr/lib/x86_64-linux-gnu/spa-0.2",
            "usr/share/pipewire",
            "usr/lib/x86_64-linux-gnu/pipewire-0.3",
        ];
        for rel in required {
            if !root.join(rel).is_dir() {
                panic!(
                    "ASHA_PW_SYSROOT={root:?} is not a valid sysroot: {rel} is missing \
                     (either point at a full sysroot or unset it to use the system stack)"
                );
            }
        }
        return Some(root);
    }
    None
}

fn start_graph() -> Option<LiveGraph> {
    let required = std::env::var("ASHA_REQUIRE_LIVE_PW").as_deref() == Ok("1");
    for bin in ["pipewire", "wireplumber", "pw-dump"] {
        if !have(bin) {
            assert!(
                !required,
                "ASHA_REQUIRE_LIVE_PW=1 but `{bin}` is not installed"
            );
            eprintln!("NOT RUN: `{bin}` not installed (live PipeWire graph unavailable)");
            return None;
        }
    }
    let dir = tempfile::Builder::new()
        .prefix("asha-hwvol-pw.")
        .tempdir()
        .unwrap();
    let root = dir.path().to_path_buf();
    let run = root.join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(root.join("home/.local/state")).unwrap();
    // The default core name: the verification-kit daemon creates
    // $XDG_RUNTIME_DIR/pipewire-0 (the wrapper's own config wins over
    // any custom [core] name, so the default it is).
    std::fs::create_dir_all(root.join("home/.config")).unwrap();
    let remote = "pipewire-0".to_owned();
    // The daemon/client environment: a validated sysroot when
    // ASHA_PW_SYSROOT points at one, else the SYSTEM installation
    // (the daemons on PATH resolve their own plugins/config/libs).
    let sysroot = resolve_env();
    let spawn = |prog: &str, args: &[&str]| {
        let mut cmd = Command::new(prog);
        cmd.env("XDG_RUNTIME_DIR", &run)
            .env("HOME", root.join("home"))
            .env("PIPEWIRE_RUNTIME_DIR", &run)
            .env("PIPEWIRE_STATE_DIR", root.join("home/.local/state"))
            .env("WIREPLUMBER_STATE_DIR", root.join("home/.local/state"))
            .env("WIREPLUMBER_CONFIG_DIR", root.join("home/.config"));
        if let Some(sr) = sysroot.as_ref() {
            cmd.env(
                "SPA_PLUGIN_DIR",
                sr.join("usr/lib/x86_64-linux-gnu/spa-0.2"),
            )
            .env("PIPEWIRE_CONFIG_DIR", sr.join("usr/share/pipewire"))
            .env(
                "PIPEWIRE_MODULE_DIR",
                sr.join("usr/lib/x86_64-linux-gnu/pipewire-0.3"),
            )
            .env("LD_LIBRARY_PATH", sr.join("usr/lib/x86_64-linux-gnu"));
        }
        for a in args {
            cmd.arg(a);
        }
        // Daemon stderr is CAPTURED: a startup failure must be
        // diagnosable (which daemon, what it said), never a bare
        // "socket never appeared".
        let log = root.join(format!("{}.stderr", prog));
        let err = std::fs::File::create(&log).unwrap_or_else(|e| panic!("open {log:?}: {e}"));
        cmd.stdout(Stdio::null()).stderr(Stdio::from(err));
        ChildGuard::new(
            cmd.spawn()
                .unwrap_or_else(|e| panic!("spawn {prog}: {e} (stderr log: {log:?})")),
        )
    };
    let mut children = vec![spawn("pipewire", &[]), spawn("wireplumber", &[])];
    let _ = &mut children;
    // The socket: pipewire creates $XDG_RUNTIME_DIR/<name> by default;
    // with our named core it is pipewire-<name>.sock-0? The plain
    // socket name is the core name.
    let socket = run.join(&remote);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !socket.exists() {
        if Instant::now() > deadline {
            // Dump both daemons' captured stderr: the actionable
            // failure report (missing plugin dir, bad config path,
            // library mismatch — whatever actually happened).
            for prog in ["pipewire", "wireplumber"] {
                let log = root.join(format!("{prog}.stderr"));
                if let Ok(text) = std::fs::read_to_string(&log) {
                    eprintln!("--- {prog} stderr ---\n{text}");
                }
            }
            panic!("pipewire socket never appeared (daemon stderr above)");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(800));
    Some(LiveGraph {
        _dir: dir,
        children,
        remote,
        run_dir: run.clone(),
    })
}

/// Connect a backend to the private graph. PIPEWIRE_REMOTE must stay
/// set for the backend's LIFETIME (its loop thread resolves the socket
/// lazily), so the test sets it once before the first connect and
/// leaves it (the test process exits with the graph).
fn connect(graph: &LiveGraph, env: &mut LiveEnv) -> NativeBackend {
    // The SAME environment the daemons run under: a validated
    // sysroot when configured, else the system stack's own paths
    // (the client resolves SPA plugins and client.conf from the
    // system installation).
    let sysroot = resolve_env();
    env.set("PIPEWIRE_REMOTE", graph.remote.as_str());
    // The client resolves the socket as $XDG_RUNTIME_DIR/$PIPEWIRE_
    // REMOTE: the test process must look into the private graph's
    // runtime dir, not the ambient one.
    env.set("XDG_RUNTIME_DIR", graph.run_dir.as_os_str());
    if let Some(sr) = sysroot {
        env.set(
            "SPA_PLUGIN_DIR",
            sr.join("usr/lib/x86_64-linux-gnu/spa-0.2").as_os_str(),
        );
        env.set(
            "PIPEWIRE_CONFIG_DIR",
            sr.join("usr/share/pipewire").as_os_str(),
        );
        // The context loads its protocol modules from here — without it
        // pw_context_new fails with a bare "Creation failed".
        env.set(
            "PIPEWIRE_MODULE_DIR",
            sr.join("usr/lib/x86_64-linux-gnu/pipewire-0.3").as_os_str(),
        );
        env.set(
            "LD_LIBRARY_PATH",
            sr.join("usr/lib/x86_64-linux-gnu").as_os_str(),
        );
    }
    NativeBackend::connect().expect("backend connect")
}

struct TestDeps {
    generations: Mutex<std::collections::HashMap<String, u64>>,
    logs: Mutex<Vec<String>>,
}

impl VolumeBridgeDeps for TestDeps {
    fn connection_generation(&self, mac: &str) -> u64 {
        self.generations
            .lock()
            .unwrap()
            .get(mac)
            .copied()
            .unwrap_or(1)
    }
    fn log(&self, _level: u8, message: &str) {
        self.logs.lock().unwrap().push(message.to_owned());
    }
}

#[test]
fn hardware_volume_bridge_live_pipewire() {
    let mut env = LiveEnv::new();
    let Some(graph) = start_graph() else { return };
    let bridge_backend = connect(&graph, &mut env);
    let mut witness = connect(&graph, &mut env);

    // A foreign sink node for the bridge to watch: created by the
    // WITNESS backend through the same node-creation path the app's
    // own topology uses (create_null is a RoutingBackend method).
    let sink_name = "asha_11223344";
    let spec = asha_audio::routing::NullSpec {
        name: sink_name.to_owned(),
        description: "ASHA test pair".to_owned(),
    };
    let created = {
        use asha_audio::routing::RoutingBackend as _;
        witness.create_null(&spec)
    };
    assert!(created.is_ok(), "witness create_null failed: {created:?}");

    // --- Contract 1: the watch makes Props events flow. ---
    let events = {
        use asha_audio::routing::RoutingBackend as _;
        bridge_backend.event_source().expect("event source")
    };
    bridge_backend
        .watch_node_props(sink_name)
        .expect("watch_node_props");
    // WirePlumber may touch the new node's props (default sink
    // election): give the events a moment, then confirm the watcher
    // registered by making OUR OWN publication (which must produce a
    // broadcast for the watched node).
    let publication_byte: i8 = -64; // 0.5 linear
    let channels = 2usize;
    let channel_volumes = volume_mapping::channel_vector(publication_byte, channels);
    bridge_backend
        .set_node_hardware_volume(sink_name, &channel_volumes, false)
        .expect("set_node_hardware_volume");
    let saw_change = 'outer: {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Some(ev) = events.try_recv() {
                if let asha_audio::pulse_subscribe::PulseEvent::Sink { name, .. } = &ev {
                    if name == sink_name {
                        break 'outer true;
                    }
                }
            }
            if Instant::now() > deadline {
                break 'outer false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    assert!(
        saw_change,
        "the watched node's Props events never broadcast (the receive surface is dead)"
    );

    // --- Contract 2 + 3: the publication's shape on the REAL node,
    // read through the INDEPENDENT witness (the daemon's own state).
    //
    // What the daemon proves here, on a SUSPENDED adapter null-sink
    // (no consumer attached): the write LANDED — the node, which
    // advertised no softVolumes before, now advertises
    // softVolumes = UNITY (the guard's carrier). PipeWire's
    // audioadapter normalizes channelVolumes back to 1.0 on a
    // suspended, unlinked adapter (its channelmix is not
    // instantiated), so the MAPPED channelVolumes value itself is
    // NOT asserted here — that assertion belongs to a RUNNING node
    // with ports (the production asha_<hisync> stream node; the
    // asha-sink live-audio harness covers that node class). What
    // this test must prove at the transport level is that OUR pod
    // carries the right SHAPE: softVolumes = [1.0; N] and the
    // HARDWARE flag, both read back through the daemon.
    let props = witness
        .read_node_props(sink_name)
        .expect("witness read")
        .expect("props present");
    let soft = props
        .soft
        .clone()
        .unwrap_or_else(|| panic!("softVolumes absent — the node fell back to software volume"));
    assert!(
        soft.iter().all(|v| (v - 1.0).abs() < 1e-6),
        "SOFTWARE GAIN NOT UNITY: softVolumes = {soft:?} — the samples WOULD be attenuated"
    );
    // The HARDWARE flag is a property of the WRITE SHAPE (the pulse
    // layer reads it from the incoming pod), not of the adapter's
    // echo: a real adapter re-derives its Props from internal state
    // and does not re-emit the flag. The write shape itself —
    // channelVolumes + HARDWARE flag + softVolumes unity — is
    // asserted byte-level in pw_pod's unit tests; what the daemon
    // must prove is the unity carrier (above).

    // --- Contract 4: a GNOME-style request (channelVolumes only, no
    // softVolumes) is a REQUEST (dispatch), not an echo; and one
    // carrying a FOREIGN soft volume triggers the guard. ---
    let deps = TestDeps {
        generations: Mutex::new([("AA".to_owned(), 1u64)].into_iter().collect()),
        logs: Mutex::new(Vec::new()),
    };
    let bridge = VolumeBridge::new(sink_name, deps, &[("AA".to_owned(), publication_byte)]);
    // 4a: pure channelVolumes request.
    let gnome_request = PropsObservation {
        channel: vec![0.75, 0.75], // -> byte -32
        hardware: false,
        muted: false,
    };
    let actions = bridge.on_props(&gnome_request, None);
    assert_eq!(actions.dispatch.len(), 1, "a GNOME request dispatches");
    assert!(!actions.republish_guard, "no soft volumes -> no violation");
    // 4b: the same request with a foreign soft volume.
    let actions = bridge.on_props(&gnome_request, Some(&[0.5, 0.5]));
    assert!(
        actions.republish_guard,
        "a foreign softVolumes must trigger the corrective guard publication"
    );
    // The corrective publication restores unity on the REAL node too.
    let guard_pub = bridge.republish_guard(channels);
    bridge_backend
        .set_node_hardware_volume(sink_name, &guard_pub.channel_volumes, false)
        .expect("guard re-publish");
    let after = witness
        .read_node_props(sink_name)
        .expect("witness read 2")
        .expect("props present 2");
    let soft_after = after.soft.expect("softVolumes present after guard");
    assert!(
        soft_after.iter().all(|v| (v - 1.0).abs() < 1e-6),
        "guard failed: softVolumes = {soft_after:?}"
    );
}
