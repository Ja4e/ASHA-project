// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Protocol value types and the exact response/event grammar.
//!
//! Field-for-field ports of the Python client's `GateState`, `StreamState`,
//! `RestartOutcome` and `StreamEvent` dataclasses plus the C++ server's
//! `StreamView`; the parse/format functions reproduce both sides' byte-level
//! grammar (see `asha_forwarding_control.py::_parse_response/_parse_event`
//! and `ControlServer.cxx::HandleRequest`).

use std::fmt;

/// ASHA stream lifecycle states reported by the sink (`StreamView::StateStr`).
pub const STREAM_STATES: [&str; 5] = ["NONE", "STOPPED", "STARTING", "STREAMING", "MIXED"];

/// Results of the sink-side stream restart.
pub const RESTART_RESULTS: [&str; 3] = ["ACCEPTED", "ALREADY", "NONE"];

/// A snapshot of the native forwarding gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateState {
    pub held: bool,
    pub generation: u64,
}

impl fmt::Display for GateState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} gen {}",
            if self.held { "HELD" } else { "OPEN" },
            self.generation
        )
    }
}

/// Server-side stream lifecycle state (C++ `StreamView`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamViewState {
    #[default]
    None,
    Stopped,
    Starting,
    Streaming,
    Mixed,
}

impl StreamViewState {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamViewState::None => "NONE",
            StreamViewState::Stopped => "STOPPED",
            StreamViewState::Starting => "STARTING",
            StreamViewState::Streaming => "STREAMING",
            StreamViewState::Mixed => "MIXED",
        }
    }

    fn from_wire(s: &str) -> Option<Self> {
        Some(match s {
            "NONE" => StreamViewState::None,
            "STOPPED" => StreamViewState::Stopped,
            "STARTING" => StreamViewState::Starting,
            "STREAMING" => StreamViewState::Streaming,
            "MIXED" => StreamViewState::Mixed,
            _ => return None,
        })
    }
}

/// The sink's aggregated view of every ASHA device (`StreamControl::ViewStream`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamView {
    pub state: StreamViewState,
    pub generation: u64,
    pub devices: usize,
}

/// Outcome of `RESTART` from the sink's own lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartResult {
    Accepted,
    Already,
    None,
}

/// The sink's answer to `VOLUME` (client side): the value it applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeState {
    pub value: i8,
}

impl fmt::Display for VolumeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.value)
    }
}

/// The sink's answer to `MICROPHONE` (client side): the value it
/// applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicrophoneState {
    pub value: u8,
}

impl fmt::Display for MicrophoneState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.value)
    }
}

/// A snapshot of the native ASHA stream lifecycle (client side).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamState {
    pub state: StreamViewState,
    pub generation: u64,
    pub devices: usize,
}

impl StreamState {
    /// The sink's own acknowledgement that every side accepted ASHA Start.
    /// It does not prove that audio is audible.
    pub fn ready(&self) -> bool {
        self.state == StreamViewState::Streaming
    }
}

impl fmt::Display for StreamState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} gen {} devices {}",
            self.state.as_str(),
            self.generation,
            self.devices
        )
    }
}

/// The sink's answer to `RESTART` (client side).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartOutcome {
    pub result: RestartResult,
    pub generation: u64,
}

impl RestartOutcome {
    pub fn accepted(&self) -> bool {
        self.result == RestartResult::Accepted
    }
}

/// One stream-state notification (or the initial snapshot) of the
/// SUBSCRIBE/EVENT protocol.
///
/// `state == None` marks the terminal `SHUTDOWN` event: the sink is going
/// away and the connection will close; it is unavailability, never readiness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamEvent {
    pub proto: u64,
    pub seq: u64,
    /// `None` for the SHUTDOWN event.
    pub state: Option<StreamViewState>,
    pub generation: Option<u64>,
    pub devices: Option<usize>,
}

impl StreamEvent {
    pub fn shutdown(&self) -> bool {
        self.state.is_none()
    }

    /// Sink-readiness only; a recovery decision additionally demands
    /// `generation > baseline` captured before the restart.
    pub fn ready(&self) -> bool {
        self.state == Some(StreamViewState::Streaming)
    }
}

