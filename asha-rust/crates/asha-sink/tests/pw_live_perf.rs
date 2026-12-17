// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Live PipeWire resource / timing profile of the Rust frontend
//!. LIVE graph measurements (real daemon, WirePlumber and
//! A real producer); the sink side is a plain capture buffer, so these
//! Numbers exclude Bluetooth/G.722 (see `pw_live_pipeline` for those).
//!
//! The assertions are regression guards on properties that must hold
//! (no allocation on the real-time thread, no resource growth, no buffer
//! Imbalance); the *timings* are only recorded, never asserted as
//! Real-time claims. Set `ASHA_PERF_OUT=/path/file.json` to keep the numbers.
#![cfg(feature = "pipewire")]

fn legacy_policy() -> asha_sink::config::SilencePolicy {
    // The pause-hold policy: legacy (no hold) for the live
    // Pipeline tests — they exercise the data path, not the hold.
    asha_sink::config::SilencePolicy::legacy()
}

#[path = "common/live_graph.rs"]
mod live_graph;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_sink::audio::RawS16;
use asha_sink::buffer::{Buffer, BufferStats};
use asha_sink::pw::PwRuntime;
use live_graph::{wait_for, write_wav, LiveGraph};

thread_local! {
    /// Set on the PipeWire DATA thread (the first time it calls into the
    /// Buffer); const-initialized, no destructor => safe to read inside
    /// The allocator.
    static ON_RT_THREAD: Cell<bool> = const { Cell::new(false) };
}
static RT_ALLOCS: AtomicU64 = AtomicU64::new(0);
static RT_ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

struct CountingAllocator;
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ON_RT_THREAD.with(Cell::get) {
            RT_ALLOCS.fetch_add(1, Ordering::Relaxed);
            RT_ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ON_RT_THREAD.with(Cell::get) {
            RT_ALLOCS.fetch_add(1, Ordering::Relaxed);
            RT_ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        }
        System.realloc(ptr, layout, new_size)
    }
}
#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Counts packets without allocating (so the RT-thread allocation count
/// Measures the FRONTEND, not the test double).
struct CountingBuffer {
    slot: RawS16,
    packets: Arc<AtomicU64>,
    stats: BufferStats,
}
impl Buffer for CountingBuffer {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
        ON_RT_THREAD.with(|f| f.set(true));
        Some(&mut self.slot)
    }
    fn send_buffer(&mut self) {
        self.packets.fetch_add(1, Ordering::Relaxed);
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

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// Threads owned by the test / ASHA runtime rather than libpipewire's
/// client library. libpipewire spawns its data loop and (on newer
/// stacks) its module-rt helper lazily when a stream is created; those
/// are PipeWire's own threads and must not be attributed to the ASHA
/// runtime's per-stream behavior.
fn frontend_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
            let name = comm.trim();
            name != "module-rt" && !name.starts_with("data-loop.")
        })
        .count()
}

fn cpu_seconds() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    t(ru.ru_utime) + t(ru.ru_stime)
}

