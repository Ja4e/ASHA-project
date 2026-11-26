// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Port of the C++ `test_Device.cxx` (the full device state-machine
//! Suite) plus the audio-path verification (sequence wraparound,
//! L/R separation, mono mixing, encoder state continuity and reset),
//! The aggregator lifecycle, and the control-server end-to-end test.

mod common;

use std::sync::Arc;

use asha_g722::{Encoder, EncoderRate};
use asha_protocol::client::{AshaForwardingController, StreamEventSubscriber};
use asha_protocol::gate::StreamControl;
use asha_protocol::StreamViewState;
use asha_sink::aggregator::Aggregator;
use asha_sink::audio::RawS16;
use asha_sink::config::SinkConfig;
use asha_sink::control::start_control;
use asha_sink::device::{AudioState, Device};
use asha_sink::gate::{ForwardingGate, CURRENT_GENERATION};
use asha_sink::side::SideState;

use common::{Call, MockSideHandle};

const LEFT: &str = "left";
const RIGHT: &str = "right";
const HISYNC: u64 = 1234;

struct Fixture {
    d: Arc<Device>,
    left: MockSideHandle,
    right: MockSideHandle,
}

impl Fixture {
    fn new() -> Self {
        Self {
            d: Device::new("MockDevice", Some(Arc::new(ForwardingGate::new()))),
            left: MockSideHandle::new(true, HISYNC),
            right: MockSideHandle::new(false, HISYNC),
        }
    }

    /// Port of `InitToState`: stably progress to the given state.
    fn init_to(&mut self, state: AudioState, both: bool) {
        // Sides are only handed to the device once they reached STOPPED.
        self.d.remove_side(LEFT);
        self.d.remove_side(RIGHT);
        self.left.reset();
        self.right.reset();
        assert_eq!(self.d.state(), AudioState::Uninitialized);
        assert_eq!(self.left.state(), SideState::Stopped);
        assert_eq!(self.right.state(), SideState::Stopped);
        if state == AudioState::Uninitialized {
            return;
        }

        self.d.add_side(LEFT, self.left.clone().boxed());
        assert_eq!(self.left.state(), SideState::Stopped);
        if both {
            self.d.add_side(RIGHT, self.right.clone().boxed());
            assert_eq!(self.right.state(), SideState::Stopped);
        }
        assert_eq!(self.d.state(), AudioState::Stopped);
        if state == AudioState::Stopped {
            return;
        }

        self.d.stream_start();
        assert_eq!(self.d.state(), AudioState::StartStreaming);
        if state == AudioState::StartStreaming {
            return;
        }

        assert!(self.left.called(Call::Start));
        assert_eq!(u8::from(both), self.left.arg(Call::Start));
        self.d.on_side_start_status(LEFT, true);
        assert_eq!(self.left.state(), SideState::Streaming);
        if both {
            self.d.on_side_start_status(RIGHT, true);
            assert_eq!(self.right.state(), SideState::Streaming);
        }
        assert_eq!(self.d.state(), AudioState::Streaming);
    }
}

// ---------------------------------------------------------------------
// Test_Device.cxx ports
// ---------------------------------------------------------------------

#[test]
fn device_init() {
    let f = Fixture::new();
    assert_eq!(f.d.state(), AudioState::Uninitialized);
    assert_eq!(f.d.side_count(), 0);
    assert_eq!(f.d.name(), "MockDevice");
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::None);
}

#[test]
fn device_remove_all_from_every_state() {
    for (state, both) in [
        (AudioState::Uninitialized, false),
        (AudioState::Stopped, false),
        (AudioState::Streaming, false),
        (AudioState::Uninitialized, true),
        (AudioState::Stopped, true),
        (AudioState::Streaming, true),
    ] {
        let mut f = Fixture::new();
        f.init_to(state, both);
        f.d.remove_side(LEFT);
        f.d.remove_side(RIGHT);
        assert_eq!(
            f.d.state(),
            AudioState::Uninitialized,
            "state {state:?} both {both}"
        );
    }
}

#[test]
fn device_remove_one_init() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Stopped, true);
    f.d.remove_side(RIGHT);
    // Left was notified.
    assert!(f.left.called(Call::Other));
    assert_eq!(0, f.left.arg(Call::Other));
    assert_eq!(f.d.state(), AudioState::Stopped);
}

#[test]
fn device_remove_one_streaming() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    f.d.remove_side(RIGHT);
    assert!(f.left.called(Call::Other));
    assert_eq!(0, f.left.arg(Call::Other));
    // Removing a side while streaming stops and restarts the stream.
    assert!(f.left.called(Call::Stop));
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert_eq!(f.left.state(), SideState::WaitingForStop);
    f.d.on_side_stop_write(LEFT, true);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert!(f.left.called(Call::Start));
    assert_eq!(
        0,
        f.left.arg(Call::Start),
        "otherstate false: one side left"
    );
    assert_eq!(f.left.state(), SideState::WaitingForStream);
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

