// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! LIVE audio through the Rust-native PipeWire frontend.
//!
//! A private PipeWire daemon + WirePlumber session manager are started
//! (see `common/live_graph.rs`); the REAL `PwRuntime` registers the
//! `Audio/Sink` stream; a REAL producer (`pw-cat`) plays a known
//! Stereo pattern into it through a real graph link (WirePlumber
//! Materializes the ports and the link; the daemon's driver schedules
//! The cycles); the packets that arrive in the sink `Buffer` are then
//! Compared sample-for-sample with what was played.
//!
//! Run (verification mode, unavailability is a FAILURE not a skip):
//! ASHA_REQUIRE_LIVE_PW=1 cargo test -p asha-sink --features pipewire \
//! --test pw_live_audio -- --test-threads=1
#![cfg(feature = "pipewire")]

#[path = "common/live_graph.rs"]
mod live_graph;

fn legacy_policy() -> asha_sink::config::SilencePolicy {
    // The pause-hold policy: legacy (no hold) for the live
    // Pipeline tests — they exercise the data path, not the hold.
    asha_sink::config::SilencePolicy::legacy()
}

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_sink::audio::{RawS16, SAMPLE_COUNT};
use asha_sink::buffer::{Buffer, BufferStats};
use asha_sink::pw::{PwRuntime, StreamCounters};
use live_graph::{wait_for, write_wav, LiveGraph};
use serde_json::Value;

const RATE: u32 = 16_000;

/// Captures every packet the frontend delivers.
struct CaptureBuffer {
    slot: RawS16,
    packets: Arc<Mutex<Vec<RawS16>>>,
    refuse_slots: Arc<AtomicBool>,
    stats: BufferStats,
}

impl Buffer for CaptureBuffer {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        if self.refuse_slots.load(Ordering::Relaxed) {
            None
        } else {
            Some(&mut self.slot)
        }
    }
    fn send_buffer(&mut self) {
        self.packets.lock().unwrap().push(self.slot);
    }
    fn stream_start(&mut self) {}
    fn stream_stop(&mut self) {}
    fn stats(&self) -> &BufferStats {
        &self.stats
    }
    fn forwarding_held(&self) -> bool {
        false
    }

    fn send_silence(&mut self) -> bool {
        // No device behind the test double: the flow is never refused.
        true
    }
    fn is_device_streaming(&self) -> bool {
        true
    }
}

struct Rig {
    packets: Arc<Mutex<Vec<RawS16>>>,
    refuse: Arc<AtomicBool>,
    counters: Arc<StreamCounters>,
}

fn add_capture_stream(rt: &PwRuntime, name: &str) -> Rig {
    let packets: Arc<Mutex<Vec<RawS16>>> = Arc::default();
    let refuse = Arc::new(AtomicBool::new(false));
    let buffer: Arc<Mutex<Box<dyn Buffer>>> = Arc::new(Mutex::new(Box::new(CaptureBuffer {
        slot: RawS16::default(),
        packets: Arc::clone(&packets),
        refuse_slots: Arc::clone(&refuse),
        stats: BufferStats::default(),
    })));
    let counters = rt
        .add_stream(name, "Live Test Aid", buffer, legacy_policy())
        .ok()
        .expect("add_stream");
    Rig {
        packets,
        refuse,
        counters,
    }
}

/// Nonzero, mutually distinct, easily recognizable per-channel patterns
/// (a left/right swap or mix, a gap, a duplicate or a reordering all
/// Break equality).
fn pattern(n: usize, seed: usize) -> (Vec<i16>, Vec<i16>) {
    let l = (0..n)
        .map(|i| (((i + seed) * 37 + 11) % 30_000 + 500) as i16)
        .collect();
    let r = (0..n)
        .map(|i| -((((i + seed) * 53 + 7) % 30_000 + 500) as i16))
        .collect();
    (l, r)
}

#[derive(Debug)]
struct Analysis {
    /// Index (in the delivered sample stream) of the first pattern sample.
    #[allow(dead_code)]
    first: usize,
    /// Pattern samples received, in order, with their exact values.
    received: usize,
    /// Lengths of all-zero runs BETWEEN pattern samples (a graph cycle in
    /// Which the producer supplied silence — an xrun of the producer or
    /// The scheduler, not a frontend loss: no pattern sample is missing).
    silence_runs: Vec<usize>,
    total_samples: usize,
}

