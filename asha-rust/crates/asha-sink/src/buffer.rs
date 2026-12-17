// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The buffering algorithms (`Buffer.hh` + `BufferNone` /
//! `BufferPoll<N>` / `BufferThreaded<N>` / `BufferTimed`), ports of the
//! C++ statement for statement, including the generation-stamped
//! Stale-frame protection and the statistics counters.
//!
//! The audio frontend (PipeWire data callback) uses
//! `next_buffer` → fill → `send_buffer`, exactly like
//! `pw::Stream::Process` did.

use asha_core::poison::PoisonPolicy;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::audio::RawS16;

/// The upstream README's fix for the connection interval (also the
/// Connect_test guidance), printed by the no-credit tripwire.
const MAIN_CONF: &str = "/etc/bluetooth/main.conf [LE]: \
 MinConnectionInterval=16, MaxConnectionInterval=16, ConnectionLatency=10, \
 ConnectionSupervisionTimeout=100 — then 'sudo systemctl restart bluetooth'";
use crate::device::{AudioState, Device};
use crate::gate::ForwardingGate;
use crate::{now_ns, ASHA_STREAM_DEPTH_NS};

mod mock;
pub use mock::MockTransport;

mod threaded;
pub use threaded::BufferThreaded;

/// What the buffers need from the device (`DeviceInterface`).
pub trait DeviceAudio: Send + Sync {
    fn send_audio(&self, samples: &RawS16, expected_generation: u64) -> bool;
    fn stream_start(&self);
    fn stream_stop(&self);
    /// The error-path re-sync: the completed-stop end state
    /// With NO ACP write on the wire (see `Device::stream_stop_local`).
    /// The no-op default covers the test doubles — their escalations
    /// Are asserted through the flow/started flags, not the wire.
    fn stream_stop_local(&self) {}
    /// Whether the device is in STREAMING (accepting audio). Gates the
    /// Dry-ring silence synthesis: a stopped aid must not be hammered
    /// With refused silence writes. Test doubles default to `true`
    /// (the C++ MockTransport had no state query either).
    fn is_streaming(&self) -> bool {
        true
    }
    /// A human label for the diagnostics this module emits (the
    /// Device's name); the default covers test doubles.
    fn label(&self) -> String {
        "device".to_string()
    }
    /// Why sends are being refused right now (device/side state and
    /// Socket readiness) for the no-credit warnings; test doubles have
    /// Nothing to report.
    fn send_refusal_diagnosis(&self) -> String {
        "no diagnosis available".to_string()
    }
    /// The CoC reconnect (see `Device::stream_reconnect_coc`):
    /// True when a side's L2CAP socket was re-established — a fresh
    /// LE Credit Connection Response grants a fresh initial-credit
    /// Pool. The `false` default covers the test doubles and non-BlueZ
    /// Backends: their zombie escalations fall back to the
    /// ACP-level restart.
    fn stream_reconnect_coc(&self) -> bool {
        false
    }
}

impl DeviceAudio for Device {
    fn send_audio(&self, samples: &RawS16, expected_generation: u64) -> bool {
        Device::send_audio(self, samples, expected_generation)
    }
    fn label(&self) -> String {
        self.name.clone()
    }
    fn send_refusal_diagnosis(&self) -> String {
        Device::send_refusal_diagnosis(self)
    }
    fn stream_start(&self) {
        // The buffer holds the Arc; the device re-acquires it through
        // Its own weak self-reference (the C++ equivalent is the
        // Weak_ptr the buffered lambdas capture).
        self.stream_start_from_buffer();
    }
    fn stream_stop(&self) {
        self.stream_stop_from_buffer();
    }
    fn stream_stop_local(&self) {
        self.stream_stop_local_from_buffer();
    }
    fn is_streaming(&self) -> bool {
        self.state() == AudioState::Streaming
    }
    fn stream_reconnect_coc(&self) -> bool {
        Device::stream_reconnect_coc(self)
    }
}

/// Advisory statistics (`Buffer`'s relaxed atomics — exact cross-counter
/// Consistency is not meaningful, value tearing is avoided).
#[derive(Debug, Default)]
pub struct BufferStats {
    pub failed_writes: AtomicUsize,
    pub occupancy: AtomicUsize,
    pub high_occupancy: AtomicUsize,
    pub silence: AtomicUsize,
    pub buffer_full: AtomicUsize,
    pub gate_dropped: AtomicUsize,
}

impl BufferStats {
    fn add(&self, f: &AtomicUsize) {
        f.fetch_add(1, Ordering::Relaxed);
    }
}

