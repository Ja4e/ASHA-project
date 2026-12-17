// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Dual-device integration tests against REAL processes: the release
//! binary + the mock BlueZ private bus, with the two hearing aids of
//! one binaural pair seeded through the mock's `seed_read` (the ASHA
//! ReadOnlyProperties blob: the side bit and the shared hi_sync id).
//! These verify the manager-side left/right resolution, the per-device
//! lifecycle records and the concurrent dual routing start — no mocks
//! inside the application boundary.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Process-heavy tests (real binaries, dbus-daemons, flocks) run one
/// at a time within this binary.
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

/// The ASHA ReadOnlyProperties characteristic UUID (the mandatory
/// five-characteristic set's properties blob).
const ASHA_READ_ONLY_PROPERTIES_UUID: &str = "6333651e-c481-4a3e-9169-7c902aad37bb";

/// Build the 17-byte ReadOnlyProperties blob as the mock's hex
/// spelling: version(1) capabilities(1) hi_sync_id(8 LE)
/// feature_map(2 LE) render_delay(2 LE) reserved(2) codecs(1).
/// `right` sets the capability bit the side resolution reads.
fn read_only_properties_hex(right: bool, hi_sync: u64) -> String {
    let capabilities: u8 = if right { 0x03 } else { 0x02 }; // binaural | side
    let mut blob = vec![0x01, capabilities];
    blob.extend_from_slice(&hi_sync.to_le_bytes());
    blob.extend_from_slice(&0u16.to_le_bytes()); // feature_map
    blob.extend_from_slice(&10u16.to_le_bytes()); // render_delay (ms)
    blob.extend_from_slice(&0u16.to_le_bytes()); // reserved
    blob.push(0x02); // codecs: G.722 16 kHz
    blob.iter().map(|b| format!("{b:02x}")).collect()
}

/// The pair's shared hi_sync id (both aids report the same one).
const PAIR_HI_SYNC: u64 = 0x1122_3344_5566_7788;
const LEFT_MAC: &str = "AA:BB:CC:DD:EE:01";
const RIGHT_MAC: &str = "AA:BB:CC:DD:EE:02";

struct Harness {
    app: Child,
    bus: Child,
    bus_stdin: Option<std::process::ChildStdin>,
    lines: Receiver<String>,
    log: String,
    _root: tempfile::TempDir,
}

