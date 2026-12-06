// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The binaural device state machine (`Device.cxx/.hh`), integrated with
//! The bit-exact [`asha_g722`] encoder.
//!
//! Single-owner model preserved: every state-machine method runs on the
//! Sink's main thread. [`Device::send_audio`] is the one cross-thread
//! Entry (audio frontend) and serializes on [`Device::inner`], the same
//! Serialization the C++ achieved with its ordered
//! Gate→encoder→sides mutex chain, bounded by one non-blocking frame.
//!
//! Asynchronous GATT completions (the C++ `OnDone` lambdas) are explicit
//! Device entry points: [`Device::on_side_start_status`] (an AudioStatus
//! Notification arrived for a pending Start) and
//! [`Device::on_side_stop_write`] (an ACP Stop write completed). The C++
//! `StartCallback`/`OnStarted` and `OnRestart`/`OnStop` callback chains
//! Are preserved by remembering, per side, which operation is pending.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

use asha_g722::{Encoder, EncoderRate};
use asha_protocol::RestartResult;

use crate::audio::{AudioPacket, RawS16, WriteStatus};
use crate::config::SinkConfig;
use crate::gate::ForwardingGate;
use crate::side::{is_right, AshaProps, SideState, SideTransport};

/// The device audio state machine (`Device::AudioState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioState {
    #[default]
    Uninitialized,
    Stopped,
    StartStreaming,
    Streaming,
}

impl AudioState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uninitialized => "UNINITIALIZED",
            Self::Stopped => "STOPPED",
            Self::StartStreaming => "START_STREAMING",
            Self::Streaming => "STREAMING",
        }
    }
}

/// Which asynchronous operation a side is in the middle of — the C++
/// Distinguished these by which lambda was passed to
/// `Side::Start`/`Side::Stop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    /// Start issued; the AudioStatus notification decides.
    Start,
    /// Stop issued on the way to a restart; the write completion
    /// Triggers `OnRestart`.
    StopForRestart,
    /// Stop issued by `StreamStopImpl`; the write completion triggers
    /// `OnStop`.
    StopForStop,
    /// Stop issued to clear the aid's session after a rejected Start
    /// (the field fix); the write completion re-issues the
    /// Start for THIS side only.
    StopForRejectRecovery,
}

struct SideEntry {
    path: String,
    transport: Box<dyn SideTransport>,
    pending: Option<Pending>,
    /// Consecutive rejected Starts for this side (the field
    /// Fix). The first reject triggers the clearing Stop +
    /// Re-Start; the second stops the retries. Reset by a fresh
    /// Start wave (`stream_start_impl`, the add-side start, the
    /// Restart chain) and by an accepted Start.
    rejected_starts: u8,
    /// The ACP command epoch of this side's outstanding Start (0 =
    /// None). An AudioStatus that ARRIVED before this epoch answers an
    /// Earlier command — typically the Stop of a restart or reject
    /// Recovery, whose OK status races the Start issued right after it —
    /// And must not be mistaken for the Start's acceptance.
    start_epoch: u64,
    /// R12: the socket generation this side's readiness was last
    /// VERIFIED in, in the TRANSPORT's own socket-counter domain
    /// (never the device's stream-session generation — the
    /// cross-domain deadlock). Stamped at `add_side` and re-stamped
    /// when `stream_reconnect_coc` installs a replacement socket
    /// (both read the transport's atomic snapshot under the device
    /// lock, so the record can never name a socket the transport has
    /// already replaced). The Start gate compares fresh facts against
    /// this record: a mismatch means the transport is reporting a
    /// snapshot of a SUPERSEDED socket — refuse until it reports the
    /// live one again. The sentinels 0 and u64::MAX mean "no
    /// verified generation" (a transport without CoC facts, or a
    /// reconnected transport that has not yet reported its new
    /// socket): the generation comparison is skipped and the R7
    /// checks alone decide, then the record heals from the passing
    /// snapshot — a refusal can never lock out a later Start.
    verified_socket_generation: u64,
}

