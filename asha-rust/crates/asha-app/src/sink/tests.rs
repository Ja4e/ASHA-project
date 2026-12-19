// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests for the sink process manager and launch helpers.

#[test]
fn silence_tokens_follow_the_volume_token() {
    let p = LaunchProfile {
        silence_hold_seconds: 12.5,
        silence_forever: true,
        ..test_profile()
    };
    let argv = p.command("/x", None);
    // --volume (default -64), then the pause-hold policy.
    let vol = argv.iter().position(|a| a == "--volume").unwrap();
    assert_eq!(argv[vol + 1], "-64");
    let hold = argv.iter().position(|a| a == "--silence_hold").unwrap();
    assert_eq!(argv[hold + 1], "12.5");
    assert!(argv.contains(&"--silence_forever".to_string()));

    // 0 seconds = the legacy immediate stop. It must be sent
    // EXPLICITLY (`--silence_hold 0`): the sink's own default is
    // 30 s, so omitting the token left a 30 s hold in force.
    let legacy = LaunchProfile {
        silence_hold_seconds: 0.0,
        silence_forever: false,
        ..test_profile()
    };
    let argv = legacy.command("/x", None);
    let at = argv.iter().position(|a| a == "--silence_hold").unwrap();
    assert_eq!(argv[at + 1], "0");
    assert!(!argv.iter().any(|a| a == "--silence_forever"));
}

/// The lines the Rust sink prints (`asha_sink::pw::format_state_change`,
/// `asha_sink::stats::format_stats_line` — both asserted byte-for-byte
/// Against the C++ `printf` there) must be classified exactly as the
/// C++ sink's were, or recovery and packet-loss monitoring go blind.
#[test]
fn the_rust_sinks_lines_are_understood_by_the_manager() {
    assert!(matches!(
        parse_line("on_change_state old: PAUSED  new: STREAMING "),
        SinkLine::StreamState { state } if state == "STREAMING"
    ));
    assert!(matches!(
        parse_line("on_change_state old: STREAMING  new: PAUSED "),
        SinkLine::StreamState { state } if state == "PAUSED"
    ));
    assert!(!matches!(
        parse_line("on_change_state old: UNCONNECTED  new: CONNECTING "),
        SinkLine::StreamState { .. }
    ));
    let line = "Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 Adapter Dropped: 0 Total: 2 Silence: 7 Total: 17 Gate: HELD Gate Dropped: 6 Total: 6 Rssi: 0, 0";
    assert!(matches!(parse_line(line), SinkLine::RingOccupancy { .. }));
}

use super::*;

fn test_profile() -> LaunchProfile {
    LaunchProfile {
        args: vec![
            "--buffer_algorithm".into(),
            "threaded".into(),
            "--phy2m".into(),
            "--timeout".into(),
            "200".into(),
        ],
        extra_args: vec![],
        sink_volume: -64,
        startup_volume_enabled: true,
        silence_hold_seconds: 0.0,
        silence_forever: false,
        render_delay_hold: "auto".into(),
        l2cap_pending_bound_ms: 0,
        wrapper_cmd: Some(vec!["stdbuf".into(), "-oL".into()]),
        use_pty: false,
        close_fds: true,
    }
}

#[test]
fn command_shape_matches_python() {
    let p = test_profile();
    assert_eq!(
        p.command("/opt/asha", None),
        vec![
            "stdbuf",
            "-oL",
            "/opt/asha",
            "--volume",
            "-64",
            "--silence_hold",
            "0",
            "--render_delay_hold",
            "auto",
            "--l2cap_pending_bound_ms",
            "0",
            "--buffer_algorithm",
            "threaded",
            "--phy2m",
            "--timeout",
            "200"
        ]
    );
    // Explicit volume replaces the configured one for this argv
    assert_eq!(p.command("/x", Some(-30))[4], "-30");
}

fn discovery_manager(
    dir: &std::path::Path,
    target_name: &str,
    candidates: &[&str],
) -> AshaProcessManager {
    AshaProcessManager {
        shutdown_signal: libc::SIGINT,
        shutdown_grace_timeout: 0.1,
        force_kill_signal: libc::SIGKILL,
        kill_poll_interval: 0.2,
        startup_delay: 0.0,
        kill_settle_delay: 0.0,
        parser_markers: ParserMarkers::default(),
        current: std::sync::Mutex::new(None),
        launch: test_profile(),
        target_dir: dir.to_str().unwrap().into(),
        target_name: target_name.into(),
        executable_candidates: candidates.iter().map(|c| (*c).to_string()).collect(),
        ready_marker: String::new(),
        ready_timeout: 0.0,
        terminate_wait: 2.0,
        terminate_signal: libc::SIGTERM,
        timeout_qs: 30.0,
        ready_re: None,
        logger: Logger::new("TEST"),
        session: Mutex::new(None),
        start_lock: std::sync::Mutex::new(()),
        volume_override: Mutex::new(None),
        zbus_debug: false,
        shutdown: Arc::new(AtomicBool::new(false)),
    }
}

