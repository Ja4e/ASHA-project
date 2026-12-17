// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The read-only `--diagnose` command (Task 5).
//!
//! Collects everything needed to troubleshoot ASHA connection and
//! audio failures WITHOUT changing any state: no BlueZ call that
//! powers an adapter, no PipeWire method call that links a node, no
//! ASHA session stop/start, no service restart, no disconnect. Every
//! probe is one of:
//!
//! * reading `/proc`/`uname`/env (process identity, kernel);
//! * a `Command` invocation of a READ-ONLY reporting tool
//!   (`bluetoothctl show`, `pw-cli info`, `wireplumber --version`);
//! * a D-Bus `Get`/`GetAll` property read or a listing call
//!   (`GetManagedObjects`) on the existing bus;
//! * the ASHA registry (configuration) and the manager's own
//!   process table (read-only `/proc/<pid>` probes).
//!
//! Tri-state discipline (unavailable ≠ negative): every field is
//! `DiagValue::Ok(v)` or `DiagValue::Unavailable{reason, hint}`. A
//! missing bluetoothctl is reported as unavailable with the
//! installation hint, NEVER as "no adapter". A negative RESULT (the
//! adapter exists and Powered=false) is `Ok(false)`.
//!
//! Redaction: MAC addresses pass through `asha_core::redaction`
//! (identity when redaction is off — a diagnostic dump is a log
//! artifact, same policy as every other log line in this project).

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use asha_config::resolver::ConfigResolver;
use asha_config::EnvLookup;
use serde_json::{json, Value};

/// One diagnostic field: the value, or the explicit unavailability
/// with the reason it could not be collected (never a fake zero/`no`).
#[derive(Debug, Clone, PartialEq)]
pub enum DiagValue {
    Ok(Value),
    Unavailable { reason: String, hint: String },
}

impl DiagValue {
    fn ok_str(v: impl Into<String>) -> Self {
        DiagValue::Ok(Value::String(v.into()))
    }
    fn unavailable(reason: impl Into<String>, hint: impl Into<String>) -> Self {
        DiagValue::Unavailable {
            reason: reason.into(),
            hint: hint.into(),
        }
    }
    /// The JSON rendering (machine-readable mode): `{"value": …}`
    /// or `{"unavailable": reason, "hint": …}`.
    pub fn to_json(&self) -> Value {
        match self {
            DiagValue::Ok(v) => json!({ "value": v }),
            DiagValue::Unavailable { reason, hint } => {
                json!({ "unavailable": reason, "hint": hint })
            }
        }
    }
    /// The terminal rendering: the value, or `unavailable (reason) — hint`.
    pub fn render(&self, indent: usize) -> String {
        let pad = " ".repeat(indent);
        match self {
            DiagValue::Ok(v) => format!("{pad}{}", render_value(v)),
            DiagValue::Unavailable { reason, hint } => {
                format!("{pad}unavailable ({reason}) — {hint}")
            }
        }
    }
}

fn render_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// A section: ordered (BTreeMap) so both renderings are stable.
pub type Section = BTreeMap<String, DiagValue>;

/// The full diagnostic report.
pub struct Diagnostics {
    pub system: Section,
    pub bluetooth: Section,
    pub audio: Section,
    pub asha: Section,
    pub runtime: Section,
}

/// Maximum captured bytes per stream for one diagnostic tool invocation.
/// stdout and stderr have independent limits. Bytes past the limit are
/// counted and discarded while the pipe continues to be drained, so a
/// verbose tool can never block on a full pipe or grow memory without
/// bound.
const TOOL_CAPTURE_LIMIT: usize = 1024 * 1024;
/// Maximum poll slice while supervising a child; bounds how long a
/// silent/pipe-less child takes to be noticed by `try_wait`.
const TOOL_POLL_SLICE: Duration = Duration::from_millis(20);
/// Bounded grace period for draining buffered pipe data after the child
/// exits or is killed. Normally the pipes reach EOF immediately; this
/// also bounds cleanup if a descendant inherited the pipe descriptors.
const TOOL_DRAIN_GRACE: Duration = Duration::from_millis(250);
/// Bounded wait for reaping a child after kill; keeps timeout cleanup
/// from blocking indefinitely if the child cannot be signalled/reaped.
const TOOL_KILL_REAP_GRACE: Duration = Duration::from_secs(1);
const TOOL_READ_CHUNK: usize = 8192;

