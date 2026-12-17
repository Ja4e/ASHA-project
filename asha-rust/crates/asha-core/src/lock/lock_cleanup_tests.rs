// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded stale-lock cleanup tests.

use super::*;

/// A manager whose cleanup runs `sh -c <module_id>` under a short
/// Timeout: the recorded ids are test-controlled scripts, so the
/// Observable side effects land in the temp dir.
fn cleanup_manager(dir: &tempfile::TempDir, timeout_s: f64) -> ProcessLockManager {
    let config = LockConfig {
        cleanup: CleanupSettings {
            pactl_cmd: "sh".to_string(),
            pactl_unload_module: vec!["-c".to_string()],
            cleanup_command_timeout: timeout_s,
        },
        ..LockConfig::default()
    };
    ProcessLockManager::new(
        dir.path().join("process.lock"),
        dir.path().join("process.state"),
        config,
    )
}

/// A previous-session state file (no live lock) recording
/// `module_ids`.
fn write_old_state(dir: &tempfile::TempDir, ids: &[&str]) {
    let state = LockStateData {
        pid: 0, // no stale-owner signaling; the pactl half runs first
        loopback_ids: Vec::new(),
        module_ids: ids.iter().map(|s| s.to_string()).collect(),
        start_time: 0.0,
        version: "3.0".to_string(),
        volumes: HashMap::new(),
        latencies: HashMap::new(),
        restarting: None,
        restart_time: None,
    };
    fs::write(
        dir.path().join("process.state"),
        serde_json::to_string(&state).unwrap(),
    )
    .unwrap();
}

#[test]
fn stale_lock_with_a_matching_module_runs_the_recorded_id_only() {
    let dir = tempfile::tempdir().unwrap();
    // The recorded "module" touches one flag; an unrelated flag
    // Must NOT appear (only the recorded ids are ever unloaded).
    write_old_state(&dir, &[&format!("touch {}/matching", dir.path().display())]);
    let mgr = cleanup_manager(&dir, 5.0);
    assert!(mgr.acquire(), "cleanup must not block acquisition");
    assert!(dir.path().join("matching").exists());
    assert!(!dir.path().join("unrelated").exists());
}

#[test]
fn stale_lock_with_no_matching_module_spawns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write_old_state(
        &dir,
        &[&format!("touch {}/never", dir.path().display()), ""],
    );
    // Only the empty id: no command spawn at all.
    write_old_state(&dir, &[""]);
    let mgr = cleanup_manager(&dir, 5.0);
    assert!(mgr.acquire());
    assert!(!dir.path().join("never").exists());
}

#[test]
fn a_failing_cleanup_module_never_blocks_acquisition() {
    let dir = tempfile::tempdir().unwrap();
    write_old_state(&dir, &["exit 7"]);
    let mgr = cleanup_manager(&dir, 5.0);
    assert!(mgr.acquire());
}

#[test]
fn a_hung_cleanup_module_is_killed_at_the_registered_timeout() {
    let dir = tempfile::tempdir().unwrap();
    write_old_state(&dir, &["sleep 30"]);
    let mgr = cleanup_manager(&dir, 0.5);
    let t0 = std::time::Instant::now();
    assert!(mgr.acquire(), "the timeout must bound, not block");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "returned at the deadline, not after sleep 30"
    );
}

#[test]
fn cleanup_also_runs_on_the_post_exec_handoff_acquire() {
    // The second cleanup_leftover call site (the lock handoff
    // After exec) goes through the same bounded runner; the
    // Acquire path above exercises it through read_old_state.
    let dir = tempfile::tempdir().unwrap();
    write_old_state(&dir, &[&format!("touch {}/handoff", dir.path().display())]);
    let mgr = cleanup_manager(&dir, 5.0);
    assert!(mgr.acquire());
    assert!(dir.path().join("handoff").exists());
    // And a second acquire cycle (release -> stale state again)
    // Stays bounded too — under a 0.5 s budget, where an
    // Unbounded wait would block for the child's full 30 s.
    mgr.release(true);
    write_old_state(&dir, &["sleep 30"]);
    let mgr2 = cleanup_manager(&dir, 0.5);
    let t0 = std::time::Instant::now();
    assert!(mgr2.acquire());
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "the 0.5 s budget must bound the wait (elapsed {:?})",
        t0.elapsed()
    );
}

#[test]
fn the_runner_reports_timeout_and_failure_as_errors() {
    // Direct runner contract: success passes through, timeout and
    // Spawn failure are Err (warn-and-continue upstream).
    let ok = run_cleanup_command(&["sh".into(), "-c".into(), "exit 0".into()], 5.0);
    assert!(ok.unwrap().status.success());
    let err = run_cleanup_command(&["sh".into(), "-c".into(), "sleep 30".into()], 0.3);
    assert!(err.unwrap_err().contains("timed out"));
    let missing = run_cleanup_command(&["/nonexistent-cleanup-xyz".into()], 5.0);
    assert!(missing.is_err());
}

fn cleanup_sh(script: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script.into()]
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
    fs::read_to_string(path)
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
        "ashal{:x}x{}",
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
        "timed-out cleanup helper {name:?} was not killed and reaped (live pids: {found:?})"
    );
}

fn descendant_script(
    fifo: &std::path::Path,
    ready: &std::path::Path,
    pid_path: &std::path::Path,
    close_stdout: bool,
    close_stderr: bool,
    output: &str,
) -> String {
    let mut setup = String::new();
    if close_stdout {
        setup.push_str("exec 1>&-; ");
    }
    if close_stderr {
        setup.push_str("exec 2>&-; ");
    }
    format!(
        "( {setup}: > '{}'; read x < '{}' ) & echo $! > '{}'; \
         while [ ! -e '{}' ]; do :; done; {output}",
        ready.display(),
        fifo.display(),
        pid_path.display(),
        ready.display()
    )
}

