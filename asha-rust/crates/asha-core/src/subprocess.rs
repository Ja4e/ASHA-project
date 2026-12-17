// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded subprocess capture with concurrent pipe draining.
//!
//! The four production helpers that run short-lived external commands
//! (`pactl`, `gdbus`/`busctl`, the Bluetooth startup helpers and the
//! lock cleanup command) all need the same lifecycle: wait for the
//! child while draining every piped stream, enforce one monotonic
//! deadline, bound captured memory, terminate and reap a timed-out
//! child, and close the pipe descriptors on every exit path. This
//! module owns that lifecycle so each caller keeps only its own
//! command construction and result mapping.
//!
//! Reading is done on the calling thread after `poll(2)` reports a
//! descriptor ready. No reader threads or async tasks exist, so a
//! timeout or return cannot leak a reader. A pidfd is folded into the
//! same poll set when available; kernels without pidfds fall back to
//! the documented 20 ms `try_wait` slice without changing the deadline.
//! Only the immediate child is signalled (the same child-kill contract
//! the callers had before); if a descendant inherits the pipes, the
//! post-exit drain stops after a short grace period and closes the
//! parent's read ends instead of waiting forever for EOF.

use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

use crate::pidfd::Pidfd;

/// Maximum bytes captured per stream. Output beyond the limit is
/// drained and discarded (so the child can never block on a full pipe)
/// and the stream is marked truncated.
pub const DEFAULT_CAPTURE_LIMIT: usize = 1024 * 1024;

/// Fallback wake-up cadence while waiting for a child on kernels
/// without pidfds.
const POLL_SLICE: Duration = Duration::from_millis(20);

/// Maximum time spent draining already-buffered pipe data after the
/// immediate child exits (or is terminated). Bounds the case where a
/// descendant inherited the write end and keeps it open.
const DRAIN_GRACE: Duration = Duration::from_millis(250);

/// Maximum time spent trying to reap a child after `kill(2)`.
const KILL_REAP_GRACE: Duration = Duration::from_secs(1);

const READ_CHUNK: usize = 8192;

/// One captured stream, bounded by the configured per-stream limit.
#[derive(Debug, Default)]
pub struct CapturedStream {
    /// Captured bytes (up to the configured limit).
    pub bytes: Vec<u8>,
    /// The child produced more bytes than the limit; the excess was
    /// drained and discarded.
    pub truncated: bool,
    /// The stream had not reached EOF when the post-exit drain grace
    /// expired (normally a descendant still owns the write end).
    pub incomplete: bool,
}

/// A child that exited within its deadline. Both streams have been
/// drained (up to the bounded limits) and the child has been reaped.
#[derive(Debug)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
}

/// Why a bounded command did not produce a normal exited outcome.
#[derive(Debug)]
pub enum CommandRunError {
    /// `Command::spawn` failed (missing program, permission, ...).
    Spawn(io::Error),
    /// The monotonic deadline expired; the immediate child was killed
    /// and reaped (best effort within the reap grace). `cleanup_errors`
    /// is empty when termination and reaping succeeded.
    TimedOut { cleanup_errors: Vec<String> },
    /// Waiting on the child failed; termination was attempted. Any
    /// termination/reaping failure is appended to the original wait
    /// error's message (the error kind is preserved).
    Wait(io::Error),
    /// A poll/read failure or descriptor problem while draining output;
    /// termination was attempted.
    Capture {
        message: String,
        cleanup_errors: Vec<String>,
    },
}

struct PipeCapture<R> {
    name: &'static str,
    reader: Option<R>,
    fd: RawFd,
    limit: usize,
    bytes: Vec<u8>,
    truncated: bool,
    error: Option<String>,
}

impl<R: Read + AsRawFd> PipeCapture<R> {
    fn new(name: &'static str, reader: R, limit: usize) -> Self {
        let fd = reader.as_raw_fd();
        Self {
            name,
            reader: Some(reader),
            fd,
            limit,
            bytes: Vec::new(),
            truncated: false,
            error: None,
        }
    }

    fn active_fd(&self) -> Option<RawFd> {
        self.reader.as_ref().map(|_| self.fd)
    }