/// The buffering interface (`Buffer`).
pub trait Buffer: Send {
    /// Hand the producer a slot to fill. `None` = drop the frame.
    fn next_buffer(&mut self) -> Option<&mut RawS16>;
    /// Queue the slot obtained from `next_buffer`.
    fn send_buffer(&mut self);
    /// One pause-hold tick : a zero packet keeps the ISO
    /// Stream alive on the air while PipeWire is PAUSED — the same
    /// Guards as a real send (the forwarding gate, the device's own
    /// Streaming-state refusal), counted as synthesized silence. The
    /// Pause-hold ticker in `pw.rs` drives this at the packet cadence;
    /// It adds no latency (a resumed stream's real frames simply
    /// Continue in the same ring).
    ///
    /// Returns whether the silence flow is healthy : `true`
    /// When the packet was sent OR no send was needed (the gate is
    /// Held — nothing wrong with the flow), `false` when the device
    /// Refused the send — sustained refusal means the aid stopped
    /// Consuming (an out-of-band stop), and the caller escalates.
    fn send_silence(&mut self) -> bool;
    fn stream_start(&mut self);
    fn stream_stop(&mut self);
    /// The error-path re-sync: the completed-stop end state
    /// With NO ACP write (the hold-ticker's starvation escalation
    /// Calls this instead of `stream_stop`). The no-op default
    /// Covers the test doubles; the real variants forward to the
    /// Device's local-only stop.
    fn stream_stop_local(&mut self) {}
    /// The shared statistics.
    fn stats(&self) -> &BufferStats;
    /// True while forwarding is held (wait-free).
    fn forwarding_held(&self) -> bool;
    /// The device's Streaming state (the pause-hold resume
    /// Check): true while the sides are up — a hold keeps it true
    /// Across a PipeWire pause.
    fn is_device_streaming(&self) -> bool;
    /// Whether the pause-hold's silence was actually landing on the
    /// Air : the threaded variants' delivery thread tracks
    /// Its recent send outcomes; the ticker-driven variants report
    /// Through `pw.rs`'s hold-health flag instead (the default here
    /// Covers them and the test doubles).
    fn silence_flow_ok(&self) -> bool {
        true
    }
}

/// Create the configured algorithm (`Buffer::Create`).
pub fn create_buffer(
    algorithm: crate::config::BufferAlgorithm,
    device: Arc<Device>,
    gate: Arc<ForwardingGate>,
) -> Box<dyn Buffer> {
    let device = device as Arc<dyn DeviceAudio>;
    match algorithm {
        crate::config::BufferAlgorithm::None => Box::new(BufferNone::new(device, gate)),
        crate::config::BufferAlgorithm::Threaded => {
            Box::new(BufferThreaded::<4>::new(device, gate))
        }
        crate::config::BufferAlgorithm::Threaded8 => {
            Box::new(BufferThreaded::<8>::new(device, gate))
        }
        crate::config::BufferAlgorithm::Poll4 => Box::new(BufferPoll::<4>::new(device, gate)),
        crate::config::BufferAlgorithm::Poll8 => Box::new(BufferPoll::<8>::new(device, gate)),
        crate::config::BufferAlgorithm::Timed => Box::new(BufferTimed::new(device, gate)),
    }
}

// ---------------------------------------------------------------------
// BufferNone
// ---------------------------------------------------------------------

/// No buffering: forward immediately, with the gate re-checked at both
/// `next_buffer` and `send_buffer` (the device is the final choke
/// Point).
pub struct BufferNone {
    device: Arc<dyn DeviceAudio>,
    gate: Arc<ForwardingGate>,
    stats: BufferStats,
    buffer: RawS16,
    buffer_generation: u64,
}

impl BufferNone {
    pub fn new(device: Arc<dyn DeviceAudio>, gate: Arc<ForwardingGate>) -> Self {
        Self {
            device,
            gate,
            stats: BufferStats::default(),
            buffer: RawS16::default(),
            buffer_generation: 0,
        }
    }
}

