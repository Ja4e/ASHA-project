// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `APP.PAIR_TRUST_ALL` / `APP.PAIR_TRUST_MACS` (Python
//! `ConnectorPreparationSettings.pair_trust_allowed`).
//!
//! After a successful connect the application pairs/trusts the device —
//! but only when `PAIR_TRUST_ALL` is true AND, when `PAIR_TRUST_MACS`
//! is non-empty, the device is listed there (compared upper-cased).
//! `PAIR_TRUST_ALL=false` means "never pair or trust automatically";
//! a non-empty list restricts it to the listed hearing aids. The
//! defaults (`true`, empty list) trust every connected device, exactly
//! as before.

use asha_config::{ConfigResolver, TypeHint};

/// What the post-connect trust step must do for one device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    /// Pair/trust the device.
    Allow,
    /// `PAIR_TRUST_ALL=false`: never automatically.
    SkipDisabled,
    /// The list is non-empty and does not contain the device.
    SkipNotListed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairTrustPolicy {
    pub all: bool,
    /// Upper-cased MACs; empty = no restriction.
    pub macs: Vec<String>,
}

impl Default for PairTrustPolicy {
    fn default() -> Self {
        Self {
            all: true,
            macs: Vec::new(),
        }
    }
}

impl PairTrustPolicy {
    pub fn new(all: bool, macs: impl IntoIterator<Item = String>) -> Self {
        Self {
            all,
            macs: macs
                .into_iter()
                .map(|m| m.trim().to_ascii_uppercase())
                .filter(|m| !m.is_empty())
                .collect(),
        }
    }

    pub fn from_resolver(resolver: &ConfigResolver) -> Self {
        let all = resolver
            .get("APP.PAIR_TRUST_ALL", TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(true);
        let macs = resolver
            .get("APP.PAIR_TRUST_MACS", TypeHint::List, None, None, None)
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Self::new(all, macs)
    }

    /// `pair_trust_allowed(mac)`.
    pub fn allowed(&self, mac: &str) -> bool {
        self.all && (self.macs.is_empty() || self.macs.contains(&mac.trim().to_ascii_uppercase()))
    }

    /// The decision with its reason (for the log line).
    pub fn decision(&self, mac: &str) -> TrustDecision {
        if !self.all {
            TrustDecision::SkipDisabled
        } else if self.allowed(mac) {
            TrustDecision::Allow
        } else {
            TrustDecision::SkipNotListed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_trust_every_device() {
        let p = PairTrustPolicy::default();
        assert!(p.allowed("60:C0:BF:D3:01:10"));
        assert_eq!(p.decision("60:c0:bf:d3:01:10"), TrustDecision::Allow);
    }

    #[test]
    fn disabled_never_trusts_even_listed_devices() {
        let p = PairTrustPolicy::new(false, vec!["60:C0:BF:D3:01:10".to_string()]);
        assert!(!p.allowed("60:C0:BF:D3:01:10"));
        assert_eq!(p.decision("60:C0:BF:D3:01:10"), TrustDecision::SkipDisabled);
    }

    #[test]
    fn a_non_empty_list_restricts_and_compares_case_insensitively() {
        let p = PairTrustPolicy::new(true, vec!["60:c0:bf:d3:01:10".to_string()]);
        assert!(p.allowed("60:C0:BF:D3:01:10"));
        assert!(p.allowed(" 60:c0:bf:d3:01:10 "));
        assert_eq!(
            p.decision("AA:BB:CC:DD:EE:FF"),
            TrustDecision::SkipNotListed
        );
    }

    #[test]
    fn blank_list_entries_do_not_count_as_a_restriction() {
        let p = PairTrustPolicy::new(true, vec!["".to_string(), "  ".to_string()]);
        assert!(p.allowed("AA:BB:CC:DD:EE:FF"));
    }
}
