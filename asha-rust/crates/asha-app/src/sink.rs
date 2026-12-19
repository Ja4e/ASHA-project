// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA sink process manager — the port of `process/asha.py`'s
//! Production launch path.
//!
//! Behavior preserved from the Python implementation:
//!
//! * **Executable resolution** (`ASHA.TARGET_DIR` / `ASHA.TARGET_NAME`,
//!   `ASHA.EXECUTABLE_CANDIDATES` in order); `--auto-build` cloning and
//!   building the sink is a packaging-time concern recorded here as an
//!   explicit error diagnostic (the Rust application never shells out
//!   to a build system on the production path).
//! * **Wrapper normalization**: None/empty tokens are dropped
//!   (`ASHA.WRAPPER_CMD`, default `stdbuf -oL`); the command is
//!   `[wrapper…, exe, (--volume N)?, ASHA.ARGS…, ASHA.EXTRA_ARGS…]`
//!   with the volume tokens BEFORE the args so an explicit `--volume`
//!   in ARGS/EXTRA_ARGS keeps precedence.
//! * **pty launch** (`ASHA.USE_PTY`, default on): the sink expects a
//!   terminal for line-buffered output; a pipe is used when disabled.
//! * **Readiness wait**: scan combined stdout for
//!   `ASHA.STARTUP_READY_MARKER` within `ASHA.STARTUP_READY_TIMEOUT`
//!   (marker empty by default: no wait).
//! * **Death detection**: a reader thread watches the stream, publishes
//!   `[NEW]/[CHG]` device-state lines to the parse callback and
//!   signals termination.
//! * **Cleanup**: existing sink instances (`ASHA.CLEANUP_*`) are
//!   killed before launch; termination uses the process group
//!   (`ASHA.TERMINATE_SIGNAL`, default SIGTERM), then SIGKILL after
//!   `ASHA.TERMINATE_WAIT`, reaping every child.

use asha_core::poison::PoisonPolicy;
use std::io::Read;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use serde_json::Value;

use crate::logging::Logger;

mod launch;
mod lifecycle;
mod parser;
#[cfg(test)]
mod tests;

pub use launch::LaunchProfile;
pub use parser::{parse_line, parse_line_with, ParserMarkers, SinkLine};

struct PtyPair {
    master: std::fs::File,
    _slave_path: String,
}

/// Wire the sink child's stdio for the launch (extracted from
/// `start_gated`, T8): the PTY path (slave as stdout/stdin/stderr,
/// echo disabled, a cloned master for the manager's write side) or
/// the piped fallback. Behavior identical to the inlined block —
/// same open_pty call, same fallbacks, same order; returns the
/// master handle pair for the caller's reader/writer loops.
fn wire_sink_stdio(
    command: &mut Command,
    use_pty: bool,
) -> (Option<std::fs::File>, Option<std::fs::File>) {
    let mut pty_master = None;
    let mut pty_master_write = None;
    if use_pty {
        match open_pty() {
            Ok(pair) => {
                let slave = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&pair._slave_path)
                    .ok();
                if let Some(slave) = slave {
                    let out = slave.try_clone().ok();
                    command.stdout(out.map(Stdio::from).unwrap_or(Stdio::inherit()));
                    // The sink's stdin is the pty slave; a dup of
                    // the master is the manager's write side. Echo
                    // is disabled on the slave so commands are not
                    // mirrored back into the output stream.
                    if let Ok(slave_stdin) = slave.try_clone() {
                        command.stdin(Stdio::from(slave_stdin));
                    }
                    let fd = slave.as_raw_fd();
                    // SAFETY: the slave guard is alive (valid fd);
                    // termios is a POD C struct valid at all zero;
                    // tcgetattr only WRITES it and tcsetattr READS
                    // the same local; codes checked.
                    unsafe {
                        let mut t: libc::termios = std::mem::zeroed();
                        if libc::tcgetattr(fd, &mut t) == 0 {
                            t.c_lflag &= !libc::ECHO;
                            libc::tcsetattr(fd, libc::TCSANOW, &t);
                        }
                    }
                    command.stderr(Stdio::from(slave));
                    pty_master_write = pair.master.try_clone().ok();
                    pty_master = Some(pair.master);
                } else {
                    command.stdout(Stdio::piped()).stderr(Stdio::piped());
                }
            }
            Err(_) => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            }
        }
    } else {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    (pty_master, pty_master_write)
}