#[test]
fn device_add_one_init() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Uninitialized, false);
    f.d.add_side(RIGHT, f.right.clone().boxed());
    assert_eq!(f.d.state(), AudioState::Stopped);
    assert_eq!(f.right.state(), SideState::Stopped);
}

#[test]
fn device_add_one_stopped() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Stopped, false);
    f.d.add_side(RIGHT, f.right.clone().boxed());
    assert_eq!(f.d.state(), AudioState::Stopped);
    assert_eq!(f.right.state(), SideState::Stopped);
    assert_eq!(f.left.state(), SideState::Stopped);
}

#[test]
fn device_add_one_streaming() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    f.d.add_side(RIGHT, f.right.clone().boxed());
    // Already streaming: stop, then restart both.
    assert!(f.left.called(Call::Stop));
    // The Stop write completes inline (the transports write
    // Synchronously), so the restart chain has already run.
    assert_eq!(f.d.state(), AudioState::StartStreaming);

    // Both sides are asked to start again.
    assert!(f.left.called(Call::Start));
    assert!(f.right.called(Call::Start));
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert_eq!(f.left.state(), SideState::WaitingForStream);
    assert_eq!(f.right.state(), SideState::WaitingForStream);

    // Once both are ready: STREAMING.
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.left.state(), SideState::Streaming);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    f.d.on_side_start_status(RIGHT, true);
    assert_eq!(f.right.state(), SideState::Streaming);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

#[test]
fn device_fail_one_stream_start() {
    let mut f = Fixture::new();
    f.init_to(AudioState::StartStreaming, false);
    f.left.clear_calls();
    // A rejected start no longer re-issues the Start directly (the
    // Field fix): it writes a clearing Stop first — the aid's
    // Session never saw a Stop, so in its state a Start is illegal —
    // And the Stop's completion (delivered inline, the write is
    // Synchronous) issues the one fresh Start. (Before nothing
    // Delivered that completion: the side stayed parked in
    // Pending=StopForRejectRecovery and the stream stayed silent.)
    f.d.on_side_start_status(LEFT, false);
    assert!(f.left.called(Call::Stop));
    assert!(
        f.left.called(Call::Start),
        "the recovery re-Start follows the Stop"
    );
    assert_eq!(f.left.state(), SideState::WaitingForStream);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    // A duplicate external completion is a guarded no-op.
    f.left.clear_calls();
    f.d.on_side_stop_write(LEFT, true);
    assert!(!f.left.called(Call::Start));
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.left.state(), SideState::Streaming);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

/// The clearing Stop's own AudioStatus (OK) arrives while the Stop is
/// Being written — i.e. BEFORE the fresh Start is issued — and the
/// Notification thread can deliver it after the Start is already
/// Pending. It must not be taken for the Start's acceptance (the aid
/// May still reject the real Start).
#[test]
fn device_stale_stop_status_does_not_accept_the_fresh_start() {
    let mut f = Fixture::new();
    f.init_to(AudioState::StartStreaming, false);
    f.d.on_side_start_status(LEFT, false); // Stop, then the fresh Start
    assert_eq!(f.left.state(), SideState::WaitingForStream);
    let start_epoch = f.d.start_epoch_of(LEFT);
    assert!(start_epoch > 0);
    // The Stop's OK status was sampled on arrival, during the Stop
    // Write: an epoch older than the Start issued right after it.
    f.d.on_side_start_status_at(LEFT, true, start_epoch - 1);
    assert_eq!(
        f.left.state(),
        SideState::WaitingForStream,
        "the Stop's status must not complete the Start"
    );
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    // The real Start's status arrives after the Start was issued.
    f.d.on_side_start_status_at(LEFT, true, start_epoch);
    assert_eq!(f.left.state(), SideState::Streaming);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

/// Removing one side while streaming stops the survivor under the
/// Aggregator's device-map lock; its Stop completion is delivered by
/// `flush_stop_completions` once that lock is released, and the restart
/// Chain then starts the survivor again.
#[test]
fn device_remove_side_while_streaming_restarts_the_survivor_after_flush() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    f.right.clear_calls();
    assert!(f.d.remove_side(LEFT));
    assert!(f.right.called(Call::Stop));
    assert!(
        !f.right.called(Call::Start),
        "completion is deferred to the flush"
    );
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    f.d.flush_stop_completions();
    assert!(f.right.called(Call::Start), "the survivor restarts");
    assert_eq!(f.right.state(), SideState::WaitingForStream);
    // Nothing left to deliver.
    f.right.clear_calls();
    f.d.flush_stop_completions();
    assert!(!f.right.called(Call::Start));
}

