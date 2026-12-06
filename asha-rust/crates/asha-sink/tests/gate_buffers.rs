// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Port of the C++ `test_Gate.cxx`: the forwarding gate, every buffer
//! Algorithm under the gate, and the device-level send gate.

mod common;

use std::sync::Arc;
use std::time::Duration;

use asha_sink::audio::{RawS16, WriteStatus};
use asha_sink::buffer::{
    Buffer, BufferNone, BufferPoll, BufferThreaded, BufferTimed, DeviceAudio, MockTransport,
};
use asha_sink::device::{AudioState, Device};
use asha_sink::gate::ForwardingGate;
use asha_sink::side::SideTransport as _;

use common::{MockSideHandle, SocketSide};

fn frame(marker: i16) -> RawS16 {
    MockTransport::frame(marker)
}

fn wait_for(mut pred: impl FnMut() -> bool, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    pred()
}

// ---------------------------------------------------------------------
// Gate
// ---------------------------------------------------------------------

#[test]
fn gate_transitions() {
    let gate = ForwardingGate::new();
    assert!(!gate.view().held);
    assert_eq!(gate.view().generation, 0);

    let g1 = gate.hold();
    assert_eq!(g1, 1);
    assert!(gate.held());
    assert_eq!(gate.view().generation, 1);

    // Idempotent hold: no generation change.
    assert_eq!(gate.hold(), 1);
    assert_eq!(gate.view().generation, 1);

    let g3 = gate.release();
    assert_eq!(g3, 2);
    assert!(!gate.held());

    // Idempotent release.
    assert_eq!(gate.release(), 2);

    assert_eq!(gate.hold(), 3);
    assert_eq!(gate.release(), 4);

    // Consistency invariant from an open generation-0 start: held
    // Exactly when the generation is odd.
    let v = gate.view();
    assert_eq!(v.held, v.generation % 2 == 1);
}

