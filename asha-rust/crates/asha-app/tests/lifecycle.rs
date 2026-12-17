// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Application lifecycle tests against REAL processes:
//! The release binary + the mock BlueZ private bus. These verify the
//! Integrated runtime — startup, device policy, connection flow,
//! Audio trigger, the disconnect policy, signal-free self-shutdown
//! And signal-driven shutdown — with no mocks inside the application
//! Boundary.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
/// Process-heavy tests (real binaries, dbus-daemons, flocks) run one
/// At a time within this binary: the parallel default of the test
/// Harness contends on this sandbox and produces flakes.
static PROCESS_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    match PROCESS_MUTEX.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn bin(name: &str) -> String {
    // The packaging verification points ASHA_BIN_DIR at an INSTALL prefix
    // and puts it on PATH: the full device flow then runs against the
    // INSTALLED binaries instead of the cargo target directory.
    // Default: <workspace>/target/release.
    if let Ok(dir) = std::env::var("ASHA_BIN_DIR") {
        let p = format!("{dir}/{name}");
        // The binary-to-PACKAGE mapping is the fix's core: the
        // manager binary is called `asha-manager` but is built by the
        // `asha-app` package — a bare `cargo build --release` hint
        // sends the user hunting for a package that does not exist.
        let pkg = match name {
            "asha-manager" => "asha-app",
            "asha-sink-app" => "asha-sink-app",
            "mock_bluez" => "asha-mock-bluez",
            other => other,
        };
        assert!(
            Path::new(&p).exists(),
            "{p} missing (ASHA_BIN_DIR={dir} was set, but the required \
             test binary '{name}' is not in it). \
             Fix (package-specific): build the package that produces it — \
             `cargo build --release -p {pkg}` (from the asha-rust workspace \
             root) — then either install into {dir} or unset ASHA_BIN_DIR \
             so the test falls back to the workspace target/release."
        );
        return p;
    }
    let target_root = std::env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")));
    let p = format!("{target_root}/release/{name}");
    assert!(
        Path::new(&p).exists(),
        "{p} missing: this is a PROCESS-LEVEL test that drives the real \
         release binaries, not the libtest binary. \
         Fix: `cargo build --release -p asha-app -p asha-mock-bluez -p asha-sink-app` \
         (or set ASHA_BIN_DIR to an installed prefix). \
         (CARGO_TARGET_DIR={target_root} was the search root.)"
    );
    p
}

/// Deterministic sink-wait fixture . The registry default
/// For AUDIO.ROUTING.SINK_WAIT_TIMEOUT is the per-run SAMPLED
/// `random:15.0,25.0`: in this audio-less environment the combiner's
/// Start attempt holds the combiner mutex for the whole sampled wait
/// Before its TargetMissing outcome, and the disconnect handling
/// (`combiner_stop`) is serialized behind that mutex — so the queued
/// "disconnected" decision raced the 20 s assertion deadlines purely on
/// The sample. The fixture pins the timeout through the config FILE —
/// The documented production override path — so the interleaving is
/// Deterministic; the registry default, the sampler, the resolver and
/// Every production code path stay untouched.
fn with_sink_wait(mut extra: serde_json::Value, seconds: &str) -> serde_json::Value {
    // A timing setting takes a numeric WRAPPER string ("static:1.0",
    // "random:15.0,25.0",...); plain JSON numbers and bare numeric
    // Strings are validation errors for this key.
    extra["AUDIO"]["ROUTING"]["SINK_WAIT_TIMEOUT"] = serde_json::json!(format!("static:{seconds}"));
    extra
}

struct Harness {
    app: Child,
    bus: Child,
    bus_stdin: Option<std::process::ChildStdin>,
    /// App stderr lines, pumped by a reader thread — a blocking
    /// Read_line here would deadlock every deadline below.
    lines: Receiver<String>,
    log: String,
    root: tempfile::TempDir,
}