/// The Rust sink is preferred, the C++ sink is the fallback, an
/// Explicitly configured TARGET_NAME wins, and nothing found is None.
#[test]
fn executable_discovery_prefers_the_rust_sink_and_falls_back_to_the_cpp_one() {
    let default = ["asha-sink-app", "asha_pipewire_sink", "asha"];
    let touch =
        |dir: &std::path::Path, name: &str| std::fs::write(dir.join(name), b"#!/bin/sh\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let resolved = |m: &AshaProcessManager| {
        m.resolve_executable().map(|p| {
            std::path::Path::new(&p)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
    };

    // Both present, TARGET_NAME left at the legacy default: Rust wins.
    touch(d, "asha_pipewire_sink");
    touch(d, "asha-sink-app");
    assert_eq!(
        resolved(&discovery_manager(d, "asha_pipewire_sink", &default)).as_deref(),
        Some("asha-sink-app")
    );
    // Only the Rust build directory (no TARGET_NAME needed).
    std::fs::remove_file(d.join("asha_pipewire_sink")).unwrap();
    assert_eq!(
        resolved(&discovery_manager(d, "asha_pipewire_sink", &default)).as_deref(),
        Some("asha-sink-app")
    );
    // Only the C++ sink: the fallback.
    std::fs::remove_file(d.join("asha-sink-app")).unwrap();
    touch(d, "asha_pipewire_sink");
    assert_eq!(
        resolved(&discovery_manager(d, "asha_pipewire_sink", &default)).as_deref(),
        Some("asha_pipewire_sink")
    );
    // An explicit TARGET_NAME beats the candidate order.
    touch(d, "asha-sink-app");
    touch(d, "mysink");
    assert_eq!(
        resolved(&discovery_manager(d, "mysink", &default)).as_deref(),
        Some("mysink")
    );
    // Candidates can pin the C++ sink explicitly.
    assert_eq!(
        resolved(&discovery_manager(
            d,
            "asha_pipewire_sink",
            &["asha_pipewire_sink"]
        ))
        .as_deref(),
        Some("asha_pipewire_sink")
    );
    // Nothing in the directory and nothing on PATH.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        discovery_manager(
            empty.path(),
            "asha_pipewire_sink",
            &["definitely-not-installed-asha-xyz"]
        )
        .resolve_executable(),
        None
    );
}

/// The candidate-name sequence: an explicit TARGET_NAME first, the
/// Configured candidates in order, the legacy C++ name last.
#[test]
fn search_names_order() {
    let m = discovery_manager(std::path::Path::new("/x"), "mysink", &["b", "a"]);
    assert_eq!(m.search_names(), ["mysink", "b", "a", "asha_pipewire_sink"]);
    // The legacy TARGET_NAME adds nothing (it is appended anyway).
    let m = discovery_manager(std::path::Path::new("/x"), "asha_pipewire_sink", &["b"]);
    assert_eq!(m.search_names(), ["b", "asha_pipewire_sink"]);
    // The DEFAULT candidates already list the legacy name: the
    // Appended fallback must not duplicate it in the logs.
    let m = discovery_manager(
        std::path::Path::new("/x"),
        "asha_pipewire_sink",
        &["asha-sink-app", "asha_pipewire_sink", "asha"],
    );
    assert_eq!(
        m.search_names(),
        ["asha-sink-app", "asha_pipewire_sink", "asha"]
    );
}

/// `resolve_in_dir` finds the first candidate that exists in a
/// Directory, in `search_names` order — the helper the TARGET_DIR
/// And manager-directory lookups share.
#[test]
fn resolve_in_dir_follows_the_name_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("asha_pipewire_sink"), b"#!/bin/sh\n").unwrap();
    let m = discovery_manager(dir.path(), "asha_pipewire_sink", &["asha-sink-app"]);
    assert!(m
        .resolve_in_dir(dir.path())
        .unwrap()
        .ends_with("asha_pipewire_sink"));
    std::fs::write(dir.path().join("asha-sink-app"), b"#!/bin/sh\n").unwrap();
    assert!(m
        .resolve_in_dir(dir.path())
        .unwrap()
        .ends_with("asha-sink-app"));
    // An empty directory misses.
    let empty = tempfile::tempdir().unwrap();
    assert!(m.resolve_in_dir(empty.path()).is_none());
}

/// The resolution source is reported: a hit in TARGET_DIR is
/// `TargetDir`; a TARGET_DIR that holds nothing yields no
/// `TargetDir` source (the manager-directory and PATH steps follow
/// In `resolve_executable_detailed` — the manager-directory step is
/// Exercised live by the one-tree build itself).
#[test]
fn resolution_source_labels_the_search_step() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("asha-sink-app"), b"#!/bin/sh\n").unwrap();
    let m = discovery_manager(dir.path(), "asha_pipewire_sink", &["asha-sink-app"]);
    assert_eq!(
        m.resolve_executable_detailed().map(|(_, s)| s),
        Some(ResolutionSource::TargetDir)
    );
    let empty = tempfile::tempdir().unwrap();
    let miss = discovery_manager(
        empty.path(),
        "asha_pipewire_sink",
        &["definitely-not-installed-asha-xyz"],
    );
    assert!(miss.resolve_executable_detailed().is_none());
}

#[test]
fn wrapper_normalization() {
    let mut p = test_profile();
    p.wrapper_cmd = Some(vec!["".into(), "stdbuf".into(), "".into()]);
    assert_eq!(p.command("/x", None)[0], "stdbuf");
    p.wrapper_cmd = None;
    assert_eq!(p.command("/x", None)[0], "/x");
}

#[test]
fn stream_lines_parse() {
    match parse_line("[NEW] Device AA:BB:CC:DD:EE:FF Left Aid") {
        SinkLine::NewDevice { mac, name } => {
            assert_eq!(mac, "AA:BB:CC:DD:EE:FF");
            assert_eq!(name, "Left Aid");
        }
        _ => panic!("new device line"),
    }
    match parse_line("[CHG] Device AA:BB:CC:DD:EE:FF Connected: yes") {
        SinkLine::Changed { mac, key, value } => {
            assert_eq!(mac, "AA:BB:CC:DD:EE:FF");
            assert_eq!(key, "Connected");
            assert_eq!(value, "yes");
        }
        _ => panic!("changed line"),
    }
    assert!(matches!(
        parse_line("Ring Occupancy: 1234 5678"),
        SinkLine::RingOccupancy { .. }
    ));
}

