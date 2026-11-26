// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The no-delays switches: `DELAYS.OFF` (the one-command master) and
//! `APP.FIRST_ATTEMPT_NO_DELAY` (the first-connect-attempt skip).
//!
//! RECONSTRUCTION NOTE (, 2026-11-24): the original module was
//! Lost in a sandbox recycle together with its registry patch; this
//! File restores the documented design (module doc, key set, forced
//! List, `seconds` semantics, defaults) and its registry keys
//! (`scripts/patch_registry_delays.py`).
//!
//! Both are Rust-side features with no Python counterpart: the Python
//! Reference always applies its settle/backoff waits, so these keys are
//! Registered in the Rust registry only (683 -> 685 options) and the
//! Pure `asha-config` resolver keeps its Python-parity semantics — the
//! Switch is applied HERE, at the settings-read sites, exactly like
//! Every other behavioral toggle in the app layer. That keeps the
//! Configuration differential tests (config_differential.rs) honest:
//! Raw resolution stays identical to the live Python resolver.
//!
//! * `DELAYS.OFF` — default **true** (delays off). One command turns
//!   every deliberate wait off: `--delays-off` on the command line,
//!   `ASHA_DELAYS_OFF` in the environment, or
//!   `{"DELAYS": {"OFF": false}}` in the config file to re-enable
//!   them. It is a forced override, not a default: while on, a delay
//!   key set anywhere (file/ENV/CLI) still resolves to its off value.
//!   Turn it off (`--no-delays-off`) to get the Python-parity waits
//!   back.
//! * `APP.FIRST_ATTEMPT_NO_DELAY` — default **true**. The FIRST
//!   attempt of each connect dispatch starts immediately: no
//!   `APP.PRE_CONNECT_DELAY` settle and no `MANUAL_PAIR.INITIAL_DELAY`
//!   settle (that workflow's single attempt IS the first attempt).
//!   Retry attempts keep their settle. Only meaningful with
//!   `DELAYS.OFF` re-enabled — the master already zeroes the settle.
//!
//! What the master covers (forced to 0 s while on): every
//! Delay-duration setting the registry knows — connect settles, inner
//! Retry waits, reconnect/backoff delays, failure cooldowns, sink
//! Startup/kill settles, forwarding-hold waits, write/flush/send
//! Pacing jitters, and the connection-delay gate's seconds.
//!
//! What it deliberately does NOT touch: poll intervals (loop
//! Granularity — zeroing `MONITOR.ACTIVE_SLEEP` or
//! `PROCESS.REAP_SLEEP` would busy-spin a core), timeouts (they bound
//! Waits, they do not add them), count thresholds, and behavioral
//! Windows such as `ASHA.SILENCE_HOLD_SECONDS` (the silence-detection
//! Hold, not a pacing delay).
//!
//! Keys whose consumer is not (yet) ported to this key
//! (`SCAN.RESTART_DELAY`, `DBUS.MAINLOOP_START_DELAY`, the `BTP.*`
//! Pool pacing, `PP.SEND_SLEEP`) stay listed: any future reader MUST
//! Go through [`seconds`] and then inherits the switch for free.

use asha_config::{ConfigResolver, TypeHint};

/// The master switch's registered id (canonical
/// `RUNTIME.DELAYS.OFF`): CLI `--delays-off`, ENV `ASHA_DELAYS_OFF`,
/// Config `{"DELAYS": {"OFF":...}}`.
pub const DELAYS_OFF_KEY: &str = "DELAYS.OFF";

/// The first-attempt skip's registered id (canonical
/// `BLUETOOTH.CONNECTION.ATTEMPT.FIRST_ATTEMPT_NO_DELAY`): CLI
/// `--app-first-attempt-no-delay`, ENV
/// `ASHA_APP_FIRST_ATTEMPT_NO_DELAY`.
pub const FIRST_ATTEMPT_NO_DELAY_KEY: &str = "APP.FIRST_ATTEMPT_NO_DELAY";

