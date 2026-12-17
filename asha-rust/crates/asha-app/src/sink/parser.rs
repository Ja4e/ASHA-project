// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure sink-output line parsing (stream-state, device and ring lines).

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