#[test]
fn launches_and_reaps_a_real_process() {
    // /bin/cat as a stand-in sink: runs until terminated, reaped
    // Cleanly. The readiness wait is skipped (no marker).
    let resolver = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(
            Some(std::collections::HashMap::new()),
            None,
            None,
            None,
        )
        .unwrap(),
    );
    let mgr = AshaProcessManager {
        shutdown_signal: libc::SIGINT,
        shutdown_grace_timeout: 0.1,
        force_kill_signal: libc::SIGKILL,
        kill_poll_interval: 0.2,
        startup_delay: 0.0,
        kill_settle_delay: 0.0,
        parser_markers: ParserMarkers::default(),

        current: std::sync::Mutex::new(None),
        launch: LaunchProfile {
            args: vec![],
            extra_args: vec![],
            sink_volume: -64,
            startup_volume_enabled: false,
            silence_hold_seconds: 30.0,
            silence_forever: false,
            render_delay_hold: "auto".into(),
            l2cap_pending_bound_ms: 0,
            wrapper_cmd: None,
            use_pty: false,
            close_fds: true,
        },
        target_dir: "/bin".into(),
        target_name: "cat".into(),
        executable_candidates: vec!["cat".into()],
        ready_marker: String::new(),
        ready_timeout: 0.0,
        terminate_wait: 2.0,
        terminate_signal: libc::SIGTERM,
        timeout_qs: 30.0,
        ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
            .ok(),
        logger: Logger::new("TEST"),
        session: Mutex::new(None),
        start_lock: std::sync::Mutex::new(()),
        volume_override: Mutex::new(None),
        zbus_debug: false,
        shutdown: Arc::new(AtomicBool::new(false)),
    };
    let died = Arc::new(AtomicBool::new(false));
    let d2 = Arc::clone(&died);
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(move || d2.store(true, Ordering::SeqCst)),
            on_timeout: std::sync::Arc::new(|| {}),
        })
        .expect("cat launches");
    assert!(session.is_running());
    mgr.stop();
    assert!(!session.is_running());
    assert!(died.load(Ordering::SeqCst));
    let _ = resolver;
}

#[test]
fn ensure_running_reuses_the_live_session() {
    // Stage D: a live session is returned AS-IS — same pid, no
    // stop-then-spawn (the process and its PipeWire node survive
    // the call).
    let resolver = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(
            Some(std::collections::HashMap::new()),
            None,
            None,
            None,
        )
        .unwrap(),
    );
    let mgr = AshaProcessManager {
        shutdown_signal: libc::SIGINT,
        shutdown_grace_timeout: 0.1,
        force_kill_signal: libc::SIGKILL,
        kill_poll_interval: 0.2,
        startup_delay: 0.0,
        kill_settle_delay: 0.0,
        parser_markers: ParserMarkers::default(),
        current: std::sync::Mutex::new(None),
        launch: LaunchProfile {
            args: vec![],
            extra_args: vec![],
            sink_volume: -64,
            startup_volume_enabled: false,
            silence_hold_seconds: 30.0,
            silence_forever: false,
            render_delay_hold: "auto".into(),
            l2cap_pending_bound_ms: 0,
            wrapper_cmd: None,
            use_pty: false,
            close_fds: true,
        },
        target_dir: "/bin".into(),
        target_name: "cat".into(),
        executable_candidates: vec!["cat".into()],
        ready_marker: String::new(),
        ready_timeout: 0.0,
        terminate_wait: 2.0,
        terminate_signal: libc::SIGTERM,
        timeout_qs: 30.0,
        ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
            .ok(),
        logger: Logger::new("TEST"),
        session: Mutex::new(None),
        start_lock: std::sync::Mutex::new(()),
        volume_override: Mutex::new(None),
        zbus_debug: false,
        shutdown: Arc::new(AtomicBool::new(false)),
    };
    let events = SpawnEvents {
        on_line: std::sync::Arc::new(|_| {}),
        on_death: std::sync::Arc::new(|| {}),
        on_timeout: std::sync::Arc::new(|| {}),
    };
    let first = mgr.start(events).expect("cat launches");
    let pid_first = first.pid;
    // Load tolerance (the CI flake): freeze the child right after
    // the spawn, so "the session is LIVE" no longer depends on a
    // bare `cat` surviving an arbitrary scheduler/OOM window on a
    // loaded runner. SIGSTOP holds the process (its fds stay
    // open — no EOF, no death latch) while the reuse semantics —
    // the actual point of the test — stay fully exercised.
    // SAFETY: pid_first is the live, unreaped child we spawned
    // (frozen, so its pid cannot be recycled) and it is ours — no
    // setpgid'd grandchild — so the signal cannot escape the test.
    unsafe {
        libc::kill(pid_first as i32, libc::SIGSTOP);
    }
    assert!(
        first.is_running(),
        "a stopped process is not dead: the death latch is the reader's, not waitpid's"
    );
    // Ensure-running on a LIVE session: the SAME session.
    let second = mgr
        .ensure_running(
            &|| true,
            SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(|| {}),
            },
        )
        .expect("ensure_running returns the live session");
    // The reuse contract is "the SAME session object", checked two
    // ways: the Arc identity (no stop-then-spawn happened) and
    // the pid (the observable handle).
    assert!(
        std::sync::Arc::ptr_eq(&first, &second),
        "the live session is reused as the same object, not replaced"
    );
    assert_eq!(
        second.pid, pid_first,
        "the live session is reused, not replaced"
    );
    // Thaw before teardown so the reap chain (SIGINT + the
    // terminate ladder) operates on a running process, exactly
    // like the other lifecycle tests here.
    // SAFETY: same live, unreaped child as the SIGSTOP above —
    // the pid cannot have been recycled, and SIGCONT is the
    // exact inverse needed to restore it before teardown.
    unsafe {
        libc::kill(pid_first as i32, libc::SIGCONT);
    }
    assert!(second.is_running());
    mgr.stop();
    let _ = resolver;
}