/// The captured output of one diagnostic command. Truncation is explicit
/// and tracked per stream; excess bytes are never retained.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ToolOutput {
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    stdout_omitted: u64,
    stderr_omitted: u64,
}

impl ToolOutput {
    /// Existing diagnostic representation: stdout followed by stderr.
    fn combined(&self) -> String {
        let mut text = self.stdout.clone();
        text.push_str(&self.stderr);
        text
    }

    fn truncated(&self) -> bool {
        self.stdout_truncated || self.stderr_truncated
    }

    fn append_to_error(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "; stdout: ")?;
        Self::append_stream(f, &self.stdout, self.stdout_truncated, self.stdout_omitted)?;
        write!(f, "; stderr: ")?;
        Self::append_stream(f, &self.stderr, self.stderr_truncated, self.stderr_omitted)
    }

    fn append_stream(
        f: &mut std::fmt::Formatter<'_>,
        text: &str,
        truncated: bool,
        omitted: u64,
    ) -> std::fmt::Result {
        if text.is_empty() {
            write!(f, "<empty>")?;
        } else {
            write!(f, "{text}")?;
        }
        if truncated {
            write!(f, " [truncated; {omitted} bytes omitted]")?;
        }
        Ok(())
    }
}

/// Why a diagnostic subprocess did not produce a usable result. Kept
/// structured until the collector boundary so callers can distinguish
/// spawn, nonzero exit, timeout, capture/reader failure, cleanup failure
/// and truncation instead of collapsing them into a string early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolErrorKind {
    Spawn,
    Wait,
    Timeout,
    ExitStatus,
    Capture,
    Terminate,
    Truncated,
}

#[derive(Debug)]
struct ToolError {
    program: String,
    args: Vec<String>,
    kind: ToolErrorKind,
    status: Option<ExitStatus>,
    timeout_secs: Option<u64>,
    output: Box<ToolOutput>,
    detail: Option<String>,
}

impl ToolError {
    fn new(program: &str, args: &[&str], kind: ToolErrorKind) -> Self {
        ToolError {
            program: program.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            kind,
            status: None,
            timeout_secs: None,
            output: Box::default(),
            detail: None,
        }
    }

    fn invocation(&self) -> String {
        if self.args.is_empty() {
            format!("`{}`", self.program)
        } else {
            format!("`{} {}`", self.program, self.args.join(" "))
        }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            ToolErrorKind::Spawn => write!(
                f,
                "`{}` could not be run: {}",
                self.program,
                self.detail.as_deref().unwrap_or("unknown error")
            )?,
            ToolErrorKind::Wait => write!(
                f,
                "`{}` wait failed: {}",
                self.program,
                self.detail.as_deref().unwrap_or("unknown error")
            )?,
            ToolErrorKind::Timeout => {
                write!(
                    f,
                    "{} did not answer within {}s (killed)",
                    self.invocation(),
                    self.timeout_secs.unwrap_or(0)
                )?;
                if let Some(status) = self.status {
                    write!(f, ", {status}")?;
                }
                if let Some(detail) = &self.detail {
                    write!(f, "; {detail}")?;
                }
            }
            ToolErrorKind::ExitStatus => {
                let status = self
                    .status
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "unknown exit status".to_string());
                write!(f, "{} failed: {status}", self.invocation())?;
                if let Some(detail) = &self.detail {
                    write!(f, "; {detail}")?;
                }
            }
            ToolErrorKind::Capture => write!(
                f,
                "{} output could not be read: {}",
                self.invocation(),
                self.detail.as_deref().unwrap_or("unknown error")
            )?,
            ToolErrorKind::Terminate => {
                if let Some(secs) = self.timeout_secs {
                    write!(
                        f,
                        "{} did not answer within {secs}s; termination failed",
                        self.invocation()
                    )?;
                } else {
                    write!(f, "{} termination failed", self.invocation())?;
                }
                if let Some(detail) = &self.detail {
                    write!(f, ": {detail}")?;
                }
            }
            ToolErrorKind::Truncated => write!(
                f,
                "{} output exceeded the {TOOL_CAPTURE_LIMIT} byte per-stream capture limit",
                self.invocation()
            )?,
        }
        if matches!(
            self.kind,
            ToolErrorKind::Timeout
                | ToolErrorKind::ExitStatus
                | ToolErrorKind::Capture
                | ToolErrorKind::Terminate
                | ToolErrorKind::Truncated
        ) {
            self.output.append_to_error(f)?;
        }
        Ok(())
    }
}

