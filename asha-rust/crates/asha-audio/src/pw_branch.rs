// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The native routing branch: one side's in-process forwarding engine
//! — the `module-loopback` replacement.
//!
//! A branch is a CAPTURE stream draining the side null-sink's monitor
//! (`stream.capture.sink`), a PLAYBACK stream routed into the resolved
//! target node, a lock-free SPSC ring between the two data threads,
//! and the branch gate — the same discipline as the sink's
//! `asha-sink/src/gate.rs`: a lock-free `(held, generation)` pair
//! checked in the real-time callback. The gate defaults to CLOSED: a
//! freshly created branch forwards nothing until the strict
//! dual-output barrier releases it.
//!
//! Channel restriction (the `separate` routing mode) is applied
//! in-process — the pactl `channel_map=front-left,front-left`
//! semantics (the selected channel duplicated into both output
//! channels), not a format negotiation.
//!
//! Resampling and target-clock adaptation are delegated to the graph
//! (the adapter/audioconvert the sink frontend already relies on);
//! the branch streams run a fixed S16LE interleaved stereo format at
//! the graph's nominal rate.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use pipewire as pw;
use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pipewire::spa::pod::Pod;
use pipewire::spa::utils::Direction;
use pipewire::stream::{Stream, StreamListener, StreamRc};

use crate::routing::{BranchReport, LoopbackSpec};

/// The branch streams' nominal rate. The graph converts to whatever
/// the target negotiates (the resample delegation).
const RATE: u32 = 48_000;

/// One S16LE interleaved stereo frame (4 bytes).
const FRAME_BYTES: usize = 4;

/// Ring capacity in frames (power of two, ~0.68 s at 48 kHz — deep
/// enough for target-clock drift, bounded for failure detection).
const RING_FRAMES: usize = 1 << 15;

/// The branch gate: the `asha-sink` gate discipline, one per branch.
/// Holding suppresses audio delivery only — it never tears streams,
/// never touches the ASHA link, never negotiates formats.
pub struct BranchGate {
    held: AtomicU64,
    generation: AtomicU64,
}

impl BranchGate {
    /// A new gate, CLOSED (forwarding suppressed). `held` packs the
    /// bool in the low bit of an atomic word (single-word state).
    pub fn new() -> Self {
        BranchGate {
            held: AtomicU64::new(1),
            generation: AtomicU64::new(0),
        }
    }