impl Harness {
    fn start(extra_config: serde_json::Value) -> Self {
        let root = tempfile::Builder::new()
            .prefix("asha_dual_")
            .tempdir()
            .unwrap();

        // Isolate routing from the host's PulseAudio/PipeWire session.
        let pactl_path = root.path().join("pactl");
        std::fs::write(&pactl_path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&pactl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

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
            // Keep the mock's stdout pipe open for its whole life; a
            // drain thread swallows the command replies.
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
        // Deterministic dual-start resolution using the test-owned
        // fake pactl executable, never the host audio server.
        let defaults = serde_json::json!({
            "APP": { "DEVICE_LIFECYCLE_LOG": true },
            "AUDIO": {
                "PACTL_CMD": pactl_path.to_string_lossy(),

                "ROUTING": { "SINK_WAIT_TIMEOUT": "static:1.0" },
            },
        });
        for extra in [defaults, extra_config] {
            let serde_json::Value::Object(base) = &mut config else {
                break;
            };
            if let serde_json::Value::Object(add) = extra {
                for (k, v) in add {
                    match base.get_mut(&k) {
                        Some(serde_json::Value::Object(target)) => {
                            if let serde_json::Value::Object(patch) = v {
                                for (pk, pv) in patch {
                                    target.insert(pk, pv);
                                }
                            }
                        }
                        _ => {
                            base.insert(k, v);
                        }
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
            _root: root,
        };
        h.wait_for_log("WIRING] Application runtime", 20_000);
        h
    }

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

    fn wait_manager_ready(&mut self) {
        self.wait_for_log("Bluetooth transport: RUST manager", 60_000);
    }

    fn mock_cmd(&mut self, cmd: &str) {
        let stdin = self.bus_stdin.as_mut().expect("bus stdin open");
        writeln!(stdin, "{cmd}").unwrap();
        stdin.flush().unwrap();
    }

    /// Add one ASHA device and seed its ReadOnlyProperties with the
    /// side bit + the pair's shared hi_sync id.
    fn add_pair_device(&mut self, mac: &str, alias: &str, right: bool) {
        self.mock_cmd(&format!("add_asha {mac} {alias}"));
        self.mock_cmd(&format!(
            "seed_read {mac} {ASHA_READ_ONLY_PROPERTIES_UUID} {}",
            read_only_properties_hex(right, PAIR_HI_SYNC)
        ));
    }

    fn set_connected(&mut self, mac: &str, connected: bool) {
        self.mock_cmd(&format!(
            "set_prop {mac} Connected {}",
            if connected { "true" } else { "false" }
        ));
    }

    fn sigterm_and_wait_exit0(&mut self) {
        unsafe {
            libc::kill(self.app.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_millis(15_000);
        loop {
            if let Ok(Some(status)) = self.app.try_wait() {
                assert_eq!(
                    status.code(),
                    Some(0),
                    "exit 0 expected; log:\n{}",
                    self.log
                );
                return;
            }
            while let Ok(line) = self.lines.try_recv() {
                self.log.push_str(&line);
                self.log.push('\n');
            }
            assert!(
                Instant::now() < deadline,
                "no clean exit; log:\n{}",
                self.log
            );
            std::thread::sleep(Duration::from_millis(50));
        }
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

// The binaural pair connects; both sides are resolved from the
// ReadOnlyProperties (the SAME hi_sync id, opposite side bits), the
// lifecycle summary tracks both devices independently, and the
// concurrent dual routing start reports PER-SIDE outcomes. The
// isolated fake pactl produces TargetMissing for the required side
// and ModuleFailed for the optional side.
// Losing ONE device never restarts the other.
#[test]
fn dual_pair_resolves_sides_and_survives_one_sided_loss() {
    let _serial = serial();
    let mut h = Harness::start(serde_json::json!({}));

    h.wait_manager_ready();

    h.add_pair_device(LEFT_MAC, "LeftAid", false);
    h.add_pair_device(RIGHT_MAC, "RightAid", true);

    h.wait_for_log("Connecting LeftAid", 20_000);
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log("Connecting RightAid", 20_000);
    h.wait_for_log("RightAid connected (Secondary)", 20_000);

    // The side identities read at DeviceReady: same pair id, opposite
    // ears.
    h.wait_for_log(
        &format!("{LEFT_MAC} is the left side of pair {:x}", PAIR_HI_SYNC),
        20_000,
    );
    h.wait_for_log(
        &format!("{RIGHT_MAC} is the right side of pair {:x}", PAIR_HI_SYNC),
        20_000,
    );

    // The per-device lifecycle summary carries BOTH devices (and the
    // routing-target records from the dual report). The needles match
    // the summary entries anywhere in the line — the summary's
    // deterministic order does not matter here.
    h.wait_for_log(&format!("{LEFT_MAC}="), 20_000);
    h.wait_for_log(&format!("{RIGHT_MAC}="), 20_000);

    // The concurrent dual routing start: per-side outcomes in the log.
    h.wait_for_log("Audio combiner dual start: TargetMissing", 30_000);
    assert!(
        h.log.contains("side1=TargetMissing, side2=ModuleFailed"),
        "per-side outcomes expected; log:\n{}",
        h.log
    );

    // Record the RIGHT connection-attempt count after both devices
    // have connected. Initial connection retries are allowed.
    let right_connecting_before_loss = h.log.matches("Connecting RightAid").count();

    // The LEFT device goes away (reconnect disabled — the default):
    // the RIGHT device must not be restarted or reconnected.
    h.set_connected(LEFT_MAC, false);
    h.wait_for_log("LeftAid disconnected", 20_000);
    h.wait_for_log("ASHA sink stopped", 20_000);
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        h.app.try_wait().unwrap().is_none(),
        "must keep running after one-sided loss; log:\n{}",
        h.log
    );
    // No additional RIGHT connection attempt after the LEFT disconnect.
    let right_connecting_after_loss = h.log.matches("Connecting RightAid").count();
    assert_eq!(
        right_connecting_after_loss, right_connecting_before_loss,
        "the healthy RIGHT device must not be restarted after LEFT loss; log:\n{}",
        h.log
    );

    h.sigterm_and_wait_exit0();
}

// A device removed for good disappears from the lifecycle summary
// (its record is dropped, not left as a zombie entry).
#[test]
fn device_removal_clears_the_lifecycle_record() {
    let _serial = serial();
    let mut h = Harness::start(serde_json::json!({
        "APP": { "SECONDARY_DEVICES": [] },
    }));

    h.wait_manager_ready();

    h.add_pair_device(LEFT_MAC, "LeftAid", false);
    h.wait_for_log("LeftAid connected (Primary)", 20_000);
    h.wait_for_log(&format!("{LEFT_MAC}="), 20_000);

    // Removal: the device entry is dropped; the next summary no longer
    // lists it.
    h.mock_cmd(&format!("remove_device {LEFT_MAC}"));
    let deadline = Instant::now() + Duration::from_millis(20_000);
    loop {
        let summaries: Vec<&str> = h
            .log
            .lines()
            .filter(|l| l.contains("[LIFECYCLE]"))
            .collect();
        if summaries.iter().any(|l| !l.contains(LEFT_MAC)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no post-removal summary; log:\n{}",
            h.log
        );
        match h.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                h.log.push_str(&line);
                h.log.push('\n');
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    h.sigterm_and_wait_exit0();
}