impl Buffer for BufferNone {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        let view = self.gate.view();
        if view.held {
            return None;
        }
        self.buffer_generation = view.generation;
        Some(&mut self.buffer)
    }

    fn send_buffer(&mut self) {
        let view = self.gate.view();
        if view.held || view.generation != self.buffer_generation {
            self.stats.add(&self.stats.gate_dropped);
            return;
        }
        if !self.device.send_audio(&self.buffer, self.buffer_generation) {
            self.stats.add(&self.stats.failed_writes);
        }
    }

    fn send_silence(&mut self) -> bool {
        let view = self.gate.view();
        if view.held {
            self.stats.add(&self.stats.gate_dropped);
            return true; // no send needed: the flow is not failing
        }
        if self.device.send_audio(&RawS16::default(), view.generation) {
            self.stats.add(&self.stats.silence);
            true
        } else {
            self.stats.add(&self.stats.failed_writes);
            false
        }
    }

    fn stream_start(&mut self) {
        self.device.stream_start();
    }

    fn stream_stop(&mut self) {
        self.device.stream_stop();
    }

    fn stream_stop_local(&mut self) {
        //: the error-path re-sync — no wire write.
        self.device.stream_stop_local();
    }

    fn stats(&self) -> &BufferStats {
        &self.stats
    }

    fn forwarding_held(&self) -> bool {
        self.gate.held()
    }

    fn is_device_streaming(&self) -> bool {
        self.device.is_streaming()
    }
}

// ---------------------------------------------------------------------
// BufferTimed
// ---------------------------------------------------------------------

/// Single send buffer with a 160 ms gap detector: after a long gap,
/// Preload six silence packets before the real frame
/// (`BufferTimed.cxx`).
pub struct BufferTimed {
    device: Arc<dyn DeviceAudio>,
    gate: Arc<ForwardingGate>,
    stats: BufferStats,
    buffer: RawS16,
    stamp: u64,
    buffer_generation: u64,
}

impl BufferTimed {
    pub fn new(device: Arc<dyn DeviceAudio>, gate: Arc<ForwardingGate>) -> Self {
        Self {
            device,
            gate,
            stats: BufferStats::default(),
            buffer: RawS16::default(),
            stamp: 0,
            buffer_generation: 0,
        }
    }
}

impl Buffer for BufferTimed {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        let view = self.gate.view();
        if view.held {
            return None;
        }
        self.buffer_generation = view.generation;
        Some(&mut self.buffer)
    }

    fn send_buffer(&mut self) {
        // Held: discard without synthesizing the silence preload.
        if self.gate.held() {
            self.stats.add(&self.stats.gate_dropped);
            return;
        }

        let t = now_ns();
        if t - self.stamp > ASHA_STREAM_DEPTH_NS {
            // We missed 8 packets: preload six packets of silence, then
            // Send the available audio as the sixth. A failed send
            // Stops the preload (the C++ breaks out of the loop).
            for _ in 0..6 {
                if !self
                    .device
                    .send_audio(&RawS16::default(), self.buffer_generation)
                {
                    break;
                }
                self.stats.add(&self.stats.silence);
            }
        }
        self.stamp = t;

        if !self.device.send_audio(&self.buffer, self.buffer_generation) {
            self.stats.add(&self.stats.failed_writes);
        }
    }

    fn send_silence(&mut self) -> bool {
        let view = self.gate.view();
        if view.held {
            self.stats.add(&self.stats.gate_dropped);
            return true; // no send needed: the flow is not failing
        }
        if self.device.send_audio(&RawS16::default(), view.generation) {
            self.stats.add(&self.stats.silence);
            true
        } else {
            self.stats.add(&self.stats.failed_writes);
            false
        }
    }

    fn stream_start(&mut self) {
        self.device.stream_start();
    }

    fn stream_stop(&mut self) {
        self.device.stream_stop();
    }

    fn stream_stop_local(&mut self) {
        //: the error-path re-sync — no wire write.
        self.device.stream_stop_local();
    }

    fn stats(&self) -> &BufferStats {
        &self.stats
    }

    fn forwarding_held(&self) -> bool {
        self.gate.held()
    }

    fn is_device_streaming(&self) -> bool {
        self.device.is_streaming()
    }
}

// ---------------------------------------------------------------------
// BufferPoll<N>
// ---------------------------------------------------------------------

#[derive(Clone, Default)]
struct Slot {
    samples: RawS16,
    generation: u64,
}

/// Producer-side ring flushed on the next `next_buffer` call, with a
/// Six-silence startup preload when the ring fills
/// (`BufferPoll.hh`). Single-threaded by construction (the producer
/// Thread drives everything); only the gate snapshot is atomic.
pub struct BufferPoll<const N: usize> {
    device: Arc<dyn DeviceAudio>,
    gate: Arc<ForwardingGate>,
    stats: BufferStats,
    startup: bool,
    started: bool,
    stamp: u64,
    read: usize,
    write: usize,
    buffer: Box<[Slot]>,
}

