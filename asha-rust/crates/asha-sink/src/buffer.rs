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

/// The single-producer/single-consumer ring the delivery thread reads.
/// This is the one place the port needs `unsafe`: the C++ ring is a
/// Plain array synchronized by the read/write index protocol with no
/// Locks (real-time producer). The protocol here is the same, with the
/// Slot publication made explicit: the producer writes the slot and
/// Then publishes the index with `Release`; the consumer loads the
/// Index with `Acquire` and then reads the slot. One slot is owned by
/// Exactly one side at a time (indices only ever advance), so no two
/// Threads touch the same slot concurrently.
struct SpscRing<const N: usize> {
    slots: UnsafeCell<Box<[Slot]>>,
    read: AtomicUsize,
    write: AtomicUsize,
}

// SAFETY: access is mediated by the read/write index protocol described
// Above; the producer and consumer never touch the same slot.
unsafe impl<const N: usize> Send for SpscRing<N> {}
unsafe impl<const N: usize> Sync for SpscRing<N> {}

impl<const N: usize> SpscRing<N> {
    fn new() -> Self {
        assert!(
            N > 1 && N & (N - 1) == 0,
            "RING_SIZE must be a power of two"
        );
        Self {
            slots: UnsafeCell::new(vec![Slot::default(); N].into_boxed_slice()),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
        }
    }

    /// Producer side: the slot at `write` for filling.
    #[allow(clippy::mut_from_ref)]
    fn push_slot(&self, idx: usize) -> &mut Slot {
        // SAFETY: only the producer calls this, for the slot at
        // `write`, which the consumer cannot reach (it only reads
        // Slots below `write`).
        unsafe { &mut (*self.slots.get())[idx & (N - 1)] }
    }

    /// Consumer side: the slot at `read` (below the published `write`).
    fn pop_slot(&self, idx: usize) -> &Slot {
        // SAFETY: only the delivery thread calls this, for a slot whose
        // Index was published with `Release` before the `Acquire` load.
        unsafe { &(*self.slots.get())[idx & (N - 1)] }
    }
}

