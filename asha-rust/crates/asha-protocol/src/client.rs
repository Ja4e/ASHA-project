// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Control-socket client: request/response controller plus the persistent
//! stream-event subscriber.
//!
//! A port of `asha_forwarding_control.py` (the module the manager vendored
//! from the sink repository). One controller manages one connection;
//! requests are acknowledged by the sink, so a successful call means the
//! gate state really changed (or was already in the requested state). The
//! subscriber lives on its own connection so an asynchronous `EVENT` line
//! can never be mistaken for a command response.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::types::{
    parse_event, parse_response, Command, ControlError, GateState, MicrophoneState, RestartOutcome,
    StreamEvent, StreamState, VolumeState,
};

/// Client for the forwarding-gate control socket (one connection, one
/// request at a time; every request is idempotent).
pub struct AshaForwardingController {
    path: String,
    timeout_s: f64,
    inner: Mutex<Option<Connection>>,
}

struct Connection {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

impl AshaForwardingController {
    /// Panics (like the Python constructor's `ValueError`) if the path is
    /// empty; use [`default_path`](Self::default_path) for the sink's
    /// default socket location.
    pub fn new(socket_path: impl Into<String>) -> Self {
        let path = socket_path.into();
        assert!(!path.is_empty(), "socket_path must be a non-empty string");
        Self {
            path,
            timeout_s: crate::DEFAULT_TIMEOUT_S,
            inner: Mutex::new(None),
        }
    }

    pub fn with_timeout(mut self, timeout_s: f64) -> Self {
        self.timeout_s = timeout_s;
        self
    }

    /// Controller for the sink's default socket location
    /// (`$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock`).
    pub fn default_path() -> Result<Self, ControlError> {
        match crate::default_socket_path() {
            Some(path) => Ok(Self::new(path)),
            None => Err(ControlError::Unavailable {
                path: String::new(),
                reason: "XDG_RUNTIME_DIR is not set and no explicit socket path was given"
                    .to_string(),
            }),
        }
    }

    pub fn socket_path(&self) -> &str {
        &self.path
    }

    pub fn timeout(&self) -> f64 {
        self.timeout_s
    }

    /// Connect to the control socket. Raises `ControlError::Unavailable` if
    /// the sink is unreachable (not running, stale path, permissions).
    pub async fn connect(&self) -> Result<(), ControlError> {
        let mut guard = self.inner.lock().await;
        connect_locked(&mut guard, &self.path, self.timeout_s).await
    }

    /// Close the connection. Safe to call repeatedly.
    pub async fn close(&self) {
        let mut guard = self.inner.lock().await;
        *guard = None;
    }

    /// Hold (`true`) or release (`false`) audio forwarding.
    ///
    /// Holding stops audio from reaching the ASHA devices while the
    /// PipeWire sink keeps running; audio that arrives while held is
    /// discarded. Releasing resumes forwarding with fresh audio only. This
    /// never sends ASHA Start/Stop commands and never touches the PipeWire
    /// stream or the Bluetooth connection.
    pub async fn hold_forwarding(&self, held: bool) -> Result<GateState, ControlError> {
        let command = if held {
            Command::Hold
        } else {
            Command::Release
        };
        match self.request(command).await? {
            crate::types::Response::Gate(g) => Ok(g),
            _ => unreachable!("gate command answered by non-gate response"),
        }
    }

    /// Query the native gate state.
    pub async fn query_state(&self) -> Result<GateState, ControlError> {
        match self.request(Command::State).await? {
            crate::types::Response::Gate(g) => Ok(g),
            _ => unreachable!("gate command answered by non-gate response"),
        }
    }

    /// Query the ASHA stream lifecycle state and generation (a pure query).
    /// Raises `ControlError::Unsupported` when the sink does not implement
    /// stream control.
    pub async fn query_stream(&self) -> Result<StreamState, ControlError> {
        match self.request(Command::Stream).await? {
            crate::types::Response::Stream(s) => Ok(s),
            _ => unreachable!("stream command answered by non-stream response"),
        }
    }

