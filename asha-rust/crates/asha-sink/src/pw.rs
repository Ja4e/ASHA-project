// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The native PipeWire audio frontend — the replacement for
//! The C++ `pw/Thread.cxx` + `pw/Stream.cxx` wrappers.
//!
//! # What it preserves from the C++ implementation
//!
//! * **Thread model** (`pw/Thread.cxx`): one dedicated loop thread owns
//!   every PipeWire object (the bindings' objects are not `Send`);
//!   other threads send [`Cmd`]s through a PipeWire channel — the same
//!   serialization the C++ achieved with `pw_thread_loop`'s lock.
//! * **Virtual sink identity** (`pw/Stream.cxx`): the node is created
//!   with `node.name`, `node.description`, `node.virtual=false` and
//!   `media.class=Audio/Sink`, named `"ASHA Device"`, one stream per
//!   hi-sync-id device (`asha_<id>` + the side's name as alias).
//! * **Format**: SPA_AUDIO_FORMAT_S16P, 2 channels FL/FR, 16000 Hz,
//!   one EnumFormat parameter, `AUTOCONNECT | MAP_BUFFERS |
//!   rT_PROCESS` (the callback runs on PipeWire's data thread, exactly
//!   like the C++ `process` event).
//! * **Buffer lifecycle** (`Stream::Process`): dequeue → validate both
//!   planes (`n_datas >= 2`, equal byte sizes, else the frame is
//!   dROPPED, never a partial copy) → clamp offset/size to the mapped
//!   region → deinterleave into fixed 320-sample packets → feed the
//!   [`buffer::Buffer`] (`next_buffer`/`send_buffer`, or drop when no
//!   slot) → the PipeWire buffer returns to the pool on drop
//!   (`pw_stream_queue_buffer`; the bindings' `Buffer::drop`).
//! * **State events**: `STREAMING` → `stream_start` (and the partial
//!   packet accumulator resets, like `m_samples_used = 0`), `PAUSED` →
//!   `stream_stop`; connect/disconnect are no-ops in the sink wiring
//!   (the C++ left them commented out).
//! * **Shutdown**: streams are destroyed on the loop thread (the C++
//!   destructor took the thread-loop lock before `pw_stream_destroy`),
//!   then the loop quits and the thread joins — no PipeWire resource
//!   outlives [`PwRuntime::shutdown`].
//!
//! # Real-time notes
//!
//! The process callback performs no allocation on the steady-state
//! Path (the accumulator lives in the stream's user data; the only
//! Lock is the buffer slot mutex — the same serialization point the
//! C++ had) and never blocks on PipeWire: dequeue returns `None` when
//! Starved, so the loop simply ends, like the C++ `while`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pipewire as pw;
use pipewire::spa::buffer::Data;
use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pipewire::spa::param::ParamType;
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Pod, Value};
use pipewire::spa::utils::{Direction, SpaTypes};
use pipewire::stream::{StreamListener, StreamRc, StreamState};

use crate::audio::{RawS16, SAMPLE_COUNT};
use crate::buffer::Buffer;
use crate::config::SilencePolicy;

/// Observable per-stream counters. Updated with relaxed
/// Atomics on the PipeWire data thread (no allocation, no lock), read
/// By tests and diagnostics. They make the buffer lifecycle
/// *measurable*: `buffers_dequeued == buffers_released` once a stream
/// Is idle proves every PipeWire buffer went back to the pool.
#[derive(Debug, Default)]
pub struct StreamCounters {
    /// `process` callbacks run.
    pub process_calls: AtomicU64,
    /// PipeWire buffers taken from the stream (`pw_stream_dequeue_buffer`).
    pub buffers_dequeued: AtomicU64,
    /// PipeWire buffers handed back (`pw_stream_queue_buffer`).
    pub buffers_released: AtomicU64,
    /// Frames dropped: fewer than two planes.
    pub frames_dropped_planes: AtomicU64,
    /// Frames dropped: unequal / unusable plane sizes.
    pub frames_dropped_size: AtomicU64,
    /// Samples per channel accepted from PipeWire.
    pub samples_received: AtomicU64,
    /// Full 320-sample packets handed to the sink buffer.
    pub packets_delivered: AtomicU64,
    /// Full packets dropped because the buffer offered no slot.
    pub packets_dropped_no_slot: AtomicU64,
    /// `STREAMING` transitions (stream_start).
    pub stream_starts: AtomicU64,
    /// `PAUSED` transitions (stream_stop).
    pub stream_stops: AtomicU64,
    /// Total wall time spent inside `process` callbacks (ns). Two
    /// `Instant::now` per callback (~tens of ns against a cycle of
    /// Milliseconds); makes the real-time cost MEASURABLE in production.
    pub process_ns_total: AtomicU64,
    /// Longest single `process` callback (ns).
    pub process_ns_max: AtomicU64,
}

impl StreamCounters {
    fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Plain-value snapshot of every counter.
    pub fn snapshot(&self) -> StreamCountersSnapshot {
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed);
        StreamCountersSnapshot {
            process_calls: g(&self.process_calls),
            buffers_dequeued: g(&self.buffers_dequeued),
            buffers_released: g(&self.buffers_released),
            frames_dropped_planes: g(&self.frames_dropped_planes),
            frames_dropped_size: g(&self.frames_dropped_size),
            samples_received: g(&self.samples_received),
            packets_delivered: g(&self.packets_delivered),
            packets_dropped_no_slot: g(&self.packets_dropped_no_slot),
            stream_starts: g(&self.stream_starts),
            stream_stops: g(&self.stream_stops),
            process_ns_total: g(&self.process_ns_total),
            process_ns_max: g(&self.process_ns_max),
        }
    }
}

/// A point-in-time copy of [`StreamCounters`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamCountersSnapshot {
    pub process_calls: u64,
    pub buffers_dequeued: u64,
    pub buffers_released: u64,
    pub frames_dropped_planes: u64,
    pub frames_dropped_size: u64,
    pub samples_received: u64,
    pub packets_delivered: u64,
    pub packets_dropped_no_slot: u64,
    pub stream_starts: u64,
    pub stream_stops: u64,
    pub process_ns_total: u64,
    pub process_ns_max: u64,
}