impl fmt::Display for StreamEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.shutdown() {
            write!(f, "EVENT V{} SEQ {} SHUTDOWN", self.proto, self.seq)
        } else {
            write!(
                f,
                "EVENT V{} SEQ {} STREAM {} GEN {} DEVICES {}",
                self.proto,
                self.seq,
                self.state.map(|s| s.as_str()).unwrap_or("?"),
                self.generation.unwrap_or(0),
                self.devices.unwrap_or(0)
            )
        }
    }
}

/// Errors of the control-socket client, mirroring the Python taxonomy
/// (`ControlError` with `ControlUnavailableError`, `ProtocolError` and
/// `StreamControlUnsupportedError` specializations).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    /// The control socket could not be used at all: the sink is not
    /// running, the path does not exist, or permission was denied.
    #[error("control socket {path} unavailable: {reason}")]
    Unavailable { path: String, reason: String },
    /// The sink answered with something this client does not understand.
    #[error("{0}")]
    Protocol(String),
    /// The sink does not implement the requested command (a sink that only
    /// has the forwarding gate, or one built without stream control).
    #[error("{0}")]
    Unsupported(String),
    /// A request failed: rejected by the sink, timed out, or the connection
    /// broke while the request was pending.
    #[error("{0}")]
    Failed(String),
}

impl ControlError {
    /// A sink rejection (`ERR ...` answer).
    pub fn rejected(msg: impl Into<String>) -> Self {
        ControlError::Failed(msg.into())
    }
}

/// The command being executed, retained so response parsing can apply the
/// command-specific grammar (and the `ERR UNKNOWN` compatibility mapping for
/// `STREAM`/`RESTART`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Hold,
    Release,
    State,
    Ping,
    Stream,
    Restart,
    Volume,
    Microphone,
}

impl Command {
    pub fn as_str(self) -> &'static str {
        match self {
            Command::Hold => "HOLD",
            Command::Release => "RELEASE",
            Command::State => "STATE",
            Command::Ping => "PING",
            Command::Stream => "STREAM",
            Command::Restart => "RESTART",
            Command::Volume => "VOLUME",
            Command::Microphone => "MICROPHONE",
        }
    }
}

/// What a request produced: either no payload (`PING`), a gate snapshot,
/// a stream snapshot or a restart outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Pong,
    Gate(GateState),
    Stream(StreamState),
    Restart(RestartOutcome),
    Volume(VolumeState),
    Microphone(MicrophoneState),
}

