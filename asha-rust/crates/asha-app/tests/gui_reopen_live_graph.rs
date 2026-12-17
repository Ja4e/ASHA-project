// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GUI close/reopen with the AUDIO path alive: the REAL application
//! (release binary, `--gtk-ui`) and its `asha-sink-app` child process
//! running inside an isolated PipeWire graph (`LiveGraph`, exactly like
//! sink_process.rs). Closing and reopening the GUI window must not
//! disturb the backend's audio service: the sink child keeps the SAME
//! pid and is never duplicated, and the graph stays up.
//!
//! The graph environment is process-global (it swaps XDG_RUNTIME_DIR
//! and friends for the whole test process), which is why this test
//! lives in its own test binary, separate from
//! gui_reopen_lifecycle.rs. It skips unless the live-graph binaries
//! exist (`ASHA_REQUIRE_LIVE_PW=1` makes their absence a failure) and
//! unless an X display is available; run under
//! `xvfb-run -a cargo test -p asha-app --test gui_reopen_live_graph`.

mod common;
#[path = "../../asha-sink/tests/common/live_graph.rs"]
mod live_graph;

use std::io::{BufRead, BufWriter, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use common::xclose::X11;
use live_graph::LiveGraph;

static PROCESS_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

const TITLE: &str = "ASHA GUI Reopen LiveGraph";
const LEFT_MAC: &str = "11:22:33:44:55:66";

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

/// The mock BlueZ bus (same contract as gui_reopen_lifecycle.rs).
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
        let mut reader = std::io::BufReader::new(stdout);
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
    /// Spawned with the test process's environment: LiveGraph::start
    /// has already swapped in the isolated PipeWire runtime, so the
    /// app (and through it the sink child) runs inside the graph.
    /// ASHA.TARGET_DIR points the app at the built asha-sink-app (the
    /// sink is otherwise only found on PATH).
    fn spawn(config: &Path, lock_dir: &Path, bus_addr: &str) -> Self {
        let target_dir = std::env::var("CARGO_TARGET_DIR")
            .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")))
            + "/release";
        let mut app = Command::new(bin("asha-manager"))
            .args([
                "--config",
                config.to_str().unwrap(),
                "--lock-dir",
                lock_dir.to_str().unwrap(),
                "--use-dbus",
                "--gtk-ui",
                "--gtk-window-title",
                TITLE,
                "--asha-target-dir",
                &target_dir,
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

    fn signal(&self, sig: i32) {
        unsafe { libc::kill(self.app.id() as i32, sig) };
    }

    fn is_running(&mut self) -> bool {
        self.app.try_wait().unwrap().is_none()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if self.is_running() {
            let _ = self.app.kill();
            let _ = self.app.wait();
        }
    }
}

/// The PIDs of `parent`'s live asha-sink-app children.
fn sink_children(parent: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir("/proc") else {
        return out;
    };
    for d in dirs.flatten() {
        let Some(pid) = d.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(comm) = std::fs::read_to_string(d.path().join("comm")) else {
            continue;
        };
        if comm.trim() != "asha-sink-app" {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(d.path().join("stat")) else {
            continue;
        };
        let Some(rest) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.1.split_whitespace();
        let _state = fields.next();
        if let Some(ppid) = fields.next().and_then(|f| f.parse::<u32>().ok()) {
            if ppid == parent {
                out.push(pid);
            }
        }
    }
    out.sort_unstable();
    out
}

fn poll_until(ms: u64, what: &str, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while !ok() {
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Test B/C at the audio level: the backend, its GUI window and its
/// sink child run in the isolated graph; the GUI window closes and
/// reopens (second invocation) while the sink process — the backend's
/// audio service — keeps the SAME pid and is never duplicated.
#[test]
fn gui_close_reopen_never_touches_the_sink_process() {
    let _x_serial = common::XSerial::acquire();
    if !have_display() {
        require_display();
        return;
    }
    let Some(graph) = LiveGraph::start(16_000, 1024) else {
        require_display();
        return;
    };
    let _serial = PROCESS_MUTEX.lock().unwrap_or_else(|e| e.into_inner());

    let root = tempfile::Builder::new()
        .prefix("gui_reopen_pw_")
        .tempdir()
        .unwrap();
    let config = root.path().join("config.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "APP": { "PRIMARY_DEVICES": ["LeftAid"], "SECONDARY_DEVICES": ["RightAid"] },
            "AUDIO": { "ROUTING": { "SINK_WAIT_TIMEOUT": "static:1.0" } },
            "AUDIO": { "ROUTING": { "SINK_WAIT_TIMEOUT": "static:1.0" } }
        })
        .to_string(),
    )
    .unwrap();
    let (mut bus, addr) = MockBus::start();
    let locks = root.path().join("locks");

    // The app — and through it the sink child — runs inside the graph.
    let mut app = Instance::spawn(&config, &locks, &addr);
    app.wait_for_log("Bluetooth transport: RUST manager", 60_000);
    app.wait_for_log("[GUI] GTK4 window opened", 30_000);
    bus.cmd(&format!("add_asha {LEFT_MAC} LeftAid"));
    app.wait_for_log("LeftAid connected (Primary)", 30_000);

    // The audio service: exactly one sink child, and its control
    // socket exists in the graph runtime dir.
    poll_until(30_000, "the sink child process", || {
        sink_children(app.app.id()).len() == 1
    });
    let sink_pid = sink_children(app.app.id())[0];
    let control_sock = graph
        .runtime_dir
        .join("asha_pipewire_sink")
        .join("control.sock");
    poll_until(30_000, "the sink control socket", || control_sock.exists());

    let x = X11::open().expect("connect to the X display");
    let window = || x.find_window_by_title(TITLE).is_some();
    assert!(window(), "the GUI window exists");

    // Close the window: the backend and the audio service must be
    // untouched — same sink pid, still exactly one, socket alive.
    let win = x.find_window_by_title(TITLE).unwrap();
    assert!(x.close_window(win), "WM_DELETE_WINDOW sent");
    poll_until(10_000, "the window to close", || !window());
    std::thread::sleep(Duration::from_secs(3));
    assert!(app.is_running(), "the backend survives the GUI close");
    assert_eq!(
        sink_children(app.app.id()),
        vec![sink_pid],
        "the sink child is the SAME process after the window closed"
    );
    assert!(control_sock.exists(), "the sink control socket is alive");

    // Reopen through a second GUI invocation: still the same sink.
    let mut second = Instance::spawn(&config, &locks, &addr);
    let status = second.wait_exit(30_000).expect("second instance exits");
    assert!(
        status.success(),
        "the signaled second instance exits 0; got {status:?}\n{}",
        second.log
    );
    app.wait_for_log("[GUI] GTK4 window reopened", 30_000);
    poll_until(10_000, "the reopened window to appear", window);
    assert_eq!(
        sink_children(app.app.id()),
        vec![sink_pid],
        "the sink child is STILL the same process after the reopen"
    );
    // Soft evidence: the graph still lists the sink's ASHA streams.
    let dump = graph.pw_dump_all().to_string();
    eprintln!(
        "pw graph during the reopened GUI: {} asha-related objects",
        dump.matches("asha").count()
    );

    // Explicit shutdown remains the only way down.
    app.signal(libc::SIGTERM);
    let status = app.wait_exit(30_000).expect("shuts down on SIGTERM");
    assert!(
        status.success(),
        "clean exit 0, got {status:?}\n{}",
        app.log
    );
    app.wait_for_log("Application shutdown complete", 10_000);
}