/// One drained pipe. Reading is done only after `poll(2)` reports the
/// descriptor ready, so a blocking pipe read cannot stall the parent.
struct PipeCapture<R> {
    reader: Option<R>,
    fd: RawFd,
    bytes: Vec<u8>,
    omitted: u64,
    error: Option<String>,
}

impl<R: Read + AsRawFd> PipeCapture<R> {
    fn new(reader: R) -> Self {
        let fd = reader.as_raw_fd();
        PipeCapture {
            reader: Some(reader),
            fd,
            bytes: Vec::new(),
            omitted: 0,
            error: None,
        }
    }

    fn active_fd(&self) -> Option<RawFd> {
        self.reader.as_ref().map(|_| self.fd)
    }

    fn capture(&mut self, chunk: &[u8]) {
        let room = TOOL_CAPTURE_LIMIT.saturating_sub(self.bytes.len());
        let keep = room.min(chunk.len());
        self.bytes.extend_from_slice(&chunk[..keep]);
        self.omitted = self.omitted.saturating_add((chunk.len() - keep) as u64);
    }

    fn read_once(&mut self, stream_name: &str) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let mut buf = [0u8; TOOL_READ_CHUNK];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    // EOF (including a stream the child closed early):
                    // drop the read end so the descriptor is closed.
                    self.reader = None;
                    break;
                }
                Ok(n) => {
                    self.capture(&buf[..n]);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    self.error = Some(format!("{stream_name} read failed: {e}"));
                    self.reader = None;
                    break;
                }
            }
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

fn poll_pipes(
    out_fd: Option<RawFd>,
    err_fd: Option<RawFd>,
    timeout: Duration,
) -> Result<(bool, bool), String> {
    if out_fd.is_none() && err_fd.is_none() {
        std::thread::sleep(timeout);
        return Ok((false, false));
    }
    let mut fds = [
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
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    // SAFETY: `fds` is a valid two-element pollfd array; `ms` is a
    // non-negative bounded timeout.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Ok((false, false));
        }
        return Err(format!("poll on child pipes failed: {e}"));
    }
    if fds[0].revents & libc::POLLNVAL != 0 {
        return Err("stdout pipe descriptor is invalid".to_string());
    }
    if fds[1].revents & libc::POLLNVAL != 0 {
        return Err("stderr pipe descriptor is invalid".to_string());
    }
    Ok((fds[0].revents != 0, fds[1].revents != 0))
}

fn drain_pipes<R1, R2>(
    out: &mut PipeCapture<R1>,
    err: &mut PipeCapture<R2>,
    grace: Duration,
) -> Option<String>
where
    R1: Read + AsRawFd,
    R2: Read + AsRawFd,
{
    let deadline = Instant::now() + grace;
    loop {
        if let Some(e) = out.error.clone().or_else(|| err.error.clone()) {
            return Some(e);
        }
        let out_fd = out.active_fd();
        let err_fd = err.active_fd();
        if out_fd.is_none() && err_fd.is_none() {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Some(format!(
                "pipes did not reach EOF within {}ms (stdout open: {}, stderr open: {})",
                grace.as_millis(),
                out_fd.is_some(),
                err_fd.is_some()
            ));
        }
        match poll_pipes(out_fd, err_fd, remaining.min(TOOL_POLL_SLICE)) {
            Ok((out_ready, err_ready)) => {
                if out_ready {
                    out.read_once("stdout");
                }
                if err_ready {
                    err.read_once("stderr");
                }
            }
            Err(e) => return Some(e),
        }
    }
}

fn output_from_pipes<R1, R2>(out: &PipeCapture<R1>, err: &PipeCapture<R2>) -> ToolOutput
where
    R1: Read + AsRawFd,
    R2: Read + AsRawFd,
{
    ToolOutput {
        stdout: out.text(),
        stderr: err.text(),
        stdout_truncated: out.omitted > 0,
        stderr_truncated: err.omitted > 0,
        stdout_omitted: out.omitted,
        stderr_omitted: err.omitted,
    }
}

struct CleanupOutcome {
    status: Option<ExitStatus>,
    problems: Vec<String>,
}

