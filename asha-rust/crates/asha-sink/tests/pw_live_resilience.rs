// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the frontend does when PipeWire is absent or dies.
//!
//! The C++ `pw/Thread.cxx` connects ONCE at startup, has no core error
//! Handler and no reconnect: with no daemon it dereferences a null core;
//! With a daemon that dies later the streams just stop. The Rust
//! Frontend must be at least as safe: never panic or hang, shut down
//! Promptly, and report the problem. (It deliberately does NOT
//! Reconnect: the sink process is supervised and restarted by the
//! Manager, exactly as with the C++ sink.)
#![cfg(feature = "pipewire")]

fn legacy_policy() -> asha_sink::config::SilencePolicy {
    // The pause-hold policy: legacy (no hold) for the live
    // Pipeline tests — they exercise the data path, not the hold.
    asha_sink::config::SilencePolicy::legacy()
}

#[path = "common/live_graph.rs"]
mod live_graph;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_sink::audio::RawS16;
use asha_sink::buffer::{Buffer, BufferStats};
use asha_sink::pw::PwRuntime;
use live_graph::{wait_for, write_wav, LiveGraph};

struct CountingBuffer {
    slot: RawS16,
    packets: Arc<AtomicU64>,
    stats: BufferStats,
}
impl Buffer for CountingBuffer {
    fn next_buffer(&mut self) -> Option<&mut RawS16> {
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

fn counting() -> (Arc<Mutex<Box<dyn Buffer>>>, Arc<AtomicU64>) {
    let packets = Arc::new(AtomicU64::new(0));
    (
        Arc::new(Mutex::new(Box::new(CountingBuffer {
            slot: RawS16::default(),
            packets: Arc::clone(&packets),
            stats: BufferStats::default(),
        }))),
        packets,
    )
}

#[test]
fn an_absent_daemon_never_panics_or_hangs() {
    // No PipeWire socket anywhere: a runtime dir that exists but is empty.
    let dir = tempfile::tempdir().unwrap();
    let saved: Vec<_> = ["XDG_RUNTIME_DIR", "PIPEWIRE_REMOTE", "PIPEWIRE_RUNTIME_DIR"]
        .iter()
        .map(|k| (*k, std::env::var(k).ok()))
        .collect();
    std::env::set_var("XDG_RUNTIME_DIR", dir.path());
    std::env::remove_var("PIPEWIRE_REMOTE");
    std::env::remove_var("PIPEWIRE_RUNTIME_DIR");

    let t = Instant::now();
    let mut rt = PwRuntime::start().expect("starting the runtime itself must not fail");
    let (buffer, packets) = counting();
    // Registering a stream with no daemon is harmless (error or accepted-and-ignored).
    let _ = rt.add_stream("asha_nodaemon", "No Daemon", buffer, legacy_policy());
    std::thread::sleep(Duration::from_millis(500));
    rt.shutdown();
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "start->shutdown took {:?}",
        t.elapsed()
    );
    assert_eq!(packets.load(Ordering::Relaxed), 0);
    for (k, v) in saved {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
}

#[test]
fn a_daemon_that_dies_mid_stream_leaves_a_runtime_that_shuts_down_promptly() {
    let Some(mut graph) = LiveGraph::start(16_000, 1024) else {
        return;
    };
    let mut rt = PwRuntime::start().expect("pw runtime");
    let (buffer, packets) = counting();
    let counters = rt
        .add_stream("asha_dies", "Dies", buffer, legacy_policy())
        .ok()
        .expect("add_stream");
    graph
        .wait_node("asha_dies", Duration::from_secs(10))
        .expect("node");
    let n = 20 * 16_000;
    let (l, r): (Vec<i16>, Vec<i16>) = (
        (0..n).map(|i| (i % 9_000 + 1) as i16).collect(),
        (0..n).map(|i| -((i % 9_000 + 1) as i16)).collect(),
    );
    let wav = graph.path().join("long.wav");
    write_wav(&wav, 16_000, &l, &r);
    let mut producer = graph.play(&wav, "asha_dies");
    wait_for(
        || packets.load(Ordering::Relaxed) > 50,
        Duration::from_secs(20),
        "audio flowing",
    );

    // The daemon is killed while audio is flowing.
    graph.kill_pipewire();
    std::thread::sleep(Duration::from_millis(1500));
    let frozen = packets.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        packets.load(Ordering::Relaxed),
        frozen,
        "no audio without a daemon"
    );
    let c = counters.snapshot();
    assert_eq!(
        c.buffers_dequeued, c.buffers_released,
        "no buffer leaked by the disconnect: {c:?}"
    );

    // Shutdown is prompt and clean even though the core is gone.
    let t = Instant::now();
    rt.shutdown();
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "shutdown took {:?}",
        t.elapsed()
    );
    let _ = producer.kill();
    let _ = producer.wait();
}
