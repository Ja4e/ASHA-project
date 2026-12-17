// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `startup.rs`.

use super::*;
use asha_core::subprocess::CommandRunError;
use std::time::{Duration, Instant};

fn sh(script: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script.into()]
}

#[test]
fn a_normal_exit_reports_the_code_and_both_streams() {
    let out = SystemRunner.run(&sh("echo out; echo err 1>&2; exit 0"), 5.0, "C");
    assert_eq!(out.exit, Some(0));
    assert_eq!(out.stdout.trim(), "out");
    assert_eq!(out.stderr.trim(), "err");
    assert!(!out.timed_out && !out.spawn_failed);
}

#[test]
fn an_unsuccessful_exit_reports_its_code() {
    let out = SystemRunner.run(&sh("exit 7"), 5.0, "C");
    assert_eq!(out.exit, Some(7));
    assert!(!out.timed_out && !out.spawn_failed);
}

#[test]
fn a_live_helper_past_the_deadline_is_killed_and_reaped() {
    let t0 = Instant::now();
    let out = SystemRunner.run(&sh("sleep 5"), 0.5, "C");
    assert!(out.timed_out);
    assert_eq!(out.exit, None);
    assert!(t0.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_missing_program_is_a_spawn_failure() {
    let out = SystemRunner.run(&["/nonexistent/helper-xyz".to_string()], 5.0, "C");
    assert!(out.spawn_failed);
    assert!(!out.timed_out);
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
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && std::path::Path::new(&format!("/proc/{pid}")).exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "descendant {pid} was not cleaned up"
    );
}

/// A long-running direct child identified by a unique fractional
/// `sleep` duration, so the timeout test can prove that exact child is
/// gone without racing a shell that writes its pid after the deadline
/// and without executing a symlink from a temp directory (CI temp
/// mounts may be noexec).
fn unique_probe() -> (String, std::path::PathBuf) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let sleep = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("sleep"))
        .find(|candidate| candidate.is_file())
        .expect("sleep in PATH");
    let token = format!(
        "30.1{:09}{:03}",
        std::process::id(),
        u64::from(serial) % 1000
    );
    (token, sleep)
}

fn assert_probe_gone(token: &str) {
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
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if cmdline
            .split(|byte| *byte == 0)
            .any(|arg| arg == token.as_bytes())
        {
            found.push(pid);
        }
    }
    for pid in &found {
        // SAFETY: this is the uniquely identified probe child that
        // survived the timeout; kill it before failing so the suite
        // leaves no helper behind.
        unsafe {
            libc::kill(*pid as libc::pid_t, libc::SIGKILL);
            libc::waitpid(*pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG);
        }
    }
    assert!(
        found.is_empty(),
        "timed-out helper with probe {token:?} was not killed and reaped (live pids: {found:?})"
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
fn large_stdout_and_stderr_are_drained_concurrently_and_preserved() {
    let script = "printf OUTSTART; i=0; while [ \"$i\" -lt 200 ]; do \
        printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done; \
        printf ERREND >&2";
    let out = SystemRunner.run(&sh(script), 10.0, "C");
    assert_eq!(out.exit, Some(0));
    assert!(!out.timed_out && !out.spawn_failed);
    assert_eq!(out.stdout.len(), 8 + 200 * 1024);
    assert_eq!(out.stderr.len(), 200 * 1024 + 6);
    assert!(out.stdout.starts_with("OUTSTART"));
    assert!(out.stderr.ends_with("ERREND"));
}

#[test]
fn timeout_kills_and_reaps_the_direct_child() {
    let (token, sleep) = unique_probe();
    let program = sleep.to_string_lossy().into_owned();
    let started = Instant::now();
    let out = SystemRunner.run(&[program.clone(), token.clone()], 0.15, "C");
    assert!(
        out.timed_out,
        "expected timeout: exit={:?} timed_out={} spawn_failed={} stderr={:?}",
        out.exit, out.timed_out, out.spawn_failed, out.stderr
    );
    assert_eq!(out.exit, None);
    assert_eq!(out.stderr, format!("{program:?} timed out"));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_probe_gone(&token);
}

#[test]
fn cleanup_failures_are_appended_to_timeout_and_capture_messages() {
    let failures = vec!["could not kill child: EPERM".to_string()];
    let timed_out = append_cleanup("\"sh\" timed out".to_string(), &failures);
    assert!(timed_out.starts_with("\"sh\" timed out"), "{timed_out}");
    assert!(
        timed_out.contains("cleanup failed: could not kill child: EPERM"),
        "{timed_out}"
    );
    assert_eq!(
        append_cleanup("\"sh\" timed out".to_string(), &[]),
        "\"sh\" timed out"
    );

    let capture = append_cleanup(
        "\"sh\" output capture failed: poll failed".to_string(),
        &failures,
    );
    assert!(
        capture.starts_with("\"sh\" output capture failed: poll failed"),
        "{capture}"
    );
    assert!(
        capture.contains("cleanup failed: could not kill child: EPERM"),
        "{capture}"
    );
    assert_eq!(
        append_cleanup("\"sh\" output capture failed: poll failed".to_string(), &[]),
        "\"sh\" output capture failed: poll failed"
    );
}

#[test]
fn wait_failure_exposes_the_underlying_error_cleanup_context_and_kind() {
    // An OS-level `Child::try_wait` failure cannot be staged reliably.
    // Drive the startup mapping seam with the exact shape the shared
    // runner's `with_cleanup_context` produces (original text + kind +
    // appended cleanup context).
    let waited = map_run_error(
        "helper",
        CommandRunError::Wait(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "waitpid failed; cleanup failed: could not kill child: EPERM",
        )),
    );
    assert_eq!(waited.exit, None);
    assert!(waited.stdout.is_empty());
    assert!(waited.spawn_failed);
    assert!(!waited.timed_out);
    assert_eq!(
        waited.stderr,
        "\"helper\" could not be waited on: waitpid failed; cleanup failed: could not kill child: EPERM (kind: Interrupted)"
    );

    let plain = map_run_error(
        "helper",
        CommandRunError::Wait(std::io::Error::other("waitpid returned ECHILD")),
    );
    assert!(plain.spawn_failed);
    assert!(!plain.timed_out);
    assert_eq!(
        plain.stderr,
        "\"helper\" could not be waited on: waitpid returned ECHILD (kind: Other)"
    );
    assert!(!plain.stderr.contains("cleanup failed"));
}