#[test]
fn device_rejected_start_gives_up_after_two() {
    let mut f = Fixture::new();
    f.init_to(AudioState::StartStreaming, false);
    f.left.clear_calls();
    // First reject: the clearing Stop + one re-Start (the recovery).
    f.d.on_side_start_status(LEFT, false);
    assert!(f.left.called(Call::Stop));
    assert!(f.left.called(Call::Start));
    f.left.clear_calls();
    // Second reject: give up — no further writes, the side stays
    // Stopped. (The legacy behavior re-issued the Start
    // Unconditionally: in the field the aid answered ~26 rejects per
    // Second until the user intervened.)
    f.d.on_side_start_status(LEFT, false);
    assert!(!f.left.called(Call::Start));
    assert!(!f.left.called(Call::Stop));
    assert_eq!(f.left.state(), SideState::Stopped);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    // A later streaming transition is a fresh cycle: the counter was
    // Reset, so the recovery gets its full Stop + re-Start chance.
    f.d.stream_stop();
    assert_eq!(f.d.state(), AudioState::Stopped);
    f.left.clear_calls();
    f.d.stream_start();
    assert!(f.left.called(Call::Start));
    f.left.clear_calls();
    f.d.on_side_start_status(LEFT, false);
    assert!(f.left.called(Call::Stop), "fresh cycle retries via Stop");
}

#[test]
fn device_fail_two_stream_start() {
    let mut f = Fixture::new();
    f.init_to(AudioState::StartStreaming, true);
    f.left.clear_calls();
    f.right.clear_calls();
    f.d.on_side_start_status(LEFT, true);
    f.d.on_side_start_status(RIGHT, false);
    assert_eq!(f.left.state(), SideState::Streaming);
    assert!(!f.left.called(Call::Start));
    // The rejected side recovers per-side: a clearing Stop, then a
    // Re-Start (the field fix); the streaming side is not
    // Touched.
    assert!(f.right.called(Call::Stop));
    assert!(f.right.called(Call::Start));
    assert_eq!(f.right.state(), SideState::WaitingForStream);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert!(!f.left.called(Call::Stop));
    f.d.on_side_start_status(RIGHT, true);
    assert_eq!(f.right.state(), SideState::Streaming);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

#[test]
fn device_stop_start_single() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    f.d.stream_stop();
    // The stop completes INLINE now (the synchronous write-completion
    // Dispatch — the fix; the old contract waited for an
    // External on_side_stop_write that nothing in the real wiring
    // Ever issued, stranding the side pending=StopForStop).
    assert_eq!(f.d.state(), AudioState::Stopped);
    assert_eq!(f.left.state(), SideState::Stopped);
    assert!(f.left.called(Call::Stop));
    // A duplicate completion is a guarded no-op.
    f.d.on_side_stop_write(LEFT, true);
    assert_eq!(f.d.state(), AudioState::Stopped);
    f.d.stream_start();
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert_eq!(f.left.state(), SideState::WaitingForStream);
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

#[test]
fn device_stop_start_both() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    f.d.stream_stop();
    // Both stop completions dispatch inline; the second one observes
    // All sides Stopped and lands the device in Stopped.
    assert_eq!(f.d.state(), AudioState::Stopped);
    assert_eq!(f.left.state(), SideState::Stopped);
    assert_eq!(f.right.state(), SideState::Stopped);
    assert!(f.left.called(Call::Stop));
    assert!(f.right.called(Call::Stop));
    // Duplicate completions are guarded no-ops.
    f.d.on_side_stop_write(LEFT, true);
    f.d.on_side_stop_write(RIGHT, true);
    assert_eq!(f.d.state(), AudioState::Stopped);
    f.d.stream_start();
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert_eq!(f.left.state(), SideState::WaitingForStream);
    assert_eq!(f.right.state(), SideState::WaitingForStream);
    assert!(f.left.called(Call::Start));
    assert!(f.right.called(Call::Start));
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    f.d.on_side_start_status(RIGHT, true);
    assert_eq!(f.d.state(), AudioState::Streaming);
}