    fn capture(&mut self, chunk: &[u8]) {
        if self.bytes.len() < self.limit {
            let room = self.limit - self.bytes.len();
            let keep = room.min(chunk.len());
            self.bytes.extend_from_slice(&chunk[..keep]);
            if keep < chunk.len() {
                self.truncated = true;
            }
        } else if !chunk.is_empty() {
            self.truncated = true;
        }
    }

    fn read_once(&mut self) {
        let mut buf = [0u8; READ_CHUNK];
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        match reader.read(&mut buf) {
            Ok(0) => {
                // EOF: drop the read end so the descriptor closes.
                self.reader = None;
            }
            Ok(n) => {
                self.capture(&buf[..n]);
            }
            // Return to the poll loop so the caller re-checks the
            // monotonic deadline before the next wait/read.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => {
                self.error = Some(format!("{} read failed: {e}", self.name));
                self.reader = None;
            }
        }
    }

    fn into_stream(mut self) -> CapturedStream {
        let incomplete = self.reader.is_some();
        // Close the pipe read end now; never wait for a descendant's
        // inherited write end.
        self.reader = None;
        CapturedStream {
            bytes: self.bytes,
            truncated: self.truncated,
            incomplete,
        }
    }
}

struct CleanupOutcome {
    errors: Vec<String>,
}

/// Kill the immediate child and reap it within a bounded grace. Never
/// blocks indefinitely if the child cannot be signalled or reaped.
fn terminate_child(child: &mut Child) -> CleanupOutcome {
    terminate_child_with(child, Child::kill)
}

/// The kill operation is a parameter so the failure path can be
/// exercised deterministically: a real `Child::kill` failure needs an
/// EPERM/ESRCH race that a test cannot stage reliably.
fn terminate_child_with(
    child: &mut Child,
    kill: impl FnOnce(&mut Child) -> io::Result<()>,
) -> CleanupOutcome {
    let mut errors = Vec::new();
    match child.try_wait() {
        Ok(Some(_)) => return CleanupOutcome { errors },
        Ok(None) => {}
        Err(e) => errors.push(format!("could not check child status: {e}")),
    }
    let mut kill_failed = false;
    if let Err(e) = kill(child) {
        // Race: the child may have exited between try_wait and kill.
        match child.try_wait() {
            Ok(Some(_)) => return CleanupOutcome { errors },
            Ok(None) => {
                kill_failed = true;
                errors.push(format!("could not kill child: {e}"));
            }
            Err(wait_err) => {
                kill_failed = true;
                errors.push(format!(
                    "could not kill child: {e}; status check failed: {wait_err}"
                ));
            }
        }
    }
    if kill_failed {
        // The signal never reached the child. Reap it if it exited on
        // its own, but never claim the reap grace elapsed when it did
        // not: the kill error is the actual failure.
        match child.try_wait() {
            Ok(Some(_)) => {}
            Ok(None) => errors.push(format!(
                "child {} is still running after the kill failed",
                child.id()
            )),
            Err(e) => errors.push(format!("could not reap child: {e}")),
        }
        return CleanupOutcome { errors };
    }
    let deadline = Instant::now() + KILL_REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return CleanupOutcome { errors },
            Ok(None) => {
                if Instant::now() >= deadline {
                    errors.push(format!(
                        "child {} was not reaped within {}ms after termination",
                        child.id(),
                        KILL_REAP_GRACE.as_millis()
                    ));
                    return CleanupOutcome { errors };
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                errors.push(format!("could not reap child: {e}"));
                return CleanupOutcome { errors };
            }
        }
    }
}

/// Keep the original wait error as the primary error (including its
/// `ErrorKind`) and append termination/reaping failures when present.
fn with_cleanup_context(error: io::Error, cleanup_errors: &[String]) -> io::Error {
    if cleanup_errors.is_empty() {
        return error;
    }
    let kind = error.kind();
    io::Error::new(
        kind,
        format!("{error}; cleanup failed: {}", cleanup_errors.join("; ")),
    )
}

fn timeout_millis(timeout: Duration) -> i32 {
    if timeout.is_zero() {
        return 0;
    }
    let millis = timeout.as_nanos().saturating_add(999_999) / 1_000_000;
    millis.min(i32::MAX as u128) as i32
}

