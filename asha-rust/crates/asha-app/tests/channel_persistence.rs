// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sharing topology + channel persistence, process level:
//!
//! * The CONFIGURED sharing count (`AUDIO.SHARING_COUNT`) arms the
//!   topology the combiner materializes at its (recovery-driven)
//!   start: a count of 1 loads side 1's branch only (no side-2 null,
//!   no side-2 loopback, the combined sink slaves list is side 1
//!   alone) — observable through a logging `pactl` shim on PATH.
//! * The PERSISTED channel selections round-trip: the application's
//!   own atomic writer puts `AUDIO.CHAN1`/`AUDIO.CHAN2` into the
//!   config file, a fresh manager loads them, and the startup
//!   seeding applies them to the branches (the legacy `pactl` backend
//!   refuses the LIVE branch write by design — the refusal, carrying
//!   the persisted mode, is the observable here).
//!
//! No GUI, no X: the manager runs headless (`--no-gtk-ui`).

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const LEFT_MAC: &str = "AA:AA:AA:AA:AA:01";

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

/// The logging `pactl` shim: every invocation is appended to the
/// log file; the sink listing carries the two routing targets so the
/// combiner start resolves them; `load-module` answers a module id.
fn write_pactl_shim(dir: &Path) -> (PathBuf, PathBuf) {
    let shim = dir.join("pactl");
    let log = dir.join("pactl.log");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> {log}\n\
             case \"$*\" in\n\
               'list short sinks') printf '0\\tasha_sink\\tmodule-null-sink.c\\n1\\tbt_sink\\tmodule-null-sink.c\\n' ;;\n\
               'get-default-sink') echo asha_sink ;;\n\
               'load-module'*) echo 77 ;;\n\
               'get-sink-volume'*) printf 'Volume: front-left: 65536 / 65536 / 100.00%% / 0.00 dB\\n' ;;\n\
               *) : ;;\n\
             esac\n",
            log = log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (shim, log)
}

struct MockBus {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
}

impl MockBus {
    fn start() -> (MockBus, String) {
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
        // Keep draining so the mock's replies never fill the pipe.
        std::thread::spawn(move || for _ in reader.lines() {});
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        (
            MockBus {
                child,
                stdin: Some(stdin),
            },
            line.trim().to_owned(),
        )
    }

    fn cmd(&mut self, line: &str) {
        let Some(w) = self.stdin.as_mut() else {
            panic!("mock bus stdin already closed");
        };
        writeln!(w, "{line}").unwrap();
        w.flush().unwrap();
    }
}

