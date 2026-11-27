// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! LIVE long-duration soak of the Rust-native frontend.
//!
//! The perf suite's longest continuous live window was 8 s.
//! This suite streams for MINUTES through the real isolated graph and
//! RECORDS, at a fixed sampling interval:
//!
//! * memory — VmRSS of the frontend process (the sink runs in-process)
//!   plus VmRSS of every daemon child (pipewire, wireplumber,
//!   pw-cat);
//! * CPU — utime+stime of the frontend process (cumulative and the
//!   per-window percentage) and of every daemon child;
//! * packet loss — the sink's StreamCounters (packets delivered/dropped,
//!   frames dropped, buffers dequeued/released);
//! * callback latency — process_ns_total / process_ns_max of the
//!   frontend's real-time process callback;
//! * resource usage — open file descriptors of the frontend process.
//!
//! Regression guards (failures are failures, not warnings):
//! * delivery is continuous — packets advance in EVERY sampling window;
//! * zero packet loss at the sink, zero frames dropped, every dequeued
//!   PipeWire buffer released (the same invariants as the other suites);
//! * the real-time callback stays bounded (max < 2 ms per call);
//! * no memory growth at the frontend (last-window mean within 5 MB of
//!   the first-window mean; total span within 10 MB);
//! * the open-fd count stays stable (no fd leak: within 5 of the
//!   first window);
//! * the delivered sample rate averages the nominal 16 kHz within 2%.
//!
//! The soak is `#[ignore]`d (minutes-long); run it explicitly:
//! ASHA_REQUIRE_LIVE_PW=1 ASHA_SOAK_SECONDS=120 \
//! cargo test -p asha-sink --features pipewire --test pw_live_soak -- \
//! --ignored --test-threads=1
//! Samples are printed (and, with ASHA_SOAK_OUT=<path>, written as JSON).
#![cfg(feature = "pipewire")]

fn legacy_policy() -> asha_sink::config::SilencePolicy {
    // The pause-hold policy: legacy (no hold) for the live
    // Pipeline tests — they exercise the data path, not the hold.
    asha_sink::config::SilencePolicy::legacy()
}

#[path = "common/live_graph.rs"]
mod live_graph;

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_sink::audio::RawS16;
use asha_sink::buffer::{Buffer, BufferStats};
use asha_sink::pw::PwRuntime;
use live_graph::{wait_for, write_wav, LiveGraph};

const RATE: u32 = 16_000;

/// The soak verifies STABILITY, not content: packets are NOT retained
/// (a growing capture Vec would show up in VmRSS and mask real frontend
/// Behavior) — the StreamCounters carry every number the guards need.
struct CaptureBuffer {
    slot: RawS16,
    stats: BufferStats,
}

impl Buffer for CaptureBuffer {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        Some(&mut self.slot)
    }
    fn send_buffer(&mut self) {}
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

/// KB resident + cumulative CPU ticks of a process.
fn proc_rss_kb_and_ticks(statm_path: &str, stat_path: &str) -> Option<(u64, u64)> {
    let rss_kb = fs::read_to_string(statm_path)
        .ok()?
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()?
        * 4; // statm page 2 = resident pages; 4 KB pages
    let stat = fs::read_to_string(stat_path).ok()?;
    // Fields 14/15 (utime/stime), 1-indexed after the comm field
    let after_paren = stat.rfind(')')? + 2;
    let fields: Vec<&str> = stat[after_paren..].split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some((rss_kb, utime + stime))
}

#[derive(serde::Serialize)]
struct Sample {
    t_s: f64,
    frontend_rss_kb: u64,
    frontend_cpu_ticks: u64,
    frontend_cpu_pct_window: f64,
    frontend_fds: usize,
    packets_total: u64,
    packets_window: u64,
    samples_total: u64,
    packets_dropped_no_slot: u64,
    frames_dropped: u64,
    buffers_dequeued: u64,
    buffers_released: u64,
    process_ns_total: u64,
    process_ns_max: u64,
    child_rss_kb: Vec<(String, u64)>,
    child_cpu_pct_window: Vec<(String, f64)>,
}

