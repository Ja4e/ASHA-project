// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `controller.rs`.

use super::*;

fn backend(timeout_s: f64) -> SystemBackend {
    SystemBackend {
        command_timeout_s: timeout_s,
        gdbus: Vec::new(),
        busctl: Vec::new(),
        rfkill_device: std::path::PathBuf::from("/dev/null"),
        sysfs_dir: std::path::PathBuf::from("/tmp"),
        gnome_service: String::new(),
        gnome_path: String::new(),
        gnome_iface: String::new(),
        gnome_airplane_property: String::new(),
        gnome_properties_iface: String::new(),
        tool: None,
        gnome_bus: GnomeBusState::NotTried,
        session_bus_address: None,
    }
}

fn sh(script: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script.into()]
}

///: the controller's `soft_block_all` delegates to the
/// ONE shared CHANGE_ALL implementation (crate::rfkill) —
/// `Written` maps to the contract's `true`.
#[test]
fn soft_block_all_delegates_to_the_shared_native_write() {
    let mut b = backend(5.0);
    assert!(ControlBackend::soft_block_all(&mut b, false));
    assert!(ControlBackend::soft_block_all(&mut b, true));
    // A transport-stage miss maps to false, exactly as before.
    b.rfkill_device = std::path::PathBuf::from("/nonexistent/rfkill");
    assert!(!ControlBackend::soft_block_all(&mut b, false));
}

#[test]
fn a_successful_helper_exit_captures_stdout() {
    let b = backend(5.0);
    assert_eq!(b.run(&sh("echo -n hello")), Some("hello".to_string()));
}

#[test]
fn an_unsuccessful_helper_exit_reports_no_output() {
    let b = backend(5.0);
    assert_eq!(b.run(&sh("exit 3")), None);
}

#[test]
fn a_live_helper_past_the_deadline_is_killed_and_reaped() {
    let b = backend(0.5);
    let t0 = std::time::Instant::now();
    assert_eq!(b.run(&sh("sleep 5")), None);
    // Returned at the deadline (not after the child's own 5 s):
    // The timeout path killed + reaped the child.
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
}

fn make_fifo(dir: &std::path::Path) -> std::path::PathBuf {
    let fifo = dir.join("gate");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    fifo
}

fn read_pid(path: &std::path::Path) -> u32 {
    std::fs::read_to_string(path)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid number")
}

fn kill_descendant(pid: u32) {
    // SAFETY: the test reads the pid of its own descendant and kills
    // only that process.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline
        && std::path::Path::new(&format!("/proc/{pid}")).exists()
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "descendant {pid} was not cleaned up"
    );
}

fn sleep_binary() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("sleep"))
        .find(|candidate| candidate.is_file())
        .expect("sleep in PATH")
}

/// A long-running direct child whose kernel `comm` is unique to this
/// test, so the timeout test can prove it is gone without racing a
/// shell that writes its pid after the deadline.
fn unique_probe(dir: &std::path::Path) -> (String, std::path::PathBuf) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        "ashac{:x}x{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    assert!(
        name.len() <= 15,
        "probe name must fit the 15-byte comm: {name}"
    );
    let link = dir.join(&name);
    std::os::unix::fs::symlink(sleep_binary(), &link).expect("probe symlink");
    (name, link)
}

fn assert_probe_gone(name: &str) {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").expect("/proc") {
        let entry = entry.expect("/proc entry");
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
            continue;
        };
        if comm.trim_end() == name {
            found.push(pid);
        }
    }
    for pid in &found {
        // SAFETY: this is the uniquely named probe child that survived
        // the timeout; kill it before failing so the suite leaves no
        // helper behind.
        unsafe {
            libc::kill(*pid as libc::pid_t, libc::SIGKILL);
            libc::waitpid(*pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG);
        }
    }
    assert!(
        found.is_empty(),
        "timed-out helper {name:?} was not killed and reaped (live pids: {found:?})"
    );
}

#[test]
fn a_large_helper_stdout_beyond_pipe_buffer_is_captured_fully() {
    let b = backend(10.0);
    let script = "printf START; i=0; while [ \"$i\" -lt 200 ]; do \
        printf '%01024d' 0; i=$((i+1)); done; printf END";
    let out = b.run(&sh(script)).expect("successful helper output");
    assert_eq!(out.len(), 5 + 200 * 1024 + 3);
    assert!(out.starts_with("START"));
    assert!(out.ends_with("END"));
}

