// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request-handling half of the control server.
//!
//! A direct port of `ControlServer.cxx::HandleRequest` /
//! `HandleControlLineLocked` / `SubscribeClientLocked` /
//! `UnsubscribeClientLocked` / `QueueEventLocked` /
//! `PublishStreamEventLocked`, expressed as a pure state machine over one
//! connection plus a shared publication dispatcher, so the grammar is
//! unit-testable without sockets (mirroring `test_ControlServer.cxx`, which
//! drives `HandleRequest` as a pure function).

use crate::gate::{Gate, StreamControl};
use crate::types::{format_stream_view, StreamView};

/// Longest accepted request line; a connection whose input buffer exceeds
/// twice this is answered `ERR LINE_TOO_LONG` and closed.
pub const MAX_LINE: usize = 128;

/// A subscribed client whose pending event bytes exceed this is considered
/// stalled and disconnected (it must reconnect and resubscribe).
pub const MAX_EVENT_BACKLOG: usize = 8192;

/// One line of output the connection should send, plus whether producing it
/// terminated the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputLine {
    pub line: String,
    pub close: bool,
}

/// Per-connection protocol state (subscription bookkeeping).
#[derive(Debug, Default)]
pub struct ConnectionProto {
    subscribed: bool,
    event_seq: u64,
    has_view: bool,
    last_view: Option<StreamView>,
    pending_event_bytes: usize,
}

impl ConnectionProto {
    /// Handle one complete request line. Returns the response lines to send
    /// in order (a `SUBSCRIBE` produces its ack plus the atomic snapshot
    /// event; an overlong... no — overlong detection is the transport's
    /// job via [`MAX_LINE`]).
    pub fn handle_line(
        &mut self,
        line: &str,
        gate: &dyn Gate,
        streams: Option<&dyn StreamControl>,
    ) -> Vec<OutputLine> {
        let req = line.trim().to_ascii_uppercase();
        // Per-connection commands first; everything else (including the
        // empty line) falls through to the pure request handler so the
        // base protocol is untouched.
        if req == "SUBSCRIBE" || req.starts_with("SUBSCRIBE ") {
            let args = req.get(10..).unwrap_or("");
            return self.subscribe(args, streams);
        }
        if req == "UNSUBSCRIBE" {
            return self.unsubscribe(streams);
        }
        vec![handle_request(&req, gate, streams)]
    }

    fn subscribe(&mut self, args: &str, streams: Option<&dyn StreamControl>) -> Vec<OutputLine> {
        let Some(streams) = streams else {
            return vec![err("ERR NO_STREAM_CONTROL")];
        };
        // Protocol negotiation: only V1 exists. A bare SUBSCRIBE means V1.
        let version = args.trim().to_ascii_uppercase();
        if !version.is_empty() && version != "V1" && version != "1" {
            return vec![err(format!("ERR UNSUPPORTED_PROTO {version}"))];
        }
        if self.subscribed {
            return vec![err("ERR ALREADY_SUBSCRIBED")];
        }
        // Atomic subscribe-and-snapshot: registration and the snapshot
        // happen in this one dispatch (the caller serializes dispatch with
        // publications), so no transition can be lost in between; a
        // successful subscription is NOT readiness — the consumer evaluates
        // the snapshot against its own baseline.
        self.subscribed = true;
        self.event_seq = 0;
        self.has_view = false;
        self.last_view = None;
        let view = streams.view_stream();
        let mut out = vec![ok("OK SUBSCRIBED PROTO 1")];
        out.push(self.queue_event(&view));
        out
    }

    fn unsubscribe(&mut self, streams: Option<&dyn StreamControl>) -> Vec<OutputLine> {
        let _ = streams; // UNSUBSCRIBE is meaningful even without stream control
        if !self.subscribed {
            return vec![err("ERR NOT_SUBSCRIBED")];
        }
        self.subscribed = false;
        self.has_view = false;
        vec![ok("OK UNSUBSCRIBED")]
    }

