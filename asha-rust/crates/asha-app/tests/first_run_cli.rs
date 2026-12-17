// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! First-run CLI/config process tests: the RELEASE binary against the
//! standalone mock BlueZ server (private dbus-daemon + mock service; no
//! real Bluetooth hardware). Covers first-run default generation,
//! recoverable no-device startup (no exit 3), CLI-only configuration,
//! `--manual-pairing` observable behavior, concise vs advanced `--help`,
//! and malformed-config preservation.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

static PROCESS_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn bin(name: &str) -> String {
    if let Ok(dir) = std::env::var("ASHA_BIN_DIR") {
        let p = format!("{dir}/{name}");
        assert!(Path::new(&p).exists(), "{p} missing");
        return p;
    }
    let target_root = std::env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")));
    let p = format!("{target_root}/release/{name}");
    assert!(
        Path::new(&p).exists(),
        "{p} missing: build with `cargo build --release -p asha-app -p asha-mock-bluez -p asha-sink-app`"
    );
    p
}

struct MockBus {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    rx: Receiver<String>,
}

impl MockBus {
    fn start() -> (Self, String) {
        let mut child = Command::new(bin("mock_bluez"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("mock_bluez");
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let addr = line.trim().to_owned();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let stdin = child.stdin.take().unwrap();
        (
            Self {
                child,
                stdin: Some(stdin),
                rx,
            },
            addr,
        )
    }

    fn cmd(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("mock stdin");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn calls(&mut self) -> Vec<String> {
        self.cmd("calls");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut out = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(line) => {
                    if line == "end" {
                        return out;
                    }
                    out.push(line);
                }
                Err(_) => panic!("mock calls timeout; got {out:?}"),
            }
        }
    }
}

impl Drop for MockBus {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Instance {
    app: Child,
    lines: Receiver<String>,
    log: String,
}

impl Instance {
    fn spawn(args: &[String], envs: &[(&str, String)]) -> Self {
        let mut cmd = Command::new(bin("asha-manager"));
        cmd.args(args)
            .env("GSK_RENDERER", "cairo")
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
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
                    while let Ok(line) = self.lines.try_recv() {
                        self.log.push_str(&line);
                        self.log.push('\n');
                    }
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
            if let Ok(Some(status)) = self.app.try_wait() {
                while let Ok(line) = self.lines.try_recv() {
                    self.log.push_str(&line);
                    self.log.push('\n');
                }
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn sigterm_and_shutdown(&mut self) {
        unsafe { libc::kill(self.app.id() as i32, libc::SIGTERM) };
        let status = self.wait_exit(20_000).expect("clean SIGTERM shutdown");
        assert!(
            status.success(),
            "exit 0 expected: {status:?}\n{}",
            self.log
        );
        assert!(
            self.log.contains("Application shutdown complete"),
            "{}",
            self.log
        );
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.app.kill();
        let _ = self.app.wait();
    }
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn first_run_generates_default_and_no_device_headless_start_is_recoverable() {
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_cli_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let locks = root.path().join("locks");
    let (bus, addr) = MockBus::start();
    let config_path = home.join(".config/asha_manager/config.json");
    let mut inst = Instance::spawn(
        &[
            "--use-dbus".to_owned(),
            "--no-gtk-ui".to_owned(),
            "--lock-dir".to_owned(),
            locks.to_string_lossy().into_owned(),
        ],
        &[
            ("HOME", home.to_string_lossy().into_owned()),
            ("ASHA_DBUS_ADDRESS", addr.clone()),
            ("ASHA_AUDIO_ENABLED", "false".to_owned()),
        ],
    );
    inst.wait_for_log("[FIRST-RUN] Config checked:", 30_000);
    inst.wait_for_log("default generated: yes", 30_000);
    inst.wait_for_log("Next action:", 30_000);
    inst.wait_for_log("Launch GTK setup: asha-manager --gtk-ui", 30_000);
    inst.wait_for_log("[WIRING] Bluetooth transport: RUST manager", 30_000);
    assert!(
        inst.app.try_wait().unwrap().is_none(),
        "recoverable first run must not exit (no exit 3):\n{}",
        inst.log
    );
    let log_had_exit3 = inst.log.contains("exiting before Bluetooth startup");
    assert!(!log_had_exit3, "{}", inst.log);
    assert!(inst
        .log
        .contains(&config_path.to_string_lossy().to_string()));
    assert!(config_path.is_file());
    assert_eq!(
        std::fs::metadata(&config_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(config_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let cfg = read_json(&config_path);
    assert_eq!(
        cfg["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([])
    );
    assert_eq!(
        cfg["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
        serde_json::json!([])
    );
    inst.sigterm_and_shutdown();
    // A second run sees the existing config (no overwrite; no generated).
    let mut second = Instance::spawn(
        &[
            "--no-gtk-ui".to_owned(),
            "--lock-dir".to_owned(),
            locks.to_string_lossy().into_owned(),
            "--diagnose".to_owned(),
        ],
        &[
            ("HOME", home.to_string_lossy().into_owned()),
            ("ASHA_DBUS_ADDRESS", addr),
        ],
    );
    let status = second.wait_exit(30_000).expect("diagnose exits");
    assert!(status.success());
    drop(bus);
}

#[test]
fn cli_only_configuration_and_manual_pairing_observable_behavior() {
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_manual_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let locks = root.path().join("locks");
    let (mut bus, addr) = MockBus::start();
    let mac = "11:22:33:44:55:66";
    let device_path = "/org/bluez/hci0/dev_11_22_33_44_55_66";
    let mut inst = Instance::spawn(
        &[
            "--use-dbus".to_owned(),
            "--no-gtk-ui".to_owned(),
            "--manual-pairing".to_owned(),
            "--primary-device".to_owned(),
            "LeftAid".to_owned(),
            "--lock-dir".to_owned(),
            locks.to_string_lossy().into_owned(),
        ],
        &[
            ("HOME", home.to_string_lossy().into_owned()),
            ("ASHA_DBUS_ADDRESS", addr),
            ("ASHA_MANUAL_PAIR_INITIAL_DELAY", "0".to_owned()),
            ("ASHA_AUDIO_ENABLED", "false".to_owned()),
        ],
    );
    inst.wait_for_log("[WIRING] Bluetooth transport: RUST manager", 30_000);
    inst.wait_for_log("[WIRING] Manual pairing workflow: ENABLED", 30_000);
    // Add an unpaired name-matched device: the configured connect
    // dispatch must go through the shared manual workflow, Pair once.
    bus.cmd(&format!("add_device {mac} LeftAid 0"));
    // Trigger a properties-changed signal so the monitor absorbs the
    // newly added object (the standalone mock adds objects without an
    // InterfacesAdded signal).
    bus.cmd(&format!("set_prop {mac} RSSI -50"));
    inst.wait_for_log("member=Pair", 30_000);
    let pair_row = format!("{device_path}|Pair");
    let deadline = Instant::now() + Duration::from_secs(5);
    let calls = loop {
        let calls = bus.calls();
        if calls.iter().any(|c| c == &pair_row) {
            break calls;
        }
        assert!(
            Instant::now() < deadline,
            "Pair not dispatched through the manager: {calls:?}\nlog:\n{}",
            inst.log
        );
    };
    assert_eq!(
        inst.log.matches("single attempt").count(),
        1,
        "{}",
        inst.log
    );
    assert_eq!(
        calls.iter().filter(|c| c.as_str() == pair_row).count(),
        1,
        "exactly one Pair per MAC"
    );
    // Generated default config still exists canonical/minimal.
    let cfg = read_json(&home.join(".config/asha_manager/config.json"));
    assert_eq!(
        cfg["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([])
    );
    inst.sigterm_and_shutdown();
}

#[test]
fn cli_only_configuration_without_manual_pairing_starts_normally() {
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_cli_only_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let locks = root.path().join("locks");
    let (mut bus, addr) = MockBus::start();
    let mut inst = Instance::spawn(
        &[
            "--use-dbus".to_owned(),
            "--no-gtk-ui".to_owned(),
            "--primary-device".to_owned(),
            "LeftAid".to_owned(),
            "--secondary-device".to_owned(),
            "RightAid".to_owned(),
            "--lock-dir".to_owned(),
            locks.to_string_lossy().into_owned(),
        ],
        &[
            ("HOME", home.to_string_lossy().into_owned()),
            ("ASHA_DBUS_ADDRESS", addr),
            ("ASHA_AUDIO_ENABLED", "false".to_owned()),
        ],
    );
    inst.wait_for_log("[WIRING] Bluetooth transport: RUST manager", 30_000);
    bus.cmd("add_asha AA:BB:CC:DD:EE:01 LeftAid");
    bus.cmd("add_asha AA:BB:CC:DD:EE:02 RightAid");
    inst.wait_for_log("LeftAid connected (Primary)", 30_000);
    inst.wait_for_log("RightAid connected (Secondary)", 30_000);
    assert!(home.join(".config/asha_manager/config.json").is_file());
    inst.sigterm_and_shutdown();
}

#[test]
fn help_is_concise_and_advanced_help_lists_compatibility_options() {
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let help = Command::new(bin("asha-manager"))
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.lines().count() < 40, "concise help: {text}");
    assert!(text.contains("--help-advanced"));
    assert!(text.contains("--gtk-ui"));
    assert!(!text.contains("--audio-backend"), "{text}");
    let adv = Command::new(bin("asha-manager"))
        .arg("--help-advanced")
        .output()
        .unwrap();
    assert_eq!(adv.status.code(), Some(0));
    let adv_text = String::from_utf8_lossy(&adv.stdout);
    assert!(adv_text.contains("--app-session-devices-primary-devices"));
    assert!(adv_text.contains("--audio-backend"));
    assert!(adv_text.contains("--manual-pairing"));
    assert!(adv_text.lines().count() > 500);
}

#[test]
fn malformed_existing_config_is_preserved_and_never_replaced_by_defaults() {
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_malformed_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let config = home.join(".config/asha_manager/config.json");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "not json at all\n").unwrap();
    let out = Command::new(bin("asha-manager"))
        .args(["--use-dbus", "--no-gtk-ui"])
        .env("HOME", &home)
        .env("ASHA_DBUS_ADDRESS", "unix:path=/nonexistent")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4), "config error exit code");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Config error"), "{stderr}");
    assert!(
        !stderr.contains("default generated: yes"),
        "malformed config must not be replaced: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "not json at all\n"
    );
}

#[test]
fn explicit_missing_config_remains_a_config_error() {
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let out = Command::new(bin("asha-manager"))
        .args([
            "--config",
            "/nonexistent/first_run_explicit_missing.json",
            "--primary-device",
            "L",
            "--secondary-device",
            "R",
        ])
        .env("ASHA_DBUS_ADDRESS", "unix:path=/nonexistent")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Config error"));
}