/// Parse one response line against the command that produced it.
///
/// Port of `AshaForwardingController._parse_response`: an `ERR` answer is a
/// rejection unless the command is `STREAM`/`RESTART` and the answer is
/// `ERR NO_STREAM_CONTROL` or starts with `ERR UNKNOWN` (a sink without
/// stream control answers `ERR UNKNOWN_COMMAND`); those are
/// `Unsupported`. Success answers follow the exact per-command grammar.
pub fn parse_response(command: Command, line: &str) -> Result<Response, ControlError> {
    let resp = line.trim();
    if let Some(err) = resp.strip_prefix("ERR ") {
        if matches!(
            command,
            Command::Stream | Command::Restart | Command::Volume | Command::Microphone
        ) && (err.to_ascii_uppercase().starts_with("UNKNOWN") || resp == "ERR NO_STREAM_CONTROL")
        {
            return Err(ControlError::Unsupported(format!(
                "sink does not support '{}': {}",
                command.as_str(),
                resp
            )));
        }
        return Err(ControlError::rejected(format!(
            "sink rejected '{}': {}",
            command.as_str(),
            resp
        )));
    }
    let parts: Vec<&str> = resp.split_whitespace().collect();
    match command {
        Command::Stream => {
            // OK STREAM <state> GEN <n> DEVICES <k>
            if parts.len() == 7
                && parts[0] == "OK"
                && parts[1] == "STREAM"
                && parts[3] == "GEN"
                && parts[5] == "DEVICES"
                && STREAM_STATES.contains(&parts[2])
            {
                if let (Ok(generation), Ok(devices)) =
                    (parts[4].parse::<u64>(), parts[6].parse::<usize>())
                {
                    return Ok(Response::Stream(StreamState {
                        state: StreamViewState::from_wire(parts[2]).expect("validated above"),
                        generation,
                        devices,
                    }));
                }
            }
            Err(ControlError::Protocol(format!(
                "unrecognized response to {}: {:?}",
                command.as_str(),
                resp
            )))
        }
        Command::Restart => {
            // OK RESTART <result> GEN <n>
            if parts.len() == 5
                && parts[0] == "OK"
                && parts[1] == "RESTART"
                && parts[3] == "GEN"
                && RESTART_RESULTS.contains(&parts[2])
            {
                if let Ok(generation) = parts[4].parse::<u64>() {
                    return Ok(Response::Restart(RestartOutcome {
                        result: match parts[2] {
                            "ACCEPTED" => RestartResult::Accepted,
                            "ALREADY" => RestartResult::Already,
                            _ => RestartResult::None,
                        },
                        generation,
                    }));
                }
            }
            Err(ControlError::Protocol(format!(
                "unrecognized response to {}: {:?}",
                command.as_str(),
                resp
            )))
        }
        Command::Volume => {
            // OK VOLUME <i8>
            if parts.len() == 3 && parts[0] == "OK" && parts[1] == "VOLUME" {
                if let Ok(value) = parts[2].parse::<i8>() {
                    return Ok(Response::Volume(VolumeState { value }));
                }
            }
            Err(unrecognized(command, resp))
        }
        Command::Microphone => {
            // OK MICROPHONE <u8>
            if parts.len() == 3 && parts[0] == "OK" && parts[1] == "MICROPHONE" {
                if let Ok(value) = parts[2].parse::<u8>() {
                    return Ok(Response::Microphone(MicrophoneState { value }));
                }
            }
            Err(unrecognized(command, resp))
        }
        Command::Ping => {
            if resp == "OK PONG" {
                Ok(Response::Pong)
            } else {
                Err(unrecognized(command, resp))
            }
        }
        _ => {
            if let Some(rest) = resp.strip_prefix("OK HELD GEN ") {
                parse_gate_tail(command, true, rest)
            } else if let Some(rest) = resp.strip_prefix("OK OPEN GEN ") {
                parse_gate_tail(command, false, rest)
            } else {
                Err(unrecognized(command, resp))
            }
        }
    }
}

fn parse_gate_tail(command: Command, held: bool, gen: &str) -> Result<Response, ControlError> {
    match gen.trim().parse::<u64>() {
        Ok(generation) => Ok(Response::Gate(GateState { held, generation })),
        Err(_) => Err(ControlError::Protocol(format!(
            "malformed generation in response to {}: {:?}",
            command.as_str(),
            format_args!("OK {} GEN {}", if held { "HELD" } else { "OPEN" }, gen)
        ))),
    }
}

fn unrecognized(command: Command, resp: &str) -> ControlError {
    ControlError::Protocol(format!(
        "unrecognized response to {}: {:?}",
        command.as_str(),
        resp
    ))
}