fn open_pty() -> std::io::Result<PtyPair> {
    // Posix_openpt/grantpt/unlockpt + the slave fd passed to the child
    // As stdio (the Python pty.openpty contract).
    // SAFETY: the three pty calls run in the documented order on a
    // fresh fd (openpt -> grantpt -> unlockpt; grantpt/unlockpt
    // REQUIRE the fd of a master pty returned by posix_openpt — the
    // fd < 0 test gates that). No memory is borrowed; the fd is
    // closed on every failure branch and converted to an owned File
    // on success (from_raw_fd hands ownership to the guard).
    // SAFETY: openpt -> grantpt -> unlockpt in the documented order
    // on a fresh fd (grantpt/unlockpt REQUIRE a posix_openpt master
    // fd — gated by the fd<0 test); no memory borrowed; the fd is
    // closed on failure and owned by the File guard on success.
    let master = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if libc::grantpt(fd) != 0 || libc::unlockpt(fd) != 0 {
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            return Err(e);
        }
        std::fs::File::from_raw_fd(fd)
    };
    // SAFETY: master's guard alive (valid fd); ptsname_r WRITES at
    // most buf.len() bytes into the 128-byte Vec (pointer derived
    // from the same borrow) and NUL-terminates on success — the
    // end-search below relies on it; return code checked.
    let name = unsafe {
        let mut buf = vec![0u8; 128];
        let p = libc::ptsname_r(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len());
        if p != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).to_string()
    };
    Ok(PtyPair {
        master,
        _slave_path: name,
    })
}

/// Map a raw sink output line onto a logger level by its own level
/// Tag (the sink prints `[ERROR] …` / `[WARNING] …` / `[DEBUG] …`
/// Prefixes; anything else is informational). Pure: the forwarding
/// Below applies it, the tests pin it.
pub fn sink_line_level(line: &str) -> u8 {
    let trimmed = line.trim_start();
    if trimmed.starts_with("[ERROR]") || trimmed.starts_with("[ERR]") {
        crate::logging::ERROR
    } else if trimmed.starts_with("[WARNING]") || trimmed.starts_with("[WARN]") {
        crate::logging::WARN
    } else if trimmed.starts_with("[DEBUG]") {
        crate::logging::DEBUG
    } else {
        crate::logging::INFO
    }
}

/// The sink's per-second ring statistics line (the `Ring Occupancy:`
/// contract): a per-second heartbeat, not an operational event — the
/// manager parses it separately (`ring.rs`); mirroring it into the
/// log at INFO floods one line per streaming second. Recognized by
/// shape (never regex-compiled; the parser owns the exact contract).
pub fn is_ring_stats_line(line: &str) -> bool {
    line.starts_with("Ring Occupancy: ")
}

/// Forward one raw sink line into the application logger under the
/// `[SINK-OUTPUT]` tag. Cleanup (logging-only): the sink's own
/// `[LEVEL]` tag is stripped (the forwarder's level column already
/// says it — the mirror used to read `[INFO] [SINK-OUTPUT] [INFO]
/// [BT-STARTUP] …`), blank lines are dropped, and the per-second ring
/// statistics heartbeat goes to DEBUG (the ring parser consumes it
/// BEFORE this function is ever called; the mirror is diagnostics,
/// not the transport). The text is forwarded verbatim otherwise —
/// never truncated mid-tag.
pub fn forward_sink_output_line(line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return; // the sink's blank separators carry no diagnostics
    }
    let logger = Logger::new("SINK-OUTPUT");
    let mut text = trimmed;
    for tag in [
        "[ERROR]",
        "[ERR]",
        "[WARNING]",
        "[WARN]",
        "[DEBUG]",
        "[INFO]",
    ] {
        if let Some(rest) = text.strip_prefix(tag) {
            text = rest.trim_start();
            break;
        }
    }
    if is_ring_stats_line(text) {
        logger.debug(text);
        return;
    }
    let level = sink_line_level(line);
    if level == crate::logging::ERROR {
        logger.error(text);
    } else if level == crate::logging::WARN {
        logger.warn(text);
    } else if level == crate::logging::DEBUG {
        logger.debug(text);
    } else {
        logger.info(text);
    }
}