#[test]
fn a_missing_helper_is_none() {
    let b = backend(5.0);
    assert_eq!(b.run(&["/nonexistent/asha-helper-xyz".to_string()]), None);
}

#[test]
fn a_timed_out_helper_is_killed_and_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let (name, probe) = unique_probe(dir.path());
    let b = backend(0.15);
    let started = std::time::Instant::now();
    assert_eq!(
        b.run(&[probe.to_string_lossy().into_owned(), "30".into()]),
        None
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert_probe_gone(&name);
}

#[test]
fn a_descendant_holding_stdout_is_bounded_and_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let pid_path = dir.path().join("desc.pid");
    let script = format!(
        "( read x < '{}' ) & echo $! > '{}'; printf early",
        fifo.display(),
        pid_path.display()
    );
    let b = backend(5.0);
    let started = std::time::Instant::now();
    assert_eq!(
        b.run(&sh(&script)),
        None,
        "incomplete stdout must not be accepted as helper output"
    );
    assert!(started.elapsed() < std::time::Duration::from_millis(450));
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn a_descendant_holding_stdout_with_no_output_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let pid_path = dir.path().join("desc.pid");
    let script = format!(
        "( read x < '{}' ) & echo $! > '{}'; exit 0",
        fifo.display(),
        pid_path.display()
    );
    let b = backend(5.0);
    let started = std::time::Instant::now();
    assert_eq!(b.run(&sh(&script)), None);
    assert!(started.elapsed() < std::time::Duration::from_millis(450));
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn timeout_with_continuous_output_keeps_the_monotonic_deadline() {
    let b = backend(0.15);
    let started = std::time::Instant::now();
    assert_eq!(b.run(&sh("while :; do printf x; done")), None);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn output_over_the_capture_limit_is_treated_as_helper_failure() {
    let b = backend(10.0);
    let script = "i=0; while [ \"$i\" -lt 1100 ]; do \
        printf '%01024d' 0; i=$((i+1)); done";
    assert_eq!(b.run(&sh(script)), None);
}

#[test]
fn concurrent_helpers_drain_independently() {
    let handles: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let b = backend(10.0);
                let script = "printf BEGIN; i=0; while [ \"$i\" -lt 120 ]; do \
                    printf '%01024d' 0; i=$((i+1)); done; printf FINISH";
                let out = b.run(&sh(script)).expect("concurrent helper output");
                (out.len(), out.starts_with("BEGIN"), out.ends_with("FINISH"))
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap(), (5 + 120 * 1024 + 6, true, true));
    }
}

#[test]
fn the_fallback_wait_matches_the_pidfd_wait_semantics() {
    // The retained 20 ms-slice fallback (kernels without pidfd /
    // Open failure — the "pidfd unavailable / creation failure"
    // Scenarios): same observable results as the pidfd path.
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_exit_polling(
        &mut child,
        std::time::Instant::now() + std::time::Duration::from_secs(5)
    ));
    let _ = child.wait();

    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 3")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert!(!wait_exit_polling(
        &mut child,
        std::time::Instant::now() + std::time::Duration::from_millis(300)
    ));
    let _ = child.kill();
    let _ = child.wait();
}

fn thread_voluntary_switches() -> u64 {
    // /proc/thread-self: this thread's own status (no libc, no
    // Gettid syscall needed).
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
            return v.trim().parse().unwrap();
        }
    }
    0
}

/// -followup measurement, reproducible: waiting on a
/// LIVE child for ~1 s costs ~50 thread wake-ups through the
/// Retained 20 ms fallback and ~1-2 through the pidfd poll.
#[test]
fn waiting_on_a_live_child_costs_no_intermediate_wake_ups() {
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 1")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let before = thread_voluntary_switches();
    let exited = wait_exit_polling(
        &mut child,
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    );
    let legacy = thread_voluntary_switches() - before;
    assert!(exited);
    let _ = child.wait();

    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 1")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let fd = asha_core::pidfd::Pidfd::open(child.id()).expect("pidfd");
    let before = thread_voluntary_switches();
    let exited = fd.wait_exited(std::time::Duration::from_secs(5));
    let pidfd = thread_voluntary_switches() - before;
    assert!(exited);
    let _ = child.wait();
    println!("legacy fallback wake-ups: {legacy}, pidfd wake-ups: {pidfd}");
    assert!(legacy > 20, "the legacy slice-loop shape: {legacy}");
    assert!(pidfd < 10, "the pidfd poll shape: {pidfd}");
}