#[test]
fn device_restart_streaming_both() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    let gen = f.d.stream_generation();
    assert_eq!(gen, 1, "the first start completes generation 1");
    f.left.clear_calls();
    f.right.clear_calls();

    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Accepted);
    // The restart SELF-COMPLETES now (the inline write-completion
    // Dispatch — the fix): both stop writes land, both
    // Completions are dispatched in order, and only once ALL sides
    // Are stopped does the restart re-start them. The intermediate
    // "stop written, start not yet" state is no longer observable
    // From outside; the ordering guarantee it tested still holds —
    // The starts fire strictly after both stops.
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert!(f.left.called(Call::Stop));
    assert!(f.right.called(Call::Stop));
    assert!(f.left.called(Call::Start));
    assert!(f.right.called(Call::Start));
    assert_eq!(
        f.d.stream_generation(),
        gen,
        "not ready until the start is acknowledged"
    );

    // Not restartable while the start acks are in flight.
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Already);
    assert_eq!(f.d.stream_generation(), gen);

    // Duplicate stop completions are guarded no-ops (they must not
    // Clobber the re-armed start pending).
    f.d.on_side_stop_write(LEFT, true);
    f.d.on_side_stop_write(RIGHT, true);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert!(f.left.called(Call::Start));

    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert_eq!(f.d.stream_generation(), gen);
    f.d.on_side_start_status(RIGHT, true);
    assert_eq!(f.d.state(), AudioState::Streaming);
    assert_eq!(f.d.stream_generation(), gen + 1);
}

#[test]
fn device_restart_single_side() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    f.left.clear_calls();
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Accepted);
    assert!(f.left.called(Call::Stop));
    f.d.on_side_stop_write(LEFT, true);
    assert!(f.left.called(Call::Start));
    assert_eq!(0, f.left.arg(Call::Start));
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.d.state(), AudioState::Streaming);
    assert_eq!(f.d.stream_generation(), 2);
}

#[test]
fn device_restart_with_failed_stop_write() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    f.left.clear_calls();
    f.right.clear_calls();
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Accepted);
    f.d.on_side_stop_write(LEFT, false);
    f.d.on_side_stop_write(RIGHT, false);
    assert!(f.left.called(Call::Start));
    assert!(f.right.called(Call::Start));
}

#[test]
fn device_restart_generation_only_advances_on_acknowledged_start() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    let gen = f.d.stream_generation();
    f.left.clear_calls();
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Accepted);
    f.d.on_side_stop_write(LEFT, true);
    f.d.on_side_start_status(LEFT, false); // device refused
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert_eq!(f.d.stream_generation(), gen);
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Already);
    // The recovery: the clearing Stop must land before the
    // Fresh Start exists to be acknowledged.
    f.d.on_side_stop_write(LEFT, true);
    f.d.on_side_start_status(LEFT, true); // retried start acknowledged
    assert_eq!(f.d.state(), AudioState::Streaming);
    assert_eq!(f.d.stream_generation(), gen + 1);
}

#[test]
fn device_restart_while_stopped_starts() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Stopped, true);
    f.left.clear_calls();
    f.right.clear_calls();
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Accepted);
    assert_eq!(f.d.state(), AudioState::StartStreaming);
    assert!(f.left.called(Call::Start));
    assert!(!f.left.called(Call::Stop));
}

#[test]
fn device_restart_with_queued_state_change() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    f.d.stream_stop(); // begins a stop
    f.d.stream_start(); // queued behind it
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Already);
    f.d.on_side_stop_write(LEFT, true);
    f.d.on_side_stop_write(RIGHT, true); // -> STOPPED -> queued start runs
    assert_eq!(f.d.state(), AudioState::StartStreaming);
}

#[test]
fn device_volume_reaches_only_the_requested_ear() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Stopped, true);
    f.d.set_stream_volume(true, -100);
    assert_eq!(f.left.volume_calls(), vec![-100]);
    assert!(f.right.volume_calls().is_empty());
    f.d.set_stream_volume(false, -3);
    assert_eq!(f.right.volume_calls(), vec![-3]);
}

// ---------------------------------------------------------------------
// Audio path: sequence, L/R separation, mono, encoder continuity
// ---------------------------------------------------------------------

fn ramp(seed: i16) -> RawS16 {
    let mut f = RawS16::default();
    for i in 0..asha_sink::audio::SAMPLE_COUNT {
        f.l[i] = seed.wrapping_add(i as i16 * 7).wrapping_mul(3);
        f.r[i] = seed.wrapping_sub(i as i16 * 5).wrapping_mul(11);
    }
    f
}

#[test]
fn audio_sequence_wraps_mod_256() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    for i in 0..300u32 {
        assert!(f.d.send_audio(&ramp(i as i16), CURRENT_GENERATION));
        assert_eq!(f.left.last_seq(), (i % 256) as u8);
    }
    assert_eq!(f.d.audio_seq(), (300 % 256) as u8);
    assert_eq!(f.left.seqs().len(), 300);
}

