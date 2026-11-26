// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forwarding-gate control: the application's single client of the
//! asha_pipewire_sink control socket.
//!
//! the wire grammar — command spelling,
//! response parsing, event parsing and protocol-version strictness —
//! is consumed from `asha-protocol`, the workspace's single source of
//! truth for this protocol. This module owns the synchronous transport
//! (single connection, bounded reads, partial-line buffering across
//! timeouts) and the coordinator policy (epochs, reconnect cooldown,
//! honest shutdown); it no longer parses the wire itself.
//!
//! The native sink (`asha_pipewire_sink-forwarding-gate`,
//! `ControlServer.cxx`) owns the forwarding behavior; this module only
//! drives the sink's own control interface and reports what the sink
//! actually ACKNOWLEDGED. Wire grammar (one request line -> one
//! response line, ASCII, `\n`-terminated):
//!
//! * `PING` -> `OK PONG`
//! * `STATE` -> `OK HELD GEN <n>` / `OK OPEN GEN <n>`
//! * `HOLD` -> `OK HELD GEN <n>`
//! * `RELEASE` -> `OK OPEN GEN <n>`
//! * `STREAM` -> `OK STREAM <state> GEN <n> DEVICES <k>` /
//!   `ERR NO_STREAM_CONTROL` (state: NONE|STOPPED|STARTING|STREAMING|MIXED)
//! * `RESTART` -> `OK RESTART <ACCEPTED|ALREADY|NONE> GEN <n>` /
//!   `ERR NO_STREAM_CONTROL`
//! * `SUBSCRIBE [V1]` -> `OK SUBSCRIBED PROTO 1` followed by the atomic
//!   snapshot `EVENT V1 SEQ 1 STREAM <state> GEN <n> DEVICES <k>`;
//!   afterwards every line is an `EVENT V1 SEQ <n> ...` (per
//!   subscription the sequence is exactly +1, no duplicates, no gaps)
//!   or `EVENT V1 SEQ <n> SHUTDOWN` (the sink is going away).
//!
//! Semantics preserved from the Python coordinator:
//!
//! * Every HOLD/RELEASE is acknowledged or reported as a failure; an
//!   unacknowledged operation is NEVER treated as successful, and the
//!   local held-knowledge resets to unknown (None) on any request
//!   failure — the sink side may have changed in ways we cannot see.
//! * `hold()` starts a new epoch; `release_if_current(token, guard)`
//!   refuses (without touching the sink) when a newer hold began after
//!   the token was taken, re-checking the caller's guard under the
//!   operation lock immediately before the RELEASE is sent.
//! * Connections are lazy, reused (no duplicate control connections),
//!   and a broken socket is retried at most once per
//!   FORWARDING_HOLD.RECONNECT_COOLDOWN window.
//! * Readiness (`wait_stream_ready`) is event-driven by default: a
//!   dedicated SUBSCRIBE connection, an atomic snapshot, and wakeups
//!   only on the sink's own state events; ready = STREAMING with a
//!   generation strictly newer than the recovery baseline. The legacy
//!   STREAM polling survives only as the explicitly selected
//!   READY_MODE='poll'.
//! * Shutdown: `begin_shutdown()` rejects new work; `shutdown()`
//!   performs one bounded best-effort RELEASE when the last
//!   acknowledged state is held-by-us AND the stream is confirmed
//!   ready (a gate held for a stream that is not ready stays held).
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::logging::Logger;
use asha_protocol::types as proto;

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ForwardingHoldSettings {
    pub enabled: bool,
    pub socket_path: String,
    pub request_timeout: f64,
    pub reconnect_cooldown: f64,
    pub ready_mode: String,
    pub ready_timeout: f64,
    pub ready_poll_interval: f64,
    pub restart_via: String,
    pub on_hold_failure: String,
    pub release_on_shutdown: bool,
    pub worker_join_timeout: f64,
}

impl Default for ForwardingHoldSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            socket_path: String::new(),
            request_timeout: 5.0,
            reconnect_cooldown: 1.0,
            ready_mode: "events".to_string(),
            ready_timeout: 10.0,
            ready_poll_interval: 0.5,
            restart_via: "auto".to_string(),
            on_hold_failure: "abort".to_string(),
            release_on_shutdown: true,
            worker_join_timeout: 5.0,
        }
    }
}

