// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single-test binary verifying repeated timed-out helper calls and
//! descendant-held pipes leave no pipe descriptors or reader threads behind.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use asha_core::subprocess::{run_command_bounded, CommandRunError, DEFAULT_CAPTURE_LIMIT};

fn pipe_fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            std::fs::read_link(entry.path())
                .map(|target| target.to_string_lossy().starts_with("pipe:"))
                .unwrap_or(false)
        })
        .count()
}

fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

fn make_fifo(dir: &std::path::Path) -> std::path::PathBuf {
    let fifo = dir.join("gate");
    let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(status.success());
    fifo
}

fn kill_descendant(pid: u32) {
    // SAFETY: kill only the descendant pid this test recorded.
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

#[test]
fn repeated_timeouts_and_descendant_pipes_do_not_leak_readers_or_descriptors() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = make_fifo(dir.path());
    let pipes_before = pipe_fd_count();
    let threads_before = thread_count();

    let timeout_script = format!(
        "printf partial; printf err >&2; read x < '{}'",
        fifo.display()
    );
    for _ in 0..20 {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &timeout_script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let err = run_command_bounded(&mut cmd, Duration::from_millis(25), DEFAULT_CAPTURE_LIMIT)
            .expect_err("must time out");
        assert!(matches!(err, CommandRunError::TimedOut { .. }));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    let pid_path = dir.path().join("desc.pids");
    let script = format!(
        "( read x < '{}' ) & echo $! >> '{}'; printf early; printf err >&2",
        fifo.display(),
        pid_path.display()
    );
    for _ in 0..3 {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = run_command_bounded(&mut cmd, Duration::from_secs(5), DEFAULT_CAPTURE_LIMIT)
            .expect("direct child exits");
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes, b"early");
        assert_eq!(out.stderr.bytes, b"err");
        assert!(out.stdout.incomplete && out.stderr.incomplete);
    }
    let pids: Vec<u32> = std::fs::read_to_string(&pid_path)
        .unwrap()
        .lines()
        .map(|line| line.trim().parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 3);
    for pid in pids {
        kill_descendant(pid);
    }

    assert_eq!(
        pipe_fd_count(),
        pipes_before,
        "timed-out/descendant calls leaked pipe descriptors"
    );
    assert!(
        thread_count() <= threads_before,
        "calling-thread polling must not create reader threads"
    );
}
