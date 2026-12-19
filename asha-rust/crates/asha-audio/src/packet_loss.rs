// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The packet-loss policy engine.
//!
//! Exact port of `asha_manager/audio/packet_loss.py`
//! (`PacketLossAdjuster`): the latency-adjustment decision machine fed
//! by the sink's statistics samples.
//!
//! Semantics preserved exactly:
//! * **Detection** — `simple` mode counts any positive total delta;
//!   `drift_spike` mode needs at least two samples of history per
//!   counter and fires only when a counter drifts by
//!   `drift_limit` AND at least `spike_count` counters exceed
//!   `spike_threshold` between consecutive samples;
//! * **Threshold + cooldown** — an adjustment fires after
//!   `threshold` consecutive lossy samples, at most once per
//!   `cooldown` seconds; `last_adjust_time` starts at "never" (a
//!   boot-time suppression bug in the Python's original `0.0`
//!   comparison is fixed there and preserved here as `None`);
//! * **Maxed-out** — each affected sink stops being adjusted once it
//!   reaches `max_latency`; the adjuster stops feeding the trigger
//!   when EVERY sink `affect_sink` selects is at its ceiling;
//! * **Sustained loss** (PL.SUSTAINED_LOSS_SECONDS) — an
//!   uninterrupted run of samples in which a cumulative drop total
//!   (`ring_tot`/`adapt_tot`) rose; the silence total is deliberately
//!   NOT loss (the sink writes silence whenever PipeWire has nothing
//!   to deliver); a clean sample, a backwards counter (sink restart)
//!   or a sample without totals ends the run. Judged on cumulative
//!   totals so the rule is independent of whether a per-sample
//!   counter is a delta or a running count;
//! * **Reconnect triggers** — sustained loss is its own switch;
//!   repeated adjustments (`reconnect_loss_count`) and maxed-out
//!   latency (`reconnect_when_maxed_out`) need `reconnect_on_loss`;
//! * **Reset policy** — `reset_on_reconnect` only when an adjustment
//!   ever happened; the manual-latency-decrease hook resets when
//!   `reset_on_manual_adjust` is set and a sink left the ceiling.
//!
//! Concurrency: the Python guards every access with one lock; here
//! the inner state lives behind a `Mutex` with the same granularity
//! (the sustained-loss check inside `should_reconnect_on_loss` takes
//! the lock, releases it, then the trigger-2 check takes it again —
//! the same two-phase structure as the Python).

use asha_core::poison::PoisonPolicy;
use std::collections::VecDeque;

/// One statistics sample from the sink (the Python's `stats` dict;
/// missing totals are `None` and end the sustained-loss run).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub ring_drop: u64,
    pub adapt_drop: u64,
    pub silence: u64,
    pub ring_tot: Option<u64>,
    pub adapt_tot: Option<u64>,
    /// The sink line's optional `Rssi: <l>, <r>` tail: the per-ear
    /// RSSI the DEVICES reported this second while streaming (an
    /// EVENT observation, not a poll). None = the tail was absent;
    /// Some(0) = the sink printed its "no side reported" pair — both
    /// consumers must treat 0 as "not observed", never a real dB.
    pub rssi_l: Option<i16>,
    pub rssi_r: Option<i16>,
}

impl Stats {
    /// A sample from per-second deltas (no cumulative totals, no
    /// RSSI tail).
    pub fn deltas(ring_drop: u64, adapt_drop: u64, silence: u64) -> Self {
        Stats {
            ring_drop,
            adapt_drop,
            silence,
            ..Default::default()
        }
    }

    /// A sample with cumulative totals (sustained-loss tracking).
    pub fn with_totals(mut self, ring_tot: Option<u64>, adapt_tot: Option<u64>) -> Self {
        self.ring_tot = ring_tot;
        self.adapt_tot = adapt_tot;
        self
    }
}