impl ForwardingHoldSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let get = |key: &str, hint: TypeHint| resolver.get(key, hint, None, None, None);
        let d = Self::default();
        Self {
            enabled: get("FORWARDING_HOLD.ENABLED", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.enabled),
            socket_path: get("FORWARDING_HOLD.SOCKET_PATH", TypeHint::Str)
                .as_str()
                .unwrap_or("")
                .to_string(),
            request_timeout: get("FORWARDING_HOLD.REQUEST_TIMEOUT", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.request_timeout),
            reconnect_cooldown: get("FORWARDING_HOLD.RECONNECT_COOLDOWN", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.reconnect_cooldown),
            ready_mode: get("FORWARDING_HOLD.READY_MODE", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.ready_mode)
                .to_string(),
            ready_timeout: get("FORWARDING_HOLD.READY_TIMEOUT", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.ready_timeout),
            ready_poll_interval: get("FORWARDING_HOLD.READY_POLL_INTERVAL", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.ready_poll_interval),
            restart_via: get("FORWARDING_HOLD.RESTART_VIA", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.restart_via)
                .to_string(),
            on_hold_failure: get("FORWARDING_HOLD.ON_HOLD_FAILURE", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.on_hold_failure)
                .to_string(),
            release_on_shutdown: get("FORWARDING_HOLD.RELEASE_ON_SHUTDOWN", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.release_on_shutdown),
            worker_join_timeout: get("FORWARDING_HOLD.WORKER_JOIN_TIMEOUT", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.worker_join_timeout),
        }
    }

    pub fn resolved_path(&self) -> String {
        let p = self.socket_path.trim();
        if !p.is_empty() {
            return p.to_string();
        }
        // The sink's default control socket location ($XDG_RUNTIME_DIR/
        // asha_pipewire_sink/control.sock).
        match std::env::var("XDG_RUNTIME_DIR") {
            Ok(xdg) if !xdg.is_empty() => PathBuf::from(xdg)
                .join("asha_pipewire_sink/control.sock")
                .to_string_lossy()
                .into_owned(),
            _ => String::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Errors and protocol values
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// The control socket is unreachable (not running, stale path).
    Unavailable(String),
    /// A request or connect exceeded its bound.
    Timeout(String),
    /// The sink answered ERR.
    Rejected(String),
    /// The response violated the grammar.
    Protocol(String),
    /// The sink has no stream control (STREAM/RESTART/SUBSCRIBE).
    Unsupported(String),
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlError::Unavailable(m) => write!(f, "control socket unavailable: {m}"),
            ControlError::Timeout(m) => write!(f, "request timed out: {m}"),
            ControlError::Rejected(m) => write!(f, "sink rejected the request: {m}"),
            ControlError::Protocol(m) => write!(f, "protocol violation: {m}"),
            ControlError::Unsupported(m) => write!(f, "sink does not support this command: {m}"),
        }
    }
}

/// The acknowledged gate state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateState {
    pub held: bool,
    pub generation: u64,
}

/// The acknowledged stream state (STREAM command / stream events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamState {
    pub state: String,
    pub generation: u64,
    pub devices: usize,
}

impl StreamState {
    pub fn ready(&self) -> bool {
        self.state == "STREAMING"
    }
}

/// The acknowledged restart outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartOutcome {
    pub result: String,
    pub generation: u64,
}

/// One parsed control response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Gate(GateState),
    Pong,
    Stream(StreamState),
    Restart(RestartOutcome),
    Volume(i8),
    Microphone(u8),
}

// ---------------------------------------------------------------------------
// The protocol boundary
// ---------------------------------------------------------------------------

impl From<proto::GateState> for GateState {
    fn from(g: proto::GateState) -> Self {
        Self {
            held: g.held,
            generation: g.generation,
        }
    }
}

impl From<proto::StreamState> for StreamState {
    fn from(s: proto::StreamState) -> Self {
        Self {
            state: s.state.as_str().to_string(),
            generation: s.generation,
            devices: s.devices,
        }
    }
}

impl From<proto::RestartOutcome> for RestartOutcome {
    fn from(r: proto::RestartOutcome) -> Self {
        Self {
            result: match r.result {
                proto::RestartResult::Accepted => "ACCEPTED",
                proto::RestartResult::Already => "ALREADY",
                proto::RestartResult::None => "NONE",
            }
            .to_string(),
            generation: r.generation,
        }
    }
}

impl From<proto::StreamEvent> for StreamEvent {
    fn from(e: proto::StreamEvent) -> Self {
        Self {
            seq: e.seq,
            shutdown: e.shutdown(),
            state: e.state.map(|state| StreamState {
                state: state.as_str().to_string(),
                generation: e.generation.unwrap_or(0),
                devices: e.devices.unwrap_or(0),
            }),
        }
    }
}

impl From<proto::Response> for Response {
    fn from(r: proto::Response) -> Self {
        match r {
            proto::Response::Pong => Response::Pong,
            proto::Response::Gate(g) => Response::Gate(g.into()),
            proto::Response::Stream(s) => Response::Stream(s.into()),
            proto::Response::Restart(r) => Response::Restart(r.into()),
            proto::Response::Volume(v) => Response::Volume(v.value),
            proto::Response::Microphone(m) => Response::Microphone(m.value),
        }
    }
}

/// Parse-time protocol errors mapped onto the application's taxonomy.
/// `Failed` at the grammar boundary is a sink rejection (`ERR ...`);
/// the transport keeps producing its own Unavailable/Timeout errors.
fn protocol_error(e: proto::ControlError) -> ControlError {
    match e {
        proto::ControlError::Unavailable { reason, .. } => ControlError::Unavailable(reason),
        proto::ControlError::Protocol(m) => ControlError::Protocol(m),
        proto::ControlError::Unsupported(m) => ControlError::Unsupported(m),
        proto::ControlError::Failed(m) => ControlError::Rejected(m),
    }
}