impl Harness {
    fn start(extra_config: serde_json::Value) -> Self {
        let root = tempfile::Builder::new()
            .prefix("p111_life_")
            .tempdir()
            .unwrap();

        let mut bus = Command::new(bin("mock_bluez"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("mock_bluez");
        let bus_addr = {
            let stdout = bus.stdout.take().unwrap();
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            // Keep the mock's stdout pipe OPEN for its whole life
            // (a closed read end would SIGPIPE the mock on its first
            // Command reply, deleting the bus socket); a drain thread
            // Swallows the replies.
            std::thread::spawn(move || for _ in reader.lines() {});
            line.trim().to_string()
        };
        let bus_stdin = bus.stdin.take().unwrap();

        let config_path = root.path().join("config.json");
        let mut config = serde_json::json!({
            "APP": {
                "PRIMARY_DEVICES": ["LeftAid"],
                "SECONDARY_DEVICES": ["RightAid"],
            },
        });
        if let serde_json::Value::Object(extra) = extra_config {
            for (k, v) in extra {
                // Deep-merge: extra APP keys must not replace the
                // Whole APP section.
                let obj = config.as_object_mut().unwrap();
                match obj.get_mut(&k) {
                    Some(serde_json::Value::Object(base)) => {
                        if let serde_json::Value::Object(add) = v {
                            for (ak, av) in add {
                                base.insert(ak, av);
                            }
                        }
                    }
                    _ => {
                        obj.insert(k, v);
                    }
                }
            }
        }
        std::fs::write(&config_path, config.to_string()).unwrap();

        let mut app = Command::new(bin("asha-manager"))
            .args([
                "--config",
                config_path.to_str().unwrap(),
                "--lock-dir",
                root.path().join("locks").to_str().unwrap(),
                "--use-dbus",
                "--no-gtk-ui",
            ])
            .env("ASHA_DBUS_ADDRESS", &bus_addr)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("asha-manager");

        let stderr = app.stderr.take().unwrap();
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        });
        let mut h = Self {
            app,
            bus,
            bus_stdin: Some(bus_stdin),
            lines: rx,
            log: String::new(),
            root,
        };
        h.wait_for_log("WIRING] Application runtime", 20_000);
        h
    }

    /// Consume stderr until `needle` appears (deadline in ms).
    fn wait_for_log(&mut self, needle: &str, deadline_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        loop {
            if self.log.contains(needle) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(remaining) {
                Ok(line) => {
                    self.log.push_str(&line);
                    self.log.push('\n');
                }
                Err(RecvTimeoutError::Timeout) => {
                    panic!("log never contained {needle:?}; captured:\n{}", self.log)
                }
                Err(RecvTimeoutError::Disconnected) => {
                    while let Ok(line) = self.lines.try_recv() {
                        self.log.push_str(&line);
                        self.log.push('\n');
                    }
                    if self.log.contains(needle) {
                        return;
                    }
                    panic!("app stderr closed; log so far:\n{}", self.log);
                }
            }
        }
    }

    /// The manager is started and subscribed — mock device commands
    /// Sent earlier would emit D-Bus signals nobody receives.
    fn wait_manager_ready(&mut self) {
        self.wait_for_log("Bluetooth transport: RUST manager", 60_000);
    }

    fn mock_cmd(&mut self, cmd: &str) -> String {
        let out = String::new();
        let stdin = self.bus_stdin.as_mut().expect("bus stdin open");
        writeln!(stdin, "{cmd}").unwrap();
        stdin.flush().unwrap();
        // The mock answers every command; replies come on ITS stdout,
        // Which we dropped after reading the address. Commands are
        // Fire-and-forget here; the observable effect arrives through
        // The app's events.
        out
    }

    fn add_asha(&mut self, mac: &str, alias: &str) {
        self.mock_cmd(&format!("add_asha {mac} {alias}"));
    }

    fn set_connected(&mut self, mac: &str, connected: bool) {
        self.mock_cmd(&format!(
            "set_prop {mac} Connected {}",
            if connected { "true" } else { "false" }
        ));
    }

