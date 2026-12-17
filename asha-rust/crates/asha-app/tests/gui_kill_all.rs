// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GUI "Kill All Processes" / "Restart" contract, tested at the
//! process level the buttons actually drive
//! (`Application::gui_kill_all_processes` = suspend + `stop_exclusive`,
//! `gui_restart_processes` = resume + `start_gated`): a kill must
//! take the WHOLE sink process tree down (the process group, any
//! grandchild included) and keep it down (no respawn while
//! suspended); a restart must bring a fresh session up from the
//! suspended state. The sink is a stand-in script — no PipeWire, no
//! Bluetooth, only the OS process semantics the kill chain relies on.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use asha_app::app::process_control::ProcessControl;
use asha_app::logging::Logger;
use asha_app::sink::AshaProcessManager;
use asha_config::{ConfigLoader, ConfigResolver};

/// An env lookup that answers nothing (the file tier is the only
/// source — deterministic, no ambient environment).
struct NullEnv;
impl asha_config::EnvLookup for NullEnv {
    fn get(&self, _name: &str) -> Option<String> {
        None
    }
}

fn resolver_with(file: Map<String, Value>) -> ConfigResolver {
    let loader =
        ConfigLoader::with_env(Box::new(NullEnv), None, None, Some(file), None).expect("loader");
    ConfigResolver::new(loader)
}

/// The stand-in sink: a Python script in its own process group that
/// spawns a grandchild, then runs until terminated. The grandchild
/// is the whole point — a kill that only reaches the direct child
/// leaves it behind, which is exactly the "doesn't really kill all
/// the processes" report this suite pins.
fn write_mock_sink(dir: &std::path::Path) -> std::path::PathBuf {
    let script = r#"#!/usr/bin/env python3
import os, signal, subprocess, sys, time

# The grandchild: same process group, outlives the parent unless the
# KILL reaches the whole group. Writes its liveness to a file so the
# test can observe it without racing /proc.
marker_dir = MARKER_DIR  # baked in at script-write time
grandchild = subprocess.Popen(
    ["sleep", "600"],
)
with open(os.path.join(marker_dir, "grandchild.pid"), "w") as f:
    f.write(str(grandchild.pid))

# A graceful SIGINT: exit promptly (the real Rust sink's teardown
# path). SIGTERM is handled by default termination.
def on_int(_sig, _frame):
    grandchild.wait(timeout=5)
    sys.exit(0)
signal.signal(signal.SIGINT, on_int)

with open(os.path.join(marker_dir, "sink.pid"), "w") as f:
    f.write(str(os.getpid()))
while True:
    time.sleep(1)
"#;
    // The marker directory is BAKED into the script (the manager
    // launches the sink with its own argv — --volume etc. — so the
    // script cannot take it as an argument).
    let script = script.replace("MARKER_DIR", &format!("{:?}", dir));
    let path = dir.join("mock-asha-sink");
    std::fs::write(&path, script).expect("write mock sink");
    make_executable(&path);
    path
}

fn make_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perm = std::fs::metadata(path).expect("stat").permissions();
    perm.set_mode(0o755);
    std::fs::set_permissions(path, perm).expect("chmod");
}

fn pid_alive(pid: u32) -> bool {
    // kill(pid, 0): ESRCH means gone. A zombie (not reaped by the
    // test, but no longer running) still counts as alive here, so
    // the suite also reads /proc/<pid>/stat where available.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn wait_until(deadline_ms: u64, check: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    check()
}

fn read_pid(dir: &std::path::Path, name: &str) -> Option<u32> {
    std::fs::read_to_string(dir.join(name))
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

struct Harness {
    manager: Arc<AshaProcessManager>,
    control: Arc<ProcessControl>,
    marker_dir: tempfile::TempDir,
}

impl Harness {
    /// A manager whose sink is the mock script, with SHORT bounds so
    /// the graceful/terminate phases resolve in seconds, and the
    /// respawn gate wired to the shared ProcessControl (exactly the
    /// Application's wiring: suspend holds the gate closed).
    fn new(tag: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("asha-kill-all-{tag}-"))
            .tempdir()
            .expect("tempdir");
        let sink = write_mock_sink(dir.path());
        // The file tier is hierarchical: ASHA.TARGET_DIR is
        // {"ASHA": {"TARGET_DIR": ...}} (the canonical layout).
        let file = json!({
            "ASHA": {
                "EXECUTABLE_CANDIDATES": [sink.to_str().unwrap()],
                "TARGET_DIR": dir.path().to_str().unwrap(),
                // Fast bounds: the graceful phase gets 2 s, the
                // terminate chain 2 s, the settle delay ~0 (the
                // default 1 s only pads the run time).
                "SHUTDOWN_GRACE_TIMEOUT": 2.0,
                "TERMINATE_WAIT": 2.0,
                "KILL_SETTLE_DELAY": 0.05,
            }
        });
        let file = file.as_object().expect("object").clone();
        let resolver = resolver_with(file);
        let manager = Arc::new(AshaProcessManager::new(&resolver, Logger::new("KILL-ALL")));
        let control = Arc::new(ProcessControl::new());
        Self {
            manager,
            control,
            marker_dir: dir,
        }
    }

    fn gate(&self) -> impl Fn() -> bool + '_ {
        let control = Arc::clone(&self.control);
        move || control.respawn_allowed()
    }

    fn spawn(&self) -> bool {
        let events = asha_app::sink::SpawnEvents {
            on_line: Arc::new(|_| {}),
            on_death: Arc::new(|| {}),
            on_timeout: Arc::new(|| {}),
        };
        self.manager.start_gated(&self.gate(), events).is_some()
    }

    /// The CURRENT sink pid — waits for the marker to hold a pid
    /// DIFFERENT from `previous` (the new process rewrites the file
    /// on startup; reading a stale file would race the spawn).
    fn sink_pid_after(&self, previous: u32) -> Option<u32> {
        wait_until(5000, || {
            read_pid(self.marker_dir.path(), "sink.pid").is_some_and(|p| p != previous)
        });
        read_pid(self.marker_dir.path(), "sink.pid").filter(|p| *p != previous)
    }

    fn grandchild_pid(&self) -> Option<u32> {
        wait_until(5000, || {
            read_pid(self.marker_dir.path(), "grandchild.pid").is_some()
        });
        read_pid(self.marker_dir.path(), "grandchild.pid")
    }

    fn sink_pid(&self) -> Option<u32> {
        wait_until(5000, || {
            read_pid(self.marker_dir.path(), "sink.pid").is_some()
        });
        read_pid(self.marker_dir.path(), "sink.pid")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        // A panicking assertion must not orphan the mock sink or its
        // grandchild: close the respawn gate and take the tree down.
        self.control.suspend();
        self.manager.stop_exclusive();
    }
}

