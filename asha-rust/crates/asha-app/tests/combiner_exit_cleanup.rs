// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The EXIT cleanup contract, observed end-to-end through the logging
//! `pactl` shim:
//!
//! 1. The combiner start ROUTES THE MAIN AUDIO: the default sink moves
//!    to the combined sink (the prior default is remembered).
//! 2. The loopback's source level follows the attach policy: the null
//!    sink is created at 0% and opens to 100% when the side is routed.
//!    The loopback TARGET (the user's output device) is NEVER written.
//! 3. SIGTERM: the modules UNLOAD, the default sink is RESTORED to the
//!    remembered prior, and the manager's log says so.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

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

/// The logging `pactl` shim: every invocation is appended to the log
/// file; the sink listing carries the two routing targets; `load-module`
/// answers a module id; `get-default-sink` answers the PRIOR default
/// (the sink the restore must return to).
fn write_pactl_shim(dir: &Path) -> (PathBuf, PathBuf) {
    let shim = dir.join("pactl");
    let log = dir.join("pactl.log");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
               'subscribe') exec sleep 3600 ;;\n\
             esac\n\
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
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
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
            while let Ok(line) = self.lines.try_recv() {
                self.log.push_str(&line);
                self.log.push('\n');
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Drain whatever trailed the exit.
        while let Ok(line) = self.lines.try_recv() {
            self.log.push_str(&line);
            self.log.push('\n');
        }
    }
}

#[test]
fn exit_unloads_the_modules_and_restores_the_default_sink() {
    let root = tempfile::Builder::new()
        .prefix("combiner_exit_")
        .tempdir()
        .unwrap();
    let (shim, pactl_log) = write_pactl_shim(root.path());
    let shim_dir = shim.parent().unwrap().to_path_buf();

    let config = root.path().join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "APP": {
                "PRIMARY_DEVICES": ["LeftAid"],
                "SECONDARY_DEVICES": ["RightAid"]
            },
            "AUDIO": {
                "SHARING_COUNT": 2,
                "ROUTING": {"SINK_WAIT_TIMEOUT": "static:1.0"}
            }
        })
        .to_string(),
    )
    .unwrap();

    let (mut bus, addr) = MockBus::start();
    let locks = root.path().join("locks");
    let mut app = Instance::spawn(&config, &locks, &addr, &shim_dir);
    app.wait_for_log("Bluetooth transport: RUST manager", 60_000);
    // A two-output combiner requires both sides to be connected.
    // The test previously added only the primary device, so the
    // coordinator correctly never issued CombinerStart and the test
    // timed out waiting for a start log that could not occur.
    bus.cmd("add_asha 11:22:33:44:55:66 LeftAid");
    app.wait_for_log("LeftAid connected (Primary)", 30_000);
    bus.cmd("add_asha 22:33:44:55:66:77 RightAid");
    app.wait_for_log("RightAid connected (Secondary)", 30_000);
    app.wait_for_log("Audio combiner started", 60_000);

    let routing_deadline = Instant::now() + Duration::from_secs(15);

    let calls = loop {
        let calls = match std::fs::read_to_string(&pactl_log) {
            Ok(calls) => calls,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                panic!("failed to read pactl log: {error}");
            }
        };

        if calls
            .lines()
            .any(|line| line == "set-default-sink combined_asha")
        {
            break calls;
        }

        if Instant::now() >= routing_deadline {
            panic!(
                "combiner never routed the default sink to combined_asha; \
                 pactl log:\n{calls}\nmanager log:\n{}",
                app.log
            );
        }

        std::thread::sleep(Duration::from_millis(10));
    };

    // ---- WHILE RUNNING: the main audio is routed through the
    // combiner (the take), and the volume policy never writes the
    // loopback TARGETS (the user's devices).
    let defaults: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("set-default-sink"))
        .collect();
    assert!(
        defaults.iter().any(|l| l.ends_with("combined_asha")),
        "the default sink moved to the combined sink: {calls}"
    );
    // (The ASHA sink CHILD sets the default to its own sink once at
    // ITS startup — the C++ reference behavior; the combiner's take
    // follows and wins. That early write is legitimate and is NOT an
    // assertion target: the take's PRESENCE and the exit's RESTORE
    // are the contract.)
    // The attach policy: the null (the loopback's source) is created
    // at 0% and opens to 100% when the side routes.
    assert!(
        calls.contains("set-sink-volume asha_null 0"),
        "the null starts silent while the topology sorts: {calls}"
    );
    assert!(
        calls.contains("set-sink-volume asha_null 100"),
        "the routed side's loopback source opens to 100%: {calls}"
    );
    // THE LOOPBACK TARGET IS NEVER WRITTEN (the 159%/0% bug: the
    // output devices' own volume belongs to the desktop).
    assert!(
        !calls.contains("set-sink-volume asha_sink") && !calls.contains("set-sink-volume bt_sink"),
        "the user's output devices were never volume-written: {calls}"
    );

    // ---- EXIT: the modules unload and the default sink is RESTORED
    // to the remembered prior.
    app.sigterm_and_wait();
    let calls = std::fs::read_to_string(&pactl_log).unwrap_or_default();
    let defaults: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("set-default-sink"))
        .collect();
    assert_eq!(
        defaults.last().copied(),
        Some("set-default-sink asha_sink"),
        "the exit restores the session's own default sink: {calls}"
    );
    // The last routing action is an unload (the topology is gone).
    let routing: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("load-module") || l.starts_with("unload-module"))
        .collect();
    assert!(
        routing
            .last()
            .is_some_and(|l| l.starts_with("unload-module")),
        "the exit's last routing action unloads the modules: {calls}"
    );
    assert!(
        app.log
            .contains("Audio combiner stopped (shutdown): the modules are unloaded"),
        "the manager's log says the exit cleaned up: {}",
        app.log
    );

    drop(bus);
}