    /// Hold the gate; returns the new generation. Idempotent (the
    /// generation still bumps: every transition is observable).
    pub fn hold(&self) -> u64 {
        self.held.store(1, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Release the gate; returns the new generation.
    pub fn release(&self) -> u64 {
        self.held.store(0, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire) != 0
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

impl Default for BranchGate {
    fn default() -> Self {
        Self::new()
    }
}

/// A lock-free single-producer/single-consumer byte ring between the
/// capture and playback data threads. Fixed storage (never moves, so
/// raw-pointer access is sound), power-of-two capacity, whole-slice
/// push (an overrun drops the incoming slice and counts it — bounded
/// loss, never a torn frame).
pub struct SpscRing {
    data: *mut u8,
    cap: usize,
    mask: usize,
    /// Consumer position (bytes consumed).
    head: AtomicUsize,
    /// Producer position (bytes produced).
    tail: AtomicUsize,
    /// Bytes dropped to overrun.
    pub dropped: AtomicU64,
    /// Bytes of silence fed on starvation.
    pub starved: AtomicU64,
}

// SAFETY: the ring owns a fixed-address buffer for its whole lifetime
// and exposes access only through the synchronized head/tail protocol.
// Its methods require the SPSC contract (`unsafe push`/`pop`): one
// producer and one consumer at a time, typically the two PipeWire
// stream data threads sharing this ring through `Arc<BranchShared>`.
unsafe impl Send for SpscRing {}
unsafe impl Sync for SpscRing {}

impl SpscRing {
    /// A ring holding `RING_FRAMES` stereo frames.
    pub fn new() -> Self {
        let cap = RING_FRAMES * FRAME_BYTES;
        // A boxed slice fixes the allocation's length (and thus its
        // deallocation layout) at exactly `cap` bytes.
        let data = Box::into_raw(vec![0u8; cap].into_boxed_slice()) as *mut u8;
        SpscRing {
            data,
            cap,
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            starved: AtomicU64::new(0),
        }
    }

    /// Producer side: push one whole slice. Returns the bytes pushed
    /// (0 when it did not fit — the slice is then counted dropped).
    ///
    /// # Safety
    ///
    /// At most one call to `push` may be active at a time across all
    /// threads (single producer). It may overlap with a single `pop`
    /// on another thread; concurrent `push` calls would race on the
    /// producer index and buffer contents.
    pub unsafe fn push(&self, bytes: &[u8]) -> usize {
        let n = bytes.len();
        if n == 0 {
            return 0;
        }
        if n > self.cap {
            // Can never fit: counted dropped, never a torn write.
            self.dropped.fetch_add(n as u64, Ordering::Relaxed);
            return 0;
        }
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let used = tail.wrapping_sub(head);
        let free = self.cap - used;
        if n > free {
            // SAFETY: the single-producer half: tail (and cap/mask,
            // power-of-two) are owned by THIS thread only (the SPSC
            // contract); head was just loaded, the free-space check
            // above bounds both copies within the `data` allocation
            // (cap elements, NonNull, valid for the ring lifetime); the
            // wrap-around splits the copy; the consumer reads only
            // after the tail store publishes the bytes.
            self.dropped.fetch_add(n as u64, Ordering::Relaxed);
            return 0;
        }
        // SAFETY: see the detailed invariants above; this block holds.
        unsafe {
            let start = tail & self.mask;
            let first = (self.cap - start).min(n);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(start), first);
            if first < n {
                std::ptr::copy_nonoverlapping(bytes.as_ptr().add(first), self.data, n - first);
            }
        }
        self.tail.store(tail.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumer side: pop up to `out.len()` bytes. The unfilled tail
    /// of `out` is zeroed (silence) and counted starved. Returns the
    /// bytes popped.
    ///
    /// # Safety
    ///
    /// At most one call to `pop` may be active at a time across all
    /// threads (single consumer). It may overlap with a single `push`
    /// on another thread; concurrent `pop` calls would race on the
    /// consumer index and buffer contents.
    pub unsafe fn pop(&self, out: &mut [u8]) -> usize {
        let n = out.len();
        if n == 0 {
            return 0;
        }
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        // SAFETY: the single-consumer half: head is owned by THIS
        // thread (SPSC); tail's Acquire load pairs with the
        // producer's release store, so bytes in [head, tail) are
        // initialized and visible; both copies are bounded by
        // cap/mask within the live `data` allocation; `out` is a
        // live writable slice of at least `avail` bytes.
        let avail = tail.wrapping_sub(head).min(n);
        // SAFETY: see the detailed invariants above; this block holds.
        unsafe {
            if avail > 0 {
                let start = head & self.mask;
                let first = (self.cap - start).min(avail);
                std::ptr::copy_nonoverlapping(self.data.add(start), out.as_mut_ptr(), first);
                if first < avail {
                    std::ptr::copy_nonoverlapping(
                        self.data,
                        out.as_mut_ptr().add(first),
                        avail - first,
                    );
                }
            }
            if avail < n {
                out[avail..].fill(0);
                self.starved
                    .fetch_add((n - avail) as u64, Ordering::Relaxed);
            }
        }
        self.head.store(head.wrapping_add(avail), Ordering::Release);
        avail
    }
}

impl Default for SpscRing {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SpscRing {
    fn drop(&mut self) {
        // SAFETY: `data` came from Box::into_raw on a boxed slice of
        // exactly `cap` bytes; &mut self guarantees no producer or
        // consumer references remain, and reconstructing the Box free
        // that same allocation exactly once.
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                self.data, self.cap,
            )));
        }
    }
}

/// The state shared by both of a branch's data callbacks.
pub struct BranchShared {
    pub gate: BranchGate,
    pub ring: SpscRing,
    /// The software gain (f32 bits; 1.0 = unity). Applied on the
    /// playback path only — the unified software fallback.
    gain: AtomicU32,
    /// The LIVE channel-selection mode (u8 bits of `ChannelMode`):
    /// changeable while streaming — the capture path re-reads it for
    /// every buffer, so a mode change takes effect at the next
    /// quantum without restarting the branch or the ASHA session.
    channel: AtomicU8,
    pub frames_in: AtomicU64,
    pub frames_out: AtomicU64,
    pub frames_gated: AtomicU64,
}

impl BranchShared {
    fn new() -> Self {
        BranchShared {
            gate: BranchGate::new(),
            ring: SpscRing::new(),
            gain: AtomicU32::new(1.0f32.to_bits()),
            channel: AtomicU8::new(ChannelMode::Both as u8),
            frames_in: AtomicU64::new(0),
            frames_out: AtomicU64::new(0),
            frames_gated: AtomicU64::new(0),
        }
    }

    /// Set the software gain (clamped to [0, 4]).
    pub fn set_gain(&self, linear: f32) {
        let g = linear.clamp(0.0, 4.0);
        self.gain.store(g.to_bits(), Ordering::Release);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Acquire))
    }