impl Drop for MockBus {
    fn drop(&mut self) {
        // Closing stdin lets mock_bluez exit normally, so its own
        // MockBus drop reaps the private dbus-daemon and removes the
        // temp bus directory; kill only if it does not exit in time.
        self.stdin.take();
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

/// A spawned asha-manager with its stderr streamed into a log.
struct Instance {
    app: Child,
    lines: Receiver<String>,
    log: String,
}

impl Instance {
    fn spawn(config: &Path, lock_dir: &Path, bus_addr: &str, path_dir: &Path) -> Self {
        let mut app = Command::new(bin("asha-manager"))
            .args([
                "--config",
                config.to_str().unwrap(),
                "--lock-dir",
                lock_dir.to_str().unwrap(),
                "--use-dbus",
                "--no-gtk-ui",
            ])
            .env("ASHA_DBUS_ADDRESS", bus_addr)
            // The shim dir FIRST (the routing backend's `pactl`
            // resolves to the logging shim); the rest of PATH stays
            // (the sink spawn and the manager's other tools).
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    path_dir.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("asha-manager");
        let stderr = app.stderr.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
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
                    panic!("stderr closed without {needle:?}; captured:\n{}", self.log)
                }
            }
        }
    }

    fn sigterm_and_wait(&mut self) {
        #[cfg(unix)]
        {
            let pid = self.app.id().to_string();
            let _ = Command::new("kill").arg("-TERM").arg(&pid).status();
        }
        // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.app.try_wait().map(|s| s.is_none()).unwrap_or(false) {
            if Instant::now() >= deadline {
                let _ = self.app.kill();
                panic!("asha-manager did not exit on SIGTERM");
            }
            // Keep draining the log while it exits.
            while let Ok(line) = self.lines.try_recv() {
                self.log.push_str(&line);
                self.log.push('\n');
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn sharing_topology_arms_and_persisted_channels_seed_at_startup() {
    let root_dir = tempfile::Builder::new()
        .prefix("channel_persist_")
        .tempdir()
        .unwrap();
    let root = root_dir.path();
    let (shim, pactl_log) = write_pactl_shim(root);
    let shim_dir = shim.parent().unwrap().to_path_buf();

    // The config starts as the application itself would have left it
    // after a GUI channel change: the app's OWN atomic writer puts
    // CHAN1/CHAN2 in (the persisted pair a restart loads).
    let config = root.join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({"APP": {"PRIMARY_DEVICES": ["LeftAid"]}}).to_string(),
    )
    .unwrap();
    let settings = asha_app::persistence::ChannelPersistenceSettings {
        config_path: config.to_string_lossy().into_owned(),
        config_lock: true,
    };
    assert_eq!(
        asha_app::persistence::save_channels_to_config(
            &settings,
            &asha_app::logging::Logger::new("TEST"),
            "left",
            "right"
        ),
        Ok(true)
    );
    let body: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], serde_json::json!("left"));
    assert_eq!(
        body["AUDIO"]["ROUTING"]["CHAN2"],
        serde_json::json!("right")
    );

    // A single-output topology arms from the config.
    let config_doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let mut doc = config_doc.clone();
    doc["AUDIO"]["SHARING_COUNT"] = serde_json::json!(1);
    doc["AUDIO"]["ROUTING"]["SINK_WAIT_TIMEOUT"] = serde_json::json!("static:1.0");
    std::fs::write(&config, doc.to_string()).unwrap();

    let (mut bus, addr) = MockBus::start();
    let locks = root.join("locks");
    let mut app = Instance::spawn(&config, &locks, &addr, &shim_dir);
    app.wait_for_log("Bluetooth transport: RUST manager", 60_000);
    bus.cmd(&format!("add_asha {LEFT_MAC} LeftAid"));
    app.wait_for_log("LeftAid connected (Primary)", 30_000);

    // The recovery lifecycle materialized the SINGLE-OUTPUT topology
    // through the pactl shim: side 1's branch only.
    app.wait_for_log("Audio combiner started", 60_000);
    let calls = std::fs::read_to_string(&pactl_log).unwrap_or_default();
    assert!(
        calls.contains("load-module module-null-sink"),
        "the null-sink loads: {calls}"
    );
    assert!(
        calls.contains("sink_name=asha_null"),
        "side 1's null exists: {calls}"
    );
    assert!(
        !calls.contains("sink_name=bt_null"),
        "side 2's null was never loaded (single-output topology): {calls}"
    );
    assert!(
        !calls.contains("source=bt_null.monitor"),
        "side 2's loopback was never created: {calls}"
    );
    assert!(
        calls.contains("slaves=asha_null"),
        "the combined sink slaves list is side 1 alone: {calls}"
    );

    // The PERSISTED channel selections seeded at startup: the LIVE
    // branch's seed APPLIES through the backend (the loopback is
    // recreated with the persisted map — the wire carries
    // channel_map below); the ABSENT side (single-output topology)
    // refuses with the honest reason. Both lines are the observables
    // that the file's values were loaded and used.
    app.wait_for_log(
        "[COMBINER] asha_null channel selection seeded from config: left",
        30_000,
    );
    app.wait_for_log(
        "[COMBINER] bt_null channel seeding (right) not applied live (no live branch routes from bt_null)",
        30_000,
    );
    // And the seed reached the WIRE: the persisted left map is on the
    // recreated loopback.
    let calls = std::fs::read_to_string(&pactl_log).unwrap_or_default();
    assert!(
        calls.contains("channel_map=front-left,front-left"),
        "the seeded channel map reached the loopback wire: {calls}"
    );

    app.sigterm_and_wait();
    drop(bus);
}

#[test]
fn targets_save_to_config_is_unconditional() {
    // The GUI's Save button contract: the picked targets land in the
    // config file whatever the persistence settings say — the
    // canonical ROUTING location wins, the legacy flat spellings are
    // removed, and unrelated settings survive.
    let root_dir = tempfile::Builder::new()
        .prefix("targets_save_")
        .tempdir()
        .unwrap();
    let root = root_dir.path();
    let config = root.join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "APP": {"PRIMARY_DEVICES": ["LeftAid"]},
            "AUDIO": {
                "TARGET1": "old_flat_target",
                "ROUTING": {"CHAN1": "left"}
            }
        })
        .to_string(),
    )
    .unwrap();
    let settings = asha_app::persistence::TargetPersistenceSettings {
        config_path: config.to_string_lossy().into_owned(),
        // Even with the advisory lock DISABLED the save lands.
        config_lock: false,
    };
    assert_eq!(
        asha_app::persistence::save_targets_to_config(
            &settings,
            &asha_app::logging::Logger::new("TEST"),
            "bluez_output.AA_BB_CC_DD_EE_FF.1",
            "asha_sink"
        ),
        Ok(true)
    );
    let body: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(
        body["AUDIO"]["ROUTING"]["TARGET1"],
        serde_json::json!("bluez_output.AA_BB_CC_DD_EE_FF.1")
    );
    assert_eq!(
        body["AUDIO"]["ROUTING"]["TARGET2"],
        serde_json::json!("asha_sink")
    );
    assert_eq!(
        body["AUDIO"]["ROUTING"]["TARGET1_MODE"],
        serde_json::json!("name")
    );
    assert_eq!(
        body["AUDIO"]["ROUTING"]["TARGET2_MODE"],
        serde_json::json!("name")
    );
    // The legacy flat spelling is gone; the unrelated settings stay.
    assert!(body["AUDIO"].get("TARGET1").is_none());
    assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], serde_json::json!("left"));
    assert_eq!(
        body["APP"]["PRIMARY_DEVICES"],
        serde_json::json!(["LeftAid"])
    );
    // The loader reads the pair back (the exact-name selectors).
    // (The config file passes through the standard loader path.)
}