/// The C++ `state_str`: the state name as the manager's stream parser
/// Expects it (`ERROR` for every error state).
pub fn state_name(state: &StreamState) -> &'static str {
    match state {
        StreamState::Unconnected => "UNCONNECTED",
        StreamState::Connecting => "CONNECTING",
        StreamState::Paused => "PAUSED",
        StreamState::Streaming => "STREAMING",
        StreamState::Error(_) => "ERROR",
    }
}

/// The exact C++ `printf("on_change_state old: %s new: %s %s\n",...)`
/// Line (note the two spaces before `new:` and the trailing error
/// Slot). The manager's stream-control engine treats a line containing
/// `on_change_state` and `new: PAUSED|STREAMING` as the AUTHORITATIVE
/// Stream-state transition, so this output is part of the sink's
/// Contract, not a debug aid.
pub fn format_state_change(old: &StreamState, new: &StreamState) -> String {
    let error = match new {
        StreamState::Error(message) => message.as_str(),
        _ => "",
    };
    format!(
        "on_change_state old: {}  new: {} {}",
        state_name(old),
        state_name(new),
        error
    )
}

/// Per-stream state carried in the listener's user data (the C++
/// `m_samples` / `m_samples_used` accumulator).
struct StreamUserData {
    buffer: Arc<Mutex<Box<dyn Buffer>>>,
    samples: RawS16,
    samples_used: usize,
    counters: Arc<StreamCounters>,
    /// The pause hold: the generation bumps on every PAUSED
    /// And STREAMING edge; a hold ticker whose generation no longer
    /// Matches exits without acting (superseded).
    pause_gen: Arc<std::sync::atomic::AtomicU64>,
    /// True while a hold ticker owns the pause (set at PAUSED, cleared
    /// By the ticker on either exit path). The STREAMING edge reads it
    /// To know whether the device never stopped — no ACP Start needed.
    hold_active: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the hold's silence was actually landing : the
    /// Ticker's own send outcomes for the ticker-fed algorithms; the
    /// Threaded variants track theirs in the buffer (silence_flow_ok).
    /// The resume edge combines it with the device state to decide
    /// Whether the hold survived — an out-of-band stop (the manager's
    /// Control write) kills the stream without the sink's state
    /// Machine ever seeing it.
    hold_healthy: Arc<std::sync::atomic::AtomicBool>,
    silence: SilencePolicy,
}

/// The frontend's command channel (all PipeWire objects live on the
/// Loop thread; these are the only cross-thread entry points).
pub enum Cmd {
    AddStream {
        name: String,
        alias: String,
        buffer: Arc<Mutex<Box<dyn Buffer>>>,
        counters: Arc<StreamCounters>,
        silence: SilencePolicy,
    },
    RemoveStream {
        name: String,
    },
    Shutdown,
}