    /// Queue one event line, assigning the per-subscription sequence number.
    fn queue_event(&mut self, view: &StreamView) -> OutputLine {
        self.event_seq += 1;
        self.last_view = Some(*view);
        self.has_view = true;
        ok(format!(
            "EVENT V1 SEQ {} {}",
            self.event_seq,
            format_stream_view(view)
        ))
    }

    /// The terminal best-effort `SHUTDOWN` event: same sequence discipline
    /// as a state event (the client validates it like any other).
    pub fn queue_shutdown(&mut self) -> Option<OutputLine> {
        if !self.subscribed {
            return None;
        }
        self.event_seq += 1;
        Some(ok(format!("EVENT V1 SEQ {} SHUTDOWN", self.event_seq)))
    }

    /// Deliver one publication to this connection: identical consecutive
    /// views are never re-emitted; a subscriber whose backlog exceeds
    /// [`MAX_EVENT_BACKLOG`] is disconnected.
    pub fn publish(&mut self, view: &StreamView) -> Vec<OutputLine> {
        if !self.subscribed {
            return Vec::new();
        }
        if let Some(last) = self.last_view {
            if self.has_view && last == *view {
                return Vec::new(); // no information change
            }
        }
        let line = self.queue_event(view);
        self.pending_event_bytes += line.line.len();
        if self.pending_event_bytes > MAX_EVENT_BACKLOG {
            // The subscriber stopped reading; its event stream can no longer
            // be trusted, so it is disconnected and must resubscribe with a
            // fresh snapshot.
            self.reset();
            vec![OutputLine {
                line: line.line,
                close: true,
            }]
        } else {
            vec![line]
        }
    }

    /// A publication that closes the connection still flushes its last
    /// accepted event; transport drain accounting.
    pub fn note_bytes_sent(&mut self, n: usize) {
        self.pending_event_bytes = self.pending_event_bytes.saturating_sub(n);
    }

    fn reset(&mut self) {
        self.subscribed = false;
        self.has_view = false;
        self.last_view = None;
        self.pending_event_bytes = 0;
    }
}

/// The pure request handler: `HOLD`/`RELEASE`/`STATE`/`PING`/`STREAM`/
/// `RESTART` and the error paths. `req` must already be trimmed and
/// uppercased.
pub fn handle_request(
    req: &str,
    gate: &dyn Gate,
    streams: Option<&dyn StreamControl>,
) -> OutputLine {
    if req.is_empty() {
        return err("ERR EMPTY");
    }
    if req == "PING" {
        return ok("OK PONG");
    }
    if req == "STATE" {
        let view = gate.view();
        return ok(format!(
            "OK {} GEN {}",
            if view.held { "HELD" } else { "OPEN" },
            view.generation
        ));
    }
    if req == "HOLD" {
        let gen = gate.hold();
        return ok(format!("OK HELD GEN {gen}"));
    }
    if req == "RELEASE" {
        let gen = gate.release();
        return ok(format!("OK OPEN GEN {gen}"));
    }
    if req == "STREAM" {
        let Some(streams) = streams else {
            return err("ERR NO_STREAM_CONTROL");
        };
        let view = streams.view_stream();
        return ok(format!(
            "OK STREAM {} GEN {} DEVICES {}",
            view.state.as_str(),
            view.generation,
            view.devices
        ));
    }
    if req == "RESTART" {
        let Some(streams) = streams else {
            return err("ERR NO_STREAM_CONTROL");
        };
        let result = streams.restart_stream();
        let word = match result {
            crate::types::RestartResult::Accepted => "ACCEPTED",
            crate::types::RestartResult::Already => "ALREADY",
            crate::types::RestartResult::None => "NONE",
        };
        let view = streams.view_stream();
        return ok(format!("OK RESTART {word} GEN {}", view.generation));
    }
    if req == "VOLUME" || req.starts_with("VOLUME ") {
        let Some(streams) = streams else {
            return err("ERR NO_STREAM_CONTROL");
        };
        // Exactly one signed byte argument: "VOLUME -32". An empty or
        // malformed argument never reaches the sink.
        let arg = req["VOLUME".len()..].trim();
        let Ok(value) = arg.parse::<i8>() else {
            return err("ERR VOLUME_VALUE");
        };
        let value = value.min(0);
        streams.set_volume(value);
        return ok(format!("OK VOLUME {value}"));
    }
    if req == "MICROPHONE" || req.starts_with("MICROPHONE ") {
        let Some(streams) = streams else {
            return err("ERR NO_STREAM_CONTROL");
        };
        // Exactly one unsigned byte argument: "MICROPHONE 128".
        let arg = req["MICROPHONE".len()..].trim();
        let Ok(value) = arg.parse::<u8>() else {
            return err("ERR MICROPHONE_VALUE");
        };
        streams.set_microphone(value);
        return ok(format!("OK MICROPHONE {value}"));
    }
    tracing::warn!("Control request rejected: unknown command '{req}'");
    err("ERR UNKNOWN_COMMAND")
}