    /// Ask the sink to restart the ASHA stream through its own lifecycle.
    /// Idempotent: a restart already in flight is reported as `ALREADY` and
    /// never produces a second ACP Start. This only initiates the sequence;
    /// poll [`query_stream`](Self::query_stream) for readiness.
    pub async fn restart_stream(&self) -> Result<RestartOutcome, ControlError> {
        match self.request(Command::Restart).await? {
            crate::types::Response::Restart(r) => Ok(r),
            _ => unreachable!("restart command answered by non-restart response"),
        }
    }

    /// Apply one stream volume to every live side through the sink's own
    /// lifecycle. Returns the value the sink applied (positive requests are
    /// clamped to 0). The response acknowledges the sink's write, not the
    /// aid's: confirm with a characteristic read before persisting.
    pub async fn set_volume(&self, volume: i8) -> Result<VolumeState, ControlError> {
        let line = format!("VOLUME {}", volume.min(0));
        match self.request_line(Command::Volume, &line).await? {
            crate::types::Response::Volume(v) => Ok(v),
            _ => unreachable!("volume command answered by non-volume response"),
        }
    }

    /// Apply one microphone volume (0..=255) to every live side through
    /// the sink's own lifecycle. Returns the value the sink applied. The
    /// response acknowledges the sink's write, not the aid's: confirm
    /// with a characteristic read before persisting.
    pub async fn set_microphone(&self, volume: u8) -> Result<MicrophoneState, ControlError> {
        let line = format!("MICROPHONE {volume}");
        match self.request_line(Command::Microphone, &line).await? {
            crate::types::Response::Microphone(v) => Ok(v),
            _ => unreachable!("microphone command answered by non-microphone response"),
        }
    }

    /// Check that the control interface answers.
    pub async fn ping(&self) -> Result<(), ControlError> {
        self.request(Command::Ping).await.map(|_| ())
    }

    async fn request(&self, command: Command) -> Result<crate::types::Response, ControlError> {
        self.request_line(command, command.as_str()).await
    }