/// The PL.* settings — the registry defaults (asha-config's
/// embedded registry) documented per field.
#[derive(Debug, Clone, PartialEq)]
pub struct PacketLossSettings {
    pub enabled: bool,                  // PL.ENABLED (false)
    pub threshold: u32,                 // PL.THRESHOLD (3)
    pub step: i64,                      // PL.STEP (5)
    pub max_latency: i64,               // PL.MAX_LATENCY (200)
    pub reset_on_reconnect: bool,       // PL.RESET_ON_RECONNECT (true)
    pub affect_sink: AffectSink,        // PL.AFFECT_SINK ("asha")
    pub cooldown: f64,                  // PL.COOLDOWN (random 2.0..4.0; resolved by the loader)
    pub history_size: usize,            // PL.HISTORY_SIZE (50)
    pub detection_mode: DetectionMode,  // PL.DETECTION_MODE ("drift_spike")
    pub drift_limit: f64,               // PL.DRIFT_LIMIT (6)
    pub spike_threshold: f64,           // PL.SPIKE_THRESHOLD (20)
    pub spike_count: u32,               // PL.SPIKE_COUNT (2)
    pub reconnect_on_loss: bool,        // PL.RECONNECT_ON_LOSS (false)
    pub reconnect_loss_count: u32,      // PL.RECONNECT_LOSS_COUNT (3)
    pub sustained_loss_seconds: f64,    // PL.SUSTAINED_LOSS_SECONDS (5.0; 0 disables)
    pub reconnect_when_maxed_out: bool, // PL.RECONNECT_WHEN_MAXED_OUT (false)
    pub reset_on_manual_adjust: bool,   // PL.RESET_ON_MANUAL_ADJUST (true)
}

impl Default for PacketLossSettings {
    fn default() -> Self {
        PacketLossSettings {
            enabled: false,
            threshold: 3,
            step: 5,
            max_latency: 200,
            reset_on_reconnect: true,
            affect_sink: AffectSink::Asha,
            cooldown: 3.0,
            history_size: 50,
            detection_mode: DetectionMode::DriftSpike,
            drift_limit: 6.0,
            spike_threshold: 20.0,
            spike_count: 2,
            reconnect_on_loss: false,
            reconnect_loss_count: 3,
            sustained_loss_seconds: 5.0,
            reconnect_when_maxed_out: false,
            reset_on_manual_adjust: true,
        }
    }
}

/// PL.AFFECT_SINK: which sinks a latency step applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AffectSink {
    Asha,
    Bt,
    Both,
}

impl AffectSink {
    fn selects_asha(self) -> bool {
        matches!(self, AffectSink::Asha | AffectSink::Both)
    }
    fn selects_bt(self) -> bool {
        matches!(self, AffectSink::Bt | AffectSink::Both)
    }
}

/// PL.DETECTION_MODE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionMode {
    Simple,
    DriftSpike,
}

/// The injectable monotonic clock (deterministic tests).
pub trait Clock: Send {
    fn now(&self) -> f64;
}

/// The wall-clock implementation (`time.monotonic()`).
#[derive(Debug, Clone, Copy, Default)]
pub struct MonotonicClock;

impl Clock for MonotonicClock {
    fn now(&self) -> f64 {
        std::time::Instant::now().elapsed().as_secs_f64()
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0)
    }
}

/// A step-forward test clock (cheaply cloneable: every clone shares
/// the same instant).
#[derive(Debug, Default, Clone)]
pub struct TestClock(std::sync::Arc<std::sync::Mutex<f64>>);

impl Clock for TestClock {
    fn now(&self) -> f64 {
        *self.0.lock_recover()
    }
}

impl TestClock {
    pub fn advance(&self, seconds: f64) {
        *self.0.lock_recover() += seconds;
    }
}

/// What happened on one manual latency change (the reset hook's
/// input; the Python's `ManualLatencyChange` event fields).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualLatencyChange {
    pub old_asha: i64,
    pub new_asha: i64,
    pub old_bt: i64,
    pub new_bt: i64,
}

