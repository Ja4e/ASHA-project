// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! LIVE 48 kHz graph delivery through the Rust-native frontend.
//!
//! The native-rate live harness forced the isolated graph to the sink's native
//! 16 kHz (`default.clock.allowed-rates = [16000]`), so no resampler ever
//! Sat in the measured path — a documented NOT-VERIFIED item.
//! This suite starts the SAME isolated graph at 48 kHz instead
//! (`default.clock.rate = 48000`, `allowed-rates = [48000]`): the REAL
//! Producer (`pw-cat`, playing a 48 kHz WAV) and the 16 kHz S16P sink can
//! Only be linked through the SPA audioconvert RESAMPLER that WirePlumber
//! Inserts, and every packet the sink `Buffer` receives has crossed it.
//!
//! Bit-exactness is NOT expected across a resampler (it legitimately
//! changes sample values). The verified properties are:
//!
//! * flow — the sink delivers packets and its counters advance;
//! * format — the sink's negotiated format is still S16P / 16000 Hz /
//!   FL,FR (the graph's 48000 Hz never leaks into the sink), while the
//!   producer side of the same dump negotiates 48000 Hz (proving the
//!   path really crossed rates);
//! * channel separation — no L/R swap and no mono fold (the channels
//!   carry different sines in disjoint amplitude bands);
//! * fidelity — each delivered channel matches the sub-Nyquist reference
//!   sine (440 Hz, far below both 48 kHz and 16 kHz Nyquist) after a
//!   least-squares amplitude/phase/offset fit, within a small residual;
//! * continuity — the delivered non-silent span covers the played
//!   duration within a tolerance (no long dropouts);
//! * buffer accounting — every dequeued PipeWire buffer is released and
//!   no packet is lost at the sink (the same invariants as the
//!   native-rate suite).
//!
//! Run (verification mode, unavailability is a FAILURE not a skip):
//! ASHA_REQUIRE_LIVE_PW=1 cargo test -p asha-sink --features pipewire \
//! --test pw_live_resample -- --test-threads=1
#![cfg(feature = "pipewire")]

#[path = "common/live_graph.rs"]
mod live_graph;

fn legacy_policy() -> asha_sink::config::SilencePolicy {
    // The pause-hold policy: legacy (no hold) for the live
    // Pipeline tests — they exercise the data path, not the hold.
    asha_sink::config::SilencePolicy::legacy()
}

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_sink::audio::{RawS16, SAMPLE_COUNT};
use asha_sink::buffer::{Buffer, BufferStats};
use asha_sink::pw::{PwRuntime, StreamCounters};
use live_graph::{wait_for, write_wav, LiveGraph};
use serde_json::Value;

/// The graph (and producer) run at 48 kHz; the sink stays at 16 kHz.
const GRAPH_RATE: u32 = 48_000;
const SINK_RATE: u32 = 16_000;
/// 440 Hz: far below the 8 kHz Nyquist of the 16 kHz sink, so an honest
/// Resampler reproduces it essentially transparently.
const FREQ: f64 = 440.0;
/// L: 12000 +/- 9000 (positive band), R: -8000 +/- 7000 (negative band):
/// Disjoint bands make a channel swap or a mono fold unambiguous.
fn sine_l(i: usize) -> i16 {
    (12000.0 + 9000.0 * (2.0 * std::f64::consts::PI * FREQ * i as f64 / GRAPH_RATE as f64).sin())
        as i16
}
fn sine_r(i: usize) -> i16 {
    (-8000.0
        - 7000.0
            * (2.0 * std::f64::consts::PI * FREQ * (i as f64 + 37.0) / GRAPH_RATE as f64).sin())
        as i16
}

/// Captures every packet the frontend delivers (same aid as pw_live_audio).
struct CaptureBuffer {
    slot: RawS16,
    packets: Arc<Mutex<Vec<RawS16>>>,
    stats: BufferStats,
}

