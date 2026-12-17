// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connection-delay pacing gate — the port of
//! `bluetooth/delay.py`'s `ConnectionDelayManager`.
//!
//! Python contract (delay.py, verified line by line):
//! * a POLLED deadline gate — no timer thread, no callback, no
//!   blocking join;
//! * `start(dtype, dm)` (the connector's post-connect tail,
//!   connector.py:1437): eligible (enabled, `apply_to` matches the
//!   dtype or is "all", `only_after_both` requires both sides
//!   connected) AND not already active → `deadline = now + seconds`,
//!   `active = seconds > 0`; a simultaneous second start NEVER extends
//!   the active gate (the recheck is atomic);
//! * `is_active()` (the connector's dispatch gate, connector.py:748):
//!   lazily expires — `now >= deadline` clears the gate and logs
//!   "Connection delay completed";
//! * `handle_disconnect(dtype, dm)` (manager.py:886, on device loss,
//!   BEFORE the secondary-reconnect dispatch): `reset()` when enabled
//!   and `reset_after_disconnect` — a reconnect is never delayed by a
//!   gate armed before the loss;
//! * `reset()`: the gate clears unconditionally.
//!
//! The clock is injected (`now: Instant` parameters) so the gate is
//! deterministically testable; production callers pass
//! `Instant::now()`.

use asha_core::poison::PoisonPolicy;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::logging::Logger;

/// `DELAY.*` (registry defaults: 5.0 s, disabled, "all",
/// only-after-both, reset-after-disconnect).
#[derive(Debug, Clone)]
pub struct ConnectionDelaySettings {
    /// `DELAY.CONNECTION_SECONDS`: finite nonnegative seconds.
    pub seconds: f64,
    /// `DELAY.CONNECTION_ENABLED`.
    pub enabled: bool,
    /// `DELAY.APPLY_TO`: "all", "primary" or "secondary".
    pub apply_to: String,
    /// `DELAY.ONLY_AFTER_BOTH`: the gate only arms while both sides
    /// have at least one connected device.
    pub only_after_both: bool,
    /// `DELAY.RESET_AFTER_DISCONNECT`.
    pub reset_after_disconnect: bool,
}

impl ConnectionDelaySettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let getf = |k: &str, d: f64| {
            resolver
                .get(k, asha_config::TypeHint::Float, None, None, None)
                .as_f64()
                .unwrap_or(d)
        };
        let getb = |k: &str, d: bool| {
            resolver
                .get(k, asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(d)
        };
        Self {
            // The schema requires finite nonnegative seconds
            // (connect.py:26-33); the registered default is 5.0
            // (sampled — the registry value may be a random: wrapper).
            seconds: getf("DELAY.CONNECTION_SECONDS", 5.0).max(0.0),
            enabled: getb("DELAY.CONNECTION_ENABLED", false),
            apply_to: resolver
                .get(
                    "DELAY.APPLY_TO",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("all")
                .to_string(),
            only_after_both: getb("DELAY.ONLY_AFTER_BOTH", true),
            reset_after_disconnect: getb("DELAY.RESET_AFTER_DISCONNECT", true),
        }
    }
}

#[derive(Debug)]
struct GateState {
    active: bool,
    deadline: Instant,
}

pub struct ConnectionDelayManager {
    settings: ConnectionDelaySettings,
    state: Mutex<GateState>,
    logger: Logger,
}

impl ConnectionDelayManager {
    pub fn new(settings: ConnectionDelaySettings, logger: Logger) -> Arc<Self> {
        Arc::new(Self {
            settings,
            state: Mutex::new(GateState {
                active: false,
                deadline: Instant::now(),
            }),
            logger,
        })
    }

    pub fn settings(&self) -> &ConnectionDelaySettings {
        &self.settings
    }

    /// `_eligible` (delay.py:19-26): enabled, `apply_to` matches the
    /// dtype (or is "all"), and `only_after_both` requires both sides
    /// connected.
    fn eligible(&self, dtype: &str, primary: usize, secondary: usize) -> bool {
        if !self.settings.enabled {
            return false;
        }
        if self.settings.apply_to != "all" && self.settings.apply_to != dtype {
            return false;
        }
        if self.settings.only_after_both && !(primary >= 1 && secondary >= 1) {
            return false;
        }
        true
    }

    /// `_active_locked` (delay.py:28-32): the lazy expiry — the gate
    /// clears (and logs) the first time it is observed past its
    /// deadline.
    fn active_locked(state: &mut GateState, now: Instant, logger: &Logger) -> bool {
        if state.active && now >= state.deadline {
            state.active = false;
            logger.info("Connection delay completed");
        }
        state.active
    }