#[test]
fn gate_concurrent_toggles() {
    let gate = Arc::new(ForwardingGate::new());
    const THREADS: usize = 8;
    const TOGGLES: usize = 500;

    let mut handles = Vec::new();
    for _ in 0..THREADS {
        let gate = Arc::clone(&gate);
        handles.push(std::thread::spawn(move || {
            for _ in 0..TOGGLES {
                gate.hold();
                let view = gate.view();
                assert_eq!(view.held, view.generation % 2 == 1);
                gate.release();
                let view = gate.view();
                assert_eq!(view.held, view.generation % 2 == 1);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let view = gate.view();
    // Every thread ends with a release: open and even, exact value
    // Depends on absorbed idempotent overlaps.
    assert!(!view.held);
    assert_eq!(view.generation % 2, 0);
    assert!(view.generation >= 2);
}

// ---------------------------------------------------------------------
// BufferNone
// ---------------------------------------------------------------------

#[test]
fn buffer_none_gate() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferNone::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    // Open: frame goes out.
    let p = buffer.next_buffer().unwrap();
    *p = frame(101);
    buffer.send_buffer();
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(transport.real_sends(), vec![101]);

    // Held: no buffer, and a defensive send is counted, not sent.
    gate.hold();
    assert!(buffer.next_buffer().is_none());
    buffer.send_buffer();
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        buffer
            .stats()
            .gate_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // Release: forwarding resumes with fresh audio.
    gate.release();
    let p = buffer.next_buffer().unwrap();
    *p = frame(102);
    buffer.send_buffer();
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    assert_eq!(transport.real_sends(), vec![101, 102]);
}

#[test]
fn gate_does_not_touch_stream_lifecycle() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferNone::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    buffer.stream_start();
    assert_eq!(
        transport.starts.load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    gate.hold();
    gate.hold();
    gate.release();
    gate.release();
    assert_eq!(
        transport.starts.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        transport.stops.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

// ---------------------------------------------------------------------
// BufferThreaded
// ---------------------------------------------------------------------

#[test]
fn buffer_threaded_open_forwarding() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    // Fill the ring before the delivery thread exists; arm the blocker
    // So the first flush send parks deterministically.
    transport.block(true);
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(10 + i);
        buffer.send_buffer();
    }
    buffer.stream_start();
    assert_eq!(
        transport.starts.load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    assert!(transport.wait_in_send(1, 2000));
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    transport.block(false);
    let occ = |b: &BufferThreaded<4>| {
        b.stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(wait_for(|| occ(&buffer) == 0, 2000));

    // The startup flush sent every frame exactly once, in ring order,
    // With no failures (regression for the inverted-check bug).
    assert_eq!(transport.real_sends(), vec![10, 11, 12, 13]);
    assert_eq!(
        buffer
            .stats()
            .failed_writes
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    // BufferThreaded forwards StreamStop to the DEVICE on the edge
    // (the resume fix: the thread keeps running, but the aid
    // Needs an ACP Stop at pause and a fresh ACP Start on resume —
    // With START_DISPATCH disabled nobody else sends them).
    buffer.stream_stop();
    assert_eq!(
        transport.stops.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    // Edge-triggered: a second stop while already stopped is a no-op.
    buffer.stream_stop();
    assert_eq!(
        transport.stops.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    // Resume: a fresh start (this was the exact bug — the old
    // `!running` guard made every resume a no-op).
    buffer.stream_start();
    assert_eq!(
        transport.starts.load(std::sync::atomic::Ordering::Relaxed),
        2
    );
}

#[test]
fn buffer_threaded_hold_discards_incoming() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    // Get past startup with a failing transport (the flush and the
    // Steady state drain the ring through the failure path).
    transport
        .result
        .store(false, std::sync::atomic::Ordering::Relaxed);
    transport.block(true);
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(10 + i);
        buffer.send_buffer();
    }
    buffer.stream_start();
    assert!(transport.wait_in_send(1, 2000));
    transport.block(false);
    let occ = |b: &BufferThreaded<4>| {
        b.stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(wait_for(|| occ(&buffer) == 0, 2000));
    transport
        .result
        .store(true, std::sync::atomic::Ordering::Relaxed);

    // Park a tick inside a (pre-hold) silence send, then hold.
    transport.block(true);
    assert!(transport.wait_in_send(1, 2000));
    gate.hold();
    let silence_at_hold = buffer
        .stats()
        .silence
        .load(std::sync::atomic::Ordering::Relaxed);
    for _ in 0..10 {
        assert!(buffer.next_buffer().is_none());
    }
    assert_eq!(occ(&buffer), 0);
    let real_at_hold = transport.real_send_count();

    // Release the parked send and await it.
    transport.block(false);
    let sil = |b: &BufferThreaded<4>| b.stats().silence.load(std::sync::atomic::Ordering::Relaxed);
    assert!(wait_for(|| sil(&buffer) == silence_at_hold + 1, 2000));

    // Held window: nothing reaches the transport, no silence.
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(transport.real_send_count(), real_at_hold);
    assert_eq!(sil(&buffer), silence_at_hold + 1);

    // Release: fresh audio is forwarded.
    gate.release();
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(20 + i);
        buffer.send_buffer();
    }
    assert!(wait_for(
        || transport.real_send_count() == real_at_hold + 4,
        2000
    ));
    let sends = transport.real_sends();
    assert_eq!(sends[sends.len() - 4], 20);
    assert_eq!(sends[sends.len() - 1], 23);
}

#[test]
fn buffer_threaded_stale_frames_cannot_leak() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    // Queue 4 frames; freeze delivery inside the first flush send.
    transport.block(true);
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(30 + i);
        buffer.send_buffer();
    }
    buffer.stream_start();
    assert!(transport.wait_in_send(1, 2000));

    // While frame 30 is in flight, hold and release: frames 31..33
    // Were queued before the hold and must never be sent.
    gate.hold();
    gate.release();

    transport.block(false);
    let occ = |b: &BufferThreaded<4>| {
        b.stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(wait_for(|| occ(&buffer) == 0, 2000));

    // Exactly one frame escaped: the one already being sent.
    assert_eq!(transport.real_sends(), vec![30]);
    assert_eq!(
        buffer
            .stats()
            .gate_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );

    // Fresh audio queued after the release is forwarded.
    let p = buffer.next_buffer().unwrap();
    *p = frame(99);
    buffer.send_buffer();
    assert!(wait_for(|| transport.real_send_count() == 2, 2000));
    assert_eq!(transport.real_sends(), vec![30, 99]);
}

#[test]
fn buffer_threaded_hold_blocks_all_sends() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    transport.block(true);
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(40 + i);
        buffer.send_buffer();
    }
    buffer.stream_start();
    assert!(transport.wait_in_send(1, 2000));
    transport.block(false);
    let occ = |b: &BufferThreaded<4>| {
        b.stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(wait_for(|| occ(&buffer) == 0, 2000));
    assert_eq!(transport.real_send_count(), 4);

    // Park a silence tick, hold, and feed frames: discarded at source.
    transport.block(true);
    assert!(transport.wait_in_send(1, 2000));
    gate.hold();
    let silence_at_hold = buffer
        .stats()
        .silence
        .load(std::sync::atomic::Ordering::Relaxed);
    for _ in 0..4 {
        assert!(buffer.next_buffer().is_none());
    }
    transport.block(false);
    let sil = |b: &BufferThreaded<4>| b.stats().silence.load(std::sync::atomic::Ordering::Relaxed);
    assert!(wait_for(|| sil(&buffer) == silence_at_hold + 1, 2000));
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(transport.real_send_count(), 4);
    assert_eq!(sil(&buffer), silence_at_hold + 1);

    // Release: fresh audio flows.
    gate.release();
    let p = buffer.next_buffer().unwrap();
    *p = frame(50);
    buffer.send_buffer();
    assert!(wait_for(|| transport.real_send_count() == 5, 2000));
    assert_eq!(transport.real_sends()[4], 50);
}

#[test]
fn buffer_threaded_rapid_toggle() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    transport.block(true);
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(60 + i);
        buffer.send_buffer();
    }
    buffer.stream_start();
    assert!(transport.wait_in_send(1, 2000));

    for _ in 0..200 {
        gate.hold();
        gate.release();
    }
    assert!(!gate.view().held);

    transport.block(false);
    let occ = |b: &BufferThreaded<4>| {
        b.stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(wait_for(|| occ(&buffer) == 0, 2000));

    // Only the in-flight frame 60 escaped.
    assert_eq!(transport.real_sends(), vec![60]);
    assert_eq!(
        buffer
            .stats()
            .gate_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );

    // Fresh frames after the storm are forwarded.
    for i in 0..2 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(70 + i);
        buffer.send_buffer();
    }
    assert!(wait_for(|| transport.real_send_count() == 3, 2000));
    assert_eq!(transport.real_sends(), vec![60, 70, 71]);
}

#[test]
fn buffer_threaded_ring_boundary() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    // No delivery thread: the ring boundary is a pure producer check.
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(1 + i);
        buffer.send_buffer();
    }
    assert!(buffer.next_buffer().is_none());
    assert_eq!(
        buffer
            .stats()
            .buffer_full
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[test]
fn buffer_threaded_concurrent_shutdown() {
    // A live delivery thread (blocked inside a send) must join cleanly
    // When the buffer drops: unblock, let the tick finish, then drop
    // While the thread is still ticking.
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    transport.block(true);
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(200 + i);
        buffer.send_buffer();
    }
    buffer.stream_start();
    assert!(transport.wait_in_send(1, 2000));
    transport.block(false);
    let occ = |b: &BufferThreaded<4>| {
        b.stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(wait_for(|| occ(&buffer) == 0, 2000));

    // Drop while the thread ticks: join must terminate, and the
    // Device's stream stop fires exactly once (Drop path).
    drop(buffer);
    assert_eq!(
        transport.stops.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

// ---------------------------------------------------------------------
// BufferPoll / BufferTimed
// ---------------------------------------------------------------------

#[test]
fn buffer_poll_gate() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferPoll::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    // Filling the ring triggers the startup silence preload.
    for i in 0..4 {
        let p = buffer.next_buffer().unwrap();
        *p = frame(80 + i);
        buffer.send_buffer();
    }
    assert_eq!(transport.real_send_count(), 0);
    assert_eq!(
        buffer
            .stats()
            .silence
            .load(std::sync::atomic::Ordering::Relaxed),
        6
    );

    // The next next_buffer flushes the queued frames.
    buffer.next_buffer().unwrap();
    assert_eq!(transport.real_sends(), vec![80, 81, 82, 83]);

    // Queue one more, then hold before the next flush.
    let p = buffer.next_buffer().unwrap();
    *p = frame(90);
    buffer.send_buffer();
    gate.hold();
    assert!(buffer.next_buffer().is_none()); // discards + drains
    assert_eq!(
        buffer
            .stats()
            .occupancy
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(transport.real_send_count(), 4);

    // Release: only the fresh frame is flushed, not the stale one.
    gate.release();
    let p = buffer.next_buffer().unwrap();
    *p = frame(95);
    buffer.send_buffer();
    buffer.next_buffer().unwrap(); // triggers flush
    let sends = transport.real_sends();
    assert_eq!(sends.len(), 5);
    assert_eq!(sends[4], 95);
    assert_eq!(
        buffer
            .stats()
            .gate_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[test]
fn buffer_timed_gate() {
    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferTimed::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );

    // First send after a long gap: 6 silence + the frame.
    let p = buffer.next_buffer().unwrap();
    *p = frame(111);
    buffer.send_buffer();
    let sc = |c: i32| {
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed)
            == c
    };
    let _ = sc;
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        7
    );
    assert_eq!(transport.real_send_count(), 1);
    assert_eq!(
        buffer
            .stats()
            .silence
            .load(std::sync::atomic::Ordering::Relaxed),
        6
    );

    // Held: preload and frame are skipped entirely.
    gate.hold();
    assert!(buffer.next_buffer().is_none());
    buffer.send_buffer();
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        7
    );
    assert_eq!(
        buffer
            .stats()
            .gate_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // Released: fresh audio flows (short gap, no preload).
    gate.release();
    let p = buffer.next_buffer().unwrap();
    *p = frame(112);
    buffer.send_buffer();
    assert_eq!(
        transport
            .send_count
            .load(std::sync::atomic::Ordering::Relaxed),
        8
    );
    assert_eq!(transport.real_send_count(), 2);
    assert_eq!(transport.real_sends()[1], 112);
}

// ---------------------------------------------------------------------
// Device-level gate (test_device_sendaudio_gate)
// ---------------------------------------------------------------------

#[test]
fn device_sendaudio_gate() {
    let gate = Arc::new(ForwardingGate::new());
    // render_delay_hold Off: this suite pins the GATE/readiness
    // behavior, not the fresh-stream hold (render_delay_hold.rs).
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let device = Device::with_config("GateDevice", Some(Arc::clone(&gate)), config);
    let left = MockSideHandle::new(true, 1234);
    let right = MockSideHandle::new(false, 1234);

    device.add_side("left", left.clone().boxed());
    device.add_side("right", right.clone().boxed());

    // Drive to STREAMING (single side first, like the C++).
    device.remove_side("right");
    device.stream_start();
    assert_eq!(device.state(), AudioState::StartStreaming);
    device.on_side_start_status("left", true);
    assert_eq!(device.state(), AudioState::Streaming);
    assert_eq!(left.state(), asha_sink::side::SideState::Streaming);

    // Open gate: audio reaches the side.
    assert!(device.send_audio(&frame(1), u64::MAX));
    assert_eq!(left.frames(), 1);

    left.clear_calls();

    // Held: refused before encoding or transport access, no ASHA
    // Protocol commands.
    gate.hold();
    assert!(!device.send_audio(&frame(2), u64::MAX));
    assert_eq!(left.frames(), 1);
    assert_eq!(device.state(), AudioState::Streaming);
    assert_eq!(left.state(), asha_sink::side::SideState::Streaming);
    assert!(!left.called(common::Call::Stop));
    assert!(!left.called(common::Call::Start));

    // Released: forwarding resumes without any restart.
    let pre_hold_generation = gate.generation() - 1;
    gate.release();
    assert!(device.send_audio(&frame(3), u64::MAX));
    assert_eq!(left.frames(), 2);

    // HOLD+RELEASE between the buffer's early check and the final
    // Send: a frame carrying its original generation is still refused.
    let current_generation = gate.generation();
    gate.hold();
    gate.release();
    assert!(gate.generation() > current_generation);
    assert!(!device.send_audio(&frame(4), pre_hold_generation));
    assert_eq!(left.frames(), 2);
    assert!(!left.called(common::Call::Stop));
    assert!(!left.called(common::Call::Start));

    device.remove_side("left");
}

#[test]
fn device_write_readiness_is_a_real_poll() {
    // The poll(POLLOUT) check runs the real syscall on the side socket:
    // A full socket buffer makes the device refuse the frame before
    // Encoding, an empty one lets it through.
    let gate = Arc::new(ForwardingGate::new());

    // Positive control: an empty socket is writable.
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let device = Device::with_config("PollDevice", Some(Arc::clone(&gate)), config);
    let side = SocketSide::new(true, 42);
    let handle = side.handle().clone();
    assert!(side.poll_writable());
    device.add_side("left", Box::new(side));
    device.stream_start();
    device.on_side_start_status("left", true);
    assert_eq!(device.state(), AudioState::Streaming);
    assert!(device.send_audio(&frame(1), u64::MAX));
    assert_eq!(handle.frames(), 1);

    // Negative: fill the real kernel buffer until poll says no.
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let device2 = Device::with_config("PollDeviceFull", Some(Arc::clone(&gate)), config);
    let side2 = SocketSide::new(true, 42);
    let handle2 = side2.handle().clone();
    side2.fill_until_not_writable();
    assert!(!side2.poll_writable());
    let enc_before = device2.encoder_state_left();
    device2.add_side("left", Box::new(side2));
    device2.stream_start();
    device2.on_side_start_status("left", true);
    assert!(!device2.send_audio(&frame(1), u64::MAX));
    assert_eq!(handle2.frames(), 0);
    // Refused before encoding: the encoder did not advance.
    assert_eq!(device2.encoder_state_left(), enc_before);
}

#[test]
fn device_write_readiness_refusal() {
    // Same early-return branch, driven through the writable flag.
    let gate = Arc::new(ForwardingGate::new());
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let device = Device::with_config("PollDevice2", Some(Arc::clone(&gate)), config);
    let left = MockSideHandle::new(true, 42);
    device.add_side("left", left.clone().boxed());
    device.stream_start();
    device.on_side_start_status("left", true);

    assert!(device.send_audio(&frame(1), u64::MAX));
    let enc_baseline = device.encoder_state_left();

    left.set_writable(false);
    assert!(!device.send_audio(&frame(2), u64::MAX));
    // The poll check happens BEFORE encoding: the encoder state did
    // Not advance.
    assert_eq!(device.encoder_state_left(), enc_baseline);

    left.set_writable(true);
    assert!(device.send_audio(&frame(3), u64::MAX));
}

#[test]
fn device_partial_write_failures_do_not_advance_seq_unless_one_succeeds() {
    let gate = Arc::new(ForwardingGate::new());
    let config = Arc::new(std::sync::Mutex::new(asha_sink::config::SinkConfig {
        render_delay_hold: asha_sink::config::RenderDelayHold::Off,
        ..asha_sink::config::SinkConfig::default()
    }));
    let device = Device::with_config("Partial", Some(Arc::clone(&gate)), config);
    let left = MockSideHandle::new(true, 42);
    let right = MockSideHandle::new(false, 42);
    device.add_side("left", left.clone().boxed());
    device.add_side("right", right.clone().boxed());
    device.stream_start();
    device.on_side_start_status("left", true);
    device.on_side_start_status("right", true);
    assert_eq!(device.state(), AudioState::Streaming);

    // One side's write fails, the other succeeds: the frame counts.
    left.set_write_status(WriteStatus::BufferFull);
    assert!(device.send_audio(&frame(1), u64::MAX));
    assert_eq!(device.audio_seq(), 1);
    assert_eq!(right.frames(), 1);

    // All sides fail: the frame does not count.
    right.set_write_status(WriteStatus::Disconnected);
    assert!(!device.send_audio(&frame(2), u64::MAX));
    assert_eq!(device.audio_seq(), 1);

    // Recovery: both OK again.
    left.set_write_status(WriteStatus::WriteOk);
    right.set_write_status(WriteStatus::WriteOk);
    assert!(device.send_audio(&frame(3), u64::MAX));
    assert_eq!(device.audio_seq(), 2);
}

/// The escalation, no-write form, immediate
/// Restart: the pause-hold's silence being refused for the threshold
/// (2 s of consecutive failed packets) means the aid stopped consuming
/// — the delivery thread must re-sync the stream state LOCALLY (no ACP
/// Write on the error path; the completed-stop end state) and then,
/// NEW in, send the fresh ACP Start IMMEDIATELY instead of
/// Waiting for a pause/resume cycle (the 22:39 field log sat 29 s
/// Idle: the only resume trigger was the 30 s hold expiry's pw pause).
/// The started edge is re-armed (a later resume must not double-start)
/// And the flow window re-opened (the silence health decides again).
#[test]
fn buffer_threaded_escalates_when_silence_is_refused() {
    use std::sync::atomic::Ordering::Relaxed;

    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    // The aid refuses everything (no L2CAP credits) while the device
    // Still reports Streaming.
    transport.result.store(false, Relaxed);
    buffer.stream_start();
    assert_eq!(transport.starts.load(Relaxed), 1);

    // No producer: the ring stays empty, the delivery thread's
    // Dry-ring silence is refused, and the escalation fires after the
    // 2 s threshold: ONE local re-sync plus the immediate fresh Start.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline
        && (transport.local_stops.load(Relaxed) < 1 || transport.starts.load(Relaxed) < 2)
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        transport.local_stops.load(Relaxed) >= 1,
        "the escalation re-synced the device state the sink believed was streaming"
    );
    assert_eq!(
        transport.starts.load(Relaxed),
        2,
        "the escalation sends the fresh ACP Start IMMEDIATELY (no wait \
         for a pause/resume cycle)"
    );
    assert!(
        transport.stops.load(Relaxed) == 0,
        "the error path must NEVER write a real ACP Stop — the re-sync is \
         local-only (a stop here would be traffic to a dead aid)"
    );
    assert!(
        buffer.silence_flow_ok(),
        "the burst re-opened the flow window — the freshly started session's \
         silence health decides again"
    );

    // The recovery: the started edge was re-armed by the burst, so a
    // Resume does NOT double-start (the aid already got its Start).
    transport.result.store(true, Relaxed);
    let starts_before = transport.starts.load(Relaxed);
    buffer.stream_start();
    assert_eq!(
        transport.starts.load(Relaxed),
        starts_before,
        "a resume right after the burst must not issue a second ACP Start wave"
    );
    assert!(buffer.silence_flow_ok());
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        buffer.silence_flow_ok(),
        "succeeding silence keeps the flow healthy"
    );
    buffer.stream_stop();
}

/// The restart floor, shape: while the aid keeps
/// Refusing everything, the 2 s silence-refusal detector re-fires
/// Every 2 s but its ACP burst runs at most once per
/// STALL_RESTART_FLOOR (30 s) — and the 5 s no-credit tripwire's
/// Zombie ladder escalates ONCE to the CoC reconnect (this mock
/// Cannot reconnect, so its fallback re-runs the ACP burst) and then
/// Holds at the 60 s CoC floor. Net effect inside this window:
/// Exactly three Start waves — the original, the immediate
/// Restart, the zombie fallback — and never a fourth. The
/// Give-up for a truly dead aid stays the counter (two
/// Rejected Starts per wave); the floors bound the accepted-but-
/// Zombie case.
#[test]
fn buffer_threaded_stall_restart_is_rate_limited() {
    use std::sync::atomic::Ordering::Relaxed;

    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    transport.result.store(false, Relaxed);
    buffer.stream_start();
    assert_eq!(transport.starts.load(Relaxed), 1);

    // The ladder: the 2 s silence-refusal burst, then the 5 s
    // Tripwire's zombie escalation (the mock's reconnect reports
    // False, so the fallback runs the same ACP burst).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline && transport.starts.load(Relaxed) < 3 {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        transport.starts.load(Relaxed),
        3,
        "the ladder: original Start + the immediate restart + the reconnect \
         zombie fallback"
    );

    // The refusal persists: both floors hold — 5 s of sustained
    // Refusal well past further re-detections must not issue another
    // Start, local stop, or reconnect.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        transport.starts.load(Relaxed),
        3,
        "the restart floors: no fourth ACP Start wave (30 s ACP floor, 60 s CoC floor)"
    );
    assert_eq!(
        transport.local_stops.load(Relaxed),
        2,
        "the floor-blocked re-detections leave the state machine alone"
    );
    assert_eq!(
        transport.reconnects.load(Relaxed),
        1,
        "the CoC ladder ran once; the 60 s floor holds it there"
    );
    assert_eq!(transport.stops.load(Relaxed), 0);
    buffer.stream_stop();
}

