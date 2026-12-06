// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repeated stream restarts through the real `Device` state machine
//!: after EVERY restart both encoders are fresh, the
//! sequence restarts at 0, and left/right keep independent state. Each
//! cycle's frames are compared with independent per-channel
//! `asha_g722::Encoder`s (whose bit-exactness against the C reference
//! is established by `asha-g722`'s differential suite).
mod common;

use std::sync::Arc;

use asha_g722::{Encoder, EncoderRate};
use asha_sink::audio::{RawS16, SAMPLE_COUNT};
use asha_sink::device::{AudioState, Device};
use asha_sink::gate::{ForwardingGate, CURRENT_GENERATION};
use common::MockSideHandle;

const LEFT: &str = "left";
const RIGHT: &str = "right";
const HISYNC: u64 = 4242;
const CYCLES: usize = 40;

fn ramp(seed: i16) -> RawS16 {
    let mut f = RawS16::default();
    for i in 0..SAMPLE_COUNT {
        f.l[i] = seed.wrapping_add(i as i16 * 7).wrapping_mul(3);
        f.r[i] = seed.wrapping_sub(i as i16 * 5).wrapping_mul(11);
    }
    f
}

fn fresh() -> Encoder {
    Encoder::new(EncoderRate::RATE_64000)
}

#[test]
fn stereo_forty_restarts_each_begin_from_fresh_independent_encoders() {
    // render_delay_hold Off: this suite pins the ENCODER restart
    // behavior, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let (left, right) = (
        MockSideHandle::new(true, HISYNC),
        MockSideHandle::new(false, HISYNC),
    );
    d.add_side(LEFT, left.clone().boxed());
    d.add_side(RIGHT, right.clone().boxed());
    d.stream_start();
    d.on_side_start_status(LEFT, true);
    d.on_side_start_status(RIGHT, true);
    assert_eq!(d.state(), AudioState::Streaming);

    for cycle in 0..CYCLES {
        let packets: Vec<RawS16> = (0..3 + cycle % 9)
            .map(|k| ramp((cycle * 31 + k) as i16))
            .collect();
        let (l0, r0) = (left.payloads().len(), right.payloads().len());
        for p in &packets {
            assert!(d.send_audio(p, CURRENT_GENERATION), "cycle {cycle}");
        }
        let (lp, rp) = (
            left.payloads()[l0..].to_vec(),
            right.payloads()[r0..].to_vec(),
        );
        assert_eq!((lp.len(), rp.len()), (packets.len(), packets.len()));
        let (mut el, mut er) = (fresh(), fresh());
        let mut out = [0u8; 160];
        for (i, p) in packets.iter().enumerate() {
            el.encode(&mut out, &p.l);
            assert_eq!(
                lp[i], out,
                "cycle {cycle} packet {i}: LEFT frame must come from a fresh left-channel encoder"
            );
            er.encode(&mut out, &p.r);
            assert_eq!(rp[i], out, "cycle {cycle} packet {i}: RIGHT frame must come from a fresh right-channel encoder");
        }
        let seqs: Vec<u8> = left.seqs()[l0..].to_vec();
        assert_eq!(
            seqs,
            (0..packets.len() as u8).collect::<Vec<_>>(),
            "cycle {cycle}: sequence restarts at 0"
        );

        // The sink's own restart: stop both sides, then acknowledged start.
        assert_eq!(
            d.restart(),
            asha_protocol::RestartResult::Accepted,
            "cycle {cycle}"
        );
        d.on_side_stop_write(LEFT, true);
        d.on_side_stop_write(RIGHT, true);
        d.on_side_start_status(LEFT, true);
        d.on_side_start_status(RIGHT, true);
        assert_eq!(d.state(), AudioState::Streaming, "cycle {cycle}");
        assert_eq!(d.audio_seq(), 0, "cycle {cycle}");
        assert_eq!(
            d.encoder_state_left(),
            *fresh().state_dump(),
            "cycle {cycle}: left encoder reset"
        );
        assert_eq!(
            d.encoder_state_right(),
            *fresh().state_dump(),
            "cycle {cycle}: right encoder reset"
        );
    }
}

#[test]
fn mono_twenty_restarts_each_begin_from_a_fresh_encoder() {
    // render_delay_hold Off: this suite pins the ENCODER restart
    // behavior, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let d = Device::with_config("MockDevice", Some(Arc::new(ForwardingGate::new())), config);
    let left = MockSideHandle::new(true, HISYNC);
    d.add_side(LEFT, left.clone().boxed());
    d.stream_start();
    d.on_side_start_status(LEFT, true);
    assert_eq!(d.state(), AudioState::Streaming);
    for cycle in 0..20usize {
        let packets: Vec<RawS16> = (0..4 + cycle % 5)
            .map(|k| ramp((cycle * 17 + k) as i16))
            .collect();
        let l0 = left.payloads().len();
        for p in &packets {
            assert!(d.send_audio(p, CURRENT_GENERATION));
        }
        let lp = left.payloads()[l0..].to_vec();
        let mut enc = fresh();
        let mut out = [0u8; 160];
        for (i, p) in packets.iter().enumerate() {
            // One side only: the device sends the MONO MIX of L and R.
            enc.encode(&mut out, &p.mono_mix());
            assert_eq!(lp[i], out, "cycle {cycle} packet {i}");
        }
        assert_eq!(d.restart(), asha_protocol::RestartResult::Accepted);
        d.on_side_stop_write(LEFT, true);
        d.on_side_start_status(LEFT, true);
        assert_eq!(d.state(), AudioState::Streaming);
        assert_eq!(
            d.encoder_state_left(),
            *fresh().state_dump(),
            "cycle {cycle}"
        );
    }
}
