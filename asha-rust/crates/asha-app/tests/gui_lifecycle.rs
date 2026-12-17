// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GUI in the REAL application process: the release binary with
//! `--gtk-ui` against the mock BlueZ bus, under a virtual X display
//! (`xvfb-run -a cargo test -p asha-app --test gui_lifecycle`); without a
//! display the tests report themselves skipped.

mod common;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

static PROCESS_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some()
}

/// Task 10-B: skip-vs-run must be VISIBLE, never a silent pass.
/// - Without a display the test SKIPS (headless dev flows keep
///   working) and prints a machine-greppable marker.
/// - With ASHA_REQUIRE_DISPLAY=1 (the GUI-capable CI steps) a missing
///   display FAILS the test loudly: the CI job that promises a
///   display can never report skipped-GUI coverage as green.
fn require_display() {
    if have_display() {
        return;
    }
    if std::env::var_os("ASHA_REQUIRE_DISPLAY").is_some_and(|v| v == "1") {
        panic!(
            "GUI test requires a display (ASHA_REQUIRE_DISPLAY=1): \
             this CI step promises a GUI-capable environment (xvfb-run); \
             the display is missing, so the suite must fail RED here \
             instead of skipping silently."
        );
    }
    eprintln!("SKIPPED_GUI: no display (run under xvfb-run)");
}

struct Instance {
    app: Child,
    lines: Receiver<String>,
    log: String,
}

impl Instance {
    fn spawn(config: &Path, lock_dir: &Path, bus_addr: &str, gtk: bool) -> Self {
        Self::spawn_raw(
            &[
                "--config".to_owned(),
                config.to_string_lossy().into_owned(),
                "--lock-dir".to_owned(),
                lock_dir.to_string_lossy().into_owned(),
                "--use-dbus".to_owned(),
                if gtk { "--gtk-ui" } else { "--no-gtk-ui" }.to_owned(),
            ],
            &[("ASHA_DBUS_ADDRESS", bus_addr.to_owned())],
        )
    }

    fn spawn_raw(args: &[String], envs: &[(&str, String)]) -> Self {
        let mut cmd = Command::new(bin("asha-manager"));
        cmd.args(args)
            .env("GSK_RENDERER", "cairo")
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let mut app = cmd.spawn().expect("asha-manager");
        let stderr = app.stderr.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            app,
            lines: rx,
            log: String::new(),
        }
    }

    fn wait_for_log(&mut self, needle: &str, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while !self.log.contains(needle) {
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
                    if self.log.contains(needle) {
                        return;
                    }
                    panic!("stderr closed before {needle:?}; captured:\n{}", self.log);
                }
            }
        }
    }

    fn wait_exit(&mut self, ms: u64) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(status) = self.app.try_wait().unwrap() {
                // drain the rest of the log
                while let Ok(line) = self.lines.try_recv() {
                    self.log.push_str(&line);
                    self.log.push('\n');
                }
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.app.kill();
        let _ = self.app.wait();
    }
}

/// The mock bus process; `Drop` closes its stdin so it exits cleanly and
/// reaps its private dbus-daemon.
struct MockBus(Child);

