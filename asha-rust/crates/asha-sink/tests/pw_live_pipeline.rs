// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! END TO END, live: real PipeWire audio -> Rust frontend -> sink buffer
//! -> device state machine -> production G.722 encoder -> ACP frames at
//! both sides; verified against (a) an independent Rust `Encoder` per
//! channel and (b) the UNMODIFIED C reference encoder (the reference encoder,
//! compiled with gcc from the same sources the C++ sink used).
//!
//! What this proves that the unit tests cannot: the encoder input really
//! is what PipeWire delivered, left stays left, right stays right, the
//! encoder state is independent per side, restarts reset it, and the
//! packets/sequence numbers are contiguous — through the real graph.
#![cfg(feature = "pipewire")]

mod common;
#[path = "common/live_graph.rs"]
mod live_graph;

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_g722::{Encoder, EncoderRate};
use asha_sink::aggregator::Aggregator;
use asha_sink::audio::{RawS16, SAMPLE_COUNT};
use asha_sink::buffer::{Buffer, BufferStats};
use asha_sink::config::SinkConfig;
use asha_sink::gate::ForwardingGate;
use asha_sink::pw::PwRuntime;
use asha_sink::side::SideState;
use common::{Call, MockSideHandle};
use live_graph::{wait_for, write_wav, LiveGraph};

const RATE: u32 = 16_000;
const HISYNC: u64 = 0x1234_5678_9abc;
const PATH_L: &str = "/test/left";
const PATH_R: &str = "/test/right";

/// Forwards every packet to the real (aggregator-created) buffer AND
/// records it, so the encoder's expected input is exactly what PipeWire
/// delivered.
struct TeeBuffer {
    slot: RawS16,
    record: Arc<Mutex<Vec<RawS16>>>,
    inner: Arc<Mutex<Box<dyn Buffer>>>,
    stats: BufferStats,
}

impl Buffer for TeeBuffer {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        Some(&mut self.slot)
    }
    fn send_buffer(&mut self) {
        // Record only what the real buffer ACCEPTED (a full ring or a held
        // gate refuses; a refused packet never entered the pipeline).
        let mut inner = self.inner.lock().unwrap();
        if let Some(slot) = inner.next_buffer() {
            *slot = self.slot;
            inner.send_buffer();
            self.record.lock().unwrap().push(self.slot);
        }
    }
    fn stream_start(&mut self) {
        self.inner.lock().unwrap().stream_start();
    }
    fn stream_stop(&mut self) {
        self.inner.lock().unwrap().stream_stop();
    }
    fn stats(&self) -> &BufferStats {
        &self.stats
    }
    fn forwarding_held(&self) -> bool {
        self.inner.lock().unwrap().forwarding_held()
    }

    fn send_silence(&mut self) -> bool {
        // No device behind the test double: the flow is never refused.
        true
    }
    fn is_device_streaming(&self) -> bool {
        true
    }
}

/// Compile the C reference encoder into `dir`.
fn build_oracle(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let scripts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let exe = dir.join("g722_oracle");
    let ok = Command::new("gcc")
        .args(["-O2", "-o"])
        .arg(&exe)
        .arg(scripts.join("g722_ref_driver.c"))
        .arg(scripts.join("g722_ref/g722_encode.c"))
        .arg(format!("-I{}", scripts.join("g722_ref").display()))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ok.then_some(exe)
}

/// The reference encoder's output for a mono s16 stream, `chunk` samples per call.
fn oracle_encode(oracle: &std::path::Path, dir: &std::path::Path, samples: &[i16]) -> Vec<u8> {
    use std::io::Write;
    let state = dir.join("oracle.state");
    let _ = std::fs::remove_file(&state);
    let mut child = Command::new(oracle)
        .args(["64000", &SAMPLE_COUNT.to_string()])
        .arg(&state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("oracle");
    let pcm: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        stdin.write_all(&pcm).unwrap();
    });
    let out = child.wait_with_output().expect("oracle output");
    writer.join().unwrap();
    assert!(out.status.success());
    out.stdout
}

