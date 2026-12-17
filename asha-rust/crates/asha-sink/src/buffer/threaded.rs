// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The lock-free SPSC ring and `BufferThreaded`'s delivery thread.

use super::*;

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
// SAFETY: the same read/write index protocol bounds each side to its
// own slot; shared references only permit the atomic-index operations.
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
            let spawned = std::thread::Builder::new()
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
                });
            match spawned {
                Ok(thread) => self.thread = Some(thread),
                Err(e) => {
                    // No delivery thread means no pacing: restore the
                    // not-started state so a later stream_start retries
                    // instead of feeding a ring nobody drains.
                    self.startup.store(false, Ordering::Relaxed);
                    self.running.store(false, Ordering::Relaxed);
                    self.started.store(false, Ordering::Relaxed);
                    tracing::error!("asha-sink: could not spawn buffer delivery thread: {e}");
                }
            }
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
    /// [Task 10-C justification] The producer-stall floor before a
    /// restart is allowed: far above the worst legal inter-chunk gap
    /// (a 16 ms cadence bursts to ~100 ms under load) so a busy machine
    /// never false-restarts, yet bounded so a dead producer recovers in
    /// half a minute. NOT a test deadline: this is the shipped
    /// backpressure policy (do not "tighten" it — it would turn normal
    /// CI jitter into restart storms).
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
                            // [Task 10-C justification] The starve
                            // window: paired with STALL_RESTART_FLOOR,
                            // this is the shipped stall policy (see
                            // the const's rationale above).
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
                                        match std::thread::Builder::new()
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
                                            }) {
                                            Ok(_handle) => {}
                                            // [T6] A failed spawn is an observable dead worker, never a silent drop.
                                            Err(e) => tracing::error!(
                                                "[WORKER-SPAWN-FAIL] asha-coc-reconnect: {e}"
                                            ),
                                        }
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
pub(super) enum CocDecision {
    /// Not eligible: inside the floor (or the stall ended without
    /// Flow and the ladder already reset — a later evaluation decides
    /// Again).
    Wait,
    /// Run reconnect attempt `n` (1-based) of the max.
    Reconnect(u32),
    /// All attempts spent: give the session up.
    GiveUp,
}

pub(super) fn coc_decision(floor_free: bool, attempts: u32, max: u32) -> CocDecision {
    if attempts >= max {
        CocDecision::GiveUp
    } else if floor_free {
        CocDecision::Reconnect(attempts + 1)
    } else {
        CocDecision::Wait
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