/// Verify the delivered stream against the played pattern.
///
/// The pattern never contains a zero sample (both channels are always
/// Nonzero), so every delivered frame is either *silence* (both zero) or
/// A pattern frame. The sequence of pattern frames must equal the played
/// Pattern prefix exactly (no loss, duplication, reordering, L/R swap or
/// Mixing, value change). A frame with exactly one zero channel, or any
/// Out-of-sequence value, is reported as an error string.
fn analyze(packets: &[RawS16], l: &[i16], r: &[i16]) -> Result<Analysis, String> {
    let cl: Vec<i16> = packets.iter().flat_map(|p| p.l).collect();
    let cr: Vec<i16> = packets.iter().flat_map(|p| p.r).collect();
    let mut received = 0usize;
    let mut first = None;
    let mut silence_runs = Vec::new();
    let mut run = 0usize;
    for i in 0..cl.len() {
        match (cl[i], cr[i]) {
            (0, 0) => run += 1,
            (a, b) => {
                if received >= l.len() {
                    return Err(format!("frame {i}: more pattern samples than were played"));
                }
                if (a, b) != (l[received], r[received]) {
                    return Err(format!(
                        "frame {i} (pattern idx {received}): got ({a}, {b}), expected ({}, {})",
                        l[received], r[received]
                    ));
                }
                if first.is_none() {
                    first = Some(i);
                } else if run > 0 {
                    silence_runs.push(run);
                }
                run = 0;
                received += 1;
            }
        }
    }
    let first = first.ok_or_else(|| "no pattern sample was delivered".to_string())?;
    Ok(Analysis {
        first,
        received,
        silence_runs,
        total_samples: cl.len(),
    })
}

/// Wait until the delivered packet count stops changing.
fn settle(rig: &Rig) {
    let mut last = usize::MAX;
    let mut stable_since = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let now = rig.packets.lock().unwrap().len();
        if now != last {
            last = now;
            stable_since = Instant::now();
        } else if stable_since.elapsed() > Duration::from_millis(600) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("delivery never settled");
}

/// Play one WAV through a fresh pw-cat into `target` and wait for it.
fn play_pattern(
    graph: &LiveGraph,
    target: &str,
    name: &str,
    n: usize,
    seed: usize,
) -> (Vec<i16>, Vec<i16>) {
    let (l, r) = pattern(n, seed);
    let wav = graph.path().join(format!("{name}.wav"));
    write_wav(&wav, RATE, &l, &r);
    let mut producer = graph.play(&wav, target);
    let status = LiveGraph::wait_exit(&mut producer, Duration::from_secs(60))
        .unwrap_or_else(|| panic!("pw-cat did not finish\n{}", graph.log("pw-cat.err")));
    assert!(
        status.success(),
        "pw-cat failed: {status:?}\n{}",
        graph.log("pw-cat.err")
    );
    (l, r)
}

fn find_format(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map.get("format").is_some()
                && map.get("rate").is_some()
                && map.get("channels").is_some()
            {
                return Some(value);
            }
            map.values().find_map(find_format)
        }
        Value::Array(items) => items.iter().find_map(find_format),
        _ => None,
    }
}

fn expect_clean_counters(rig: &Rig, what: &str) {
    let c = rig.counters.snapshot();
    assert_eq!(
        c.buffers_dequeued, c.buffers_released,
        "{what}: every PipeWire buffer must be released: {c:?}"
    );
    assert_eq!(c.frames_dropped_planes, 0, "{what}: {c:?}");
    assert_eq!(c.frames_dropped_size, 0, "{what}: {c:?}");
}