/// Parse one `EVENT` line.
///
/// `EVENT V1 SEQ <n> STREAM <state> GEN <g> DEVICES <k>`
/// `EVENT V1 SEQ <n> SHUTDOWN`
///
/// Port of `StreamEventSubscriber._parse_event`, including the strict
/// rejection of unknown protocol versions.
pub fn parse_event(line: &str) -> Result<StreamEvent, ControlError> {
    let resp = line.trim();
    let parts: Vec<&str> = resp.split_whitespace().collect();
    if parts.len() < 5
        || parts[0] != "EVENT"
        || !parts[1].to_ascii_uppercase().starts_with('V')
        || parts[2] != "SEQ"
    {
        return Err(ControlError::Protocol(format!(
            "unrecognized event line: {resp:?}"
        )));
    }
    let proto: u64 = match parts[1][1..].parse() {
        Ok(p) => p,
        Err(_) => {
            return Err(ControlError::Protocol(format!(
                "malformed event line: {resp:?}"
            )))
        }
    };
    let seq: u64 = match parts[3].parse() {
        Ok(s) => s,
        Err(_) => {
            return Err(ControlError::Protocol(format!(
                "malformed event line: {resp:?}"
            )))
        }
    };
    if proto != super::STREAM_EVENT_PROTOCOL {
        return Err(ControlError::Protocol(format!(
            "event speaks protocol V{proto}, this client speaks V{}: {resp:?}",
            super::STREAM_EVENT_PROTOCOL
        )));
    }
    if parts.len() == 5 && parts[4] == "SHUTDOWN" {
        return Ok(StreamEvent {
            proto,
            seq,
            state: None,
            generation: None,
            devices: None,
        });
    }
    if parts.len() == 10
        && parts[4] == "STREAM"
        && parts[6] == "GEN"
        && parts[8] == "DEVICES"
        && STREAM_STATES.contains(&parts[5])
    {
        if let (Ok(generation), Ok(devices)) = (parts[7].parse::<u64>(), parts[9].parse::<usize>())
        {
            return Ok(StreamEvent {
                proto,
                seq,
                state: Some(StreamViewState::from_wire(parts[5]).expect("validated above")),
                generation: Some(generation),
                devices: Some(devices),
            });
        }
    }
    Err(ControlError::Protocol(format!(
        "malformed event line: {resp:?}"
    )))
}

