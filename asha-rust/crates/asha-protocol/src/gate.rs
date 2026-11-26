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

    /// Apply one stream volume to every live side now (the `VOLUME`
    /// command). The value is the ASHA int8 range -128..=0; the sink
    /// clamps positive values to 0. The write is acknowledged by the
    /// command response, not by the aid; callers confirm it with a
    /// characteristic read.
    fn set_volume(&self, volume: i8);

    /// Apply one microphone volume (0..=255) to every live side now
    /// (the `MICROPHONE` command). Aids without the External Volume
    /// characteristic are skipped. Like `set_volume`, the response
    /// acknowledges the sink's write, not the aid's.
    fn set_microphone(&self, volume: u8);
}