#[test]
fn live_resource_and_timing_profile() {
    const RATE: u32 = 16_000;
    let Some(graph) = LiveGraph::start(RATE, 1024) else {
        return;
    };
    let threads_before = threads();
    let t0 = Instant::now();
    let mut rt = PwRuntime::start().expect("pw runtime");
    let start_ms = t0.elapsed().as_secs_f64() * 1e3;
    let threads_runtime = threads();
    let frontend_runtime = frontend_threads();

    let mut rows = Vec::new();
    for quantum in [32u32, 320, 1024, 4096] {
        graph.force_quantum(quantum);
        let name = format!("asha_perf{quantum}");
        let packets = Arc::new(AtomicU64::new(0));
        let buffer: Arc<Mutex<Box<dyn Buffer>>> = Arc::new(Mutex::new(Box::new(CountingBuffer {
            slot: RawS16::default(),
            packets: Arc::clone(&packets),
            stats: BufferStats::default(),
        })));

        // Registration latency (poll resolution 50 ms).
        let t = Instant::now();
        let counters = rt
            .add_stream(&name, "Perf", buffer, legacy_policy())
            .ok()
            .expect("add_stream");
        graph
            .wait_node(&name, Duration::from_secs(10))
            .expect("node");
        let register_ms = t.elapsed().as_secs_f64() * 1e3;
        let threads_stream = threads();
        let frontend_stream = frontend_threads();

        // 14 s of audio; measure the steady state in the middle.
        let n = 14 * RATE as usize;
        let l: Vec<i16> = (0..n).map(|i| ((i * 37) % 20_000 + 1) as i16).collect();
        let r: Vec<i16> = (0..n).map(|i| -(((i * 53) % 20_000 + 1) as i16)).collect();
        let wav = graph.path().join(format!("perf{quantum}.wav"));
        write_wav(&wav, RATE, &l, &r);
        let mut producer = graph.play(&wav, &name);
        wait_for(
            || counters.snapshot().stream_starts >= 1,
            Duration::from_secs(20),
            "STREAMING",
        );
        std::thread::sleep(Duration::from_millis(1500)); // settle

        let (rss0, cpu0, w0) = (rss_kb(), cpu_seconds(), Instant::now());
        let (c0, a0, ab0, p0) = (
            counters.snapshot(),
            RT_ALLOCS.load(Ordering::Relaxed),
            RT_ALLOC_BYTES.load(Ordering::Relaxed),
            packets.load(Ordering::Relaxed),
        );
        std::thread::sleep(Duration::from_secs(8));
        let wall = w0.elapsed().as_secs_f64();
        let (rss1, cpu1) = (rss_kb(), cpu_seconds());
        let (c1, a1, ab1, p1) = (
            counters.snapshot(),
            RT_ALLOCS.load(Ordering::Relaxed),
            RT_ALLOC_BYTES.load(Ordering::Relaxed),
            packets.load(Ordering::Relaxed),
        );
        let calls = c1.process_calls - c0.process_calls;
        let mean_us =
            (c1.process_ns_total - c0.process_ns_total) as f64 / calls.max(1) as f64 / 1e3;
        let period_us = quantum as f64 / RATE as f64 * 1e6;
        let row = serde_json::json!({
            "quantum": quantum,
            "period_us": period_us,
            "register_ms": register_ms,
            "window_s": wall,
            "process_calls": calls,
            "buffers": c1.buffers_dequeued - c0.buffers_dequeued,
            "mean_callback_us": mean_us,
            "max_callback_us_since_start": c1.process_ns_max as f64 / 1e3,
            "callback_load_percent": mean_us / period_us * 100.0,
            "rt_allocs_in_window": a1 - a0,
            "rt_alloc_bytes_in_window": ab1 - ab0,
            "packets_in_window": p1 - p0,
            "packets_expected": wall * RATE as f64 / 320.0,
            "process_cpu_percent": (cpu1 - cpu0) / wall * 100.0,
            "rss_kb_before": rss0, "rss_kb_after": rss1,
            "threads_before_stream": threads_runtime, "threads_with_stream": threads_stream,
            "frontend_threads_before_stream": frontend_runtime,
            "frontend_threads_with_stream": frontend_stream,
        });
        eprintln!("PERF {row}");

        // Regression guards (properties, not real-time claims).
        assert_eq!(
            a1 - a0,
            0,
            "quantum {quantum}: the real-time thread must not allocate in steady state"
        );
        // The two counters are separate relaxed atomics: the snapshot
        // loads dequeued before released, so an in-flight callback can
        // make `a1 - b1` or `a0 - b0` transiently +/-1. Compute the
        // balance in signed arithmetic (no u64 underflow) and allow one
        // in-flight buffer; a real leak grows the balance by the whole
        // window (hundreds of buffers).
        let outstanding = |c: asha_sink::pw::StreamCountersSnapshot| -> i128 {
            i128::from(c.buffers_dequeued) - i128::from(c.buffers_released)
        };
        let balance_delta = outstanding(c1) - outstanding(c0);
        assert!(
            balance_delta.abs() <= 1,
            "quantum {quantum}: buffer dequeue/release balance drifted by {balance_delta}"
        );
        assert!(
            rss1 <= rss0 + 4096,
            "quantum {quantum}: RSS grew {} kB in 8 s",
            rss1 as i64 - rss0 as i64
        );
        assert!(
            frontend_stream <= frontend_runtime + 1,
            "a stream must not spawn frontend threads"
        );
        let got = (p1 - p0) as f64;
        assert!(
            got >= row["packets_expected"].as_f64().unwrap() * 0.9,
            "quantum {quantum}: packet rate {got}"
        );
        assert!(
            mean_us < period_us * 0.5,
            "quantum {quantum}: mean callback {mean_us:.1} us of a {period_us:.0} us period"
        );
        rows.push(row);

        let _ = producer.kill();
        let _ = producer.wait();
        // Restart: remove + recreate the stream.
        let t = Instant::now();
        rt.remove_stream(&name).ok().unwrap();
        assert!(graph.wait_node_gone(&name, Duration::from_secs(5)));
        let remove_ms = t.elapsed().as_secs_f64() * 1e3;
        rows.last_mut().unwrap()["remove_ms"] = remove_ms.into();
    }

    let t = Instant::now();
    rt.shutdown();
    let shutdown_ms = t.elapsed().as_secs_f64() * 1e3;
    let out = serde_json::json!({
        "environment": "LIVE PipeWire graph (isolated daemon + WirePlumber), capture-only sink buffer",
        "graph_rate": RATE,
        "runtime_start_ms": start_ms,
        "threads_before_runtime": threads_before,
        "shutdown_ms": shutdown_ms,
        "rows": rows,
    });
    eprintln!("PERF-SUMMARY {out}");
    if let Ok(path) = std::env::var("ASHA_PERF_OUT") {
        std::fs::write(path, serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
    assert!(shutdown_ms < 3000.0, "shutdown took {shutdown_ms} ms");
}