/// Poll the optional pidfd and the active output descriptors together.
/// Returns `(pidfd_ready, stdout_ready, stderr_ready)`.
fn poll_sources(
    pidfd: Option<RawFd>,
    out_fd: Option<RawFd>,
    err_fd: Option<RawFd>,
    timeout: Duration,
) -> Result<(bool, bool, bool), String> {
    let mut fds = [
        libc::pollfd {
            fd: pidfd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: out_fd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: err_fd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let millis = timeout_millis(timeout);
    // SAFETY: `fds` is a valid three-element pollfd array; `millis` is
    // a non-negative bounded timeout and poll does not retain pointers.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
    if rc < 0 {
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            return Ok((false, false, false));
        }
        return Err(format!("poll on child pipes failed: {e}"));
    }
    if pidfd.is_some() && fds[0].revents & libc::POLLNVAL != 0 {
        return Err("pidfd descriptor is invalid".to_string());
    }
    if out_fd.is_some() && fds[1].revents & libc::POLLNVAL != 0 {
        return Err("stdout pipe descriptor is invalid".to_string());
    }
    if err_fd.is_some() && fds[2].revents & libc::POLLNVAL != 0 {
        return Err("stderr pipe descriptor is invalid".to_string());
    }
    Ok((
        fds[0].revents != 0,
        fds[1].revents != 0,
        fds[2].revents != 0,
    ))
}

fn reader_error<O: Read + AsRawFd, E: Read + AsRawFd>(
    out: &Option<PipeCapture<O>>,
    err: &Option<PipeCapture<E>>,
) -> Option<String> {
    out.as_ref()
        .and_then(|p| p.error.clone())
        .or_else(|| err.as_ref().and_then(|p| p.error.clone()))
}

/// Drain already-buffered pipe data until EOF or `grace`. A read/poll
/// error is returned; expiry with a pipe still open is an `incomplete`
/// stream decided by `into_stream` (the descriptors are still dropped
/// when the capture is consumed).
fn drain_pipes<O: Read + AsRawFd, E: Read + AsRawFd>(
    out: &mut Option<PipeCapture<O>>,
    err: &mut Option<PipeCapture<E>>,
    grace: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + grace;
    loop {
        if let Some(e) = reader_error(out, err) {
            return Err(e);
        }
        let out_fd = out.as_ref().and_then(PipeCapture::active_fd);
        let err_fd = err.as_ref().and_then(PipeCapture::active_fd);
        if out_fd.is_none() && err_fd.is_none() {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // Stop waiting for EOF; the caller closes the read ends.
            return Ok(());
        }
        match poll_sources(None, out_fd, err_fd, remaining) {
            Ok((_, out_ready, err_ready)) => {
                if out_ready {
                    if let Some(pipe) = out.as_mut() {
                        pipe.read_once();
                    }
                }
                if err_ready {
                    if let Some(pipe) = err.as_mut() {
                        pipe.read_once();
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Run `command` with one monotonic deadline, concurrently draining its
/// piped stdout/stderr and bounding each stream to `capture_limit`
/// bytes. The caller configures program/args/env/stdin and which
/// streams are piped; this function spawns the child, waits, drains,
/// kills+reaps on timeout or wait/capture failure, and closes every
/// pipe read end before returning.
pub fn run_command_bounded(
    command: &mut Command,
    timeout: Duration,
    capture_limit: usize,
) -> Result<CommandOutput, CommandRunError> {
    // The deadline covers the whole call, including spawn. That is the
    // lock caller's pre-existing contract, applied uniformly here so
    // every caller keeps one total wall-clock bound (the 1 ms clamps
    // stay fail-closed if spawn ever outlasts its budget).
    let deadline = Instant::now() + timeout;
    let mut child = command.spawn().map_err(CommandRunError::Spawn)?;
    let pidfd = Pidfd::open(child.id());
    let mut out = child
        .stdout
        .take()
        .map(|r| PipeCapture::new("stdout", r, capture_limit));
    let mut err = child
        .stderr
        .take()
        .map(|r| PipeCapture::new("stderr", r, capture_limit));

    let outcome: Result<ExitStatus, CommandRunError> = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(e) => break Err(CommandRunError::Wait(e)),
        }
        if let Some(message) = reader_error(&out, &err) {
            break Err(CommandRunError::Capture {
                message,
                cleanup_errors: Vec::new(),
            });
        }
        let now = Instant::now();
        if now >= deadline {
            break Err(CommandRunError::TimedOut {
                cleanup_errors: Vec::new(),
            });
        }
        let mut slice = deadline.saturating_duration_since(now);
        if pidfd.is_none() {
            slice = slice.min(POLL_SLICE);
        }
        let out_fd = out.as_ref().and_then(PipeCapture::active_fd);
        let err_fd = err.as_ref().and_then(PipeCapture::active_fd);
        let pidfd_fd = pidfd.as_ref().map(Pidfd::as_raw_fd);
        match poll_sources(pidfd_fd, out_fd, err_fd, slice) {
            Ok((_, out_ready, err_ready)) => {
                if out_ready {
                    if let Some(pipe) = out.as_mut() {
                        pipe.read_once();
                    }
                }
                if err_ready {
                    if let Some(pipe) = err.as_mut() {
                        pipe.read_once();
                    }
                }
            }
            Err(message) => {
                break Err(CommandRunError::Capture {
                    message,
                    cleanup_errors: Vec::new(),
                });
            }
        }
    };

    let status = match outcome {
        Ok(status) => status,
        Err(error) => {
            let cleanup = terminate_child(&mut child);
            let _ = drain_pipes(&mut out, &mut err, DRAIN_GRACE);
            // Drop the captures before returning so both pipe read
            // descriptors are closed even if a descendant holds them.
            drop(out);
            drop(err);
            return match error {
                CommandRunError::TimedOut { .. } => Err(CommandRunError::TimedOut {
                    cleanup_errors: cleanup.errors,
                }),
                CommandRunError::Capture { message, .. } => Err(CommandRunError::Capture {
                    message,
                    cleanup_errors: cleanup.errors,
                }),
                CommandRunError::Wait(error) => Err(CommandRunError::Wait(with_cleanup_context(
                    error,
                    &cleanup.errors,
                ))),
                other => Err(other),
            };
        }
    };

    if let Err(message) = drain_pipes(&mut out, &mut err, DRAIN_GRACE) {
        drop(out);
        drop(err);
        return Err(CommandRunError::Capture {
            message,
            cleanup_errors: Vec::new(),
        });
    }
    let stdout = out.map(PipeCapture::into_stream).unwrap_or_default();
    let stderr = err.map(PipeCapture::into_stream).unwrap_or_default();
    Ok(CommandOutput {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script);
        cmd
    }

    fn run_shell(
        script: &str,
        timeout_ms: u64,
        limit: usize,
    ) -> Result<CommandOutput, CommandRunError> {
        let mut cmd = shell(script);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        run_command_bounded(&mut cmd, Duration::from_millis(timeout_ms), limit)
    }

    fn sleep_binary() -> std::path::PathBuf {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join("sleep"))
            .find(|candidate| candidate.is_file())
            .expect("sleep in PATH")
    }

    /// A long-running direct child identified by a unique fractional
    /// `sleep` duration, so the timeout test can prove that exact child
    /// is gone without racing a shell that writes its pid after the
    /// deadline and without executing a symlink from a temp directory
    /// (CI temp mounts may be noexec).
    fn unique_probe() -> (String, std::path::PathBuf) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let token = format!(
            "30.4{:09}{:03}",
            std::process::id(),
            u64::from(serial) % 1000
        );
        (token, sleep_binary())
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
            "timed-out child with probe {token:?} was not killed and reaped (live pids: {found:?})"
        );
    }

    fn make_fifo(dir: &std::path::Path) -> std::path::PathBuf {
        let fifo = dir.join("gate");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        fifo
    }

    fn read_pid(path: &std::path::Path) -> u32 {
        std::fs::read_to_string(path)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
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
    fn drains_large_stdout_and_stderr_concurrently_beyond_pipe_buffer() {
        let script = "i=0; while [ \"$i\" -lt 200 ]; do \
            printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done";
        let out = run_shell(script, 10_000, DEFAULT_CAPTURE_LIMIT).expect("command succeeds");
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes.len(), 204_800);
        assert_eq!(out.stderr.bytes.len(), 204_800);
        assert!(!out.stdout.truncated && !out.stderr.truncated);
        assert!(!out.stdout.incomplete && !out.stderr.incomplete);
    }

    #[test]
    fn bounded_capture_keeps_limit_and_discards_the_rest_while_draining() {
        let script = "i=0; while [ \"$i\" -lt 100 ]; do \
            printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done";
        let out = run_shell(script, 10_000, 4096).expect("command succeeds");
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes.len(), 4096);
        assert_eq!(out.stderr.bytes.len(), 4096);
        assert!(out.stdout.truncated && out.stderr.truncated);
        assert!(!out.stdout.incomplete && !out.stderr.incomplete);
    }

    #[test]
    fn non_success_status_and_streams_are_preserved() {
        let out = run_shell(
            "printf out; printf err >&2; exit 7",
            5_000,
            DEFAULT_CAPTURE_LIMIT,
        )
        .expect("wait succeeds");
        assert_eq!(out.status.code(), Some(7));
        assert_eq!(out.stdout.bytes, b"out");
        assert_eq!(out.stderr.bytes, b"err");
    }

    #[test]
    fn timeout_kills_and_reaps_the_direct_child() {
        let (token, sleep) = unique_probe();
        let mut cmd = Command::new(&sleep);
        cmd.arg(&token)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let started = Instant::now();
        let err = run_command_bounded(&mut cmd, Duration::from_millis(150), DEFAULT_CAPTURE_LIMIT)
            .expect_err("must time out");
        match err {
            CommandRunError::TimedOut { cleanup_errors } => {
                assert!(cleanup_errors.is_empty(), "{cleanup_errors:?}");
            }
            other => panic!("expected timeout, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout must bound the call"
        );
        assert_probe_gone(&token);
    }

    #[test]
    fn kill_failure_is_reported_without_claiming_the_reap_grace_elapsed() {
        let mut child = Command::new(sleep_binary()).arg("30").spawn().unwrap();
        let pid = child.id();
        let outcome = terminate_child_with(&mut child, |_| {
            Err(io::Error::other("simulated kill failure"))
        });
        let joined = outcome.errors.join("; ");
        assert!(
            joined.contains("could not kill child: simulated kill failure"),
            "{joined}"
        );
        assert!(
            joined.contains(&format!(
                "child {pid} is still running after the kill failed"
            )),
            "{joined}"
        );
        assert!(!joined.contains("not reaped within"), "{joined}");
        // The test still owns the live child; clean it up.
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn child_writing_more_than_one_chunk_before_exit_is_not_lost_on_pollhup() {
        let script = "printf START; i=0; while [ \"$i\" -lt 40 ]; do \
            printf '%01024d' 0; i=$((i+1)); done; printf END";
        let out = run_shell(script, 5_000, DEFAULT_CAPTURE_LIMIT).expect("child exits");
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes.len(), 5 + 40 * 1024 + 3);
        assert!(out.stdout.bytes.starts_with(b"START"));
        assert!(out.stdout.bytes.ends_with(b"END"));
        assert!(!out.stdout.incomplete && !out.stderr.incomplete);
    }

    #[test]
    fn a_descendant_holding_both_streams_cannot_hang_the_runner() {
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
            "printf early; printf err >&2",
        );
        let started = Instant::now();
        let out = run_shell(&script, 5_000, DEFAULT_CAPTURE_LIMIT).expect("direct child exits");
        let elapsed = started.elapsed();
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes, b"early");
        assert_eq!(out.stderr.bytes, b"err");
        assert!(out.stdout.incomplete && out.stderr.incomplete);
        assert!(!out.stdout.truncated && !out.stderr.truncated);
        assert!(elapsed < Duration::from_millis(450), "elapsed {elapsed:?}");
        kill_descendant(read_pid(&pid_path));
    }

    #[test]
    fn a_descendant_holding_only_stdout_marks_only_stdout_incomplete() {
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
            "printf early; printf err >&2",
        );
        let started = Instant::now();
        let out = run_shell(&script, 5_000, DEFAULT_CAPTURE_LIMIT).expect("direct child exits");
        assert!(started.elapsed() < Duration::from_millis(450));
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes, b"early");
        assert_eq!(out.stderr.bytes, b"err");
        assert!(out.stdout.incomplete);
        assert!(!out.stderr.incomplete);
        kill_descendant(read_pid(&pid_path));
    }

    #[test]
    fn a_descendant_holding_only_stderr_marks_only_stderr_incomplete() {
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
            "printf early; printf err >&2",
        );
        let started = Instant::now();
        let out = run_shell(&script, 5_000, DEFAULT_CAPTURE_LIMIT).expect("direct child exits");
        assert!(started.elapsed() < Duration::from_millis(450));
        assert!(out.status.success());
        assert_eq!(out.stdout.bytes, b"early");
        assert_eq!(out.stderr.bytes, b"err");
        assert!(!out.stdout.incomplete);
        assert!(out.stderr.incomplete);
        kill_descendant(read_pid(&pid_path));
    }

    #[test]
    fn timeout_with_continuous_output_keeps_the_monotonic_deadline() {
        let started = Instant::now();
        let err = run_shell(
            "while :; do printf x; printf y >&2; done",
            150,
            DEFAULT_CAPTURE_LIMIT,
        )
        .expect_err("must time out");
        assert!(matches!(err, CommandRunError::TimedOut { .. }), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn timeout_with_a_descendant_holding_the_pipes_returns_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = make_fifo(dir.path());
        let ready = dir.path().join("ready");
        let descendant_pid = dir.path().join("desc.pid");
        let direct_pid = dir.path().join("direct.pid");
        let script = format!(
            "( : > '{}'; read x < '{}' ) & echo $! > '{}'; \
             while [ ! -e '{}' ]; do :; done; \
             echo $$ > '{}'; read y < '{}'",
            ready.display(),
            fifo.display(),
            descendant_pid.display(),
            ready.display(),
            direct_pid.display(),
            fifo.display()
        );
        let started = Instant::now();
        let err = run_shell(&script, 120, DEFAULT_CAPTURE_LIMIT).expect_err("must time out");
        assert!(matches!(err, CommandRunError::TimedOut { .. }), "{err:?}");
        assert!(
            started.elapsed() < Duration::from_millis(1200),
            "timeout plus drain grace must stay bounded"
        );
        let direct = read_pid(&direct_pid);
        assert!(
            !std::path::Path::new(&format!("/proc/{direct}")).exists(),
            "timed-out direct child {direct} was not reaped"
        );
        kill_descendant(read_pid(&descendant_pid));
    }

    #[test]
    fn with_cleanup_context_preserves_original_error_and_appends_cleanup_details() {
        let original = io::Error::other("wait failed");
        let with_cleanup =
            with_cleanup_context(original, &["could not kill child: EPERM".to_string()]);
        assert_eq!(with_cleanup.kind(), io::ErrorKind::Other);
        let message = with_cleanup.to_string();
        assert!(message.contains("wait failed"), "{message}");
        assert!(message.contains("could not kill child: EPERM"), "{message}");

        let unchanged = with_cleanup_context(
            io::Error::new(io::ErrorKind::TimedOut, "still the original"),
            &[],
        );
        assert_eq!(unchanged.kind(), io::ErrorKind::TimedOut);
        assert_eq!(unchanged.to_string(), "still the original");
    }

    #[test]
    fn spawn_failure_is_reported_as_spawn() {
        let mut cmd = Command::new("/nonexistent/asha-subprocess-xyz");
        cmd.stdout(std::process::Stdio::piped());
        let err = run_command_bounded(&mut cmd, Duration::from_secs(1), DEFAULT_CAPTURE_LIMIT)
            .expect_err("missing program");
        assert!(matches!(err, CommandRunError::Spawn(_)), "{err:?}");
    }

    #[test]
    fn concurrent_subprocesses_drain_independently() {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let script = "i=0; while [ \"$i\" -lt 120 ]; do \
                        printf '%01024d' 0; printf '%01024d' 1 >&2; i=$((i+1)); done";
                    let out = run_shell(script, 10_000, DEFAULT_CAPTURE_LIMIT)
                        .expect("concurrent command succeeds");
                    (out.stdout.bytes.len(), out.stderr.bytes.len())
                })
            })
            .collect();
        for handle in handles {
            assert_eq!(handle.join().unwrap(), (122_880, 122_880));
        }
    }
}
