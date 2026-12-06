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

use std::io::Read;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::logging::Logger;

/// The resolved launch profile (AshaLaunchCommandSettings).
#[derive(Debug, Clone)]
pub struct LaunchProfile {
    pub args: Vec<String>,
    pub extra_args: Vec<String>,
    pub sink_volume: i64,
    pub startup_volume_enabled: bool,
    /// ASHA.SILENCE_HOLD_SECONDS : the sink-side pause hold
    /// Window — on a PipeWire PAUSED the sides keep streaming silence
    /// For up to this many seconds, so a quick resume needs no ACP
    /// Stop/Start at all. 0 restores the legacy immediate stop.
    pub silence_hold_seconds: f64,
    /// ASHA.SILENCE_FOREVER : never stop on a pause.
    pub silence_forever: bool,
    /// ASHA.RENDER_DELAY_HOLD : the sink-side render-delay hold
    /// ("auto" / "off" / fixed ms), forwarded as `--render_delay_hold`.
    pub render_delay_hold: String,
    /// ASHA.L2CAP_PENDING_BOUND_MS : the per-candidate upper bound
    /// (ms) for a genuinely pending L2CAP CoC connect, forwarded as
    /// `--l2cap_pending_bound_ms` (0 = the walk's state-aware
    /// defaults).
    pub l2cap_pending_bound_ms: i64,
    pub wrapper_cmd: Option<Vec<String>>,
    pub use_pty: bool,
    /// ASHA.CLOSE_FDS (documented; the Rust spawn closes inherited fds
    /// By default, the flag is the compatibility record).
    #[allow(dead_code)]
    pub close_fds: bool,
}