/// Kill the immediate child and reap it within a bounded grace period.
/// Never blocks indefinitely if the child cannot be signalled/reaped.
fn terminate_child(child: &mut Child) -> CleanupOutcome {
    let mut problems = Vec::new();
    match child.try_wait() {
        Ok(Some(status)) => {
            return CleanupOutcome {
                status: Some(status),
                problems,
            }
        }
        Ok(None) => {}
        Err(e) => problems.push(format!("could not check child status: {e}")),
    }
    let mut kill_failed = false;
    if let Err(e) = child.kill() {
        // Race: the child may have exited between try_wait and kill.
        match child.try_wait() {
            Ok(Some(status)) => {
                return CleanupOutcome {
                    status: Some(status),
                    problems,
                }
            }
            Ok(None) => {
                kill_failed = true;
                problems.push(format!("could not kill child: {e}"));
            }
            Err(wait_err) => {
                kill_failed = true;
                problems.push(format!(
                    "could not kill child: {e}; status check failed: {wait_err}"
                ));
            }
        }
    }
    let deadline = Instant::now() + TOOL_KILL_REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return CleanupOutcome {
                    status: Some(status),
                    problems,
                }
            }
            Ok(None) => {
                if kill_failed || Instant::now() >= deadline {
                    problems.push(format!(
                        "child {} was not reaped within {}ms after termination",
                        child.id(),
                        TOOL_KILL_REAP_GRACE.as_millis()
                    ));
                    return CleanupOutcome {
                        status: None,
                        problems,
                    };
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                problems.push(format!("could not reap child: {e}"));
                return CleanupOutcome {
                    status: None,
                    problems,
                };
            }
        }
    }
}

#[derive(Debug)]
struct CapturedTool {
    #[allow(dead_code)]
    status: ExitStatus,
    output: ToolOutput,
}