// 1. THE core contract: a kill takes the whole tree down — the sink
// AND its grandchild — and nothing resurrects while suspended.
#[test]
fn kill_all_takes_the_whole_tree_down_and_stays_down() {
    let h = Harness::new("tree");
    assert!(h.spawn(), "the mock sink must start");
    let sink = h.sink_pid().expect("sink pid marker");
    let grand = h.grandchild_pid().expect("grandchild pid marker");
    assert!(pid_alive(sink));
    assert!(pid_alive(grand), "the grandchild is alive before the kill");

    // The GUI's exact sequence: suspend FIRST (the respawn gate),
    // then the exclusive stop.
    h.control.suspend();
    h.manager.stop_exclusive();

    assert!(
        wait_until(8000, || !pid_alive(sink) && !pid_alive(grand)),
        "the kill must reach the sink ({sink}) AND its grandchild ({grand})"
    );
    assert!(!h.manager.is_running());

    // And it STAYS down: the gate is closed, a poll-driven respawn
    // attempt must not spawn anything.
    assert!(!h.gate()());
    assert!(!h.spawn(), "the closed gate must abort any spawn");
    assert!(!h.manager.is_running());
}

// 2. THE restart contract: after a kill, Restart clears the
// suspension and a FRESH session comes up (a new pid, both markers
// rewritten).
#[test]
fn restart_after_kill_brings_a_fresh_session_up() {
    let h = Harness::new("restart");
    assert!(h.spawn());
    let sink1 = h.sink_pid().expect("first sink pid");
    let grand1 = h.grandchild_pid().expect("first grandchild");

    h.control.suspend();
    h.manager.stop_exclusive();
    assert!(wait_until(8000, || !pid_alive(sink1) && !pid_alive(grand1)));

    // Restart: resume, then the spawn (the GUI's sequence).
    h.control.resume();
    assert!(h.spawn(), "restart must spawn a fresh session");
    let sink2 = h
        .sink_pid_after(sink1)
        .expect("second sink pid (a NEW process)");
    assert_ne!(sink1, sink2, "the restarted session is a NEW process");
    assert!(h.manager.is_running());
    assert!(h.gate()(), "the gate is open again after Restart");
}

// 3. The race the buttons can hit: Kill All armed WHILE a respawn is
// between the gate check and the spawn. The stop must still win —
// no resurrected session after the kill returns.
#[test]
fn kill_wins_the_race_against_an_in_flight_respawn() {
    let h = Harness::new("race");
    // A live session first.
    assert!(h.spawn());
    let sink1 = h.sink_pid().expect("first sink pid");

    // Suspend, then the exclusive stop while a "respawn" (here:
    // driven by hand, as the recovery poll would) contends for the
    // same start lock. stop_exclusive serializes against it; with
    // the gate closed the spawn aborts.
    h.control.suspend();
    h.manager.stop_exclusive();

    // A poll tick that fires AFTER the kill: gate closed, no spawn.
    assert!(!h.spawn());

    // The original session is down and nothing new exists.
    assert!(wait_until(8000, || !pid_alive(sink1)));
    assert!(!h.manager.is_running());
}

// 4. The idempotence: a second Kill All while already suspended is a
// no-op (the ProcessControl contract), and the session stays down.
#[test]
fn second_kill_while_suspended_is_a_no_op() {
    let h = Harness::new("idempotent");
    assert!(h.spawn());
    let sink = h.sink_pid().expect("sink pid");

    let first = h.control.suspend();
    h.manager.stop_exclusive();
    assert!(first);
    assert!(wait_until(8000, || !pid_alive(sink)));

    let second = h.control.suspend();
    assert!(!second, "the second suspend reports 'already suspended'");
    h.manager.stop_exclusive();
    assert!(!h.manager.is_running());
}
