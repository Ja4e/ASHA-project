// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The "no sound" field regression (2026-12-05) and its review
//! follow-up: the R12 stale-socket guard's generation model.
//!
//! The ORIGINAL field defect: the Start gate compared the transport's
//! socket generation (a process-wide counter; first socket = 1)
//! against the device's per-stream session counter (starts at 0,
//! increments only after a SUCCESSFUL Start). The first Start
//! compared 1 != 0 → "superseded socket" → refused → the session
//! counter never moved → every later Start compared 1 != 0 again: a
//! permanent, self-sustaining lockout. The btsnoop capture that came
//! with the report shows the CoC established (PSM 168, credits 8),
//! the ACP Start ACKed by the aid, and ZERO audio SDUs ever sent —
//! 32 s of silence, then the sink disconnected.
//!
//! The REVIEW follow-up defect: the first fix compared the facts'
//! generation against a second "current generation" read from the
//! SAME live transport — tautologically equal, capable of detecting
//! nothing (and two independent reads can even be split by a
//! reconnect racing between them).
//!
//! The corrected model (what these tests pin):
//! * `coc_facts` returns ONE ATOMIC SNAPSHOT that carries the
//!   generation of the exact socket instance the facts describe.
//! * The device records, per side, the socket generation its
//!   readiness was last VERIFIED in (`add_side` stamps it; every
//!   gate pass re-stamps it).
//! * The gate compares the snapshot's generation against the side's
//!   verified record — same domain (the transport's socket counter),
//!   never the stream-session counter (whose forwarding-gate epoch
//!   semantics stay untouched).
//! * A socket replacement (the reconnect bumps the transport's
//!   generation) therefore refuses EXACTLY ONCE: the next Start
//!   reads the new socket's fresh facts, the record re-stamps, and
//!   streaming resumes. No permanent lockout after any refusal.
//! * A transport without CoC facts (the trait default) keeps the
//!   plain R7 behavior every other suite relies on.

mod common;

use std::sync::Arc;

use asha_sink::device::{AudioState, Device};
use asha_sink::gate::ForwardingGate;
use asha_sink::side::SideState;

use common::MockSideHandle;

const LEFT: &str = "left";
const RIGHT: &str = "right";
const HISYNC: u64 = 0xE44B_94C5_E7B8_0647; // the field log's pair id

/// The exact field scenario: a fresh device (stream session counter
/// at 0), one attached side whose CoC-socket counter is at 1 (the
/// first socket the process built). The original defect refused this
/// Start forever; it must reach STREAMING and actually deliver a
/// frame.
#[test]
fn first_start_with_a_first_socket_generation_must_stream() {
    // render_delay_hold Off: this suite pins the R12 socket-facts
    // gate, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    left.enable_coc_facts();
    assert_eq!(
        left.coc_generation_domain(),
        1,
        "the mock models the field counter"
    );

    d.add_side(LEFT, left.clone().boxed());
    d.stream_start();
    assert_eq!(
        left.state(),
        SideState::WaitingForStream,
        "the Start write went out"
    );
    d.on_side_start_status(LEFT, true);
    assert_eq!(
        d.state(),
        AudioState::Streaming,
        "the first Start must not be refused"
    );

    let ok = d.send_audio(
        &asha_sink::audio::RawS16 {
            l: [1000; 320],
            r: [0; 320],
        },
        asha_sink::gate::CURRENT_GENERATION,
    );
    assert!(ok, "a frame passed the open gate");
    assert_eq!(left.frames_written(), 1, "the audio frame reached the side");
}

/// Both ears attached, both with live socket facts: the whole pair
/// must start through the same gate.
#[test]
fn both_sides_with_live_socket_facts_start_together() {
    // render_delay_hold Off: this suite pins the R12 socket-facts
    // gate, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    let right = MockSideHandle::new(false, HISYNC);
    left.enable_coc_facts();
    right.enable_coc_facts();

    d.add_side(LEFT, left.clone().boxed());
    d.add_side(RIGHT, right.clone().boxed());
    d.stream_start();
    d.on_side_start_status(LEFT, true);
    d.on_side_start_status(RIGHT, true);
    assert_eq!(d.state(), AudioState::Streaming);
    assert_eq!(left.state(), SideState::Streaming);
    assert_eq!(right.state(), SideState::Streaming);
}