/// The one PipeWire runtime (`pw::Thread`): a loop thread plus the
/// Command channel.
pub struct PwRuntime {
    sender: pw::channel::Sender<Cmd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PwRuntime {
    /// Start the loop thread. Every PipeWire object is created on it.
    pub fn start() -> Result<Self, pw::Error> {
        let (sender, receiver) = pw::channel::channel::<Cmd>();
        let thread = std::thread::Builder::new()
            .name("asha pw thread".into())
            .spawn(move || {
                let mainloop = match pw::main_loop::MainLoopRc::new(None) {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("asha-sink: PipeWire main loop failed: {e:?}");
                        return;
                    }
                };
                let context = match pw::context::ContextRc::new(&mainloop, None) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("asha-sink: PipeWire context failed: {e:?}");
                        return;
                    }
                };
                let core = match context.connect_rc(None) {
                    Ok(c) => c,
                    Err(e) => {
                        // Without a daemon the sink keeps running (the
                        // C++ sink also survives a missing server: the
                        // Stream simply never reaches STREAMING). The
                        // Channel has no source, commands are dropped.
                        eprintln!("asha-sink: PipeWire core connect failed: {e:?}");
                        return;
                    }
                };

                // The registered streams (name → stream + listener).
                // Dropping the listener unregisters it; dropping the
                // Stream destroys the pw_stream (both on this thread).
                let streams: std::cell::RefCell<
                    HashMap<String, (StreamRc, StreamListener<StreamUserData>)>,
                > = std::cell::RefCell::new(HashMap::new());

                let quit_loop = mainloop.clone();
                // The attached receiver owns the loop's event source:
                // Keep it alive for the loop's lifetime (dropping it
                // Would detach the command channel).
                let _attached = receiver.attach(mainloop.loop_(), move |cmd| {
                    let mut streams = streams.borrow_mut();
                    match cmd {
                        Cmd::AddStream {
                            name,
                            alias,
                            buffer,
                            counters,
                            silence,
                        } => {
                            if streams.contains_key(&name) {
                                return;
                            }
                            match add_stream(&core, &name, &alias, buffer, counters, silence) {
                                Ok((stream, listener)) => {
                                    streams.insert(name.clone(), (stream, listener));
                                }
                                Err(e) => {
                                    //: redact the node label and
                                    // The device name (both registered at
                                    // The device_added source in the
                                    // Binary; identity while redaction is
                                    // Off).
                                    eprintln!(
                                        "{}",
                                        asha_core::redaction::redact(&format!(
                                            "asha-sink: PipeWire stream {name} ({alias}) failed: {e:?}"
                                        ))
                                    );
                                }
                            }
                        }
                        Cmd::RemoveStream { name } => {
                            // Drop order: listener first (unregister),
                            // Then the stream (pw_stream_destroy) — the
                            // C++ destructor.
                            streams.remove(&name);
                        }
                        Cmd::Shutdown => {
                            streams.clear();
                            drop(streams);
                            quit_loop.quit();
                        }
                    }
                });

                mainloop.run();
            })
            .expect("spawn the PipeWire loop thread");
        Ok(Self {
            sender,
            thread: Some(thread),
        })
    }

    /// Register a virtual sink for one device (`asha_<hi-sync-id>`).
    /// Returns the stream's observable counters.
    pub fn add_stream(
        &self,
        name: &str,
        alias: &str,
        buffer: Arc<Mutex<Box<dyn Buffer>>>,
        silence: SilencePolicy,
    ) -> Result<Arc<StreamCounters>, Cmd> {
        let counters = Arc::new(StreamCounters::default());
        self.sender.send(Cmd::AddStream {
            name: name.to_owned(),
            alias: alias.to_owned(),
            buffer,
            silence,
            counters: Arc::clone(&counters),
        })?;
        Ok(counters)
    }

    /// Destroy one device's stream (device removal).
    pub fn remove_stream(&self, name: &str) -> Result<(), Cmd> {
        self.sender.send(Cmd::RemoveStream {
            name: name.to_owned(),
        })
    }

    /// Shut the runtime down and join the loop thread (bounded by the
    /// Loop quitting; the C++ relied on the thread-loop stop).
    pub fn shutdown(&mut self) {
        let _ = self.sender.send(Cmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Create one virtual-sink stream exactly like the C++ `pw::Stream`
/// Constructor: the property set, the format and the flags.
fn add_stream(
    core: &pw::core::CoreRc,
    name: &str,
    alias: &str,
    buffer: Arc<Mutex<Box<dyn Buffer>>>,
    counters: Arc<StreamCounters>,
    silence: SilencePolicy,
) -> Result<(StreamRc, StreamListener<StreamUserData>), pw::Error> {
    let mut props = pw::properties::PropertiesBox::new();
    props.insert(*pw::keys::NODE_NAME, name);
    props.insert(*pw::keys::NODE_DESCRIPTION, alias);
    props.insert(*pw::keys::NODE_VIRTUAL, "false");
    props.insert(*pw::keys::MEDIA_CLASS, "Audio/Sink");
    let stream = StreamRc::new(core.clone(), "ASHA Device", props)?;

    let user = StreamUserData {
        buffer,
        samples: RawS16::default(),
        samples_used: 0,
        counters,
        pause_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        hold_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        hold_healthy: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        silence,
    };

    let listener = stream
        .add_local_listener_with_user_data(user)
        .state_changed(|_stream, user, old, new| {
            // The C++ printed every transition; the manager parses it.
            println!("{}", format_state_change(&old, &new));
            // The C++ state mapping: STREAMING → start (+ accumulator
            // Reset), PAUSED → stop; UNCONNECTED/CONNECTING map to the
            // Connect/disconnect callbacks, which the sink wiring
            // Leaves as no-ops.
            match new {
                StreamState::Streaming => {
                    StreamCounters::bump(&user.counters.stream_starts);
                    // The hold bookkeeping FIRST: supersede
                    // Any running hold ticker. When the hold still
                    // Owned the pause the device never stopped — the
                    // Resume needs NO start at all (the stream never
                    // Came down; real frames simply continue in the
                    // Same ring). The is-streaming re-check under the
                    // Buffer lock closes the expiry-vs-resume race:
                    // Either the ticker's stop already landed (start
                    // It, the legacy cycle) or it never will (leave
                    // It streaming).
                    user.pause_gen.fetch_add(1, Ordering::Relaxed);
                    let held = user.hold_active.swap(false, Ordering::Relaxed);
                    if !held {
                        user.buffer.lock().unwrap().stream_start();
                    } else {
                        let mut b = user.buffer.lock().unwrap();
                        // The resume recovery: the hold may
                        // Have LOST the stream — an out-of-band stop
                        // (the manager's control write) or an aid-side
                        // Teardown stops the aid without the sink's
                        // State machine ever seeing it, so the device
                        // State alone is not enough: the silence
                        // Flow's health decides. Unhealthy or stopped
                        // → a fresh ACP Start brings the stream back
                        // (the field report: the resume
                        // Skipped the start and nothing ever streamed
                        // Again).
                        let flow_ok = if user.silence.ticker_feeds_silence {
                            user.hold_healthy.load(Ordering::Relaxed)
                        } else {
                            b.silence_flow_ok()
                        };
                        if resume_needs_start(b.is_device_streaming(), flow_ok) {
                            b.stream_start();
                        }
                    }
                    // The accumulator resets on (re)start.
                    user.samples_used = 0;
                }
                StreamState::Paused => {
                    StreamCounters::bump(&user.counters.stream_stops);
                    if !user.silence.ticker_feeds_silence {
                        // The threaded delivery thread paces its own
                        // dry-ring silence, so a PipeWire PAUSED is NOT
                        // an aid-side stop request: PipeWire 1.4 pauses
                        // the node when no producer is linked (1.0
                        // merely stopped delivering buffers — same
                        // view from the ring's side). The sides keep
                        // streaming silence, and a quick resume
                        // continues in the same ring with NO ACP
                        // Stop/Start (the pipeline test's documented
                        // contract: the algorithm ignores PAUSED by
                        // design). The pause/stop POLICY still applies
                        // to the algorithms without a delivery thread
                        // (they need the hold ticker to feed silence).
                    } else if user.silence.hold_seconds > 0.0 || user.silence.forever {
                        // The pause hold: keep the sides
                        // Streaming and let silence flow (the
                        // Threaded delivery thread's dry-ring
                        // Synthesis, or the hold ticker's zero
                        // Packets for the algorithms without a
                        // Delivery thread). The normal stop runs only
                        // When the window expires without a resume; a
                        // Quick resume never sees a single ACP
                        // Command.
                        let my_gen = user.pause_gen.fetch_add(1, Ordering::Relaxed) + 1;
                        engage_pause_hold(
                            Arc::clone(&user.buffer),
                            Arc::clone(&user.pause_gen),
                            Arc::clone(&user.hold_active),
                            Arc::clone(&user.hold_healthy),
                            my_gen,
                            user.silence,
                        );
                    } else {
                        user.buffer.lock().unwrap().stream_stop();
                    }
                }
                _ => {}
            }
        })
        .process(process)
        .register()?;

    // The EnumFormat pod (S16P, 2 channels FL/FR, 16 kHz). The pod
    // Borrows `bytes`; pw_stream_connect consumes the params during
    // The call, so `bytes` may drop afterwards (the C++ built the pod
    // In the same stack frame).
    let bytes = enum_format_bytes();
    let mut params = [Pod::from_bytes(&bytes).expect("valid EnumFormat pod")];
    stream.connect(
        Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;

    Ok((stream, listener))
}

/// The resume decision for a pause that a hold owned: a
/// Fresh ACP Start is needed when the device is not streaming OR the
/// Hold's silence stopped landing (the stream was torn down
/// Out-of-band — the sink's state machine can still say Streaming
/// While the aid consumes nothing). A healthy hold resumes with NO
/// Command at all (the smoothest path).
fn resume_needs_start(device_streaming: bool, flow_ok: bool) -> bool {
    !device_streaming || !flow_ok
}

/// The pause-hold ticker: one thread per engaged hold. Every
/// 20 ms (the packet cadence, `ASHA_PACKET_TIME_NS`):
/// * a generation mismatch means a resume (or a newer pause cycle)
///   superseded this hold — exit WITHOUT stopping (the stream never
///   came down);
/// * the expiry (unless `forever`) runs the normal pause stop — with
///   the generation re-checked UNDER the buffer lock, so a resume
///   that slipped between the check and the stop still wins the race
///   (it re-checks the device's streaming state under the same lock);
/// * otherwise one silence packet keeps the air fed for the
///   algorithms without their own delivery thread.
fn engage_pause_hold(
    buffer: Arc<Mutex<Box<dyn Buffer>>>,
    pause_gen: Arc<std::sync::atomic::AtomicU64>,
    hold_active: Arc<std::sync::atomic::AtomicBool>,
    hold_healthy: Arc<std::sync::atomic::AtomicBool>,
    my_gen: u64,
    policy: SilencePolicy,
) {
    hold_active.store(true, Ordering::Relaxed);
    hold_healthy.store(true, Ordering::Relaxed);
    let _ = std::thread::Builder::new()
        .name("asha-silence-hold".to_string())
        .spawn(move || {
            let deadline = std::time::Instant::now()
                + std::time::Duration::from_secs_f64(policy.hold_seconds.max(0.0));
            // The escalation clock: sustained silence refusal
            // (the aid stopped consuming — an out-of-band stop) ends
            // The hold by stopping the device, so the next resume
            // Sends a fresh ACP Start instead of assuming the stream
            // Survived.
            const SILENCE_STARVE_ESCALATE: std::time::Duration = std::time::Duration::from_secs(2);
            let mut failing_since: Option<std::time::Instant> = None;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
                if pause_gen.load(Ordering::Relaxed) != my_gen {
                    // Superseded: the stream never came down; nothing
                    // To do (the resume path read hold_active=true and
                    // Skipped its start — consistent; the health flag
                    // Keeps the last outcome: below the escalation
                    // Threshold it stays healthy).
                    hold_active.store(false, Ordering::Relaxed);
                    return;
                }
                if !policy.forever && std::time::Instant::now() >= deadline {
                    // The window expired without a resume: the normal
                    // Pause stop, exactly like the legacy behavior.
                    // Clear the flag and re-check the generation under
                    // The buffer lock so the expiry-vs-resume race is
                    // Decided before the stop lands.
                    hold_active.store(false, Ordering::Relaxed);
                    let mut b = buffer.lock().unwrap();
                    if pause_gen.load(Ordering::Relaxed) != my_gen {
                        return; // a resume won the race mid-stop: keep it up
                    }
                    b.stream_stop();
                    return;
                }
                // The stream can come down some other way while the
                // Hold runs (a device removal, an external stop, the
                // Sink's teardown): a hold with nothing to keep alive
                // Exits instead of ticking forever.
                if !buffer.lock().unwrap().is_device_streaming() {
                    hold_active.store(false, Ordering::Relaxed);
                    return;
                }
                if policy.ticker_feeds_silence {
                    let ok = buffer.lock().unwrap().send_silence();
                    if ok {
                        failing_since = None;
                    } else {
                        let since = failing_since.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= SILENCE_STARVE_ESCALATE {
                            // The aid stopped consuming the hold's
                            // Silence: the stream is down at the aid
                            // Even though the sink's state machine says
                            // Streaming. Re-sync the state LOCALLY and
                            // Mark the hold unhealthy so the resume
                            // Re-Starts instead of resuming into a
                            // Dead stream.: NO ACP Stop is
                            // Written — an error path never touches
                            // The wire (the aid already tore the
                            // Stream down; a Stop is traffic to a
                            // Dead link). The local stop lands the
                            // Same completed-stop end state without a
                            // Write.
                            hold_healthy.store(false, Ordering::Relaxed);
                            hold_active.store(false, Ordering::Relaxed);
                            let mut b = buffer.lock().unwrap();
                            if pause_gen.load(Ordering::Relaxed) != my_gen {
                                return; // a resume won the race
                            }
                            b.stream_stop_local();
                            return;
                        }
                    }
                }
            }
        });
}

/// The 16 kHz stereo S16P EnumFormat parameter serialization.
fn enum_format_bytes() -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16P);
    info.set_rate(16_000);
    info.set_channels(2);
    // Position[0]=FL, position[1]=FR (SPA_AUDIO_CHANNEL_FL/FR).
    let mut position = [0u32; 64];
    position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("serialize EnumFormat")
        .0
        .into_inner()
}