/// The raw-output forwarding cap: a run of output with NO newline
/// Longer than this is emitted as successive split lines (marked with
/// An explicit continuation tag) so a runaway producer can never grow
/// The reader's buffer without bound.
const SINK_OUTPUT_LINE_CAP: usize = 16 * 1024;

/// Forward the trailing partial line (no newline yet) at stream end —
/// The process's last words are real output, not garbage to drop.
fn forward_trailing_partial(buf: &mut Vec<u8>) {
    if !buf.is_empty() {
        let text = String::from_utf8_lossy(buf);
        forward_sink_output_line(text.trim_end_matches(['\r', '\n']));
        buf.clear();
    }
}

/// Emit the head of an over-long newline-less run and drop it from
/// The buffer (the continuation tag marks the split). Called only
/// When the cap is exceeded, so parsing of normal lines is untouched.
fn forward_oversize_head(buf: &mut Vec<u8>) {
    while buf.len() > SINK_OUTPUT_LINE_CAP {
        let head: Vec<u8> = buf.drain(..SINK_OUTPUT_LINE_CAP).collect();
        let text = String::from_utf8_lossy(&head);
        forward_sink_output_line(&text);
        forward_sink_output_line("(long sink line split; continuation follows)");
    }
}

/// The write side of the sink's stdin: the pty master (the sink's
/// Stdin is the pty slave) or the piped stdin handle. The manager's
/// Volume sync (`VOLUME <i8>`) travels on it.
enum SinkCommandChannel {
    Pty(std::fs::File),
    Pipe(std::process::ChildStdin),
}

impl SinkCommandChannel {
    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        use std::io::Write;
        let w: &mut dyn Write = match self {
            Self::Pty(f) => f,
            Self::Pipe(p) => p,
        };
        w.write_all(line.as_bytes())?;
        w.write_all(b"\n")?;
        w.flush()
    }
}

/// The reader's callback decision for one sink session. A process that
/// dies during the readiness wait is a FAILED START, not a live session
/// death: the reader waits for the start path to decide whether callbacks
/// are armed (readiness succeeded) or suppressed (startup failed). This
/// closes the race where an immediately-exiting child would otherwise
/// fire `on_death` for a session that was never returned to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallbackState {
    Pending,
    Armed,
    Suppressed,
}

#[derive(Debug)]
struct CallbackGate {
    state: Mutex<CallbackState>,
    cv: Condvar,
}