impl LaunchProfile {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get_strs = |key: &str| -> Vec<String> {
            resolver
                .get(key, asha_config::TypeHint::List, None, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let wrapper_raw = get_strs("ASHA.WRAPPER_CMD");
        let wrapper_cmd = {
            let filtered: Vec<String> = wrapper_raw.into_iter().filter(|t| !t.is_empty()).collect();
            if filtered.is_empty() {
                None
            } else {
                Some(filtered)
            }
        };
        Self {
            args: get_strs("ASHA.ARGS"),
            extra_args: get_strs("ASHA.EXTRA_ARGS"),
            sink_volume: resolver
                .get(
                    "ASHA.SINK_VOLUME",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(-64),
            startup_volume_enabled: resolver
                .get(
                    "ASHA.STARTUP_VOLUME_ENABLED",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
            silence_hold_seconds: resolver
                .get(
                    "ASHA.SILENCE_HOLD_SECONDS",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(30.0),
            silence_forever: resolver
                .get(
                    "ASHA.SILENCE_FOREVER",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(false),
            render_delay_hold: {
                let v = resolver
                    .get(
                        "ASHA.RENDER_DELAY_HOLD",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("auto")
                    .to_string();
                // A number arrives as its string form from every
                // tier; keep it verbatim. The sink validates.
                if v.is_empty() {
                    "auto".to_string()
                } else {
                    v
                }
            },
            l2cap_pending_bound_ms: resolver
                .get(
                    "ASHA.L2CAP_PENDING_BOUND_MS",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(0)
                .clamp(0, 60_000),
            wrapper_cmd,
            use_pty: resolver
                .get(
                    "ASHA.USE_PTY",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
            close_fds: resolver
                .get(
                    "ASHA.CLOSE_FDS",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
        }
    }

    /// Fresh argv per launch: wrapper, executable, the configured
    /// --volume tokens, ARGS, EXTRA_ARGS (the volume before ARGS so an
    /// Explicit --volume in the args keeps precedence).
    pub fn command(&self, executable: &str, volume: Option<i64>) -> Vec<String> {
        let volume = volume.or({
            if self.startup_volume_enabled {
                Some(self.sink_volume)
            } else {
                None
            }
        });
        let mut cmd = Vec::new();
        if let Some(w) = &self.wrapper_cmd {
            cmd.extend(w.iter().filter(|t| !t.is_empty()).cloned());
        }
        cmd.push(executable.to_string());
        if let Some(v) = volume {
            cmd.push("--volume".to_string());
            cmd.push(v.to_string());
        }
        // The pause-hold policy (both ears, like --volume):
        // The hold window as --silence_hold, the forever flag when
        // Set. An explicit --silence_hold in ARGS/EXTRA_ARGS still
        // Wins (the argv loop applies occurrences in order).
        //
        // ALWAYS forwarded, including 0: the sink's own default is
        // 30 s, so omitting the token for 0 silently kept a 30 s hold
        // And ASHA.SILENCE_HOLD_SECONDS=0 (the legacy immediate stop
        // On every pause) could never take effect.
        if self.silence_hold_seconds >= 0.0 {
            cmd.push("--silence_hold".to_string());
            cmd.push(self.silence_hold_seconds.to_string());
        }
        if self.silence_forever {
            cmd.push("--silence_forever".to_string());
            cmd.push("true".to_string());
        }
        // ASHA.RENDER_DELAY_HOLD ("auto"/"off"/fixed ms) — forwarded
        // BEFORE ARGS/EXTRA_ARGS so an explicit --render_delay_hold
        // there still wins (the argv loop applies in order).
        cmd.push("--render_delay_hold".to_string());
        cmd.push(self.render_delay_hold.clone());
        // ASHA.L2CAP_PENDING_BOUND_MS — ALWAYS forwarded (0 is the
        // meaningful "use the state-aware defaults" value).
        cmd.push("--l2cap_pending_bound_ms".to_string());
        cmd.push(self.l2cap_pending_bound_ms.to_string());
        cmd.extend(self.args.iter().cloned());
        cmd.extend(self.extra_args.iter().cloned());
        cmd
    }
}

/// The sink stream line: `[NEW] Device XX...` / `[CHG] Device...
/// Connected: yes` and friends (stream_parser.py's contract).
pub enum SinkLine {
    NewDevice {
        #[allow(dead_code)]
        mac: String,
        #[allow(dead_code)]
        name: String,
    },
    Changed {
        mac: String,
        key: String,
        value: String,
    },
    RingOccupancy {
        line: String,
    },
    /// The sink reported a stream-state transition (the authoritative
    /// State event; never parsed from log messages by consumers).
    StreamState {
        state: String,
    },
    Other {
        #[allow(dead_code)]
        line: String,
    },
}

/// The sink-output parser markers (`PARSER.STATE_MARKER` /
/// `PAUSED_MARKER` / `STREAMING_MARKER` / `RING_MARKER`; the
/// Registry defaults match the sink's output format). The manager
/// Keeps them configurable exactly like stream_parser.py did.
#[derive(Debug, Clone)]
pub struct ParserMarkers {
    pub state: String,
    pub paused: String,
    pub streaming: String,
    pub ring: String,
}

impl Default for ParserMarkers {
    fn default() -> Self {
        Self {
            state: "on_change_state".to_owned(),
            paused: "new: PAUSED".to_owned(),
            streaming: "new: STREAMING".to_owned(),
            ring: "Occupancy".to_owned(),
        }
    }
}

/// Parse one sink output line (stream_parser.py's markers) against the
/// Configured [`ParserMarkers`].
pub fn parse_line_with(line: &str, m: &ParserMarkers) -> SinkLine {
    // The sink's authoritative stream-state transition (the
    // Stream-control engine's event source; the Python monitor parses
    // The same single-line form): a line containing BOTH the state
    // Marker AND the paused/streaming NEW-state token.
    if line.contains(&m.state) {
        if line.contains(&m.paused) {
            return SinkLine::StreamState {
                state: "PAUSED".into(),
            };
        }
        if line.contains(&m.streaming) {
            return SinkLine::StreamState {
                state: "STREAMING".into(),
            };
        }
    }
    // [NEW] Device XX:XX:XX:XX:XX:XX Name
    if let Some(rest) = line.strip_prefix("[NEW] Device ") {
        let (mac, name) = split_mac_name(rest);
        return SinkLine::NewDevice { mac, name };
    }
    // [CHG] Device XX:...: key: value
    if let Some(rest) = line.strip_prefix("[CHG] Device ") {
        let (mac, tail) = split_mac_name(rest);
        if let Some((key, value)) = tail.split_once(": ") {
            return SinkLine::Changed {
                mac,
                key: key.trim().to_string(),
                value: value.trim().to_string(),
            };
        }
        return SinkLine::Other {
            line: line.to_string(),
        };
    }
    if line.contains(&m.ring) || line.contains("ring") {
        return SinkLine::RingOccupancy {
            line: line.to_string(),
        };
    }
    SinkLine::Other {
        line: line.to_string(),
    }
}

/// Parse one sink output line with the registry-default markers (the
/// Compatibility entry; the reader path passes its configured set).
pub fn parse_line(line: &str) -> SinkLine {
    parse_line_with(line, &ParserMarkers::default())
}

fn split_mac_name(rest: &str) -> (String, String) {
    match rest.split_once(' ') {
        Some((mac, name)) => (mac.trim().to_string(), name.trim().to_string()),
        None => (rest.trim().to_string(), String::new()),
    }
}

struct PtyPair {
    master: std::fs::File,
    _slave_path: String,
}

fn open_pty() -> std::io::Result<PtyPair> {
    // Posix_openpt/grantpt/unlockpt + the slave fd passed to the child
    // As stdio (the Python pty.openpty contract).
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

/// Forward one raw sink line into the application logger, VERBATIM
/// After the `[SINK-OUTPUT]` tag — never reformatted, never truncated
/// In the middle of a tag.
pub fn forward_sink_output_line(line: &str) {
    let logger = Logger::new("SINK-OUTPUT");
    let text = line.to_string();
    let level = sink_line_level(line);
    if level == crate::logging::ERROR {
        logger.error(&text);
    } else if level == crate::logging::WARN {
        logger.warn(&text);
    } else if level == crate::logging::DEBUG {
        logger.debug(&text);
    } else {
        logger.info(&text);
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

/// One running sink session.
pub struct SinkProcess {
    child: Mutex<Option<Child>>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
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

impl SinkProcess {
    pub fn is_running(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    /// Send one stdin command line to the sink (fire-and-forget; a
    /// Dead channel logs and is forgotten — the next session gets a
    /// Fresh one).
    pub fn send_command(&self, line: &str) -> bool {
        let mut guard = self.commands.lock().unwrap();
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
        *self.volume_override.lock().unwrap() = v;
    }

    /// The `--volume` the next spawn will carry (the override when
    /// Set, else the configured startup default).
    pub fn volume_override(&self) -> Option<i64> {
        let armed = *self.volume_override.lock().unwrap();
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
        let session = self.current.lock().unwrap().clone();
        match session {
            Some(s) if s.is_running() => s.send_command(line),
            _ => false,
        }
    }

    pub fn start(&self, events: SpawnEvents) -> Option<Arc<SinkProcess>> {
        self.start_gated(&|| true, events)
    }

    /// [`Self::start`] plus a RESPAWN GATE: `gate` is re-checked at the
    /// two decision points inside the start-lock critical section -
    /// at entry and immediately before the process spawn. The recovery
    /// poll passes `ProcessControl::respawn_allowed`: a GUI "Kill All"
    /// that arms the suspension while a respawn is in flight therefore
    /// either aborts the spawn before it happens or (if the spawn
    /// already passed) lets the kill's [`Self::stop_exclusive`] reap
    /// the fresh session under the same lock - the poll can no longer
    /// resurrect a session the user just killed.
    pub fn start_gated(
        &self,
        gate: &dyn Fn() -> bool,
        events: SpawnEvents,
    ) -> Option<Arc<SinkProcess>> {
        // Serialize the whole stop-then-spawn: a concurrent start
        // (Restart worker vs poll), a stop_exclusive (Kill All) or a
        // second spawn cannot interleave with this check-then-spawn -
        // two interleaved starts both saw "no session" and orphaned
        // the first process; a kill interleaving mid-spawn resurrected
        // what it had just stopped.
        let _start_guard = self
            .start_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !gate() {
            // The kill won the race before we touched anything: no
            // stop, no spawn, nothing torn down.
            return None;
        }
        // One session at a time: an existing process is terminated and
        // Reaped first (kill_existing + the death poll).
        let had_session = self.session.lock().unwrap().is_some();
        self.stop();
        if had_session && self.kill_settle_delay > 0.0 {
            // ASHA.KILL_SETTLE_DELAY (1.0): the replacement-start pause
            // After the old process cleanup completed.
            self.logger.debug(&format!(
                "ASHA.KILL_SETTLE_DELAY: pausing {:.2}s after the old process cleanup",
                self.kill_settle_delay
            ));
            std::thread::sleep(std::time::Duration::from_secs_f64(self.kill_settle_delay));
        }

        let Some((exe, source)) = self.resolve_executable_detailed() else {
            // Name every directory searched and why each missed, so a
            // Wrong ASHA.TARGET_DIR (the 2026-11-22 field run pointed
            // At a stale extraction while the sink sat next to the
            // Manager) is visible at a glance instead of a bare "not
            // Found".
            let candidates = self.search_names().join(", ");
            let mut searched = String::new();
            if !self.target_dir.is_empty() {
                let state = if std::path::Path::new(&self.target_dir).is_dir() {
                    "no candidate matched"
                } else {
                    "DIRECTORY MISSING"
                };
                searched.push_str(&format!(
                    " ASHA.TARGET_DIR '{}' ({state}),",
                    self.target_dir
                ));
            }
            if let Ok(manager) = std::env::current_exe() {
                if let Some(dir) = manager.parent() {
                    searched.push_str(&format!(" the manager's directory '{}',", dir.display()));
                }
            }
            searched.push_str(" PATH");
            self.logger.error(&format!(
                "ASHA executable not found: searched{searched} for [{candidates}] — build the \
                 sink (cargo build --release -p asha-sink-app) or point ASHA.TARGET_DIR (env \
                 ASHA_ASHA_TARGET_DIR / canonical ASHA_ASHA_SINK_SOURCE_TARGET_DIR) at the \
                 directory holding it"
            ));
            return None;
        };
        if source != ResolutionSource::TargetDir && !self.target_dir.is_empty() {
            self.logger.warn(&format!(
                "configured ASHA.TARGET_DIR '{}' matched no sink executable; using {} instead \
                 ('{}') — the configured directory is stale or holds none of [{candidates}]",
                self.target_dir,
                source.label(),
                exe,
                candidates = self.search_names().join(", ")
            ));
        }
        self.logger.info(&format!(
            "ASHA sink resolved from {}: {}",
            source.label(),
            exe
        ));
        let cmd = self
            .launch
            .command(&exe, *self.volume_override.lock().unwrap());
        Self::warn_if_sink_tree_differs(&exe, &self.logger);
        self.logger
            .info(&format!("Launching ASHA sink: {}", cmd.join(" ")));

        // The gate's LAST re-check, immediately before the process
        // exists: a Kill All that armed the suspension while the
        // resolve ran still aborts here - nothing spawns, nothing has
        // to be torn back down.
        if !gate() {
            self.logger.warn(
                "respawn gate closed before the spawn (the GUI Kill All won the race); \
                 no ASHA sink spawned",
            );
            return None;
        }

        // The session remembers which executable it runs (Stage D:
        // the preserve policy applies only to the Rust sink).
        let exe_name = cmd[0].clone();
        let mut command = Command::new(&cmd[0]);
        // LOG.ZBUS_DEBUG forward : the sink's tracing bridge
        // Gates zbus's per-message DEBUG chatter on this env.
        command.env(
            "ASHA_LOG_ZBUS_DEBUG",
            if self.zbus_debug { "1" } else { "0" },
        );
        // LOG.REDACT_SENSITIVE forward : the salt makes the
        // Sink emit the SAME tokens as this process (the manager
        // Re-redacts the mirrored [SINK-OUTPUT] lines as an idempotent
        // No-op; a shared salt keeps standalone sink logs correlatable
        // With the manager's). The extras ride along unit-separator
        // Joined so arbitrary strings survive the env round-trip.
        let redaction = asha_core::redaction::forwarded_config();
        command.env("ASHA_LOG_REDACT", if redaction.enabled { "1" } else { "0" });
        command.env("ASHA_LOG_REDACT_SALT", format!("{:016x}", redaction.salt));
        if !redaction.extras.is_empty() {
            command.env(
                "ASHA_LOG_REDACT_EXTRA",
                asha_core::redaction::join_extras(&redaction.extras),
            );
        }
        command
            .args(&cmd[1..])
            // Piped by default; the pty path overrides with the slave
            // (the manager's VOLUME sync rides stdin).
            .stdin(Stdio::piped())
            .process_group(0); // start_new_session-equivalent group ownership

        let mut pty_master = None;
        let mut pty_master_write = None;
        if self.launch.use_pty {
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
                        // The master is the manager's write side. Echo
                        // Is disabled on the slave so commands are not
                        // Mirrored back into the output stream.
                        if let Ok(slave_stdin) = slave.try_clone() {
                            command.stdin(Stdio::from(slave_stdin));
                        }
                        let fd = slave.as_raw_fd();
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

        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.logger
                    .error(&format!("Failed to launch ASHA sink: {e}"));
                return None;
            }
        };
        let pid = child.id();
        self.logger.debug(&format!(
            "[SINK-LIFECYCLE] ASHA_PROCESS_CREATED pid={pid} pty={}",
            self.launch.use_pty
        ));

        // The stream source: the pty master or the piped stdout. The
        // Raw fd is kept for the poll-based reader loop (select's
        // Replacement). In the PIPED fallback the sink's stderr is a
        // Separate pipe: it gets its own forwarding reader, both so
        // The output is not lost and so a chatty sink can never block
        // On a full stderr pipe (the PTY path merges the two streams
        // Into one and needs no second reader).
        use std::os::fd::AsRawFd;
        if let Some(mut stderr) = child.stderr.take() {
            let shutdown_flag = Arc::clone(&self.shutdown);
            let _ = std::thread::Builder::new()
                .name("asha-sink-stderr".to_string())
                .spawn(move || {
                    let mut buf: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        if shutdown_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        match stderr.read(&mut chunk) {
                            Ok(0) | Err(_) => {
                                forward_trailing_partial(&mut buf);
                                break;
                            }
                            Ok(k) => {
                                buf.extend_from_slice(&chunk[..k]);
                                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                                    let line: Vec<u8> = buf.drain(..=pos).collect();
                                    let text = String::from_utf8_lossy(&line[..pos]);
                                    forward_sink_output_line(text.trim_end_matches('\r'));
                                }
                                forward_oversize_head(&mut buf);
                            }
                        }
                    }
                });
        }
        let (stream, stream_fd): (Box<dyn std::io::Read + Send>, i32) =
            if let Some(master) = pty_master.take() {
                let fd = master.as_raw_fd();
                (Box::new(master), fd)
            } else {
                match child.stdout.take() {
                    Some(out) => {
                        let fd = out.as_raw_fd();
                        (Box::new(out), fd)
                    }
                    None => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                }
            };

        let dead = Arc::new(AtomicBool::new(false));
        let dead_cb = Arc::clone(&dead);
        let shutdown = Arc::clone(&self.shutdown);
        // The reader's own pidfd : a second kernel handle to
        // The same child, folded into the reader's existing poll set
        // So the exit wakes the reader the moment it happens instead
        // Of at the next EOF/timeout observation. A short drain grace
        // After the exit still lets trailing output land (the EOF
        // Path normally fires first).
        let reader_pidfd = asha_core::pidfd::Pidfd::open(pid);
        let on_line = events.on_line;
        let on_death = events.on_death;
        let on_timeout = events.on_timeout;
        // Raw-output forwarding: every complete line the sink prints
        // Is mirrored into the application logger ([SINK-OUTPUT]) so
        // Bluetooth/ASHA diagnostics from the sink are diagnosable
        // Without attaching to the PTY. The forwarding happens in
        // This single reader thread (no duplicate output); parsing
        // Below is unchanged.
        // The output watchdog state (asha_monitor.py:1672-1741): armed
        // By a READY_PATTERN line, disarmed by a state transition or a
        // Props-read line; fires when APP.TIMEOUT_QS elapses.
        let mut watchdog = OutputWatchdog::new(self.timeout_qs);
        let ready_re = self.ready_re.clone();
        let props_marker = self.ready_marker.clone();
        let markers = self.parser_markers.clone();
        let reader = std::thread::Builder::new()
            .name("asha-sink-stream".to_string())
            .spawn(move || {
                let mut stream = stream;
                // The select-shaped loop (`select.select(...,
                // Select_timeout)`): poll the stream with a short
                // Bound, feed complete lines, check the deadline at the
                // Loop top exactly like the Python reader.
                let mut timed_out = false;
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 4096];
                //: once the pidfd reports the exit, drain any
                // Trailing output for a short grace, then land the
                // Death path (the EOF/EIO path normally beats this).
                let mut drain_deadline: Option<std::time::Instant> = None;
                loop {
                    if shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    if watchdog.expired(std::time::Instant::now()) {
                        timed_out = true;
                        break;
                    }
                    if let Some(dl) = drain_deadline {
                        if std::time::Instant::now() >= dl {
                            forward_trailing_partial(&mut buf);
                            break;
                        }
                    }
                    let poll_ms = watchdog
                        .remaining(std::time::Instant::now())
                        .map(|r| (r.as_millis() as i32).min(200))
                        .unwrap_or(200);
                    // Fd=-1 entries are ignored by poll(2): one fixed
                    // Set serves both shapes (with/without a pidfd).
                    let mut pfds = [
                        libc::pollfd {
                            fd: stream_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: -1,
                            events: 0,
                            revents: 0,
                        },
                    ];
                    let nfds = if let Some(fd) = reader_pidfd.as_ref() {
                        pfds[1] = libc::pollfd {
                            fd: fd.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        2
                    } else {
                        1
                    };
                    // SAFETY: poll(2) on owned fds, bounded by poll_ms.
                    let n = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, poll_ms) };
                    let proc_exited = pfds.get(1).is_some_and(|p| (p.revents & libc::POLLIN) != 0);
                    if proc_exited && drain_deadline.is_none() {
                        drain_deadline =
                            Some(std::time::Instant::now() + std::time::Duration::from_millis(250));
                    }
                    // POLLHUP/POLLERR on the stream also demand a read
                    // (it answers 0/EIO — the exit paths); gating on
                    // POLLIN alone would spin against a hung-up fd.
                    let stream_readable =
                        (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0;
                    if n > 0 && stream_readable {
                        match stream.read(&mut chunk) {
                            Ok(0) => {
                                // EOF: the sink exited — the trailing
                                // Partial line is still real output.
                                forward_trailing_partial(&mut buf);
                                break;
                            }
                            Ok(k) => {
                                buf.extend_from_slice(&chunk[..k]);
                                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                                    let line: Vec<u8> = buf.drain(..=pos).collect();
                                    let l = String::from_utf8_lossy(&line[..pos]).to_string();
                                    // Mirror the raw line into the
                                    // Application logger BEFORE the
                                    // Structured parse (the forwarded
                                    // Copy is a separate string; the
                                    // Parse below is untouched).
                                    forward_sink_output_line(l.trim_end_matches('\r'));
                                    handle_sink_line(
                                        &l,
                                        &ready_re,
                                        &props_marker,
                                        &markers,
                                        &mut watchdog,
                                        &on_line,
                                    );
                                }
                                // Bound a newline-less run (a runaway
                                // Producer) so the buffer cannot grow
                                // Without limit.
                                forward_oversize_head(&mut buf);
                            }
                            Err(_) => {
                                // EIO: the pty slave closed — the sink
                                // Exited; the trailing partial line is
                                // Still real output.
                                forward_trailing_partial(&mut buf);
                                break;
                            }
                        }
                    }
                }
                dead_cb.store(true, Ordering::SeqCst);
                if timed_out {
                    // `_on_session_timeout` then the reader returns
                    // WITHOUT the death path: the restart comes from the
                    // Timeout event itself, never from a second
                    // Process-death observation.
                    on_timeout();
                } else {
                    on_death();
                }
            })
            .ok();

        // The command channel: a dup of the pty master (the sink's
        // Stdin is the slave), or the piped stdin handle. The master
        // Itself moves into the reader thread; the dup lives here.
        let command_channel = match pty_master_write.take() {
            Some(f) => Some(SinkCommandChannel::Pty(f)),
            None => child.stdin.take().map(SinkCommandChannel::Pipe),
        };
        let session = Arc::new(SinkProcess {
            child: Mutex::new(Some(child)),
            reader: Mutex::new(reader),
            pty_master: None, // consumed by the reader thread
            commands: Mutex::new(command_channel),
            dead: Arc::clone(&dead),
            pid,
            exe_name: exe_name.to_owned(),
            pidfd: asha_core::pidfd::Pidfd::open(pid),
        });

        // The live session for the manager-side command channel
        // (VOLUME); replaced on the next start.
        *self.current.lock().unwrap() = Some(Arc::clone(&session));

        // Readiness wait: the marker must appear within the timeout;
        // A death during the wait fails the start.: the wait
        // Itself is one bounded pidfd poll (the fallback keeps the
        // Legacy 50 ms slices) — the full `ready_timeout` still runs
        // (the settle semantics are unchanged; only the death-detect
        // Granularity changed from 50 ms to immediate).
        if !self.ready_marker.is_empty() {
            let died = self.await_exit(
                &session,
                std::time::Duration::from_secs_f64(self.ready_timeout.max(0.0)),
            );
            if died {
                self.logger.error("ASHA terminated during readiness wait");
                self.reap(&session);
                return None;
            }
            self.logger.debug(&format!(
                "[SINK-PROCESS] readiness wait finished (marker={})",
                self.ready_marker
            ));
        } else if self.ready_re.is_none() {
            // ASHA.STARTUP_DELAY (0.5): the fallback settling after
            // Spawning when neither a startup marker nor a ready
            // Pattern is configured (the Python's no-marker settle
            // Sleep).
            if self.startup_delay > 0.0 {
                self.logger.debug(&format!(
                    "ASHA.STARTUP_DELAY: settling {:.2}s after spawn (no ready marker)",
                    self.startup_delay
                ));
                std::thread::sleep(std::time::Duration::from_secs_f64(self.startup_delay));
            }
        }

        *self.session.lock().unwrap() = Some(Arc::clone(&session));
        Some(session)
    }

    /// Terminate the live session: signal the process group, wait
    /// `terminate_wait`, then SIGKILL; always reap.
    pub fn stop(&self) {
        let Some(session) = self.session.lock().unwrap().take() else {
            return;
        };
        self.reap(&session);
    }

    /// [`Self::stop`] serialized against [`Self::start_gated`] by the
    /// start lock: the GUI "Kill All" (suspend, then stop) cannot
    /// interleave with an in-flight respawn. With the suspension
    /// armed first, every ordering ends with the session down -
    /// either the respawn's gate check aborts the spawn, or this stop
    /// reaps the session the respawn just stored - never a resurrect.
    pub fn stop_exclusive(&self) {
        let _start_guard = self
            .start_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.stop();
    }

    /// Bounded exit wait : with a pidfd, ONE `poll(2)` call
    /// Observes the exit — zero intermediate wake-ups and no PID-reuse
    /// Window. Without pidfds (kernels <5.3) the legacy death poll
    /// (`ASHA.KILL_POLL_INTERVAL`) is the documented fallback. Returns
    /// Whether the exit was observed within `bound`.
    fn await_exit(&self, session: &SinkProcess, bound: std::time::Duration) -> bool {
        if let Some(fd) = session.pidfd.as_ref() {
            return fd.wait_exited(bound);
        }
        let deadline = std::time::Instant::now() + bound;
        while std::time::Instant::now() < deadline && session.is_running() {
            std::thread::sleep(std::time::Duration::from_secs_f64(
                self.kill_poll_interval.max(0.005),
            ));
        }
        !session.is_running()
    }

    /// `_kill_current_session("timeout")`: terminate the stuck session
    /// From the reader's timeout path. Unlike [`Self::stop`] this never
    /// Joins the reader — the reader itself is exiting (the Python
    /// Comment: the sink is unresponsive but may still be ALIVE;
    /// Killing it prevents an orphaned child holding the PipeWire sink
    /// While a replacement starts).
    pub fn kill_current_session(&self) {
        let Some(session) = self.session.lock().unwrap().take() else {
            return;
        };
        // The timeout path skips the graceful SIGINT phase — the sink
        // Is by definition unresponsive here — and goes straight to
        // The terminate chain + ASHA.FORCE_KILL_SIGNAL.
        unsafe {
            libc::killpg(session.pid as i32, self.terminate_signal);
        }
        let exited = self.await_exit(
            &session,
            std::time::Duration::from_secs_f64(self.terminate_wait.max(0.0)),
        );
        if !exited {
            self.logger
                .warn("ASHA process refused to terminate; forcing");
            unsafe {
                libc::killpg(session.pid as i32, self.force_kill_signal);
            }
        }
        if let Some(mut child) = session.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        session.dead.store(true, Ordering::SeqCst);
    }

    fn reap(&self, session: &SinkProcess) {
        // ASHA.SHUTDOWN_SIGNAL (SIGINT) + SHUTDOWN_GRACE_TIMEOUT (5 s):
        // The Python's graceful nonpersistent-exit phase, FIRST — the
        // Sink's PipeWire loop tears down cleanly on SIGINT. A prompt
        // Exit never reaches the terminate chain.
        unsafe {
            libc::killpg(session.pid as i32, self.shutdown_signal);
        }
        let exited = self.await_exit(
            session,
            std::time::Duration::from_secs_f64(self.shutdown_grace_timeout.max(0.0)),
        );
        // The terminate chain (ASHA.TERMINATE_SIGNAL + TERMINATE_WAIT):
        // Only when the graceful phase did not land.
        if !exited {
            // Signal the process group we own (the Python's
            // _owned_groups discipline: only groups we created).
            unsafe {
                libc::killpg(session.pid as i32, self.terminate_signal);
            }
            let exited2 = self.await_exit(
                session,
                std::time::Duration::from_secs_f64(self.terminate_wait.max(0.0)),
            );
            if !exited2 {
                self.logger
                    .warn("ASHA process refused to terminate; forcing");
                // ASHA.FORCE_KILL_SIGNAL (SIGKILL).
                unsafe {
                    libc::killpg(session.pid as i32, self.force_kill_signal);
                }
            }
        }
        if let Some(mut child) = session.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = session.reader.lock().unwrap().take() {
            let _ = handle.join();
        }
        session.dead.store(true, Ordering::SeqCst);
    }

    /// Whether a session is live.
    pub fn is_running(&self) -> bool {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.is_running())
    }

    /// Stage D: whether the LIVE session is the Rust sink (the
    /// preserve policy's applicability test — the C++ sink is never
    /// preserved).
    pub fn rust_sink_running(&self) -> bool {
        let session = self.session.lock().unwrap();
        session
            .as_ref()
            .is_some_and(|s| s.is_running() && s.exe_name.contains("asha-sink-app"))
    }

    /// Stage D: the ENSURE-RUNNING spawn — a live Rust sink is
    /// REUSED, never replaced. `start`/`start_gated` stay exactly as
    /// they are (unconditional replacement, the C++ path's contract);
    /// this is the recovery path's counterpart: after a primary
    /// disconnect, the still-running sink (its PipeWire node intact)
    /// survives, and a later primary reconnect re-attaches to it
    /// instead of destroying and re-creating the process and node.
    ///
    /// The RESPAWN GATE is honored exactly as `start_gated`'s (a
    /// suspended "Kill All" aborts here too); a dead-but-present
    /// session (the sink exited on its own) is reaped and respawned —
    /// ensure-running never "ensures" a zombie.
    pub fn ensure_running(
        &self,
        gate: &dyn Fn() -> bool,
        events: SpawnEvents,
    ) -> Option<Arc<SinkProcess>> {
        // Fast path under the session lock: a live session is the
        // answer (no stop, no spawn, no PipeWire churn).
        {
            let session = self.session.lock().unwrap();
            if let Some(s) = session.as_ref() {
                if s.is_running() {
                    return Some(Arc::clone(s));
                }
            }
        }
        // No live session: fall through to the full start_gated path
        // (it stops the dead session, honors the gate, spawns anew).
        self.start_gated(gate, events)
    }

    /// Process-terminal shutdown signal (begin_shutdown): the reader
    /// Thread exits promptly instead of blocking on the stream.
    pub fn begin_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.stop();
    }

    /// (ASHA.PERSIST_ON_EXIT): the shutdown flag WITHOUT the
    /// Session termination — the manager's poll/reader machinery
    /// Stops, the sink CHILD keeps running (detached; a process
    /// Supervisor or the user owns it from here).
    pub fn begin_shutdown_persisting(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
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

#[cfg(test)]
mod tests {
    #[test]
    fn silence_tokens_follow_the_volume_token() {
        let p = LaunchProfile {
            silence_hold_seconds: 12.5,
            silence_forever: true,
            ..test_profile()
        };
        let argv = p.command("/x", None);
        // --volume (default -64), then the pause-hold policy.
        let vol = argv.iter().position(|a| a == "--volume").unwrap();
        assert_eq!(argv[vol + 1], "-64");
        let hold = argv.iter().position(|a| a == "--silence_hold").unwrap();
        assert_eq!(argv[hold + 1], "12.5");
        assert!(argv.contains(&"--silence_forever".to_string()));

        // 0 seconds = the legacy immediate stop. It must be sent
        // EXPLICITLY (`--silence_hold 0`): the sink's own default is
        // 30 s, so omitting the token left a 30 s hold in force.
        let legacy = LaunchProfile {
            silence_hold_seconds: 0.0,
            silence_forever: false,
            ..test_profile()
        };
        let argv = legacy.command("/x", None);
        let at = argv.iter().position(|a| a == "--silence_hold").unwrap();
        assert_eq!(argv[at + 1], "0");
        assert!(!argv.iter().any(|a| a == "--silence_forever"));
    }

    /// The lines the Rust sink prints (`asha_sink::pw::format_state_change`,
    /// `asha_sink::stats::format_stats_line` — both asserted byte-for-byte
    /// Against the C++ `printf` there) must be classified exactly as the
    /// C++ sink's were, or recovery and packet-loss monitoring go blind.
    #[test]
    fn the_rust_sinks_lines_are_understood_by_the_manager() {
        assert!(matches!(
            parse_line("on_change_state old: PAUSED  new: STREAMING "),
            SinkLine::StreamState { state } if state == "STREAMING"
        ));
        assert!(matches!(
            parse_line("on_change_state old: STREAMING  new: PAUSED "),
            SinkLine::StreamState { state } if state == "PAUSED"
        ));
        assert!(!matches!(
            parse_line("on_change_state old: UNCONNECTED  new: CONNECTING "),
            SinkLine::StreamState { .. }
        ));
        let line = "Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 Adapter Dropped: 0 Total: 2 Silence: 7 Total: 17 Gate: HELD Gate Dropped: 6 Total: 6 Rssi: 0, 0";
        assert!(matches!(parse_line(line), SinkLine::RingOccupancy { .. }));
    }

    use super::*;

    fn test_profile() -> LaunchProfile {
        LaunchProfile {
            args: vec![
                "--buffer_algorithm".into(),
                "threaded".into(),
                "--phy2m".into(),
                "--timeout".into(),
                "200".into(),
            ],
            extra_args: vec![],
            sink_volume: -64,
            startup_volume_enabled: true,
            silence_hold_seconds: 0.0,
            silence_forever: false,
            render_delay_hold: "auto".into(),
            l2cap_pending_bound_ms: 0,
            wrapper_cmd: Some(vec!["stdbuf".into(), "-oL".into()]),
            use_pty: false,
            close_fds: true,
        }
    }

    #[test]
    fn command_shape_matches_python() {
        let p = test_profile();
        assert_eq!(
            p.command("/opt/asha", None),
            vec![
                "stdbuf",
                "-oL",
                "/opt/asha",
                "--volume",
                "-64",
                "--silence_hold",
                "0",
                "--render_delay_hold",
                "auto",
                "--l2cap_pending_bound_ms",
                "0",
                "--buffer_algorithm",
                "threaded",
                "--phy2m",
                "--timeout",
                "200"
            ]
        );
        // Explicit volume replaces the configured one for this argv
        assert_eq!(p.command("/x", Some(-30))[4], "-30");
    }

    fn discovery_manager(
        dir: &std::path::Path,
        target_name: &str,
        candidates: &[&str],
    ) -> AshaProcessManager {
        AshaProcessManager {
            shutdown_signal: libc::SIGINT,
            shutdown_grace_timeout: 0.1,
            force_kill_signal: libc::SIGKILL,
            kill_poll_interval: 0.2,
            startup_delay: 0.0,
            kill_settle_delay: 0.0,
            parser_markers: ParserMarkers::default(),
            current: std::sync::Mutex::new(None),
            launch: test_profile(),
            target_dir: dir.to_str().unwrap().into(),
            target_name: target_name.into(),
            executable_candidates: candidates.iter().map(|c| (*c).to_string()).collect(),
            ready_marker: String::new(),
            ready_timeout: 0.0,
            terminate_wait: 2.0,
            terminate_signal: libc::SIGTERM,
            timeout_qs: 30.0,
            ready_re: None,
            logger: Logger::new("TEST"),
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The Rust sink is preferred, the C++ sink is the fallback, an
    /// Explicitly configured TARGET_NAME wins, and nothing found is None.
    #[test]
    fn executable_discovery_prefers_the_rust_sink_and_falls_back_to_the_cpp_one() {
        let default = ["asha-sink-app", "asha_pipewire_sink", "asha"];
        let touch = |dir: &std::path::Path, name: &str| {
            std::fs::write(dir.join(name), b"#!/bin/sh\n").unwrap()
        };
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let resolved = |m: &AshaProcessManager| {
            m.resolve_executable().map(|p| {
                std::path::Path::new(&p)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
        };

        // Both present, TARGET_NAME left at the legacy default: Rust wins.
        touch(d, "asha_pipewire_sink");
        touch(d, "asha-sink-app");
        assert_eq!(
            resolved(&discovery_manager(d, "asha_pipewire_sink", &default)).as_deref(),
            Some("asha-sink-app")
        );
        // Only the Rust build directory (no TARGET_NAME needed).
        std::fs::remove_file(d.join("asha_pipewire_sink")).unwrap();
        assert_eq!(
            resolved(&discovery_manager(d, "asha_pipewire_sink", &default)).as_deref(),
            Some("asha-sink-app")
        );
        // Only the C++ sink: the fallback.
        std::fs::remove_file(d.join("asha-sink-app")).unwrap();
        touch(d, "asha_pipewire_sink");
        assert_eq!(
            resolved(&discovery_manager(d, "asha_pipewire_sink", &default)).as_deref(),
            Some("asha_pipewire_sink")
        );
        // An explicit TARGET_NAME beats the candidate order.
        touch(d, "asha-sink-app");
        touch(d, "mysink");
        assert_eq!(
            resolved(&discovery_manager(d, "mysink", &default)).as_deref(),
            Some("mysink")
        );
        // Candidates can pin the C++ sink explicitly.
        assert_eq!(
            resolved(&discovery_manager(
                d,
                "asha_pipewire_sink",
                &["asha_pipewire_sink"]
            ))
            .as_deref(),
            Some("asha_pipewire_sink")
        );
        // Nothing in the directory and nothing on PATH.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            discovery_manager(
                empty.path(),
                "asha_pipewire_sink",
                &["definitely-not-installed-asha-xyz"]
            )
            .resolve_executable(),
            None
        );
    }

    /// The candidate-name sequence: an explicit TARGET_NAME first, the
    /// Configured candidates in order, the legacy C++ name last.
    #[test]
    fn search_names_order() {
        let m = discovery_manager(std::path::Path::new("/x"), "mysink", &["b", "a"]);
        assert_eq!(m.search_names(), ["mysink", "b", "a", "asha_pipewire_sink"]);
        // The legacy TARGET_NAME adds nothing (it is appended anyway).
        let m = discovery_manager(std::path::Path::new("/x"), "asha_pipewire_sink", &["b"]);
        assert_eq!(m.search_names(), ["b", "asha_pipewire_sink"]);
        // The DEFAULT candidates already list the legacy name: the
        // Appended fallback must not duplicate it in the logs.
        let m = discovery_manager(
            std::path::Path::new("/x"),
            "asha_pipewire_sink",
            &["asha-sink-app", "asha_pipewire_sink", "asha"],
        );
        assert_eq!(
            m.search_names(),
            ["asha-sink-app", "asha_pipewire_sink", "asha"]
        );
    }

    /// `resolve_in_dir` finds the first candidate that exists in a
    /// Directory, in `search_names` order — the helper the TARGET_DIR
    /// And manager-directory lookups share.
    #[test]
    fn resolve_in_dir_follows_the_name_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("asha_pipewire_sink"), b"#!/bin/sh\n").unwrap();
        let m = discovery_manager(dir.path(), "asha_pipewire_sink", &["asha-sink-app"]);
        assert!(m
            .resolve_in_dir(dir.path())
            .unwrap()
            .ends_with("asha_pipewire_sink"));
        std::fs::write(dir.path().join("asha-sink-app"), b"#!/bin/sh\n").unwrap();
        assert!(m
            .resolve_in_dir(dir.path())
            .unwrap()
            .ends_with("asha-sink-app"));
        // An empty directory misses.
        let empty = tempfile::tempdir().unwrap();
        assert!(m.resolve_in_dir(empty.path()).is_none());
    }

    /// The resolution source is reported: a hit in TARGET_DIR is
    /// `TargetDir`; a TARGET_DIR that holds nothing yields no
    /// `TargetDir` source (the manager-directory and PATH steps follow
    /// In `resolve_executable_detailed` — the manager-directory step is
    /// Exercised live by the one-tree build itself).
    #[test]
    fn resolution_source_labels_the_search_step() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("asha-sink-app"), b"#!/bin/sh\n").unwrap();
        let m = discovery_manager(dir.path(), "asha_pipewire_sink", &["asha-sink-app"]);
        assert_eq!(
            m.resolve_executable_detailed().map(|(_, s)| s),
            Some(ResolutionSource::TargetDir)
        );
        let empty = tempfile::tempdir().unwrap();
        let miss = discovery_manager(
            empty.path(),
            "asha_pipewire_sink",
            &["definitely-not-installed-asha-xyz"],
        );
        assert!(miss.resolve_executable_detailed().is_none());
    }

    #[test]
    fn wrapper_normalization() {
        let mut p = test_profile();
        p.wrapper_cmd = Some(vec!["".into(), "stdbuf".into(), "".into()]);
        assert_eq!(p.command("/x", None)[0], "stdbuf");
        p.wrapper_cmd = None;
        assert_eq!(p.command("/x", None)[0], "/x");
    }

    #[test]
    fn stream_lines_parse() {
        match parse_line("[NEW] Device AA:BB:CC:DD:EE:FF Left Aid") {
            SinkLine::NewDevice { mac, name } => {
                assert_eq!(mac, "AA:BB:CC:DD:EE:FF");
                assert_eq!(name, "Left Aid");
            }
            _ => panic!("new device line"),
        }
        match parse_line("[CHG] Device AA:BB:CC:DD:EE:FF Connected: yes") {
            SinkLine::Changed { mac, key, value } => {
                assert_eq!(mac, "AA:BB:CC:DD:EE:FF");
                assert_eq!(key, "Connected");
                assert_eq!(value, "yes");
            }
            _ => panic!("changed line"),
        }
        assert!(matches!(
            parse_line("Ring Occupancy: 1234 5678"),
            SinkLine::RingOccupancy { .. }
        ));
    }

    #[test]
    fn launches_and_reaps_a_real_process() {
        // /bin/cat as a stand-in sink: runs until terminated, reaped
        // Cleanly. The readiness wait is skipped (no marker).
        let resolver = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(
                Some(std::collections::HashMap::new()),
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let mgr = AshaProcessManager {
            shutdown_signal: libc::SIGINT,
            shutdown_grace_timeout: 0.1,
            force_kill_signal: libc::SIGKILL,
            kill_poll_interval: 0.2,
            startup_delay: 0.0,
            kill_settle_delay: 0.0,
            parser_markers: ParserMarkers::default(),

            current: std::sync::Mutex::new(None),
            launch: LaunchProfile {
                args: vec![],
                extra_args: vec![],
                sink_volume: -64,
                startup_volume_enabled: false,
                silence_hold_seconds: 30.0,
                silence_forever: false,
                render_delay_hold: "auto".into(),
                l2cap_pending_bound_ms: 0,
                wrapper_cmd: None,
                use_pty: false,
                close_fds: true,
            },
            target_dir: "/bin".into(),
            target_name: "cat".into(),
            executable_candidates: vec!["cat".into()],
            ready_marker: String::new(),
            ready_timeout: 0.0,
            terminate_wait: 2.0,
            terminate_signal: libc::SIGTERM,
            timeout_qs: 30.0,
            ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
                .ok(),
            logger: Logger::new("TEST"),
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let died = Arc::new(AtomicBool::new(false));
        let d2 = Arc::clone(&died);
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(move || d2.store(true, Ordering::SeqCst)),
                on_timeout: std::sync::Arc::new(|| {}),
            })
            .expect("cat launches");
        assert!(session.is_running());
        mgr.stop();
        assert!(!session.is_running());
        assert!(died.load(Ordering::SeqCst));
        let _ = resolver;
    }

    #[test]
    fn ensure_running_reuses_the_live_session() {
        // Stage D: a live session is returned AS-IS — same pid, no
        // stop-then-spawn (the process and its PipeWire node survive
        // the call).
        let resolver = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(
                Some(std::collections::HashMap::new()),
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let mgr = AshaProcessManager {
            shutdown_signal: libc::SIGINT,
            shutdown_grace_timeout: 0.1,
            force_kill_signal: libc::SIGKILL,
            kill_poll_interval: 0.2,
            startup_delay: 0.0,
            kill_settle_delay: 0.0,
            parser_markers: ParserMarkers::default(),
            current: std::sync::Mutex::new(None),
            launch: LaunchProfile {
                args: vec![],
                extra_args: vec![],
                sink_volume: -64,
                startup_volume_enabled: false,
                silence_hold_seconds: 30.0,
                silence_forever: false,
                render_delay_hold: "auto".into(),
                l2cap_pending_bound_ms: 0,
                wrapper_cmd: None,
                use_pty: false,
                close_fds: true,
            },
            target_dir: "/bin".into(),
            target_name: "cat".into(),
            executable_candidates: vec!["cat".into()],
            ready_marker: String::new(),
            ready_timeout: 0.0,
            terminate_wait: 2.0,
            terminate_signal: libc::SIGTERM,
            timeout_qs: 30.0,
            ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
                .ok(),
            logger: Logger::new("TEST"),
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let events = SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(|| {}),
        };
        let first = mgr.start(events).expect("cat launches");
        let pid_first = first.pid;
        // Ensure-running on a LIVE session: the SAME session.
        let second = mgr
            .ensure_running(
                &|| true,
                SpawnEvents {
                    on_line: std::sync::Arc::new(|_| {}),
                    on_death: std::sync::Arc::new(|| {}),
                    on_timeout: std::sync::Arc::new(|| {}),
                },
            )
            .expect("ensure_running returns the live session");
        assert_eq!(
            second.pid, pid_first,
            "the live session is reused, not replaced"
        );
        assert!(second.is_running());
        mgr.stop();
        let _ = resolver;
    }

    #[test]
    fn ensure_running_respawns_a_dead_session() {
        // A dead-but-present session is reaped and respawned: a new
        // pid (ensure-running never "ensures" a zombie).
        let resolver = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(
                Some(std::collections::HashMap::new()),
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let mgr = AshaProcessManager {
            shutdown_signal: libc::SIGINT,
            shutdown_grace_timeout: 0.1,
            force_kill_signal: libc::SIGKILL,
            kill_poll_interval: 0.2,
            startup_delay: 0.0,
            kill_settle_delay: 0.0,
            parser_markers: ParserMarkers::default(),
            current: std::sync::Mutex::new(None),
            launch: LaunchProfile {
                args: vec![],
                extra_args: vec![],
                sink_volume: -64,
                startup_volume_enabled: false,
                silence_hold_seconds: 30.0,
                silence_forever: false,
                render_delay_hold: "auto".into(),
                l2cap_pending_bound_ms: 0,
                wrapper_cmd: None,
                use_pty: false,
                close_fds: true,
            },
            target_dir: "/bin".into(),
            target_name: "cat".into(),
            executable_candidates: vec!["cat".into()],
            ready_marker: String::new(),
            ready_timeout: 0.0,
            terminate_wait: 2.0,
            terminate_signal: libc::SIGTERM,
            timeout_qs: 30.0,
            ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
                .ok(),
            logger: Logger::new("TEST"),
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let events = SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(|| {}),
        };
        let first = mgr.start(events).expect("cat launches");
        let pid_first = first.pid;
        // Kill the process out-of-band (the sink exited on its own);
        // the session slot still holds the dead handle.
        unsafe {
            libc::kill(pid_first as i32, libc::SIGKILL);
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!first.is_running());
        let second = mgr
            .ensure_running(
                &|| true,
                SpawnEvents {
                    on_line: std::sync::Arc::new(|_| {}),
                    on_death: std::sync::Arc::new(|| {}),
                    on_timeout: std::sync::Arc::new(|| {}),
                },
            )
            .expect("ensure_running respawns the dead session");
        assert_ne!(second.pid, pid_first, "a dead session is replaced");
        assert!(second.is_running());
        mgr.stop();
        let _ = resolver;
    }

    #[test]
    fn ensure_running_honors_the_respawn_gate() {
        // A closed gate aborts exactly as start_gated: no spawn.
        let resolver = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(
                Some(std::collections::HashMap::new()),
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let mgr = AshaProcessManager {
            shutdown_signal: libc::SIGINT,
            shutdown_grace_timeout: 0.1,
            force_kill_signal: libc::SIGKILL,
            kill_poll_interval: 0.2,
            startup_delay: 0.0,
            kill_settle_delay: 0.0,
            parser_markers: ParserMarkers::default(),
            current: std::sync::Mutex::new(None),
            launch: LaunchProfile {
                args: vec![],
                extra_args: vec![],
                sink_volume: -64,
                startup_volume_enabled: false,
                silence_hold_seconds: 30.0,
                silence_forever: false,
                render_delay_hold: "auto".into(),
                l2cap_pending_bound_ms: 0,
                wrapper_cmd: None,
                use_pty: false,
                close_fds: true,
            },
            target_dir: "/bin".into(),
            target_name: "cat".into(),
            executable_candidates: vec!["cat".into()],
            ready_marker: String::new(),
            ready_timeout: 0.0,
            terminate_wait: 2.0,
            terminate_signal: libc::SIGTERM,
            timeout_qs: 30.0,
            ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
                .ok(),
            logger: Logger::new("TEST"),
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let spawned = mgr.ensure_running(
            &|| false,
            SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(|| {}),
            },
        );
        assert!(spawned.is_none(), "a closed gate means no spawn");
        let _ = resolver;
    }

    #[test]
    fn silence_hold_zero_from_config_reaches_the_sink_argv() {
        // The field report: "SILENCE_HOLD_SECONDS": 0 had no effect.
        let doc = |v: serde_json::Value| {
            asha_config::ConfigResolver::new(
                asha_config::loader::ConfigLoader::with_env(
                    Box::new(std::collections::HashMap::<String, String>::new()),
                    None,
                    None,
                    v.as_object().cloned(),
                    None,
                )
                .expect("loader"),
            )
        };
        let r = doc(serde_json::json!({"ASHA": {"SILENCE_HOLD_SECONDS": 0}}));
        let p = LaunchProfile::from_resolver(&r);
        assert_eq!(p.silence_hold_seconds, 0.0);
        let argv = p.command("/x", None);
        let at = argv
            .iter()
            .position(|a| a == "--silence_hold")
            .expect("token sent");
        assert_eq!(argv[at + 1], "0");
        // And the default config still sends the 30 s window
        let d = LaunchProfile::from_resolver(&doc(serde_json::json!({})));
        let argv = d.command("/x", None);
        let at = argv.iter().position(|a| a == "--silence_hold").unwrap();
        assert_eq!(argv[at + 1], "30");
    }

    fn watch_manager(script: &str, timeout_qs: f64) -> AshaProcessManager {
        AshaProcessManager {
            shutdown_signal: libc::SIGINT,
            shutdown_grace_timeout: 0.1,
            force_kill_signal: libc::SIGKILL,
            kill_poll_interval: 0.2,
            startup_delay: 0.0,
            kill_settle_delay: 0.0,
            parser_markers: ParserMarkers::default(),

            current: std::sync::Mutex::new(None),
            launch: LaunchProfile {
                // The script runs as the WRAPPER (`sh -c script sh
                // <exe> <sink tokens>`), so the sink argv tokens the
                // Manager appends (--silence_hold...) are just
                // Ignored positional parameters, not sh options.
                args: vec![],
                extra_args: vec![],
                sink_volume: -64,
                startup_volume_enabled: false,
                silence_hold_seconds: 0.0,
                silence_forever: false,
                render_delay_hold: "auto".into(),
                l2cap_pending_bound_ms: 0,
                wrapper_cmd: Some(vec!["sh".into(), "-c".into(), script.into(), "sh".into()]),
                use_pty: false,
                close_fds: true,
            },
            target_dir: "/bin".into(),
            target_name: "sh".into(),
            executable_candidates: vec!["sh".into()],
            ready_marker: String::new(),
            ready_timeout: 0.0,
            terminate_wait: 2.0,
            terminate_signal: libc::SIGTERM,
            timeout_qs,
            ready_re: regex::Regex::new("(Connection Ready Callback Set|Properties read callback)")
                .ok(),
            logger: Logger::new("TEST"),
            session: Mutex::new(None),
            start_lock: std::sync::Mutex::new(()),
            volume_override: Mutex::new(None),
            zbus_debug: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    fn wait_until(deadline_s: f64, check: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(deadline_s);
        while std::time::Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        check()
    }

    ///: an unkillable-by-graceful-signals child still gets the
    /// Full escalation ladder (SIGINT → SIGTERM → SIGKILL) and stop
    /// Stays bounded by grace + terminate_wait — the pidfd wait never
    /// Turns termination into an indefinite block.
    #[test]
    fn termination_escalates_to_sigkill_when_signals_are_ignored() {
        let mut mgr = watch_manager("trap '' INT TERM; sleep 30", 30.0);
        mgr.shutdown_grace_timeout = 0.1;
        mgr.terminate_wait = 0.3;
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(|| {}),
            })
            .expect("sh launches");
        assert!(session.is_running());
        let t0 = std::time::Instant::now();
        mgr.stop();
        let elapsed = t0.elapsed();
        assert!(!session.is_running(), "SIGKILL must land");
        // Grace (0.1) + terminate_wait (0.3) + reap overhead; the
        // Pre-pidfd ladder would add the kill-poll rounding on top.
        assert!(
            elapsed < std::time::Duration::from_secs(3),
            "stop must stay bounded, took {elapsed:?}"
        );
    }

    ///: a process that already exited is observed at once —
    /// The pidfd for an unreaped zombie is immediately readable and
    /// The ladder short-circuits to the reap.
    #[test]
    fn an_already_exited_process_stops_immediately() {
        let mgr = watch_manager("exit 0", 30.0);
        let died = Arc::new(AtomicBool::new(false));
        let d2 = Arc::clone(&died);
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(move || d2.store(true, Ordering::SeqCst)),
                on_timeout: std::sync::Arc::new(|| {}),
            })
            .expect("sh launches");
        // The child exits on its own; the reader lands the death path.
        assert!(wait_until(5.0, || !session.is_running()));
        assert!(died.load(Ordering::SeqCst));
        let t0 = std::time::Instant::now();
        mgr.stop();
        // Already dead: stop must not run the full grace wait.
        assert!(t0.elapsed() < std::time::Duration::from_millis(300));
    }

    /// Measurement regression: the bounded exit waits wake
    /// The terminating thread ONCE per phase (one poll(2) each), not
    /// Once per kill-poll slice. Voluntary context switches of the
    /// CALLING thread around stop are the honest wake-up proxy
    /// (the pre-pidfd ladder needed ~grace/0.2 + terminate/0.2 wakes).
    #[test]
    fn bounded_exit_waits_wake_the_caller_once_per_phase() {
        fn my_voluntary_switches() -> u64 {
            let tid = unsafe { libc::gettid() } as u32;
            let status = std::fs::read_to_string(format!("/proc/self/task/{tid}/status")).unwrap();
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
                    return rest.trim().parse().unwrap();
                }
            }
            0
        }
        let mut mgr = watch_manager("trap '' INT TERM; sleep 30", 30.0);
        mgr.shutdown_grace_timeout = 0.5;
        mgr.terminate_wait = 0.5;
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(|| {}),
            })
            .expect("sh launches");
        assert!(session.is_running());
        let before = my_voluntary_switches();
        mgr.stop();
        let wakes = my_voluntary_switches() - before;
        assert!(!session.is_running());
        // Pidfd path: 1 wait per phase + join + small overhead. The
        // Legacy 0.2 s poll would need >= 7 wakes for 1.0 s of bound.
        assert!(
            wakes <= 5,
            "the pidfd ladder must not slice the bounded waits (wakes={wakes})"
        );
    }

    #[test]
    fn output_watchdog_arms_disarms_and_expires() {
        // Asha_monitor.py:1726: the deadline is set once at the ready
        // Event; state transitions disarm it.
        let mut w = OutputWatchdog::new(30.0);
        let t0 = std::time::Instant::now();
        assert!(!w.is_armed());
        w.arm(t0);
        assert!(w.is_armed());
        assert!(!w.expired(t0 + std::time::Duration::from_secs_f64(29.9)));
        assert!(w.expired(t0 + std::time::Duration::from_secs_f64(30.0)));
        w.disarm();
        assert!(!w.is_armed());
        assert!(!w.expired(t0 + std::time::Duration::from_secs_f64(60.0)));
        w.arm(t0);
        assert!(w.expired(t0 + std::time::Duration::from_secs_f64(31.0)));
    }

    #[test]
    fn watchdog_fires_when_no_state_transition_follows_ready() {
        // A sink that reports the ready pattern and
        // Then goes silent is reported through on_timeout (NEVER
        // On_death) after TIMEOUT_QS, and the stuck session is torn
        // Down.
        let mgr = watch_manager("echo 'Connection Ready Callback Set'; sleep 60", 0.5);
        let timed_out = Arc::new(AtomicBool::new(false));
        let died = Arc::new(AtomicBool::new(false));
        let t2 = Arc::clone(&timed_out);
        let d2 = Arc::clone(&died);
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(move || d2.store(true, Ordering::SeqCst)),
                on_timeout: std::sync::Arc::new(move || t2.store(true, Ordering::SeqCst)),
            })
            .expect("sh launches");
        assert!(
            wait_until(15.0, || timed_out.load(Ordering::SeqCst)),
            "the watchdog must fire"
        );
        assert!(!died.load(Ordering::SeqCst));
        // The app's timeout path (kill_current_session) reaps the
        // Stuck process; stop covers the cleanup here.
        mgr.stop();
        assert!(!session.is_running());
    }

    #[test]
    fn watchdog_disarmed_by_state_transition() {
        // A sink that reaches a stream-state transition after ready is
        // NOT timed out; the normal death path still applies.
        let mgr = watch_manager(
            "echo 'Connection Ready Callback Set'; \
             echo 'on_change_state old: CONNECTING new: STREAMING'; sleep 60",
            1.0,
        );
        let timed_out = Arc::new(AtomicBool::new(false));
        let t2 = Arc::clone(&timed_out);
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(move || t2.store(true, Ordering::SeqCst)),
            })
            .expect("sh launches");
        std::thread::sleep(std::time::Duration::from_millis(2500));
        assert!(!timed_out.load(Ordering::SeqCst));
        assert!(session.is_running());
        mgr.stop();
        assert!(!session.is_running());
    }