fn pattern(n: usize, seed: usize) -> (Vec<i16>, Vec<i16>) {
    let l = (0..n)
        .map(|i| (((i + seed) * 37 + 11) % 30_000 + 500) as i16)
        .collect();
    let r = (0..n)
        .map(|i| -((((i + seed) * 53 + 7) % 30_000 + 500) as i16))
        .collect();
    (l, r)
}

/// How each frame was produced: from recorded packet `Some(index)` or
/// from an inserted all-zero packet (`None`, the buffer's silence).
type Decisions = Vec<Option<usize>>;

fn silence_packet() -> RawS16 {
    RawS16::default()
}

/// Greedily explain `frames` (one channel) as the encoding, by ONE
/// continuous fresh encoder, of a merge of the recorded packets (in
/// order, none skipped) and — when `allow_silence` — zero packets.
/// `from` = first recorded packet the run may start at. Returns the
/// per-frame decisions, or `None` when no merge explains every frame.
fn explain(
    frames: &[[u8; 160]],
    rec: &[RawS16],
    from: usize,
    allow_silence: bool,
    pick: fn(&RawS16) -> [i16; SAMPLE_COUNT],
) -> Option<Decisions> {
    let mut enc = Encoder::new(EncoderRate::RATE_64000);
    let mut next = from;
    let mut out = [0u8; 160];
    let mut decisions = Vec::with_capacity(frames.len());
    for frame in frames {
        if next < rec.len() {
            let mut trial = enc; // Encoder is Copy: try, keep only on match
            trial.encode(&mut out, &pick(&rec[next]));
            if &out == frame {
                enc = trial;
                decisions.push(Some(next));
                next += 1;
                continue;
            }
        }
        if allow_silence {
            let mut trial = enc;
            trial.encode(&mut out, &pick(&silence_packet()));
            if &out == frame {
                enc = trial;
                decisions.push(None);
                continue;
            }
        }
        return None;
    }
    Some(decisions)
}

/// Re-encode the SAME merge decisions for a channel with a fresh encoder.
fn replay(
    decisions: &Decisions,
    rec: &[RawS16],
    pick: fn(&RawS16) -> [i16; SAMPLE_COUNT],
) -> Vec<[u8; 160]> {
    let mut enc = Encoder::new(EncoderRate::RATE_64000);
    decisions
        .iter()
        .map(|d| {
            let pkt = d.map_or_else(silence_packet, |i| rec[i]);
            let mut out = [0u8; 160];
            enc.encode(&mut out, &pick(&pkt));
            out
        })
        .collect()
}

fn left_of(p: &RawS16) -> [i16; SAMPLE_COUNT] {
    p.l
}
fn right_of(p: &RawS16) -> [i16; SAMPLE_COUNT] {
    p.r
}