impl CallbackGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(CallbackState::Pending),
            cv: Condvar::new(),
        }
    }

    fn arm(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *state == CallbackState::Pending {
            *state = CallbackState::Armed;
            self.cv.notify_all();
        }
    }

    fn suppress(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *state = CallbackState::Suppressed;
        self.cv.notify_all();
    }

    /// True only when the start path explicitly armed callbacks; a
    /// suppressed failed start returns false and the reader emits nothing.
    fn wait_for_decision(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match *state {
                CallbackState::Armed => return true,
                CallbackState::Suppressed => return false,
                CallbackState::Pending => {
                    state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

/// One running sink session.
pub struct SinkProcess {
    child: Mutex<Option<Child>>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The stderr-forwarding helper for the piped fallback. Joined on
    /// every teardown path so a failed launch cannot leak a reader.
    stderr_helper: Mutex<Option<std::thread::JoinHandle<()>>>,
    callbacks: Arc<CallbackGate>,
    /// The pty master is moved into the reader thread (held open for
    /// The session's lifetime; dropping it would hang up the slave).
    #[allow(dead_code)]
    pty_master: Option<std::fs::File>,
    /// The command channel (None when neither pty nor pipe is
    /// Writable — commands are then simply dropped).
    commands: Mutex<Option<SinkCommandChannel>>,
    dead: Arc<AtomicBool>,
    pub pid: u32,
    /// The executable this session runs (Stage D: the preserve
    /// policy applies ONLY to the Rust sink, never the C++ one).
    pub exe_name: String,
    /// The kernel's process handle : one bounded `poll`
    /// Observes the exit that the 200 ms death polls used to slice.
    /// `None` only on kernels without pidfds (<5.3) — the legacy
    /// Death poll is the documented fallback there.
    pidfd: Option<asha_core::pidfd::Pidfd>,
}

#[cfg(test)]
thread_local! {
    static FAIL_STDERR_HELPER_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_READER_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn_stderr_helper<F>(name: &str, role: &str, f: F) -> Option<std::thread::JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    #[cfg(test)]
    if FAIL_STDERR_HELPER_SPAWN.with(|flag| flag.replace(false)) {
        tracing::error!("[WORKER-SPAWN-FAIL] {name}: injected test spawn failure");
        return None;
    }
    asha_core::worker::spawn_worker_or_log(name, role, f)
}

fn spawn_sink_reader<F>(f: F) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    #[cfg(test)]
    if FAIL_READER_SPAWN.with(|flag| flag.replace(false)) {
        return Err(std::io::Error::other(
            "injected asha-sink-stream spawn failure",
        ));
    }
    std::thread::Builder::new()
        .name("asha-sink-stream".to_string())
        .spawn(f)
}

impl SinkProcess {
    pub fn is_running(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    /// Send one stdin command line to the sink (fire-and-forget; a
    /// Dead channel logs and is forgotten — the next session gets a
    /// Fresh one).
    pub fn send_command(&self, line: &str) -> bool {
        let mut guard = self.commands.lock_recover();
        match guard.as_mut() {
            Some(ch) => match ch.write_line(line) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("[SINK-LIFECYCLE] sink command {line:?} failed: {e}");
                    *guard = None;
                    false
                }
            },
            None => false,
        }
    }
}

/// The manager (one live session at a time, exactly the Python's
/// Single-session model).
pub struct AshaProcessManager {
    pub launch: LaunchProfile,
    /// The live session (the VOLUME sync writes to it; None between
    /// Sessions). A dead session is skipped by the is_running check.
    current: std::sync::Mutex<Option<std::sync::Arc<SinkProcess>>>,
    target_dir: String,
    target_name: String,
    executable_candidates: Vec<String>,
    ready_marker: String,
    ready_timeout: f64,
    terminate_wait: f64,
    terminate_signal: i32,
    /// ASHA.SHUTDOWN_SIGNAL (SIGINT): the graceful phase's signal,
    /// Sent first on every stop.
    shutdown_signal: i32,
    /// ASHA.SHUTDOWN_GRACE_TIMEOUT (5.0): the graceful phase's bound.
    shutdown_grace_timeout: f64,
    /// ASHA.FORCE_KILL_SIGNAL (SIGKILL): the last-resort signal.
    force_kill_signal: i32,
    /// ASHA.KILL_POLL_INTERVAL (0.2): the LEGACY death-poll cadence,
    /// Used only on kernels without pidfds (<5.3). On pidfd kernels
    ///  Every bounded exit wait is a single `poll(2)` on the
    /// Kernel handle — this interval never runs.
    kill_poll_interval: f64,
    /// ASHA.STARTUP_DELAY (0.5): the fallback settle after spawn when
    /// No ready marker is configured.
    startup_delay: f64,
    /// ASHA.KILL_SETTLE_DELAY (1.0): the replacement-start pause after
    /// The old process cleanup completed.
    kill_settle_delay: f64,
    /// The last applied volume : the `--volume` value the
    /// Next spawn uses (None = the configured startup default).
    volume_override: Mutex<Option<i64>>,
    /// LOG.ZBUS_DEBUG , forwarded to the child as
    /// ASHA_LOG_ZBUS_DEBUG so the sink's bridge silences zbus's
    /// Per-message DEBUG chatter by default too.
    zbus_debug: bool,
    /// APP.TIMEOUT_QS: the output-watchdog budget after a ready event
    /// (asha_monitor.py:1726).
    timeout_qs: f64,
    /// REGEX.READY_PATTERN (compiled): the line that arms the watchdog.
    ready_re: Option<regex::Regex>,
    /// PARSER.STATE_MARKER / PAUSED_MARKER / STREAMING_MARKER /
    /// RING_MARKER: the sink-output parser markers (; the
    /// Registry defaults match the sink's output format).
    parser_markers: ParserMarkers,
    logger: Logger,
    session: Mutex<Option<Arc<SinkProcess>>>,
    /// Serializes the whole stop-then-spawn of [`Self::start_gated`]
    /// and the kill path's [`Self::stop_exclusive`]: without it, two
    /// concurrent starts (the recovery poll and the GUI Restart
    /// worker) could both observe "no session", both stop, and both
    /// spawn - the second store overwriting the first's Arc and
    /// ORPHANING the first process (nobody reaps it; it holds the
    /// PipeWire sink forever). A kill that suspends-then-stops under
    /// the same lock can no longer interleave with an in-flight
    /// respawn: either it lands before the spawn (the gate check
    /// aborts the respawn) or after (it stops the fresh session) -
    /// the poll never resurrects a session the user killed.
    start_lock: std::sync::Mutex<()>,
    shutdown: Arc<AtomicBool>,
}

/// Where [`AshaProcessManager::resolve_executable_detailed`] found the
/// Sink (startup diagnostics + the stale-TARGET_DIR warning).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionSource {
    /// The explicitly configured `ASHA.TARGET_DIR`.
    TargetDir,
    /// The directory of the running manager binary (the one-tree
    /// `target/<profile>/` layout).
    ExeDir,
    /// A `PATH` lookup of a candidate name.
    Path,
}

