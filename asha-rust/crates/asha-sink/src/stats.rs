// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sink's once-a-second statistics line (the C++ `pipewire_sink.cxx`
//! `stat_timer`).
//!
//! This is NOT a debug print: the manager's packet-loss engine parses
//! It (`REGEX.RING_PATTERN`, capture order `occupancy, high,
//! Ring_drop, ring_tot, adapt_drop, adapt_tot, silence, silence_tot`)
//! To decide latency adjustments and reconnects, and the `Rssi:` tail
//! Is optional. The line format is therefore a compatibility contract.
//!
//! Differences from the C++ (documented in _AUDIO_CORRECTNESS):
//! * per-second deltas saturate at 0 instead of wrapping when a total
//!   moves backwards (the C++ source itself notes that removing a side
//!   makes the summed counters "appear to have gone backwards, and can
//!   print garbage"; a wrapped delta would read as ~1.8e19 drops);
//! * `Rssi:` prints `0, 0` — the Rust sink core has no RSSI source (the
//!   c++ also printed `0, 0` whenever no side reported one).

use asha_core::poison::PoisonPolicy;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::aggregator::Aggregator;

/// Sums over every live device pipeline (`Asha::Occupancy` …).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SinkTotals {
    pub has_device: bool,
    pub occupancy: usize,
    pub occupancy_high: usize,
    pub ring_dropped: usize,
    pub failed_writes: usize,
    pub silence: usize,
    pub gate_dropped: usize,
    pub forwarding_held: bool,
}

/// The exact C++ line (without the trailing newline):
///
/// `Ring Occupancy: <occ> High: <high> Ring Dropped: <Δ> Total: <n>
/// Adapter Dropped: <Δ> Total: <n> Silence: <Δ> Total: <n> Gate:
/// HELD|OPEN Gate Dropped: <Δ> Total: <n> Rssi: <l>, <r>`
pub fn format_stats_line(prev: &SinkTotals, cur: &SinkTotals, rssi: (i16, i16)) -> String {
    format!(
        "Ring Occupancy: {} High: {} Ring Dropped: {} Total: {} \
         Adapter Dropped: {} Total: {} Silence: {} Total: {} \
         Gate: {} Gate Dropped: {} Total: {} Rssi: {}, {}",
        cur.occupancy,
        cur.occupancy_high,
        cur.ring_dropped.saturating_sub(prev.ring_dropped),
        cur.ring_dropped,
        cur.failed_writes.saturating_sub(prev.failed_writes),
        cur.failed_writes,
        cur.silence.saturating_sub(prev.silence),
        cur.silence,
        if cur.forwarding_held { "HELD" } else { "OPEN" },
        cur.gate_dropped.saturating_sub(prev.gate_dropped),
        cur.gate_dropped,
        rssi.0,
        rssi.1,
    )
}

/// The reporter thread (the C++ `g_timeout_add(1000,...)`): prints
/// The line every `interval` while at least one device exists, and
/// Stops promptly (no sleeping past shutdown).
pub struct StatsReporter {
    stop: Arc<(Mutex<bool>, Condvar)>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl StatsReporter {
    pub fn start<W: Write + Send + 'static>(
        aggregator: Arc<Aggregator>,
        interval: Duration,
        mut out: W,
    ) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let running = Arc::new(AtomicBool::new(true));
        let (stop_t, running_t) = (Arc::clone(&stop), Arc::clone(&running));
        let spawned = std::thread::Builder::new()
            .name("asha stats".into())
            .spawn(move || {
                // `prev` advances only when a line is printed (the C++
                // Statics are updated inside `if (a.HasDevice)`).
                let mut prev = SinkTotals::default();
                loop {
                    {
                        let (lock, cv) = &*stop_t;
                        let guard = lock.lock_recover();
                        let (guard, _) = cv
                            .wait_timeout_while(guard, interval, |stopped| !*stopped)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if *guard {
                            break;
                        }
                    }
                    let cur = aggregator.totals();
                    if cur.has_device {
                        let line = format_stats_line(&prev, &cur, (0, 0));
                        // A closed stdout must not kill the sink.
                        let _ = writeln!(out, "{line}");
                        let _ = out.flush();
                        prev = cur;
                    }
                }
                running_t.store(false, Ordering::SeqCst);
            });
        let thread = match spawned {
            Ok(thread) => Some(thread),
            Err(e) => {
                running.store(false, Ordering::SeqCst);
                tracing::error!("asha-sink: could not spawn stats reporter thread: {e}");
                None
            }
        };
        Self {
            stop,
            running,
            thread,
        }
    }

    /// Stop and join (bounded by one wake-up).
    pub fn stop(&mut self) {
        {
            let (lock, cv) = &*self.stop;
            *lock.lock_recover() = true;
            cv.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

impl Drop for StatsReporter {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(
        occ: usize,
        high: usize,
        ring: usize,
        failed: usize,
        sil: usize,
        gate: usize,
        held: bool,
    ) -> SinkTotals {
        SinkTotals {
            has_device: true,
            occupancy: occ,
            occupancy_high: high,
            ring_dropped: ring,
            failed_writes: failed,
            silence: sil,
            gate_dropped: gate,
            forwarding_held: held,
        }
    }

    #[test]
    fn line_matches_the_cpp_format_exactly() {
        let prev = totals(0, 0, 4, 2, 10, 0, false);
        let cur = totals(3, 5, 9, 2, 17, 6, true);
        assert_eq!(
            format_stats_line(&prev, &cur, (0, 0)),
            "Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 \
             Adapter Dropped: 0 Total: 2 Silence: 7 Total: 17 \
             Gate: HELD Gate Dropped: 6 Total: 6 Rssi: 0, 0"
        );
    }

    #[test]
    fn a_backwards_total_saturates_instead_of_wrapping() {
        // A side was removed: the summed counter went backwards.
        let prev = totals(0, 0, 100, 50, 80, 9, false);
        let cur = totals(0, 0, 40, 10, 20, 3, false);
        let line = format_stats_line(&prev, &cur, (0, 0));
        assert!(line.contains("Ring Dropped: 0 Total: 40"), "{line}");
        assert!(line.contains("Adapter Dropped: 0 Total: 10"), "{line}");
        assert!(line.contains("Silence: 0 Total: 20"), "{line}");
        assert!(line.contains("Gate Dropped: 0 Total: 3"), "{line}");
    }
}