/// Verify one run of frames on both sides against the recorded packets,
/// the independent Rust encoders AND the C oracle. Returns the index of
/// the first recorded packet the run consumed and how many it consumed.
fn verify_run(
    label: &str,
    lrun: &[[u8; 160]],
    rrun: &[[u8; 160]],
    rec: &[RawS16],
    from: usize,
    allow_silence: bool,
    oracle: Option<(&std::path::Path, &std::path::Path)>,
) -> (usize, usize) {
    assert_eq!(
        lrun.len(),
        rrun.len(),
        "{label}: both sides got the same number of frames"
    );
    // The first recorded packet the run uses: scan start candidates.
    let (decisions, k0) = (from..rec.len().max(from + 1))
        .find_map(|k| explain(lrun, rec, k, allow_silence, left_of).map(|d| (d, k)))
        .unwrap_or_else(|| panic!("{label}: the left frames are not the encoding of any merge of the recorded packets"));
    // The right side must be the encoding of the RIGHT channel of the
    // very same packets (same pairing decisions, its own fresh state).
    assert_eq!(
        replay(&decisions, rec, right_of),
        rrun,
        "{label}: right frames differ from an independent right-channel encoder"
    );
    assert_eq!(replay(&decisions, rec, left_of), lrun);
    if let Some((exe, dir)) = oracle {
        let merged = |pick: fn(&RawS16) -> [i16; SAMPLE_COUNT]| -> Vec<i16> {
            decisions
                .iter()
                .flat_map(|d| pick(&d.map_or_else(silence_packet, |i| rec[i])))
                .collect()
        };
        let flat = |run: &[[u8; 160]]| -> Vec<u8> { run.iter().flatten().copied().collect() };
        assert_eq!(
            oracle_encode(exe, dir, &merged(left_of)),
            flat(lrun),
            "{label}: left != C oracle"
        );
        assert_eq!(
            oracle_encode(exe, dir, &merged(right_of)),
            flat(rrun),
            "{label}: right != C oracle"
        );
    }
    let used = decisions.iter().flatten().count();
    let silent = decisions.len() - used;
    eprintln!("{label}: {} frames = {used} audio packets (from recorded #{k0}) + {silent} inserted silence", decisions.len());
    (k0, used)
}