// ---------------------------------------------------------------------------
// The wire client: one connection, one request -> one response
// ---------------------------------------------------------------------------

/// Client for the asha_pipewire_sink forwarding-gate control socket.
/// One instance owns one connection; requests are acknowledged by the
/// native side, so a successful call means the gate state really
/// changed (or was already in the requested state). A request that
/// times out or fails leaves the connection in an unknown state, so
/// the connection is DROPPED and the next request reconnects clean.
pub struct ForwardingClient {
    path: String,
    timeout: Duration,
    stream: Option<UnixStream>,
    buf: Vec<u8>,
}

impl ForwardingClient {
    pub fn new(path: &str, timeout: f64) -> Self {
        Self {
            path: path.to_string(),
            timeout: Duration::from_secs_f64(timeout.max(0.001)),
            stream: None,
            buf: Vec::new(),
        }
    }

    pub fn connected(&self) -> bool {
        self.stream.is_some()
    }

    pub fn connect(&mut self) -> Result<(), ControlError> {
        if self.stream.is_some() {
            return Ok(());
        }
        let stream = UnixStream::connect(&self.path).map_err(|e| match e.kind() {
            std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::NotFound
            | std::io::ErrorKind::PermissionDenied => ControlError::Unavailable(format!("{}", e)),
            _ => ControlError::Unavailable(format!("{}", e)),
        })?;
        stream.set_read_timeout(Some(self.timeout)).ok();
        stream.set_write_timeout(Some(self.timeout)).ok();
        self.buf.clear();
        self.stream = Some(stream);
        Ok(())
    }

    pub fn close(&mut self) {
        self.stream = None;
        self.buf.clear();
    }

    /// Send one request line and read one response line.
    pub fn request(&mut self, command: proto::Command) -> Result<Response, ControlError> {
        self.request_line(command, command.as_str())
    }

    /// Send one request with an argument (`VOLUME -32`,
    /// `MICROPHONE 128`) and read one response line.
    pub fn request_line(
        &mut self,
        command: proto::Command,
        line: &str,
    ) -> Result<Response, ControlError> {
        self.request_raw(line)?;
        let line = self.read_line()?;
        proto::parse_response(command, &line)
            .map(Response::from)
            .map_err(protocol_error)
    }

    /// Apply one stream volume through the sink's own write path.
    pub fn set_volume(&mut self, volume: i8) -> Result<i8, ControlError> {
        let volume = volume.min(0);
        match self.request_line(proto::Command::Volume, &format!("VOLUME {volume}"))? {
            Response::Volume(v) => Ok(v),
            _ => Err(ControlError::Protocol(
                "VOLUME answered by a non-volume response".into(),
            )),
        }
    }

    /// Apply one microphone volume through the sink's own write path.
    pub fn set_microphone(&mut self, volume: u8) -> Result<u8, ControlError> {
        match self.request_line(proto::Command::Microphone, &format!("MICROPHONE {volume}"))? {
            Response::Microphone(v) => Ok(v),
            _ => Err(ControlError::Protocol(
                "MICROPHONE answered by a non-microphone response".into(),
            )),
        }
    }

    fn request_raw(&mut self, line: &str) -> Result<(), ControlError> {
        if self.stream.is_none() {
            self.connect()?;
        }
        let stream = self.stream.as_mut().expect("connected");
        let wire = format!("{line}\n");
        match stream
            .write_all(wire.as_bytes())
            .and_then(|_| stream.flush())
        {
            Ok(()) => Ok(()),
            Err(e) => {
                // The connection is in an unknown state: drop it.
                self.close();
                Err(ControlError::Unavailable(format!(
                    "write failed during '{line}': {e}"
                )))
            }
        }
    }