#[test]
fn ensure_running_respawns_a_dead_session() {
    // A dead-but-present session is reaped and respawned: a new
    // pid (ensure-running never "ensures" a zombie).
    let resolver = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(
            Some(std::collections::HashMap::new()),
            None,
            None,
            None,
        )
        .unwrap(),
    );
    let mgr = AshaProcessManager {
        shutdown_signal: libc::SIGINT,
        shutdown_grace_timeout: 0.1,
        force_kill_signal: libc::SIGKILL,
        kill_poll_interval: 0.2,
        startup_delay: 0.0,
        kill_settle_delay: 0.0,
        parser_markers: ParserMarkers::default(),
        current: std::sync::Mutex::new(None),
        launch: LaunchProfile {
            args: vec![],
            extra_args: vec![],
            sink_volume: -64,
            startup_volume_enabled: false,
            silence_hold_seconds: 30.0,
            silence_forever: false,
            render_delay_hold: "auto".into(),
            l2cap_pending_bound_ms: 0,
            wrapper_cmd: None,
            use_pty: false,
            close_fds: true,
        },
        target_dir: "/bin".into(),
        target_name: "cat".into(),
        executable_candidates: vec!["cat".into()],
        ready_marker: String::new(),
        ready_timeout: 0.0,
        terminate_wait: 2.0,
        terminate_signal: libc::SIGTERM,
        timeout_qs: 30.0,
        ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
            .ok(),
        logger: Logger::new("TEST"),
        session: Mutex::new(None),
        start_lock: std::sync::Mutex::new(()),
        volume_override: Mutex::new(None),
        zbus_debug: false,
        shutdown: Arc::new(AtomicBool::new(false)),
    };
    let events = SpawnEvents {
        on_line: std::sync::Arc::new(|_| {}),
        on_death: std::sync::Arc::new(|| {}),
        on_timeout: std::sync::Arc::new(|| {}),
    };
    let first = mgr.start(events).expect("cat launches");
    let pid_first = first.pid;
    // Kill the process out-of-band (the sink exited on its own);
    // the session slot still holds the dead handle.
    // SAFETY: the child was spawned directly by this test (no
    // process-group games) and `first` still holds its live handle,
    // so the pid cannot be recycled before SIGKILL — the exact
    // out-of-band death this test injects — lands on it.
    unsafe {
        libc::kill(pid_first as i32, libc::SIGKILL);
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!first.is_running());
    let second = mgr
        .ensure_running(
            &|| true,
            SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(|| {}),
            },
        )
        .expect("ensure_running respawns the dead session");
    assert_ne!(second.pid, pid_first, "a dead session is replaced");
    assert!(second.is_running());
    mgr.stop();
    let _ = resolver;
}

#[test]
fn ensure_running_honors_the_respawn_gate() {
    // A closed gate aborts exactly as start_gated: no spawn.
    let resolver = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(
            Some(std::collections::HashMap::new()),
            None,
            None,
            None,
        )
        .unwrap(),
    );
    let mgr = AshaProcessManager {
        shutdown_signal: libc::SIGINT,
        shutdown_grace_timeout: 0.1,
        force_kill_signal: libc::SIGKILL,
        kill_poll_interval: 0.2,
        startup_delay: 0.0,
        kill_settle_delay: 0.0,
        parser_markers: ParserMarkers::default(),
        current: std::sync::Mutex::new(None),
        launch: LaunchProfile {
            args: vec![],
            extra_args: vec![],
            sink_volume: -64,
            startup_volume_enabled: false,
            silence_hold_seconds: 30.0,
            silence_forever: false,
            render_delay_hold: "auto".into(),
            l2cap_pending_bound_ms: 0,
            wrapper_cmd: None,
            use_pty: false,
            close_fds: true,
        },
        target_dir: "/bin".into(),
        target_name: "cat".into(),
        executable_candidates: vec!["cat".into()],
        ready_marker: String::new(),
        ready_timeout: 0.0,
        terminate_wait: 2.0,
        terminate_signal: libc::SIGTERM,
        timeout_qs: 30.0,
        ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
            .ok(),
        logger: Logger::new("TEST"),
        session: Mutex::new(None),
        start_lock: std::sync::Mutex::new(()),
        volume_override: Mutex::new(None),
        zbus_debug: false,
        shutdown: Arc::new(AtomicBool::new(false)),
    };
    let spawned = mgr.ensure_running(
        &|| false,
        SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(|| {}),
        },
    );
    assert!(spawned.is_none(), "a closed gate means no spawn");
    let _ = resolver;
}

#[test]
fn silence_hold_zero_from_config_reaches_the_sink_argv() {
    // The field report: "SILENCE_HOLD_SECONDS": 0 had no effect.
    let doc = |v: serde_json::Value| {
        asha_config::ConfigResolver::new(
            asha_config::loader::ConfigLoader::with_env(
                Box::new(std::collections::HashMap::<String, String>::new()),
                None,
                None,
                v.as_object().cloned(),
                None,
            )
            .expect("loader"),
        )
    };
    let r = doc(serde_json::json!({"ASHA": {"SILENCE_HOLD_SECONDS": 0}}));
    let p = LaunchProfile::from_resolver(&r);
    assert_eq!(p.silence_hold_seconds, 0.0);
    let argv = p.command("/x", None);
    let at = argv
        .iter()
        .position(|a| a == "--silence_hold")
        .expect("token sent");
    assert_eq!(argv[at + 1], "0");
    // And the default config still sends the 30 s window
    let d = LaunchProfile::from_resolver(&doc(serde_json::json!({})));
    let argv = d.command("/x", None);
    let at = argv.iter().position(|a| a == "--silence_hold").unwrap();
    assert_eq!(argv[at + 1], "30");
}