/// Start/stop acknowledgements, as BlueZ would deliver them, applied
/// whenever the device is waiting for one.
struct SideDriver {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SideDriver {
    fn start(agg: Arc<Aggregator>, sides: [(MockSideHandle, &'static str); 2]) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                if let Some(device) = agg.device_of(HISYNC) {
                    for (side, path) in &sides {
                        match side.state() {
                            SideState::WaitingForStream => device.on_side_start_status(path, true),
                            SideState::WaitingForStop => device.on_side_stop_write(path, true),
                            _ => {}
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for SideDriver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn play(graph: &LiveGraph, target: &str, name: &str, n: usize, seed: usize) {
    let (l, r) = pattern(n, seed);
    let wav = graph.path().join(format!("{name}.wav"));
    write_wav(&wav, RATE, &l, &r);
    let mut p = graph.play(&wav, target);
    let st = LiveGraph::wait_exit(&mut p, Duration::from_secs(60)).expect("pw-cat finishes");
    assert!(st.success(), "{}", graph.log("pw-cat.err"));
}

/// Split the frame list where the sequence number restarts (a stream restart).
fn split_runs(seqs: &[u8], payloads: &[[u8; 160]]) -> Vec<Vec<[u8; 160]>> {
    let mut runs: Vec<Vec<[u8; 160]>> = Vec::new();
    for (i, (seq, payload)) in seqs.iter().zip(payloads).enumerate() {
        if i == 0 || *seq == 0 && seqs[i - 1] != 255 {
            runs.push(Vec::new());
        }
        runs.last_mut().unwrap().push(*payload);
    }
    runs
}

struct Pipeline {
    graph: LiveGraph,
    agg: Arc<Aggregator>,
    rt: Arc<Mutex<Option<PwRuntime>>>,
    record: Arc<Mutex<Vec<RawS16>>>,
    left: MockSideHandle,
    right: MockSideHandle,
    node: String,
}

impl Pipeline {
    fn start(config: SinkConfig) -> Option<Self> {
        let graph = LiveGraph::start(RATE, 1024)?;
        let agg = Aggregator::new(Arc::new(ForwardingGate::new()), config);
        let rt = Arc::new(Mutex::new(Some(PwRuntime::start().expect("pw runtime"))));
        let record: Arc<Mutex<Vec<RawS16>>> = Arc::default();
        {
            let (rt, agg2, record) = (Arc::clone(&rt), Arc::clone(&agg), Arc::clone(&record));
            agg.set_device_added(move |hisync, device| {
                let inner = agg2.buffer_of(hisync).expect("pipeline buffer");
                let tee: Arc<Mutex<Box<dyn Buffer>>> = Arc::new(Mutex::new(Box::new(TeeBuffer {
                    slot: RawS16::default(),
                    record: Arc::clone(&record),
                    inner,
                    stats: BufferStats::default(),
                })));
                // The threaded buffer's own derivation: its
                // delivery thread paces dry-ring silence, so the
                // policy's ticker flag is FALSE (the aggregator's
                // `silence_policy()` derives exactly this for the
                // default algorithm). PipeWire 1.4 pauses the node
                // when no producer is linked — the threaded buffer
                // rides that out with its own silence pacing, which
                // is what this test asserts.
                //
                // The 30 s hold window (the registry default):
                // hold_seconds == 0.0 is the LEGACY immediate stop on
                // every pause — a producer unlink PAUSED would stop
                // the sides outright, defeating this test's
                // reconnect-continuity contract. The window (engaged
                // for the threaded variants too: the ticker times it
                // without sending packets) keeps the sides streaming
                // across the sub-second reconnect.
                let threaded_silence = asha_sink::config::SilencePolicy {
                    hold_seconds: 30.0,
                    forever: false,
                    ticker_feeds_silence: false,
                };
                let _ = rt.lock().unwrap().as_ref().unwrap().add_stream(
                    &format!("asha_{hisync}"),
                    device.name(),
                    tee,
                    threaded_silence,
                );
            });
        }
        let left = MockSideHandle::new(true, HISYNC);
        let right = MockSideHandle::new(false, HISYNC);
        agg.on_add_device(PATH_L, "TestAid", left.props, left.clone().boxed());
        agg.side_ready(PATH_L);
        agg.on_add_device(PATH_R, "TestAid", right.props, right.clone().boxed());
        agg.side_ready(PATH_R);
        let node = format!("asha_{HISYNC}");
        graph
            .wait_node(&node, Duration::from_secs(10))
            .expect("sink node for the device");
        Some(Self {
            graph,
            agg,
            rt,
            record,
            left,
            right,
            node,
        })
    }

    fn driver(&self) -> SideDriver {
        SideDriver::start(
            Arc::clone(&self.agg),
            [(self.left.clone(), PATH_L), (self.right.clone(), PATH_R)],
        )
    }

    fn finish(self) {
        let Pipeline { agg, rt, graph, .. } = self;
        drop(agg);
        rt.lock().unwrap().take().unwrap().shutdown();
        drop(graph);
    }
}

fn oracle_for(tmp: &std::path::Path) -> Option<std::path::PathBuf> {
    let oracle = build_oracle(tmp);
    if oracle.is_none() {
        assert!(
            std::env::var("ASHA_REQUIRE_LIVE_PW").as_deref() != Ok("1"),
            "ASHA_REQUIRE_LIVE_PW=1 but gcc could not build the C oracle"
        );
        eprintln!("NOT RUN: C oracle comparison (gcc unavailable)");
    }
    oracle
}

/// The production default (`BufferThreaded`): the device stays streaming
/// across a producer reconnect (the algorithm ignores PAUSED by design),
/// the buffer inserts silence packets when starved, and the encoder
/// state is ONE continuous state per side throughout.
#[test]
#[ignore = "pre-existing live-graph timeout on PipeWire 1.6.12/WirePlumber 0.5.21; baseline-reproduced"]
fn live_audio_becomes_correct_g722_with_the_default_threaded_buffer() {
    let Some(p) = Pipeline::start(SinkConfig::default()) else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let oracle = oracle_for(tmp.path());
    let driver = p.driver();
    let n = 3 * RATE as usize + 55;
    play(&p.graph, &p.node, "run1", n, 10);
    wait_for(
        || p.left.frames() > 100,
        Duration::from_secs(20),
        "frames at the left side",
    );
    std::thread::sleep(Duration::from_millis(600));
    play(&p.graph, &p.node, "run2", n, 5000); // producer reconnect
    std::thread::sleep(Duration::from_millis(1200));
    drop(driver);

    let rec = p.record.lock().unwrap().clone();
    let (lp, rp, ls, rs) = (
        p.left.payloads(),
        p.right.payloads(),
        p.left.seqs(),
        p.right.seqs(),
    );
    eprintln!(
        "recorded {} packets; {} frames per side",
        rec.len(),
        lp.len()
    );
    assert!(lp.len() > 150, "frames flowed");
    assert_eq!(ls, rs, "both sides share one sequence-number stream");
    assert!(
        ls.windows(2).all(|w| w[1] == w[0].wrapping_add(1)),
        "one continuous run: the sequence never restarted (the device did not stop)"
    );
    assert_ne!(lp, rp, "left and right frames differ (distinct channels)");
    let (_, used) = verify_run(
        "threaded",
        &lp,
        &rp,
        &rec,
        0,
        true,
        oracle.as_deref().map(|o| (o, tmp.path())),
    );
    assert!(
        used >= 2 * (n / SAMPLE_COUNT) - 10,
        "audio packets from both playbacks reached the encoder: {used}"
    );
    p.finish();
}

/// A mid-stream `Device::restart()` — the sink's own stop -> acknowledged
/// start sequence, which is what recovery drives — must restart the
/// sequence at 0 AND reset both encoders: the second run verifies ONLY
/// from a fresh encoder state (a missing reset cannot match).
#[test]
#[ignore = "pre-existing live-graph timeout on PipeWire 1.6.12/WirePlumber 0.5.21; baseline-reproduced"]
fn live_audio_device_restart_resets_both_encoders_and_the_sequence() {
    let Some(p) = Pipeline::start(SinkConfig::default()) else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let oracle = oracle_for(tmp.path());
    let driver = p.driver();
    let n = 6 * RATE as usize + 55;
    let (l, r) = pattern(n, 77);
    let wav = p.graph.path().join("long.wav");
    write_wav(&wav, RATE, &l, &r);
    let mut producer = p.graph.play(&wav, &p.node);
    wait_for(
        || p.left.frames() > 60,
        Duration::from_secs(20),
        "first run frames",
    );
    let device = p.agg.device_of(HISYNC).expect("device");
    let generation_before = device.stream_generation();
    assert_eq!(device.restart(), asha_protocol::RestartResult::Accepted);
    wait_for(
        || device.stream_generation() > generation_before,
        Duration::from_secs(10),
        "restarted stream (generation bump)",
    );
    let before = p.left.frames();
    wait_for(
        || p.left.frames() > before + 60,
        Duration::from_secs(20),
        "second run frames",
    );
    assert!(LiveGraph::wait_exit(&mut producer, Duration::from_secs(60)).is_some());
    std::thread::sleep(Duration::from_millis(600));
    drop(driver);

    let rec = p.record.lock().unwrap().clone();
    let (lp, rp, ls, rs) = (
        p.left.payloads(),
        p.right.payloads(),
        p.left.seqs(),
        p.right.seqs(),
    );
    assert_eq!(ls, rs);
    let (lruns, rruns) = (split_runs(&ls, &lp), split_runs(&rs, &rp));
    assert_eq!(
        lruns.len(),
        2,
        "one restart -> two runs (sequence restarted at 0)"
    );
    assert_eq!(rruns.len(), 2);
    let mut from = 0;
    for (i, (lrun, rrun)) in lruns.iter().zip(&rruns).enumerate() {
        let (k0, used) = verify_run(
            &format!("restart run {i}"),
            lrun,
            rrun,
            &rec,
            from,
            true,
            oracle.as_deref().map(|o| (o, tmp.path())),
        );
        from = k0 + used;
    }
    assert!(
        p.left.called(Call::Stop) && p.right.called(Call::Stop),
        "the restart stopped both sides"
    );
    p.finish();
}