impl<const N: usize> BufferPoll<N> {
    pub fn new(device: Arc<dyn DeviceAudio>, gate: Arc<ForwardingGate>) -> Self {
        assert!(
            N > 1 && N & (N - 1) == 0,
            "RING_SIZE must be a power of two"
        );
        Self {
            device,
            gate,
            stats: BufferStats::default(),
            startup: true,
            started: true,
            stamp: 0,
            read: 0,
            write: 0,
            buffer: vec![Slot::default(); N].into_boxed_slice(),
        }
    }

    fn flush(&mut self) {
        self.stats
            .occupancy
            .store(self.write - self.read, Ordering::Relaxed);
        let occ = self.stats.occupancy.load(Ordering::Relaxed);
        if occ > self.stats.high_occupancy.load(Ordering::Relaxed) {
            self.stats.high_occupancy.store(occ, Ordering::Relaxed);
        }

        while self.write > self.read {
            let slot = &self.buffer[self.read & (N - 1)];
            let view = self.gate.view();
            if view.held || slot.generation != view.generation {
                // Stale or held: discard instead of send.
                self.read += 1;
                self.stats.add(&self.stats.gate_dropped);
                continue;
            }
            if !self.device.send_audio(&slot.samples, slot.generation) {
                break;
            }
            self.read += 1;
        }
    }

    /// Drain the ring while held, discarding everything.
    fn flush_held(&mut self) {
        self.stats
            .occupancy
            .store(self.write - self.read, Ordering::Relaxed);
        let occ = self.stats.occupancy.load(Ordering::Relaxed);
        if occ > self.stats.high_occupancy.load(Ordering::Relaxed) {
            self.stats.high_occupancy.store(occ, Ordering::Relaxed);
        }
        while self.write > self.read {
            self.read += 1;
            self.stats.add(&self.stats.gate_dropped);
        }
        self.stats
            .occupancy
            .store(self.write - self.read, Ordering::Relaxed);
    }
}

impl<const N: usize> Buffer for BufferPoll<N> {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        if self.gate.held() {
            self.flush_held();
            return None;
        }
        if !self.startup {
            self.flush();
        }
        if self.write - self.read >= N {
            self.stats.add(&self.stats.buffer_full);
            return None;
        }
        Some(&mut self.buffer[self.write & (N - 1)].samples)
    }

    fn send_buffer(&mut self) {
        debug_assert!(self.write >= self.read);
        debug_assert!(self.write < self.read + N);
        self.write += 1;
        self.buffer[(self.write - 1) & (N - 1)].generation = self.gate.generation();

        // If we didn't deliver traffic for a while, kick back into
        // Startup mode.
        let t = now_ns();
        if t - self.stamp > ASHA_STREAM_DEPTH_NS {
            self.startup = true;
        }
        self.stamp = t;

        if self.startup {
            // Wait until the ring is full.
            if self.write - self.read < N {
                return;
            }
            self.startup = false;
            // Flush six packets of silence first.
            for _ in 0..6 {
                // Never synthesize silence while held.
                if self.gate.held() {
                    return;
                }
                if !self
                    .device
                    .send_audio(&RawS16::default(), self.gate.generation())
                {
                    return; // We know we can't send any real data.
                }
                self.stats.add(&self.stats.silence);
            }
        }
    }

    fn send_silence(&mut self) -> bool {
        // The ring's consumer owns delivery; the pause hold keeps the
        // Stream alive with direct zero packets at the same guards
        // (held gate, current generation, the device's Streaming
        // State).
        if self.gate.held() {
            self.stats.add(&self.stats.gate_dropped);
            return true; // no send needed: the flow is not failing
        }
        if self
            .device
            .send_audio(&RawS16::default(), self.gate.generation())
        {
            self.stats.add(&self.stats.silence);
            true
        } else {
            self.stats.add(&self.stats.failed_writes);
            false
        }
    }

    fn stream_start(&mut self) {
        if !self.started {
            self.started = true;
            self.device.stream_start();
        }
    }

    fn stream_stop(&mut self) {
        if self.started {
            self.started = false;
            self.device.stream_stop();
        }
    }

    fn stream_stop_local(&mut self) {
        //: the error-path re-sync — the same started-guard
        // Shape as stream_stop, but the device-side transition is
        // Local-only (no ACP write on the wire).
        if self.started {
            self.started = false;
            self.device.stream_stop_local();
        }
    }

    fn stats(&self) -> &BufferStats {
        &self.stats
    }

    fn forwarding_held(&self) -> bool {
        self.gate.held()
    }

    fn is_device_streaming(&self) -> bool {
        self.device.is_streaming()
    }
}

// ---------------------------------------------------------------------
// BufferThreaded<N>
// ---------------------------------------------------------------------

#[cfg(test)]
mod coc_decision_tests;