/// The zombie-session recovery, fallback arm: the aid
/// ACCEPTED the Start (the device reports Streaming, so the dry-ring
/// Silence branch is not the one firing) yet grants no credits —
/// Every real-frame send fails while the ring stays fed. The no-credit
/// Tripwire (5 s of attempted sends where nothing landed) escalates;
/// A transport that CANNOT reconnect mid-session (this mock's default,
/// The non-BlueZ shape) falls back to the ACP burst: local
/// Re-sync + a fresh ACP Start, never a wire Stop.
#[test]
fn buffer_threaded_restarts_a_zombie_session() {
    use std::sync::atomic::Ordering::Relaxed;

    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    transport.result.store(false, Relaxed);
    buffer.stream_start();
    assert_eq!(transport.starts.load(Relaxed), 1);

    // A producer keeps the ring fed (a full ring takes the real-frame
    // Path, not the dry-ring silence path): the aid accepted the Start
    // But every send EAGAINs — the zombie of the 22:39 field log.
    // Pushing at 200/s against the 50/s delivery tick keeps the ring
    // Full, so the silence-refusal detector stays out of the picture
    // And the 5 s no-credit tripwire is what escalates.
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    while std::time::Instant::now() < deadline
        && (transport.starts.load(Relaxed) < 2 || transport.local_stops.load(Relaxed) < 1)
    {
        buffer.send_buffer();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        transport.starts.load(Relaxed),
        2,
        "the zombie session gets a fresh ACP Start from the tripwire"
    );
    assert!(
        transport.local_stops.load(Relaxed) >= 1,
        "the burst re-syncs the still-Streaming device state locally first"
    );
    assert_eq!(
        transport.stops.load(Relaxed),
        0,
        "no wire Stop on any error path"
    );
    buffer.stream_stop();
}