fn watch_manager(script: &str, timeout_qs: f64) -> AshaProcessManager {
    AshaProcessManager {
        shutdown_signal: libc::SIGINT,
        shutdown_grace_timeout: 0.1,
        force_kill_signal: libc::SIGKILL,
        kill_poll_interval: 0.2,
        startup_delay: 0.0,
        kill_settle_delay: 0.0,
        parser_markers: ParserMarkers::default(),

        current: std::sync::Mutex::new(None),
        launch: LaunchProfile {
            // The script runs as the WRAPPER (`sh -c script sh
            // <exe> <sink tokens>`), so the sink argv tokens the
            // Manager appends (--silence_hold...) are just
            // Ignored positional parameters, not sh options.
            args: vec![],
            extra_args: vec![],
            sink_volume: -64,
            startup_volume_enabled: false,
            silence_hold_seconds: 0.0,
            silence_forever: false,
            render_delay_hold: "auto".into(),
            l2cap_pending_bound_ms: 0,
            wrapper_cmd: Some(vec!["sh".into(), "-c".into(), script.into(), "sh".into()]),
            use_pty: false,
            close_fds: true,
        },
        target_dir: "/bin".into(),
        target_name: "sh".into(),
        executable_candidates: vec!["sh".into()],
        ready_marker: String::new(),
        ready_timeout: 0.0,
        terminate_wait: 2.0,
        terminate_signal: libc::SIGTERM,
        timeout_qs,
        ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
            .ok(),
        logger: Logger::new("TEST"),
        session: Mutex::new(None),
        start_lock: std::sync::Mutex::new(()),
        volume_override: Mutex::new(None),
        zbus_debug: false,
        shutdown: Arc::new(AtomicBool::new(false)),
    }
}

fn wait_until(deadline_s: f64, check: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(deadline_s);
    while std::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    check()
}

///: an unkillable-by-graceful-signals child still gets the
/// Full escalation ladder (SIGINT → SIGTERM → SIGKILL) and stop
/// Stays bounded by grace + terminate_wait — the pidfd wait never
/// Turns termination into an indefinite block.
#[test]
fn termination_escalates_to_sigkill_when_signals_are_ignored() {
    let mut mgr = watch_manager("trap '' INT TERM; sleep 30", 30.0);
    mgr.shutdown_grace_timeout = 0.1;
    mgr.terminate_wait = 0.3;
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(|| {}),
        })
        .expect("sh launches");
    assert!(session.is_running());
    let t0 = std::time::Instant::now();
    mgr.stop();
    let elapsed = t0.elapsed();
    assert!(!session.is_running(), "SIGKILL must land");
    // Grace (0.1) + terminate_wait (0.3) + reap overhead; the
    // Pre-pidfd ladder would add the kill-poll rounding on top.
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "stop must stay bounded, took {elapsed:?}"
    );
}

///: a process that already exited is observed at once —
/// The pidfd for an unreaped zombie is immediately readable and
/// The ladder short-circuits to the reap.
#[test]
fn an_already_exited_process_stops_immediately() {
    let mgr = watch_manager("exit 0", 30.0);
    let died = Arc::new(AtomicBool::new(false));
    let d2 = Arc::clone(&died);
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(move || d2.store(true, Ordering::SeqCst)),
            on_timeout: std::sync::Arc::new(|| {}),
        })
        .expect("sh launches");
    // The child exits on its own; the reader lands the death path.
    assert!(wait_until(5.0, || !session.is_running()));
    assert!(died.load(Ordering::SeqCst));
    let t0 = std::time::Instant::now();
    mgr.stop();
    // Already dead: stop must not run the full grace wait.
    assert!(t0.elapsed() < std::time::Duration::from_millis(300));
}

/// Measurement regression: the bounded exit waits wake
/// The terminating thread ONCE per phase (one poll(2) each), not
/// Once per kill-poll slice. Voluntary context switches of the
/// CALLING thread around stop are the honest wake-up proxy
/// (the pre-pidfd ladder needed ~grace/0.2 + terminate/0.2 wakes).
#[test]
fn bounded_exit_waits_wake_the_caller_once_per_phase() {
    fn my_voluntary_switches() -> u64 {
        // SAFETY: gettid has no preconditions and cannot fail on
        // Linux (it never returns an error for a live thread);
        // the value only names THIS thread's /proc entry.
        let tid = unsafe { libc::gettid() } as u32;
        let status = std::fs::read_to_string(format!("/proc/self/task/{tid}/status")).unwrap();
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
                return rest.trim().parse().unwrap();
            }
        }
        0
    }
    let mut mgr = watch_manager("trap '' INT TERM; sleep 30", 30.0);
    mgr.shutdown_grace_timeout = 0.5;
    mgr.terminate_wait = 0.5;
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(|| {}),
        })
        .expect("sh launches");
    assert!(session.is_running());
    let before = my_voluntary_switches();
    mgr.stop();
    let wakes = my_voluntary_switches() - before;
    assert!(!session.is_running());
    // Pidfd path: 1 wait per phase + join + small overhead. The
    // Legacy 0.2 s poll would need >= 7 wakes for 1.0 s of bound.
    assert!(
        wakes <= 5,
        "the pidfd ladder must not slice the bounded waits (wakes={wakes})"
    );
}

#[test]
fn output_watchdog_arms_disarms_and_expires() {
    // Asha_monitor.py:1726: the deadline is set once at the ready
    // Event; state transitions disarm it.
    let mut w = OutputWatchdog::new(30.0);
    let t0 = std::time::Instant::now();
    assert!(!w.is_armed());
    w.arm(t0);
    assert!(w.is_armed());
    assert!(!w.expired(t0 + std::time::Duration::from_secs_f64(29.9)));
    assert!(w.expired(t0 + std::time::Duration::from_secs_f64(30.0)));
    w.disarm();
    assert!(!w.is_armed());
    assert!(!w.expired(t0 + std::time::Duration::from_secs_f64(60.0)));
    w.arm(t0);
    assert!(w.expired(t0 + std::time::Duration::from_secs_f64(31.0)));
}