impl Drop for MockBus {
    fn drop(&mut self) {
        // Closing stdin lets mock_bluez exit normally, so its own MockBus
        // drop reaps the private dbus-daemon and removes the temp bus
        // directory; kill only if it does not exit in time.
        drop(self.0.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn mock_bus() -> (MockBus, String) {
    let mut bus = Command::new(bin("mock_bluez"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock_bluez");
    let stdout = bus.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    std::thread::spawn(move || for _ in reader.lines() {});
    (MockBus(bus), line.trim().to_owned())
}

#[test]
fn gui_starts_reopens_on_second_instance_and_shuts_down_cleanly() {
    let _x_serial = common::XSerial::acquire();
    if !have_display() {
        require_display();
        return;
    }
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("gui_life_")
        .tempdir()
        .unwrap();
    let config = root.path().join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({"APP": {"PRIMARY_DEVICES": ["LeftAid"], "SECONDARY_DEVICES": ["RightAid"]}, "AUDIO": {"ROUTING": {"SINK_WAIT_TIMEOUT": "static:1.0"}}}).to_string(),
    )
    .unwrap();
    let (bus, addr) = mock_bus();
    let locks = root.path().join("locks");

    // First instance: the window opens natively inside the app process.
    let mut first = Instance::spawn(&config, &locks, &addr, true);
    first.wait_for_log("[GUI] GTK4 window opened", 30_000);

    // A second --gtk-ui instance does not run; it asks the first to
    // bring its window back (SIGUSR1 -> GuiReopenRequested) and exits 0
    // once the signal is out (the original Python semantics: a
    // delivered reopen signal is a success exit, not a lock failure).
    let mut second = Instance::spawn(&config, &locks, &addr, true);
    let status = second.wait_exit(30_000).expect("second instance exits");
    assert!(
        status.success(),
        "the signaled second instance exits 0; got {status:?}\n{}",
        second.log
    );
    assert!(
        second
            .log
            .contains("Existing instance signaled to reopen GUI. Exiting."),
        "{}",
        second.log
    );
    // The holder actually reopened its window, and keeps running.
    first.wait_for_log("[GUI] GTK4 window reopened", 30_000);
    assert!(
        first.app.try_wait().unwrap().is_none(),
        "the first instance keeps running"
    );

    // SIGTERM: a full shutdown including the GUI thread, exit code 0.
    unsafe { libc::kill(first.app.id() as i32, libc::SIGTERM) };
    let status = first.wait_exit(30_000).expect("first instance shuts down");
    assert!(
        status.success(),
        "clean exit, got {status:?}\n{}",
        first.log
    );
    assert!(
        first.log.contains("Application shutdown complete"),
        "{}",
        first.log
    );
    drop(bus);
}

#[test]
fn a_gui_that_cannot_start_never_stops_the_session() {
    let _x_serial = common::XSerial::acquire();
    // No display: --gtk-ui must degrade to headless, not abort the app.
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("gui_nodisp_")
        .tempdir()
        .unwrap();
    let config = root.path().join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({"APP": {"PRIMARY_DEVICES": ["LeftAid"], "SECONDARY_DEVICES": ["RightAid"]}, "AUDIO": {"ROUTING": {"SINK_WAIT_TIMEOUT": "static:1.0"}}}).to_string(),
    )
    .unwrap();
    let (bus, addr) = mock_bus();
    let mut app = Command::new(bin("asha-manager"))
        .args([
            "--config",
            config.to_str().unwrap(),
            "--lock-dir",
            root.path().join("locks").to_str().unwrap(),
            "--use-dbus",
            "--gtk-ui",
        ])
        .env("ASHA_DBUS_ADDRESS", &addr)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("asha-manager");
    let stderr = app.stderr.take().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut inst = Instance {
        app,
        lines: rx,
        log: String::new(),
    };
    // The session is up (the sink/backend wiring line) whatever the GUI does.
    inst.wait_for_log("[WIRING] Application runtime", 30_000);
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        inst.app.try_wait().unwrap().is_none(),
        "the session survives a GUI that cannot start:\n{}",
        inst.log
    );
    unsafe { libc::kill(inst.app.id() as i32, libc::SIGTERM) };
    let status = inst.wait_exit(30_000).expect("shuts down");
    assert!(status.success(), "{status:?}\n{}", inst.log);
    drop(bus);
}

/// First-run GUI with NO configuration file: the default is generated,
/// the setup view opens (useful empty state, no exit 3), a second
/// `--gtk-ui` invocation reopens the setup window, and SIGTERM performs
/// the orderly full shutdown (discovery/BlueZ/sink/lock teardown).
#[test]
fn first_run_gtk_empty_config_opens_setup_reopens_and_shuts_down_cleanly() {
    let _x_serial = common::XSerial::acquire();
    if !have_display() {
        require_display();
        return;
    }
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_gui_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let locks = root.path().join("locks");
    let config = home.join(".config/asha_manager/config.json");
    let (bus, addr) = mock_bus();
    let args = [
        "--use-dbus".to_owned(),
        "--gtk-ui".to_owned(),
        "--lock-dir".to_owned(),
        locks.to_string_lossy().into_owned(),
    ];
    let envs = [
        ("HOME", home.to_string_lossy().into_owned()),
        ("ASHA_DBUS_ADDRESS", addr.clone()),
        ("ASHA_AUDIO_ENABLED", "false".to_owned()),
    ];
    let mut first = Instance::spawn_raw(&args, &envs);
    first.wait_for_log("[FIRST-RUN] Config checked:", 30_000);
    first.wait_for_log("Launch GTK setup: asha-manager --gtk-ui", 30_000);
    first.wait_for_log("[GUI] first-run setup view opened", 30_000);
    first.wait_for_log("[GUI] GTK4 window opened", 30_000);
    assert!(
        first.app.try_wait().unwrap().is_none(),
        "first-run GUI keeps running: {}",
        first.log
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

    // Second invocation reopens the setup window and exits 0 without a
    // duplicate backend.
    let mut second = Instance::spawn_raw(&args, &envs);
    let status = second.wait_exit(30_000).expect("second instance exits");
    assert!(
        status.success(),
        "second instance exits 0: {status:?}\n{}",
        second.log
    );
    assert!(second
        .log
        .contains("Existing instance signaled to reopen GUI. Exiting."));
    first.wait_for_log("[GUI] GTK4 window reopened", 30_000);
    assert!(first.app.try_wait().unwrap().is_none());

    // Orderly full shutdown on SIGTERM.
    unsafe { libc::kill(first.app.id() as i32, libc::SIGTERM) };
    let status = first.wait_exit(30_000).expect("first instance shuts down");
    assert!(status.success(), "clean exit: {status:?}\n{}", first.log);
    assert!(
        first.log.contains("[MANAGER] shutdown complete"),
        "{}",
        first.log
    );
    assert!(first.log.contains("Lock released"), "{}", first.log);
    assert!(
        first.log.contains("Application shutdown complete"),
        "{}",
        first.log
    );
    drop(bus);
}
