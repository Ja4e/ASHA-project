// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sink's once-a-second statistics line, as the manager reads it
//! (`stream_parser.py` / `REGEX.RING_PATTERN`).
//!
//! The pattern's capture order is
//! `occupancy, high, ring_drop, ring_tot, adapt_drop, adapt_tot,
//! silence, silence_tot` (+ optional `rssi_l, rssi_r`). The packet-loss
//! engine consumes the per-second DELTAS (`ring_drop`, `adapt_drop`,
//! `silence`) and the cumulative TOTALS (`ring_tot`, `adapt_tot`; a
//! total moving backwards ends a loss run).
//!
//! An earlier version split the line on non-digits and took the second
//! number (`High`) as the ring-drop count — wrong against the real
//! line, and it dropped the totals, so sustained-loss detection could
//! never fire. The configured pattern is the contract; this module
//! applies it.

use asha_audio::packet_loss::Stats;
use asha_config::{ConfigResolver, TypeHint};
use regex::Regex;

/// The registry default of `REGEX.RING_PATTERN`.
pub const DEFAULT_RING_PATTERN: &str = r"Ring Occupancy:\s*(\d+)\s+High:\s*(\d+)\s+Ring Dropped:\s*(\d+)\s+Total:\s*(\d+)\s+Adapter Dropped:\s*(\d+)\s+Total:\s*(\d+)\s+Silence:\s*(\d+)\s+Total:\s*(\d+)(?:\s+Gate:\s*(HELD|OPEN)\s+Gate Dropped:\s*(\d+)\s+Total:\s*(\d+))?(?:\s+Rssi:\s*(-?\d+),\s*(-?\d+))?";

/// Minimum capture groups the engine needs (through `silence_tot`).
const REQUIRED_GROUPS: usize = 8;

/// The configured pattern, falling back to the default when it is
/// invalid or captures too few groups (reported through `warn`).
pub fn compile_ring_regex(resolver: &ConfigResolver, warn: impl Fn(&str)) -> Regex {
    let configured = resolver
        .get("REGEX.RING_PATTERN", TypeHint::Str, None, None, None)
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| DEFAULT_RING_PATTERN.to_owned());
    match Regex::new(&configured) {
        Ok(re) if re.captures_len() > REQUIRED_GROUPS => re,
        Ok(re) => {
            warn(&format!(
                "REGEX.RING_PATTERN captures {} group(s); {REQUIRED_GROUPS} are required; \
                 using the default pattern",
                re.captures_len() - 1
            ));
            default_regex()
        }
        Err(e) => {
            warn(&format!(
                "REGEX.RING_PATTERN is not a valid pattern ({e}); using the default"
            ));
            default_regex()
        }
    }
}

// INVARIANT: DEFAULT_RING_PATTERN is a fixed compile-time literal; Regex::new
// cannot fail at runtime.
#[allow(clippy::expect_used)]
fn default_regex() -> Regex {
    Regex::new(DEFAULT_RING_PATTERN).expect("the default pattern is valid")
}

/// Parse one sink line; `None` when it is not a ring line.
///
/// The optional `Rssi: <l>, <r>` tail (capture groups 9/10) is the
/// EVENT-DRIVEN streaming-RSSI channel: the sink reports what the
/// devices actually told it while streaming. The tail is optional and
/// SIGNED (a dB value is negative); absent or unparsable means "no
/// observation this second" — never a fabricated number.
pub fn parse_ring_line(re: &Regex, line: &str) -> Option<Stats> {
    let caps = re.captures(line)?;
    let n = |i: usize| -> Option<u64> { caps.get(i)?.as_str().parse().ok() };
    let rssi = |i: usize| -> Option<i16> { caps.get(i)?.as_str().trim().parse().ok() };
    Some(Stats {
        ring_drop: n(3)?,
        ring_tot: Some(n(4)?),
        adapt_drop: n(5)?,
        adapt_tot: Some(n(6)?),
        silence: n(7)?,
        rssi_l: rssi(12),
        rssi_r: rssi(13),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact C++ `printf` output (`pipewire_sink.cxx`).
    const CPP_LINE: &str = "Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 Adapter Dropped: 0 Total: 2 Silence: 7 Total: 17 Gate: HELD Gate Dropped: 6 Total: 6 Rssi: 0, 0";
    /// What `asha_sink::stats::format_stats_line` produces for the same
    /// numbers (asserted byte-for-byte in that crate's tests).
    const RUST_LINE: &str = "Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 Adapter Dropped: 0 Total: 2 Silence: 7 Total: 17 Gate: HELD Gate Dropped: 6 Total: 6 Rssi: 0, 0";

    #[test]
    fn the_real_line_maps_to_deltas_and_totals() {
        let re = default_regex();
        for line in [CPP_LINE, RUST_LINE] {
            let s = parse_ring_line(&re, line).expect("ring line");
            assert_eq!(s.ring_drop, 5, "Ring Dropped delta (NOT `High`)");
            assert_eq!(s.ring_tot, Some(9));
            assert_eq!(s.adapt_drop, 0);
            assert_eq!(s.adapt_tot, Some(2));
            assert_eq!(s.silence, 7);
        }
    }

    #[test]
    fn a_line_with_a_signed_rssi_tail_still_parses() {
        // The optional Rssi group needs unsigned digits; a negative RSSI
        // must not stop the counters from being read.
        let re = default_regex();
        let line = "Ring Occupancy: 1 High: 2 Ring Dropped: 3 Total: 4 Adapter Dropped: 5 Total: 6 Silence: 7 Total: 8 Gate: OPEN Gate Dropped: 0 Total: 0 Rssi: -60, -58";
        let s = parse_ring_line(&re, line).expect("ring line");
        assert_eq!((s.ring_drop, s.adapt_drop, s.silence), (3, 5, 7));
    }

    #[test]
    fn the_rssi_tail_is_captured_when_present() {
        // The event-driven streaming-RSSI channel: a line with a real
        // tail carries both ears' observations; 0 means "not
        // observed" (the sink prints `0, 0` when no side reported).
        let re = default_regex();
        let s = parse_ring_line(
            &re,
            "Ring Occupancy: 1 High: 2 Ring Dropped: 3 Total: 4 Adapter Dropped: 5 Total: 6 Silence: 7 Total: 8 Gate: OPEN Gate Dropped: 0 Total: 0 Rssi: -60, -58",
        )
        .expect("ring line");
        assert_eq!(s.rssi_l, Some(-60));
        assert_eq!(s.rssi_r, Some(-58));
        // And a line WITHOUT the tail reports nothing (None both).
        let s = parse_ring_line(
            &re,
            "Ring Occupancy: 1 High: 2 Ring Dropped: 3 Total: 4 Adapter Dropped: 5 Total: 6 Silence: 7 Total: 8",
        )
        .expect("ring line");
        assert_eq!(s.rssi_l, None);
        assert_eq!(s.rssi_r, None);
    }

    #[test]
    fn other_lines_are_not_ring_lines() {
        let re = default_regex();
        assert!(parse_ring_line(&re, "on_change_state old: PAUSED  new: STREAMING ").is_none());
        assert!(parse_ring_line(&re, "Ring Occupancy: 3 High: 5").is_none());
        assert!(parse_ring_line(&re, "").is_none());
    }
}