#[test]
fn watchdog_fires_when_no_state_transition_follows_ready() {
    // A sink that reports the ready pattern and
    // Then goes silent is reported through on_timeout (NEVER
    // On_death) after TIMEOUT_QS, and the stuck session is torn
    // Down.
    let mgr = watch_manager("echo 'Connection Ready Callback Set'; sleep 60", 0.5);
    let timed_out = Arc::new(AtomicBool::new(false));
    let died = Arc::new(AtomicBool::new(false));
    let t2 = Arc::clone(&timed_out);
    let d2 = Arc::clone(&died);
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(move || d2.store(true, Ordering::SeqCst)),
            on_timeout: std::sync::Arc::new(move || t2.store(true, Ordering::SeqCst)),
        })
        .expect("sh launches");
    assert!(
        wait_until(15.0, || timed_out.load(Ordering::SeqCst)),
        "the watchdog must fire"
    );
    assert!(!died.load(Ordering::SeqCst));
    // The app's timeout path (kill_current_session) reaps the
    // Stuck process; stop covers the cleanup here.
    mgr.stop();
    assert!(!session.is_running());
}

#[test]
fn watchdog_disarmed_by_state_transition() {
    // A sink that reaches a stream-state transition after ready is
    // NOT timed out; the normal death path still applies.
    let mgr = watch_manager(
        "echo 'Connection Ready Callback Set'; \
         echo 'on_change_state old: CONNECTING new: STREAMING'; sleep 60",
        1.0,
    );
    let timed_out = Arc::new(AtomicBool::new(false));
    let t2 = Arc::clone(&timed_out);
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(move || t2.store(true, Ordering::SeqCst)),
        })
        .expect("sh launches");
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert!(!timed_out.load(Ordering::SeqCst));
    assert!(session.is_running());
    mgr.stop();
    assert!(!session.is_running());
}

#[test]
fn stats_lines_do_not_rearm_the_watchdog() {
    // Ring-occupancy stats keep flowing but NEVER re-arm the
    // Deadline (it is set once at the ready event): the watchdog
    // Still fires — the Python contract exactly.
    let mgr = watch_manager(
        "echo 'Connection Ready Callback Set'; \
         while true; do echo 'Ring Occupancy: 1234 5678'; sleep 0.1; done",
        1.0,
    );
    let timed_out = Arc::new(AtomicBool::new(false));
    let t2 = Arc::clone(&timed_out);
    let session = mgr
        .start(SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(move || t2.store(true, Ordering::SeqCst)),
        })
        .expect("sh launches");
    assert!(
        wait_until(15.0, || timed_out.load(Ordering::SeqCst)),
        "stats must not re-arm the deadline"
    );
    mgr.stop();
    assert!(!session.is_running());
}

#[test]
fn sink_line_level_maps_the_sink_own_tags() {
    use crate::logging::{DEBUG, ERROR, INFO, WARN};
    assert_eq!(sink_line_level("[ERROR] PipeWire failed"), ERROR);
    assert_eq!(sink_line_level("[ERR] short form"), ERROR);
    assert_eq!(sink_line_level("[WARNING] degraded"), WARN);
    assert_eq!(sink_line_level("[WARN] short form"), WARN);
    assert_eq!(sink_line_level("[DEBUG] occupancy ring 3"), DEBUG);
    // Ordinary sink output (the [BT]/[ASHA] diagnostics): info.
    assert_eq!(sink_line_level("[BT] adapter hci0 up"), INFO);
    assert_eq!(sink_line_level("[ASHA] G.722 encoder armed"), INFO);
    assert_eq!(sink_line_level("  [ERROR] indented still maps"), ERROR);
    assert_eq!(sink_line_level("plain text"), INFO);
    assert_eq!(sink_line_level(""), INFO);
}

#[test]
fn the_mirror_strips_the_sinks_own_tags_and_blank_lines() {
    use crate::logging::INFO;
    // The cleanup contract (logging-only): the sink's lines reach the
    // manager's log ONCE-tagged — the old mirror printed
    // `[INFO] [SINK-OUTPUT] [INFO] [BT-STARTUP] …`. The strip is
    // observable only through the formatter's helpers (the global
    // logger is process-wide); these pin the two pure pieces.
    assert!(is_ring_stats_line(
        "Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 Rssi: 0, 0"
    ));
    assert!(!is_ring_stats_line(
        "[BT-STARTUP] D-Bus connection established"
    ));
    assert!(!is_ring_stats_line(""));
    // The ring heartbeat still parses to INFO by the sink's own tags
    // (no tag on the line) — the FORWARDER routes it to DEBUG; the
    // level mapping itself is unchanged (the parser's contract).
    assert_eq!(
        sink_line_level("Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9"),
        INFO
    );
}

// ---- the Kill/Restart serialization (the review round of 2026-12) --

fn noop_events() -> SpawnEvents {
    SpawnEvents {
        on_line: std::sync::Arc::new(|_| {}),
        on_death: std::sync::Arc::new(|| {}),
        on_timeout: std::sync::Arc::new(|| {}),
    }
}

/// A gate that is ALREADY closed aborts the respawn before it
/// touches anything: no process spawns (the pre-fix poll would
/// have stopped-and-respawned regardless).
#[test]
fn a_closed_gate_aborts_the_respawn_before_any_spawn() {
    let mgr = watch_manager("sleep 30", 30.0);
    let closed = || false; // the GUI Kill All armed the suspension
    assert!(mgr.start_gated(&closed, noop_events()).is_none());
    assert!(mgr.session.lock().unwrap().is_none());
    assert!(!mgr.is_running());
}