/// The C++ `Stream::Process`: dequeue every available buffer, validate
/// The two planes, deinterleave into 320-sample packets, feed the
/// Sink's buffer, release the PipeWire buffer.
fn process(stream: &pw::stream::Stream, user: &mut StreamUserData) {
    let started = std::time::Instant::now();
    StreamCounters::bump(&user.counters.process_calls);
    while let Some(mut pw_buffer) = stream.dequeue_buffer() {
        StreamCounters::bump(&user.counters.buffers_dequeued);
        consume_buffer(&mut pw_buffer, user);
        // Returned to the pool here (the bindings' `Buffer::drop` is
        // `pw_stream_queue_buffer`), on EVERY path: a dropped frame
        // Must never leak its buffer.
        drop(pw_buffer);
        StreamCounters::bump(&user.counters.buffers_released);
    }
    let ns = started.elapsed().as_nanos() as u64;
    user.counters
        .process_ns_total
        .fetch_add(ns, Ordering::Relaxed);
    user.counters
        .process_ns_max
        .fetch_max(ns, Ordering::Relaxed);
}

/// One PipeWire buffer's worth of the C++ `Process` body.
fn consume_buffer(pw_buffer: &mut pw::buffer::Buffer<'_>, user: &mut StreamUserData) {
    let datas = pw_buffer.datas_mut();
    if datas.len() < 2 {
        // Fewer than two planes: drop the frame (the C++ `left ==
        // Right` guard with 0/1 datas).
        StreamCounters::bump(&user.counters.frames_dropped_planes);
        return;
    }
    let left_size = datas[0].chunk().size();
    let right_size = datas[1].chunk().size();
    if left_size != right_size {
        // "Different number of samples from left and right.
        // Dropping audio frame."
        StreamCounters::bump(&user.counters.frames_dropped_size);
        return;
    }

    // Both planes, mutably, then clamp offset/size to the mapped
    // Region (the C++ mins against maxsize). NOTE (differences from
    // The C++, both deliberate fixes — see _AUDIO_CORRECTNESS):
    // The right plane uses ITS OWN chunk offset (the C++ reused the
    // Left offset), and the sample count comes from the CLAMPED size
    // (the C++ used the unclamped chunk size and could over-read).
    let (lplane, rplane) = datas.split_at_mut(1);
    let (lbytes, loffs) = plane(&mut lplane[0]);
    let (rbytes, roffs) = plane(&mut rplane[0]);
    let lsize = (left_size as usize).min(lbytes.len().saturating_sub(loffs));
    let rsize = (right_size as usize).min(rbytes.len().saturating_sub(roffs));
    if lsize != rsize || lsize % 2 != 0 {
        // "lsize was not rsize... dropping audio frame"
        StreamCounters::bump(&user.counters.frames_dropped_size);
        return;
    }

    let samples = lsize / 2;
    user.counters
        .samples_received
        .fetch_add(samples as u64, Ordering::Relaxed);
    packetize(user, lbytes, loffs, rbytes, roffs, samples);
}