/// A socket replacement must receive a new generation (requirement 4)
/// and the side's verified record must follow on the very next Start
/// — one refused pass at most, never a lockout (requirements 6, 7).
#[test]
fn a_start_after_a_coc_reconnect_still_streams() {
    // render_delay_hold Off: this suite pins the R12 socket-facts
    // gate, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    left.enable_coc_facts();
    d.add_side(LEFT, left.clone().boxed());

    // First session: start, stream, stop.
    d.stream_start();
    d.on_side_start_status(LEFT, true);
    assert_eq!(d.state(), AudioState::Streaming);
    d.stream_stop();

    // The zombie recovery rebuilt the socket THROUGH the device's
    // reconnect entry point (the same one the buffer's escalation
    // thread drives): the transport's generation moves to 2 and the
    // device re-stamps its verified record from the new socket's
    // atomic snapshot under the same lock — the record can never
    // name a socket the transport has already replaced.
    assert!(d.stream_reconnect_coc());
    assert_eq!(
        left.coc_generation_domain(),
        2,
        "the rebuild moved the generation"
    );
    // The recovery sequence: land in Stopped, then the fresh Start
    // wave on the new socket.
    d.stream_stop_local();
    d.stream_start();
    assert_eq!(
        left.state(),
        SideState::WaitingForStream,
        "the post-reconnect Start was issued"
    );
    d.on_side_start_status(LEFT, true);
    assert_eq!(
        d.state(),
        AudioState::Streaming,
        "no permanent lockout after a reconnect"
    );
}

/// THE REVIEW'S CASE — genuinely stale facts: the transport reports
/// the facts of a PREVIOUS socket (generation 1) while its live
/// socket moved to generation 2. The gate must refuse this Start —
/// the tautological comparison (facts' generation vs a second read
/// of the same live transport) would have accepted it, which is
/// exactly why the model now keeps the verified record on the DEVICE
/// side and the facts generation-travels atomically.
#[test]
fn stale_facts_from_a_superseded_socket_are_refused() {
    // render_delay_hold Off: this suite pins the R12 socket-facts
    // gate, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    left.enable_coc_facts();
    d.add_side(LEFT, left.clone().boxed());
    assert_eq!(left.coc_generation_domain(), 1);

    // First session establishes the verified record at generation 1.
    d.stream_start();
    d.on_side_start_status(LEFT, true);
    assert_eq!(d.state(), AudioState::Streaming);
    d.stream_stop();

    // The socket was rebuilt through the device's reconnect entry
    // (generation 2, record re-stamped to 2 under the same lock) —
    // but the readiness facts still describe the DEAD socket
    // (generation 1): the cached-snapshot case. The completion
    // path's gate must refuse — the stale facts must not be allowed
    // to enter STREAMING.
    assert!(d.stream_reconnect_coc());
    left.simulate_stale_coc_facts(1); // facts still name generation 1
    d.stream_stop_local();
    d.stream_start();
    assert_eq!(left.state(), SideState::WaitingForStream);
    d.on_side_start_status(LEFT, true);
    assert_ne!(
        d.state(),
        AudioState::Streaming,
        "stale facts must not enter STREAMING"
    );

    // The refusal is not permanent: as soon as the transport reports
    // the LIVE socket's facts again, the next start wave succeeds.
    left.clear_stale_coc_facts();
    d.stream_stop_local();
    d.stream_start();
    assert_eq!(left.state(), SideState::WaitingForStream);
    d.on_side_start_status(LEFT, true);
    assert_eq!(
        d.state(),
        AudioState::Streaming,
        "fresh facts from the replacement socket permit Start"
    );
}

/// A failed Start (the aid NACKs) must not lock out later attempts —
/// the verified-generation record survives a failed wave unchanged
/// (the socket did not change, so the record must not either).
#[test]
fn a_failed_start_does_not_lock_out_future_attempts() {
    // render_delay_hold Off: this suite pins the R12 socket-facts
    // gate, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    left.enable_coc_facts();
    d.add_side(LEFT, left.clone().boxed());

    // Wave 1: the aid NACKs the Start.
    d.stream_start();
    d.on_side_start_status(LEFT, false);
    assert_ne!(d.state(), AudioState::Streaming);

    // Wave 2 (the reject recovery's re-start): must be issued and,
    // when the aid accepts, must stream — the failed wave left no
    // lockout behind.
    d.stream_start();
    assert_eq!(left.state(), SideState::WaitingForStream);
    d.on_side_start_status(LEFT, true);
    assert_eq!(d.state(), AudioState::Streaming);
}

/// A transport without CoC facts (the trait default) keeps the exact
/// pre-R12 behavior — what every other suite in this file relies on.
#[test]
fn a_transport_without_coc_facts_keeps_the_r7_behavior() {
    // render_delay_hold Off: this suite pins the R12 socket-facts
    // gate, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    // No enable_coc_facts(): the trait default (None).
    d.add_side(LEFT, left.clone().boxed());
    d.stream_start();
    d.on_side_start_status(LEFT, true);
    assert_eq!(d.state(), AudioState::Streaming);
}