#[test]
#[ignore = "minutes-long soak; run explicitly for verification (see module docs)"]
fn live_soak_records_stability_over_minutes_of_streaming() {
    let seconds: u64 = std::env::var("ASHA_SOAK_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(120);
    let interval: u64 = std::env::var("ASHA_SOAK_INTERVAL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    assert!(seconds >= 30, "a soak shorter than 30 s is not a soak");

    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let rt = PwRuntime::start().expect("pw runtime");
    let buffer: Arc<Mutex<Box<dyn Buffer>>> = Arc::new(Mutex::new(Box::new(CaptureBuffer {
        slot: RawS16::default(),
        stats: BufferStats::default(),
    })));
    let counters = rt
        .add_stream("asha_soak", "Live Test Aid", buffer, legacy_policy())
        .ok()
        .expect("add_stream");
    graph
        .wait_node("asha_soak", Duration::from_secs(10))
        .expect("sink node registered");

    // The producer must outlast the soak: a sine at the native rate.
    // The sampling loop can overshoot `seconds` by up to one interval;
    // The producer must still be playing through the LAST sample or the
    // Delivered-rate guard would divide by idle time.
    let n = (seconds + interval + 2) as usize * RATE as usize;
    let l: Vec<i16> = (0..n)
        .map(|i| {
            (12000.0 + 9000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / RATE as f64).sin())
                as i16
        })
        .collect();
    let r: Vec<i16> = (0..n)
        .map(|i| {
            (-8000.0 - 7000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / RATE as f64).sin())
                as i16
        })
        .collect();
    let wav = graph.path().join("soak.wav");
    write_wav(&wav, RATE, &l, &r);
    let mut producer = graph.play(&wav, "asha_soak");

    wait_for(
        || counters.snapshot().stream_starts >= 1,
        Duration::from_secs(20),
        "STREAMING",
    );

    let pid = std::process::id();
    let clk_tck: u64 = 100; // Linux userspace ABI: CLK_TCK == 100
    let mut samples: Vec<Sample> = Vec::new();
    let mut last_cpu = None;
    let mut last_child_cpu: std::collections::HashMap<String, u64> = Default::default();
    let start = Instant::now();

    // Child procs of this test: the graph's daemon set (pipewire, wp, pw-cat)
    let child_pids = || -> Vec<(String, u32)> {
        let self_pid = std::process::id();
        let mut out = Vec::new();
        if let Ok(dir) = fs::read_dir("/proc") {
            for e in dir.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(pid) = name.parse::<u32>() else {
                    continue;
                };
                if pid == self_pid {
                    continue;
                }
                // Cmdline is NUL-separated WITHOUT a trailing newline;
                // It must be read as bytes (read_to_string rejects NULs).
                let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
                    continue;
                };
                let argv0 = std::str::from_utf8(&cmdline)
                    .ok()
                    .and_then(|c| c.split('\0').next())
                    .unwrap_or("");
                let short = argv0.rsplit('/').next().unwrap_or(argv0);
                if matches!(short, "pipewire" | "wireplumber" | "pw-cat") {
                    out.push((short.to_string(), pid));
                }
            }
        }
        out
    };

    while start.elapsed().as_secs() < seconds {
        std::thread::sleep(Duration::from_secs(interval));
        let (rss, ticks) =
            proc_rss_kb_and_ticks(&format!("/proc/{pid}/statm"), &format!("/proc/{pid}/stat"))
                .expect("self /proc");
        let fds = fs::read_dir(format!("/proc/{pid}/fd"))
            .map(|d| d.count())
            .unwrap_or(0);
        let cpu_pct = match last_cpu {
            Some(prev) => {
                (ticks.saturating_sub(prev)) as f64 * 100.0 / (clk_tck as f64 * interval as f64)
            }
            None => 0.0,
        };
        last_cpu = Some(ticks);
        let c = counters.snapshot();
        let prev_packets = samples.last().map(|s| s.packets_total).unwrap_or(0);
        let mut child_rss = Vec::new();
        let mut child_cpu = Vec::new();
        for (name, cpid) in child_pids() {
            if let Some((crss, cticks)) = proc_rss_kb_and_ticks(
                &format!("/proc/{cpid}/statm"),
                &format!("/proc/{cpid}/stat"),
            ) {
                let prev = last_child_cpu.get(&name).copied().unwrap_or(cticks);
                let pct = (cticks.saturating_sub(prev)) as f64 * 100.0
                    / (clk_tck as f64 * interval as f64);
                last_child_cpu.insert(name.clone(), cticks);
                child_rss.push((name.clone(), crss));
                child_cpu.push((name, pct));
            }
        }
        let s = Sample {
            t_s: start.elapsed().as_secs_f64(),
            frontend_rss_kb: rss,
            frontend_cpu_ticks: ticks,
            frontend_cpu_pct_window: cpu_pct,
            frontend_fds: fds,
            packets_total: c.packets_delivered,
            packets_window: c.packets_delivered.saturating_sub(prev_packets),
            samples_total: c.samples_received,
            packets_dropped_no_slot: c.packets_dropped_no_slot,
            frames_dropped: c.frames_dropped_planes + c.frames_dropped_size,
            buffers_dequeued: c.buffers_dequeued,
            buffers_released: c.buffers_released,
            process_ns_total: c.process_ns_total,
            process_ns_max: c.process_ns_max,
            child_rss_kb: child_rss,
            child_cpu_pct_window: child_cpu,
        };
        eprintln!(
            "t={:6.1}s rss={:6}KB cpu={:5.1}% fds={:3} pkts={:5} (+{:4}) drops={:3} cb_max={:6}µs children={:?}",
            s.t_s, s.frontend_rss_kb, s.frontend_cpu_pct_window, s.frontend_fds,
            s.packets_total, s.packets_window, s.packets_dropped_no_slot,
            s.process_ns_max / 1000,
            s.child_rss_kb
        );
        samples.push(s);
    }

    // Stop the producer (it still has margin) and let delivery settle.
    let _ = producer.kill();
    let _ = producer.wait();

    // ---- regression guards -------------------------------------------------
    assert!(samples.len() >= 3, "not enough samples: {}", samples.len());
    // Continuous delivery in every window.
    for s in &samples {
        assert!(
            s.packets_window > 0,
            "delivery stalled at t={:.1}s (no packets in a {interval}s window)",
            s.t_s
        );
    }
    // Packet loss / buffer accounting.
    let last = samples.last().unwrap();
    assert_eq!(
        last.packets_dropped_no_slot, 0,
        "packets dropped at the sink"
    );
    assert_eq!(last.frames_dropped, 0, "frames dropped");
    assert_eq!(
        last.buffers_dequeued, last.buffers_released,
        "PipeWire buffer leak"
    );
    // Callback latency bound.
    assert!(
        last.process_ns_max < 2_000_000,
        "real-time callback took {} µs (max) — exceeds the 2 ms bound",
        last.process_ns_max / 1000
    );
    // Delivered rate: total samples / elapsed ≈ 16 kHz (±2%).
    let elapsed = last.t_s;
    let delivered_rate = last.samples_total as f64 / elapsed;
    assert!(
        ((delivered_rate - RATE as f64).abs() / RATE as f64) < 0.02,
        "delivered rate {delivered_rate:.0} Hz is not within 2% of {RATE}"
    );
    // Memory: no growth at the frontend.
    let first_mean = samples
        .iter()
        .take(3)
        .map(|s| s.frontend_rss_kb)
        .sum::<u64>()
        / 3;
    let last_mean = samples
        .iter()
        .rev()
        .take(3)
        .map(|s| s.frontend_rss_kb)
        .sum::<u64>()
        / 3;
    let span = samples.iter().map(|s| s.frontend_rss_kb).max().unwrap()
        - samples.iter().map(|s| s.frontend_rss_kb).min().unwrap();
    assert!(
        last_mean.saturating_sub(first_mean) < 5_000,
        "frontend RSS grew {} KB (first mean {first_mean} KB, last mean {last_mean} KB)",
        last_mean.saturating_sub(first_mean)
    );
    assert!(span < 10_000, "frontend RSS span {span} KB exceeds 10 MB");
    // Fd stability.
    let fd0 = samples[0].frontend_fds;
    let fd_last = last.frontend_fds;
    assert!(
        fd_last.abs_diff(fd0) <= 5,
        "open fds changed {fd0} -> {fd_last} (fd leak?)"
    );

    if let Ok(out) = std::env::var("ASHA_SOAK_OUT") {
        let path = std::path::Path::new(&out);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, serde_json::to_string_pretty(&samples).expect("json"))
            .expect("write soak samples");
        eprintln!("soak samples written to {out}");
    }
    eprintln!(
        "soak summary: {} windows over {elapsed:.0}s, {} packets, {} samples, max callback {} µs, RSS {}→{} KB",
        samples.len(),
        last.packets_total,
        last.samples_total,
        last.process_ns_max / 1000,
        samples[0].frontend_rss_kb,
        last.frontend_rss_kb
    );
}