/// The zombie escalation: a transport that CAN reconnect
/// Mid-session (the real BluezSide) must get the CoC ladder, not
/// Another ACP Start. The 00:53 field log: the immediate
/// Restart's Start was ACCEPTED (AudioStatus OK) and the aid still
/// Granted zero credits — an ACP-level retry is provably useless
/// There, so the zombie path reconnects the L2CAP CoC socket (a
/// Fresh LE Credit Connection Response grants a fresh initial-credit
/// Pool), then lands the local re-sync and a fresh ACP Start on the
/// New socket. Still never a wire Stop on the error path.
#[test]
fn buffer_threaded_zombie_escalates_to_coc_reconnect() {
    use std::sync::atomic::Ordering::Relaxed;

    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    // The aid refuses every frame (no credits) while its ACP answers
    // Keep the device Streaming — the zombie — and this double models
    // A transport that CAN re-establish the CoC.
    transport.result.store(false, Relaxed);
    transport.reconnect_ok.store(true, Relaxed);
    buffer.stream_start();
    assert_eq!(transport.starts.load(Relaxed), 1);

    // Ring fed (real-frame path): the 5 s no-credit tripwire is the
    // Detector that fires; the ladder must reconnect the CoC AND send
    // The fresh ACP Start wave.
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    while std::time::Instant::now() < deadline
        && (transport.reconnects.load(Relaxed) < 1 || transport.starts.load(Relaxed) < 2)
    {
        buffer.send_buffer();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        transport.reconnects.load(Relaxed) >= 1,
        "the zombie escalation reconnects the L2CAP CoC socket (fresh initial \
         credits) — an ACP retry alone cannot revive a dead credit engine"
    );
    assert_eq!(
        transport.starts.load(Relaxed),
        2,
        "the escalation ends with a fresh ACP Start wave on the new socket"
    );
    assert!(
        transport.local_stops.load(Relaxed) >= 1,
        "the ladder lands the completed-stop state before the fresh Start (a \
         Start issued while the device still says Streaming would only defer)"
    );
    assert_eq!(
        transport.stops.load(Relaxed),
        0,
        "no wire Stop on any error path"
    );
    buffer.stream_stop();
}