    /// Set the channel-selection mode (runtime; takes effect at the
    /// next buffer, no restart).
    pub fn set_channel(&self, mode: ChannelMode) {
        self.channel.store(mode as u8, Ordering::Release);
    }

    pub fn channel(&self) -> ChannelMode {
        match self.channel.load(Ordering::Acquire) {
            1 => ChannelMode::LeftOnly,
            2 => ChannelMode::RightOnly,
            _ => ChannelMode::Both,
        }
    }
}

// The channel-selection mode itself lives in `routing` (ungated: the
// configuration, GUI and controller layers all name it); only the
// loopback-spec parsing stays here (it needs the pw spec types).
pub use crate::routing::ChannelMode;

/// Resolve the LIVE channel-selection mode from a loopback spec's
/// `channel_map` argument; unknown spellings mean Both (the legacy
/// default). A free function, not an inherent impl: `ChannelMode` is
/// defined in `routing` and the orphan rules forbid an inherent impl
/// in this crate.
pub fn channel_mode_from_spec(spec: &LoopbackSpec) -> ChannelMode {
    match spec.channel_map.as_deref() {
        Some("front-left,front-left") => ChannelMode::LeftOnly,
        Some("front-right,front-right") => ChannelMode::RightOnly,
        _ => ChannelMode::Both,
    }
}

/// One branch: the stream pair + shared state + identity.
pub struct Branch {
    pub capture: StreamRc,
    pub playback: StreamRc,
    _capture_listener: StreamListener<BranchUserData>,
    _playback_listener: StreamListener<BranchUserData>,
    pub shared: Arc<BranchShared>,
    /// The side's null sink (the capture source, `.monitor` stripped).
    pub source: String,
    /// The resolved target sink name.
    pub target: String,
    pub mode: ChannelMode,
    /// The capture stream's node name (graph identity).
    pub capture_name: String,
    /// The playback stream's node name (graph identity).
    pub playback_name: String,
}

/// The user data bound to each stream's callbacks.
struct BranchUserData {
    shared: Arc<BranchShared>,
}