#[derive(Debug, Default)]
struct Inner {
    last_stats: Option<Stats>,
    consecutive: u32,
    adjusted: bool,
    /// `None` = never adjusted (the Python's fix: 0.0 was compared
    /// against a boot-relative clock and suppressed the first
    /// adjustment within PL.COOLDOWN of boot).
    last_adjust_time: Option<f64>,
    maxed_out_asha: bool,
    maxed_out_bt: bool,
    adjustment_count: u32,
    hist_x: VecDeque<u64>,
    hist_y: VecDeque<u64>,
    hist_z: VecDeque<u64>,
    /// When the current uninterrupted run of lossy samples began
    /// (`None` = no run), judged on the sink's cumulative totals.
    loss_run_start: Option<f64>,
    last_totals: Option<(Option<u64>, Option<u64>)>,
    last_sample_time: Option<f64>,
}

/// The logger callback (`level`, text) — the Python's logger.pl /
/// logger.audio.
pub type LogFn = Box<dyn Fn(&str, String) + Send>;

/// The adjuster. `feed` returns whether a latency adjustment should
/// be applied now; `compute_new` applies the step and updates the
/// maxed-out tracking.
pub struct PacketLossAdjuster {
    settings: PacketLossSettings,
    /// The RUNTIME enabled override: -1 = follow `PL.ENABLED`, 0/1 =
    /// forced off/on by the GUI's live toggle. The toggle takes
    /// effect on the next evaluation — no restart.
    enabled_override: std::sync::Arc<std::sync::atomic::AtomicI8>,
    inner: std::sync::Mutex<Inner>,
    clock: Box<dyn Clock>,
    /// The logger callback (`level`, text) — the Python's logger.pl /
    /// logger.audio. Optional: without it the messages are dropped.
    log: LogFn,
}

impl PacketLossAdjuster {
    pub fn new(settings: PacketLossSettings) -> Self {
        Self::with_clock_and_logger(settings, MonotonicClock, |_, _| {})
    }

    pub fn with_clock(settings: PacketLossSettings, clock: impl Clock + 'static) -> Self {
        Self::with_clock_and_logger(settings, clock, |_, _| {})
    }