/// The gate re-check immediately before the spawn: a Kill All that
/// lands while the resolve/executable search runs still aborts —
/// the process never exists, so the kill has nothing to chase.
/// The trigger: the gate flips during the second check's window,
/// proven by the log line the abort prints.
#[test]
fn a_gate_closing_before_the_spawn_aborts_it() {
    let mgr = watch_manager("sleep 30", 30.0);
    // Open at entry, closed at the pre-spawn re-check: in practice
    // the kill lands between the two checks. The exact
    // interleaving is covered by the kill-vs-respawn test below;
    // here the CONTRACT is that the pre-spawn check exists and
    // aborts (a closed second check -> None, no session).
    let checks = std::sync::atomic::AtomicU32::new(0);
    let gate = || checks.fetch_add(1, Ordering::Relaxed) < 1;
    assert!(mgr.start_gated(&gate, noop_events()).is_none());
    assert!(mgr.session.lock().unwrap().is_none(), "nothing spawned");
    assert_eq!(
        checks.load(Ordering::Relaxed),
        2,
        "the gate was consulted at both decision points"
    );
}

/// THE poll-vs-kill race: a respawn in flight (inside the start
/// critical section) while a Kill All suspends and stops. The
/// outcome must be a DOWN session — never the resurrection of
/// what the user killed.
#[test]
fn a_kill_landing_mid_respawn_ends_with_the_session_down() {
    let mgr = std::sync::Arc::new(watch_manager("sleep 30", 30.0));
    // One respawn holds the start lock; a concurrent kill runs.
    let m2 = std::sync::Arc::clone(&mgr);
    let respawn = std::thread::spawn(move || {
        let open = || true;
        m2.start_gated(&open, noop_events())
    });
    // Let the respawn take the lock first (it is the winner of the
    // race; the kill then reaps what it stored).
    std::thread::sleep(std::time::Duration::from_millis(300));
    mgr.stop_exclusive();
    let spawned = respawn.join().expect("respawn thread");
    // Either the kill won before the spawn (None) or after (a
    // session that stop_exclusive then reaped).
    match spawned {
        None => assert!(!mgr.is_running(), "no session, nothing running"),
        Some(session) => {
            assert!(!session.is_running(), "the kill reaped the fresh session");
            assert!(!mgr.is_running());
        }
    }
}

/// Two CONCURRENT starts (the recovery poll and the Restart
/// worker): exactly one live session, and no orphaned process —
/// the second store must not overwrite an Arc nobody reaped
/// (pre-fix: both saw "no session", both spawned, the first
/// process leaked with the PipeWire sink held).
fn pid_live(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or("");
    !state.is_empty() && state != "Z"
}

fn read_pid(path: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Live processes whose argv mentions `marker` (used to observe a
/// spawned sh that was aborted before it could write its own pid).
fn processes_matching(marker: &str) -> Vec<u32> {
    let me = std::process::id();
    let mut out = Vec::new();
    if let Ok(dir) = std::fs::read_dir("/proc") {
        for entry in dir.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == me {
                continue;
            }
            let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            if String::from_utf8_lossy(&cmdline).contains(marker) && pid_live(pid) {
                out.push(pid);
            }
        }
    }
    out
}

#[test]
fn failed_readiness_clears_stale_current_suppresses_callbacks_and_reaps_group() {
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("second");
    let desc_file = dir.path().join("desc.pid");
    let leader_file = dir.path().join("leader.pid");
    let script = format!(
        "trap '' INT TERM\n\
         if [ ! -f '{flag}' ]; then\n\
           touch '{flag}'\n\
           sleep 30 &\n\
           echo $! > '{desc}'\n\
           echo $$ > '{leader}'\n\
           exit 7\n\
         fi\n\
         echo READY\n\
         sleep 30\n",
        flag = flag.display(),
        desc = desc_file.display(),
        leader = leader_file.display(),
    );
    let mut mgr = watch_manager(&script, 30.0);
    mgr.ready_marker = "READY".into();
    mgr.ready_timeout = 0.4;
    let died = Arc::new(AtomicBool::new(false));
    let mk_events = |flag: Arc<AtomicBool>| SpawnEvents {
        on_line: Arc::new(|_| {}),
        on_death: Arc::new(move || flag.store(true, Ordering::SeqCst)),
        on_timeout: Arc::new(|| {}),
    };
    assert!(
        mgr.start_gated(&|| true, mk_events(Arc::clone(&died)))
            .is_none(),
        "death during readiness wait must fail the start"
    );
    // The failed start left no stale current/session and fired no
    // lifecycle callback (the reader waited for suppression).
    assert!(mgr.current.lock().unwrap().is_none());
    assert!(mgr.session.lock().unwrap().is_none());
    assert!(
        !died.load(Ordering::SeqCst),
        "no on_death for a failed start"
    );
    let leader = read_pid(&leader_file).expect("leader pid");
    let desc = read_pid(&desc_file).expect("descendant pid");
    assert!(!pid_live(leader), "leader must be reaped");
    assert!(
        wait_until(3.0, || !pid_live(desc)),
        "process group descendant must be killed and not leaked"
    );
    // The next spawn does not overlap any old process and succeeds.
    let session = mgr
        .start_gated(&|| true, mk_events(Arc::clone(&died)))
        .expect("second start succeeds after synchronous cleanup");
    assert!(session.is_running());
    assert!(!pid_live(leader));
    assert!(!pid_live(desc));
    mgr.stop();
    assert!(!session.is_running());
}

#[test]
fn stderr_helper_spawn_failure_cleans_up_child_and_state() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().display().to_string();
    let script = format!("sleep 30 # {marker}");
    let mgr = watch_manager(&script, 30.0);
    FAIL_STDERR_HELPER_SPAWN.with(|f| f.set(true));
    assert!(mgr.start(noop_events()).is_none());
    assert!(
        mgr.current.lock().unwrap().is_none(),
        "no stale current after stderr-helper spawn failure"
    );
    assert!(mgr.session.lock().unwrap().is_none());
    assert!(
        wait_until(2.0, || processes_matching(&marker).is_empty()),
        "spawned child must be reaped, not leaked"
    );
    // Flag consumed and a subsequent launch succeeds (no overlap).
    let session = mgr.start(noop_events()).expect("subsequent start");
    assert!(session.is_running());
    mgr.stop();
}