    /// `is_active()` (connector.py:748's dispatch gate).
    pub fn is_active(&self, now: Instant) -> bool {
        let mut state = self.state.lock_recover();
        Self::active_locked(&mut state, now, &self.logger)
    }

    /// `start(dtype, dm)` (connector.py:1437, the post-connect tail):
    /// arms the gate once; a still-active gate is NEVER extended.
    pub fn start(&self, dtype: &str, primary: usize, secondary: usize, now: Instant) -> bool {
        if !self.eligible(dtype, primary, secondary) {
            return false;
        }
        let mut state = self.state.lock_recover();
        if Self::active_locked(&mut state, now, &self.logger) {
            return false;
        }
        state.deadline = now + Duration::from_secs_f64(self.settings.seconds);
        state.active = self.settings.seconds > 0.0;
        self.logger.info(&format!(
            "Starting {}s connection delay",
            self.settings.seconds
        ));
        true
    }

    /// `reset()` (delay.py:57-60).
    pub fn reset(&self) {
        let mut state = self.state.lock_recover();
        state.active = false;
    }

    /// `handle_disconnect(dtype, dm)` (manager.py:886): on device
    /// loss, before the secondary-reconnect dispatch.
    pub fn handle_disconnect(&self, _dtype: &str, _primary: usize, _secondary: usize) {
        if !self.settings.enabled || !self.settings.reset_after_disconnect {
            return;
        }
        self.reset();
        self.logger.info("Delay reset after disconnect");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(
        seconds: f64,
        enabled: bool,
        apply_to: &str,
        only_after_both: bool,
        reset: bool,
    ) -> ConnectionDelaySettings {
        ConnectionDelaySettings {
            seconds,
            enabled,
            apply_to: apply_to.to_string(),
            only_after_both,
            reset_after_disconnect: reset,
        }
    }

    fn manager(s: ConnectionDelaySettings) -> Arc<ConnectionDelayManager> {
        ConnectionDelayManager::new(s, Logger::new("DELAY"))
    }

    #[test]
    fn start_arms_once_and_expires_lazily() {
        // delay.py:40-51 + 28-32: one armed gate; a second start never
        // extends it; the expiry is observed lazily.
        let m = manager(settings(5.0, true, "all", false, true));
        let t0 = Instant::now();
        assert!(!m.is_active(t0));
        assert!(m.start("secondary", 1, 1, t0));
        assert!(m.is_active(t0 + Duration::from_secs_f64(4.9)));
        // A second start while active: refused (no duplicate timers).
        assert!(!m.start("primary", 1, 1, t0 + Duration::from_secs_f64(4.9)));
        // Past the deadline the gate has cleared.
        assert!(!m.is_active(t0 + Duration::from_secs_f64(5.0)));
        // After the expiry a new start may arm again.
        assert!(m.start("primary", 1, 1, t0 + Duration::from_secs_f64(5.1)));
    }

    #[test]
    fn apply_to_and_only_after_both_gating() {
        // delay.py:19-26.
        let m = manager(settings(5.0, true, "primary", false, true));
        let t0 = Instant::now();
        assert!(
            !m.start("secondary", 1, 1, t0),
            "apply_to filters the dtype"
        );
        assert!(m.start("primary", 1, 0, t0));

        let m = manager(settings(5.0, true, "all", true, true));
        // only_after_both: without a secondary connected the gate
        // never arms.
        assert!(!m.start("primary", 1, 0, t0));
        assert!(!m.is_active(t0));
        assert!(m.start("primary", 1, 1, t0));
    }

    #[test]
    fn disabled_or_zero_seconds_never_gate() {
        let m = manager(settings(5.0, false, "all", false, true));
        let t0 = Instant::now();
        assert!(!m.start("primary", 1, 1, t0));
        assert!(!m.is_active(t0));

        // seconds == 0: start succeeds but the gate stays inactive.
        let m = manager(settings(0.0, true, "all", false, true));
        assert!(m.start("primary", 1, 1, t0));
        assert!(!m.is_active(t0));
    }

    #[test]
    fn handle_disconnect_resets_only_when_configured() {
        // manager.py:886 + delay.py:62-66.
        let m = manager(settings(5.0, true, "all", false, true));
        let t0 = Instant::now();
        assert!(m.start("primary", 1, 1, t0));
        m.handle_disconnect("secondary", 1, 0);
        assert!(
            !m.is_active(t0 + Duration::from_secs_f64(1.0)),
            "reset cleared the gate"
        );

        let m = manager(settings(5.0, true, "all", false, false));
        assert!(m.start("primary", 1, 1, t0));
        m.handle_disconnect("secondary", 1, 0);
        assert!(
            m.is_active(t0 + Duration::from_secs_f64(1.0)),
            "without reset_after_disconnect the gate stays armed"
        );
    }
}