    /// One `\n`-terminated line, bounded by the read timeout; EOF,
    /// timeout or I/O error drops the connection (the Python contract:
    /// a response may still arrive later, so the connection is never
    /// reused after an unacknowledged request).
    fn read_line(&mut self) -> Result<String, ControlError> {
        let deadline = Instant::now() + self.timeout;
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let text = String::from_utf8_lossy(&line).trim_end().to_string();
                return Ok(text);
            }
            let stream = match self.stream.as_mut() {
                Some(s) => s,
                None => return Err(ControlError::Unavailable("connection closed".into())),
            };
            let now = Instant::now();
            if now >= deadline {
                self.close();
                return Err(ControlError::Timeout(
                    "no response line within the request bound".into(),
                ));
            }
            stream.set_read_timeout(Some(deadline - now)).ok();
            let mut byte = [0u8; 1];
            match stream.read(&mut byte) {
                Ok(0) => {
                    // EOF: the native process exited or closed the socket.
                    self.close();
                    return Err(ControlError::Unavailable(
                        "native process closed the control socket".into(),
                    ));
                }
                Ok(_) => self.buf.push(byte[0]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    self.close();
                    return Err(ControlError::Timeout("read timed out".into()));
                }
                Err(e) => {
                    self.close();
                    return Err(ControlError::Unavailable(format!("read failed: {e}")));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The stream-event subscription (its OWN connection)
// ---------------------------------------------------------------------------

/// One stream event: the atomic snapshot at subscribe time, or a later
/// transition. `shutdown` events mean the sink is going away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEvent {
    pub seq: u64,
    pub shutdown: bool,
    pub state: Option<StreamState>,
}

impl StreamEvent {
    pub fn ready(&self) -> bool {
        self.state.as_ref().is_some_and(StreamState::ready)
    }
}

/// The subscription reader over a dedicated connection (SUBSCRIBE /
/// EVENT protocol V1). The per-subscription sequence starts at the
/// snapshot (seq 1) and every later event is exactly +1; a violation
/// is a protocol error and the suspect event is never returned.
pub struct StreamEventSubscriber {
    path: String,
    timeout: Duration,
    stream: Option<UnixStream>,
    buf: Vec<u8>,
    last_seq: Option<u64>,
}

impl StreamEventSubscriber {
    pub fn new(path: &str, timeout: f64) -> Self {
        Self {
            path: path.to_string(),
            timeout: Duration::from_secs_f64(timeout.max(0.001)),
            stream: None,
            buf: Vec::new(),
            last_seq: None,
        }
    }

    /// Connect, send `SUBSCRIBE V1`, validate the acknowledgement and
    /// consume the atomic snapshot that follows it.
    pub fn subscribe(&mut self) -> Result<StreamEvent, ControlError> {
        let stream = UnixStream::connect(&self.path)
            .map_err(|e| ControlError::Unavailable(format!("{}", e)))?;
        stream.set_read_timeout(Some(self.timeout)).ok();
        stream.set_write_timeout(Some(self.timeout)).ok();
        self.stream = Some(stream);
        self.buf.clear();
        self.last_seq = None;
        let proto_version = asha_protocol::STREAM_EVENT_PROTOCOL;
        self.write_line(&format!("SUBSCRIBE V{proto_version}"))?;
        let ack = self.read_line_bounded(self.timeout)?;
        if ack.trim() != format!("OK SUBSCRIBED PROTO {proto_version}") {
            if ack.trim().starts_with("ERR") {
                return Err(ControlError::Unsupported(ack.trim().to_string()));
            }
            return Err(ControlError::Protocol(ack));
        }
        // The snapshot is produced in the same dispatch as the ack.
        let snap_line = self.read_line_bounded(self.timeout)?;
        let snapshot = proto::parse_event(&snap_line)
            .map(StreamEvent::from)
            .map_err(protocol_error)?;
        if snapshot.seq != 1 {
            return Err(ControlError::Protocol(format!(
                "snapshot seq {} != 1",
                snapshot.seq
            )));
        }
        self.last_seq = Some(1);
        Ok(snapshot)
    }

    /// The next event, bounded by `bound`. Ok(None) means the bound
    /// expired without a complete line (the partial line stays
    /// buffered; re-enter with a fresh bound). EOF or a sequence
    /// violation is an error (the caller decides the reconnect
    /// policy).
    pub fn next_event(&mut self, bound: Duration) -> Result<Option<StreamEvent>, ControlError> {
        let line = match self.read_line_bounded(bound) {
            Ok(line) => line,
            Err(ControlError::Timeout(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let event = proto::parse_event(&line)
            .map(StreamEvent::from)
            .map_err(protocol_error)?;
        if let Some(last) = self.last_seq {
            if event.seq != last + 1 {
                // The native contract is violated: never return the
                // suspect event; the caller reconnects with a fresh
                // subscription and a fresh authoritative snapshot.
                self.close();
                return Err(ControlError::Protocol(format!(
                    "event seq {} does not follow {}",
                    event.seq, last
                )));
            }
        }
        self.last_seq = Some(event.seq);
        Ok(Some(event))
    }

    pub fn close(&mut self) {
        self.stream = None;
        self.buf.clear();
    }

    fn write_line(&mut self, line: &str) -> Result<(), ControlError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| ControlError::Unavailable("not connected".into()))?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| ControlError::Unavailable(format!("write failed: {e}")))
    }

    /// A `\n`-terminated line within `bound`; `WouldBlock`-style
    /// timeouts surface as `ControlError::Timeout` (partial bytes stay
    /// buffered ONLY on timeout — the caller may retry the read; any
    /// other failure closes).
    fn read_line_bounded(&mut self, bound: Duration) -> Result<String, ControlError> {
        let deadline = Instant::now() + bound;
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                return Ok(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            let stream = match self.stream.as_mut() {
                Some(s) => s,
                None => return Err(ControlError::Unavailable("connection closed".into())),
            };
            let now = Instant::now();
            if now >= deadline {
                return Err(ControlError::Timeout(
                    "event read exceeded its bound".into(),
                ));
            }
            // Small slices keep external cancellation observable; the
            // bytes survive across timeouts in self.buf.
            stream
                .set_read_timeout(Some((deadline - now).min(Duration::from_millis(500))))
                .ok();
            let mut byte = [0u8; 1];
            match stream.read(&mut byte) {
                Ok(0) => {
                    self.close();
                    return Err(ControlError::Unavailable("subscription EOF".into()));
                }
                Ok(_) => self.buf.push(byte[0]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        // A slice expiry is NOT a connection failure:
                        // the buffered partial line survives so the
                        // caller can re-enter with a fresh bound
                        // (external cancellation stays observable
                        // without losing bytes).
                        return Err(ControlError::Timeout(
                            "event read exceeded its bound".into(),
                        ));
                    }
                    // mid-line timeout: keep buffering, re-loop
                }
                Err(e) => {
                    self.close();
                    return Err(ControlError::Unavailable(format!(
                        "subscription read failed: {e}"
                    )));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The gate coordinator
// ---------------------------------------------------------------------------

/// `release_if_current` verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOutcome {
    /// The sink acknowledged OPEN.
    Released,
    /// A newer hold (or the guard) refused; nothing was sent.
    Stale,
    /// The release was attempted but not acknowledged.
    Failed,
}

/// `wait_stream_ready` verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyOutcome {
    Ready,
    Timeout,
    Cancelled,
    Unavailable,
    Unsupported,
}

/// The resolved restart mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartMode {
    Native,
    Gatt,
}

struct Inner {
    held: Option<bool>,
    stream_supported: Option<bool>,
    last_failed_connect: Option<Instant>,
    client: Option<ForwardingClient>,
    shutdown: bool,
    hold_token: Option<u64>,
    hold_baseline: Option<u64>,
    epoch: u64,
}

/// The forwarding-gate coordinator: acknowledged requests for the ASHA
/// stream-control engine, one control connection, epochs for
/// release_if_current, a reconnect cooldown and an honest shutdown
/// release. Thread-safe; no method blocks unbounded.
pub struct ForwardingGate {
    pub settings: ForwardingHoldSettings,
    logger: Logger,
    path: String,
    inner: Mutex<Inner>,
    /// Serializes hold()/release() round trips and their epoch checks
    /// so a release can never be sent after a newer hold began.
    op_lock: Mutex<()>,
}

impl ForwardingGate {
    pub fn new(settings: ForwardingHoldSettings, logger: Logger) -> Self {
        let path = settings.resolved_path();
        Self {
            settings,
            logger,
            path,
            inner: Mutex::new(Inner {
                held: None,
                stream_supported: None,
                last_failed_connect: None,
                client: None,
                shutdown: false,
                hold_token: None,
                hold_baseline: None,
                epoch: 0,
            }),
            op_lock: Mutex::new(()),
        }
    }

    pub fn socket_path(&self) -> &str {
        &self.path
    }

    /// Run one acknowledged request through the (single) client
    /// connection, enforcing the reconnect cooldown. Every outcome is
    /// logged exactly once here. Failure semantics: any failure resets
    /// the held-knowledge to unknown and drops the client (a new
    /// connection may reach a different, restarted sink).
    fn request(&self, command: proto::Command, reason: &str) -> Result<Response, ControlError> {
        let cmd = command.as_str();
        let timeout = self.settings.request_timeout;
        let cooldown = self.settings.reconnect_cooldown;
        let client = {
            let mut inner = self.inner.lock().unwrap();
            if inner.shutdown {
                return Err(ControlError::Unavailable("coordinator is shut down".into()));
            }
            let needs_connect = inner.client.as_ref().map_or(true, |c| !c.connected());
            if needs_connect {
                if cooldown > 0.0 {
                    if let Some(last) = inner.last_failed_connect {
                        let elapsed = last.elapsed().as_secs_f64();
                        if elapsed < cooldown {
                            return Err(ControlError::Unavailable(format!(
                                "connect cooldown after the previous failure ({:.1}s remaining)",
                                cooldown - elapsed
                            )));
                        }
                    }
                }
                let mut client = ForwardingClient::new(&self.path, timeout);
                match client.connect() {
                    Ok(()) => {
                        inner.client = Some(client);
                    }
                    Err(e) => {
                        inner.last_failed_connect = Some(Instant::now());
                        self.logger.info(&format!(
                            "[FORWARDING-HOLD] {cmd} ({reason}) not acknowledged: control socket unavailable: {e}"
                        ));
                        return Err(e);
                    }
                }
            }
            // The client handle is taken out for the I/O; wire exchanges
            // are serialized by holding the coordinator's inner lock only
            // for the handoff and doing the I/O under a dedicated request
            // mutex — here: the op_lock is NOT taken for queries, so we
            // use a per-call take/return cycle guarded by inner.
            inner.client.take()
        };

        let mut client = match client {
            Some(c) => c,
            None => {
                // Another thread took it; reconnect on the next call.
                self.logger.info(&format!(
                    "[FORWARDING-HOLD] {cmd} ({reason}) not acknowledged: client busy"
                ));
                return Err(ControlError::Unavailable("client busy".into()));
            }
        };
        let result = client.request(command);
        let response = match result {
            Ok(resp) => resp,
            Err(ControlError::Unsupported(e)) => {
                // The sink is reachable and well-behaved; it just has
                // no stream control. NOT a transport failure: keep the
                // connection and the held-knowledge, remember the
                // capability (the Python contract).
                let mut inner = self.inner.lock().unwrap();
                inner.stream_supported = Some(false);
                inner.client = Some(client);
                self.logger.info(&format!(
                    "[FORWARDING-HOLD] {cmd} ({reason}) not supported by this sink: {e}"
                ));
                return Err(ControlError::Unsupported(e));
            }
            Err(e) => {
                // Any other failure: reset knowledge, drop the
                // connection. The reconnect cooldown arms ONLY for
                // transport-unavailable failures (the Python contract:
                // ControlUnavailableError arms it, plain ControlError
                // does not — a timeout must not rate-limit the next
                // attempt).
                client.close();
                let transport = matches!(e, ControlError::Unavailable(_));
                let mut inner = self.inner.lock().unwrap();
                inner.held = None;
                inner.hold_token = None;
                inner.hold_baseline = None;
                inner.stream_supported = None;
                inner.client = None;
                if transport {
                    inner.last_failed_connect = Some(Instant::now());
                }
                self.logger.info(&format!(
                    "[FORWARDING-HOLD] {cmd} ({reason}) not acknowledged: {e}"
                ));
                return Err(e);
            }
        };
        {
            let mut inner = self.inner.lock().unwrap();
            match (&response, command) {
                (
                    Response::Gate(g),
                    proto::Command::Hold | proto::Command::Release | proto::Command::State,
                ) => {
                    inner.held = Some(g.held);
                }
                (Response::Stream(_), proto::Command::Stream) => {
                    inner.stream_supported = Some(true);
                }
                (Response::Restart(_), proto::Command::Restart) => {
                    inner.stream_supported = Some(true);
                }
                _ => {}
            }
            inner.client = Some(client);
        }
        self.logger.debug(&format!(
            "[FORWARDING-HOLD] {cmd} ({reason}) acknowledged: {response:?}"
        ));
        Ok(response)
    }

    /// Request HOLD and require the sink's acknowledgement. True only
    /// when the sink answered OK HELD. Every call starts a new epoch,
    /// which invalidates the release token of any older operation; on
    /// success the sink's stream generation is recorded as the
    /// readiness baseline (unless RESTART_VIA=gatt, which never uses
    /// native readiness).
    pub fn hold(&self, reason: &str) -> bool {
        let _op = self.op_lock.lock().unwrap();
        let epoch = {
            let mut inner = self.inner.lock().unwrap();
            inner.epoch += 1;
            inner.epoch
        };
        let state = match self.request(proto::Command::Hold, reason) {
            Ok(Response::Gate(g)) => g,
            Ok(_) => return false,
            Err(ControlError::Unsupported(e)) => {
                self.logger.info(&format!(
                    "[FORWARDING-HOLD] HOLD ({reason}) not supported by this sink: {e}"
                ));
                return false;
            }
            Err(_) => return false,
        };
        if !state.held {
            return false;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.hold_token = Some(epoch);
        }
        if self.settings.restart_via != "gatt" {
            self.mark_stream_baseline();
        }
        true
    }

    /// Epoch of the last acknowledged hold (None when not held by us).
    pub fn hold_token(&self) -> Option<u64> {
        self.inner.lock().unwrap().hold_token
    }

    /// Stream generation the sink reported at the hold, or None.
    pub fn stream_baseline(&self) -> Option<u64> {
        self.inner.lock().unwrap().hold_baseline
    }

    /// (Re)capture the sink's current stream generation as the
    /// readiness baseline. None when the sink has no stream control or
    /// is unreachable (readiness is then decided by the caller's
    /// fallback).
    pub fn mark_stream_baseline(&self) -> Option<u64> {
        let generation = self.query_stream().map(|s| s.generation);
        self.inner.lock().unwrap().hold_baseline = generation;
        generation
    }

    /// Unconditional RELEASE (epoch-free); paths that must not open a
    /// gate for a newer close use [`release_if_current`](Self::release_if_current).
    pub fn release(&self, reason: &str) -> bool {
        self.release_if_current(None, None, reason) == ReleaseOutcome::Released
    }

    /// RELEASE only if `token` is still the current hold epoch and the
    /// `guard` (re-evaluated under the operation lock right before the
    /// wire request) still returns true. Returns Released / Stale
    /// (nothing was sent) / Failed (not acknowledged). A token of None
    /// skips the epoch check.
    pub fn release_if_current(
        &self,
        token: Option<u64>,
        guard: Option<&dyn Fn() -> bool>,
        reason: &str,
    ) -> ReleaseOutcome {
        let _op = self.op_lock.lock().unwrap();
        if let Some(token) = token {
            let inner = self.inner.lock().unwrap();
            if inner.hold_token != Some(token) || inner.epoch != token {
                drop(inner);
                self.logger.info(&format!(
                    "[FORWARDING-HOLD] release ({reason}) refused: a newer hold superseded this operation (token {token}, current {:?})",
                    self.inner.lock().unwrap().hold_token
                ));
                return ReleaseOutcome::Stale;
            }
        }
        if let Some(guard) = guard {
            let still_current =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false);
            if !still_current {
                self.logger.info(&format!(
                    "[FORWARDING-HOLD] release ({reason}) refused: the operation was superseded before the release was sent"
                ));
                return ReleaseOutcome::Stale;
            }
        }
        let state = match self.request(proto::Command::Release, reason) {
            Ok(Response::Gate(g)) => g,
            Ok(_) => return ReleaseOutcome::Failed,
            Err(_) => return ReleaseOutcome::Failed,
        };
        if state.held {
            return ReleaseOutcome::Failed;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.hold_token = None;
            inner.hold_baseline = None;
        }
        ReleaseOutcome::Released
    }

    /// One acknowledged STATE round trip, or None when unavailable.
    pub fn query_state(&self) -> Option<GateState> {
        match self.request(proto::Command::State, "query") {
            Ok(Response::Gate(g)) => Some(g),
            _ => None,
        }
    }

    /// One acknowledged STREAM round trip, or None when the sink is
    /// unreachable or has no stream control.
    pub fn query_stream(&self) -> Option<StreamState> {
        match self.request(proto::Command::Stream, "query") {
            Ok(Response::Stream(s)) => Some(s),
            _ => None,
        }
    }

    /// Ask the sink to restart the ASHA stream through its own
    /// lifecycle; None when not acknowledged.
    pub fn restart_stream(&self) -> Option<RestartOutcome> {
        match self.request(proto::Command::Restart, "stream-restart") {
            Ok(Response::Restart(r)) => Some(r),
            _ => None,
        }
    }

    /// True/False once the sink answered (or refused) STREAM; None
    /// while unknown.
    pub fn stream_supported(&self) -> Option<bool> {
        self.inner.lock().unwrap().stream_supported
    }

    /// 'native' or 'gatt' per RESTART_VIA and the sink's actual
    /// capability; None when the configured mode cannot be honoured.
    pub fn resolve_restart_mode(&self) -> Option<RestartMode> {
        let want = self.settings.restart_via.as_str();
        if want == "gatt" {
            return Some(RestartMode::Gatt);
        }
        if self.query_stream().is_some() {
            return Some(RestartMode::Native);
        }
        if want == "auto" && self.stream_supported() == Some(false) {
            return Some(RestartMode::Gatt);
        }
        None
    }

    /// True/False per the last sink-acknowledged request; None unknown.
    pub fn held_by_us(&self) -> Option<bool> {
        self.inner.lock().unwrap().held
    }

    /// Check that the control interface answers.
    pub fn ping(&self) -> bool {
        matches!(
            self.request(proto::Command::Ping, "ping"),
            Ok(Response::Pong)
        )
    }

    /// Wait until the sink reports a NEW ready stream: state STREAMING
    /// and a generation strictly newer than `baseline`. Never opens the
    /// gate — the caller decides, with release_if_current(), after a
    /// Ready. Event-driven by default (READY_MODE='events'); the
    /// legacy polling only when explicitly selected.
    pub fn wait_stream_ready(
        &self,
        baseline: Option<u64>,
        cancelled: Option<&dyn Fn() -> bool>,
        timeout: Option<f64>,
    ) -> ReadyOutcome {
        if self.settings.ready_mode == "poll" {
            return self.wait_ready_poll(baseline, cancelled, timeout);
        }
        self.wait_ready_events(baseline, cancelled, timeout)
    }

    fn event_qualifies(event: &StreamEvent, baseline: Option<u64>) -> bool {
        event.ready()
            && baseline.map_or(true, |b| {
                event.state.as_ref().map_or(0, |s| s.generation) > b
            })
    }

    fn wait_ready_events(
        &self,
        baseline: Option<u64>,
        cancelled: Option<&dyn Fn() -> bool>,
        timeout: Option<f64>,
    ) -> ReadyOutcome {
        let ready_timeout = timeout.unwrap_or(self.settings.ready_timeout);
        let deadline = Instant::now() + Duration::from_secs_f64(ready_timeout.max(0.001));
        let reconnect_pause = Duration::from_secs_f64(self.settings.reconnect_cooldown.max(0.05));
        let mut ever_connected = false;
        loop {
            if let Some(c) = cancelled {
                if c() {
                    return ReadyOutcome::Cancelled;
                }
            }
            if self.inner.lock().unwrap().shutdown {
                return ReadyOutcome::Cancelled;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return if ever_connected {
                    ReadyOutcome::Timeout
                } else {
                    ReadyOutcome::Unavailable
                };
            }
            let mut subscriber =
                StreamEventSubscriber::new(&self.path, self.settings.request_timeout);
            let outcome = (|| -> Result<ReadyOutcome, ControlError> {
                let snapshot = subscriber.subscribe()?;
                ever_connected = true;
                if Self::event_qualifies(&snapshot, baseline) {
                    return Ok(ReadyOutcome::Ready);
                }
                loop {
                    if let Some(c) = cancelled {
                        if c() {
                            return Ok(ReadyOutcome::Cancelled);
                        }
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Ok(ReadyOutcome::Timeout);
                    }
                    // Bounded slices keep external cancellation
                    // observable; a slice expiry keeps the partial
                    // line buffered inside the subscriber.
                    let event =
                        match subscriber.next_event(remaining.min(Duration::from_millis(250)))? {
                            Some(event) => event,
                            None => continue,
                        };
                    if event.shutdown {
                        // The sink is going away: unavailability, never
                        // readiness — reconnect with a fresh snapshot.
                        return Err(ControlError::Unavailable("sink reported SHUTDOWN".into()));
                    }
                    if Self::event_qualifies(&event, baseline) {
                        return Ok(ReadyOutcome::Ready);
                    }
                    // Not STREAMING, or a stale generation: keep waiting.
                }
            })();
            match outcome {
                Ok(verdict) => {
                    subscriber.close();
                    return verdict;
                }
                Err(ControlError::Unsupported(_)) => {
                    subscriber.close();
                    // Explicit, never a silent poll fallback.
                    return ReadyOutcome::Unsupported;
                }
                Err(_) => {
                    // Transient: reconnect below, within the deadline,
                    // paced by the reconnect cooldown; always a fresh
                    // snapshot before trusting readiness again.
                    subscriber.close();
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return if ever_connected {
                    ReadyOutcome::Timeout
                } else {
                    ReadyOutcome::Unavailable
                };
            }
            std::thread::sleep(reconnect_pause.min(remaining));
        }
    }

    fn wait_ready_poll(
        &self,
        baseline: Option<u64>,
        cancelled: Option<&dyn Fn() -> bool>,
        timeout: Option<f64>,
    ) -> ReadyOutcome {
        self.logger.info(&format!(
            "[FORWARDING-HOLD] readiness by legacy STREAM polling (READY_MODE=poll, interval {:.2}s)",
            self.settings.ready_poll_interval
        ));
        let deadline = Instant::now()
            + Duration::from_secs_f64(timeout.unwrap_or(self.settings.ready_timeout).max(0.001));
        let interval = Duration::from_secs_f64(self.settings.ready_poll_interval.max(0.001));
        loop {
            if let Some(c) = cancelled {
                if c() {
                    return ReadyOutcome::Cancelled;
                }
            }
            if self.inner.lock().unwrap().shutdown {
                return ReadyOutcome::Cancelled;
            }
            match self.query_stream() {
                None => return ReadyOutcome::Unavailable,
                Some(state) => {
                    if state.ready() && baseline.map_or(true, |b| state.generation > b) {
                        return ReadyOutcome::Ready;
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return ReadyOutcome::Timeout;
            }
            std::thread::sleep(interval.min(remaining));
        }
    }

    /// Reject all new work (hold/release/query). Idempotent, cheap,
    /// never blocks.
    pub fn begin_shutdown(&self) {
        self.inner.lock().unwrap().shutdown = true;
        self.logger
            .debug("[FORWARDING-HOLD] coordinator shutdown begun");
    }

    /// Best-effort release of a held gate, close the client
    /// connection. Idempotent; bounded. The release happens only when
    /// the last acknowledged state is held-by-us AND (for native
    /// readiness modes) the sink confirms the stream is ready: opening
    /// a gate for a stream that is not ready would feed a closed
    /// stream if the sink outlives this manager.
    pub fn shutdown(&self) {
        self.begin_shutdown();
        // Take the client out exactly once for the final round trips;
        // the shutdown flag already rejects concurrent requests.
        let (needed, client) = {
            let mut inner = self.inner.lock().unwrap();
            let needed = self.settings.release_on_shutdown && inner.held == Some(true);
            (needed, inner.client.take())
        };
        if let Some(mut client) = client {
            if !needed {
                client.close();
                return;
            }
            // Bypass the shutdown rejection on purpose: this IS the
            // shutdown path.
            if self.settings.restart_via != "gatt" {
                match client.request(proto::Command::Stream) {
                    Ok(Response::Stream(s)) if !s.ready() => {
                        self.logger.warn(&format!(
                            "[FORWARDING-HOLD] shutdown release skipped: the ASHA stream is not confirmed ready ({:?}); the gate stays held",
                            s.state
                        ));
                        client.close();
                        return;
                    }
                    Ok(_) => {}
                    Err(ControlError::Unsupported(_)) => {
                        // Gate-only sink: readiness is not observable.
                    }
                    Err(e) => {
                        self.logger.warn(&format!(
                            "[FORWARDING-HOLD] shutdown release not acknowledged: {e}"
                        ));
                        self.inner.lock().unwrap().held = None;
                        return;
                    }
                }
            }
            match client.request(proto::Command::Release) {
                Ok(Response::Gate(g)) => {
                    let held = g.held;
                    self.inner.lock().unwrap().held = Some(!held);
                    self.logger.info(&format!(
                        "[FORWARDING-HOLD] shutdown release acknowledged: {}",
                        if held { "HELD" } else { "OPEN" }
                    ));
                }
                Err(e) => {
                    self.inner.lock().unwrap().held = None;
                    self.logger.warn(&format!(
                        "[FORWARDING-HOLD] shutdown release not acknowledged: {e}"
                    ));
                }
                Ok(_) => {}
            }
            client.close();
        }
    }
}