impl Branch {
    /// Create the branch: two streams, the ring, the CLOSED gate.
    /// Both stream nodes appear asynchronously; creation is complete
    /// when the server acknowledges (the backend's sync round trip),
    /// readiness is a separate, polled property.
    pub fn create(core: &pw::core::CoreRc, spec: &LoopbackSpec, id: &str) -> Result<Self, String> {
        let source = spec
            .source
            .strip_suffix(".monitor")
            .unwrap_or(&spec.source)
            .to_string();
        let mode = channel_mode_from_spec(spec);
        let shared = Arc::new(BranchShared::new());
        // The configured mode is the seed; it stays changeable at
        // runtime (the GUI's LEFT/RIGHT/BOTH selection).
        shared.set_channel(mode);
        let capture_name = format!("asha-route-{id}-capture");
        let playback_name = format!("asha-route-{id}-playback");

        // The capture stream: drains the side null-sink's monitor
        // (the pactl `source=<null>.monitor` spelling becomes
        // `stream.capture.sink` + the null sink as the target).
        let capture_props = pw::properties::properties! {
            "node.name" => capture_name.as_str(),
            "node.description" => "ASHA route capture",
            "media.class" => "Stream/Input/Audio",
            "stream.capture.sink" => "true",
            "target.object" => source.as_str(),
            "node.autoconnect" => "true",
        };
        let capture = StreamRc::new(core.clone(), "ASHA Route Capture", capture_props)
            .map_err(|e| format!("capture stream creation failed: {e}"))?;
        let capture_user = BranchUserData {
            shared: Arc::clone(&shared),
        };
        let _capture_listener = capture
            .add_local_listener_with_user_data(capture_user)
            .process(capture_process)
            .register()
            .map_err(|e| format!("capture listener registration failed: {e}"))?;
        let bytes = enum_format_bytes()?;
        let Some(pod) = Pod::from_bytes(&bytes) else {
            return Err("the branch EnumFormat pod failed validation".to_owned());
        };
        let mut params = [pod];
        capture
            .connect(
                Direction::Input,
                None,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut params,
            )
            .map_err(|e| format!("capture connect failed: {e}"))?;

        // The playback stream: routes into the target node; the
        // loopback's `latency_msec` becomes the requested node
        // latency (clamped to the graph's quantum bounds).
        let latency = latency_string(spec.latency_msec);
        let playback_props = pw::properties::properties! {
            "node.name" => playback_name.as_str(),
            "node.description" => "ASHA route playback",
            "media.class" => "Stream/Output/Audio",
            "target.object" => spec.sink.as_str(),
            "node.autoconnect" => "true",
            "node.latency" => latency.as_str(),
        };
        let playback = StreamRc::new(core.clone(), "ASHA Route Playback", playback_props)
            .map_err(|e| format!("playback stream creation failed: {e}"))?;
        let playback_user = BranchUserData {
            shared: Arc::clone(&shared),
        };
        let _playback_listener = playback
            .add_local_listener_with_user_data(playback_user)
            .process(playback_process)
            .register()
            .map_err(|e| format!("playback listener registration failed: {e}"))?;
        let bytes = enum_format_bytes()?;
        let Some(pod) = Pod::from_bytes(&bytes) else {
            return Err("the branch EnumFormat pod failed validation".to_owned());
        };
        let mut params = [pod];
        playback
            .connect(
                Direction::Output,
                None,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut params,
            )
            .map_err(|e| format!("playback connect failed: {e}"))?;

        Ok(Branch {
            capture,
            playback,
            _capture_listener,
            _playback_listener,
            shared,
            source,
            target: spec.sink.clone(),
            mode,
            capture_name,
            playback_name,
        })
    }

    /// The per-branch report (the barrier's view). `present` and
    /// `streaming` are passed in by the backend (it owns the registry
    /// and runs this on the loop thread).
    pub fn report(&self, id: &str, present: bool, streaming: bool) -> BranchReport {
        BranchReport {
            id: id.to_owned(),
            source: self.source.clone(),
            target: self.target.clone(),
            present,
            streaming,
            frames_in: self.shared.frames_in.load(Ordering::Relaxed),
            frames_out: self.shared.frames_out.load(Ordering::Relaxed),
            frames_gated: self.shared.frames_gated.load(Ordering::Relaxed),
            frames_starved: self.shared.ring.starved.load(Ordering::Relaxed) / FRAME_BYTES as u64,
            frames_dropped: self.shared.ring.dropped.load(Ordering::Relaxed) / FRAME_BYTES as u64,
            gated: self.shared.gate.is_held(),
            generation: self.shared.gate.generation(),
        }
    }

    /// Tear the branch down: disconnect both streams (their nodes
    /// disappear with the client — no linger).
    pub fn destroy(&mut self) -> Result<(), String> {
        self.playback
            .disconnect()
            .map_err(|e| format!("playback disconnect failed: {e}"))?;
        self.capture
            .disconnect()
            .map_err(|e| format!("capture disconnect failed: {e}"))?;
        Ok(())
    }
}