#[test]
fn audio_left_right_separation_and_encoder_continuity() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, true);
    let frames: Vec<RawS16> = (0..5).map(|i| ramp(i * 31)).collect();
    let mut enc_l = Encoder::new(EncoderRate::RATE_64000);
    let mut enc_r = Encoder::new(EncoderRate::RATE_64000);
    let mut out = [0u8; 160];
    for fr in &frames {
        assert!(f.d.send_audio(fr, CURRENT_GENERATION));
        enc_l.encode(&mut out, &fr.l);
        assert_eq!(f.left.last_payload(), out, "left payload bit-exact");
        enc_r.encode(&mut out, &fr.r);
        assert_eq!(f.right.last_payload(), out, "right payload bit-exact");
        // Shared sequence number.
        assert_eq!(f.left.last_seq(), f.right.last_seq());
    }
    // State continuity: identical to independent encoders fed the same
    // Channels.
    assert_eq!(f.d.encoder_state_left(), *enc_l.state_dump());
    assert_eq!(f.d.encoder_state_right(), *enc_r.state_dump());
}

#[test]
fn audio_mono_mix_uses_the_single_encoder() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    let frames: Vec<RawS16> = (0..4).map(|i| ramp(i * 17)).collect();
    let mut mono_enc = Encoder::new(EncoderRate::RATE_64000);
    let mut out = [0u8; 160];
    for fr in &frames {
        assert!(f.d.send_audio(fr, CURRENT_GENERATION));
        mono_enc.encode(&mut out, &fr.mono_mix());
        assert_eq!(f.left.last_payload(), out, "mono payload bit-exact");
    }
    assert_eq!(f.d.encoder_state_left(), *mono_enc.state_dump());
    // The right encoder is untouched on the mono path.
    assert_eq!(
        f.d.encoder_state_right(),
        *Encoder::new(EncoderRate::RATE_64000).state_dump()
    );
}

#[test]
fn audio_restart_resets_encoder_and_sequence() {
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    for i in 0..7 {
        assert!(f.d.send_audio(&ramp(i), CURRENT_GENERATION));
    }
    assert_eq!(f.d.audio_seq(), 7);
    assert_ne!(
        f.d.encoder_state_left(),
        *Encoder::new(EncoderRate::RATE_64000).state_dump()
    );

    // Restart through the sink's own lifecycle.
    assert_eq!(f.d.restart(), asha_protocol::RestartResult::Accepted);
    f.d.on_side_stop_write(LEFT, true);
    f.d.on_side_start_status(LEFT, true);
    assert_eq!(f.d.state(), AudioState::Streaming);
    assert_eq!(f.d.audio_seq(), 0);
    assert_eq!(
        f.d.encoder_state_left(),
        *Encoder::new(EncoderRate::RATE_64000).state_dump()
    );
    assert_eq!(
        f.d.encoder_state_right(),
        *Encoder::new(EncoderRate::RATE_64000).state_dump()
    );
    // The next frame encodes identically to a fresh encoder.
    let fr = ramp(99);
    assert!(f.d.send_audio(&fr, CURRENT_GENERATION));
    let mut enc = Encoder::new(EncoderRate::RATE_64000);
    let mut out = [0u8; 160];
    enc.encode(&mut out, &fr.mono_mix());
    assert_eq!(f.left.last_payload(), out);
}

#[test]
fn audio_frames_are_161_bytes_on_the_transport() {
    // The 161-byte layout is pinned in audio.rs; the transport sees the
    // Full frame (seq + 160 payload) — the mock records seq+payload,
    // Which together are the complete packet.
    let mut f = Fixture::new();
    f.init_to(AudioState::Streaming, false);
    assert!(f.d.send_audio(&ramp(1), CURRENT_GENERATION));
    assert_eq!(f.left.last_payload().len(), 160);
    assert_eq!(f.left.last_seq(), 0);
}

// ---------------------------------------------------------------------
// Aggregator lifecycle
// ---------------------------------------------------------------------