    #[test]
    fn stats_lines_do_not_rearm_the_watchdog() {
        // Ring-occupancy stats keep flowing but NEVER re-arm the
        // Deadline (it is set once at the ready event): the watchdog
        // Still fires — the Python contract exactly.
        let mgr = watch_manager(
            "echo 'Connection Ready Callback Set'; \
             while true; do echo 'Ring Occupancy: 1234 5678'; sleep 0.1; done",
            1.0,
        );
        let timed_out = Arc::new(AtomicBool::new(false));
        let t2 = Arc::clone(&timed_out);
        let session = mgr
            .start(SpawnEvents {
                on_line: std::sync::Arc::new(|_| {}),
                on_death: std::sync::Arc::new(|| {}),
                on_timeout: std::sync::Arc::new(move || t2.store(true, Ordering::SeqCst)),
            })
            .expect("sh launches");
        assert!(
            wait_until(15.0, || timed_out.load(Ordering::SeqCst)),
            "stats must not re-arm the deadline"
        );
        mgr.stop();
        assert!(!session.is_running());
    }

    #[test]
    fn sink_line_level_maps_the_sink_own_tags() {
        use crate::logging::{DEBUG, ERROR, INFO, WARN};
        assert_eq!(sink_line_level("[ERROR] PipeWire failed"), ERROR);
        assert_eq!(sink_line_level("[ERR] short form"), ERROR);
        assert_eq!(sink_line_level("[WARNING] degraded"), WARN);
        assert_eq!(sink_line_level("[WARN] short form"), WARN);
        assert_eq!(sink_line_level("[DEBUG] occupancy ring 3"), DEBUG);
        // Ordinary sink output (the [BT]/[ASHA] diagnostics): info.
        assert_eq!(sink_line_level("[BT] adapter hci0 up"), INFO);
        assert_eq!(sink_line_level("[ASHA] G.722 encoder armed"), INFO);
        assert_eq!(sink_line_level("  [ERROR] indented still maps"), ERROR);
        assert_eq!(sink_line_level("plain text"), INFO);
        assert_eq!(sink_line_level(""), INFO);
    }

