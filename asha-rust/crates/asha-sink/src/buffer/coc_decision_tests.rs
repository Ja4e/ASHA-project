// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `buffer.rs`.

use super::threaded::{coc_decision, CocDecision};

#[test]
fn first_eligible_stall_reconnects_immediately() {
    // The 00:53 shape: the ACP restart proved useless (Start
    // Accepted, 5 s of zero credits) — the first zombie
    // Evaluation must escalate at once, not wait out a floor.
    assert_eq!(coc_decision(true, 0, 3), CocDecision::Reconnect(1));
}

#[test]
fn the_floor_blocks_follow_ons() {
    // A reconnect ran recently (attempts = 1): inside the 60 s
    // Floor the ladder waits, even though the tripwire re-warns
    // Every 30 s.
    assert_eq!(coc_decision(false, 1, 3), CocDecision::Wait);
    assert_eq!(coc_decision(false, 2, 3), CocDecision::Wait);
}

#[test]
fn the_ladder_progresses_one_run_per_floor() {
    assert_eq!(coc_decision(true, 1, 3), CocDecision::Reconnect(2));
    assert_eq!(coc_decision(true, 2, 3), CocDecision::Reconnect(3));
}

#[test]
fn exhaustion_gives_up_even_floor_free() {
    // The bound outranks the floor: three reconnects spent, the
    // Next eligible slot answers GiveUp — never a fourth attempt.
    assert_eq!(coc_decision(true, 3, 3), CocDecision::GiveUp);
    assert_eq!(coc_decision(false, 3, 3), CocDecision::GiveUp);
}
