// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! LIVE test of the native PipeWire backend's registry/event path.
//!
//! Needs the `pipewire` daemon and `pw-cli` binaries; it starts its OWN
//! daemon in a private `XDG_RUNTIME_DIR` (no session manager, no
//! audio hardware), so it never touches the user's audio session.
//!
//! ```text
//! cargo test -p asha-audio --features pipewire --test pw_live_registry -- --ignored
//! ```
//!
//! Covers: connect failure without a daemon, sink appearance,
//! description in the snapshot, sink removal, daemon death
//! (`ServerRestarted` + fast-failing calls), and the backend's OWN
//! null-sink node materialization (create_null -> registry New ->
//! snapshot -> unload -> registry Remove). It does NOT cover the
//! loopback/combined routes (not implemented in the native backend
//! yet).
#![cfg(feature = "pipewire")]

#[path = "common/live_env.rs"]
mod live_env;

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use asha_audio::pulse_subscribe::{PulseEvent, PulseEventKind, PulseEventSource};
use asha_audio::pw::NativeBackend;
use asha_audio::routing::RoutingBackend;
use live_env::{ChildGuard, LiveEnv};

fn wait_event(
    src: &dyn PulseEventSource,
    secs: u64,
    mut want: impl FnMut(&PulseEvent) -> bool,
) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(ev) = src.recv_timeout(Duration::from_millis(200)) {
            if want(&ev) {
                return true;
            }
        }
    }
    false
}

fn have(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

#[test]
fn native_backend_registry_events_against_a_live_daemon() {
    if !have("pipewire") || !have("pw-cli") {
        let required = std::env::var("ASHA_REQUIRE_LIVE_PW").as_deref() == Ok("1");
        assert!(
            !required,
            "ASHA_REQUIRE_LIVE_PW=1 but pipewire / pw-cli is not installed"
        );
        eprintln!("NOT RUN: pipewire / pw-cli not installed (live daemon unavailable)");
        return;
    }
    let mut env = LiveEnv::new();
    let dir = tempfile::tempdir().unwrap();
    // 0700, as the daemon requires.
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    env.set("XDG_RUNTIME_DIR", dir.path().as_os_str());
    env.remove("PIPEWIRE_REMOTE");

    // A. No daemon: connect fails (the fallback-policy trigger).
    assert!(
        NativeBackend::connect().is_err(),
        "connect must fail without a server"
    );

    // B. Start a private daemon.
    let mut daemon = ChildGuard::new(
        Command::new("pipewire")
            .env("XDG_RUNTIME_DIR", dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn pipewire"),
    );
    let sock = dir.path().join("pipewire-0");
    let end = Instant::now() + Duration::from_secs(8);
    while !sock.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(sock.exists(), "daemon socket did not appear");
    std::thread::sleep(Duration::from_millis(300));

    let mut backend = NativeBackend::connect().expect("connect to the live daemon");
    let src = backend.event_source().expect("event source");

    // C. A sink node appears -> New event + snapshot entry with its
    // description.
    let mut cli = ChildGuard::new(
        Command::new("pw-cli")
            .env("XDG_RUNTIME_DIR", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn pw-cli"),
    );
    cli.child_mut()
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"create-node adapter { factory.name=support.null-audio-sink \
              node.name=asha_live_a media.class=Audio/Sink \
              node.description=ASHA_live_A }\n",
        )
        .unwrap();
    assert!(
        wait_event(src.as_ref(), 8, |e| matches!(
            e,
            PulseEvent::Sink { kind: PulseEventKind::New, name } if name == "asha_live_a"
        )),
        "no New sink event for the created node"
    );
    let sinks = backend.list_sinks().unwrap();
    let a = sinks
        .iter()
        .find(|s| s.name == "asha_live_a")
        .expect("snapshot lists the new sink");
    assert_eq!(a.description.as_deref(), Some("ASHA_live_A"));
    assert!(backend
        .describe_sinks()
        .unwrap()
        .iter()
        .any(|s| s.name == "asha_live_a"));

    // D. The creating client goes away -> the node is destroyed ->
    // Remove event (the id -> name map answers global_remove) and the
    // snapshot drops it.
    cli.terminate();
    assert!(
        wait_event(src.as_ref(), 8, |e| matches!(
            e,
            PulseEvent::Sink { kind: PulseEventKind::Remove, name } if name == "asha_live_a"
        )),
        "no Remove sink event after the node was destroyed"
    );
    assert!(!backend
        .list_sinks()
        .unwrap()
        .iter()
        .any(|s| s.name == "asha_live_a"));

    // D2. The BACKEND materializes its own null-sink node (the real
    // create_null, not a pw-cli client): the New event fires, the
    // snapshot lists it with its description, and unload DESTROYS the
    // server-side node (the Remove event) — the full create/unload
    // round-trip through the routing-backend boundary.
    use asha_audio::routing::NullSpec;
    let spec = NullSpec {
        name: "asha_backend_null".to_owned(),
        description: "ASHA backend null".to_owned(),
    };
    let route_id = backend
        .create_null(&spec)
        .expect("the backend's create_null succeeds against the live daemon");
    assert!(
        wait_event(src.as_ref(), 8, |e| matches!(
            e,
            PulseEvent::Sink { kind: PulseEventKind::New, name } if name == "asha_backend_null"
        )),
        "no New sink event for the backend's null-sink node"
    );
    let sinks = backend.list_sinks().unwrap();
    let b = sinks
        .iter()
        .find(|s| s.name == "asha_backend_null")
        .expect("snapshot lists the backend's null sink");
    assert_eq!(b.description.as_deref(), Some("ASHA backend null"));
    backend.unload(&route_id).expect("unload destroys the node");
    assert!(
        wait_event(src.as_ref(), 8, |e| matches!(
            e,
            PulseEvent::Sink { kind: PulseEventKind::Remove, name } if name == "asha_backend_null"
        )),
        "no Remove sink event after unload"
    );
    assert!(!backend
        .list_sinks()
        .unwrap()
        .iter()
        .any(|s| s.name == "asha_backend_null"));

    // E. The daemon dies -> ServerRestarted, and calls fail fast.
    daemon.terminate();
    assert!(
        wait_event(src.as_ref(), 8, |e| matches!(
            e,
            PulseEvent::ServerRestarted
        )),
        "no ServerRestarted after the daemon died"
    );
    let t0 = Instant::now();
    let err = backend.list_sinks().unwrap_err();
    assert!(err.contains("lost"), "unexpected error: {err}");
    assert!(t0.elapsed() < Duration::from_secs(1), "must fail fast");
}