    async fn request_line(
        &self,
        command: Command,
        line: &str,
    ) -> Result<crate::types::Response, ControlError> {
        let mut guard = self.inner.lock().await;
        if guard.is_none() {
            connect_locked(&mut guard, &self.path, self.timeout_s).await?;
        }
        let line = exchange_locked(&mut guard, line, self.timeout_s).await?;
        parse_response(command, &line)
    }
}

async fn connect_locked(
    slot: &mut Option<Connection>,
    path: &str,
    timeout_s: f64,
) -> Result<(), ControlError> {
    if slot.is_some() {
        return Ok(());
    }
    let stream = timeout(duration(timeout_s), UnixStream::connect(path))
        .await
        .map_err(|_| ControlError::Failed(format!("connect to {path} timed out")))?
        .map_err(|e| unavailable(path, &e))?;
    let (reader, writer) = stream.into_split();
    *slot = Some(Connection {
        reader: BufReader::new(reader),
        writer,
    });
    Ok(())
}

fn unavailable(path: &str, e: &std::io::Error) -> ControlError {
    ControlError::Unavailable {
        path: path.to_string(),
        reason: e.to_string(),
    }
}

fn duration(secs: f64) -> Duration {
    Duration::from_secs_f64(secs.max(0.001))
}

/// One request line -> one response line. A timeout or I/O error drops the
/// connection (a late response can never be misread as the next answer).
async fn exchange_locked(
    slot: &mut Option<Connection>,
    command: &str,
    timeout_s: f64,
) -> Result<String, ControlError> {
    let deadline = duration(timeout_s);
    let write = timeout(deadline, async {
        let conn = slot.as_mut().expect("caller ensures a connection");
        conn.writer
            .write_all(format!("{command}\n").as_bytes())
            .await?;
        conn.writer.flush().await
    })
    .await;
    match write {
        Err(_) => {
            *slot = None;
            return Err(ControlError::Failed(format!(
                "'{command}' timed out after {timeout_s}s"
            )));
        }
        Ok(Err(e)) => {
            *slot = None;
            return Err(ControlError::Failed(format!(
                "I/O error during '{command}': {e}"
            )));
        }
        Ok(Ok(())) => {}
    }

    let mut line = String::new();
    let read = timeout(deadline, {
        let conn = slot.as_mut().expect("connection still present");
        conn.reader.read_line(&mut line)
    })
    .await;
    match read {
        Err(_) => {
            *slot = None;
            Err(ControlError::Failed(format!(
                "'{command}' timed out after {timeout_s}s"
            )))
        }
        Ok(Err(e)) => {
            *slot = None;
            Err(ControlError::Failed(format!(
                "I/O error during '{command}': {e}"
            )))
        }
        Ok(Ok(0)) => {
            // EOF: the native process exited (or closed the socket).
            *slot = None;
            Err(ControlError::Failed(format!(
                "native process closed the control socket during '{command}'"
            )))
        }
        Ok(Ok(_)) => Ok(line),
    }
}

/// Persistent stream-state event subscription (the SUBSCRIBE/EVENT
/// extension, protocol V1).
///
/// The subscription lives on its OWN connection to the control socket, so
/// the command grammar of [`AshaForwardingController`] is untouched and an
/// asynchronous `EVENT` line can never be mistaken for a command response.
/// Lifecycle is explicit, with no implicit reconnection: `subscribe()`
/// returns the initial snapshot; `next_event()` has NO client-side idle
/// timeout (a silent subscription is a healthy idle subscription; the
/// caller bounds the wait); `unsubscribe()` keeps the connection.
pub struct StreamEventSubscriber {
    path: String,
    timeout_s: f64,
    inner: Mutex<SubscriberState>,
}

struct SubscriberState {
    connection: Option<Connection>,
    /// Sequence tracker of the CURRENT subscription: `None` until a
    /// validated snapshot arms it, then the last accepted seq. Each
    /// `subscribe()` re-arms it at the new snapshot so events of different
    /// subscriptions can never be confused.
    last_seq: Option<u64>,
}

impl StreamEventSubscriber {
    pub fn new(socket_path: impl Into<String>) -> Self {
        let path = socket_path.into();
        assert!(!path.is_empty(), "socket_path must be a non-empty string");
        Self {
            path,
            timeout_s: crate::DEFAULT_TIMEOUT_S,
            inner: Mutex::new(SubscriberState {
                connection: None,
                last_seq: None,
            }),
        }
    }

    pub fn with_timeout(mut self, timeout_s: f64) -> Self {
        self.timeout_s = timeout_s;
        self
    }

    pub fn socket_path(&self) -> &str {
        &self.path
    }

