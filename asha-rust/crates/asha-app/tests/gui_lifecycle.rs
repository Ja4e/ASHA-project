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
    // CARGO_TARGET_DIR overrides the workspace's default `target/`
    // (CI and sandbox builds redirect it); the release binary lives
    // under the OVERRIDE when set, the default path otherwise.
    let target_root = std::env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")));
    let p = format!("{target_root}/release/{name}");
    assert!(Path::new(&p).exists(), "{p} missing; cargo build --release");
    p
}

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some()
}

struct Instance {
    app: Child,
    lines: Receiver<String>,
    log: String,
}

impl Instance {
    fn spawn(config: &Path, lock_dir: &Path, bus_addr: &str, gtk: bool) -> Self {
        let mut app = Command::new(bin("asha-manager"))
            .args([
                "--config",
                config.to_str().unwrap(),
                "--lock-dir",
                lock_dir.to_str().unwrap(),
                "--use-dbus",
                if gtk { "--gtk-ui" } else { "--no-gtk-ui" },
            ])
            .env("ASHA_DBUS_ADDRESS", bus_addr)
            .env("GSK_RENDERER", "cairo")
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "1")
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

fn mock_bus() -> (Child, String) {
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
    // The mock exits when its stdin closes; keep it open for the process.
    std::mem::forget(bus.stdin.take());
    (bus, line.trim().to_owned())
}

#[test]
fn gui_starts_reopens_on_second_instance_and_shuts_down_cleanly() {
    let _x_serial = common::XSerial::acquire();
    if !have_display() {
        eprintln!("SKIPPED: no display (run under xvfb-run)");
        return;
    }
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("gui_life_{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let config = root.join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({"APP": {"PRIMARY_DEVICES": ["LeftAid"], "SECONDARY_DEVICES": ["RightAid"]}, "AUDIO": {"ROUTING": {"SINK_WAIT_TIMEOUT": "static:1.0"}}}).to_string(),
    )
    .unwrap();
    let (mut bus, addr) = mock_bus();
    let locks = root.join("locks");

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

    let _ = bus.kill();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_gui_that_cannot_start_never_stops_the_session() {
    let _x_serial = common::XSerial::acquire();
    // No display: --gtk-ui must degrade to headless, not abort the app.
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("gui_nodisp_{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let config = root.join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({"APP": {"PRIMARY_DEVICES": ["LeftAid"], "SECONDARY_DEVICES": ["RightAid"]}, "AUDIO": {"ROUTING": {"SINK_WAIT_TIMEOUT": "static:1.0"}}}).to_string(),
    )
    .unwrap();
    let (mut bus, addr) = mock_bus();
    let mut app = Command::new(bin("asha-manager"))
        .args([
            "--config",
            config.to_str().unwrap(),
            "--lock-dir",
            root.join("locks").to_str().unwrap(),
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
    let _ = bus.kill();
    let _ = std::fs::remove_dir_all(&root);
}