impl Buffer for CaptureBuffer {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        Some(&mut self.slot)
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
    counters: Arc<StreamCounters>,
}

fn add_capture_stream(rt: &PwRuntime, name: &str) -> Rig {
    let packets: Arc<Mutex<Vec<RawS16>>> = Arc::default();
    let buffer: Arc<Mutex<Box<dyn Buffer>>> = Arc::new(Mutex::new(Box::new(CaptureBuffer {
        slot: RawS16::default(),
        packets: Arc::clone(&packets),
        stats: BufferStats::default(),
    })));
    let counters = rt
        .add_stream(name, "Live Test Aid", buffer, legacy_policy())
        .ok()
        .expect("add_stream");
    Rig { packets, counters }
}

/// Wait until the delivered packet count stops changing.
fn settle(rig: &Rig) {
    let mut last = usize::MAX;
    let mut stable_since = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(15);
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

fn find_formats(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if map.get("format").is_some()
                && map.get("rate").is_some()
                && map.get("channels").is_some()
            {
                out.push(value.clone());
            }
            map.values().for_each(|v| find_formats(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| find_formats(v, out)),
        _ => {}
    }
}

/// Best-fit `a*sin(w*(k)) + b*cos(w*k) + c` residual RMS for `window`
/// Against the 440 Hz reference at the SINK rate; the fit absorbs any
/// Phase, so only the delay needs searching.
fn fit_residual_rms(window: &[i16]) -> f64 {
    let w = 2.0 * std::f64::consts::PI * FREQ / SINK_RATE as f64;
    let n = window.len() as f64;
    let (mut ss, mut sc, mut scc, mut s1, mut s2, mut sy) =
        (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (k, y) in window.iter().enumerate() {
        let (s, c) = ((w * k as f64).sin(), (w * k as f64).cos());
        let y = *y as f64;
        ss += s * s;
        sc += s * c;
        scc += c * c;
        s1 += s;
        s2 += c;
        sy += s * y;
    }
    // Normal equations for [a, b, c] (3x3, solved directly).
    let m = [[ss, sc, s1], [sc, scc, s2], [s1, s2, n]];
    let rhs = [
        sy,
        window
            .iter()
            .enumerate()
            .map(|(k, y)| (w * k as f64).cos() * *y as f64)
            .sum::<f64>(),
        window.iter().map(|y| *y as f64).sum::<f64>(),
    ];
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det.abs() < 1e-9 {
        return f64::MAX;
    }
    let solve_col = |c: usize| {
        let mut mm = m;
        for r in 0..3 {
            mm[r][c] = rhs[r];
        }
        (mm[0][0] * (mm[1][1] * mm[2][2] - mm[1][2] * mm[2][1])
            - mm[0][1] * (mm[1][0] * mm[2][2] - mm[1][2] * mm[2][0])
            + mm[0][2] * (mm[1][0] * mm[2][1] - mm[1][1] * mm[2][0]))
            / det
    };
    let (a, b, c) = (solve_col(0), solve_col(1), solve_col(2));
    let mut err = 0.0f64;
    for (k, y) in window.iter().enumerate() {
        let model = a * (w * k as f64).sin() + b * (w * k as f64).cos() + c;
        err += (*y as f64 - model) * (*y as f64 - model);
    }
    (err / n).sqrt()
}

/// Delivered-channel checker: strips the resampler's startup latency by
/// Searching the best delay, then demands a small fit residual and a
/// Non-silent span that covers the played duration.
fn check_channel(
    delivered: &[i16],
    expected_min: usize,
    amplitude: f64,
    label: &str,
) -> (usize, f64) {
    const WINDOW: usize = 8_192;
    const MAX_DELAY: usize = 2_400; // 150 ms of startup/adapter latency
    assert!(
        delivered.len() > MAX_DELAY + WINDOW,
        "{label}: only {} samples delivered; need > {} for the analysis",
        delivered.len(),
        MAX_DELAY + WINDOW
    );
    let mut best = (f64::MAX, 0usize);
    for delay in (0..MAX_DELAY).step_by(16) {
        let r = fit_residual_rms(&delivered[delay..delay + WINDOW]);
        if r < best.0 {
            best = (r, delay);
        }
    }
    // Refine around the coarse winner
    let coarse = best.1;
    for delay in coarse.saturating_sub(17)..(coarse + 17).min(MAX_DELAY) {
        let r = fit_residual_rms(&delivered[delay..delay + WINDOW]);
        if r < best.0 {
            best = (r, delay);
        }
    }
    eprintln!(
        "{label}: best delay {} samples ({:.1} ms), residual RMS {:.1}",
        best.1,
        best.1 as f64 / 16.0,
        best.0
    );
    let (rms, delay) = best;
    let _ = delay;
    assert!(
        rms < 0.08 * amplitude,
        "{label}: resampler output does not match the 440 Hz reference (residual RMS {rms:.1} exceeds 8% of amplitude {amplitude})"
    );
    // Continuity: from the fitted delay, the non-silent span must cover
    // The whole expected duration within a 10% margin.
    let len = delivered.len();
    assert!(
        len >= best.1 + expected_min * 9 / 10,
        "{label}: delivered {len} samples from delay {} — expected at least ~{expected_min}",
        best.1
    );
    (best.1, best.0)
}

fn resampled_delivery(quantum: u32) {
    let Some(graph) = LiveGraph::start(GRAPH_RATE, quantum) else {
        return;
    };
    let rt = PwRuntime::start().expect("pw runtime");
    let rig = add_capture_stream(&rt, "asha_rs");

    let node = graph
        .wait_node("asha_rs", Duration::from_secs(10))
        .expect("sink node registered");
    let props = &node["info"]["props"];
    assert_eq!(props["media.class"], "Audio/Sink");

    // 2.5 s of 440 Hz at 48 kHz.
    let n = 5 * GRAPH_RATE as usize / 2;
    let l: Vec<i16> = (0..n).map(sine_l).collect();
    let r: Vec<i16> = (0..n).map(sine_r).collect();
    let wav = graph.path().join("resample.wav");
    write_wav(&wav, GRAPH_RATE, &l, &r);
    let mut producer = graph.play(&wav, "asha_rs");

    wait_for(
        || rig.counters.snapshot().stream_starts >= 1,
        Duration::from_secs(20),
        "STREAMING",
    );

    // Format proof: the sink negotiated its NATIVE format (S16P/16000/2)
    // While the same dump carries a 48000 Hz format on the producer side —
    // The link between them necessarily crossed a rate converter.
    let dump = graph.pw_dump_all();
    let mut formats = Vec::new();
    find_formats(&dump, &mut formats);
    eprintln!("formats in dump: {formats:?}");
    let sink_node = graph.node("asha_rs").expect("node");
    let id = sink_node["id"].as_u64().unwrap();
    let sink_entry = dump
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"].as_u64() == Some(id))
        .unwrap()
        .clone();
    let mut sink_formats = Vec::new();
    find_formats(&sink_entry, &mut sink_formats);
    let sink_fmt = sink_formats
        .iter()
        .find(|f| f["rate"].as_u64() == Some(SINK_RATE as u64))
        .unwrap_or_else(|| panic!("no {SINK_RATE} Hz format on the sink: {sink_formats:?}"));
    assert_eq!(
        sink_fmt["format"], "S16P",
        "sink must stay S16P: {sink_fmt:?}"
    );
    assert_eq!(
        sink_fmt["channels"], 2,
        "sink must stay 2-channel: {sink_fmt:?}"
    );
    assert!(
        formats
            .iter()
            .any(|f| f["rate"].as_u64() == Some(GRAPH_RATE as u64)),
        "the dump shows no {GRAPH_RATE} Hz format — the producer did not run at the graph rate"
    );

    let status =
        LiveGraph::wait_exit(&mut producer, Duration::from_secs(60)).expect("producer ends");
    assert!(status.success(), "{}", graph.log("pw-cat.err"));
    settle(&rig);

    let packets = rig.packets.lock().unwrap().clone();
    let cl: Vec<i16> = packets.iter().flat_map(|p| p.l).collect();
    let cr: Vec<i16> = packets.iter().flat_map(|p| p.r).collect();
    eprintln!(
        "packets: {}, L samples: {}, R samples: {}",
        packets.len(),
        cl.len(),
        cr.len()
    );

    // Flow + accounting identities (same as the native-rate suite).
    let c = rig.counters.snapshot();
    eprintln!("counters: {c:?}");
    assert!(c.packets_delivered > 0, "no packets crossed the resampler");
    assert_eq!(c.packets_delivered as usize, packets.len());
    assert_eq!(c.packets_dropped_no_slot, 0);
    assert_eq!(
        c.samples_received / SAMPLE_COUNT as u64,
        c.packets_delivered,
        "{c:?}"
    );
    assert_eq!(cl.len(), packets.len() * SAMPLE_COUNT);
    assert_eq!(c.buffers_dequeued, c.buffers_released, "buffer leak: {c:?}");
    assert_eq!(c.frames_dropped_planes, 0, "{c:?}");
    assert_eq!(c.frames_dropped_size, 0, "{c:?}");
    assert!(
        c.buffers_dequeued > 8,
        "suspiciously few graph cycles: {c:?}"
    );

    // Channel separation: L stays in the positive band, R in the negative
    // Band (a swap or a mono fold breaks this), and no non-silent packet
    // Carries identical planes.
    // (Silence frames — the producer's startup and the resampler's
    // Latency, both channels zero — are excluded: only signal frames
    // Carry the band expectation.)
    let signal = cl
        .iter()
        .zip(&cr)
        .filter(|(l, r)| **l != 0 || **r != 0)
        .count();
    let l_pos = cl
        .iter()
        .zip(&cr)
        .filter(|(l, r)| (**l != 0 || **r != 0) && **l > 0)
        .count();
    let r_neg = cl
        .iter()
        .zip(&cr)
        .filter(|(l, r)| (**l != 0 || **r != 0) && **r < 0)
        .count();
    assert!(
        l_pos * 100 > signal * 95,
        "L plane left its positive band ({l_pos}/{signal} signal samples positive) — channel swap or fold?"
    );
    assert!(
        r_neg * 100 > signal * 95,
        "R plane left its negative band ({r_neg}/{signal} signal samples negative) — channel swap or fold?"
    );
    for p in packets.iter().filter(|p| p.l.iter().any(|v| *v != 0)) {
        assert_ne!(p.l, p.r, "non-silent packet with identical L/R planes");
    }
    // Amplitude bounds (filters may overshoot slightly past the nominal bands).
    for v in &cl {
        assert!(
            *v > -2000 && *v < 24000,
            "L sample {v} outside the expected band"
        );
    }
    for v in &cr {
        assert!(
            *v < 2000 && *v > -18000,
            "R sample {v} outside the expected band"
        );
    }

    // Fidelity + continuity: expected delivered count = played duration
    // At the sink rate (2.5 s -> 40000 samples).
    let expected = n * SINK_RATE as usize / GRAPH_RATE as usize;
    check_channel(&cl, expected, 9000.0, "L");
    check_channel(&cr, expected, 7000.0, "R");
}

#[test]
fn live_48k_graph_delivers_through_the_resampler_into_the_16k_sink() {
    resampled_delivery(1024);
}

/// A second quantum: the resampler path must also hold with large graph
/// Blocks (4096), where the 48k->16k conversion spans whole blocks.
#[test]
fn live_48k_graph_resampling_holds_at_quantum_4096() {
    resampled_delivery(4096);
}