/// Every deliberate-wait key the master switch forces to its off
/// Value. Keys whose consumer is not (yet) ported to this key
/// (`SCAN.RESTART_DELAY`, `DBUS.MAINLOOP_START_DELAY`, the `BTP.*`
/// Pool pacing, `PP.SEND_SLEEP`) stay listed: any future reader MUST
/// Go through [`seconds`] and then inherits the switch for free.
pub const FORCED_OFF_KEYS: &[&str] = &[
    // Connect path
    "APP.PRE_CONNECT_DELAY",
    "APP.RETRY_DELAY",
    "APP.CONNECT_FAILURE_COOLDOWN",
    "RECONN.SECONDARY_INITIAL_DELAY",
    "RECONN.SECONDARY_MAX_DELAY",
    "MANUAL_PAIR.INITIAL_DELAY",
    "DELAY.CONNECTION_SECONDS",
    // Operation retry pacing (ASHA-CONTROL start/stop, volume)
    "RETRY.START_DELAY_S",
    "RETRY.STOP_DELAY_S",
    "RETRY.VOLUME_DELAY_S",
    // Sink lifecycle settles
    "ASHA.STARTUP_DELAY",
    "ASHA.KILL_SETTLE_DELAY",
    // Forwarding hold
    "FORWARDING_HOLD.AUTO_RECOVER_DELAY",
    "FORWARDING_HOLD.RECONNECT_COOLDOWN",
    // Write/flush/send pacing
    "LOCK.FLUSH_DELAY",
    "PP.SEND_SLEEP",
    "BTP.WRITE_DELAY",
    "BTP.HK_SETTLE",
    "BTP.CIRCUIT_COOLDOWN",
    "PL.COOLDOWN",
    // Not-yet-ported consumers (listed on purpose — see the module doc)
    "SCAN.RESTART_DELAY",
    "DBUS.MAINLOOP_START_DELAY",
    // The pair-loop cooldown is a deliberate wait between pairing
    // Passes (PL.COOLDOWN above); poll intervals and behavioral
    // Windows are deliberately absent.
];

/// `DELAYS.OFF` resolved (default true: delays off). The canonical
/// And registered spellings both resolve through the keymap.
pub fn delays_off(resolver: &ConfigResolver) -> bool {
    let registered = resolver.registry().default_of(DELAYS_OFF_KEY).cloned();
    resolver
        .get(DELAYS_OFF_KEY, TypeHint::Bool, registered, None, None)
        .as_bool()
        .unwrap_or(true)
}

/// `APP.FIRST_ATTEMPT_NO_DELAY` resolved (default true).
pub fn first_attempt_no_delay(resolver: &ConfigResolver) -> bool {
    let registered = resolver
        .registry()
        .default_of(FIRST_ATTEMPT_NO_DELAY_KEY)
        .cloned();
    resolver
        .get(
            FIRST_ATTEMPT_NO_DELAY_KEY,
            TypeHint::Bool,
            registered,
            None,
            None,
        )
        .as_bool()
        .unwrap_or(true)
}

