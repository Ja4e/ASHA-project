// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The per-mac connect-failure cooldown.
//!
//! Mechanism (verbatim from the Python): count CONSECUTIVE definitive
//! connect failures per mac. After APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD
//! such failures the mac cools for APP.CONNECT_FAILURE_COOLDOWN
//! seconds; while cooling, the dispatch gate rejects rediscoveries
//! BEFORE the connect attempt — no worker, no slot, no retry storm.
//! An ALREADY-CONNECTED device is still adopted during its cooldown
//! window (the gate sits before the connect, not before adoption).
//! Success clears the mac's history; device removal clears its state.
//! The history is bounded by APP.CONNECT_FAILURE_HISTORY_MAX.
use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::logging::Logger;

#[derive(Debug, Clone)]
pub struct ConnectCooldownSettings {
    pub cooldown_s: f64,
    pub threshold: u32,
    pub history_max: usize,
}

impl Default for ConnectCooldownSettings {
    fn default() -> Self {
        Self {
            cooldown_s: 30.0,
            threshold: 1,
            history_max: 512,
        }
    }
}

impl ConnectCooldownSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let get = |k: &str, h: TypeHint| resolver.get(k, h, None, None, None);
        let d = Self::default();
        Self {
            cooldown_s: get("APP.CONNECT_FAILURE_COOLDOWN", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.cooldown_s),
            threshold: get("APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.threshold as i64)
                .max(0) as u32,
            history_max: get("APP.CONNECT_FAILURE_HISTORY_MAX", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.history_max as i64)
                .max(1) as usize,
        }
    }
}

/// The gate verdict for one mac.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CooldownVerdict {
    /// The connect may proceed.
    Allowed,
    /// The mac is cooling down: `remaining` seconds left. Nothing is
    /// spawned; the rejection is cheap and in-memory.
    Cooling { remaining: f64 },
}

#[derive(Debug, Default)]
struct MacState {
    consecutive_failures: u32,
    /// Total distinct failure records kept (bounded by history_max).
    recorded: u32,
    until: Option<Instant>,
}

pub struct ConnectCooldown {
    settings: ConnectCooldownSettings,
    logger: Logger,
    inner: Mutex<HashMap<String, MacState>>,
}

use std::sync::Mutex;

impl ConnectCooldown {
    pub fn new(settings: ConnectCooldownSettings, logger: Logger) -> Self {
        Self {
            settings,
            logger,
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// The dispatch gate: check BEFORE the connect attempt. An
    /// already-connected device never passes through here in the
    /// coordinator (adoption happens on the connected path), so the
    /// gate cannot block adoption.
    pub fn gate(&self, mac: &str) -> CooldownVerdict {
        let inner = self.inner.lock_recover();
        if let Some(state) = inner.get(mac) {
            if let Some(until) = state.until {
                let now = Instant::now();
                if now < until {
                    return CooldownVerdict::Cooling {
                        remaining: (until - now).as_secs_f64(),
                    };
                }
            }
        }
        CooldownVerdict::Allowed
    }

    /// A definitive connect failure (timeout, device disappeared, any
    /// real connect failure). Capacity/filter rejections are NOT
    /// recorded by the callers.
    pub fn record_failure(&self, mac: &str) {
        let mut inner = self.inner.lock_recover();
        let state = inner.entry(mac.to_string()).or_default();
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        state.recorded = state.recorded.saturating_add(1);
        if state.consecutive_failures >= self.settings.threshold {
            state.until =
                Some(Instant::now() + Duration::from_secs_f64(self.settings.cooldown_s.max(0.0)));
            self.logger.info(&format!(
                "[CONNECT-COOLDOWN] {mac} cooling down for {:.1}s after {} consecutive connect failure(s)",
                self.settings.cooldown_s, state.consecutive_failures
            ));
        }
        // The history is bounded: the oldest entries are dropped with
        // the map itself when it exceeds the configured maximum.
        if inner.len() > self.settings.history_max {
            if let Some(oldest) = inner
                .iter()
                .filter(|(k, _)| k.as_str() != mac)
                .min_by_key(|(_, s)| s.recorded)
                .map(|(k, _)| k.clone())
            {
                inner.remove(&oldest);
            }
        }
    }

    /// Success (or adoption) clears the mac's history.
    pub fn record_success(&self, mac: &str) {
        self.inner.lock_recover().remove(mac);
    }

    /// Device removal clears the mac's state (no stale retry state
    /// after removal).
    pub fn clear(&self, mac: &str) {
        self.inner.lock_recover().remove(mac);
    }

    /// The live consecutive-failure count (inspection/tests).
    pub fn consecutive_failures(&self, mac: &str) -> u32 {
        self.inner
            .lock_recover()
            .get(mac)
            .map_or(0, |s| s.consecutive_failures)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cd(cooldown_s: f64, threshold: u32) -> ConnectCooldown {
        ConnectCooldown::new(
            ConnectCooldownSettings {
                cooldown_s,
                threshold,
                history_max: 512,
            },
            Logger::new("CONNECT-COOLDOWN"),
        )
    }

    #[test]
    fn a_single_definitive_failure_starts_the_cooldown_at_default_threshold() {
        let c = cd(30.0, 1);
        assert_eq!(c.gate("AA"), CooldownVerdict::Allowed);
        c.record_failure("AA");
        match c.gate("AA") {
            CooldownVerdict::Cooling { remaining } => {
                assert!(remaining > 29.0 && remaining <= 30.0, "{remaining}");
            }
            other => panic!("expected cooling, got {other:?}"),
        }
    }

    #[test]
    fn threshold_and_expiry() {
        let c = cd(0.05, 2);
        c.record_failure("AA");
        assert_eq!(
            c.gate("AA"),
            CooldownVerdict::Allowed,
            "below the threshold"
        );
        c.record_failure("AA");
        assert!(matches!(c.gate("AA"), CooldownVerdict::Cooling { .. }));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(c.gate("AA"), CooldownVerdict::Allowed, "the window expired");
    }

    #[test]
    fn success_and_removal_clear_the_history() {
        let c = cd(30.0, 1);
        c.record_failure("AA");
        c.record_success("AA");
        assert_eq!(c.gate("AA"), CooldownVerdict::Allowed);
        c.record_failure("BB");
        c.clear("BB");
        assert_eq!(c.gate("BB"), CooldownVerdict::Allowed);
        assert_eq!(c.consecutive_failures("BB"), 0);
    }

    #[test]
    fn consecutive_counter_resets_on_success() {
        let c = cd(30.0, 2);
        c.record_failure("AA");
        c.record_success("AA");
        c.record_failure("AA");
        // The success reset the consecutive run: still below 2.
        assert_eq!(c.gate("AA"), CooldownVerdict::Allowed);
    }
}
