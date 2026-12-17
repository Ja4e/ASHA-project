// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server-side abstractions the protocol drives: the forwarding gate and
//! the stream lifecycle.
//!
//! These traits exist because the manager's test suite needs interchangeable
//! implementations and the server must be testable without the sink's
//! real-time audio stack — the sink provides the production
//! implementations (`asha_sink::gate::ForwardingGate`,
//! `asha_sink::device::Asha`).

use crate::types::{RestartResult, StreamView};

/// The native forwarding gate: a wait-free view plus linearizable
/// hold/release transitions.
pub trait Gate: Send + Sync {
    /// Current `{held, generation}` view (safe from the real-time audio
    /// callback).
    fn view(&self) -> crate::types::GateState;

    /// Engage the hold; returns the post-transition generation.
    fn hold(&self) -> u64;

    /// Release the hold; returns the post-transition generation.
    fn release(&self) -> u64;
}

/// The sink's stream lifecycle (aggregated over every ASHA device).
pub trait StreamControl: Send + Sync {
    /// Aggregate view: state, stream generation (increases with every
    /// completed device (re)start) and live device count.
    fn view_stream(&self) -> StreamView;

    /// Initiate an ASHA Stop/Start cycle through the sink's own lifecycle.
    /// This only starts the sequence; readiness is a later view with
    /// `STREAMING` and a larger generation.
    fn restart_stream(&self) -> RestartResult;

    /// Read-only per-device diagnostic detail (Task 5): side
    /// identity (object paths = left/right), live side states,
    /// pending ACP commands, outstanding Start epochs, verified
    /// socket generations, live CoC facts and the device's stream
    /// generation. Strictly read-only — the default (devices without
    /// the detail surface) reports "detail unavailable" so the
    /// control protocol never invents values.
    fn view_detail(&self) -> String {
        "ERR NO_DETAIL".to_string()
    }
}