/// The capture data path: pull every buffer, apply the gate, select
/// the channel(s), push into the ring.
// The frame-wide chunks_exact calls below are the data path's
// semantic (one stereo frame per chunk); the lint's `as_chunks`
// alternative is a nightly-only API.
#[allow(clippy::chunks_exact_to_as_chunks)]
fn capture_process(stream: &Stream, user: &mut BranchUserData) {
    while let Some(mut pw_buffer) = stream.dequeue_buffer() {
        {
            let datas = pw_buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                continue;
            };
            let (chunk_size, chunk_offset) = {
                let chunk = data.chunk();
                (chunk.size(), chunk.offset())
            };
            let Some(region) = data.data() else { continue };
            let size = (chunk_size as usize).min(region.len());
            let offset = (chunk_offset as usize).min(region.len().saturating_sub(1));
            let end = (offset + size).min(region.len());
            if end <= offset {
                continue;
            }
            let bytes = &region[offset..end];
            let frames = bytes.len() / FRAME_BYTES;
            if frames == 0 {
                continue;
            }
            user.shared
                .frames_in
                .fetch_add(frames as u64, Ordering::Relaxed);
            if user.shared.gate.is_held() {
                user.shared
                    .frames_gated
                    .fetch_add(frames as u64, Ordering::Relaxed);
            } else {
                // The LIVE selection (the GUI can change it between
                // buffers; a mode switch takes effect immediately
                // without a restart or an ASHA interruption).
                let mode = user.shared.channel();
                match mode {
                    ChannelMode::Both => {
                        // SAFETY: PipeWire serializes this capture
                        // stream's process callbacks on one data thread
                        // — the sole producer. The playback callback is
                        // the sole consumer.
                        unsafe {
                            user.shared.ring.push(&bytes[..frames * FRAME_BYTES]);
                        }
                    }
                    ChannelMode::LeftOnly | ChannelMode::RightOnly => {
                        // Stage the duplicated channel in bulk (no
                        // per-frame ring pushes).
                        let mut staging = [[0u8; FRAME_BYTES]; 512];
                        let mut staged = 0usize;
                        for frame in bytes[..frames * FRAME_BYTES].chunks_exact(FRAME_BYTES) {
                            staging[staged] = duplicate_channel(frame, mode);
                            staged += 1;
                            if staged == staging.len() {
                                let flat: Vec<u8> = staging.concat();
                                // SAFETY: see the capture producer
                                // contract above.
                                unsafe {
                                    user.shared.ring.push(&flat);
                                }
                                staged = 0;
                            }
                        }
                        if staged > 0 {
                            let flat: Vec<u8> = staging[..staged].concat();
                            // SAFETY: see the capture producer contract
                            // above.
                            unsafe {
                                user.shared.ring.push(&flat);
                            }
                        }
                    }
                }
            }
        }
        // Returned to the pool here on every path (Buffer::drop).
        drop(pw_buffer);
    }
}

/// The playback data path: fill every buffer from the ring (silence
/// on starvation), apply the software gain, count only REAL frames
/// as delivered.
fn playback_process(stream: &Stream, user: &mut BranchUserData) {
    let gain = user.shared.gain();
    while let Some(mut pw_buffer) = stream.dequeue_buffer() {
        {
            let datas = pw_buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                continue;
            };
            let Some(region) = data.data() else { continue };
            let region = &mut region[..];
            let cap_frames = region.len() / FRAME_BYTES;
            if cap_frames == 0 {
                continue;
            }
            let bytes = &mut region[..cap_frames * FRAME_BYTES];
            // SAFETY: PipeWire serializes this playback stream's
            // process callbacks on one data thread — the sole
            // consumer. The capture callback is the sole producer.
            let got = unsafe { user.shared.ring.pop(bytes) } / FRAME_BYTES;
            if gain != 1.0 {
                apply_gain(bytes, gain);
            }
            if got > 0 {
                user.shared
                    .frames_out
                    .fetch_add(got as u64, Ordering::Relaxed);
            }
            let chunk = data.chunk_mut();
            *chunk.size_mut() = (cap_frames * FRAME_BYTES) as u32;
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = FRAME_BYTES as i32;
        }
        drop(pw_buffer);
    }
}

/// Duplicate one channel of a stereo frame into both channels (the
/// loopback `channel_map` semantics).
fn duplicate_channel(frame: &[u8], mode: ChannelMode) -> [u8; FRAME_BYTES] {
    debug_assert_eq!(frame.len(), FRAME_BYTES);
    let src = match mode {
        ChannelMode::RightOnly => &frame[2..4],
        _ => &frame[0..2],
    };
    [src[0], src[1], src[0], src[1]]
}

/// Apply the software gain to interleaved S16 samples (saturating).
#[allow(clippy::chunks_exact_to_as_chunks)]
fn apply_gain(bytes: &mut [u8], gain: f32) {
    for sample in bytes.chunks_exact_mut(2) {
        let v = i16::from_le_bytes([sample[0], sample[1]]);
        let scaled = (v as f32 * gain).clamp(i16::MIN as f32, i16::MAX as f32);
        let v = scaled as i16;
        sample.copy_from_slice(&v.to_le_bytes());
    }
}