/// Resolve one delay-duration setting through the master switch:
///
/// * while `DELAYS.OFF` is on (the default) and `key` is one of
///   [`FORCED_OFF_KEYS`], the answer is 0 s — a forced override, not a
///   default: a value set anywhere (file/ENV/CLI) still resolves to
///   its off value;
/// * otherwise the value resolves normally (registry default when
///   unset; `default` only as the coercion-failure fallback).
///
/// Every deliberate-wait consumer reads its seconds through this
/// Function; non-wait settings (poll intervals, timeouts, thresholds)
/// Must NOT.
pub fn seconds(resolver: &ConfigResolver, key: &str, default: f64) -> f64 {
    if delays_off(resolver) && FORCED_OFF_KEYS.contains(&key) {
        return 0.0;
    }
    let registered = resolver.registry().default_of(key).cloned();
    resolver
        .get(key, TypeHint::Float, registered, None, None)
        .as_f64()
        .unwrap_or(default)
        .max(0.0)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use asha_config::keymap::set_path;
    use asha_config::loader::ConfigLoader;
    use serde_json::{Map, Value};

    use super::*;

    fn resolver(env: &[(&str, &str)], file: &[(&str, Value)]) -> ConfigResolver {
        let env_map: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut doc = Map::new();
        for (k, v) in file {
            set_path(&mut doc, k, v.clone());
        }
        ConfigResolver::new(
            ConfigLoader::with_env(
                Box::new(env_map),
                None,
                None,
                if file.is_empty() { None } else { Some(doc) },
                None,
            )
            .expect("loader"),
        )
    }

    #[test]
    fn the_master_defaults_to_on_and_kills_every_delay() {
        let r = resolver(&[], &[]);
        assert!(delays_off(&r), "DELAYS.OFF default is true (delays off)");
        for key in FORCED_OFF_KEYS {
            assert_eq!(
                seconds(&r, key, 9.9),
                0.0,
                "{key} must be forced to 0 s while the master is on"
            );
        }
    }

    #[test]
    fn a_set_value_still_resolves_to_the_off_value_while_on() {
        // The master is a forced override, not a default.
        let r = resolver(&[], &[("RETRY.START_DELAY_S", Value::from(5.0))]);
        assert_eq!(seconds(&r, "RETRY.START_DELAY_S", 1.0), 0.0);
    }

    #[test]
    fn turning_the_master_off_restores_the_tiers() {
        let r = resolver(&[("ASHA_DELAYS_OFF", "false")], &[]);
        assert!(!delays_off(&r));
        // The registry default flows again.
        assert_eq!(seconds(&r, "RETRY.START_DELAY_S", 9.9), 0.5);
        // And a file value wins over the default.
        let r = resolver(
            &[("ASHA_DELAYS_OFF", "false")],
            &[("RETRY.START_DELAY_S", Value::from(5.0))],
        );
        assert_eq!(seconds(&r, "RETRY.START_DELAY_S", 1.0), 5.0);
    }

    #[test]
    fn poll_intervals_and_windows_are_never_forced() {
        let r = resolver(&[], &[]);
        // The master must not touch poll intervals or behavioral
        // Windows (zeroing them would busy-spin a core).
        assert_eq!(seconds(&r, "MONITOR.ACTIVE_SLEEP", 10.0), 10.0);
        assert_eq!(
            seconds(&r, "PROCESS.REAP_SLEEP", 0.02),
            0.01,
            "the registry default (0.01) wins over the caller fallback"
        );
        assert_eq!(
            seconds(&r, "ASHA.SILENCE_HOLD_SECONDS", 7.0),
            30.0,
            "the registry default (30.0) wins over the caller fallback"
        );
    }

    #[test]
    fn the_master_resolves_from_every_tier() {
        // Registered ENV spelling.
        let r = resolver(&[("ASHA_DELAYS_OFF", "off")], &[]);
        assert!(!delays_off(&r));
        // Canonical ENV spelling.
        let r = resolver(&[("ASHA_RUNTIME_DELAYS_OFF", "false")], &[]);
        assert!(!delays_off(&r));
        // The config-file spelling: {"DELAYS": {"OFF": false}}.
        let r = resolver(&[], &[("DELAYS.OFF", Value::Bool(false))]);
        assert!(!delays_off(&r));
        // The canonical file spelling.
        let r = resolver(&[], &[("RUNTIME.DELAYS.OFF", Value::Bool(false))]);
        assert!(!delays_off(&r));
    }

    #[test]
    fn the_first_attempt_skip_defaults_to_on() {
        let r = resolver(&[], &[]);
        assert!(first_attempt_no_delay(&r));
        let r = resolver(&[("ASHA_APP_FIRST_ATTEMPT_NO_DELAY", "false")], &[]);
        assert!(!first_attempt_no_delay(&r));
    }

    #[test]
    fn undecodable_values_keep_the_registry_default() {
        let r = resolver(
            &[("ASHA_DELAYS_OFF", "false")],
            &[("RETRY.START_DELAY_S", Value::from("soon"))],
        );
        assert_eq!(seconds(&r, "RETRY.START_DELAY_S", 9.9), 0.5);
    }
}