/// Shared diagnostic subprocess runner: concurrently drains piped stdout
/// and stderr while the child runs, bounds captured bytes per stream,
/// enforces an optional monotonic deadline, kills+reaps on timeout or
/// capture failure, and validates `ExitStatus::success()`.
fn run_tool_capture(
    program: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<CapturedTool, ToolError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        let mut err = ToolError::new(program, args, ToolErrorKind::Spawn);
        err.detail = Some(e.to_string());
        err
    })?;
    let Some(stdout) = child.stdout.take() else {
        let cleanup = terminate_child(&mut child);
        let mut err = ToolError::new(program, args, ToolErrorKind::Capture);
        err.status = cleanup.status;
        let mut detail = "stdout pipe was not available after spawn".to_string();
        if !cleanup.problems.is_empty() {
            detail.push_str("; ");
            detail.push_str(&cleanup.problems.join("; "));
        }
        err.detail = Some(detail);
        return Err(err);
    };
    let Some(stderr) = child.stderr.take() else {
        let cleanup = terminate_child(&mut child);
        let mut err = ToolError::new(program, args, ToolErrorKind::Capture);
        err.status = cleanup.status;
        let mut detail = "stderr pipe was not available after spawn".to_string();
        if !cleanup.problems.is_empty() {
            detail.push_str("; ");
            detail.push_str(&cleanup.problems.join("; "));
        }
        err.detail = Some(detail);
        return Err(err);
    };

    let deadline = timeout.map(|t| Instant::now() + t);
    let timeout_secs = timeout.map(|t| t.as_secs());
    let mut out_pipe = PipeCapture::new(stdout);
    let mut err_pipe = PipeCapture::new(stderr);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let cleanup = terminate_child(&mut child);
                let drain_error = drain_pipes(&mut out_pipe, &mut err_pipe, TOOL_DRAIN_GRACE);
                let mut err = ToolError::new(program, args, ToolErrorKind::Wait);
                err.status = cleanup.status;
                err.output = Box::new(output_from_pipes(&out_pipe, &err_pipe));
                let mut details = vec![e.to_string()];
                details.extend(cleanup.problems);
                if let Some(d) = drain_error {
                    details.push(d);
                }
                err.detail = Some(details.join("; "));
                return Err(err);
            }
        }
        if out_pipe.error.is_some() || err_pipe.error.is_some() {
            let reader_error = out_pipe
                .error
                .clone()
                .or_else(|| err_pipe.error.clone())
                .unwrap_or_default();
            let cleanup = terminate_child(&mut child);
            let drain_error = drain_pipes(&mut out_pipe, &mut err_pipe, TOOL_DRAIN_GRACE);
            let mut err = ToolError::new(program, args, ToolErrorKind::Capture);
            err.status = cleanup.status;
            err.output = Box::new(output_from_pipes(&out_pipe, &err_pipe));
            let mut details = vec![reader_error];
            details.extend(cleanup.problems);
            if let Some(d) = drain_error {
                details.push(d);
            }
            err.detail = Some(details.join("; "));
            return Err(err);
        }
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                let cleanup = terminate_child(&mut child);
                let drain_error = drain_pipes(&mut out_pipe, &mut err_pipe, TOOL_DRAIN_GRACE);
                let mut err = if cleanup.problems.is_empty() {
                    ToolError::new(program, args, ToolErrorKind::Timeout)
                } else {
                    let mut e = ToolError::new(program, args, ToolErrorKind::Terminate);
                    e.detail = Some(cleanup.problems.join("; "));
                    e
                };
                if let Some(d) = drain_error {
                    match &mut err.detail {
                        Some(existing) => {
                            existing.push_str("; ");
                            existing.push_str(&d);
                        }
                        None => err.detail = Some(d),
                    }
                }
                err.timeout_secs = timeout_secs;
                err.status = cleanup.status;
                err.output = Box::new(output_from_pipes(&out_pipe, &err_pipe));
                return Err(err);
            }
        }
        let mut slice = TOOL_POLL_SLICE;
        if let Some(dl) = deadline {
            let left = dl.saturating_duration_since(Instant::now());
            if left.is_zero() {
                continue;
            }
            slice = slice.min(left);
        }
        let out_fd = out_pipe.active_fd();
        let err_fd = err_pipe.active_fd();
        match poll_pipes(out_fd, err_fd, slice) {
            Ok((out_ready, err_ready)) => {
                if out_ready {
                    out_pipe.read_once("stdout");
                }
                if err_ready {
                    err_pipe.read_once("stderr");
                }
            }
            Err(e) => {
                let cleanup = terminate_child(&mut child);
                let drain_error = drain_pipes(&mut out_pipe, &mut err_pipe, TOOL_DRAIN_GRACE);
                let mut err = ToolError::new(program, args, ToolErrorKind::Capture);
                err.status = cleanup.status;
                err.output = Box::new(output_from_pipes(&out_pipe, &err_pipe));
                let mut details = vec![e];
                details.extend(cleanup.problems);
                if let Some(d) = drain_error {
                    details.push(d);
                }
                err.detail = Some(details.join("; "));
                return Err(err);
            }
        }
    };

    let drain_error = drain_pipes(&mut out_pipe, &mut err_pipe, TOOL_DRAIN_GRACE);
    let output = output_from_pipes(&out_pipe, &err_pipe);
    if !status.success() {
        let mut err = ToolError::new(program, args, ToolErrorKind::ExitStatus);
        err.status = Some(status);
        err.output = Box::new(output);
        err.detail = drain_error;
        return Err(err);
    }
    if let Some(d) = drain_error {
        let mut err = ToolError::new(program, args, ToolErrorKind::Capture);
        err.status = Some(status);
        err.output = Box::new(output);
        err.detail = Some(d);
        return Err(err);
    }
    if output.truncated() {
        let mut err = ToolError::new(program, args, ToolErrorKind::Truncated);
        err.status = Some(status);
        err.output = Box::new(output);
        return Err(err);
    }
    Ok(CapturedTool { status, output })
}

/// Run a read-only reporting tool and return its combined output
/// (stdout then stderr). A spawn failure, nonzero exit status, timeout,
/// capture failure or truncated output is an error; only a successful
/// command returns `Ok` (including a successful empty result). The
/// tri-state distinction for empty output still lives with the caller.
fn run_tool(program: &str, args: &[&str]) -> Result<String, ToolError> {
    run_tool_capture(program, args, None).map(|captured| captured.output.combined())
}

/// `run_tool` with an explicit monotonic deadline. A hung reporting tool
/// is killed and reaped; readers are poll-driven on the calling thread,
/// so there are no background reader threads to leak and no pipe-buffer
/// deadlock while the child runs.
fn run_tool_bounded(program: &str, args: &[&str], secs: u64) -> Result<String, ToolError> {
    run_tool_capture(program, args, Some(Duration::from_secs(secs)))
        .map(|captured| captured.output.combined())
}

/// Redact a MAC-shaped token through the project's engine (identity
/// when redaction is off). The whole value goes through — the redactor
/// tokenizes on its own patterns.
fn redact(s: &str) -> String {
    asha_core::redaction::redact(s)
}

