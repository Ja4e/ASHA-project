// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Real-subprocess regressions for `SubprocessRunner` (the production
//! `PactlRunner`): concurrent stdout draining, bounded capture,
//! timeout/termination, descendants and concurrent calls.

use std::time::{Duration, Instant};

use asha_audio::combiner::{PactlRunner, SubprocessRunner};

fn sh_args(script: &str) -> Vec<String> {
    vec!["-c".into(), script.into()]
}

fn runner(timeout_ms: u64) -> SubprocessRunner {
    SubprocessRunner::with_timeout("sh", Duration::from_millis(timeout_ms))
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
        "ashaa{:x}x{}",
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
        "timed-out direct child {name:?} was not killed and reaped (live pids: {found:?})"
    );
}

#[test]
fn large_stdout_beyond_pipe_buffer_is_fully_captured() {
    let script = "printf START; i=0; while [ \"$i\" -lt 200 ]; do \
        printf '%01024d' 0; i=$((i+1)); done; printf END";
    let mut r = runner(10_000);
    let out = r.try_run(&sh_args(script)).expect("successful stdout");
    assert_eq!(out.len(), 5 + 200 * 1024 + 3);
    assert!(out.starts_with("START"));
    assert!(out.ends_with("END"));
}

#[test]
fn nonzero_exit_and_spawn_failure_are_errors() {
    let mut r = runner(5_000);
    assert_eq!(r.try_run(&sh_args("printf out; exit 3")), Err(()));
    let mut missing = SubprocessRunner::new("/nonexistent/asha-pactl-xyz");
    assert_eq!(missing.try_run(&[]), Err(()));
}

#[test]
fn timeout_kills_and_reaps_the_direct_child() {
    let dir = tempfile::tempdir().unwrap();
    let (name, probe) = unique_probe(dir.path());
    let mut r = SubprocessRunner::with_timeout(
        probe.to_string_lossy().into_owned(),
        Duration::from_millis(150),
    );
    let started = Instant::now();
    assert_eq!(r.try_run(&["30".into()]), Err(()));
    assert!(started.elapsed() < Duration::from_secs(2));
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
    let mut r = runner(5_000);
    let started = Instant::now();
    assert_eq!(
        r.try_run(&sh_args(&script)),
        Err(()),
        "incomplete stdout must not be accepted as successful output"
    );
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(450), "elapsed {elapsed:?}");
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn a_descendant_holding_stdout_with_no_output_is_rejected_not_empty_success() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let pid_path = dir.path().join("desc.pid");
    let script = format!(
        "( read x < '{}' ) & echo $! > '{}'; exit 0",
        fifo.display(),
        pid_path.display()
    );
    let mut r = runner(5_000);
    let started = Instant::now();
    assert_eq!(r.try_run(&sh_args(&script)), Err(()));
    assert!(started.elapsed() < Duration::from_millis(450));
    kill_descendant(read_pid(&pid_path));
}

#[test]
fn timeout_with_continuous_output_keeps_the_monotonic_deadline() {
    let script = "while :; do printf x; done";
    let mut r = runner(150);
    let started = Instant::now();
    assert_eq!(r.try_run(&sh_args(script)), Err(()));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn output_over_the_capture_limit_fails_instead_of_returning_a_prefix() {
    let script = "i=0; while [ \"$i\" -lt 1100 ]; do \
        printf '%01024d' 0; i=$((i+1)); done";
    let mut r = runner(10_000);
    assert_eq!(r.try_run(&sh_args(script)), Err(()));
}

#[test]
fn concurrent_runners_drain_independently() {
    let handles: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let script = "printf BEGIN; i=0; while [ \"$i\" -lt 120 ]; do \
                    printf '%01024d' 0; i=$((i+1)); done; printf FINISH";
                let mut r = runner(10_000);
                let out = r.try_run(&sh_args(script)).expect("concurrent output");
                (out.len(), out.starts_with("BEGIN"), out.ends_with("FINISH"))
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap(), (5 + 120 * 1024 + 6, true, true));
    }
}
