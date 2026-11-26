// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared ASHA forwarding-control protocol.
//!
//! This crate is the single source of truth for the control-socket wire
//! protocol that used to exist as two synchronized copies (the C++ sink's
//! `ControlServer` and the Python manager's vendored
//! `asha_forwarding_control.py`, kept in sync by
//! `test_forwarding_control_copies_in_sync.py`). In the unified Rust
//! workspace both sides link this one crate: the sink serves it
//! ([`server`]), the manager speaks it ([`client`]), and the grammar lives
//! in [`request`] / [`types`].
//!
//! Wire contract (protocol version 1): line-based ASCII over a unix stream
//! socket, one request line -> one response line, pipelining allowed.
//! Events (`EVENT ...` lines) flow only on subscribed connections.

pub mod client;
pub mod gate;
pub mod request;
pub mod server;
pub mod types;

pub use types::{
    GateState, RestartOutcome, RestartResult, StreamEvent, StreamState, StreamView, StreamViewState,
};

/// Protocol version of the SUBSCRIBE/EVENT extension.
pub const STREAM_EVENT_PROTOCOL: u64 = 1;

/// Default per-request timeout of the manager's controller (seconds).
pub const DEFAULT_TIMEOUT_S: f64 = 5.0;

/// Default control-socket path: `$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock`.
pub fn default_socket_path() -> Option<String> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|xdg| format!("{}/asha_pipewire_sink/control.sock", xdg.to_string_lossy()))
}
