// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The forwarding-gate wire client and stream-event subscriber.

use super::*;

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
        self.request_raw(command)?;
        let line = self.read_line()?;
        proto::parse_response(command, &line)
            .map(Response::from)
            .map_err(protocol_error)
    }

    fn request_raw(&mut self, command: proto::Command) -> Result<(), ControlError> {
        if self.stream.is_none() {
            self.connect()?;
        }
        let Some(stream) = self.stream.as_mut() else {
            return Err(ControlError::Unavailable(
                "control connection unavailable".to_owned(),
            ));
        };
        let wire = format!("{}\n", command.as_str());
        match stream
            .write_all(wire.as_bytes())
            .and_then(|_| stream.flush())
        {
            Ok(()) => Ok(()),
            Err(e) => {
                // The connection is in an unknown state: drop it.
                self.close();
                Err(ControlError::Unavailable(format!(
                    "write failed during '{}': {e}",
                    command.as_str()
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