fn ok(line: impl Into<String>) -> OutputLine {
    OutputLine {
        line: line.into(),
        close: false,
    }
}

fn err(line: impl Into<String>) -> OutputLine {
    OutputLine {
        line: line.into(),
        close: false,
    }
}

/// Dispatch one publication to every subscribed connection.
///
/// Returns, per connection id, the output lines and whether the connection
/// must be closed (stalled subscriber). Port of
/// `ControlServer::PublishStreamEventLocked` under the Rust ownership
/// model: the caller (the server core task) serializes dispatch and
/// publications, which is the single-threaded equivalent of the C++
/// main-loop serialization that makes "atomic subscribe-and-snapshot"
/// sound.
pub fn publish_to_all(
    connections: &mut dyn Iterator<Item = (u64, &mut ConnectionProto)>,
    view: &StreamView,
) -> Vec<(u64, Vec<OutputLine>, bool)> {
    let mut result = Vec::new();
    for (id, proto) in connections {
        let lines = proto.publish(view);
        let close = lines.iter().any(|l| l.close);
        result.push((id, lines, close));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GateState, RestartResult, StreamViewState};
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockGate {
        held: AtomicU8,
        generation: AtomicU64,
    }

    impl Gate for MockGate {
        fn view(&self) -> GateState {
            GateState {
                held: self.held.load(Ordering::SeqCst) != 0,
                generation: self.generation.load(Ordering::SeqCst),
            }
        }
        fn hold(&self) -> u64 {
            if self.held.swap(1, Ordering::SeqCst) == 0 {
                self.generation.fetch_add(3, Ordering::SeqCst);
            }
            self.generation.load(Ordering::SeqCst)
        }
        fn release(&self) -> u64 {
            if self.held.swap(0, Ordering::SeqCst) != 0 {
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            self.generation.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct MockStreams {
        view: Mutex<StreamView>,
        restart_calls: AtomicU64,
        volumes: Mutex<Vec<i8>>,
        microphones: Mutex<Vec<u8>>,
    }

    impl StreamControl for MockStreams {
        fn view_stream(&self) -> StreamView {
            *self.view.lock().unwrap()
        }
        fn restart_stream(&self) -> RestartResult {
            self.restart_calls.fetch_add(1, Ordering::SeqCst);
            let mut v = self.view.lock().unwrap();
            v.generation += 1;
            v.state = StreamViewState::Streaming;
            RestartResult::Accepted
        }
        fn set_volume(&self, volume: i8) {
            self.volumes.lock().unwrap().push(volume);
        }
        fn set_microphone(&self, volume: u8) {
            self.microphones.lock().unwrap().push(volume);
        }
    }

    fn lines(out: Vec<OutputLine>) -> Vec<String> {
        out.into_iter().map(|l| l.line).collect()
    }

    #[test]
    fn request_roundtrip() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        assert_eq!(
            handle_request("PING", &gate, Some(&streams)).line,
            "OK PONG"
        );
    }

    #[test]
    fn gate_commands() {
        let gate = MockGate::default();
        assert_eq!(handle_request("HOLD", &gate, None).line, "OK HELD GEN 3");
        assert_eq!(handle_request("STATE", &gate, None).line, "OK HELD GEN 3");
        // Idempotent re-hold reports the unchanged generation.
        assert_eq!(handle_request("HOLD", &gate, None).line, "OK HELD GEN 3");
        assert_eq!(handle_request("RELEASE", &gate, None).line, "OK OPEN GEN 4");
        assert_eq!(handle_request("RELEASE", &gate, None).line, "OK OPEN GEN 4");
    }

    #[test]
    fn stream_and_restart() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        assert_eq!(
            handle_request("STREAM", &gate, Some(&streams)).line,
            "OK STREAM NONE GEN 0 DEVICES 0"
        );
        assert_eq!(
            handle_request("RESTART", &gate, Some(&streams)).line,
            "OK RESTART ACCEPTED GEN 1"
        );
        assert_eq!(
            handle_request("STREAM", &gate, Some(&streams)).line,
            "OK STREAM STREAMING GEN 1 DEVICES 0"
        );
        // Without stream control:
        assert_eq!(
            handle_request("STREAM", &gate, None).line,
            "ERR NO_STREAM_CONTROL"
        );
        assert_eq!(
            handle_request("RESTART", &gate, None).line,
            "ERR NO_STREAM_CONTROL"
        );
    }

    #[test]
    fn volume_command_applies_and_clamps() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        assert_eq!(
            handle_request("VOLUME -32", &gate, Some(&streams)).line,
            "OK VOLUME -32"
        );
        // Positive values clamp to 0 exactly like the sink's setter.
        assert_eq!(
            handle_request("VOLUME 7", &gate, Some(&streams)).line,
            "OK VOLUME 0"
        );
        assert_eq!(
            *streams.volumes.lock().unwrap(),
            vec![-32, 0],
            "every accepted command reaches the stream control"
        );
        // Malformed or out-of-range arguments never reach the sink.
        for bad in ["VOLUME", "VOLUME nope", "VOLUME 128", "VOLUME -129"] {
            assert_eq!(
                handle_request(bad, &gate, Some(&streams)).line,
                "ERR VOLUME_VALUE",
                "{bad}"
            );
        }
        assert_eq!(
            handle_request("VOLUME -1", &gate, None).line,
            "ERR NO_STREAM_CONTROL"
        );
        // A prefixed word is still an unknown command.
        assert_eq!(
            handle_request("VOLUMEX 1", &gate, Some(&streams)).line,
            "ERR UNKNOWN_COMMAND"
        );
    }

    #[test]
    fn microphone_command_applies_the_byte() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        assert_eq!(
            handle_request("MICROPHONE 128", &gate, Some(&streams)).line,
            "OK MICROPHONE 128"
        );
        assert_eq!(
            handle_request("MICROPHONE 0", &gate, Some(&streams)).line,
            "OK MICROPHONE 0"
        );
        assert_eq!(*streams.microphones.lock().unwrap(), vec![128, 0]);
        // Malformed or out-of-range arguments never reach the sink.
        for bad in ["MICROPHONE", "MICROPHONE nope", "MICROPHONE 256", "MICROPHONE -1"] {
            assert_eq!(
                handle_request(bad, &gate, Some(&streams)).line,
                "ERR MICROPHONE_VALUE",
                "{bad}"
            );
        }
        assert_eq!(
            handle_request("MICROPHONE 10", &gate, None).line,
            "ERR NO_STREAM_CONTROL"
        );
    }

    #[test]
    fn empty_and_unknown() {
        let gate = MockGate::default();
        assert_eq!(handle_request("", &gate, None).line, "ERR EMPTY");
        assert_eq!(
            handle_request("FLY", &gate, None).line,
            "ERR UNKNOWN_COMMAND"
        );
    }

    #[test]
    fn subscribe_snapshot_is_seq1_and_atomic() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        let mut c = ConnectionProto::default();
        let out = c.handle_line("SUBSCRIBE V1", &gate, Some(&streams));
        assert_eq!(
            lines(out),
            vec![
                "OK SUBSCRIBED PROTO 1",
                "EVENT V1 SEQ 1 STREAM NONE GEN 0 DEVICES 0",
            ]
        );
        // Bare SUBSCRIBE means V1; the snapshot of the same (unchanged)
        // stream state is still a fresh per-subscription seq 1.
        let mut c2 = ConnectionProto::default();
        assert_eq!(
            lines(c2.handle_line("SUBSCRIBE", &gate, Some(&streams))),
            vec![
                "OK SUBSCRIBED PROTO 1",
                "EVENT V1 SEQ 1 STREAM NONE GEN 0 DEVICES 0",
            ]
        );
    }

    #[test]
    fn subscribe_version_negotiation_and_errors() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        let mut c = ConnectionProto::default();
        assert_eq!(
            lines(c.handle_line("SUBSCRIBE V9", &gate, Some(&streams))),
            vec!["ERR UNSUPPORTED_PROTO V9"]
        );
        assert_eq!(
            lines(c.handle_line("SUBSCRIBE 1", &gate, Some(&streams)))[0],
            "OK SUBSCRIBED PROTO 1"
        );
        assert_eq!(
            lines(c.handle_line("SUBSCRIBE", &gate, Some(&streams))),
            vec!["ERR ALREADY_SUBSCRIBED"]
        );
        // Without stream control SUBSCRIBE is refused entirely.
        let mut c2 = ConnectionProto::default();
        assert_eq!(
            lines(c2.handle_line("SUBSCRIBE", &gate, None)),
            vec!["ERR NO_STREAM_CONTROL"]
        );
    }

    #[test]
    fn unsubscribe_lifecycle() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        let mut c = ConnectionProto::default();
        assert_eq!(
            lines(c.handle_line("UNSUBSCRIBE", &gate, Some(&streams))),
            vec!["ERR NOT_SUBSCRIBED"]
        );
        c.handle_line("SUBSCRIBE", &gate, Some(&streams));
        assert_eq!(
            lines(c.handle_line("UNSUBSCRIBE", &gate, Some(&streams))),
            vec!["OK UNSUBSCRIBED"]
        );
        assert_eq!(
            lines(c.handle_line("UNSUBSCRIBE", &gate, Some(&streams))),
            vec!["ERR NOT_SUBSCRIBED"]
        );
    }

    #[test]
    fn publications_are_deduped_and_sequential() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        let mut c = ConnectionProto::default();
        c.handle_line("SUBSCRIBE", &gate, Some(&streams));
        let view = StreamView {
            state: StreamViewState::Starting,
            generation: 2,
            devices: 1,
        };
        assert_eq!(
            lines(c.publish(&view)),
            vec!["EVENT V1 SEQ 2 STREAM STARTING GEN 2 DEVICES 1"]
        );
        // Identical view: never re-emitted.
        assert!(c.publish(&view).is_empty());
        let view2 = StreamView {
            state: StreamViewState::Streaming,
            generation: 3,
            devices: 1,
        };
        assert_eq!(
            lines(c.publish(&view2)),
            vec!["EVENT V1 SEQ 3 STREAM STREAMING GEN 3 DEVICES 1"]
        );
        // Unsubscribed connections receive nothing.
        c.handle_line("UNSUBSCRIBE", &gate, Some(&streams));
        assert!(c.publish(&view2).is_empty());
    }

    #[test]
    fn stalled_subscriber_is_disconnected() {
        let gate = MockGate::default();
        let streams = MockStreams::default();
        let mut c = ConnectionProto::default();
        c.handle_line("SUBSCRIBE", &gate, Some(&streams));
        let mut disconnected = false;
        for gen in (5u64..).take(2000) {
            let out = c.publish(&StreamView {
                state: StreamViewState::Stopped,
                generation: gen,
                devices: 1,
            });
            if out.iter().any(|l| l.close) {
                disconnected = true;
                break;
            }
        }
        assert!(disconnected, "a stalled subscriber must be disconnected");
    }
}