#[test]
fn live_audio_is_delivered_bit_exact_with_separate_channels() {
    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let mut rt = PwRuntime::start().expect("pw runtime");
    let rig = add_capture_stream(&rt, "asha_live");

    // The sink node is registered with the C++ property set.
    let node = graph
        .wait_node("asha_live", Duration::from_secs(10))
        .expect("sink node registered");
    let props = &node["info"]["props"];
    assert_eq!(props["media.class"], "Audio/Sink");
    assert_eq!(props["node.description"], "Live Test Aid");
    assert_eq!(props["node.virtual"], false);

    // No producer yet: the sink node is not scheduled, nothing is delivered.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        rig.counters.snapshot().process_calls,
        0,
        "no producer, no process cycles"
    );

    // 2 s + 137 samples: NOT a multiple of 320 nor of the 1024 quantum,
    // So packet boundaries fall inside PipeWire buffers (carry-over).
    let n = 2 * RATE as usize + 137;
    let (l, r) = pattern(n, 0);
    let wav = graph.path().join("live.wav");
    write_wav(&wav, RATE, &l, &r);
    let mut producer = graph.play(&wav, "asha_live");

    wait_for(
        || rig.counters.snapshot().stream_starts >= 1,
        Duration::from_secs(20),
        "STREAMING",
    );
    // The negotiated format on the live node: S16P, 16 kHz, FL/FR.
    let live = graph.node("asha_live").expect("node");
    let dump = graph.pw_dump_all();
    let id = live["id"].as_u64().unwrap();
    let full = dump
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"].as_u64() == Some(id))
        .unwrap()
        .clone();
    let fmt = find_format(&full["info"]["params"])
        .or_else(|| find_format(&full))
        .cloned();
    eprintln!("negotiated format: {fmt:?}");

    let status =
        LiveGraph::wait_exit(&mut producer, Duration::from_secs(60)).expect("producer ends");
    assert!(status.success(), "{}", graph.log("pw-cat.err"));
    settle(&rig);

    let packets = rig.packets.lock().unwrap().clone();
    let a = analyze(&packets, &l, &r)
        .unwrap_or_else(|e| panic!("delivered audio differs from the played pattern: {e}"));
    eprintln!("analysis: {a:?}, packets={}", packets.len());
    // Every played sample arrives, in order, bit-exact; only the
    // Trailing partial packet may be unfinished.
    assert!(
        a.received >= n - (SAMPLE_COUNT - 1),
        "delivered {} of {} pattern samples: {a:?}",
        a.received,
        n
    );
    assert!(a.received <= n);
    // Channel separation: L and R patterns are distinct, so equality of
    // BOTH planes already proves no swap; also assert it explicitly.
    for p in packets.iter().filter(|p| p.l.iter().any(|v| *v != 0)) {
        assert_ne!(
            p.l, p.r,
            "a non-silent packet with identical L/R would mean a mono fold"
        );
    }
    let c = rig.counters.snapshot();
    eprintln!("counters: {c:?}");
    assert_eq!(c.packets_delivered as usize, packets.len());
    assert_eq!(c.packets_dropped_no_slot, 0);
    // Accounting identity: every received sample is either in a delivered
    // Packet or in the (<320-sample) carry-over accumulator.
    assert_eq!(
        c.samples_received / SAMPLE_COUNT as u64,
        c.packets_delivered,
        "{c:?}"
    );
    assert_eq!(a.total_samples, packets.len() * SAMPLE_COUNT);
    expect_clean_counters(&rig, "after playback");
    assert!(
        c.buffers_dequeued > 8,
        "more buffers than any pool size flowed ({}): proof of release",
        c.buffers_dequeued
    );
    assert!(
        c.stream_starts >= 1 && c.stream_stops >= 1,
        "STREAMING then PAUSED seen: {c:?}"
    );

    // The negotiated format (when the dump exposes it).
    if let Some(f) = fmt {
        assert_eq!(f["format"], "S16P", "{f}");
        assert_eq!(f["rate"], RATE, "{f}");
        assert_eq!(f["channels"], 2, "{f}");
    } else {
        panic!("could not read the negotiated Format from pw-dump: {full}");
    }

    let started = Instant::now();
    rt.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "bounded shutdown"
    );
    assert!(
        graph.wait_node_gone("asha_live", Duration::from_secs(5)),
        "stream destroyed on shutdown"
    );
}

#[test]
fn carry_over_holds_across_every_graph_quantum() {
    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let mut rt = PwRuntime::start().expect("pw runtime");
    for (i, quantum) in [32u32, 320, 480, 1024, 4096].into_iter().enumerate() {
        graph.force_quantum(quantum);
        let name = format!("asha_q{quantum}");
        let rig = add_capture_stream(&rt, &name);
        graph
            .wait_node(&name, Duration::from_secs(10))
            .expect("node");
        let n = RATE as usize + 137;
        let (l, r) = play_pattern(&graph, &name, &format!("q{quantum}"), n, 1000 * (i + 1));
        settle(&rig);
        let packets = rig.packets.lock().unwrap().clone();
        let a = analyze(&packets, &l, &r)
            .unwrap_or_else(|e| panic!("quantum {quantum}: {e} ({} packets)", packets.len()));
        assert!(
            a.received >= n - (SAMPLE_COUNT - 1),
            "quantum {quantum}: {a:?}"
        );
        eprintln!(
            "quantum {quantum}: first={} silence_runs={:?}",
            a.first, a.silence_runs
        );
        expect_clean_counters(&rig, &format!("quantum {quantum}"));
        let c = rig.counters.snapshot();
        eprintln!(
            "quantum {quantum}: {} buffers, {} samples, {:.1} samples/buffer, {} packets",
            c.buffers_dequeued,
            c.samples_received,
            c.samples_received as f64 / c.buffers_dequeued.max(1) as f64,
            c.packets_delivered
        );
        rt.remove_stream(&name).ok().unwrap();
        assert!(graph.wait_node_gone(&name, Duration::from_secs(5)));
    }
    rt.shutdown();
}