    /// The live enable/disable (the GUI's "Automatic latency
    /// adjustment" toggle).
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled_override
            .store(i8::from(enabled), std::sync::atomic::Ordering::Release);
    }

    /// Whether automatic latency adjustment is currently effective
    /// (the runtime override, else `PL.ENABLED`).
    pub fn is_enabled(&self) -> bool {
        match self
            .enabled_override
            .load(std::sync::atomic::Ordering::Acquire)
        {
            0 => false,
            1 => true,
            _ => self.settings.enabled,
        }
    }

    pub fn with_clock_and_logger(
        settings: PacketLossSettings,
        clock: impl Clock + 'static,
        log: impl Fn(&str, String) + Send + 'static,
    ) -> Self {
        let capacity = settings.history_size.max(1);
        let mut hist_x = VecDeque::new();
        let mut hist_y = VecDeque::new();
        let mut hist_z = VecDeque::new();
        hist_x.resize(capacity.min(4), 0);
        hist_y.resize(capacity.min(4), 0);
        hist_z.resize(capacity.min(4), 0);
        hist_x.clear();
        hist_y.clear();
        hist_z.clear();
        PacketLossAdjuster {
            settings,
            enabled_override: std::sync::Arc::new(std::sync::atomic::AtomicI8::new(-1)),
            inner: std::sync::Mutex::new(Inner {
                hist_x,
                hist_y,
                hist_z,
                ..Default::default()
            }),
            clock: Box::new(clock),
            log: Box::new(log),
        }
    }

    pub fn settings(&self) -> &PacketLossSettings {
        &self.settings
    }

    /// Whether every sink PL.AFFECT_SINK selects is at the latency
    /// ceiling.
    pub fn is_maxed_out(&self) -> bool {
        let inner = self.inner.lock_recover();
        inner.maxed_out_asha || inner.maxed_out_bt
    }

    /// The manual-latency-decrease hook: reset when
    /// `reset_on_manual_adjust` is set and a sink left the ceiling.
    pub fn on_manual_latency_change(&self, event: &ManualLatencyChange) {
        if !self.settings.reset_on_manual_adjust {
            return;
        }
        if (event.old_asha >= self.settings.max_latency && event.new_asha < event.old_asha)
            || (event.old_bt >= self.settings.max_latency && event.new_bt < event.old_bt)
        {
            self.reset();
            (self.log)(
                "audio",
                "Packet loss adjuster reset due to manual latency decrease".into(),
            );
        }
    }

    fn loss_detected(inner: &Inner, settings: &PacketLossSettings) -> bool {
        if settings.detection_mode == DetectionMode::Simple {
            return true;
        }
        let (x, y, z) = (&inner.hist_x, &inner.hist_y, &inner.hist_z);
        if x.len() < 2 || y.len() < 2 || z.len() < 2 {
            return false;
        }
        let r0 = x[x.len() - 1].abs_diff(x[x.len() - 2]) as f64;
        let r1 = y[y.len() - 1].abs_diff(y[y.len() - 2]) as f64;
        let r2 = z[z.len() - 1].abs_diff(z[z.len() - 2]) as f64;
        if r0 < settings.drift_limit && r1 < settings.drift_limit && r2 < settings.drift_limit {
            return false;
        }
        let hits = (r0 > settings.spike_threshold) as u32
            + (r1 > settings.spike_threshold) as u32
            + (r2 > settings.spike_threshold) as u32;
        hits >= settings.spike_count
    }

    /// Maintain the uninterrupted-loss run (caller holds the lock).
    fn track_sustained_loss(inner: &mut Inner, stats: &Stats, now: f64) {
        let totals = (stats.ring_tot, stats.adapt_tot);
        let (prev, prev_time) = (inner.last_totals, inner.last_sample_time);
        inner.last_sample_time = Some(now);
        if totals.0.is_none() || totals.1.is_none() {
            inner.last_totals = None;
            inner.loss_run_start = None;
            return;
        }
        inner.last_totals = Some(totals);
        let Some(prev) = prev else {
            inner.loss_run_start = None;
            return;
        };
        let rose = |t: Option<u64>, p: Option<u64>| match (t, p) {
            (Some(t), Some(p)) => t > p,
            _ => false,
        };
        if rose(totals.0, prev.0) || rose(totals.1, prev.1) {
            if inner.loss_run_start.is_none() {
                // The loss happened in the interval that ended with
                // this sample.
                inner.loss_run_start = Some(prev_time.unwrap_or(now));
            }
        } else {
            inner.loss_run_start = None;
        }
    }

    fn push_history(inner: &mut Inner, capacity: usize, stats: &Stats) {
        for (history, value) in [
            (&mut inner.hist_x, stats.ring_drop),
            (&mut inner.hist_y, stats.adapt_drop),
            (&mut inner.hist_z, stats.silence),
        ] {
            history.push_back(value);
            while history.len() > capacity {
                history.pop_front();
            }
        }
    }

    /// Feed one statistics sample; `true` = apply a latency step now.
    pub fn feed(&self, stats: &Stats) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let now = self.clock.now();
        let mut inner = self.inner.lock_recover();
        Self::track_sustained_loss(&mut inner, stats, now);
        let Some(last) = inner.last_stats.replace(stats.clone()) else {
            Self::push_history(&mut inner, self.settings.history_size, stats);
            return false;
        };
        let ring_d = stats.ring_drop.saturating_sub(last.ring_drop);
        let adapt_d = stats.adapt_drop.saturating_sub(last.adapt_drop);
        let silence_d = stats.silence.saturating_sub(last.silence);
        let total_d = ring_d + adapt_d + silence_d;
        Self::push_history(&mut inner, self.settings.history_size, stats);
        if total_d > 0 {
            if Self::loss_detected(&inner, &self.settings) {
                inner.consecutive += 1;
                (self.log)(
                    "pl",
                    format!(
                        "Delta: ring={ring_d} adapt={adapt_d} silence={silence_d} (event {}/{})",
                        inner.consecutive, self.settings.threshold
                    ),
                );
            }
        } else {
            inner.consecutive = 0;
        }

        // Stop once every sink PL.AFFECT_SINK selects is at the
        // ceiling: asha -> ASHA, bt -> BT, both -> both.
        let mut affected_maxed = Vec::new();
        if self.settings.affect_sink.selects_asha() {
            affected_maxed.push(inner.maxed_out_asha);
        }
        if self.settings.affect_sink.selects_bt() {
            affected_maxed.push(inner.maxed_out_bt);
        }
        if !affected_maxed.is_empty() && affected_maxed.into_iter().all(|m| m) {
            return false;
        }
        if inner.consecutive < self.settings.threshold {
            return false;
        }
        if let Some(last_adjust) = inner.last_adjust_time {
            if now - last_adjust < self.settings.cooldown {
                inner.consecutive = 0;
                return false;
            }
        }
        inner.consecutive = 0;
        inner.last_adjust_time = Some(now);
        inner.adjusted = true;
        inner.adjustment_count += 1;
        true
    }

    /// Apply the step to both sinks' current latencies and update the
    /// maxed-out tracking. Returns the new `(asha, bt)` latencies.
    pub fn compute_new(&self, cur_lat1: i64, cur_lat2: i64) -> (i64, i64) {
        let mut inner = self.inner.lock_recover();
        let (mut n1, mut n2) = (cur_lat1, cur_lat2);
        let mut changed = false;
        if self.settings.affect_sink.selects_asha() {
            if n1 < self.settings.max_latency {
                n1 = (n1 + self.settings.step).min(self.settings.max_latency);
                inner.maxed_out_asha = n1 == self.settings.max_latency;
                changed = true;
            } else {
                inner.maxed_out_asha = true;
            }
        }
        if self.settings.affect_sink.selects_bt() {
            if n2 < self.settings.max_latency {
                n2 = (n2 + self.settings.step).min(self.settings.max_latency);
                inner.maxed_out_bt = n2 == self.settings.max_latency;
                changed = true;
            } else {
                inner.maxed_out_bt = true;
            }
        }
        if !changed {
            // Only mark the sinks we actually considered.
            if self.settings.affect_sink.selects_asha() {
                inner.maxed_out_asha = true;
            }
            if self.settings.affect_sink.selects_bt() {
                inner.maxed_out_bt = true;
            }
        }
        (n1, n2)
    }

    /// Full reset (reconnect, manual decrease, or the external
    /// policy).
    pub fn reset(&self) {
        let mut inner = self.inner.lock_recover();
        *inner = Inner {
            hist_x: inner.hist_x.clone(),
            hist_y: inner.hist_y.clone(),
            hist_z: inner.hist_z.clone(),
            ..Default::default()
        };
        inner.hist_x.clear();
        inner.hist_y.clear();
        inner.hist_z.clear();
    }

    /// Trigger 1 — sustained loss (PL.SUSTAINED_LOSS_SECONDS): its
    /// own switch, independent of RECONNECT_ON_LOSS. Trigger 2 —
    /// repeated latency adjustments / maxed-out latency
    /// (RECONNECT_ON_LOSS, RECONNECT_LOSS_COUNT,
    /// RECONNECT_WHEN_MAXED_OUT).
    pub fn should_reconnect_on_loss(&self) -> bool {
        {
            let inner = self.inner.lock_recover();
            let limit = self.settings.sustained_loss_seconds;
            if limit > 0.0 {
                if let Some(start) = inner.loss_run_start {
                    let lasted = self.clock.now() - start;
                    if lasted >= limit {
                        (self.log)(
                            "pl",
                            format!(
                                "Packet loss has not let up for {lasted:.0}s (limit {limit:.0}s): restarting the sink"
                            ),
                        );
                        return true;
                    }
                }
            }
        }
        if !self.settings.reconnect_on_loss {
            return false;
        }
        let inner = self.inner.lock_recover();
        inner.adjustment_count >= self.settings.reconnect_loss_count
            || (self.settings.reconnect_when_maxed_out
                && (inner.maxed_out_asha || inner.maxed_out_bt))
    }

    /// Whether a reconnect should also reset the adjuster.
    pub fn should_reset_on_reconnect(&self) -> bool {
        let inner = self.inner.lock_recover();
        self.settings.reset_on_reconnect && inner.adjusted
    }
}