impl ResolutionSource {
    fn label(self) -> &'static str {
        match self {
            ResolutionSource::TargetDir => "ASHA.TARGET_DIR",
            ResolutionSource::ExeDir => "the manager's own directory",
            ResolutionSource::Path => "PATH",
        }
    }
}

pub struct SpawnEvents {
    /// Called for every parsed stream line (stream parser + ring
    /// Occupancy feeding).
    pub on_line: Arc<dyn Fn(&SinkLine) + Send + Sync>,
    /// Called once when the process exits.
    pub on_death: Arc<dyn Fn() + Send + Sync>,
    /// Called once when the output watchdog fires (TIMEOUT_QS expired
    /// After a ready event, `_on_session_timeout`); the reader exits
    /// WITHOUT the death path.
    pub on_timeout: Arc<dyn Fn() + Send + Sync>,
}

/// One parsed sink line against the output watchdog and the on_line
/// Consumer (stream_parser.py's event order): a READY_PATTERN line arms
/// The watchdog and produces no on_line event (the Python `ready` evt
/// Only starts the timer); the props-read marker disarms it the same
/// Way; a stream-state transition disarms it AND flows to the consumer;
/// Everything else just flows.
fn handle_sink_line(
    line: &str,
    ready_re: &Option<regex::Regex>,
    props_marker: &str,
    markers: &ParserMarkers,
    watchdog: &mut OutputWatchdog,
    on_line: &Arc<dyn Fn(&SinkLine) + Send + Sync>,
) {
    if line.trim().is_empty() {
        return;
    }
    if let Some(re) = ready_re {
        if re.is_match(line) {
            watchdog.arm(std::time::Instant::now());
            return;
        }
    }
    if !props_marker.is_empty() && line.contains(props_marker) {
        watchdog.disarm();
        return;
    }
    let parsed = parse_line_with(line, markers);
    if matches!(parsed, SinkLine::StreamState { .. }) {
        watchdog.disarm();
    }
    on_line(&parsed);
}

/// The output watchdog (`asha_monitor.py`'s TIMEOUT_QS reader logic):
/// Armed by a READY_PATTERN line (`deadline = now + timeout_qs`, set
/// ONCE — stats/ring lines do NOT re-arm it), disarmed by a
/// Stream-state transition or the STARTUP_READY_MARKER props-read line,
/// It fires when APP.TIMEOUT_QS seconds elapse after arming.
#[derive(Debug)]
pub struct OutputWatchdog {
    timeout_s: f64,
    armed_at: Option<std::time::Instant>,
}

impl OutputWatchdog {
    pub fn new(timeout_s: f64) -> Self {
        Self {
            timeout_s: timeout_s.max(0.0),
            armed_at: None,
        }
    }

    /// A READY_PATTERN line: `deadline = now + timeout_qs`.
    pub fn arm(&mut self, now: std::time::Instant) {
        self.armed_at = Some(now);
    }

    /// A state transition / props-read line.
    pub fn disarm(&mut self) {
        self.armed_at = None;
    }

    pub fn is_armed(&self) -> bool {
        self.armed_at.is_some()
    }