#[test]
fn a_starved_sink_buffer_drops_packets_but_never_leaks_pipewire_buffers() {
    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let mut rt = PwRuntime::start().expect("pw runtime");
    let rig = add_capture_stream(&rt, "asha_starved");
    rig.refuse.store(true, Ordering::Relaxed); // next_buffer -> None
    graph
        .wait_node("asha_starved", Duration::from_secs(10))
        .expect("node");
    play_pattern(&graph, "asha_starved", "starved", RATE as usize, 5);
    settle(&rig);
    let c = rig.counters.snapshot();
    eprintln!("starved counters: {c:?}");
    assert_eq!(c.packets_delivered, 0);
    assert!(c.packets_dropped_no_slot >= 40, "{c:?}"); // 1 s = 50 packets
    expect_clean_counters(&rig, "starved sink");
    assert!(c.buffers_dequeued > 8, "the stream kept flowing: {c:?}");
    rt.shutdown();
}

#[test]
fn the_stream_survives_producer_reconnects_and_stream_recreation() {
    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let mut rt = PwRuntime::start().expect("pw runtime");
    let rig = add_capture_stream(&rt, "asha_recon");
    graph
        .wait_node("asha_recon", Duration::from_secs(10))
        .expect("node");

    // Producer #1, then it disconnects (stream goes PAUSED).
    let n = RATE as usize / 2 + 91;
    let (l1, r1) = play_pattern(&graph, "asha_recon", "p1", n, 100);
    settle(&rig);
    wait_for(
        || rig.counters.snapshot().stream_stops >= 1,
        Duration::from_secs(10),
        "PAUSED after producer left",
    );
    let first_len = rig.packets.lock().unwrap().len();

    // Producer #2 reconnects to the same node (PAUSED -> STREAMING again).
    let (l2, r2) = play_pattern(&graph, "asha_recon", "p2", n, 900);
    settle(&rig);
    let all = rig.packets.lock().unwrap().clone();
    let c = rig.counters.snapshot();
    assert!(c.stream_starts >= 2, "two STREAMING transitions: {c:?}");
    let first = analyze(&all[..first_len], &l1, &r1).expect("p1 pattern");
    assert!(first.received >= n - 319, "{first:?}");
    // `analyze` fails on any out-of-sequence frame, so a stale sample
    // From producer #1 leaking into producer #2's stream is an error.
    let second =
        analyze(&all[first_len..], &l2, &r2).unwrap_or_else(|e| panic!("after reconnect: {e}"));
    assert!(second.received >= n - 319, "{second:?}");
    expect_clean_counters(&rig, "after reconnect");

    // Device removal and re-creation (new buffer, new counters).
    rt.remove_stream("asha_recon").ok().unwrap();
    assert!(graph.wait_node_gone("asha_recon", Duration::from_secs(5)));
    let rig2 = add_capture_stream(&rt, "asha_recon");
    graph
        .wait_node("asha_recon", Duration::from_secs(10))
        .expect("node again");
    let (l3, r3) = play_pattern(&graph, "asha_recon", "p3", n, 4242);
    settle(&rig2);
    let third = analyze(&rig2.packets.lock().unwrap(), &l3, &r3)
        .unwrap_or_else(|e| panic!("after recreation: {e}"));
    assert!(third.received >= n - 319, "{third:?}");
    expect_clean_counters(&rig2, "after recreation");
    assert_eq!(rig2.counters.snapshot().stream_starts, 1);
    rt.shutdown();
}

#[test]
fn shutdown_while_streaming_is_prompt_and_leaves_nothing_behind() {
    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let mut rt = PwRuntime::start().expect("pw runtime");
    let rig = add_capture_stream(&rt, "asha_down");
    graph
        .wait_node("asha_down", Duration::from_secs(10))
        .expect("node");
    // A long playback that is still running when we shut down.
    let n = 20 * RATE as usize;
    let (l, r) = pattern(n, 7);
    let wav = graph.path().join("long.wav");
    write_wav(&wav, RATE, &l, &r);
    let mut producer = graph.play(&wav, "asha_down");
    wait_for(
        || rig.counters.snapshot().packets_delivered >= 25,
        Duration::from_secs(20),
        "audio flowing",
    );
    let started = Instant::now();
    rt.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "shutdown took {:?}",
        started.elapsed()
    );
    assert!(
        graph.wait_node_gone("asha_down", Duration::from_secs(5)),
        "node removed from the graph"
    );
    let before = rig.counters.snapshot().packets_delivered;
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        rig.counters.snapshot().packets_delivered,
        before,
        "nothing delivered after shutdown"
    );
    let _ = producer.kill();
    let _ = producer.wait();
}