    /// Connect (if needed) and subscribe. Returns the initial snapshot.
    ///
    /// The snapshot is produced in the same dispatch as the acknowledgement,
    /// so no transition can be lost in between; it is NOT readiness by
    /// itself. Raises `Unsupported` when the sink has no event protocol
    /// (callers must fail explicitly, never silently fall back to polling).
    pub async fn subscribe(&self) -> Result<StreamEvent, ControlError> {
        let mut state = self.inner.lock().await;
        if state.connection.is_none() {
            let mut slot = None;
            connect_locked(&mut slot, &self.path, self.timeout_s).await?;
            state.connection = slot;
        }
        let line =
            exchange_subscribe(&mut state.connection, "SUBSCRIBE V1", self.timeout_s).await?;
        let resp = line.trim();
        if resp == "ERR NO_STREAM_CONTROL" {
            state.connection = None;
            return Err(ControlError::Unsupported(format!(
                "sink does not support the stream event protocol: {resp}"
            )));
        }
        let parts: Vec<&str> = resp.split_whitespace().collect();
        if !(parts.len() == 4
            && parts[0] == "OK"
            && parts[1] == "SUBSCRIBED"
            && parts[2] == "PROTO")
        {
            state.connection = None;
            return Err(ControlError::Protocol(format!(
                "unrecognized answer to SUBSCRIBE: {resp:?}"
            )));
        }
        let proto: u64 = match parts[3].parse() {
            Ok(p) => p,
            Err(_) => {
                state.connection = None;
                return Err(ControlError::Protocol(format!(
                    "unrecognized SUBSCRIBE protocol: {resp:?}"
                )));
            }
        };
        if proto != crate::STREAM_EVENT_PROTOCOL {
            state.connection = None;
            return Err(ControlError::Protocol(format!(
                "sink speaks event protocol V{proto}, this client speaks V{}",
                crate::STREAM_EVENT_PROTOCOL
            )));
        }
        // A fresh subscription restarts the per-subscription sequence; the
        // snapshot is validated as the FIRST event of THIS subscription.
        state.last_seq = None;
        // The snapshot follows the acknowledgement atomically, so it keeps
        // the command timeout.
        read_event_locked(&mut state, Some(self.timeout_s)).await
    }

    /// The next stream-state event.
    ///
    /// The read has NO client-side idle timeout: liveness is bounded by the
    /// transport (a dead sink surfaces as EOF) and by the CALLER, which
    /// applies its own deadline. Raises `Failed` on EOF/connection loss and
    /// `Protocol` on a malformed line or a sequence-integrity violation; in
    /// both cases the subscription is closed.
    pub async fn next_event(&self) -> Result<StreamEvent, ControlError> {
        let mut state = self.inner.lock().await;
        if state.connection.is_none() {
            return Err(ControlError::Failed(
                "event subscription is not connected".to_string(),
            ));
        }
        read_event_locked(&mut state, None).await
    }

    /// Remove the subscription; the connection stays open. Idempotent for
    /// an already-unsubscribed or closed connection.
    pub async fn unsubscribe(&self) -> Result<(), ControlError> {
        let mut state = self.inner.lock().await;
        if state.connection.is_none() {
            return Ok(());
        }
        let line = exchange_subscribe(&mut state.connection, "UNSUBSCRIBE", self.timeout_s).await?;
        let resp = line.trim();
        if resp == "OK UNSUBSCRIBED" || resp == "ERR NOT_SUBSCRIBED" {
            return Ok(());
        }
        state.connection = None;
        Err(ControlError::Protocol(format!(
            "unrecognized answer to UNSUBSCRIBE: {resp:?}"
        )))
    }