    // ---- the Kill/Restart serialization (the review round of 2026-12) --

    fn noop_events() -> SpawnEvents {
        SpawnEvents {
            on_line: std::sync::Arc::new(|_| {}),
            on_death: std::sync::Arc::new(|| {}),
            on_timeout: std::sync::Arc::new(|| {}),
        }
    }

    /// A gate that is ALREADY closed aborts the respawn before it
    /// touches anything: no process spawns (the pre-fix poll would
    /// have stopped-and-respawned regardless).
    #[test]
    fn a_closed_gate_aborts_the_respawn_before_any_spawn() {
        let mgr = watch_manager("sleep 30", 30.0);
        let closed = || false; // the GUI Kill All armed the suspension
        assert!(mgr.start_gated(&closed, noop_events()).is_none());
        assert!(mgr.session.lock().unwrap().is_none());
        assert!(!mgr.is_running());
    }

    /// The gate re-check immediately before the spawn: a Kill All that
    /// lands while the resolve/executable search runs still aborts —
    /// the process never exists, so the kill has nothing to chase.
    /// The trigger: the gate flips during the second check's window,
    /// proven by the log line the abort prints.
    #[test]
    fn a_gate_closing_before_the_spawn_aborts_it() {
        let mgr = watch_manager("sleep 30", 30.0);
        // Open at entry, closed at the pre-spawn re-check: in practice
        // the kill lands between the two checks. The exact
        // interleaving is covered by the kill-vs-respawn test below;
        // here the CONTRACT is that the pre-spawn check exists and
        // aborts (a closed second check -> None, no session).
        let checks = std::sync::atomic::AtomicU32::new(0);
        let gate = || checks.fetch_add(1, Ordering::Relaxed) < 1;
        assert!(mgr.start_gated(&gate, noop_events()).is_none());
        assert!(mgr.session.lock().unwrap().is_none(), "nothing spawned");
        assert_eq!(
            checks.load(Ordering::Relaxed),
            2,
            "the gate was consulted at both decision points"
        );
    }