/// Parse `bluetoothctl show`'s flat property block. Read-only
/// (bluetoothctl show performs no state change; it is the reporting
/// shape every field guide uses).
fn parse_bluetoothctl_show(text: &str) -> BTreeMap<String, String> {
    // bluetoothctl's block: the first line is `Controller <MAC>`
    // (no colon after the label — the MAC itself carries colons);
    // every subsequent line is `\tLabel: value`. Split on the FIRST
    // colon only when the part before it has no interior space-with-
    // hex pattern; simplest correct rule: a line whose pre-colon part
    // contains a space AND matches the Controller header shape keys
    // on the first WORD and keeps the rest as the value.
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.is_empty() {
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            let kt = k.trim();
            if kt.contains(' ') {
                // e.g. `Controller 11` / `22:33:44:55:66` — the split
                // ate the MAC; reassemble: key = first word, value =
                // the rest of k + ":" + v.
                let mut parts = kt.splitn(2, ' ');
                let key = parts.next().unwrap_or_default().to_string();
                let rest = parts.next().unwrap_or_default().to_string();
                let value = if rest.is_empty() {
                    v.trim().to_string()
                } else {
                    format!("{rest}:{v}")
                };
                map.insert(key, value);
            } else {
                map.insert(kt.to_string(), v.trim().to_string());
            }
        }
    }
    map
}

/// One entry of the on-disk recovery-history mirror (T2): the
/// manager's RecoveryTimeline writes this shape newest-first after
/// every [TIMELINE] event. Lenient parse: a missing/corrupt file is
/// an honest Err, never a fabricated value.
#[derive(serde::Deserialize)]
struct HistoryEntry {
    #[allow(dead_code)]
    elapsed_s: f64,
    event: String,
    #[allow(dead_code)]
    mac: String,
    #[allow(dead_code)]
    generation: u64,
    attempt: Option<u32>,
    #[allow(dead_code)]
    delay_s: Option<f64>,
    #[allow(dead_code)]
    recovery_so_far_s: Option<f64>,
    source: String,
    #[serde(default)]
    note: String,
}

mod collect;
mod runtime;

use collect::{collect_asha, collect_audio, collect_bluetooth, collect_system};
use runtime::{collect_runtime, load_diagnostic_resolver};

#[cfg(test)]
use runtime::{
    load_diagnostic_resolver_with, parse_status_detail_response, query_sink_status_detail_at,
    read_recovery_history, resolve_control_socket, resolve_history_path, DetailParse, EnvRef,
};

impl Diagnostics {
    /// Collect everything with the CLI map the binary parsed (so
    /// `--config` / `--lock-dir` / registry overrides are honoured by the
    /// diagnostic view exactly as by a normal run). Each section is
    /// INDEPENDENT: a failure in one collector never aborts the others.
    pub fn collect_with_cli(cli: &HashMap<String, Value>) -> Self {
        let resolver = load_diagnostic_resolver(cli);
        Diagnostics {
            system: collect_system(),
            bluetooth: collect_bluetooth(),
            audio: collect_audio(),
            asha: collect_asha(&resolver),
            runtime: collect_runtime(&resolver),
        }
    }

    /// Collect with an empty CLI map (environment + default config only).
    pub fn collect() -> Self {
        Self::collect_with_cli(&HashMap::new())
    }

    /// JSON output (machine-readable; every field carries its own
    /// unavailable-vs-value discrimination).
    pub fn to_json(&self) -> Value {
        let sec = |s: &Section| {
            s.iter()
                .map(|(k, v)| (k.clone(), v.to_json()))
                .collect::<serde_json::Map<String, Value>>()
        };
        json!({
            "diagnostics": {
                "system": sec(&self.system),
                "bluetooth": sec(&self.bluetooth),
                "audio": sec(&self.audio),
                "asha": sec(&self.asha),
                "runtime": sec(&self.runtime),
            }
        })
    }

    /// Human-readable terminal output.
    pub fn render(&self) -> String {
        let mut out = String::from("ASHA diagnostics (read-only; no state was changed)\n");
        let section = |out: &mut String, title: &str, s: &Section| {
            out.push_str(&format!("\n== {title} ==\n"));
            for (k, v) in s {
                out.push_str(&v.render(2));
                out.push_str(&format!("  [{}]\n", redact(k)));
            }
        };
        section(&mut out, "System", &self.system);
        section(&mut out, "Bluetooth", &self.bluetooth);
        section(&mut out, "Audio", &self.audio);
        section(&mut out, "ASHA", &self.asha);
        section(&mut out, "Runtime", &self.runtime);
        out
    }
}

#[cfg(test)]
mod tests;