#[test]
fn aggregator_lifecycle_and_generation_accounting() {
    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(gate, SinkConfig::default());
    assert_eq!(agg.view_stream().state, StreamViewState::None);

    let left = MockSideHandle::new(true, 77);
    agg.on_add_device(
        "/org/bluez/hci0/dev1",
        "LeftHA",
        left.props,
        left.clone().boxed(),
    );
    agg.side_ready("/org/bluez/hci0/dev1");
    assert_eq!(agg.device_count(), 1);
    assert_eq!(agg.view_stream().state, StreamViewState::Stopped);
    assert_eq!(agg.view_stream().devices, 1);

    let device = agg.device_of(77).expect("pipeline exists");
    device.stream_start();
    assert_eq!(agg.view_stream().state, StreamViewState::Starting);
    device.on_side_start_status("/org/bluez/hci0/dev1", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
    let gen_streaming = agg.view_stream().generation;
    assert_eq!(gen_streaming, 1);

    // Restart via the aggregated control path.
    assert_eq!(agg.restart_stream(), asha_protocol::RestartResult::Accepted);
    device.on_side_stop_write("/org/bluez/hci0/dev1", true);
    device.on_side_start_status("/org/bluez/hci0/dev1", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
    assert_eq!(agg.view_stream().generation, 2);

    // Removing the last side erases the device but the generation
    // Never goes backwards.
    agg.on_remove_device("/org/bluez/hci0/dev1");
    assert_eq!(agg.device_count(), 0);
    let view = agg.view_stream();
    assert_eq!(view.state, StreamViewState::None);
    assert_eq!(view.generation, 2, "removed generations are preserved");
    assert_eq!(agg.restart_stream(), asha_protocol::RestartResult::None);
}

/// The regression: an AudioStatus notification must reach the
/// Device through the aggregator — the sink app's notify callback calls
/// Exactly this entry point. Before the fix the callback only logged,
/// The side stayed WaitingForStream, and not one audio frame was ever
/// Sent (the btsnoop evidence: the aid granted 8 credits, confirmed
/// Start on air, and the controller transmitted zero audio packets).
#[test]
fn audio_status_notify_routes_through_the_aggregator() {
    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(gate, SinkConfig::default());
    // The real wiring (control.rs): the stream-changed callback
    // Re-enters the aggregator via view_stream. Reproduce it here,
    // Or the test cannot catch the deadlock class (a notify
    // Routed while the devices lock is held freezes the notifier).
    agg.set_stream_changed({
        let agg = Arc::clone(&agg);
        move || {
            let _ = agg.view_stream();
        }
    });
    let left = MockSideHandle::new(true, 88);
    agg.on_add_device(
        "/org/bluez/hci0/devX",
        "LeftHA",
        left.props,
        left.clone().boxed(),
    );
    agg.side_ready("/org/bluez/hci0/devX");
    let device = agg.device_of(88).expect("pipeline exists");
    device.stream_start();
    assert_eq!(agg.view_stream().state, StreamViewState::Starting);

    // The aid's start confirmation, routed the way the sink app does
    // It. Run it on a watchdog thread: with the devices lock held
    // Across the call (the bug) this deadlocks instead of
    // Returning, and the test must FAIL, not hang.
    {
        let agg = Arc::clone(&agg);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            agg.on_side_start_status("/org/bluez/hci0/devX", true);
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("on_side_start_status must not deadlock");
    }
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);

    // A duplicate notify (no pending start) is a no-op.
    agg.on_side_start_status("/org/bluez/hci0/devX", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);

    // A notify for an unknown side path is a no-op.
    agg.on_side_start_status("/org/bluez/hci0/unknown", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
}

// ---------------------------------------------------------------------
// Regression: pause -> resume must restart the aid
// ---------------------------------------------------------------------

/// The 15:45:42 hardware run: pw PAUSED (stop), pw STREAMING (resume).
/// With `buffer=threaded` + START_DISPATCH_ENABLED=false the old code
/// Sent no ACP Stop at pause and no ACP Start at resume — the aid
/// Stayed stopped and the stream never came back. The stop must now
/// COMPLETE by itself (the synchronous write-completion dispatch):
/// State Stopped, no stranded pending, and the resume must dispatch a
/// Fresh Start that reaches Streaming through the aid's ack.
#[test]
fn pause_then_resume_restarts_the_stream() {
    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(gate, SinkConfig::default());
    // The real wiring re-enters view_stream on every change.
    agg.set_stream_changed({
        let agg = Arc::clone(&agg);
        move || {
            let _ = agg.view_stream();
        }
    });
    let left = MockSideHandle::new(true, 88);
    agg.on_add_device(
        "/org/bluez/hci0/devX",
        "LeftHA",
        left.props,
        left.clone().boxed(),
    );
    agg.side_ready("/org/bluez/hci0/devX");
    let device = agg.device_of(88).expect("pipeline exists");

    // First session: start -> aid ack -> Streaming.
    device.stream_start();
    assert!(left.called(common::Call::Start));
    agg.on_side_start_status("/org/bluez/hci0/devX", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);

    // PAUSE (pw StreamStop): the ACP Stop goes out and the stop
    // COMPLETES by itself — state Stopped, no stranded pending. The
    // Old code left the side pending=StopForStop with state
    // UNINITIALIZED (nothing ever called on_side_stop_write).
    left.clear_calls();
    device.stream_stop();
    assert!(
        left.called(common::Call::Stop),
        "the pause must write an ACP Stop"
    );
    assert_eq!(device.state(), asha_sink::device::AudioState::Stopped);

    // RESUME (pw StreamStart): a fresh ACP Start, and the aid's ack
    // Brings the device back to Streaming — the exact hardware
    // Sequence that produced silence before the fix.
    left.clear_calls();
    device.stream_start();
    assert!(
        left.called(common::Call::Start),
        "the resume must write a fresh ACP Start"
    );
    assert_eq!(agg.view_stream().state, StreamViewState::Starting);
    agg.on_side_start_status("/org/bluez/hci0/devX", true);
    assert_eq!(
        agg.view_stream().state,
        StreamViewState::Streaming,
        "audio flows again after the resume ack"
    );
}

/// A stop whose ACP write FAILS must still complete the stop (the
/// Side lands Stopped, the device lands Stopped) — the old early
/// Return stranded the device in UNINITIALIZED and every later resume
/// Deferred into nothing.
#[test]
fn stop_with_failed_write_still_completes() {
    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(gate, SinkConfig::default());
    let left = MockSideHandle::new(true, 89);
    agg.on_add_device(
        "/org/bluez/hci0/devY",
        "LeftHA",
        left.props,
        left.clone().boxed(),
    );
    agg.side_ready("/org/bluez/hci0/devY");
    let device = agg.device_of(89).expect("pipeline exists");

    device.stream_start();
    agg.on_side_start_status("/org/bluez/hci0/devY", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);

    // Make the transport's stop write fail from here on.
    left.set_transport_stop_result(false);
    device.stream_stop();
    assert_eq!(
        device.state(),
        asha_sink::device::AudioState::Stopped,
        "a failed stop write still completes the stop"
    );

    // And the resume still works after the failed-write stop.
    left.set_transport_stop_result(true);
    device.stream_start();
    agg.on_side_start_status("/org/bluez/hci0/devY", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
}

// ---------------------------------------------------------------------
// Regression: the phone-faithful volume sequence
// ---------------------------------------------------------------------

/// The decoded phone capture: ACP-Start carries a constant volume byte
/// (0xc0) and the REAL volume is written to the Volume characteristic
/// Right after the Start ack (WriteCmd 0xE0 ×3). Our sink sent the
/// Same Start byte but never wrote the characteristic — so every
/// (re)start settled the aid at the Start byte's volume ("keeps
/// Applying the older volume"). After the fix, every completed start
/// Re-asserts the TRACKED volume on the characteristic, and a recorded
/// Runtime change (the manager's VOLUME sync) is what the next start
/// Carries — never a stale startup value.
#[test]
fn post_start_volume_write_matches_the_phone() {
    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(gate, SinkConfig::default());
    let left = MockSideHandle::new(true, 91);
    agg.on_add_device(
        "/org/bluez/hci0/devV",
        "LeftHA",
        left.props,
        left.clone().boxed(),
    );
    agg.side_ready("/org/bluez/hci0/devV");
    let device = agg.device_of(91).expect("pipeline exists");

    // First session: Start (config volume in the byte) + the
    // Post-Start characteristic write with the SAME tracked volume.
    device.stream_start();
    agg.on_side_start_status("/org/bluez/hci0/devV", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
    assert_eq!(
        left.start_volumes(),
        vec![-64],
        "the Start byte stays the config volume"
    );
    assert_eq!(
        left.volume_calls(),
        vec![-64],
        "the post-Start write re-asserts it"
    );

    // A recorded runtime change (the manager wrote the aid's
    // Characteristic and told us): record-only — no immediate write.
    device.note_volume(true, -32);
    assert_eq!(left.volume_calls(), vec![-64], "note_volume writes nothing");

    // The next start carries the NEW value in both the Start byte and
    // The post-Start write — the aid is never reverted to -64.
    device.restart();
    agg.on_side_start_status("/org/bluez/hci0/devV", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
    assert_eq!(left.start_volumes(), vec![-64, -32]);
    assert_eq!(left.volume_calls(), vec![-64, -32]);
}

/// The `VOLUME` control command is the runtime write path: it applies
/// the value to BOTH ears immediately and does not disturb the stream
/// lifecycle (no Stop/Start, no generation bump).
#[test]
fn control_volume_writes_both_ears_without_a_restart() {
    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(gate, SinkConfig::default());
    let left = MockSideHandle::new(true, 77);
    let right = MockSideHandle::new(false, 77);
    agg.on_add_device("/dev/l", "PairHA", left.props, left.clone().boxed());
    agg.on_add_device("/dev/r", "PairHA", right.props, right.clone().boxed());
    agg.side_ready("/dev/l");
    agg.side_ready("/dev/r");
    let device = agg.device_of(77).expect("device");
    device.stream_start();
    agg.on_side_start_status("/dev/l", true);
    agg.on_side_start_status("/dev/r", true);
    assert_eq!(agg.view_stream().state, StreamViewState::Streaming);
    let generation = agg.view_stream().generation;

    let left_before = left.volume_calls();
    let right_before = right.volume_calls();
    StreamControl::set_volume(agg.as_ref(), -32);
    assert_eq!(left.volume_calls()[left_before.len()..], [-32]);
    assert_eq!(right.volume_calls()[right_before.len()..], [-32]);
    assert_eq!(
        agg.view_stream().generation,
        generation,
        "a volume write never restarts the stream"
    );
}

// ---------------------------------------------------------------------
// Control server end-to-end (asha-protocol over a real unix socket)
// ---------------------------------------------------------------------

#[tokio::test]
async fn control_end_to_end_over_real_socket() {
    let path = std::env::temp_dir().join(format!("asha_sink_test_{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);

    let gate = Arc::new(ForwardingGate::new());
    let agg = Aggregator::new(Arc::clone(&gate), SinkConfig::default());

    // One binaural device, both sides, driven through the aggregator.
    let left = MockSideHandle::new(true, 555);
    let right = MockSideHandle::new(false, 555);
    agg.on_add_device("/dev/l", "PairHA", left.props, left.clone().boxed());
    agg.on_add_device("/dev/r", "PairHA", right.props, right.clone().boxed());
    agg.side_ready("/dev/l");
    agg.side_ready("/dev/r");
    let device = agg.device_of(555).expect("device");

    let server = start_control(path.to_str().unwrap(), Arc::clone(&agg), Arc::clone(&gate))
        .expect("server starts");
    assert!(server.bound());

    let c = AshaForwardingController::new(path.to_str().unwrap());
    c.connect().await.expect("client connects");

    // PING + STATE.
    c.ping().await.expect("ping");
    let st = c.query_state().await.expect("state");
    assert!(!st.held);
    assert_eq!(st.generation, 0);

    // HOLD / RELEASE drive the real gate.
    let held = c.hold_forwarding(true).await.expect("hold");
    assert!(held.held);
    assert!(gate.held());
    // The gate never touches the ASHA lifecycle.
    assert_eq!(device.state(), AudioState::Stopped);
    let open = c.hold_forwarding(false).await.expect("release");
    assert!(!open.held);
    assert!(!gate.held());

    // STREAM: not ready yet.
    let ss = c.query_stream().await.expect("stream");
    assert_eq!(ss.state, StreamViewState::Stopped);
    assert_eq!(ss.devices, 1);

    // VOLUME: the runtime write reaches BOTH ears, and the response
    // carries the applied value.
    let vol = c.set_volume(-32).await.expect("volume");
    assert_eq!(vol.value, -32);
    assert_eq!(left.volume_calls(), vec![-32]);
    assert_eq!(right.volume_calls(), vec![-32]);

    // SUBSCRIBE before the transitions, then restart through STREAM.
    let sub = StreamEventSubscriber::new(path.to_str().unwrap());
    let snap = sub.subscribe().await.expect("subscribe");
    assert_eq!(snap.state, Some(StreamViewState::Stopped));
    assert_eq!(snap.generation, Some(0));

    // Drive the device to streaming: the subscriber sees the events.
    device.stream_start();
    device.on_side_start_status("/dev/l", true);
    device.on_side_start_status("/dev/r", true);
    let mut seen_streaming_gen1 = false;
    for _ in 0..4 {
        let ev = sub.next_event().await.expect("event");
        if ev.ready() && ev.generation.unwrap_or(0) >= 1 {
            seen_streaming_gen1 = true;
            break;
        }
    }
    assert!(seen_streaming_gen1, "subscriber saw the streaming event");

    // STREAM command (restart) through the device's own lifecycle.
    let out = c.restart_stream().await.expect("restart");
    assert!(out.accepted());
    assert_eq!(device.state(), AudioState::StartStreaming);
    device.on_side_stop_write("/dev/l", true);
    device.on_side_stop_write("/dev/r", true);
    device.on_side_start_status("/dev/l", true);
    device.on_side_start_status("/dev/r", true);

    let mut seen_gen2 = false;
    for _ in 0..6 {
        let ev = sub.next_event().await.expect("event");
        if ev.ready() && ev.generation.unwrap_or(0) >= 2 {
            seen_gen2 = true;
            break;
        }
    }
    assert!(seen_gen2, "subscriber saw the restarted stream generation");

    let ss = c.query_stream().await.expect("stream");
    assert_eq!(ss.state, StreamViewState::Streaming);
    assert_eq!(ss.generation, 2);
    assert_eq!(ss.devices, 1);

    sub.unsubscribe().await.expect("unsubscribe");
    c.close().await;
    server.shutdown().await;
    let _ = std::fs::remove_file(&path);
}