/// A ring with its own 20 ms delivery thread, spacing frames regularly
/// And synthesizing silence when the ring runs dry
/// (`BufferThreaded.hh`). Slots are stamped with the gate generation at
/// Queue time; the delivery thread re-checks the gate before every
/// Send, so pre-hold frames can never leak after a release.
pub struct BufferThreaded<const N: usize> {
    device: Arc<dyn DeviceAudio>,
    gate: Arc<ForwardingGate>,
    stats: Arc<BufferStats>,
    ring: Arc<SpscRing<N>>,
    startup: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    /// The device start/stop edge (false while paused). The delivery
    /// Thread outlives pauses by design; the DEVICE must not — the
    /// Aid needs an ACP Stop at pause and a fresh ACP Start on
    /// Resume (the resume fix; `BufferPoll` has the same
    /// Flag). Shared : the delivery thread's silence
    /// Starvation escalation clears it so the next resume re-arms
    /// The device.
    started: Arc<AtomicBool>,
    /// The pause-hold silence was landing recently : set
    /// True by the delivery thread on every successful send and by
    /// `stream_start` (a fresh session); set false by the starvation
    /// Escalation. The pw resume edge reads it through
    /// `silence_flow_ok` to decide whether the hold survived.
    flow_ok: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl<const N: usize> BufferThreaded<N> {
    pub fn new(device: Arc<dyn DeviceAudio>, gate: Arc<ForwardingGate>) -> Self {
        Self {
            device,
            gate,
            stats: Arc::new(BufferStats::default()),
            ring: Arc::new(SpscRing::new()),
            startup: Arc::new(AtomicBool::new(true)),
            running: Arc::new(AtomicBool::new(false)),
            started: Arc::new(AtomicBool::new(false)),
            flow_ok: Arc::new(AtomicBool::new(true)),
            thread: None,
        }
    }

    fn start_thread(&mut self) {
        if self.thread.is_none() {
            tracing::info!("Starting asynchronous buffer thread");
            self.startup.store(true, Ordering::Relaxed);
            self.running.store(true, Ordering::Relaxed);
            let thread = std::thread::Builder::new()
                .name("buffer_encode".into())
                .spawn({
                    let device = Arc::clone(&self.device);
                    let gate = Arc::clone(&self.gate);
                    let stats = Arc::clone(&self.stats);
                    let ring = Arc::clone(&self.ring);
                    let startup = Arc::clone(&self.startup);
                    let running = Arc::clone(&self.running);
                    let started = Arc::clone(&self.started);
                    let flow_ok = Arc::clone(&self.flow_ok);
                    move || {
                        delivery_thread::<N>(
                            device, gate, ring, startup, running, started, flow_ok, stats,
                        )
                    }
                })
                .expect("spawn delivery thread");
            self.thread = Some(thread);
        }
    }

    fn stop_thread(&mut self) {
        if let Some(t) = self.thread.take() {
            tracing::info!("Stopping asynchronous buffer thread");
            self.running.store(false, Ordering::Relaxed);
            let _ = t.join();
        }
    }

    /// Test hook: wait until the ring is empty (bounded).
    pub fn wait_drained(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let w = self.ring.write.load(Ordering::Acquire);
            let r = self.ring.read.load(Ordering::Relaxed);
            if w == r {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        false
    }
}

// Eight plain Arcs is clearer here than a context struct the C++
// Original never had (the two additions are the shared started
// Edge and the flow-health flag).
#[allow(clippy::too_many_arguments)]
fn delivery_thread<const N: usize>(
    device: Arc<dyn DeviceAudio>,
    gate: Arc<ForwardingGate>,
    ring: Arc<SpscRing<N>>,
    startup: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
    flow_ok: Arc<AtomicBool>,
    stats: Arc<BufferStats>,
) {
    let stats = &*stats;
    // The silence-starvation escalation: the pause-hold's
    // Silence being REFUSED for this long (100 consecutive packets at
    // The 20 ms cadence) means the aid stopped consuming — an
    // Out-of-band stop (the manager's ASHA_CONTROL write) or an
    // Aid-side teardown. The sink's state machine still believes it
    // Is Streaming, so a later resume would skip the ACP Start and
    // The stream would never come back (the field report).
    // Escalate: mark the flow unhealthy, clear the started edge (so
    // The next stream_start re-arms the device) and stop the device
    // From a spawned thread (the writes are blocking GATT calls; off
    // The pacing thread, and no join ever targets it).
    const SILENCE_STARVE_ESCALATE: std::time::Duration = std::time::Duration::from_secs(2);
    let mut silence_starved: Option<std::time::Instant> = None;
    // The restart floor: at most ONE recovery burst (the
    // Local re-sync + fresh ACP Start below) per 30 s of sustained
    // Stall. The FIRST detection restarts immediately — the 22:39
    // Field log sat 29 s idle waiting for an external pause/resume
    // Cycle that only the 30 s hold expiry happened to produce — and
    // A stall that persists (the aid accepted the Start yet grants
    // No credits: the zombie session) retries at this cadence until
    // The aid consumes again or rejects twice (the give-up).
    const STALL_RESTART_FLOOR: std::time::Duration = std::time::Duration::from_secs(30);
    let mut last_restart: Option<std::time::Instant> = None;
    // The CoC escalation ladder: a zombie session (the aid
    // ACCEPTED a Start yet grants no credits) is beyond any ACP write
    // — the aid's credit re-grant engine is dead, and the only fresh
    // Credits a host can obtain are a new CoC's initial grant in the
    // LE Credit Connection Response. The zombie path escalates from
    // The ACP restart to a full L2CAP CoC reconnect, at most
    // Once per floor and at most COC_RECONNECT_MAX times before
    // Giving the session up (the give-up philosophy: bounded
    // Retries, then a clear manual-recovery message; a pause/resume
    // Cycle or a device reconnect retries from scratch either way).
    const COC_RECONNECT_FLOOR: std::time::Duration = std::time::Duration::from_secs(60);
    const COC_RECONNECT_MAX: u32 = 3;
    let mut last_coc: Option<std::time::Instant> = None;
    let mut coc_attempts: u32 = 0;
    let mut coc_gave_up = false;
    // Set by the spawned reconnect thread when a transport actually
    // Reconnected: once the ladder exhausts WITH real reconnects
    // Behind it, the 2 s silence-refusal path's ACP bursts stop too
    // (Start-hammering a socket the aid demonstrably cannot consume
    // From is noise); a transport that never could reconnect (mocks,
    // Non-BlueZ backends) keeps the ACP restarts as its only
    // Recovery.
    let coc_worked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    const INTERVAL_NS: u64 = 20_000_000;
    // The C++ computes a sleep interval but sleeps the fixed 5 ms poll
    // Interval (its own quirk); preserved.
    const SLEEP_MS: u64 = 5;
    // The no-credit tripwire: (starve start, next warn). A stream
    // Where every send is refused is otherwise silent — each frame
    // Just EAGAINs — while the aid renders nothing.
    let mut starved: Option<(std::time::Instant, std::time::Instant)> = None;

    let mut next = now_ns() + INTERVAL_NS;
    while running.load(Ordering::Relaxed) {
        let now = now_ns();
        if now > next {
            let idx = ring.read.load(Ordering::Relaxed);
            let w = ring.write.load(Ordering::Acquire);
            stats.occupancy.store(w - idx, Ordering::Relaxed);
            let occ = stats.occupancy.load(Ordering::Relaxed);
            if occ > stats.high_occupancy.load(Ordering::Relaxed) {
                stats.high_occupancy.store(occ, Ordering::Relaxed);
            }
            // Per-tick send outcome for the no-credit tripwire:
            // Attempted = a send was tried; ok = at least one landed.
            let mut attempted = false;
            let mut ok = false;
            if w > idx {
                // Fill the ring completely before starting, so the
                // Hearing-aid buffers are primed. (Like the C++, the
                // Loop keeps ticking — without sleeping — until the
                // Producer fills the ring.)
                if startup.load(Ordering::Relaxed) {
                    if occ < N {
                        continue;
                    }
                    startup.store(false, Ordering::Relaxed);
                    // Flush all available packets; each frame re-checks
                    // The gate; a failed send counts, drops one extra
                    // Frame so the ring drains, and stops the flush.
                    let mut idx = idx;
                    while idx < w {
                        let slot = ring.pop_slot(idx);
                        let view = gate.view();
                        if view.held || slot.generation != view.generation {
                            // Stale or held: discard instead of flushing.
                            stats.add(&stats.gate_dropped);
                            idx += 1;
                            continue;
                        }
                        attempted = true;
                        if device.send_audio(&slot.samples, slot.generation) {
                            ok = true;
                        } else {
                            stats.add(&stats.failed_writes);
                            if w > idx + 1 {
                                // Drop an extra so the ring drains.
                                idx += 1;
                                stats.add(&stats.buffer_full);
                            }
                            idx += 1; // consume the failed slot
                            break;
                        }
                        idx += 1;
                    }
                    ring.read.store(idx, Ordering::Relaxed);
                } else if let Some(sent) = process_slot(&device, &gate, &ring, w, idx, stats) {
                    attempted = true;
                    ok = sent;
                }
            } else if !gate.held() && device.is_streaming() {
                // Ring empty — the C++ sends one silence frame per
                // Tick (pipewire stops delivering when nothing
                // Produces audio; the aid's decoder keeps its clock).
                // While the forwarding gate is held, no silence either
                // (the variant's rule), and none while the device is
                // Stopped (a pause): the aid was told to stop, so
                // Sending it silence would just be 50 refused writes
                // Per second.
                attempted = true;
                if device.send_audio(&RawS16::default(), gate.generation()) {
                    ok = true;
                    flow_ok.store(true, Ordering::Relaxed);
                    silence_starved = None;
                } else {
                    stats.add(&stats.failed_writes);
                    // The escalation, no-write form:
                    // Sustained refusal while the sink believes it is
                    // Streaming = the stream is down at the aid.
                    // Re-sync ONCE — LOCALLY. No ACP Stop is written
                    // On an error path: the aid already tore the
                    // Stream down, so a Stop is traffic to a dead
                    // Link (the 02:29 field report: the aid ACKed the
                    // Stop and still granted no credits). The local
                    // Stop lands the completed-stop end state without
                    // A single wire write; the next resume then sends
                    // A fresh ACP Start (resume_needs_start sees
                    // Flow_ok=false).
                    let since = silence_starved.get_or_insert_with(std::time::Instant::now);
                    if since.elapsed() >= SILENCE_STARVE_ESCALATE {
                        silence_starved = None;
                        let floor_free = last_restart
                            .is_none_or(|t| t.elapsed() >= STALL_RESTART_FLOOR)
                            // Once the CoC ladder gave up WITH
                            // Real reconnects behind it, more ACP
                            // Starts are noise on a link the aid
                            // Cannot consume from — the bursts stop
                            // Until flow returns or the session ends.
                            && !(coc_gave_up && coc_worked.load(Ordering::Relaxed));
                        if floor_free {
                            last_restart = Some(std::time::Instant::now());
                            tracing::warn!(
                                "[NO-CREDIT] {} refused the pause-hold silence for {:.0}s \
                                 — the aid stopped consuming (an out-of-band stop, or the \
                                 aid tore the stream down). Re-syncing the stream state \
                                 LOCALLY (no ACP Stop is written on an error path) and \
                                 sending the fresh ACP Start IMMEDIATELY (the fresh-start fix: \
                                 the restart no longer waits for a pause/resume cycle). \
                                 Refusal cause: {}",
                                device.label(),
                                SILENCE_STARVE_ESCALATE.as_secs_f64(),
                                device.send_refusal_diagnosis()
                            );
                            // Inline and write-free: no spawned thread
                            // (there is no blocking GATT write to keep
                            // Off this thread anymore).
                            device.stream_stop_local();
                            // The immediate restart : re-arm
                            // Exactly like a resume's stream_start —
                            // The started edge keeps a later resume
                            // From double-starting, and the reopened
                            // Flow window lets the silence health
                            // Decide again. A rejected fresh Start runs
                            // The clearing-Stop recovery; a
                            // Second reject gives the side up.
                            started.store(true, Ordering::Relaxed);
                            flow_ok.store(true, Ordering::Relaxed);
                            device.stream_start();
                        } else {
                            // Inside the floor of a recent burst: the
                            // Session was just re-established; leave
                            // The state machine alone. The refusals
                            // Keep both detectors' clocks running and
                            // The next burst waits out the floor (the
                            // 22:39 zombie: the aid ACCEPTED the Start
                            // And still granted no credits).
                            tracing::debug!(
                                "[NO-CREDIT] {} still refuses the silence inside the \
                                 {:.0}s restart floor — the freshly started session \
                                 stands; the next restart attempt waits out the floor",
                                device.label(),
                                STALL_RESTART_FLOOR.as_secs_f64()
                            );
                        }
                    }
                }
                stats.add(&stats.silence);
            }
            // The no-credit tripwire: warns once after 5 s of sends
            // Where nothing landed, then every 30 s while it lasts.
            if attempted {
                match (starved, ok) {
                    (_, true) => {
                        starved = None;
                        // The ladder: real flow again — a
                        // Later zombie escalates from scratch.
                        coc_attempts = 0;
                        coc_gave_up = false;
                    }
                    (None, false) => {
                        let now = std::time::Instant::now();
                        starved = Some((now, now + std::time::Duration::from_secs(5)));
                    }
                    (Some((start, warn_at)), false) => {
                        let now = std::time::Instant::now();
                        if now >= warn_at {
                            tracing::warn!(
                                "[NO-CREDIT] {} consumed nothing for {:.0}s — the aid \
                                 stopped granting L2CAP credits. The reference C++ run \
                                 (raw-HCI 20 ms interval + 2M PHY forced) had the same \
                                 aid re-granting ~50/s. Fixes, in order: (1) the \
                                 connection interval — set {} (no privileges needed; \
                                 bluez then negotiates 20 ms at every connect), or \
                                 grant the binary CAP_NET_RAW (sudo setcap \
                                 'cap_net_raw+ep' <binary>) so the sink forces it \
                                 itself; (2) only after the interval is 16/16: the \
                                 aid's firmware (initial credits in the LE Credit \
                                 Connection Response + LE Credit PDUs on consumption). \
                                 Refusal cause NOW: {}",
                                device.label(),
                                start.elapsed().as_secs_f64(),
                                MAIN_CONF,
                                device.send_refusal_diagnosis()
                            );
                            starved = Some((start, now + std::time::Duration::from_secs(30)));
                            // The zombie recovery: the aid
                            // ACCEPTED a Start (the device still says
                            // Streaming) yet nothing lands. The 22:39
                            // AND 00:53 field logs agree: the immediate
                            // Restart's Start was accepted and
                            // The aid still granted zero credits — ACP
                            // Writes cannot revive a dead credit
                            // Engine. Escalate to the CoC ladder
                            // (reconnect + fresh Start); a transport
                            // That cannot reconnect (mocks, non-BlueZ)
                            // Keeps the ACP burst as the
                            // Fallback inside the same thread.
                            if device.is_streaming() {
                                let floor_free =
                                    last_coc.is_none_or(|t| t.elapsed() >= COC_RECONNECT_FLOOR);
                                match coc_decision(floor_free, coc_attempts, COC_RECONNECT_MAX) {
                                    CocDecision::Reconnect(n) => {
                                        coc_attempts = n;
                                        last_coc = Some(now);
                                        tracing::warn!(
                                            "[NO-CREDIT] {} accepted a Start but still \
                                             grants no credits for {:.0}s — the session is \
                                             a zombie: the aid answers ACP over GATT while \
                                             its L2CAP credit engine is dead, and initial \
                                             credits only (re)arm at CoC establishment \
                                             (the LE Credit Connection Response). No ACP \
                                             write can revive it — reconnecting the L2CAP \
                                             CoC socket for a fresh initial-credit grant, \
                                             then a fresh ACP Start (the reconnect fix; \
                                             attempt {}/{})",
                                            device.label(),
                                            start.elapsed().as_secs_f64(),
                                            coc_attempts,
                                            COC_RECONNECT_MAX
                                        );
                                        started.store(true, Ordering::Relaxed);
                                        flow_ok.store(true, Ordering::Relaxed);
                                        // The reconnect blocks (candidate
                                        // Connects can wait seconds): off
                                        // The pacing thread, and no join
                                        // Ever targets it (the
                                        // Pattern).
                                        let device = Arc::clone(&device);
                                        let coc_worked = Arc::clone(&coc_worked);
                                        let _ = std::thread::Builder::new()
                                            .name("asha-coc-reconnect".to_string())
                                            .spawn(move || {
                                                let reconnected = device.stream_reconnect_coc();
                                                if reconnected {
                                                    coc_worked.store(true, Ordering::Relaxed);
                                                }
                                                // Either way, land the
                                                // Completed-stop state first
                                                // (a Start issued while the
                                                // Device still says Streaming
                                                // Would only defer), then the
                                                // Fresh Start wave — on the
                                                // Fresh socket when the
                                                // Reconnect landed, else the
                                                // Fallback burst.
                                                device.stream_stop_local();
                                                device.stream_start();
                                            });
                                    }
                                    CocDecision::GiveUp if !coc_gave_up => {
                                        coc_gave_up = true;
                                        tracing::warn!(
                                            "[NO-CREDIT] {} — {} CoC reconnects never \
                                             restored the credit flow; giving up this \
                                             session. Power-cycle the aid (or toggle \
                                             Bluetooth) so it re-attaches from scratch; a \
                                             pause/resume cycle still retries an ACP Start",
                                            device.label(),
                                            COC_RECONNECT_MAX
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            next += INTERVAL_NS;
        } else {
            std::thread::sleep(std::time::Duration::from_millis(SLEEP_MS));
        }
    }
}

/// The CoC-reconnect ladder decision (pure: the delivery
/// Thread owns the timing, the tests own the logic).
///
/// * `floor_free` — the `COC_RECONNECT_FLOOR` window since the last
///   reconnect attempt has elapsed;
/// * `attempts` — reconnects already run this stall;
/// * `max` — the give-up bound.
///
/// Exhaustion outranks the floor: once every attempt is spent the
/// Answer is [`CocDecision::GiveUp`] until flow returns (the delivery
/// Thread resets the counters on the first landed frame), and the
/// Caller's gave-up flag keeps the message one-shot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CocDecision {
    /// Not eligible: inside the floor (or the stall ended without
    /// Flow and the ladder already reset — a later evaluation decides
    /// Again).
    Wait,
    /// Run reconnect attempt `n` (1-based) of the max.
    Reconnect(u32),
    /// All attempts spent: give the session up.
    GiveUp,
}

fn coc_decision(floor_free: bool, attempts: u32, max: u32) -> CocDecision {
    if attempts >= max {
        CocDecision::GiveUp
    } else if floor_free {
        CocDecision::Reconnect(attempts + 1)
    } else {
        CocDecision::Wait
    }
}

#[cfg(test)]
mod coc_decision_tests {
    use super::{coc_decision, CocDecision};

    #[test]
    fn first_eligible_stall_reconnects_immediately() {
        // The 00:53 shape: the ACP restart proved useless (Start
        // Accepted, 5 s of zero credits) — the first zombie
        // Evaluation must escalate at once, not wait out a floor.
        assert_eq!(coc_decision(true, 0, 3), CocDecision::Reconnect(1));
    }

    #[test]
    fn the_floor_blocks_follow_ons() {
        // A reconnect ran recently (attempts = 1): inside the 60 s
        // Floor the ladder waits, even though the tripwire re-warns
        // Every 30 s.
        assert_eq!(coc_decision(false, 1, 3), CocDecision::Wait);
        assert_eq!(coc_decision(false, 2, 3), CocDecision::Wait);
    }

    #[test]
    fn the_ladder_progresses_one_run_per_floor() {
        assert_eq!(coc_decision(true, 1, 3), CocDecision::Reconnect(2));
        assert_eq!(coc_decision(true, 2, 3), CocDecision::Reconnect(3));
    }

    #[test]
    fn exhaustion_gives_up_even_floor_free() {
        // The bound outranks the floor: three reconnects spent, the
        // Next eligible slot answers GiveUp — never a fourth attempt.
        assert_eq!(coc_decision(true, 3, 3), CocDecision::GiveUp);
        assert_eq!(coc_decision(false, 3, 3), CocDecision::GiveUp);
    }
}

/// One delivery tick on the newest slot. `Some(ok)` = a send was
/// Attempted (ok = it landed); `None` = the slot was consumed by the
/// Gate without a send.
fn process_slot<const N: usize>(
    device: &Arc<dyn DeviceAudio>,
    gate: &Arc<ForwardingGate>,
    ring: &SpscRing<N>,
    write: usize,
    idx: usize,
    stats: &BufferStats,
) -> Option<bool> {
    let slot = ring.pop_slot(idx);
    let view = gate.view();
    if view.held || slot.generation != view.generation {
        // Consume it, or it would be re-examined every tick and block
        // The producer.
        stats.add(&stats.gate_dropped);
        ring.read.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let ok = device.send_audio(&slot.samples, slot.generation);
    if !ok {
        stats.add(&stats.failed_writes);
        // Failed send: drop an extra from the input.
        if write > idx + 1 {
            ring.read.fetch_add(1, Ordering::Relaxed);
            stats.add(&stats.buffer_full);
        }
    }
    ring.read.fetch_add(1, Ordering::Relaxed);
    Some(ok)
}

impl<const N: usize> Buffer for BufferThreaded<N> {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        // Held: the caller drops the samples (nullptr in the C++).
        if self.gate.held() {
            return None;
        }
        let idx = self.ring.write.load(Ordering::Relaxed);
        let read = self.ring.read.load(Ordering::Acquire);
        if idx - read >= N {
            self.stats.add(&self.stats.buffer_full);
            return None;
        }
        Some(&mut self.ring.push_slot(idx).samples)
    }

    fn send_buffer(&mut self) {
        // Stamp the slot with the current generation as it enters the
        // Ring, then publish the index.
        let w = self.ring.write.load(Ordering::Relaxed);
        let slot = self.ring.push_slot(w);
        slot.generation = self.gate.generation();
        self.ring.write.store(w + 1, Ordering::Release);
    }

    fn send_silence(&mut self) -> bool {
        // Deliberately a no-op: this variant's own delivery thread
        // Already paces one silence frame per 20 ms tick when the
        // Ring runs dry (the C++ behavior); a ticker sending on top
        // Would double the packet rate. The pause hold for this
        // Algorithm only arms the expiry timer — and the flow health
        // Comes from the delivery thread (silence_flow_ok).
        true
    }

    fn stream_start(&mut self) {
        // Edge-triggered, like BufferPoll: every PAUSED -> STREAMING
        // Transition re-arms the DEVICE (a fresh ACP Start). With the
        // Old `!running` guard a resume after any pause was a no-op
        // (the thread never stopped) and nobody restarted the aid —
        // The "resume brings nothing back" bug. A fresh
        // Session also re-opens the flow-health window (:
        // The starvation escalation may have closed it).
        if !self.started.load(Ordering::Relaxed) {
            self.started.store(true, Ordering::Relaxed);
            self.flow_ok.store(true, Ordering::Relaxed);
            self.device.stream_start();
        }
        if !self.running.load(Ordering::Relaxed) {
            self.start_thread();
        }
    }

    fn stream_stop(&mut self) {
        // The thread keeps running (by design — it parks on the
        // Device's send refusal while stopped), but the DEVICE must
        // Stop: ACP Stop to the aid, state machine to Stopped, so a
        // Later resume can start it again.
        if self.started.load(Ordering::Relaxed) {
            self.started.store(false, Ordering::Relaxed);
            self.device.stream_stop();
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

    fn silence_flow_ok(&self) -> bool {
        self.flow_ok.load(Ordering::Relaxed)
    }
}

impl<const N: usize> Drop for BufferThreaded<N> {
    fn drop(&mut self) {
        if self.running.load(Ordering::Relaxed) {
            self.stop_thread();
            self.device.stream_stop();
        }
    }
}

/// A device-side test double mirroring the C++ `MockTransport`: records
/// Every `send_audio`, optionally blocking inside the call for
/// Deterministic synchronization.
pub struct MockTransport {
    inner: Mutex<MockTransportInner>,
    cv: Condvar,
    pub send_count: std::sync::atomic::AtomicI32,
    pub starts: std::sync::atomic::AtomicI32,
    pub stops: std::sync::atomic::AtomicI32,
    ///: the LOCAL-only error-path re-syncs (the escalation
    /// Writes nothing on the wire — this counter proves it).
    pub local_stops: std::sync::atomic::AtomicI32,
    pub result: std::sync::atomic::AtomicBool,
    ///: the CoC reconnects run by the zombie escalation.
    pub reconnects: std::sync::atomic::AtomicI32,
    ///: what `stream_reconnect_coc` reports (false models a
    /// Transport that cannot reconnect mid-session — mocks and
    /// Non-BlueZ backends, the ACP-fallback shape; true models the
    /// Real BluezSide re-establishing the socket).
    pub reconnect_ok: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct MockTransportInner {
    block: bool,
    waiters: i32,
    sends: Vec<i16>,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MockTransportInner::default()),
            cv: Condvar::new(),
            send_count: std::sync::atomic::AtomicI32::new(0),
            starts: std::sync::atomic::AtomicI32::new(0),
            stops: std::sync::atomic::AtomicI32::new(0),
            local_stops: std::sync::atomic::AtomicI32::new(0),
            result: std::sync::atomic::AtomicBool::new(true),
            reconnects: std::sync::atomic::AtomicI32::new(0),
            reconnect_ok: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Frame with `marker` in `l[0]`/`r[0]` (the C++ `Frame` helper).
    pub fn frame(marker: i16) -> RawS16 {
        let mut f = RawS16::default();
        f.l[0] = marker;
        f.r[0] = marker;
        f
    }

    pub fn block(&self, b: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.block = b;
        self.cv.notify_all();
    }

    /// Wait until `count` senders are inside `send_audio`.
    pub fn wait_in_send(&self, count: i32, timeout_ms: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let mut inner = self.inner.lock().unwrap();
        while inner.waiters < count {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(inner, std::time::Duration::from_millis(5))
                .unwrap();
            inner = guard;
        }
        true
    }

    /// Real (non-silence) frames that reached the transport.
    pub fn real_sends(&self) -> Vec<i16> {
        self.inner
            .lock()
            .unwrap()
            .sends
            .iter()
            .copied()
            .filter(|v| *v != 0)
            .collect()
    }

    pub fn real_send_count(&self) -> usize {
        self.real_sends().len()
    }
}

impl DeviceAudio for MockTransport {
    fn send_audio(&self, samples: &RawS16, _g: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.waiters += 1;
        self.cv.notify_all();
        while inner.block {
            let (guard, _) = self
                .cv
                .wait_timeout(inner, std::time::Duration::from_millis(5))
                .unwrap();
            inner = guard;
        }
        inner.waiters -= 1;
        inner.sends.push(samples.l[0]);
        drop(inner);
        self.send_count.fetch_add(1, Ordering::Relaxed);
        self.result.load(Ordering::Relaxed)
    }
    fn stream_start(&self) {
        self.starts.fetch_add(1, Ordering::Relaxed);
    }
    fn stream_stop(&self) {
        self.stops.fetch_add(1, Ordering::Relaxed);
    }
    fn stream_stop_local(&self) {
        //: the error-path re-sync — LOCAL only, never a wire
        // Write (the real Device lands the completed-stop state).
        self.local_stops.fetch_add(1, Ordering::Relaxed);
    }
    fn stream_reconnect_coc(&self) -> bool {
        //: the zombie escalation's CoC reconnect — recorded
        // So the ladder's timing is assertable; `reconnect_ok` scripts
        // Whether this double models a reconnecting transport.
        self.reconnects.fetch_add(1, Ordering::Relaxed);
        self.reconnect_ok.load(Ordering::Relaxed)
    }
}