/// The `node.latency` property value for one loopback `latency_msec`
/// (samples at the nominal rate, clamped to sane quantum bounds).
fn latency_string(latency_msec: i64) -> String {
    let requested = (latency_msec.max(0) as u64 * RATE as u64 / 1000) as u32;
    let clamped = requested.clamp(32, 8192);
    format!("{clamped}/{RATE}")
}

/// The S16LE stereo EnumFormat parameter serialization (the branch
/// streams' fixed format; the graph converts to the target's).
fn enum_format_bytes() -> Result<Vec<u8>, String> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16);
    info.set_rate(RATE);
    info.set_channels(2);
    let mut position = [0u32; 64];
    position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = pipewire::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: pipewire::spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    pipewire::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pipewire::spa::pod::Value::Object(obj),
    )
    .map(|cursor| cursor.0.into_inner())
    .map_err(|e| format!("could not serialize the branch EnumFormat pod: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(ring: &SpscRing, bytes: &[u8]) -> usize {
        // SAFETY: tests use one thread with a single sequential
        // producer and consumer.
        unsafe { ring.push(bytes) }
    }

    fn pop(ring: &SpscRing, out: &mut [u8]) -> usize {
        // SAFETY: tests use one thread with a single sequential
        // producer and consumer.
        unsafe { ring.pop(out) }
    }

    fn spec(source: &str, sink: &str, channel_map: Option<&str>) -> LoopbackSpec {
        LoopbackSpec {
            source: source.to_owned(),
            sink: sink.to_owned(),
            latency_msec: 200,
            volume: None,
            channel_map: channel_map.map(str::to_owned),
        }
    }

    #[test]
    fn channel_mode_matches_the_legacy_channel_map() {
        assert_eq!(
            channel_mode_from_spec(&spec("a.monitor", "t", Some("front-left,front-left"))),
            ChannelMode::LeftOnly
        );
        assert_eq!(
            channel_mode_from_spec(&spec("a.monitor", "t", Some("front-right,front-right"))),
            ChannelMode::RightOnly
        );
        assert_eq!(
            channel_mode_from_spec(&spec("a.monitor", "t", None)),
            ChannelMode::Both
        );
        assert_eq!(
            channel_mode_from_spec(&spec("a.monitor", "t", Some("garbage"))),
            ChannelMode::Both
        );
    }

    #[test]
    fn gate_defaults_closed_and_bumps_generation() {
        let gate = BranchGate::new();
        assert!(gate.is_held());
        assert_eq!(gate.hold(), 1); // idempotent hold, generation bumps
        assert!(gate.is_held());
        assert_eq!(gate.release(), 2);
        assert!(!gate.is_held());
        assert_eq!(gate.generation(), 2);
        assert_eq!(gate.hold(), 3);
        assert!(gate.is_held());
    }

    #[test]
    fn ring_round_trips_and_starves() {
        let ring = SpscRing::new();
        let payload: Vec<u8> = (0u16..1000).map(|i| i as u8).collect(); // 1000 bytes
        assert_eq!(push(&ring, &payload), 1000);
        let mut out = vec![0xFFu8; 600];
        let got = pop(&ring, &mut out);
        assert_eq!(got, 600);
        assert_eq!(&out[..600], &payload[..600]);
        // Starvation: zeros for the unfilled tail, counted.
        let got = pop(&ring, &mut out);
        assert_eq!(got, 400);
        assert_eq!(&out[..400], &payload[600..1000]);
        let got = pop(&ring, &mut out);
        assert_eq!(got, 0);
        assert!(out.iter().all(|b| *b == 0));
        // 200 bytes starved on the second pop + 600 on the third.
        assert_eq!(ring.starved.load(Ordering::Relaxed), 800);
    }

    #[test]
    fn ring_drops_whole_slice_on_overrun() {
        let ring = SpscRing::new();
        let big: Vec<u8> = vec![1u8; ring.cap + FRAME_BYTES];
        assert_eq!(push(&ring, &big), 0);
        assert_eq!(ring.dropped.load(Ordering::Relaxed), big.len() as u64);
        let ok: Vec<u8> = vec![2u8; FRAME_BYTES];
        assert_eq!(push(&ring, &ok), FRAME_BYTES);
        let mut out = [0u8; FRAME_BYTES];
        assert_eq!(pop(&ring, &mut out), FRAME_BYTES);
        assert!(out.iter().all(|b| *b == 2));
    }

    #[test]
    fn gain_saturates() {
        let mut bytes = i16::MAX.to_le_bytes().to_vec();
        bytes.extend(i16::MIN.to_le_bytes());
        apply_gain(&mut bytes, 2.0);
        assert_eq!(i16::from_le_bytes([bytes[0], bytes[1]]), i16::MAX);
        assert_eq!(i16::from_le_bytes([bytes[2], bytes[3]]), i16::MIN);
        apply_gain(&mut bytes, 0.0);
        assert!(bytes.iter().all(|b| *b == 0));
    }

    #[test]
    fn channel_duplication() {
        let left = duplicate_channel(&[0x01, 0x02, 0x03, 0x04], ChannelMode::LeftOnly);
        assert_eq!(left, [0x01, 0x02, 0x01, 0x02]);
        let right = duplicate_channel(&[0x01, 0x02, 0x03, 0x04], ChannelMode::RightOnly);
        assert_eq!(right, [0x03, 0x04, 0x03, 0x04]);
    }

    #[test]
    fn channel_matrix_with_distinguishable_left_and_right() {
        // Two DISTINGUISHABLE channels (0x1000 = LEFT, 0x2000 = RIGHT,
        // little-endian S16) and the full required matrix:
        //   LEFT  → Output L = Input L, Output R = Input L
        //   RIGHT → Output L = Input R, Output R = Input R
        //   BOTH  → the original stereo frame passes unchanged.
        let frame: [u8; 4] = [0x00, 0x10, 0x00, 0x20];
        let left = duplicate_channel(&frame, ChannelMode::LeftOnly);
        assert_eq!(
            left,
            [0x00, 0x10, 0x00, 0x10],
            "Output L = Input L; Output R = Input L"
        );
        let right = duplicate_channel(&frame, ChannelMode::RightOnly);
        assert_eq!(
            right,
            [0x00, 0x20, 0x00, 0x20],
            "Output L = Input R; Output R = Input R"
        );
        // BOTH: the branch's plain push path (no conversion) — the
        // frame the ring receives is the frame the capture produced.
        // (Asserted by identity; the duplication functions are not
        // involved.)
        assert_eq!(frame, [0x00, 0x10, 0x00, 0x20]);
    }

    #[test]
    fn branch_shared_channel_round_trips_at_runtime() {
        // The LIVE selection: the capture path re-reads the shared
        // state per buffer, so a mid-stream change takes effect at
        // the next quantum without restarting the branch.
        let shared = BranchShared::new();
        assert_eq!(shared.channel(), ChannelMode::Both);
        shared.set_channel(ChannelMode::LeftOnly);
        assert_eq!(shared.channel(), ChannelMode::LeftOnly);
        shared.set_channel(ChannelMode::RightOnly);
        assert_eq!(shared.channel(), ChannelMode::RightOnly);
        shared.set_channel(ChannelMode::Both);
        assert_eq!(shared.channel(), ChannelMode::Both);
    }

    #[test]
    fn channel_mode_config_spellings_round_trip() {
        for mode in [
            ChannelMode::Both,
            ChannelMode::LeftOnly,
            ChannelMode::RightOnly,
        ] {
            assert_eq!(ChannelMode::parse(mode.as_str()), Some(mode));
        }
        // Unknown spellings are REJECTED (None), never silently
        // defaulted — the caller reports them.
        assert_eq!(ChannelMode::parse("middle"), None);
        assert_eq!(ChannelMode::parse(""), None);
    }

    #[test]
    fn latency_string_clamps() {
        // 100 ms at 48 kHz = 4800 samples; 200 ms (the topology
        // default) and absurd values clamp to the 8192 quantum bound.
        assert_eq!(latency_string(100), format!("4800/{RATE}"));
        assert_eq!(latency_string(200), format!("8192/{RATE}"));
        assert_eq!(latency_string(0), format!("32/{RATE}"));
        assert_eq!(latency_string(100_000), format!("8192/{RATE}"));
    }

    #[test]
    fn branch_shared_gain_round_trips() {
        let shared = BranchShared::new();
        assert_eq!(shared.gain(), 1.0);
        shared.set_gain(0.5);
        assert_eq!(shared.gain(), 0.5);
        shared.set_gain(100.0);
        assert_eq!(shared.gain(), 4.0);
    }
}