/// The CoC-reconnect floor: while the aid stays dead, the
/// No-credit tripwire re-warns every 30 s but the CoC ladder runs at
/// Most once per COC_RECONNECT_FLOOR (60 s) — no reconnect hammering
/// Against a wedged aid. (The full three-strikes give-up lives in the
/// Coc_decision unit tests: driving three 60 s floors here would make
/// The suite minutes long.)
#[test]
fn buffer_threaded_coc_reconnect_is_rate_limited() {
    use std::sync::atomic::Ordering::Relaxed;

    let transport = Arc::new(MockTransport::new());
    let gate = Arc::new(ForwardingGate::new());
    let mut buffer = BufferThreaded::<4>::new(
        Arc::clone(&transport) as Arc<dyn DeviceAudio>,
        Arc::clone(&gate),
    );
    transport.result.store(false, Relaxed);
    transport.reconnect_ok.store(true, Relaxed);
    buffer.stream_start();
    assert_eq!(transport.starts.load(Relaxed), 1);

    // The first reconnect fires with the first tripwire warning.
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    while std::time::Instant::now() < deadline && transport.reconnects.load(Relaxed) < 1 {
        buffer.send_buffer();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        transport.reconnects.load(Relaxed),
        1,
        "the first zombie detection reconnects immediately"
    );

    // The zombie persists: keep the ring fed well past the burst and
    // Past the second silence-refusal re-detections — the floor must
    // Hold the ladder at one reconnect (the next attempt waits out
    // The 60 s floor, far beyond this window).
    let settle = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < settle {
        buffer.send_buffer();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        transport.reconnects.load(Relaxed),
        1,
        "the CoC-reconnect floor: no second reconnect inside 60 s"
    );
    buffer.stream_stop();
}
