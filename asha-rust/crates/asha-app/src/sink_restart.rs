// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sink-restart decision for `ASHA.RESTART_SINK_ON_STREAMING_TRANSITION`
//! and `ASHA.RESTART_SINK_MIN_PAUSE_SECONDS` (Python
//! `AshaMonitor._sink_restart_state` / `_note_stream_state`).
//!
//! A reported PAUSED -> STREAMING transition of one sink process
//! generation may restart the sink PROCESS (never the Bluetooth link).
//! The rules, in the Python order:
//!
//! 1. only a reported PAUSED -> STREAMING counts; repeated PAUSED
//!    reports are idempotent and never separate transitions;
//! 2. the resume that follows the generation's FIRST PAUSED report is
//!    the startup resume and never triggers;
//! 3. with a minimum pause configured (default 30 s), only a pause that
//!    held at least that long qualifies — shorter ones are stream
//!    flapping, and restarting over them tears down a transport that
//!    just resumed (the 2026-10-15 field log: sub-second pauses
//!    restarted the sink twice in seven seconds). The pause starts at
//!    the FIRST report of a new pause and is kept across repeats.
//!    0 restores the any-transition behaviour.
//!
//! Pure state + clock input so every rule is unit-tested.

use std::time::Instant;

/// What one observed stream state means for the restart rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// Not a reported PAUSED -> STREAMING transition.
    NotATransition,
    /// The startup resume after the generation's first PAUSED.
    StartupResume,
    /// A transition without a recorded pause start (cannot be timed).
    NoPauseStamp,
    /// The pause was shorter than `RESTART_SINK_MIN_PAUSE_SECONDS`.
    TooShort { paused_for_s: f64 },
    /// A qualifying transition: restart the sink process.
    Restart,
}

/// Per-sink-process-generation transition state (reset on every spawn).
#[derive(Debug, Default, Clone)]
pub struct SinkTransitionTracker {
    last: Option<String>,
    any_pause_seen: bool,
    last_pause_was_first: bool,
    paused_at: Option<Instant>,
}

impl SinkTransitionTracker {
    /// Record `state` (`"PAUSED"` / `"STREAMING"` / ...) reported at
    /// `now` and classify it. `min_pause_s <= 0` disables the duration
    /// rule.
    pub fn observe(&mut self, state: &str, now: Instant, min_pause_s: f64) -> Verdict {
        if state == "PAUSED" {
            self.last_pause_was_first = !self.any_pause_seen;
            self.any_pause_seen = true;
            if self.last.as_deref() != Some("PAUSED") {
                self.paused_at = Some(now);
            }
        }
        let previous = self.last.replace(state.to_string());
        if previous.as_deref() != Some("PAUSED") || state != "STREAMING" {
            return Verdict::NotATransition;
        }
        if self.last_pause_was_first {
            // Consumed: a later PAUSED recomputes the flag.
            self.last_pause_was_first = false;
            return Verdict::StartupResume;
        }
        if min_pause_s > 0.0 {
            let Some(at) = self.paused_at else {
                return Verdict::NoPauseStamp;
            };
            let paused_for_s = now.saturating_duration_since(at).as_secs_f64();
            if paused_for_s < min_pause_s {
                return Verdict::TooShort { paused_for_s };
            }
        }
        Verdict::Restart
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(t0: Instant, s: f64) -> Instant {
        t0 + Duration::from_secs_f64(s)
    }

    #[test]
    fn first_pause_resume_is_the_free_startup_resume() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        assert_eq!(
            t.observe("STREAMING", at(t0, 0.0), 30.0),
            Verdict::NotATransition
        );
        assert_eq!(
            t.observe("PAUSED", at(t0, 1.0), 30.0),
            Verdict::NotATransition
        );
        assert_eq!(
            t.observe("STREAMING", at(t0, 90.0), 30.0),
            Verdict::StartupResume
        );
    }

    #[test]
    fn startup_resume_is_free_even_when_the_stream_never_streamed_first() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        // The sink reports PAUSED as its very first state.
        assert_eq!(
            t.observe("PAUSED", at(t0, 0.0), 30.0),
            Verdict::NotATransition
        );
        assert_eq!(
            t.observe("STREAMING", at(t0, 0.2), 30.0),
            Verdict::StartupResume
        );
    }

    #[test]
    fn short_pause_is_flapping_not_a_restart() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        t.observe("PAUSED", at(t0, 0.0), 30.0);
        t.observe("STREAMING", at(t0, 1.0), 30.0); // startup resume
        t.observe("PAUSED", at(t0, 10.0), 30.0);
        let v = t.observe("STREAMING", at(t0, 10.8), 30.0);
        match v {
            Verdict::TooShort { paused_for_s } => assert!((paused_for_s - 0.8).abs() < 1e-6),
            other => panic!("expected TooShort, got {other:?}"),
        }
    }

    #[test]
    fn long_pause_restarts_the_sink() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        t.observe("PAUSED", at(t0, 0.0), 30.0);
        t.observe("STREAMING", at(t0, 1.0), 30.0);
        t.observe("PAUSED", at(t0, 10.0), 30.0);
        assert_eq!(t.observe("STREAMING", at(t0, 41.0), 30.0), Verdict::Restart);
    }

    #[test]
    fn repeated_paused_reports_keep_the_first_pause_start() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        t.observe("PAUSED", at(t0, 0.0), 30.0);
        t.observe("STREAMING", at(t0, 1.0), 30.0);
        t.observe("PAUSED", at(t0, 10.0), 30.0);
        // Re-reports must not restart the pause clock.
        t.observe("PAUSED", at(t0, 25.0), 30.0);
        t.observe("PAUSED", at(t0, 38.0), 30.0);
        assert_eq!(t.observe("STREAMING", at(t0, 41.0), 30.0), Verdict::Restart);
    }

    #[test]
    fn zero_minimum_restores_any_transition() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        t.observe("PAUSED", at(t0, 0.0), 0.0);
        t.observe("STREAMING", at(t0, 0.1), 0.0);
        t.observe("PAUSED", at(t0, 5.0), 0.0);
        assert_eq!(t.observe("STREAMING", at(t0, 5.01), 0.0), Verdict::Restart);
    }

    #[test]
    fn streaming_to_streaming_and_streaming_to_paused_are_not_transitions() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        assert_eq!(
            t.observe("STREAMING", at(t0, 0.0), 30.0),
            Verdict::NotATransition
        );
        assert_eq!(
            t.observe("STREAMING", at(t0, 1.0), 30.0),
            Verdict::NotATransition
        );
        assert_eq!(
            t.observe("PAUSED", at(t0, 2.0), 30.0),
            Verdict::NotATransition
        );
    }

    #[test]
    fn a_new_generation_gets_its_own_free_first_pause() {
        let t0 = Instant::now();
        let mut t = SinkTransitionTracker::default();
        t.observe("PAUSED", at(t0, 0.0), 30.0);
        t.observe("STREAMING", at(t0, 1.0), 30.0);
        t = SinkTransitionTracker::default(); // spawn_sink resets
        t.observe("PAUSED", at(t0, 100.0), 30.0);
        assert_eq!(
            t.observe("STREAMING", at(t0, 200.0), 30.0),
            Verdict::StartupResume
        );
    }
}