    /// Close the connection (which also removes the subscription on the
    /// sink side). Safe to call repeatedly.
    pub async fn close(&self) {
        let mut state = self.inner.lock().await;
        state.connection = None;
        state.last_seq = None;
    }
}

/// Like [`exchange_locked`] but discards `EVENT ` lines read during the
/// handshake: they are stale leftovers of a PREVIOUS subscription on this
/// connection and carry no current-subscription meaning.
async fn exchange_subscribe(
    slot: &mut Option<Connection>,
    command: &str,
    timeout_s: f64,
) -> Result<String, ControlError> {
    let deadline = duration(timeout_s);
    let write = timeout(deadline, async {
        let conn = slot.as_mut().expect("caller ensures a connection");
        conn.writer
            .write_all(format!("{command}\n").as_bytes())
            .await?;
        conn.writer.flush().await
    })
    .await;
    match write {
        Err(_) => {
            *slot = None;
            return Err(ControlError::Failed(format!(
                "'{command}' timed out after {timeout_s}s"
            )));
        }
        Ok(Err(e)) => {
            *slot = None;
            return Err(ControlError::Failed(format!(
                "I/O error during '{command}': {e}"
            )));
        }
        Ok(Ok(())) => {}
    }
    loop {
        let mut line = String::new();
        let read = timeout(deadline, {
            let conn = slot.as_mut().expect("connection still present");
            conn.reader.read_line(&mut line)
        })
        .await;
        match read {
            Err(_) => {
                *slot = None;
                return Err(ControlError::Failed(format!(
                    "'{command}' timed out after {timeout_s}s"
                )));
            }
            Ok(Err(e)) => {
                *slot = None;
                return Err(ControlError::Failed(format!(
                    "I/O error during '{command}': {e}"
                )));
            }
            Ok(Ok(0)) => {
                *slot = None;
                return Err(ControlError::Failed(format!(
                    "native process closed the control socket during '{command}'"
                )));
            }
            Ok(Ok(_)) => {
                if line.starts_with("EVENT ") {
                    continue;
                }
                return Ok(line);
            }
        }
    }
}

/// Read and strictly validate one EVENT line. Anything malformed is a
/// protocol error, never silently ignored, and any violation — malformed
/// line or sequence regression — CLOSES the connection, because an event
/// stream whose integrity is broken can never be trusted for readiness
/// again. `timeout` bounds the read like a command round trip when given
/// (the atomic snapshot of the subscribe handshake); `None` waits
/// indefinitely.
async fn read_event_locked(
    state: &mut SubscriberState,
    timeout_s: Option<f64>,
) -> Result<StreamEvent, ControlError> {
    let Some(conn) = state.connection.as_mut() else {
        return Err(ControlError::Failed(
            "event subscription is not connected".to_string(),
        ));
    };
    let mut line = String::new();
    let read = match timeout_s {
        Some(secs) => match timeout(duration(secs), conn.reader.read_line(&mut line)).await {
            Err(_) => {
                state.connection = None;
                return Err(ControlError::Failed(format!(
                    "stream event read timed out after {secs}s"
                )));
            }
            Ok(r) => r,
        },
        None => conn.reader.read_line(&mut line).await,
    };
    match read {
        Err(e) => {
            state.connection = None;
            Err(ControlError::Failed(format!(
                "native process dropped the event connection: {e}"
            )))
        }
        Ok(0) => {
            state.connection = None;
            Err(ControlError::Failed(
                "native process closed the event connection".to_string(),
            ))
        }
        Ok(_) => {
            let event = match parse_event(&line) {
                Ok(ev) => ev,
                Err(err) => {
                    state.connection = None;
                    return Err(err);
                }
            };
            // Sequence integrity: the snapshot is seq 1 and every event --
            // SHUTDOWN included -- is exactly the previous number + 1.
            let expected = state.last_seq.map_or(1, |s| s + 1);
            if event.seq != expected {
                state.connection = None;
                return Err(ControlError::Protocol(format!(
                    "stream event sequence violation: expected SEQ {expected}, got SEQ {} ({event}); \
                     the subscription is closed, recovery requires a fresh subscription and snapshot",
                    event.seq
                )));
            }
            state.last_seq = Some(event.seq);
            Ok(event)
        }
    }
}

#[allow(dead_code)]
fn _assert_traits() {
    fn is_send_sync<T: Send + Sync>() {}
    is_send_sync::<Arc<AshaForwardingController>>();
    is_send_sync::<AshaForwardingController>();
    is_send_sync::<StreamEventSubscriber>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_path_is_rejected() {
        let result = std::panic::catch_unwind(|| AshaForwardingController::new(""));
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn unavailable_socket_maps_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.sock");
        let controller = AshaForwardingController::new(path.to_str().unwrap());
        let err = controller.ping().await.unwrap_err();
        assert!(
            matches!(err, ControlError::Unavailable { .. }),
            "got {err:?}"
        );
    }

    // The full roundtrip behavior (pipelining, events, seq violations,
    // stale lines, unsupported sinks) is exercised end-to-end against the
    // real server in crates/asha-protocol/src/server.rs integration tests.
    #[test]
    fn client_module_is_referenced_by_integration_suite() {}
}