/// The C++ accumulation loop: fill 320-sample packets from `samples`
/// Frames of the two planes; a partial remainder carries over to the
/// Next call (`user.samples_used`). Planar S16: i16 samples in native
/// Byte order (memcpy).
fn packetize(
    user: &mut StreamUserData,
    lbytes: &[u8],
    loffs: usize,
    rbytes: &[u8],
    roffs: usize,
    mut samples: usize,
) {
    let mut offset = 0usize;
    while samples > 0 {
        let needed = SAMPLE_COUNT - user.samples_used;
        let copy = needed.min(samples);
        copy_plane(
            &mut user.samples.l,
            user.samples_used,
            lbytes,
            loffs,
            offset,
            copy,
        );
        copy_plane(
            &mut user.samples.r,
            user.samples_used,
            rbytes,
            roffs,
            offset,
            copy,
        );
        user.samples_used += copy;
        samples -= copy;
        offset += copy;
        if user.samples_used >= SAMPLE_COUNT {
            deliver(user);
            user.samples_used = 0;
        }
    }
}

/// Copy `count` i16 samples from a plane (byte offset `offs + 2*skip`)
/// Into `dst[at..]` — the C++ `SPA_PTROFF` + `memcpy`.
fn copy_plane(dst: &mut [i16], at: usize, bytes: &[u8], offs: usize, skip: usize, count: usize) {
    let base = offs + 2 * skip;
    // Deliberately the plain bounds-checked loop: the interleaved A/B
    // Benchmark (`copy_strategy_ab_benchmark`) measured it at ~0.43
    // Ns/sample, FASTER than a `chunks_exact` rewrite (~1.0) and ~15x
    // Slower than raw memcpy (~0.03) — a ~1 us/cycle difference that is
    // Not worth `unsafe` in the real-time path.
    for (i, slot) in dst[at..at + count].iter_mut().enumerate() {
        let b0 = bytes[base + 2 * i];
        let b1 = bytes[base + 2 * i + 1];
        *slot = i16::from_ne_bytes([b0, b1]);
    }
}

/// Deliver one full packet to the sink buffer (the C++ data callback:
/// `NextBuffer` → copy → `SendBuffer`; no slot = drop).
fn deliver(user: &mut StreamUserData) {
    let mut buffer = user.buffer.lock().unwrap();
    if let Some(slot) = buffer.next_buffer() {
        slot.l.copy_from_slice(&user.samples.l);
        slot.r.copy_from_slice(&user.samples.r);
        buffer.send_buffer();
        StreamCounters::bump(&user.counters.packets_delivered);
    } else {
        StreamCounters::bump(&user.counters.packets_dropped_no_slot);
    }
}