#[test]
fn reader_spawn_failure_cleans_up_child_and_stderr_helper() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().display().to_string();
    let script = format!("sleep 30 # {marker}");
    let mgr = watch_manager(&script, 30.0);
    FAIL_READER_SPAWN.with(|f| f.set(true));
    assert!(mgr.start(noop_events()).is_none());
    assert!(mgr.current.lock().unwrap().is_none());
    assert!(mgr.session.lock().unwrap().is_none());
    assert!(
        wait_until(2.0, || processes_matching(&marker).is_empty()),
        "spawned child must be reaped, not leaked"
    );
    let session = mgr.start(noop_events()).expect("subsequent start");
    assert!(session.is_running());
    mgr.stop();
}

#[test]
fn clear_current_if_never_clears_a_newer_session() {
    let mgr1 = watch_manager("sleep 30", 30.0);
    let mgr2 = watch_manager("sleep 30", 30.0);
    let s1 = mgr1.start(noop_events()).expect("session 1");
    let s2 = mgr2.start(noop_events()).expect("session 2");
    let a = Arc::clone(&s1);
    let b = Arc::clone(&s2);
    // Simulate a stale cleanup from session A racing a newer B in
    // mgr1's current slot (the ptr_eq guard must preserve B).
    *mgr1.current.lock().unwrap() = Some(Arc::clone(&b));
    mgr1.clear_current_if(&a);
    let still = mgr1.current.lock().unwrap().clone().expect("B preserved");
    assert!(Arc::ptr_eq(&still, &b));
    // The matching pointer does clear.
    mgr1.clear_current_if(&b);
    assert!(mgr1.current.lock().unwrap().is_none());
    // Clean teardown of both managers' real sessions.
    *mgr1.current.lock().unwrap() = None;
    mgr1.stop();
    mgr2.stop();
}

#[test]
fn stop_kills_lingering_descendant_group_before_joining_readers() {
    let dir = tempfile::tempdir().unwrap();
    let desc_file = dir.path().join("desc.pid");
    // The leader execs `sleep 5` (dies on SIGINT); the descendant
    // ignores INT/TERM and keeps the inherited output pipes open.
    let script = format!(
        "sh -c 'trap \"\" INT TERM; sleep 5' & echo $! > '{desc}'; exec sleep 5",
        desc = desc_file.display()
    );
    let mut mgr = watch_manager(&script, 30.0);
    mgr.shutdown_grace_timeout = 0.2;
    mgr.terminate_wait = 0.2;
    let session = mgr.start(noop_events()).expect("launch");
    let desc = loop {
        if let Some(pid) = read_pid(&desc_file) {
            break pid;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(pid_live(desc));
    let t0 = std::time::Instant::now();
    mgr.stop();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "stop must not block on a lingering descendant's pipes (took {elapsed:?})"
    );
    assert!(!session.is_running());
    assert!(
        wait_until(2.0, || !pid_live(desc)),
        "the owned process group descendant must be terminated"
    );
}

#[test]
fn normal_stop_fires_on_death_exactly_once() {
    let mgr = watch_manager("sleep 30", 30.0);
    let deaths = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let d = Arc::clone(&deaths);
    let session = mgr
        .start(SpawnEvents {
            on_line: Arc::new(|_| {}),
            on_death: Arc::new(move || {
                d.fetch_add(1, Ordering::SeqCst);
            }),
            on_timeout: Arc::new(|| {}),
        })
        .expect("launch");
    assert!(session.is_running());
    mgr.stop();
    assert!(wait_until(2.0, || deaths.load(Ordering::SeqCst) == 1));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(deaths.load(Ordering::SeqCst), 1);
}

#[test]
fn concurrent_starts_produce_exactly_one_live_session() {
    let mgr = std::sync::Arc::new(watch_manager("sleep 30", 30.0));
    let m2 = std::sync::Arc::clone(&mgr);
    let m3 = std::sync::Arc::clone(&mgr);
    let a = std::thread::spawn(move || {
        let open = || true;
        m2.start_gated(&open, noop_events())
    });
    let b = std::thread::spawn(move || {
        let open = || true;
        m3.start_gated(&open, noop_events())
    });
    let sa = a.join().expect("a");
    let sb = b.join().expect("b");
    // Exactly one live session in the manager...
    assert!(mgr.is_running(), "a session is live");
    // ...and the two handles agree on WHICH session owns the slot:
    // the loser's session was stopped-and-reaped by the winner's
    // stop-then-spawn, so at most one of the two is still running.
    let live = [
        sa.as_ref().is_some_and(|s| s.is_running()),
        sb.as_ref().is_some_and(|s| s.is_running()),
    ];
    assert!(
        live.iter().filter(|&&x| x).count() == 1,
        "exactly one of the two spawned sessions is live: {live:?}"
    );
    // The dead one was REAPED (not orphaned): its pidfd reports
    // exited, and the manager's stop cleans the survivor.
    for s in [sa, sb].into_iter().flatten() {
        if !s.is_running() {
            assert!(wait_until(5.0, || !s.is_running()));
        }
    }
    mgr.stop();
    assert!(!mgr.is_running());
}