    /// `timer_started and now > deadline`.
    pub fn expired(&self, now: std::time::Instant) -> bool {
        self.armed_at
            .is_some_and(|t| now.duration_since(t).as_secs_f64() >= self.timeout_s)
    }

    /// The poll bound while armed (None when disarmed).
    pub fn remaining(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.armed_at.map(|t| {
            let elapsed = now.duration_since(t).as_secs_f64();
            std::time::Duration::from_secs_f64((self.timeout_s - elapsed).max(0.0))
        })
    }
}

impl AshaProcessManager {
    pub fn new(resolver: &asha_config::ConfigResolver, logger: Logger) -> Self {
        let get_str = |key: &str, default: &str| -> String {
            resolver
                .get(key, asha_config::TypeHint::Str, None, None, None)
                .as_str()
                .unwrap_or(default)
                .to_string()
        };
        let get_bool = |key: &str, default: bool| -> bool {
            resolver
                .get(key, asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(default)
        };
        let candidates = resolver
            .get(
                "ASHA.EXECUTABLE_CANDIDATES",
                asha_config::TypeHint::List,
                None,
                None,
                None,
            )
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| {
                // The native Rust sink is the primary
                // Production executable; the C++ binary remains a
                // Fallback candidate for deployments that only build
                // The legacy tree.
                vec![
                    "asha-sink-app".to_string(),
                    "asha_pipewire_sink".to_string(),
                    "asha".to_string(),
                ]
            });
        Self {
            current: std::sync::Mutex::new(None),
            launch: LaunchProfile::from_resolver(resolver),
            target_dir: get_str("ASHA.TARGET_DIR", ""),
            target_name: get_str("ASHA.TARGET_NAME", "asha_pipewire_sink"),
            executable_candidates: candidates,
            ready_marker: resolver
                .get(
                    "ASHA.STARTUP_READY_MARKER",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or_default()
                .to_string(),
            timeout_qs: resolver
                .get(
                    "APP.TIMEOUT_QS",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(30.0)
                .max(0.0),
            ready_re: regex::Regex::new(&get_str(
                "REGEX.READY_PATTERN",
                "(Connection Ready Callback Set|Properties read callback)",
            ))
            .ok(),
            parser_markers: {
                let get_marker = |key: &str, default: &str| {
                    resolver
                        .get(key, asha_config::TypeHint::Str, None, None, None)
                        .as_str()
                        .unwrap_or(default)
                        .to_string()
                };
                ParserMarkers {
                    state: get_marker("PARSER.STATE_MARKER", "on_change_state"),
                    paused: get_marker("PARSER.PAUSED_MARKER", "new: PAUSED"),
                    streaming: get_marker("PARSER.STREAMING_MARKER", "new: STREAMING"),
                    ring: get_marker("PARSER.RING_MARKER", "Occupancy"),
                }
            },
            ready_timeout: resolver
                .get(
                    "ASHA.STARTUP_READY_TIMEOUT",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(10.0),
            terminate_wait: resolver
                .get(
                    "ASHA.TERMINATE_WAIT",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(1.5),
            terminate_signal: signal_by_name(
                &get_str("ASHA.TERMINATE_SIGNAL", "SIGTERM"),
                libc::SIGTERM,
            ),
            // ASHA.SHUTDOWN_SIGNAL (SIGINT) + SHUTDOWN_GRACE_TIMEOUT
            // (2 s default): the Python's graceful nonpersistent-exit
            // phase — sent FIRST on every stop, before the terminate
            // chain. The Rust sink's teardown is sub-second; the bound
            // only matters for a WEDGED sink.
            shutdown_signal: signal_by_name(
                &get_str("ASHA.SHUTDOWN_SIGNAL", "SIGINT"),
                libc::SIGINT,
            ),
            shutdown_grace_timeout: resolver
                .get(
                    "ASHA.SHUTDOWN_GRACE_TIMEOUT",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(2.0)
                .max(0.0),
            // ASHA.FORCE_KILL_SIGNAL (SIGKILL): the last resort.
            force_kill_signal: signal_by_name(
                &get_str("ASHA.FORCE_KILL_SIGNAL", "SIGKILL"),
                libc::SIGKILL,
            ),
            // ASHA.KILL_POLL_INTERVAL (0.2): the death-poll cadence
            // Inside the bounded waits.
            kill_poll_interval: resolver
                .get(
                    "ASHA.KILL_POLL_INTERVAL",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(0.2)
                .clamp(0.005, 5.0),
            startup_delay: resolver
                .get(
                    "ASHA.STARTUP_DELAY",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(0.5)
                .clamp(0.0, 60.0),
            kill_settle_delay: resolver
                .get(
                    "ASHA.KILL_SETTLE_DELAY",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(1.0)
                .clamp(0.0, 60.0),
            logger,
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: get_bool("LOG.ZBUS_DEBUG", false),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The configured startup volume: `ASHA.SINK_VOLUME` when
    /// `ASHA.STARTUP_VOLUME_ENABLED` is on, else None (a spawn passes
    /// No `--volume` at all). The last-applied volume override, when
    /// Set, takes precedence over this (see [`Self::set_volume_override`]).
    pub fn startup_volume(&self) -> Option<i64> {
        if self.launch.startup_volume_enabled {
            Some(self.launch.sink_volume)
        } else {
            None
        }
    }

    /// Record the last applied volume : the next spawn's
    /// `--volume` carries it instead of the configured startup
    /// Default — the launch-side twin of the stdin `VOLUME`
    /// Sync, so a mid-session respawn never falls back to the stale
    /// Startup value. `ASHA.STARTUP_VOLUME_ENABLED=false` keeps the
    /// None-seeded state: no volume is forced on a fresh session.
    pub fn set_volume_override(&self, v: Option<i64>) {
        *self.volume_override.lock_recover() = v;
    }

    /// The `--volume` the next spawn will carry (the override when
    /// Set, else the configured startup default).
    pub fn volume_override(&self) -> Option<i64> {
        let armed = *self.volume_override.lock_recover();
        armed.or_else(|| self.startup_volume())
    }

    /// Resolve the sink executable.
    ///
    /// Preference order (the Rust sink is the primary production
    /// Executable, the C++ sink the fallback):
    /// 1. in `ASHA.TARGET_DIR`: a `TARGET_NAME` that is NOT the legacy
    ///    default `asha_pipewire_sink` (an explicit choice), then each
    ///    `ASHA.EXECUTABLE_CANDIDATES` name in order (default:
    ///    `asha-sink-app`, `asha_pipewire_sink`, `asha`), then the legacy
    ///    `TARGET_DIR/asha_pipewire_sink`;
    /// 2. in the MANAGER'S OWN DIRECTORY (the one-tree build layout:
    ///    `cargo build` puts `asha-manager` and `asha-sink-app` into
    ///    the same `target/<profile>/` — the 2026-11-22 field run set
    ///    `ASHA.TARGET_DIR` at a stale extraction while the sink sat
    ///    next to the manager, and resolution failed on a directory
    ///    that was never searched), with the same name sequence;
    /// 3. the candidate names on `PATH`, in order.
    ///
    /// (Before only `TARGET_NAME` and the legacy name were tried
    /// In `TARGET_DIR`, so the Rust sink was never found there and a
    /// Directory holding both always yielded the C++ binary.)
    pub fn resolve_executable(&self) -> Option<String> {
        self.resolve_executable_detailed().map(|(exe, _)| exe)
    }

    /// [`Self::resolve_executable`] with the resolution source (the
    /// Caller's diagnostics + the TARGET_DIR-miss warning).
    pub fn resolve_executable_detailed(&self) -> Option<(String, ResolutionSource)> {
        if !self.target_dir.is_empty() {
            if let Some(p) = self.resolve_in_dir(std::path::Path::new(&self.target_dir)) {
                return Some((p, ResolutionSource::TargetDir));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if let Some(p) = self.resolve_in_dir(dir) {
                    return Some((p, ResolutionSource::ExeDir));
                }
            }
        }
        for name in &self.executable_candidates {
            if let Ok(found) = which(name) {
                return Some((found, ResolutionSource::Path));
            }
        }
        None
    }

    /// The candidate-name sequence for one search directory: an
    /// Explicit non-legacy `TARGET_NAME`, then the candidates, then
    /// The legacy C++ name.
    fn search_names(&self) -> Vec<&str> {
        const LEGACY: &str = "asha_pipewire_sink";
        let mut names: Vec<&str> = Vec::new();
        if !self.target_name.is_empty() && self.target_name != LEGACY {
            names.push(&self.target_name);
        }
        names.extend(self.executable_candidates.iter().map(String::as_str));
        // The legacy fallback goes last, unless a candidate already
        // Lists it (the default does — no duplicate in the logs).
        if !names.contains(&LEGACY) {
            names.push(LEGACY);
        }
        names
    }

    /// First matching candidate inside one directory.
    fn resolve_in_dir(&self, dir: &std::path::Path) -> Option<String> {
        for name in self.search_names() {
            let p = dir.join(name);
            if p.is_file() {
                return p.to_str().map(str::to_string);
            }
        }
        None
    }

    /// A stale-binary guard for the internal Rust sink. The sink
    /// Executable and this manager are two halves of ONE tree, built
    /// Together from the same commit; when the resolved sink lives in a
    /// Different source tree than the manager binary, the user is almost
    /// Always running a freshly built manager with an outdated sink — the
    /// 2026-11-20 19:17 hardware run: a phase-33 manager launched the
    /// PHASE-32 sink-app because ASHA.TARGET_DIR still pointed at the old
    /// Extraction, so the L2CAP flow-control fix never executed and the
    /// Same EINVAL reappeared.
    ///
    /// Both paths share the shape `<tree>/target/<profile>/<bin>`: the
    /// Tree root is the parent of the nearest `target` ancestor. Paths
    /// Without a `target` ancestor (a PATH install, /usr/bin, a custom
    /// Prefix) are silently accepted — only tree-vs-tree mismatches warn.
    fn warn_if_sink_tree_differs(sink_exe: &str, logger: &Logger) {
        let tree_of = |p: &str| -> Option<std::path::PathBuf> {
            let mut dir = std::path::Path::new(p).parent()?.to_path_buf();
            loop {
                if dir.file_name()?.to_str()? == "target" {
                    return dir.parent().map(std::path::Path::to_path_buf);
                }
                dir = dir.parent()?.to_path_buf();
            }
        };
        let manager_tree = std::env::current_exe()
            .ok()
            .and_then(|p| tree_of(&p.to_string_lossy()));
        if let (Some(sink_tree), Some(manager_tree)) = (tree_of(sink_exe), manager_tree) {
            if sink_tree != manager_tree {
                logger.warn(&format!(
                    "SINK BINARY FROM A DIFFERENT TREE: the sink is {} but this manager is {}; a \
                 stale sink binary re-introduces fixed bugs — rebuild both from one tree or \
                 point ASHA.TARGET_DIR at THIS tree's target directory",
                    sink_tree.display(),
                    manager_tree.display()
                ));
            }
        }
    }

    /// Launch a session. Returns None when the executable is missing
    /// Or the readiness wait fails (the Python contract: `start`
    /// Returning None, never raising into the caller).
    /// Send one command line to the LIVE sink session (the volume
    /// Sync). No-op between sessions or on a dead channel.
    pub fn send_command(&self, line: &str) -> bool {
        let session = self.current.lock_recover().clone();
        match session {
            Some(s) if s.is_running() => s.send_command(line),
            _ => false,
        }
    }

    pub fn start(&self, events: SpawnEvents) -> Option<Arc<SinkProcess>> {
        self.start_gated(&|| true, events)
    }
}

fn signal_by_name(name: &str, default: i32) -> i32 {
    match name.trim().to_ascii_uppercase().as_str() {
        "SIGINT" | "INT" => libc::SIGINT,
        "SIGTERM" | "TERM" => libc::SIGTERM,
        "SIGKILL" | "KILL" => libc::SIGKILL,
        "SIGHUP" | "HUP" => libc::SIGHUP,
        "SIGUSR1" => libc::SIGUSR1,
        "SIGUSR2" => libc::SIGUSR2,
        _ => default,
    }
}

fn which(name: &str) -> Result<String, ()> {
    if name.contains('/') {
        return if std::path::Path::new(name).is_file() {
            Ok(name.to_string())
        } else {
            Err(())
        };
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let p = std::path::Path::new(dir).join(name);
        if p.is_file() {
            return p.to_str().map(str::to_string).ok_or(());
        }
    }
    Err(())
}

#[allow(dead_code)]
fn _unused(_: &Value) {}