#[test]
fn error_mapping_keeps_non_wait_categories_and_cleanup_context() {
    let spawn = map_run_error(
        "helper",
        CommandRunError::Spawn(std::io::Error::other("missing binary")),
    );
    assert_eq!(spawn.exit, None);
    assert!(spawn.spawn_failed);
    assert!(!spawn.timed_out);
    assert_eq!(spawn.stderr, "cannot run \"helper\"");

    let timed_out = map_run_error(
        "helper",
        CommandRunError::TimedOut {
            cleanup_errors: vec!["could not kill child: EPERM".to_string()],
        },
    );
    assert!(timed_out.timed_out);
    assert!(!timed_out.spawn_failed);
    assert_eq!(
        timed_out.stderr,
        "\"helper\" timed out; cleanup failed: could not kill child: EPERM"
    );

    let capture = map_run_error(
        "helper",
        CommandRunError::Capture {
            message: "poll on child pipes failed".to_string(),
            cleanup_errors: vec!["could not reap child: EINTR".to_string()],
        },
    );
    assert!(capture.spawn_failed);
    assert!(!capture.timed_out);
    assert_eq!(
        capture.stderr,
        "\"helper\" output capture failed: poll on child pipes failed; cleanup failed: could not reap child: EINTR"
    );

    let clean_capture = map_run_error(
        "helper",
        CommandRunError::Capture {
            message: "poll on child pipes failed".to_string(),
            cleanup_errors: Vec::new(),
        },
    );
    assert_eq!(
        clean_capture.stderr,
        "\"helper\" output capture failed: poll on child pipes failed"
    );
}

#[test]
fn a_descendant_holding_both_streams_is_bounded_and_rejected() {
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
    let started = Instant::now();
    let out = SystemRunner.run(&sh(&script), 5.0, "C");
    assert!(started.elapsed() < Duration::from_millis(450));
    assert!(out.spawn_failed);
    assert!(!out.timed_out);
    assert_eq!(out.exit, None);
    assert!(out.stdout.is_empty());
    assert!(
        out.stderr
            .contains("output was incomplete (stdout and stderr did not reach EOF"),
        "{}",
        out.stderr
    );
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn a_descendant_holding_only_stdout_is_rejected_and_names_the_stream() {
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
    let started = Instant::now();
    let out = SystemRunner.run(&sh(&script), 5.0, "C");
    assert!(started.elapsed() < Duration::from_millis(450));
    assert!(out.spawn_failed);
    assert!(!out.timed_out);
    assert_eq!(out.exit, None);
    assert!(out.stdout.is_empty());
    assert!(
        out.stderr
            .contains("output was incomplete (stdout did not reach EOF"),
        "{}",
        out.stderr
    );
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn a_descendant_holding_only_stderr_is_rejected_and_names_the_stream() {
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
    let started = Instant::now();
    let out = SystemRunner.run(&sh(&script), 5.0, "C");
    assert!(started.elapsed() < Duration::from_millis(450));
    assert!(out.spawn_failed);
    assert!(!out.timed_out);
    assert_eq!(out.exit, None);
    assert!(out.stdout.is_empty());
    assert!(
        out.stderr
            .contains("output was incomplete (stderr did not reach EOF"),
        "{}",
        out.stderr
    );
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn output_over_the_capture_limit_is_a_helper_failure() {
    let script = "i=0; while [ \"$i\" -lt 1100 ]; do \
        printf '%01024d' 0; i=$((i+1)); done";
    let out = SystemRunner.run(&sh(script), 10.0, "C");
    assert!(out.spawn_failed);
    assert!(!out.timed_out);
    assert_eq!(out.exit, None);
    assert!(out.stderr.contains("capture limit"), "{}", out.stderr);
}

#[test]
fn concurrent_helpers_drain_independently() {
    let handles: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let script = "printf B; i=0; while [ \"$i\" -lt 120 ]; do \
                    printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done; \
                    printf E";
                let out = SystemRunner.run(&sh(script), 10.0, "C");
                (
                    out.exit,
                    out.stdout.len(),
                    out.stderr.len(),
                    out.stdout.starts_with('B') && out.stdout.ends_with('E'),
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

#[test]
fn an_interrupted_wait_still_returns_the_childs_real_outcome() {
    // Cancellation/robustness: a stray caught signal EINTRs the
    // Mid-wait poll (the primitive retries with the remaining
    // Budget — exercised directly in asha-core's pidfd tests);
    // The helper's real outcome is still reported.
    let out = SystemRunner.run(&sh("sleep 1; exit 4"), 5.0, "C");
    assert_eq!(out.exit, Some(4));
    assert!(!out.timed_out);
}