#[test]
fn cleanup_runner_drains_large_stdout_and_stderr_concurrently() {
    let script = "printf OUTSTART; i=0; while [ \"$i\" -lt 200 ]; do \
        printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done; \
        printf ERREND >&2";
    let out = run_cleanup_command(&cleanup_sh(script), 10.0).expect("cleanup output");
    assert!(out.status.success());
    assert_eq!(out.stdout.len(), 8 + 200 * 1024);
    assert_eq!(out.stderr.len(), 200 * 1024 + 6);
    assert!(out.stdout.starts_with(b"OUTSTART"));
    assert!(out.stderr.ends_with(b"ERREND"));
}

#[test]
fn cleanup_runner_preserves_nonzero_status_and_streams() {
    let out = run_cleanup_command(&cleanup_sh("printf out; printf err >&2; exit 9"), 5.0)
        .expect("exited process still has Output");
    assert_eq!(out.status.code(), Some(9));
    assert_eq!(out.stdout, b"out");
    assert_eq!(out.stderr, b"err");
}

#[test]
fn cleanup_runner_timeout_reaps_the_direct_child() {
    let dir = tempfile::tempdir().unwrap();
    let (name, probe) = unique_probe(dir.path());
    let argv = vec![probe.to_string_lossy().into_owned(), "30".into()];
    let started = std::time::Instant::now();
    let err = run_cleanup_command(&argv, 0.15).expect_err("must time out");
    assert!(err.contains("timed out"), "{err}");
    assert!(err.contains("(killed and reaped)"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert_probe_gone(&name);
}

#[test]
fn cleanup_failures_are_appended_without_claiming_kill_and_reap() {
    let failures = vec!["could not kill child: EPERM".to_string()];
    let timed_out = timeout_message(0.5, &failures);
    assert!(timed_out.contains("timed out after 0.5s"), "{timed_out}");
    assert!(
        timed_out.contains("cleanup failed: could not kill child: EPERM"),
        "{timed_out}"
    );
    assert!(!timed_out.contains("killed and reaped"), "{timed_out}");
    assert_eq!(
        timeout_message(0.5, &[]),
        "timed out after 0.5s (killed and reaped)"
    );

    let capture = capture_message("poll on child pipes failed", &failures);
    assert!(
        capture.starts_with("poll on child pipes failed"),
        "{capture}"
    );
    assert!(
        capture.contains("cleanup failed: could not kill child: EPERM"),
        "{capture}"
    );
    assert_eq!(
        capture_message("poll on child pipes failed", &[]),
        "poll on child pipes failed"
    );
}

#[test]
fn cleanup_runner_descendant_holding_both_streams_is_bounded_and_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let ready = dir.path().join("ready");
    let pid_path = dir.path().join("desc.pid");
    let script = descendant_script(
        &fifo,
        &ready,
        &pid_path,
        false,
        false,
        "printf out; printf err >&2",
    );
    let started = std::time::Instant::now();
    let err = run_cleanup_command(&cleanup_sh(&script), 5.0)
        .expect_err("incomplete output must be rejected");
    assert!(started.elapsed() < std::time::Duration::from_millis(450));
    assert!(
        err.contains("incomplete (stdout and stderr did not reach EOF"),
        "{err}"
    );
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn cleanup_runner_descendant_holding_only_stdout_names_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let ready = dir.path().join("ready");
    let pid_path = dir.path().join("desc.pid");
    let script = descendant_script(
        &fifo,
        &ready,
        &pid_path,
        false,
        true,
        "printf out; printf err >&2",
    );
    let started = std::time::Instant::now();
    let err = run_cleanup_command(&cleanup_sh(&script), 5.0)
        .expect_err("incomplete stdout must be rejected");
    assert!(started.elapsed() < std::time::Duration::from_millis(450));
    assert!(
        err.contains("incomplete (stdout did not reach EOF"),
        "{err}"
    );
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn cleanup_runner_descendant_holding_only_stderr_names_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let ready = dir.path().join("ready");
    let pid_path = dir.path().join("desc.pid");
    let script = descendant_script(
        &fifo,
        &ready,
        &pid_path,
        true,
        false,
        "printf out; printf err >&2",
    );
    let started = std::time::Instant::now();
    let err = run_cleanup_command(&cleanup_sh(&script), 5.0)
        .expect_err("incomplete stderr must be rejected");
    assert!(started.elapsed() < std::time::Duration::from_millis(450));
    assert!(
        err.contains("incomplete (stderr did not reach EOF"),
        "{err}"
    );
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn cleanup_runner_rejects_output_over_the_capture_limit() {
    let script = "i=0; while [ \"$i\" -lt 1100 ]; do \
        printf '%01024d' 0; i=$((i+1)); done";
    let err = run_cleanup_command(&cleanup_sh(script), 10.0).expect_err("over limit");
    assert!(err.contains("capture limit"), "{err}");
}

#[test]
fn concurrent_cleanup_helpers_drain_independently() {
    let handles: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let script = "printf B; i=0; while [ \"$i\" -lt 120 ]; do \
                    printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done; \
                    printf E";
                let out = run_cleanup_command(&cleanup_sh(script), 10.0)
                    .expect("concurrent cleanup output");
                (
                    out.status.code(),
                    out.stdout.len(),
                    out.stderr.len(),
                    out.stdout.starts_with(b"B") && out.stdout.ends_with(b"E"),
                )
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(
            handle.join().unwrap(),
            (Some(0), 2 + 120 * 1024, 120 * 1024, true)
        );
    }
}