/// Process-wide counter of issued ACP commands (Start and Stop). The
/// AudioStatus notification thread samples it the instant a status
/// Arrives (before it can block on the device lock) and passes it to
/// [`Device::on_side_start_status_at`].
static ACP_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The current ACP command epoch (see [`ACP_EPOCH`]).
pub fn acp_epoch() -> u64 {
    ACP_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

fn bump_acp_epoch() -> u64 {
    ACP_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

/// R12: the `verified_generation` argument for a side whose record
/// holds no verified socket (the sentinels 0 / u64::MAX). Passing the
/// snapshot's OWN generation makes the comparison trivially hold —
/// the R7 checks alone decide — and the record heals from the
/// passing snapshot afterwards.
fn f_any_generation(coc: &Option<crate::side::CocFacts>) -> u64 {
    coc.map(|f| f.generation).unwrap_or(0)
}

/// Issue an ACP Start for one side (epoch first, then the write).
fn issue_start(e: &mut SideEntry, otherstate: bool, volume: i8) {
    e.start_epoch = bump_acp_epoch();
    e.transport.start(otherstate, volume);
    e.pending = Some(Pending::Start);
}

/// Issue an ACP Stop for one side; returns the write result. The
/// Epoch is bumped first so this Stop's own status notification (which
/// Arrives during the write) is older than any Start issued after it.
fn issue_stop(e: &mut SideEntry) -> bool {
    bump_acp_epoch();
    e.transport.stop()
}

struct DeviceInner {
    state: AudioState,
    stream_generation: u64,
    sides: Vec<SideEntry>,
    encoder_left: Encoder,
    encoder_right: Encoder,
    /// Shared with `send_audio` (PipeWire/buffer thread); reset by
    /// `start`. `uint8_t` in the C++: wraps mod 256.
    audio_seq: u8,
    /// The deferred queue holds exactly StreamStart/StreamStop
    /// Requests (`m_deferred_state_changes`).
    deferred: Vec<Deferred>,
    /// Per-side Start volumes: `Side::Start` reads the configured
    /// Left/right volume at every start (Side.cxx:511); the C++
    /// `Config` statics default to -64, i.e. wire byte 0xC0.
    volume_left: i8,
    volume_right: i8,
    /// The shared sink configuration (the C++ `Config` statics). When
    /// Attached, every start re-reads the volumes from it exactly like
    /// `Side::Start`, so runtime `SetStreamVolume` updates are visible
    /// To later starts.
    config: Option<Arc<Mutex<SinkConfig>>>,
    /// ACP Stop writes already performed (synchronously) whose
    /// Completion could not be delivered inline because the caller
    /// Holds an outer lock (`remove_side` runs under the aggregator's
    /// Device-map lock). Drained by [`Device::flush_stop_completions`].
    due_stop_completions: Vec<(String, bool)>,
    /// R13 — the render-delay hold: the instant (on the audio path's
    /// clock) before which a freshly armed stream must NOT release
    /// audio. Armed by [`Device::start`] when the render-delay hold
    /// policy is active (`ASHA.RENDER_DELAY_HOLD`), cleared on every
    /// Stop. `None` = no hold (the policy is off, or the window has
    /// already elapsed — the early-out keeps `send_audio` lock-free
    /// in steady state).
    audio_hold_until: Option<std::time::Instant>,
}

impl DeviceInner {
    /// The volumes a Start uses: the shared config wins over the
    /// In-memory per-side values (`Side::Start` reads
    /// `Config::LeftVolume/RightVolume` at every start).
    fn volumes(&self) -> (i8, i8) {
        match &self.config {
            Some(c) => {
                let c = c.lock().unwrap_or_else(|e| e.into_inner());
                (c.left_volume, c.right_volume)
            }
            None => (self.volume_left, self.volume_right),
        }
    }
}

/// The Start volume for one side: the left ear reads `volume_left`,
/// the right ear reads `volume_right` (`Side::Start`, Side.cxx:511).
fn side_volume(e: &SideEntry, vl: i8, vr: i8) -> i8 {
    if is_right(e.transport.props()) {
        vr
    } else {
        vl
    }
}

/// R13 — the render-delay hold window for a freshly armed stream
/// (`ASHA.RENDER_DELAY_HOLD`, the CLI `--render_delay_hold`):
/// * `Auto` — the MAXIMUM render delay the sides reported in their
///   ReadOnlyProperties (bytes 11-12, milliseconds). A side that
///   reported 0 (or the degenerate 0xFFFF some aids answer with)
///   contributes nothing; both channels open when the slowest aid is
///   past its render pipeline's fill time.
/// * `FixedMs(n)` — exactly `n` ms.
/// * `Off` — `None` (no hold).
fn render_delay_hold_window(inner: &DeviceInner) -> Option<std::time::Instant> {
    let policy = inner
        .config
        .as_ref()
        .map(|c| {
            c.lock()
                .unwrap_or_else(|e| e.into_inner())
                .render_delay_hold
        })
        .unwrap_or_default();
    let ms = match policy {
        crate::config::RenderDelayHold::Off => return None,
        crate::config::RenderDelayHold::Auto => {
            let max = inner
                .sides
                .iter()
                .map(|e| e.transport.props().render_delay)
                .filter(|&d| d != 0 && d != u16::MAX)
                .max()
                .unwrap_or(0);
            // A pathological report (anything past 1 s) is clamped:
            // the hold is a sync aid, never an outage.
            (max as u32).min(1000)
        }
        crate::config::RenderDelayHold::FixedMs(n) => n,
    };
    (ms > 0).then(|| std::time::Instant::now() + std::time::Duration::from_millis(ms as u64))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deferred {
    Start,
    Stop,
}

type StateCallback = Arc<dyn Fn() + Send + Sync>;

/// Manage a pair of hearing devices (`asha::Device`). Wrap in [`Arc`]
/// For the audio frontend and the aggregator.
pub struct Device {
    /// The device's label (the aggregator's device name); the
    /// Buffer thread's diagnostics read it cross-module.
    pub(crate) name: String,
    gate: Option<Arc<ForwardingGate>>,
    /// Early-out mirror of `inner.state` (relaxed read on the audio
    /// Thread, written by the main thread only) — `m_state` atomic.
    state: AtomicU8,
    inner: Mutex<DeviceInner>,
    cb: Mutex<Option<StateCallback>>,
    /// Weak self-reference: the buffer path (holding only
    /// `Arc<dyn DeviceAudio>`) re-acquires the owning `Arc` to run the
    /// State machine, exactly like the C++ buffered lambdas captured
    /// `weak_ptr<Device>`.
    self_weak: Weak<Device>,
}

impl Device {
    /// `Device(name, gate)` — both encoders start zero-initialized;
    /// `start` re-initializes them at every (re)start, exactly like
    /// The C++ `Start`.
    pub fn new(name: &str, gate: Option<Arc<ForwardingGate>>) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            name: name.to_owned(),
            gate,
            state: AtomicU8::new(state_code(AudioState::Uninitialized)),
            inner: Mutex::new(DeviceInner {
                state: AudioState::Uninitialized,
                stream_generation: 0,
                sides: Vec::new(),
                encoder_left: Encoder::new(EncoderRate::RATE_64000),
                encoder_right: Encoder::new(EncoderRate::RATE_64000),
                audio_seq: 0,
                deferred: Vec::new(),
                due_stop_completions: Vec::new(),
                audio_hold_until: None,
                volume_left: -64,
                volume_right: -64,
                config: None,
            }),
            cb: Mutex::new(None),
            self_weak: weak.clone(),
        })
    }

    /// A device whose starts read the configured left/right volumes
    /// From the shared sink config (the aggregator path; the C++
    /// `Config` statics). [`Device::new`] keeps the -64 defaults.
    pub fn with_config(
        name: &str,
        gate: Option<Arc<ForwardingGate>>,
        config: Arc<Mutex<SinkConfig>>,
    ) -> Arc<Self> {
        let this = Self::new(name, gate);
        {
            let mut inner = this.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.config = Some(config);
        }
        this
    }

    /// Entry for the buffer path (`Arc<dyn DeviceAudio>`): re-acquire
    /// The owning Arc; a dropped device drops the request (the C++
    /// Marshalled weak-ref semantics).
    pub(crate) fn stream_start_from_buffer(&self) {
        if let Some(this) = self.self_weak.upgrade() {
            Device::stream_start(&this);
        }
    }

    pub(crate) fn stream_stop_from_buffer(&self) {
        if let Some(this) = self.self_weak.upgrade() {
            Device::stream_stop(&this);
        }
    }

    /// The buffer-facing local-only re-sync : the error
    /// Paths reach the device through the buffer; this forwards to
    /// [`Device::stream_stop_local`] the same way
    /// [`Device::stream_stop_from_buffer`] forwards the real stop.
    pub(crate) fn stream_stop_local_from_buffer(&self) {
        if let Some(this) = self.self_weak.upgrade() {
            Device::stream_stop_local(&this);
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn state(&self) -> AudioState {
        decode_state(self.state.load(Ordering::Relaxed))
    }

    /// Why `send_audio` is refusing frames RIGHT NOW, for the no-credit
    /// Warnings. The four silent refusal causes all look identical in
    /// The counters ("Adapter Dropped" climbs, nothing reaches the
    /// Wire): a device or side that is not in STREAMING (a stuck Start
    /// Or Stop recovery), a socket that is not write-ready (no L2CAP
    /// Credit), or a failing write. The wire-level btmon of the
    /// Field run showed the aid holding all its credits while the sink
    /// Sent nothing, so the warning must say WHICH condition holds
    /// Instead of assuming "the aid stopped granting credits".
    pub fn send_refusal_diagnosis(&self) -> String {
        let state = self.state();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sides: Vec<String> = inner
            .sides
            .iter()
            .map(|e| {
                format!(
                    "{}: state={:?} pending={:?} writable={}",
                    e.path,
                    e.transport.state(),
                    e.pending,
                    e.transport.poll_writable()
                )
            })
            .collect();
        let verdict = if state != AudioState::Streaming {
            "the DEVICE is not STREAMING (a Start/Stop transition is unfinished)"
        } else if !sides_are_all(&inner, SideState::Streaming) {
            "a SIDE is not STREAMING (an unfinished or rejected ACP Start)"
        } else if !inner.sides.iter().all(|e| e.transport.poll_writable()) {
            "a side socket is not write-ready (no L2CAP credit from the aid)"
        } else {
            "every readiness check passes: the write itself is failing"
        };
        format!(
            "device state={state:?}; {verdict}; sides: [{}]",
            sides.join("; ")
        )
    }

    /// The ACP epoch of the side's outstanding Start (0 = none).
    /// Diagnostic / test accessor for the stale-status guard.
    #[doc(hidden)]
    pub fn start_epoch_of(&self, path: &str) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sides
            .iter()
            .find(|e| e.path == path)
            .map_or(0, |e| e.start_epoch)
    }

    pub fn side_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sides
            .len()
    }

    /// Incremented by `start`: every completed (re)start.
    pub fn stream_generation(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stream_generation
    }

    /// Register the callback invoked after any real state/generation
    /// Change (the C++ synchronized slot with copy-out invocation; a
    /// Callback may re-enter `set_state_changed_callback` and notify).
    pub fn set_state_changed_callback(&self, cb: StateCallback) {
        *self.cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn clear_state_changed_callback(&self) {
        *self.cb.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn notify_changed(&self) {
        // Copy the slot out under the lock and invoke outside it; the
        // Registration STAYS (the C++ copies its std::function the same
        // Way; clearing is an explicit observer action).
        let cb = self.cb.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn set_state(&self, inner: &mut DeviceInner, s: AudioState) {
        inner.state = s;
        self.state.store(state_code(s), Ordering::Relaxed);
    }

    // ------------------------------------------------------------------
    // Side membership (main thread)
    // ------------------------------------------------------------------

    /// `AddSide`: a side is only added after it reached `Stopped` (the
    /// C++ asserts this).
    pub fn add_side(self: &Arc<Self>, path: &str, transport: Box<dyn SideTransport>) {
        assert_eq!(
            transport.state(),
            SideState::Stopped,
            "sides are added in the STOPPED state"
        );
        let this = self.clone();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // `SubscribeExtra` in the C++ is the transport's own concern.

        let otherstate = !inner.sides.is_empty();
        // R12: stamp the side's verified socket generation from the
        // transport's OWN snapshot — the two records can only ever be
        // compared in this one domain (the transport's socket
        // counter), and the first gate pass must not refuse a fresh
        // side (verified 0 vs socket 1 was the field-log deadlock's
        // arithmetic).
        let coc_epoch = transport
            .coc_facts(crate::audio::AudioPacket::FRAME_BYTES)
            .map(|f| f.generation)
            .unwrap_or(0);
        inner.sides.push(SideEntry {
            path: path.to_owned(),
            transport,
            pending: None,
            rejected_starts: 0,
            start_epoch: 0,
            verified_socket_generation: coc_epoch,
        });

        // The Stop writes this transition performs complete synchronously
        // (the Rust transports write inline); the completions are
        // Dispatched after the lock drops, like the C++ write callback.
        let mut completions: Vec<(String, bool)> = Vec::new();
        match inner.state {
            AudioState::Uninitialized => {
                debug_assert_eq!(inner.sides.len(), 1);
                self.set_state(&mut inner, AudioState::Stopped);
            }
            AudioState::Stopped => {
                // Inform the other sides.
                let n = inner.sides.len() - 1;
                for e in &mut inner.sides[..n] {
                    e.transport.update_other_connected(true);
                }
            }
            AudioState::StartStreaming => {
                // A start is already in flight: start the new side too.
                let idx = inner.sides.len() - 1;
                let (vl, vr) = inner.volumes();
                let volume = side_volume(&inner.sides[idx], vl, vr);
                issue_start(&mut inner.sides[idx], otherstate, volume);
                inner.sides[idx].rejected_starts = 0;
            }
            AudioState::Streaming => {
                // Already running: stop every other side, then the
                // OnRestart chain starts them all again.
                self.set_state(&mut inner, AudioState::StartStreaming);
                for i in 0..inner.sides.len() {
                    if inner.sides[i].path == path {
                        continue;
                    }
                    let ok = issue_stop(&mut inner.sides[i]);
                    inner.sides[i].pending = Some(Pending::StopForRestart);
                    completions.push((inner.sides[i].path.clone(), ok));
                }
            }
        }
        drop(inner);
        for (p, ok) in completions {
            this.on_side_stop_write(&p, ok);
        }
        // The state the side was left in is a real transition worth an
        // Event (mirrors the C++ comment).
        this.notify_changed();
    }

    /// `RemoveSide`. Returns false when the path is unknown. Does NOT
    /// Notify — the aggregator publishes once the device set has
    /// Settled (`Asha::OnRemoveDevice`), exactly like the C++.
    pub fn remove_side(&self, path: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = inner.sides.iter().position(|e| e.path == path);
        let idx = match idx {
            Some(i) => i,
            None => return false,
        };
        inner.sides.remove(idx);
        if inner.sides.is_empty() {
            self.set_state(&mut inner, AudioState::Uninitialized);
            return true;
        }
        match inner.state {
            AudioState::Uninitialized => {
                // "Removed device while already in the stopped state" —
                // Unreachable (a device with no sides cannot receive a
                // Removal for an existing side). Debug-assert like the C.
                debug_assert!(false, "removed a side while uninitialized");
            }
            AudioState::Stopped => {
                for e in &mut inner.sides {
                    e.transport.update_other_connected(false);
                }
            }
            AudioState::StartStreaming | AudioState::Streaming => {
                // Stop the remaining sides and restart once all stopped.
                self.set_state(&mut inner, AudioState::StartStreaming);
                let mut due = Vec::new();
                for e in &mut inner.sides {
                    e.transport.update_other_connected(false);
                    let ok = issue_stop(e);
                    e.pending = Some(Pending::StopForRestart);
                    due.push((e.path.clone(), ok));
                }
                inner.due_stop_completions.extend(due);
            }
        }
        true
    }

    /// Deliver the completions of Stop writes that `remove_side`
    /// Performed. The caller (the aggregator) invokes this AFTER it has
    /// Released its device-map lock: the completion chain restarts the
    /// Remaining sides and publishes the new stream state, which
    /// Re-enters the aggregator. Without it a side removal while
    /// Streaming leaves the surviving side parked in
    /// Pending=StopForRestart forever (the same strand as the
    /// Stop and the reject recovery).
    pub fn flush_stop_completions(self: &Arc<Self>) {
        let due = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut inner.due_stop_completions)
        };
        for (path, ok) in due {
            self.on_side_stop_write(&path, ok);
        }
    }

    /// Record a volume change WITHOUT writing the characteristic:
    /// The manager already wrote the aid's Volume characteristic (the
    /// GUI manual write / the coordinator's post-connect write), so a
    /// GATT write here would be redundant — this only updates the
    /// Tracked value (and persists it) so the next ACP-Start byte and
    /// The post-Start volume re-assert carry the CURRENT volume, never
    /// A stale startup value (the volume consistency fix).
    pub fn note_volume(&self, left: bool, v: i8) {
        let v = v.min(0);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if left {
            inner.volume_left = v;
        } else {
            inner.volume_right = v;
        }
        if let Some(c) = &inner.config {
            let mut c = c.lock().unwrap_or_else(|e| e.into_inner());
            let key = if left { "left_volume" } else { "right_volume" };
            let _ = c.set_config_item(key, &v.to_string());
        }
    }

    /// `SetStreamVolume(left, v)`: persisted through the shared config
    /// (the C++ `Config::SetConfigItem` statics, so later starts
    /// Re-read it) and forwarded to sides on the requested ear only.
    /// The range is -128..0; a positive value clamps to 0
    /// (`Side::SetStreamVolume`).
    pub fn set_stream_volume(&self, left: bool, v: i8) {
        let v = v.min(0);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if left {
            inner.volume_left = v;
        } else {
            inner.volume_right = v;
        }
        if let Some(c) = &inner.config {
            let mut c = c.lock().unwrap_or_else(|e| e.into_inner());
            let key = if left { "left_volume" } else { "right_volume" };
            let _ = c.set_config_item(key, &v.to_string());
        }
        for e in &mut inner.sides {
            let side_is_left = !is_right(e.transport.props());
            if side_is_left == left {
                e.transport.set_stream_volume(v);
            }
        }
    }

    // ------------------------------------------------------------------
    // Stream lifecycle (main thread)
    // ------------------------------------------------------------------

    /// The PipeWire `state_changed` entry point (`StreamStart`). The C++
    /// Marshals onto the main loop when called from a foreign thread;
    /// The Rust audio frontend is responsible for calling this on the
    /// Main thread (documented single-owner contract).
    pub fn stream_start(self: &Arc<Self>) {
        self.stream_start_main();
    }

    pub fn stream_start_main(self: &Arc<Self>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.state == AudioState::Stopped && inner.deferred.is_empty() {
            drop(inner);
            self.stream_start_impl();
        } else {
            inner.deferred.push(Deferred::Start);
        }
    }

    fn stream_start_impl(self: &Arc<Self>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.set_state(&mut inner, AudioState::StartStreaming);
        let otherstate = inner.sides.len() > 1;
        let (vl, vr) = inner.volumes();
        for e in &mut inner.sides {
            let v = side_volume(e, vl, vr);
            issue_start(e, otherstate, v);
            // A new start wave is a fresh attempt cycle (the
            // Counter): the reject recovery gets its full Stop +
            // Re-Start chance again.
            e.rejected_starts = 0;
        }
        drop(inner);
        self.notify_changed();
    }

    /// The PipeWire stop entry point (`StreamStop`).
    pub fn stream_stop(self: &Arc<Self>) {
        self.stream_stop_main();
    }

    /// The error-path re-sync: land the machine in EXACTLY
    /// The state a completed `stream_stop` leaves (every side
    /// `Stopped`, no pending write, the device `Stopped`) with ZERO
    /// Writes on the wire. The no-credit escalations call this when
    /// The aid already tore the stream down — an ACP Stop there is
    /// Traffic to a dead link (the 02:29 field report: the aid ACKed
    /// The stop and still granted no credits). Any queued deferred
    /// Action is DROPPED, not processed: a deferred Start dispatched
    /// From an error path would be exactly the write this method
    /// Exists to avoid, and a later resume start executes
    /// Immediately anyway (the state is `Stopped`, so
    /// `stream_start_main` runs `stream_start_impl` instead of
    /// Deferring).
    pub fn stream_stop_local(self: &Arc<Self>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.set_state(&mut inner, AudioState::Stopped);
        for e in &mut inner.sides {
            e.pending = None;
            e.transport.set_state(SideState::Stopped);
        }
        inner.deferred.clear();
        drop(inner);
        self.notify_changed();
    }

    /// The zombie escalation: reconnect every side's L2CAP
    /// CoC socket. A zombie session (the aid ACCEPTED a Start yet
    /// Grants no credits — the 00:53 field log) cannot be revived by
    /// Any ACP write: the aid's credit re-grant engine is dead, and
    /// The only fresh credits a host can obtain are a new CoC's
    /// Initial grant in the LE Credit Connection Response. Returns
    /// Whether at least one side reconnected; false means no
    /// Transport supports a mid-session reconnect (mocks, non-BlueZ
    /// Backends) and the caller falls back to the ACP-level restart.
    ///
    /// Blocking (candidate connects can wait seconds): the buffer
    /// Spawns this off its pacing thread; a direct caller must not
    /// Hold the audio path. The sides' pending writes are cleared —
    /// A stale Start/Stop completion against the replaced socket
    /// Would otherwise clobber the fresh session the caller arms
    /// Right after (the same guard shape as `stream_stop_local`).
    pub fn stream_reconnect_coc(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut any = false;
        for e in &mut inner.sides {
            if e.transport.reconnect_coc() {
                any = true;
                // R12: the socket was REPLACED — the old verified
                // record names the dead socket and is void. Re-stamp
                // it from the NEW socket's atomic snapshot right
                // here, under the same device lock the reconnect ran
                // in (the record can never name a socket the
                // transport has already replaced). If the transport
                // cannot report facts for the new socket yet, park
                // the record at the 0 sentinel: the next gate pass
                // then decides on the R7 checks alone and heals from
                // the first snapshot it sees — never a lockout.
                e.verified_socket_generation = e
                    .transport
                    .coc_facts(crate::audio::AudioPacket::FRAME_BYTES)
                    .map(|f| f.generation)
                    .unwrap_or(0);
            }
            e.pending = None;
        }
        drop(inner);
        self.notify_changed();
        any
    }

    pub fn stream_stop_main(self: &Arc<Self>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.state != AudioState::Stopped && inner.deferred.is_empty() {
            drop(inner);
            self.stream_stop_impl();
        } else {
            inner.deferred.push(Deferred::Stop);
        }
    }

    fn stream_stop_impl(self: &Arc<Self>) {
        // The (path, write result) pairs: dispatched into
        // On_side_stop_write AFTER the lock is dropped (it takes
        // `inner` itself — the lesson). The C++ fires the
        // Stop callback from the write completion; this port's
        // `audio_control_write` is synchronous, so the completion is
        // Dispatched inline. Without it the side stays
        // Pending=StopForStop forever, the state strands in
        // UNINITIALIZED and a later stream_start defers into nothing
        // (the resume bug).
        let mut completions: Vec<(String, bool)> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.set_state(&mut inner, AudioState::Uninitialized);
            for e in &mut inner.sides {
                let ok = issue_stop(e);
                e.pending = Some(Pending::StopForStop);
                completions.push((e.path.clone(), ok));
            }
        }
        for (path, ok) in completions {
            self.on_side_stop_write(&path, ok);
        }
        self.notify_changed();
    }

    /// `Restart`: the sink's own stop → acknowledged-start sequence,
    /// Idempotent while a transition is in flight.
    pub fn restart(self: &Arc<Self>) -> RestartResult {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.sides.is_empty() {
            return RestartResult::None;
        }
        match inner.state {
            AudioState::Streaming => {
                if !inner.deferred.is_empty() {
                    return RestartResult::Already;
                }
            }
            AudioState::Stopped => {
                if !inner.deferred.is_empty() {
                    return RestartResult::Already;
                }
                drop(inner);
                self.stream_start_impl();
                return RestartResult::Accepted;
            }
            AudioState::Uninitialized | AudioState::StartStreaming => {
                return RestartResult::Already;
            }
        }
        // Stop every side; OnRestart restarts them all once stopped.
        // The write results dispatch into on_side_stop_write after the
        // Lock drops (the same synchronous completion as
        // Stream_stop_impl — without it the restart never left the
        // Stopping half).
        let mut completions: Vec<(String, bool)> = Vec::new();
        self.set_state(&mut inner, AudioState::StartStreaming);
        for e in &mut inner.sides {
            let ok = issue_stop(e);
            e.pending = Some(Pending::StopForRestart);
            completions.push((e.path.clone(), ok));
        }
        drop(inner);
        self.notify_changed();
        for (path, ok) in completions {
            self.on_side_stop_write(&path, ok);
        }
        RestartResult::Accepted
    }

    /// Process one deferred state change (`ProcessDeferred`; the C++
    /// Pops exactly one per call).
    fn process_deferred(self: &Arc<Self>) {
        let next = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.deferred.is_empty() {
                None
            } else {
                Some(inner.deferred.remove(0))
            }
        };
        match next {
            Some(Deferred::Start) => self.stream_start(),
            Some(Deferred::Stop) => self.stream_stop(),
            None => {}
        }
    }

    /// `Start`: all sides acknowledged the start — re-initialize the
    /// Encoders and the sequence counter, enter STREAMING, bump the
    /// Generation, publish, run one deferred change.
    fn start(self: &Arc<Self>) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // R7: the stream-ready verification before any Start is
            // issued. The mandatory transport requirements per side
            // (props read, PSM known, CoC connected, writable); a
            // missing MANDATORY requirement refuses the Start — an
            // optional optimization (PHY/interval) never does.
            for e in &mut inner.sides {
                let props = e.transport.props();
                // props_read: the setup read the 17-byte blob (a
                // side cannot be in Stopped/Streaming without it).
                // psm: a side past Init has its PSM (setup read it).
                let state = e.transport.state();
                let props_read = props.version != 0 || props.capabilities != 0;
                let psm_known = state != crate::side::SideState::Init;
                // R12: the CoC transport facts as ONE atomic snapshot
                // (connect state, negotiated MTU, and the generation
                // of the exact socket instance those facts describe —
                // the generation travels WITH the facts so a socket
                // replacement can never interleave between two reads;
                // a separate "current generation" method would either
                // be tautologically equal to the facts' generation or
                // race a reconnect between the two reads). The
                // snapshot's generation is compared against the
                // side's VERIFIED record — the transport's own
                // counter domain, never the device's stream-session
                // generation (the cross-domain comparison locked the
                // very first Start out forever: session 0 vs socket
                // 1). The sentinels (0 / u64::MAX = no verified
                // generation) skip the comparison: a fresh side or a
                // freshly-reconnected transport cannot be locked out
                // by a record that names no socket at all — the R7
                // checks alone decide, and the record heals from the
                // passing snapshot.
                let coc = e
                    .transport
                    .coc_facts(crate::audio::AudioPacket::FRAME_BYTES);
                let verified = e.verified_socket_generation;
                let generation_is_verified = verified != 0 && verified != u64::MAX && coc.is_some();
                let verdict = crate::side::StreamReadiness::check_coc(
                    props_read,
                    psm_known.then_some(1),
                    state != crate::side::SideState::Init,
                    e.transport.poll_writable(),
                    coc,
                    if generation_is_verified {
                        verified
                    } else {
                        // Match any generation: the comparison is
                        // skipped (sentinel passed below matches
                        // every facts generation through the same
                        // code path — see check_coc's guard).
                        f_any_generation(&coc)
                    },
                );
                if !verdict.ready {
                    tracing::warn!(
                        "start refused: stream not ready — {} (R7/R12 mandatory gate)",
                        verdict.missing
                    );
                    return;
                }
                // The gate passed: heal the verified record from the
                // passing snapshot (a no-op unless the record was a
                // sentinel or the socket changed since the last
                // Start).
                if let Some(f) = coc {
                    e.verified_socket_generation = f.generation;
                }
            }
            inner.encoder_left = Encoder::new(EncoderRate::RATE_64000);
            inner.encoder_right = Encoder::new(EncoderRate::RATE_64000);
            inner.audio_seq = 0;
            // R13 — the render-delay hold: armed HERE, the point the
            // Start sequence is complete (every side answered
            // STATUS_OK). `auto` uses the MAXIMUM render delay the
            // sides reported in ReadOnlyProperties (bytes 11-12) —
            // both aids are past their pipelines' fill time when the
            // window elapses, and the two channels open at the same
            // sample. The hold only ever DELAYS the first packet
            // (send_audio re-checks the deadline per call); a Stop
            // clears it.
            inner.audio_hold_until = render_delay_hold_window(&inner);
            self.set_state(&mut inner, AudioState::Streaming);
            inner.stream_generation += 1;
            // The phone's post-Start volume write (the btsnoop
            // Evidence): Android's ACP-Start carries a constant byte
            // (0xc0) and the REAL volume goes to the Volume
            // Characteristic right after the Start ack. Without this
            // The aid settles at the Start byte's volume on every
            // (re)start — the "keeps applying the older volume"
            // Report. Re-asserting the TRACKED volume here keeps every
            // (re)start at the CURRENT value.
            let (vl, vr) = inner.volumes();
            for e in &mut inner.sides {
                e.transport.set_stream_volume(side_volume(e, vl, vr));
            }
        }
        // The readiness point: a new stream session is complete.
        self.notify_changed();
        self.process_deferred();
    }

    /// `Stop`: all sides stopped.
    fn stop(self: &Arc<Self>) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.set_state(&mut inner, AudioState::Stopped);
            // R13: a stop ends any pending render-delay hold — the
            // next Start re-arms its own window.
            inner.audio_hold_until = None;
        }
        self.notify_changed();
        self.process_deferred();
    }

    // ------------------------------------------------------------------
    // Asynchronous completions (the OnDone callbacks)
    // ------------------------------------------------------------------

    /// An AudioStatus notification arrived for a pending Start
    /// (`OnStatusNotify` → `m_next_status_fn` → `OnStarted` /
    /// `StartCallback`).
    pub fn on_side_start_status(self: &Arc<Self>, path: &str, ok: bool) {
        self.on_side_start_status_at(path, ok, u64::MAX);
    }

    /// [`Device::on_side_start_status`] for a status that arrived at ACP
    /// Command epoch `arrival` ([`acp_epoch`] sampled by the
    /// Notification thread on arrival). A status older than the side's
    /// Outstanding Start answered an earlier command and is ignored.
    pub fn on_side_start_status_at(self: &Arc<Self>, path: &str, ok: bool, arrival: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = inner.sides.iter().position(|e| e.path == path) else {
            return; // stale callback: the side is gone
        };
        if inner.sides[idx].pending != Some(Pending::Start) {
            return; // no start outstanding for this side
        }
        if arrival < inner.sides[idx].start_epoch {
            tracing::debug!(
                "asha-sink: side {path}: AudioStatus (ok={ok}) predates the outstanding \
                 Start (arrival epoch {arrival} < {}); it answered the preceding Stop",
                inner.sides[idx].start_epoch
            );
            return;
        }
        // The side's own state transition (the C++ lambda):
        // STATUS_OK -> STREAMING, anything else -> STOPPED.
        inner.sides[idx].transport.set_state(if ok {
            SideState::Streaming
        } else {
            SideState::Stopped
        });

        if ok {
            // An accepted Start ends any reject sequence.
            inner.sides[idx].rejected_starts = 0;
            if sides_are_all(&inner, SideState::Streaming) {
                drop(inner);
                self.start();
            }
        } else {
            // The aid rejected the Start (AudioStatus -1 / -2 / -128,
            // Typically alongside an ATT application error on the
            // Write itself). The original's failure path re-issued the
            // Start immediately and unconditionally ("keep trying
            // Until bluez invalidates the device") — but a live GATT
            // Link is never invalidated, and the field run
            // Showed the result: a wedged aid (its session never saw
            // A Stop after the no-credit local re-sync) answered
            // Every Start with ILLEGAL_PARAMETER at ~26/s until the
            // User intervened. Recovery now clears the aid's session
            // FIRST: one ACP Stop — the aid's GATT is alive, it
            // Answered every rejected write — then one fresh Start
            // When the stop write completes. A second reject means
            // The aid needs a reconnect, not more writes: the side
            // Stays Stopped, the escalation is logged once, and a
            // Later start wave (streaming transition) resets the
            // Counter and tries again.
            inner.sides[idx].rejected_starts += 1;
            if inner.sides[idx].rejected_starts == 1 {
                let stop_ok = issue_stop(&mut inner.sides[idx]);
                inner.sides[idx].pending = Some(Pending::StopForRejectRecovery);
                // The clearing Stop write has already completed
                // (synchronous transport): deliver its completion now,
                // Outside the lock — it issues the one fresh Start.
                // Without this the side stayed parked in
                // StopForRejectRecovery forever (field log:
                // ILLEGAL_PARAMETER, Stop OK, then no Start and silence
                // Until restart).
                drop(inner);
                self.on_side_stop_write(path, stop_ok);
            } else {
                inner.sides[idx].pending = None;
                tracing::warn!(
                    "asha-sink: device {}: side {} rejected the Start twice \
                     (the clearing Stop did not help); giving up this side — \
                     reconnect the aid (toggle BT or power-cycle) to recover",
                    self.name(),
                    path
                );
            }
        }
    }

    /// An ACP Stop write completed for a pending Stop (`OnRestart` /
    /// `OnStop`). The write result no longer changes the outcome: a
    /// Failed write still completes the side (the aid's state is
    /// Unknown; a completed stop + fresh Start recovers either way),
    /// So the parameter is accepted for signature clarity only.
    pub fn on_side_stop_write(self: &Arc<Self>, path: &str, _write_ok: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = inner.sides.iter().position(|e| e.path == path) else {
            return;
        };
        let pending = inner.sides[idx].pending;
        // A stale or duplicate stop completion (no stop outstanding,
        // Or a fresh Start already re-armed) must be ignored — the
        // Unconditional version clobbered the side state and cleared
        // The Start pending, so the aid's next start ack was
        // Swallowed and the stream never came back (the
        // Control-test hang). The same guard shape as
        // On_side_start_status.
        if !matches!(
            pending,
            Some(Pending::StopForStop)
                | Some(Pending::StopForRestart)
                | Some(Pending::StopForRejectRecovery)
        ) {
            return;
        }
        // A side is STOPPED after the write lands regardless of its
        // Status (the C++ mock sets STOPPED for both; the real side's
        // Stop callback is the write completion). A FAILED write also
        // Completes the side and still feeds the all-stopped check
        // Below: the old early return stranded the device in
        // UNINITIALIZED (a later resume would defer forever). The
        // Aid's actual state is unknown after a failed write — a
        // Completed stop followed by a fresh Start recovers either
        // Way.
        inner.sides[idx].pending = None;
        inner.sides[idx].transport.set_state(SideState::Stopped);

        match pending {
            Some(Pending::StopForRejectRecovery) => {
                // The clearing Stop landed (or its write failed —
                // Either way the attempt was made; the aid's session
                // Got the Stop if it was receivable). One fresh Start
                // For THIS side only, mirroring the original failure
                // Path's per-side retry. If the aid rejects this one
                // Too, on_side_start_status's counter gives up.
                let otherstate = inner.sides.len() > 1;
                let (vl, vr) = inner.volumes();
                let volume = side_volume(&inner.sides[idx], vl, vr);
                issue_start(&mut inner.sides[idx], otherstate, volume);
            }
            Some(Pending::StopForRestart) => {
                if sides_are_all(&inner, SideState::Stopped) {
                    self.set_state(&mut inner, AudioState::StartStreaming);
                    let otherstate = inner.sides.len() > 1;
                    let (vl, vr) = inner.volumes();
                    for e in &mut inner.sides {
                        let v = side_volume(e, vl, vr);
                        issue_start(e, otherstate, v);
                        e.rejected_starts = 0;
                    }
                    drop(inner);
                    self.notify_changed();
                }
            }
            Some(Pending::StopForStop) if sides_are_all(&inner, SideState::Stopped) => {
                drop(inner);
                self.stop();
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Audio path (buffer/PipeWire thread)
    // ------------------------------------------------------------------

    /// `SendAudio`: gate-serialized encode + transport of one 20 ms
    /// Frame. `expected_generation` is the gate generation captured when
    /// The frame entered the buffer ([`crate::gate::CURRENT_GENERATION`]
    /// For direct callers).
    pub fn send_audio(&self, samples: &RawS16, expected_generation: u64) -> bool {
        match &self.gate {
            Some(gate) => {
                let this: &Device = self;
                gate.with_open_generation(expected_generation, || this.send_audio_impl(samples))
            }
            None => self.send_audio_impl(samples),
        }
    }

    fn send_audio_impl(&self, samples: &RawS16) -> bool {
        if self.state() != AudioState::Streaming {
            return false;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !sides_are_all(&inner, SideState::Streaming) {
            return false;
        }
        // R13 — the render-delay hold: a freshly armed stream does
        // not release audio before its hold deadline. The check is
        // under the same lock the rest of the send path holds; once
        // the window elapses the field is cleared here, so the
        // steady-state cost is one Option read.
        if let Some(deadline) = inner.audio_hold_until {
            if std::time::Instant::now() < deadline {
                return false;
            }
            inner.audio_hold_until = None;
        }
        // The poll(POLLOUT) readiness check on every side socket.
        if !inner.sides.iter().all(|e| e.transport.poll_writable()) {
            return false;
        }

        let seq = inner.audio_seq;
        let mut left = AudioPacket {
            seq,
            data: [0; AudioPacket::PAYLOAD_BYTES],
        };
        let right_packet;

        let right = if inner.sides.len() == 1 {
            // Mix the two sides together (mono).
            let mono = samples.mono_mix();
            inner.encoder_left.encode(&mut left.data, &mono);
            &left
        } else {
            let mut right = AudioPacket {
                seq,
                data: [0; AudioPacket::PAYLOAD_BYTES],
            };
            inner.encoder_left.encode(&mut left.data, &samples.l);
            inner.encoder_right.encode(&mut right.data, &samples.r);
            right_packet = right;
            &right_packet
        };

        let mut success = false;
        for e in &mut inner.sides {
            let packet = if is_right(e.transport.props()) {
                right
            } else {
                &left
            };
            let status = e.transport.write_audio_frame(packet);
            if status == WriteStatus::WriteOk {
                success = true;
            } else {
                tracing::info!("WriteAudioFrame returned {status:?} for {}", e.path);
            }
        }
        if success {
            inner.audio_seq = inner.audio_seq.wrapping_add(1);
        }
        success
    }

    /// Observable encoder state (differential/continuity tests).
    pub fn encoder_state_left(&self) -> asha_g722::EncoderState {
        *self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .encoder_left
            .state_dump()
    }

    pub fn encoder_state_right(&self) -> asha_g722::EncoderState {
        *self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .encoder_right
            .state_dump()
    }

    pub fn audio_seq(&self) -> u8 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .audio_seq
    }
}

fn sides_are_all(inner: &DeviceInner, state: SideState) -> bool {
    if inner.sides.is_empty() {
        return state == SideState::Stopped;
    }
    inner.sides.iter().all(|e| e.transport.state() == state)
}

fn state_code(s: AudioState) -> u8 {
    s as u8
}

fn decode_state(c: u8) -> AudioState {
    match c {
        1 => AudioState::Stopped,
        2 => AudioState::StartStreaming,
        3 => AudioState::Streaming,
        _ => AudioState::Uninitialized,
    }
}

/// The observable props of a device's left/right side, for the
/// Aggregator and tests.
pub fn side_props(device: &Device, path: &str) -> Option<AshaProps> {
    let inner = device.inner.lock().unwrap_or_else(|e| e.into_inner());
    inner
        .sides
        .iter()
        .find(|e| e.path == path)
        .map(|e| *e.transport.props())
}

/// Test-only construction of [`DeviceInner`] for the render-delay
/// hold unit suite (the integrations build a real `Device` with the
/// live transports; the hold arithmetic only needs the sides' props
/// and the attached config).
#[doc(hidden)]
pub mod test_support {
    use super::*;

    /// The props a hold-test side reports.
    #[derive(Default)]
    pub struct HoldProps {
        pub render_delay: u16,
    }

    /// One side whose transport answers every trait method with the
    /// C++-shaped defaults and reports `props`.
    struct HoldTransport {
        props: AshaProps,
        state: SideState,
    }

    impl crate::side::SideTransport for HoldTransport {
        fn start(&mut self, _other_connected: bool, _volume: i8) -> bool {
            self.state = SideState::WaitingForStream;
            true
        }
        fn stop(&mut self) -> bool {
            self.state = SideState::WaitingForStop;
            true
        }
        fn update_other_connected(&mut self, _connected: bool) -> bool {
            true
        }
        fn update_connection_parameters(&mut self, _interval: u8) -> bool {
            true
        }
        fn set_stream_volume(&mut self, _volume: i8) {}
        fn write_audio_frame(&mut self, _packet: &AudioPacket) -> WriteStatus {
            WriteStatus::WriteOk
        }
        fn poll_writable(&self) -> bool {
            true
        }
        fn state(&self) -> SideState {
            self.state
        }
        fn set_state(&mut self, s: SideState) {
            self.state = s;
        }
        fn props(&self) -> &AshaProps {
            &self.props
        }
    }

    /// The hold WINDOW for the given sides' props and policy, as a
    /// duration (None = no hold). The integrations must not touch
    /// `DeviceInner` (private); this is the whole surface they need.
    pub fn hold_window_for(
        props: &[HoldProps],
        policy: crate::config::RenderDelayHold,
    ) -> Option<std::time::Duration> {
        let inner = device_inner_with_sides(props, policy);
        render_delay_hold_window(&inner)
            .map(|deadline| deadline.saturating_duration_since(std::time::Instant::now()))
    }

    /// A `DeviceInner` with `sides.len()` sides reporting the given
    /// props, the given render-delay hold policy attached as the
    /// shared config, and every other field at its default.
    fn device_inner_with_sides(
        props: &[HoldProps],
        policy: crate::config::RenderDelayHold,
    ) -> DeviceInner {
        let config = SinkConfig {
            render_delay_hold: policy,
            ..SinkConfig::default()
        };
        let mut inner = DeviceInner {
            state: AudioState::Stopped,
            stream_generation: 0,
            sides: props
                .iter()
                .enumerate()
                .map(|(i, p)| SideEntry {
                    path: format!("/side{i}"),
                    transport: Box::new(HoldTransport {
                        props: AshaProps {
                            render_delay: p.render_delay,
                            ..AshaProps::default()
                        },
                        state: SideState::Stopped,
                    }),
                    pending: None,
                    rejected_starts: 0,
                    start_epoch: 0,
                    verified_socket_generation: 0,
                })
                .collect(),
            encoder_left: Encoder::new(EncoderRate::RATE_64000),
            encoder_right: Encoder::new(EncoderRate::RATE_64000),
            audio_seq: 0,
            deferred: Vec::new(),
            due_stop_completions: Vec::new(),
            audio_hold_until: None,
            volume_left: -64,
            volume_right: -64,
            config: Some(Arc::new(Mutex::new(config))),
        };
        inner.audio_hold_until = None;
        inner
    }
}