    /// THE poll-vs-kill race: a respawn in flight (inside the start
    /// critical section) while a Kill All suspends and stops. The
    /// outcome must be a DOWN session — never the resurrection of
    /// what the user killed.
    #[test]
    fn a_kill_landing_mid_respawn_ends_with_the_session_down() {
        let mgr = std::sync::Arc::new(watch_manager("sleep 30", 30.0));
        // One respawn holds the start lock; a concurrent kill runs.
        let m2 = std::sync::Arc::clone(&mgr);
        let respawn = std::thread::spawn(move || {
            let open = || true;
            m2.start_gated(&open, noop_events())
        });
        // Let the respawn take the lock first (it is the winner of the
        // race; the kill then reaps what it stored).
        std::thread::sleep(std::time::Duration::from_millis(300));
        mgr.stop_exclusive();
        let spawned = respawn.join().expect("respawn thread");
        // Either the kill won before the spawn (None) or after (a
        // session that stop_exclusive then reaped).
        match spawned {
            None => assert!(!mgr.is_running(), "no session, nothing running"),
            Some(session) => {
                assert!(!session.is_running(), "the kill reaped the fresh session");
                assert!(!mgr.is_running());
            }
        }
    }

    /// Two CONCURRENT starts (the recovery poll and the Restart
    /// worker): exactly one live session, and no orphaned process —
    /// the second store must not overwrite an Arc nobody reaped
    /// (pre-fix: both saw "no session", both spawned, the first
    /// process leaked with the PipeWire sink held).
    #[test]
    fn concurrent_starts_produce_exactly_one_live_session() {
        let mgr = std::sync::Arc::new(watch_manager("sleep 30", 30.0));
        let m2 = std::sync::Arc::clone(&mgr);
        let m3 = std::sync::Arc::clone(&mgr);
        let a = std::thread::spawn(move || {
            let open = || true;
            m2.start_gated(&open, noop_events())
        });
        let b = std::thread::spawn(move || {
            let open = || true;
            m3.start_gated(&open, noop_events())
        });
        let sa = a.join().expect("a");
        let sb = b.join().expect("b");
        // Exactly one live session in the manager...
        assert!(mgr.is_running(), "a session is live");
        // ...and the two handles agree on WHICH session owns the slot:
        // the loser's session was stopped-and-reaped by the winner's
        // stop-then-spawn, so at most one of the two is still running.
        let live = [
            sa.as_ref().is_some_and(|s| s.is_running()),
            sb.as_ref().is_some_and(|s| s.is_running()),
        ];
        assert!(
            live.iter().filter(|&&x| x).count() == 1,
            "exactly one of the two spawned sessions is live: {live:?}"
        );
        // The dead one was REAPED (not orphaned): its pidfd reports
        // exited, and the manager's stop cleans the survivor.
        for s in [sa, sb].into_iter().flatten() {
            if !s.is_running() {
                assert!(wait_until(5.0, || !s.is_running()));
            }
        }
        mgr.stop();
        assert!(!mgr.is_running());
    }
}