/// Format a server-side stream view as the payload of an `EVENT` line
/// (without the `EVENT V1 SEQ <n>` prefix).
pub fn format_stream_view(view: &StreamView) -> String {
    format!(
        "STREAM {} GEN {} DEVICES {}",
        view.state.as_str(),
        view.generation,
        view.devices
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_responses() {
        assert_eq!(
            parse_response(Command::Hold, "OK HELD GEN 7\n"),
            Ok(Response::Gate(GateState {
                held: true,
                generation: 7
            }))
        );
        assert_eq!(
            parse_response(Command::Release, "OK OPEN GEN 3"),
            Ok(Response::Gate(GateState {
                held: false,
                generation: 3
            }))
        );
        // Leading/trailing whitespace tolerated (line.strip()).
        assert_eq!(
            parse_response(Command::State, "  OK OPEN GEN 1  "),
            Ok(Response::Gate(GateState {
                held: false,
                generation: 1
            }))
        );
        assert!(matches!(
            parse_response(Command::State, "OK HELD GEN x"),
            Err(ControlError::Protocol(_))
        ));
    }

    #[test]
    fn pong_is_exact() {
        assert_eq!(parse_response(Command::Ping, "OK PONG"), Ok(Response::Pong));
        // Surrounding whitespace is tolerated (line.strip()); the token
        // itself must match exactly.
        assert_eq!(
            parse_response(Command::Ping, " OK PONG \n"),
            Ok(Response::Pong)
        );
        assert!(parse_response(Command::Ping, "OK  PONG").is_err());
        assert!(parse_response(Command::Ping, "OK PONGX").is_err());
    }

    #[test]
    fn stream_grammar() {
        assert_eq!(
            parse_response(Command::Stream, "OK STREAM MIXED GEN 9 DEVICES 2"),
            Ok(Response::Stream(StreamState {
                state: StreamViewState::Mixed,
                generation: 9,
                devices: 2
            }))
        );
        // Wrong token count / unknown state / non-numeric fields.
        assert!(parse_response(Command::Stream, "OK STREAM MIXED GEN 9").is_err());
        assert!(parse_response(Command::Stream, "OK STREAM WEIRD GEN 9 DEVICES 2").is_err());
        assert!(parse_response(Command::Stream, "OK STREAM MIXED GEN x DEVICES 2").is_err());
    }

    #[test]
    fn restart_grammar() {
        assert_eq!(
            parse_response(Command::Restart, "OK RESTART ACCEPTED GEN 4"),
            Ok(Response::Restart(RestartOutcome {
                result: RestartResult::Accepted,
                generation: 4
            }))
        );
        assert!(parse_response(Command::Restart, "OK RESTART MAYBE GEN 4").is_err());
    }

    #[test]
    fn volume_grammar() {
        assert_eq!(
            parse_response(Command::Volume, "OK VOLUME -32"),
            Ok(Response::Volume(VolumeState { value: -32 }))
        );
        assert_eq!(
            parse_response(Command::Volume, "OK VOLUME 0"),
            Ok(Response::Volume(VolumeState { value: 0 }))
        );
        // Missing / malformed / out-of-range values are protocol errors.
        assert!(parse_response(Command::Volume, "OK VOLUME").is_err());
        assert!(parse_response(Command::Volume, "OK VOLUME -129").is_err());
        assert!(parse_response(Command::Volume, "OK VOLUME x").is_err());
        // A sink without stream control is Unsupported, not a rejection.
        assert!(matches!(
            parse_response(Command::Volume, "ERR NO_STREAM_CONTROL"),
            Err(ControlError::Unsupported(_))
        ));
        assert!(matches!(
            parse_response(Command::Volume, "ERR UNKNOWN_COMMAND"),
            Err(ControlError::Unsupported(_))
        ));
    }

    #[test]
    fn microphone_grammar() {
        assert_eq!(
            parse_response(Command::Microphone, "OK MICROPHONE 128"),
            Ok(Response::Microphone(MicrophoneState { value: 128 }))
        );
        assert_eq!(
            parse_response(Command::Microphone, "OK MICROPHONE 255"),
            Ok(Response::Microphone(MicrophoneState { value: 255 }))
        );
        // Missing / malformed / out-of-range values are protocol errors.
        assert!(parse_response(Command::Microphone, "OK MICROPHONE").is_err());
        assert!(parse_response(Command::Microphone, "OK MICROPHONE 256").is_err());
        assert!(parse_response(Command::Microphone, "OK MICROPHONE -1").is_err());
        assert!(matches!(
            parse_response(Command::Microphone, "ERR NO_STREAM_CONTROL"),
            Err(ControlError::Unsupported(_))
        ));
    }

    #[test]
    fn err_taxonomy() {
        assert!(matches!(
            parse_response(Command::Hold, "ERR EMPTY"),
            Err(ControlError::Failed(_))
        ));
        // ERR NO_STREAM_CONTROL / ERR UNKNOWN* on STREAM/RESTART is the
        // "sink built without stream control" compatibility path.
        assert!(matches!(
            parse_response(Command::Stream, "ERR NO_STREAM_CONTROL"),
            Err(ControlError::Unsupported(_))
        ));
        assert!(matches!(
            parse_response(Command::Restart, "ERR UNKNOWN_COMMAND"),
            Err(ControlError::Unsupported(_))
        ));
        // ...but not for gate commands.
        assert!(matches!(
            parse_response(Command::Hold, "ERR UNKNOWN_COMMAND"),
            Err(ControlError::Failed(_))
        ));
    }

    #[test]
    fn event_grammar() {
        assert_eq!(
            parse_event("EVENT V1 SEQ 1 STREAM NONE GEN 0 DEVICES 0"),
            Ok(StreamEvent {
                proto: 1,
                seq: 1,
                state: Some(StreamViewState::None),
                generation: Some(0),
                devices: Some(0)
            })
        );
        assert_eq!(
            parse_event("EVENT V1 SEQ 2 SHUTDOWN"),
            Ok(StreamEvent {
                proto: 1,
                seq: 2,
                state: None,
                generation: None,
                devices: None
            })
        );
        // Protocol version is negotiated strictly.
        assert!(matches!(
            parse_event("EVENT V2 SEQ 1 SHUTDOWN"),
            Err(ControlError::Protocol(_))
        ));
        assert!(parse_event("EVENT V1 SEQ SHUTDOWN").is_err());
        assert!(parse_event("garbage").is_err());
    }

    #[test]
    fn display_roundtrip() {
        let event = parse_event("EVENT V1 SEQ 3 STREAM STREAMING GEN 5 DEVICES 2").unwrap();
        assert_eq!(
            event.to_string(),
            "EVENT V1 SEQ 3 STREAM STREAMING GEN 5 DEVICES 2"
        );
        assert!(event.ready());
        assert_eq!(
            GateState {
                held: true,
                generation: 2
            }
            .to_string(),
            "HELD gen 2"
        );
    }
}
