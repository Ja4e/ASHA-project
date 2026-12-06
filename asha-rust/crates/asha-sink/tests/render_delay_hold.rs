// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R13 — the render-delay hold, unit level: the hold WINDOW the
//! freshly armed stream arms (`render_delay_hold_window`), the
//! `--render_delay_hold` argv parsing, and the config-key wiring.
//! The full start/stop sequencing against a live Device is the
//! device-level suite's job; what MUST not drift is the policy
//! arithmetic: `auto` takes the MAXIMUM render delay across the
//! sides (0 and 0xFFFF reports contribute nothing), a fixed value is
// used verbatim, `off` holds nothing, and a pathological report is
//! clamped to 1 s.

use asha_sink::config::{RenderDelayHold, SinkConfig};
use asha_sink::device::test_support::{hold_window_for, HoldProps};

/// `auto` + two sides reporting 160 ms and 20 ms → the max (160 ms)
/// is the window; a fresh `Instant` arithmetic check.
#[test]
fn auto_takes_the_max_across_sides() {
    let window = hold_window_for(
        &[
            HoldProps { render_delay: 20 },
            HoldProps { render_delay: 160 },
        ],
        RenderDelayHold::Auto,
    )
    .expect("auto with a nonzero report holds");
    let ms = window.as_millis();
    // The window is armed "now + 160 ms"; scheduling jitter makes the
    // exact remainder [140, 160].
    assert!(
        (140..=160).contains(&ms),
        "the auto window is max(render_delay) = ~160 ms, got {ms} ms"
    );
}

/// `auto` + sides reporting 0 (the spec's "no delay") and 0xFFFF
/// (the degenerate sentinel some aids answer) → NO hold: a
/// contribution of zero means the aids need no sync wait.
#[test]
fn auto_with_only_degenerate_reports_holds_nothing() {
    assert!(
        hold_window_for(
            &[
                HoldProps { render_delay: 0 },
                HoldProps {
                    render_delay: u16::MAX,
                },
            ],
            RenderDelayHold::Auto,
        )
        .is_none(),
        "0 and 0xFFFF reports contribute no hold"
    );
}

/// `off` → no window regardless of the reports.
#[test]
fn off_holds_nothing() {
    assert!(hold_window_for(&[HoldProps { render_delay: 160 }], RenderDelayHold::Off,).is_none());
}

/// A fixed value is used verbatim.
#[test]
fn fixed_ms_is_verbatim() {
    let window = hold_window_for(
        &[HoldProps { render_delay: 160 }],
        RenderDelayHold::FixedMs(300),
    )
    .expect("fixed 300 ms holds");
    let ms = window.as_millis();
    assert!(
        (280..=300).contains(&ms),
        "the fixed window is ~300 ms, got {ms} ms"
    );
}

/// A pathological report past 1 s is clamped (the hold is a sync
/// aid, never an outage).
#[test]
fn auto_clamps_a_pathological_report() {
    let window = hold_window_for(
        &[HoldProps {
            render_delay: 60_000,
        }],
        RenderDelayHold::Auto,
    )
    .expect("a clamped hold is still a hold");
    let ms = window.as_millis();
    assert!(
        (980..=1000).contains(&ms),
        "the window clamps to ~1000 ms, got {ms} ms"
    );
}

/// `FixedMs(0)` is "no hold" (0 ms window == off for this start).
#[test]
fn fixed_zero_holds_nothing() {
    assert!(hold_window_for(
        &[HoldProps { render_delay: 160 }],
        RenderDelayHold::FixedMs(0),
    )
    .is_none());
}

/// The `--render_delay_hold` argv grammar: auto/off/false/number.
#[test]
fn argv_grammar() {
    let mut c = SinkConfig::default();
    assert_eq!(
        c.render_delay_hold,
        RenderDelayHold::Auto,
        "default is auto"
    );
    assert!(
        c.read_args(&["--render_delay_hold".into(), "off".into()])
            == asha_sink::config::ArgsOutcome::Ok
    );
    assert_eq!(c.render_delay_hold, RenderDelayHold::Off);
    assert!(
        c.read_args(&["--render_delay_hold".into(), "false".into()])
            == asha_sink::config::ArgsOutcome::Ok
    );
    assert_eq!(c.render_delay_hold, RenderDelayHold::Off);
    assert!(
        c.read_args(&["--render_delay_hold".into(), "AUTO".into()])
            == asha_sink::config::ArgsOutcome::Ok
    );
    assert_eq!(c.render_delay_hold, RenderDelayHold::Auto);
    assert!(
        c.read_args(&["--render_delay_hold".into(), "250".into()])
            == asha_sink::config::ArgsOutcome::Ok
    );
    assert_eq!(c.render_delay_hold, RenderDelayHold::FixedMs(250));
    // Out-of-range numbers are a parse error (the first error ends
    // the parse, exactly like every other key).
    assert!(
        c.read_args(&["--render_delay_hold".into(), "5000".into()])
            == asha_sink::config::ArgsOutcome::Error(
                "render_delay_hold must be in the range 0 to 1000".into()
            )
    );
}