    fn wait_exit(&mut self, expected: i32, deadline_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        loop {
            if let Ok(Some(status)) = self.app.try_wait() {
                assert_eq!(
                    status.code(),
                    Some(expected),
                    "exit {expected} expected; log:\n{}",
                    self.log
                );
                return;
            }
            // Drain buffered stderr lines for diagnostics
            while let Ok(line) = self.lines.try_recv() {
                self.log.push_str(&line);
                self.log.push('\n');
            }
            assert!(
                Instant::now() < deadline,
                "app did not exit within {deadline_ms} ms; log:\n{}",
                self.log
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn sigterm_and_wait_exit0(&mut self) {
        unsafe {
            libc::kill(self.app.id() as i32, libc::SIGTERM);
        }
        self.wait_exit(0, 15_000);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.app.kill();
        let _ = self.app.wait();
        // Closing stdin lets mock_bluez exit normally, so its own
        // MockBus drop reaps the private dbus-daemon and removes the
        // temp bus directory; kill only if it does not exit in time.
        drop(self.bus_stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if matches!(self.bus.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.bus.kill();
        let _ = self.bus.wait();
    }
}

// Normal startup: configuration, logging, wiring, the lock, the
// Manager on a live bus, the main loop.
#[test]
fn lifecycle_normal_startup_and_idle_run() {
    let _serial = serial();
    let mut h = Harness::start(serde_json::json!({}));
    h.wait_for_log("[WIRING] Bluetooth transport: RUST manager", 20_000);
    h.sigterm_and_wait_exit0();
}

// Follow-up: SIGINT takes the same clean exit path — the
// Signalfd watcher converts it into the shutdown event (the wiring
// Log below proves the watcher, not the legacy handler fallback,
// Owns it); pre-followup it was a libc::signal atomic read at the
// 0.5 s main-loop tick.
#[test]
fn lifecycle_sigint_shutdown_runs_the_same_clean_path() {
    let _serial = serial();
    let mut h = Harness::start(serde_json::json!({}));
    h.wait_for_log("[WIRING] Bluetooth transport: RUST manager", 20_000);
    h.wait_for_log("Signal watcher: signalfd", 20_000);
    // SAFETY: kill(2) SIGINT to the app process; the watcher owns it.
    unsafe {
        libc::kill(h.app.id() as i32, libc::SIGINT);
    }
    h.wait_exit(0, 20_000);
}

// The device flow: add primary+secondary -> connect both (policy) ->
// The combiner trigger fires (pactl missing: the TargetMissing
// Outcome, no crash) -> disconnect the primary with reconnect off ->
// The app KEEPS RUNNING; the secondary stays connected; SIGTERM ends it
// Cleanly.
#[test]
fn lifecycle_device_flow_survives_primary_loss_without_reconnect() {
    let _serial = serial();
    let mut h = Harness::start(with_sink_wait(serde_json::json!({}), "1.0"));

    h.wait_manager_ready();

    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.add_asha("AA:BB:CC:DD:EE:02", "RightAid");

    h.wait_for_log("Connecting LeftAid", 20_000);
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("Connecting RightAid", 20_000);
    h.wait_for_log("RightAid connected (Secondary)", 20_000);
    // The combiner start was attempted when both sides connected
    // (pactl is absent here: the missing-target outcome is logged,
    // The run continues).
    h.wait_for_log("Audio combiner", 30_000);

    // The primary goes away with reconnect DISABLED (the default):
    // Like the Python manager, the session CONTINUES (no self-exit) —
    // Verified by the process still running 2 s later.
    h.set_connected("AA:BB:CC:DD:EE:01", false);
    h.wait_for_log("LeftAid disconnected", 20_000);
    h.wait_for_log("ASHA sink stopped", 20_000);
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        h.app.try_wait().unwrap().is_none(),
        "must keep running after primary loss with reconnect disabled; log:\n{}",
        h.log
    );
    h.sigterm_and_wait_exit0();
}

// Reconnect enabled: losing the primary requests a RESTART, not
// Shutdown — the process stays alive (verified by it still running
// 2 s later), then SIGTERM ends it cleanly.
#[test]
fn lifecycle_primary_loss_with_reconnect_requests_restart_not_exit() {
    let _serial = serial();
    let mut h = Harness::start(with_sink_wait(
        serde_json::json!({
            "APP": {"RECONNECT": true},
        }),
        "1.0",
    ));

    h.wait_manager_ready();

    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.add_asha("AA:BB:CC:DD:EE:02", "RightAid");
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("RightAid connected (Secondary)", 20_000);

    h.set_connected("AA:BB:CC:DD:EE:01", false);
    h.wait_for_log("LeftAid disconnected", 20_000);
    h.wait_for_log("Restart requested: primary device lost", 20_000);
    // The restart is serialized in the main loop; the app KEEPS
    // RUNNING (no self-exit).
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        h.app.try_wait().unwrap().is_none(),
        "still running with reconnect enabled; log:\n{}",
        h.log
    );
    h.sigterm_and_wait_exit0();
}

// The directive: a sink process that dies while NO primary is
// Connected must never take the manager down. The field failure: one
// Refused pairing cascaded sink-exit -> "No connected primary -
// Exiting" -> the whole service down until a human restarted it. The
// Wrapper kills the sink ~2 s after every spawn; the manager must log
// The stay-up notice, survive, and then respawn the sink via the
// Recovery poll once a primary finally connects (that respawn dies to
// The wrapper too — the manager must survive it again).
#[test]
fn lifecycle_sink_death_with_no_connected_primary_keeps_manager_running() {
    let _serial = serial();
    // The sink must be resolvable: point ASHA.TARGET_DIR at this
    // Tree's release dir (the same place bin finds the manager —
    // Same tree, so the stale-binary guard is satisfied too).
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")))
        + "/release";
    let mut h = Harness::start(with_sink_wait(
        serde_json::json!({
            "ASHA": {
                "WRAPPER_CMD": ["timeout", "2"],
                "TARGET_DIR": target_dir,
            },
        }),
        "1.0",
    ));

    h.wait_manager_ready();

    // The sink spawned at startup dies to the wrapper with no device
    // On the bus: the manager notices and STAYS UP (the old code
    // Exited here — "No connected primary - exiting").
    h.wait_for_log(
        "staying up (the recovery poll restarts the sink when a primary connects)",
        30_000,
    );
    assert!(
        !h.log.contains("- exiting"),
        "the manager must not log an exit decision; log:\n{}",
        h.log
    );
    std::thread::sleep(Duration::from_millis(3000));
    assert!(
        h.app.try_wait().unwrap().is_none(),
        "must keep running after the sink died with no connected primary; log:\n{}",
        h.log
    );

    // A primary finally connects: sink_needed flips and the
    // Recovery poll respawns the sink.
    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.wait_for_log("Connecting LeftAid", 20_000);
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("restarting (recovery poll)", 30_000);
    // The respawned sink dies to the wrapper again ~2 s later, with
    // The primary still connected: that is the sink_needed branch
    // (warn + poll restart), never an exit.
    std::thread::sleep(Duration::from_millis(4000));
    assert!(
        h.app.try_wait().unwrap().is_none(),
        "still running after the respawned sink died again; log:\n{}",
        h.log
    );
    h.sigterm_and_wait_exit0();
}

// The volume lifecycle: the configured startup volume seeds
// The sink spawn's --volume (both ears in the sink) AND the
// Post-connect GATT write (one source of truth: the old code's
// Connect-write and the sink's stream volume could disagree), the
// Persistence dedup never churns an unchanged config, and a respawn
// Carries the session's last applied volume. (The
// Applied-volume-changes-and-persists path is unit-tested in
// App::volume_sync + persistence with a real temp config file.)
#[test]
fn lifecycle_startup_volume_seeds_spawn_and_persists_applied_volume() {
    let _serial = serial();
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")))
        + "/release";
    // The wrapper appends every spawn's argv so the test can read
    // What --volume each session got, then execs the real sink.
    let argv_dir = tempfile::Builder::new()
        .prefix("p52_argv_")
        .tempdir()
        .unwrap();
    let argv_path = argv_dir.path().join("argv.txt");
    let wrapper = format!(
        "printf '%s\n' \"$@\" >> {}; exec \"$0\" \"$@\"",
        argv_path.display()
    );
    let mut h = Harness::start(with_sink_wait(
        serde_json::json!({
            "ASHA": {
                "TARGET_DIR": target_dir,
                "SINK_VOLUME": -50,
                "WRAPPER_CMD": ["sh", "-c", wrapper],
            },
            "APP": {"LOUDNESS": true, "DEBUG": true},
            "GATT": {"VOLUME_VALUE": "0xd8"},
        }),
        "1.0",
    ));
    h.wait_manager_ready();

    // Spawn 1: the configured startup volume, both ears.
    let read_argv = || -> Vec<String> {
        std::fs::read_to_string(&argv_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };
    let assert_argv_volume = |want: &str, log: &str| {
        let deadline = Instant::now() + Duration::from_millis(20_000);
        loop {
            let argv = read_argv();
            if let Some(pos) = argv.iter().position(|a| a == "--volume") {
                if argv.get(pos + 1).map(String::as_str) == Some(want) {
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "spawn argv never carried --volume {want}; argv so far: {argv:?}; log:\n{log}"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    assert_argv_volume("-50", &h.log);

    // The primary connects: the post-connect write ('s one
    // Source of truth) re-asserts the SEEDED volume (-50 — the
    // Configured ASHA.SINK_VOLUME), not the static GATT.VOLUME_VALUE
    // (0xd8): the old code's connect-write and the sink's stream
    // Volume DISAGREED; now one value flows everywhere.
    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("Volume applied: -50", 10_000);
    // The seed CAME from the config file: the persistence dedup must
    // NOT churn the file (no "Config saved", the flat spelling stays).
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !h.log.contains("Config saved: volume"),
        "an unchanged volume must not rewrite the config; log:\n{}",
        h.log
    );
    let cfg_raw = std::fs::read_to_string(h.root.path().join("config.json")).unwrap();
    assert!(
        !cfg_raw.contains("\"VOLUME\""),
        "no canonical volume cell written for an unchanged value: {cfg_raw}"
    );

    // The primary goes away (the manager tears the sink down) and
    // Comes back: the recovery poll's respawn carries the session's
    // Last applied volume (-50, the seed) — the override holds it.
    h.set_connected("AA:BB:CC:DD:EE:01", false);
    h.wait_for_log("ASHA sink stopped", 20_000);
    h.set_connected("AA:BB:CC:DD:EE:01", true);
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    assert_argv_volume("-50", &h.log);
    h.sigterm_and_wait_exit0();
}

// Regression coverage for the /27 environment-sensitivity race:
// A primary disconnect arriving while the audio-combiner start attempt
// Is still inside its bounded sink-wait. In an audio-less environment
// (no pactl, no sink) the start attempt holds the combiner mutex for
// The whole sampled AUDIO.ROUTING.SINK_WAIT_TIMEOUT before giving up
// (TargetMissing), and the disconnect handling — combiner_stop — is
// Serialized behind that mutex, so the queued "disconnected" decision
// Is logged only AFTER the in-flight start completes. With the registry
// Default (`random:15.0,25.0`) that delay raced the 20 s assertion
// Deadlines purely on the per-run sample. The fixture pins the wait at
// 10 s and the disconnect is injected ~2 s in — squarely inside the
// Wait window — making the interleaving deterministic; the test then
// Pins the actual production contract: both the start outcome and the
// Queued disconnect ARE processed (bounded wait, in that order), and
// The application survives the interleaving.
#[test]
fn lifecycle_disconnect_during_in_flight_sink_wait_is_processed_once_it_completes() {
    let _serial = serial();
    let mut h = Harness::start(with_sink_wait(serde_json::json!({}), "10.0"));

    h.wait_manager_ready();

    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.add_asha("AA:BB:CC:DD:EE:02", "RightAid");

    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("RightAid connected (Secondary)", 20_000);
    // Squarely inside the 10 s fixture window: the start attempt
    // (submitted when the second side connected) is holding the
    // Combiner mutex inside wait_target.
    std::thread::sleep(Duration::from_millis(2000));
    let injected = Instant::now();
    h.set_connected("AA:BB:CC:DD:EE:01", false);

    // The in-flight start completes with the deterministic outcome...
    // (60 s headroom, not 20: with a `pactl` on PATH and no reachable
    // server, the app's subscriber churn reports "server restarted"
    // repeatedly and each rebuild the app runs is serialized on the
    // same combiner mutex as this start — the disconnect handling can
    // legitimately queue behind more than one full wait span. The
    // mechanism pins below (ordering + the >=5 s hold) are unaffected
    // by the headroom.)
    h.wait_for_log("Audio combiner start outcome: TargetMissing", 60_000);
    //...and only then is the queued disconnect processed (the stop is
    // Serialized behind the mutex the start held).
    h.wait_for_log("LeftAid disconnected", 60_000);
    // Mechanism pin, not incidental: the start outcome is logged (the
    // Audio-start thread still holds the mutex) strictly before the
    // Disconnect decisions (logged after combiner_stop returns).
    assert!(
        h.log
            .find("Audio combiner start outcome: TargetMissing")
            .zip(h.log.find("LeftAid disconnected"))
            .is_some_and(|(outcome_at, disconnected_at)| outcome_at < disconnected_at),
        "the disconnect must be processed after the in-flight start completes; log:\n{}",
        h.log
    );
    // The disconnect was genuinely queued behind the bounded wait —
    // Processed after the remaining ~8 s of the fixture window, not
    // Instantly. (5 s is a conservative lower bound on the ~8 s
    // Remainder; the 2 s head start gives the start thread five orders
    // Of magnitude of scheduling margin.)
    assert!(
        injected.elapsed() >= Duration::from_secs(5),
        "the disconnect must be held behind the in-flight sink-wait (took {:?}); log:\n{}",
        injected.elapsed(),
        h.log
    );
    // The application SURVIVES the interleaving (no self-exit).
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        h.app.try_wait().unwrap().is_none(),
        "must keep running after a disconnect during an in-flight sink-wait; log:\n{}",
        h.log
    );
    h.sigterm_and_wait_exit0();
}

// Invalid configuration: the config-error exit code (4) with the
// Diagnostic on stderr, before any Bluetooth work.
#[test]
fn lifecycle_invalid_config_exits_with_config_error() {
    let _serial = serial();
    let root = tempfile::Builder::new()
        .prefix("p111_badcfg_")
        .tempdir()
        .unwrap();
    let bad = root.path().join("bad.json");
    std::fs::write(&bad, "not json at all").unwrap();

    let out = Command::new(bin("asha-manager"))
        .args([
            "--config",
            bad.to_str().unwrap(),
            "--primary-device",
            "L",
            "--secondary-device",
            "R",
        ])
        .env("ASHA_DBUS_ADDRESS", "unix:path=/nonexistent")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4), "APP.EXIT_CODE_CONFIG_ERROR");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Config error"),
        "diagnostic present"
    );
}

// First run with no config and no configured devices is recoverable:
// the default config is generated, diagnostics name the checked path /
// generated default / next action / GTK setup hint, and the old exit-3
// pre-Bluetooth refusal never happens. Use an isolated HOME so the
// user's real configuration cannot affect this contract test.
#[test]
fn lifecycle_no_devices_is_recoverable_first_run_not_exit_3() {
    let _serial = serial();
    let root = tempfile::Builder::new()
        .prefix("p111_no_devices_")
        .tempdir()
        .unwrap();
    let config = root.path().join(".config/asha_manager/config.json");

    let out = Command::new(bin("asha-manager"))
        .env("HOME", root.path())
        .env("ASHA_DBUS_ADDRESS", "unix:path=/nonexistent")
        .output()
        .unwrap();

    assert_ne!(
        out.status.code(),
        Some(3),
        "no exit-3 for recoverable first run; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[FIRST-RUN] Config checked:"), "{stderr}");
    assert!(stderr.contains("default generated: yes"), "{stderr}");
    assert!(
        stderr.contains("Launch GTK setup: asha-manager --gtk-ui"),
        "{stderr}"
    );
    assert!(
        config.is_file(),
        "default config generated at canonical path"
    );
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(
        cfg["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([])
    );
}

// Missing configuration file (explicit --config, file absent): the
// Python contract treats a missing EXPLICIT config as a config error.
#[test]
fn lifecycle_missing_explicit_config_is_a_config_error() {
    let _serial = serial();
    let out = Command::new(bin("asha-manager"))
        .args([
            "--config",
            "/nonexistent/p111_missing.json",
            "--primary-device",
            "L",
            "--secondary-device",
            "R",
        ])
        .output()
        .unwrap();
    assert!(
        out.status
            .code()
            .is_some_and(|c| (1..=255).contains(&c) && c != 0),
        "nonzero exit; got {:?}",
        out.status.code()
    );
}

// Repeated startup and shutdown cycles: three sequential full runs
// On one lock directory — each acquires, runs, exits 0; the lock is
// Released cleanly between runs.
#[test]
fn lifecycle_repeated_startup_shutdown_cycles() {
    let _serial = serial();
    let root = tempfile::Builder::new()
        .prefix("p111_cycles_")
        .tempdir()
        .unwrap();
    let config = root.path().join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({"APP": {
            "PRIMARY_DEVICES": ["Left"], "SECONDARY_DEVICES": ["Right"],
        }})
        .to_string(),
    )
    .unwrap();

    for round in 1..=3 {
        let out = Command::new(bin("asha-manager"))
            .args([
                "--config",
                config.to_str().unwrap(),
                "--lock-dir",
                root.path().join("locks").to_str().unwrap(),
                "--use-dbus",
                "--no-gtk-ui",
            ])
            .env("ASHA_DBUS_ADDRESS", "unix:path=/nonexistent-bus")
            .output()
            .unwrap();
        // The bus does not exist: startup fails AFTER the lock (exit
        // 1), and the lock releases through the shutdown path —
        // Proven by the NEXT round reaching the lock again instead of
        // Exiting 2.
        assert_eq!(
            out.status.code(),
            Some(1),
            "round {round}: startup failure (no bus), not a lock failure"
        );
    }
}

/// The ON_CONNECT_FAILURE production path, end to end.
/// Connector.py:418-423: a connect attempt that ends terminally
/// (BlueZ no longer exports the device object) routes the failure
/// Decision point to REMOVAL.ON_CONNECT_FAILURE, which removes the
/// Device and suppresses its reconnection until restart.
#[test]
fn production_on_connect_failure_after_terminal_missing_object() {
    let _serial = serial();
    // The sink-wait pin (every other process-level test's fixture):
    // this test drives a full connect/disconnect/reconnect cycle, and
    // the audio-combiner start attempt it triggers holds the combiner
    // mutex for the whole SAMPLED `random:15.0,25.0` wait in an
    // audio-less environment. Unpinned, the final SIGTERM raced the
    // 15 s exit deadline purely on the per-run sample (observed
    // failing 5/5 with a `pactl` on PATH, 12-13 s against the 15 s
    // deadline even without one).
    let mut h = Harness::start(with_sink_wait(
        serde_json::json!({
            "DELAY": {
                "CONNECTION_ENABLED": true,
                "CONNECTION_SECONDS": 8.0,
                "ONLY_AFTER_BOTH": false,
                "APPLY_TO": "all",
                "RESET_AFTER_DISCONNECT": false
            },
            "REMOVAL": {"ON_CONNECT_FAILURE": true},
            "APP": {"DEBUG": true}
        }),
        "1.0",
    ));
    h.wait_manager_ready();

    // The primary connects (pairing the device and arming the pacing
    // Gate — its connect-complete tail).
    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("Starting 8s connection delay", 10_000);

    // The primary is lost (reconnect disabled by default: the session
    // Continues), then advertised READY again — the re-dispatch hits
    // The still-active pacing gate and is DEFERRED (the scanner's
    // Later re-match).
    h.set_connected("AA:BB:CC:DD:EE:01", false);
    h.wait_for_log("LeftAid disconnected", 20_000);
    // The device reconnects at the BlueZ level: connected + resolved
    // Re-arms the once-per-connection readiness and a FRESH DeviceReady
    // Is reported.
    h.set_connected("AA:BB:CC:DD:EE:01", true);
    // Arm the vanished-object race: the device existed at pair-gate
    // Time (the gate's Paired read succeeds) but is GONE when the
    // Deferred retry's Connect executes — BlueZ answers UnknownObject
    // (the connector's OUTCOME_NOT_AVAILABLE). The flag waits for the
    // Connect, so no timing window is needed.
    h.mock_cmd("vanish_on_connect AA:BB:CC:DD:EE:01");

    // The gate expires; the deferred retry's connect fails terminally
    // (UnknownObject); the classification routes to
    // REMOVAL.ON_CONNECT_FAILURE: the device is removed from BlueZ
    // (idempotently — the object is already gone) and will not be
    // Reconnected until the application restarts.
    h.wait_for_log(
        "[REMOVAL] ON_CONNECT_FAILURE: device AA:BB:CC:DD:EE:01",
        30_000,
    );
    h.wait_for_log(
        "it will not be reconnected until the application restarts",
        10_000,
    );

    h.sigterm_and_wait_exit0();
}

// ---------------------------------------------------------------------
// MONITOR.ENABLED : the master switch over the
// Connection-health subsystem, at the REAL process level.
// ---------------------------------------------------------------------

fn log_has(h: &Harness, needle: &str) -> bool {
    h.log.contains(needle)
}

// The DEFAULT startup performs no connection-health monitoring: the
// Gate logs the disabled line, no [HEALTH] activity ever appears (no
// Worker, no timers, no probes, no health-originated events) — and the
// Normal BlueZ disconnection path still works end-to-end while the
// Subsystem is disabled, with a clean SIGTERM shutdown that never
// Attempts to join a monitor worker that was never started.
#[test]
fn lifecycle_monitor_disabled_by_default_and_bluez_path_intact() {
    let _serial = serial();
    let mut h = Harness::start(with_sink_wait(serde_json::json!({}), "1.0"));

    // The gate took the disabled branch at startup.
    h.wait_for_log("connection-health monitor disabled", 20_000);

    // The normal device flow: the BlueZ signal path is the ONLY
    // Disconnect source (no health probes running).
    h.wait_manager_ready();
    h.add_asha("AA:BB:CC:DD:EE:01", "LeftAid");
    h.wait_for_log("Connecting LeftAid", 20_000);
    h.wait_for_log("LeftAid connected (Primary)", 20_000);

    // A BlueZ-reported disconnect is handled exactly as before.
    h.set_connected("AA:BB:CC:DD:EE:01", false);
    h.wait_for_log("LeftAid disconnected", 20_000);
    h.wait_for_log("ASHA sink stopped", 20_000);

    // No health-monitor activity: the window covers several of the
    // Monitor's would-be idle passes (IDLE_SLEEP default 1.0 s).
    std::thread::sleep(Duration::from_millis(3000));
    assert!(
        !log_has(&h, "[HEALTH]"),
        "no health-monitor logs while MONITOR.ENABLED is false; log:\n{}",
        h.log
    );
    assert!(
        !log_has(&h, "connection monitor started"),
        "the monitor worker was never started while disabled; log:\n{}",
        h.log
    );

    // Clean shutdown: the never-started monitor is never joined (the
    // Connection_health slot holds None; exit code 0).
    h.sigterm_and_wait_exit0();
}

// An explicit MONITOR.ENABLED=true starts the existing monitor (with
// Its Python-compatible semantics) and shuts down cleanly through the
// Bounded worker join.
#[test]
fn lifecycle_monitor_enabled_starts_and_shuts_down_cleanly() {
    let _serial = serial();
    let mut h = Harness::start(with_sink_wait(
        serde_json::json!({"MONITOR": {"ENABLED": true}}),
        "1.0",
    ));

    h.wait_manager_ready();
    h.wait_for_log("[HEALTH] connection monitor started", 20_000);

    h.sigterm_and_wait_exit0();
}