/// The mapped plane bytes and the chunk offset (clamped to the
/// Region, like the C++ `min(chunk->offset, maxsize)`).
fn plane(data: &mut Data) -> (&[u8], usize) {
    // Copy the chunk offset first (the data borrow is mutable).
    let offset = data.chunk().offset() as usize;
    let bytes: &[u8] = match data.data() {
        Some(b) => b,
        None => &[],
    };
    let offs = offset.min(bytes.len());
    (bytes, offs)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- packetization (the part of the C++ `Stream::Process` that
    // ---- accumulates PipeWire buffers into 320-sample packets) ----

    // ---- the pause hold (engage_pause_hold) ----

    use crate::audio::RawS16;
    use crate::buffer::{Buffer, BufferNone, DeviceAudio};
    use crate::gate::ForwardingGate;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};

    /// A device double recording every start/stop/send (the pause
    /// Hold's observable effects).
    struct HoldDevice {
        starts: AtomicI32,
        stops: AtomicI32,
        ///: the LOCAL-only error-path re-syncs (no wire write).
        local_stops: AtomicI32,
        sends: AtomicI32,
        streaming: AtomicBool,
        /// The escalation switch: false makes every send
        /// Refuse (the aid stopped consuming) while the device still
        /// Reports Streaming — exactly the out-of-band-stop shape.
        send_ok: AtomicBool,
    }

    impl HoldDevice {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                starts: AtomicI32::new(0),
                stops: AtomicI32::new(0),
                local_stops: AtomicI32::new(0),
                sends: AtomicI32::new(0),
                streaming: AtomicBool::new(true),
                send_ok: AtomicBool::new(true),
            })
        }
    }

    impl DeviceAudio for HoldDevice {
        fn send_audio(&self, _samples: &RawS16, _expected_generation: u64) -> bool {
            self.sends.fetch_add(1, Ordering::Relaxed);
            self.send_ok.load(Ordering::Relaxed) && self.streaming.load(Ordering::Relaxed)
        }
        fn stream_start(&self) {
            self.starts.fetch_add(1, Ordering::Relaxed);
        }
        fn stream_stop(&self) {
            self.stops.fetch_add(1, Ordering::Relaxed);
            self.streaming.store(false, Ordering::Relaxed);
        }
        fn stream_stop_local(&self) {
            //: the error-path re-sync — LOCAL only, no wire
            // Write (the real Device lands the completed-stop state;
            // The double mirrors the streaming flip it causes).
            self.local_stops.fetch_add(1, Ordering::Relaxed);
            self.streaming.store(false, Ordering::Relaxed);
        }
        fn is_streaming(&self) -> bool {
            self.streaming.load(Ordering::Relaxed)
        }
    }

    type HoldParts = (
        Arc<Mutex<Box<dyn Buffer>>>,
        Arc<AtomicU64>,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
        Arc<HoldDevice>,
    );

    fn hold_fixture() -> HoldParts {
        let device = HoldDevice::new();
        let buffer: Box<dyn Buffer> = Box::new(BufferNone::new(
            Arc::clone(&device) as Arc<dyn DeviceAudio>,
            Arc::new(ForwardingGate::new()),
        ));
        // The generation the PAUSED arm hands the ticker is the
        // Generation's CURRENT value (fetch_add + 1); start at 1 so
        // The engaged ticker is current, exactly like production.
        (
            Arc::new(Mutex::new(buffer)),
            Arc::new(AtomicU64::new(1)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
            device,
        )
    }

    fn wait_until(deadline_ms: u64, f: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
        while std::time::Instant::now() < deadline {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        f()
    }

    #[test]
    fn hold_expires_into_the_normal_stop() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            1,
            SilencePolicy {
                hold_seconds: 0.05, // 50 ms
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        assert!(hold_active.load(Ordering::Relaxed));
        // Within the window: no stop, silence flowing.
        assert!(wait_until(400, || device.stops.load(Ordering::Relaxed) == 1));
        assert!(!hold_active.load(Ordering::Relaxed));
        assert!(
            device.sends.load(Ordering::Relaxed) >= 1,
            "the ticker fed silence packets while holding"
        );
    }

    #[test]
    fn hold_resumed_inside_the_window_never_stops() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            1,
            SilencePolicy {
                hold_seconds: 0.05,
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        // The resume edge (the STREAMING arm bumps the generation
        // Before its is-streaming re-check): the superseded ticker
        // Exits without stopping.
        pause_gen.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "a resume inside the window must not stop the stream"
        );
        assert!(!hold_active.load(Ordering::Relaxed));
    }

    #[test]
    fn hold_forever_keeps_silence_flowing() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            1,
            SilencePolicy {
                hold_seconds: 0.05, // ignored under forever
                forever: true,
                ticker_feeds_silence: true,
            },
        );
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "forever never expires into a stop"
        );
        assert!(
            device.sends.load(Ordering::Relaxed) >= 3,
            "silence kept flowing"
        );
        // An external stop (device removal / teardown) ends the
        // Ticker's reason to exist; it exits on the next tick.
        device.streaming.store(false, Ordering::Relaxed);
        assert!(wait_until(400, || !hold_active.load(Ordering::Relaxed)));
    }

    #[test]
    fn hold_escalates_when_silence_is_refused() {
        // The field report: the manager's control stop killed
        // The stream out-of-band; the hold kept sending silence into a
        // Dead aid and the resume then skipped the ACP Start. The
        // Escalation ends that: sustained refusal → stop the device,
        // Mark the hold unhealthy — the resume re-Starts.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
        );
        device.send_ok.store(false, Ordering::Relaxed); // the aid refuses everything
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            1,
            SilencePolicy {
                hold_seconds: 30.0, // long window: the escalation must fire first
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        assert!(wait_until(4000, || device
            .local_stops
            .load(Ordering::Relaxed)
            >= 1));
        assert!(
            device.stops.load(Ordering::Relaxed) == 0,
            "the error path must NEVER write a real ACP Stop — the re-sync is \
             local-only (a stop here would be traffic to a dead aid)"
        );
        assert!(
            !hold_active.load(Ordering::Relaxed),
            "the escalation ended the hold"
        );
        assert!(
            !hold_healthy.load(Ordering::Relaxed),
            "the hold is marked unhealthy — the resume must re-Start"
        );
        // The resume decision agrees: device state says Streaming
        // (the state machine was never told), but the flow is not ok.
        assert!(resume_needs_start(true, false));
    }

    #[test]
    fn hold_brief_refusal_below_threshold_does_not_escalate() {
        // A sub-threshold blip stays healthy: a spurious Start on
        // Resume would hit an already-streaming aid.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            1,
            SilencePolicy {
                hold_seconds: 30.0,
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        // ~300 ms of refusal (15 packets), well under the 2 s
        // Threshold, then the aid consumes again.
        device.send_ok.store(false, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        device.send_ok.store(true, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "a brief refusal must not escalate"
        );
        assert!(hold_healthy.load(Ordering::Relaxed));
        // Supersede (the resume edge) to end the ticker.
        pause_gen.fetch_add(1, Ordering::Relaxed);
        assert!(!resume_needs_start(true, true));
    }

    #[test]
    fn resume_decision_truth_table() {
        // The resume recovery semantics for a hold-owned
        // Pause. Healthy hold + live device: NO command (the smooth
        // Path). Anything else: a fresh ACP Start.
        assert!(!resume_needs_start(true, true), "healthy hold: no start");
        assert!(resume_needs_start(true, false), "dead flow: start");
        assert!(resume_needs_start(false, true), "stopped device: start");
        assert!(resume_needs_start(false, false), "stopped + dead: start");
    }

    #[test]
    fn hold_without_a_delivery_thread_forwards_the_gate() {
        // The threaded variants set ticker_feeds_silence=false: the
        // Ticker only times the expiry; their delivery thread paces
        // Silence itself.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            1,
            SilencePolicy {
                hold_seconds: 0.05,
                forever: false,
                ticker_feeds_silence: false,
            },
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            device.sends.load(Ordering::Relaxed) == 0,
            "no direct sends for the threaded variants"
        );
        assert!(wait_until(400, || device.stops.load(Ordering::Relaxed) == 1));
    }

    use crate::buffer::BufferStats;

    /// Captures delivered packets (a plain `Buffer`, no device).
    struct Capture {
        slot: RawS16,
        packets: Arc<Mutex<Vec<RawS16>>>,
        stats: BufferStats,
    }
    impl Buffer for Capture {
        fn next_buffer(&mut self) -> Option<&mut RawS16> {
            Some(&mut self.slot)
        }
        fn send_buffer(&mut self) {
            self.packets.lock().unwrap().push(self.slot);
        }
        fn send_silence(&mut self) -> bool {
            true
        }
        fn stream_start(&mut self) {}
        fn stream_stop(&mut self) {}
        fn stats(&self) -> &BufferStats {
            &self.stats
        }
        fn forwarding_held(&self) -> bool {
            false
        }
        fn is_device_streaming(&self) -> bool {
            true
        }
    }

    fn user() -> (StreamUserData, Arc<Mutex<Vec<RawS16>>>) {
        let packets: Arc<Mutex<Vec<RawS16>>> = Arc::default();
        let buffer: Arc<Mutex<Box<dyn Buffer>>> = Arc::new(Mutex::new(Box::new(Capture {
            slot: RawS16::default(),
            packets: Arc::clone(&packets),
            stats: BufferStats::default(),
        })));
        (
            StreamUserData {
                buffer,
                samples: RawS16::default(),
                samples_used: 0,
                counters: Arc::new(StreamCounters::default()),
                pause_gen: Arc::new(AtomicU64::new(0)),
                hold_active: Arc::new(AtomicBool::new(false)),
                hold_healthy: Arc::new(AtomicBool::new(true)),
                silence: SilencePolicy::legacy(),
            },
            packets,
        )
    }

    fn plane_bytes(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_ne_bytes()).collect()
    }

    /// Whatever sizes PipeWire's buffers have (smaller than, equal to,
    /// Straddling and many times larger than a packet), the delivered
    /// Packets are the input stream cut at exact 320-sample boundaries:
    /// Nothing lost, repeated or reordered, the remainder carried over.
    #[test]
    fn packetize_carries_over_across_arbitrary_chunk_sizes() {
        let total = 10_000usize;
        let l: Vec<i16> = (0..total).map(|i| (i % 30_000) as i16 + 1).collect();
        let r: Vec<i16> = (0..total).map(|i| -((i % 30_000) as i16 + 1)).collect();
        let (lb, rb) = (plane_bytes(&l), plane_bytes(&r));
        let (mut u, packets) = user();
        let sizes = [1usize, 7, 319, 320, 321, 640, 1024, 33, 2, 4096];
        let (mut fed, mut k) = (0usize, 0usize);
        while fed < total {
            let n = sizes[k % sizes.len()].min(total - fed);
            k += 1;
            packetize(&mut u, &lb[2 * fed..], 0, &rb[2 * fed..], 0, n);
            fed += n;
        }
        let got = packets.lock().unwrap();
        assert_eq!(got.len(), total / SAMPLE_COUNT);
        assert_eq!(
            u.samples_used,
            total % SAMPLE_COUNT,
            "remainder carried over"
        );
        for (p, packet) in got.iter().enumerate() {
            assert_eq!(
                &packet.l[..],
                &l[p * SAMPLE_COUNT..(p + 1) * SAMPLE_COUNT],
                "left packet {p}"
            );
            assert_eq!(
                &packet.r[..],
                &r[p * SAMPLE_COUNT..(p + 1) * SAMPLE_COUNT],
                "right packet {p}"
            );
        }
    }

    /// Each plane is read at ITS OWN chunk offset (the C++ reused the
    /// Left offset for the right plane).
    #[test]
    fn packetize_reads_each_plane_at_its_own_offset() {
        let l: Vec<i16> = (1..=SAMPLE_COUNT as i16).collect();
        let r: Vec<i16> = (1..=SAMPLE_COUNT as i16).map(|v| -v).collect();
        let mut lb = vec![0x55u8; 6];
        lb.extend(plane_bytes(&l));
        let mut rb = vec![0x77u8; 2];
        rb.extend(plane_bytes(&r));
        let (mut u, packets) = user();
        packetize(&mut u, &lb, 6, &rb, 2, SAMPLE_COUNT);
        let got = packets.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(&got[0].l[..], &l[..]);
        assert_eq!(&got[0].r[..], &r[..]);
    }

    /// A/B/C of the plane-copy strategy in ONE process, interleaved, so
    /// Machine noise hits all three equally (mock environment).
    #[test]
    #[ignore = "benchmark: prints timings (mock environment)"]
    fn copy_strategy_ab_benchmark() {
        fn v0_bounds_checked(dst: &mut [i16], at: usize, bytes: &[u8], base: usize, count: usize) {
            for (i, slot) in dst[at..at + count].iter_mut().enumerate() {
                *slot = i16::from_ne_bytes([bytes[base + 2 * i], bytes[base + 2 * i + 1]]);
            }
        }
        fn v1_chunks(dst: &mut [i16], at: usize, bytes: &[u8], base: usize, count: usize) {
            let src = &bytes[base..base + 2 * count];
            // `as_chunks::<2>` (the lint's suggestion) needs Rust 1.88;
            // The workspace MSRV is 1.75, so `chunks_exact` stays.
            #[allow(clippy::chunks_exact_to_as_chunks)]
            for (slot, pair) in dst[at..at + count].iter_mut().zip(src.chunks_exact(2)) {
                *slot = i16::from_ne_bytes([pair[0], pair[1]]);
            }
        }
        fn v2_memcpy(dst: &mut [i16], at: usize, bytes: &[u8], base: usize, count: usize) {
            let src = &bytes[base..base + 2 * count];
            let dst = &mut dst[at..at + count];
            // SAFETY: `src` is exactly 2*count readable bytes (sliced
            // Above); `dst` is `count` i16 = 2*count writable bytes; they
            // Cannot overlap (distinct borrows); every byte pattern is a
            // Valid i16 and a u8 pointer has no alignment requirement.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr(),
                    dst.as_mut_ptr().cast::<u8>(),
                    2 * count,
                );
            }
        }
        let count = 320usize;
        let bytes: Vec<u8> = (0..2 * 1024).map(|i| (i * 7) as u8).collect();
        let mut dst = [0i16; 320];
        type F = fn(&mut [i16], usize, &[u8], usize, usize);
        let fs: [(&str, F); 3] = [
            ("v0 bounds-checked", v0_bounds_checked),
            ("v1 chunks_exact", v1_chunks),
            ("v2 memcpy", v2_memcpy),
        ];
        let mut best = [f64::MAX; 3];
        for round in 0..9 {
            for (k, (_, f)) in fs.iter().enumerate() {
                let iters = 300_000;
                let t = std::time::Instant::now();
                for n in 0..iters {
                    f(&mut dst, 0, &bytes, 2 * (n % 700), count);
                    std::hint::black_box(&dst);
                }
                let ns = t.elapsed().as_nanos() as f64 / iters as f64;
                if round > 0 {
                    best[k] = best[k].min(ns);
                } // drop the warm-up round
            }
        }
        for (k, (name, _)) in fs.iter().enumerate() {
            eprintln!(
                "MOCK copy {name}: best {:.0} ns / 320 samples ({:.2} ns/sample)",
                best[k],
                best[k] / 320.0
            );
        }
    }

    /// Cost of the callback's packetization per PipeWire buffer, in a
    /// MOCK environment (synthetic planes, no PipeWire). Informational;
    /// Run with `cargo test --release -p asha-sink --lib -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark: prints timings (mock environment)"]
    fn packetize_microbenchmark() {
        for quantum in [32usize, 320, 1024, 4096] {
            let l: Vec<i16> = (0..quantum).map(|i| i as i16).collect();
            let r: Vec<i16> = (0..quantum).map(|i| -(i as i16)).collect();
            let (lb, rb) = (plane_bytes(&l), plane_bytes(&r));
            let (mut u, _packets) = user();
            let iters = 200_000usize;
            for _ in 0..1000 {
                packetize(&mut u, &lb, 0, &rb, 0, quantum);
            }
            let t = std::time::Instant::now();
            for _ in 0..iters {
                packetize(&mut u, &lb, 0, &rb, 0, quantum);
                // Keep the delivered-packet vector from growing without bound
            }
            let ns = t.elapsed().as_nanos() as f64 / iters as f64;
            eprintln!(
                "MOCK packetize quantum={quantum}: {ns:.0} ns/buffer ({:.2} ns/sample/channel)",
                ns / (2.0 * quantum as f64)
            );
            // The Capture buffer keeps packets: drop them to bound memory
            _packets.lock().unwrap().clear();
        }
    }

    /// The state line must match the C++ `printf` byte for byte and
    /// Satisfy the manager's parser contract.
    #[test]
    fn state_line_matches_the_cpp_printf_and_the_manager_parser() {
        assert_eq!(
            format_state_change(&StreamState::Paused, &StreamState::Streaming),
            "on_change_state old: PAUSED  new: STREAMING "
        );
        assert_eq!(
            format_state_change(&StreamState::Streaming, &StreamState::Paused),
            "on_change_state old: STREAMING  new: PAUSED "
        );
        assert_eq!(
            format_state_change(
                &StreamState::Connecting,
                &StreamState::Error("boom".to_owned())
            ),
            "on_change_state old: CONNECTING  new: ERROR boom"
        );
        assert_eq!(
            format_state_change(&StreamState::Unconnected, &StreamState::Connecting),
            "on_change_state old: UNCONNECTED  new: CONNECTING "
        );
    }

    /// The deinterleave copy must reproduce the plane bytes exactly
    /// (native-endian i16, chunk offset honored, slot boundary exact).
    #[test]
    fn copy_plane_reproduces_the_samples_and_boundary() {
        // A plane whose chunk data starts at byte offset 2; one
        // Sample (2 bytes) is skipped before the 4 copied samples.
        let mut bytes = vec![0xFFu8; 12];
        let payload: [i16; 4] = [1000, -1000, 32767, -32768];
        for (i, v) in payload.iter().enumerate() {
            let b = v.to_ne_bytes();
            bytes[4 + 2 * i] = b[0];
            bytes[4 + 2 * i + 1] = b[1];
        }
        let mut slot = [0i16; 8];
        copy_plane(&mut slot, 2, &bytes, 2, 1, 4);
        assert_eq!(&slot[2..6], &payload, "samples must land exactly");
        assert_eq!(slot[0], 0, "before the fill window: untouched");
        assert_eq!(slot[6], 0, "past the fill window: untouched");
    }
}
