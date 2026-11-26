// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression tests: the RETRY.START_* / RETRY.STOP_*
//! Resolver-to-policy integration.
//!
//! The original bug: `OperationRetryPolicy::from_resolver` built
//! DOTTED keys (`RETRY.START.ENABLED`, `RETRY.START.MAX_RETRIES`, …)
//! That match no registered spelling — the file tier and the registry
//! Defaults never resolved, so the default maximum retry count
//! Silently fell back to 0 (retries disabled) instead of the
//! Registered 3, and `DELAYS.OFF` never forced the START/STOP pacing
//! Delay to zero (the forced-off list is keyed by the registered ids).
//!
//! Every test here drives the PRODUCTION construction path
//! (`OperationRetryPolicy::from_resolver` — and, for the loop-level
//! Tests, `StreamControlEngine::new`) over a real
//! `ConfigLoader`/`ConfigResolver`; the policy structs themselves are
//! Never constructed by hand.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_app::app::stream_control::{
    run_with_retry, AshaWriter, ConnectedDevices, FinalOutcome, OperationRetryPolicy,
    StreamControlEngine, StreamControlSettings, WriteResult,
};
use asha_app::logging::Logger;
use asha_config::keymap::set_path;
use asha_config::loader::ConfigLoader;
use asha_config::resolver::ConfigResolver;
use serde_json::{Map, Value};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Fixture: a real resolver over explicit ENV/CLI/file tiers
// ---------------------------------------------------------------------------

fn resolver(env: &[(&str, &str)], cli: &[(&str, Value)], file: &[(&str, Value)]) -> ConfigResolver {
    let env_map: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let cli_map: HashMap<String, Value> = cli
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    let mut file_doc = Map::new();
    for (dotted, v) in file {
        set_path(&mut file_doc, dotted, v.clone());
    }
    ConfigResolver::new(
        ConfigLoader::with_env(
            Box::new(env_map),
            if cli.is_empty() { None } else { Some(cli_map) },
            None,
            if file.is_empty() {
                None
            } else {
                Some(file_doc)
            },
            None,
        )
        .expect("loader"),
    )
}

/// The engine-level fixture: the production construction path
/// (`StreamControlEngine::new` resolves BOTH policies through
/// `from_resolver`) with a counting, always-failing writer.
struct CountingFailingWriter(AtomicU64);
impl AshaWriter for CountingFailingWriter {
    fn write_asha(&self, _mac: &str, _payload: &[u8], _timeout: f64) -> WriteResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        WriteResult::Failed("test write failure".into())
    }
    fn other_state_for(&self, _mac: &str) -> u8 {
        0
    }
}

struct OneDevice;
impl ConnectedDevices for OneDevice {
    fn list_connected(&self) -> Vec<(String, String)> {
        vec![("AA:BB:CC:DD:EE:FF".into(), "Left Aid".into())]
    }
    fn is_connected(&self, mac: &str) -> bool {
        mac == "AA:BB:CC:DD:EE:FF"
    }
}

/// Poll the write counter until it stabilizes (this baseline's engine
/// Has no is_idle observer; a stable counter means the dispatched
/// Recovery drained).
fn wait_writes_stable(writes: &AtomicU64, deadline_s: f64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs_f64(deadline_s);
    let mut last = 0u64;
    let mut stable = 0;
    while Instant::now() < deadline {
        let n = writes.load(Ordering::SeqCst);
        if n == last && n > 0 {
            stable += 1;
            if stable >= 6 {
                return n;
            }
        } else {
            stable = 0;
            last = n;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    writes.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Defaults
// ---------------------------------------------------------------------------

#[test]
fn default_start_and_stop_policies_resolve_the_registered_defaults() {
    let r = resolver(&[], &[], &[]);
    for prefix in ["RETRY.START", "RETRY.STOP"] {
        let p = OperationRetryPolicy::from_resolver(&r, prefix);
        assert!(p.enabled, "{prefix}.ENABLED registered default is true");
        assert_eq!(
            p.max_retries,
            Some(3),
            "{prefix}.MAX_RETRIES registered default is 3"
        );
        assert!(
            !p.unlimited,
            "{prefix}.UNLIMITED registered default is false"
        );
        assert_eq!(p.on_uncertain, "never", "{prefix}.ON_UNCERTAIN default");
    }
}

#[test]
fn the_default_maximum_retry_count_is_three_not_a_silent_zero() {
    // The core regression: the dotted-key bug made every
    // MAX_RETRIES lookup miss, and the `unwrap_or(0)` fallback then
    // Turned the default into 0 — retries silently disabled.
    let r = resolver(&[], &[], &[]);
    let start = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    let stop = OperationRetryPolicy::from_resolver(&r, "RETRY.STOP");
    assert_eq!(start.max_retries, Some(3));
    assert_eq!(stop.max_retries, Some(3));
}

#[test]
fn the_default_budget_drives_four_attempts_in_the_real_loop() {
    // The resolved default max (3) must reach the ACTUAL consumer:
    // Run_with_retry issues one initial attempt plus three additional.
    let r = resolver(&[], &[], &[]);
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    let writes = AtomicU64::new(0);
    let (outcome, attempts) = run_with_retry(
        &p,
        &AtomicBool::new(false),
        |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            WriteResult::Failed("test".into())
        },
        || true,
    );
    assert_eq!(attempts, 4, "1 initial + 3 additional attempts");
    assert_eq!(writes.load(Ordering::SeqCst), 4);
    assert_eq!(outcome, FinalOutcome::Failed);
}

// ---------------------------------------------------------------------------
// File tier: registered (legacy-flat) and canonical spellings
// ---------------------------------------------------------------------------

#[test]
fn file_overrides_reach_the_policy_under_the_registered_spelling() {
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[],
        &[
            ("RETRY.START_ENABLED", Value::Bool(false)),
            ("RETRY.START_MAX_RETRIES", Value::from(7)),
            ("RETRY.START_ON_UNCERTAIN", Value::from("retry")),
            ("RETRY.START_DELAY_S", Value::from(0.25)),
            ("RETRY.STOP_MAX_RETRIES", Value::from(9)),
        ],
    );
    let start = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert!(!start.enabled);
    assert_eq!(start.max_retries, Some(7));
    assert_eq!(start.on_uncertain, "retry");
    assert_eq!(start.delay_s, 0.25);
    let stop = OperationRetryPolicy::from_resolver(&r, "RETRY.STOP");
    assert_eq!(stop.max_retries, Some(9));
    // STOP keeps its own defaults where not overridden.
    assert!(stop.enabled);
}

#[test]
fn file_overrides_reach_the_policy_under_the_canonical_spelling() {
    // Canonical hierarchical spelling (Python's tree):
    // ASHA.STREAM.RECOVERY.* — one START, one STOP entry.
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[],
        &[
            ("ASHA.STREAM.RECOVERY.START_MAX_RETRIES", Value::from(6)),
            ("ASHA.STREAM.RECOVERY.STOP_ENABLED", Value::Bool(false)),
            ("ASHA.STREAM.RECOVERY.START_DELAY_S", Value::from(1.5)),
        ],
    );
    let start = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert_eq!(start.max_retries, Some(6));
    assert_eq!(start.delay_s, 1.5);
    let stop = OperationRetryPolicy::from_resolver(&r, "RETRY.STOP");
    assert!(!stop.enabled);
}

#[test]
fn the_unregistered_dotted_file_spelling_is_ignored() {
    // `RETRY.START.MAX_RETRIES` (dotted) was the BUG's key form: it is
    // Not a registered spelling (Python never accepted it either), so
    // It must not leak a value into the policy — the registry default
    // Applies.
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[],
        &[
            ("RETRY.START.MAX_RETRIES", Value::from(99)),
            ("RETRY.STOP.ENABLED", Value::Bool(false)),
        ],
    );
    let start = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert_eq!(
        start.max_retries,
        Some(3),
        "the dotted spelling is unregistered: the default must apply"
    );
    let stop = OperationRetryPolicy::from_resolver(&r, "RETRY.STOP");
    assert!(stop.enabled, "the dotted spelling is unregistered");
}

// ---------------------------------------------------------------------------
// ENV tier
// ---------------------------------------------------------------------------

#[test]
fn env_overrides_reach_the_policy() {
    let r = resolver(
        &[
            ("ASHA_DELAYS_OFF", "false"),
            ("ASHA_RETRY_START_ENABLED", "off"),
            ("ASHA_RETRY_START_MAX_RETRIES", "5"),
            ("ASHA_RETRY_START_DELAY_S", "0.75"),
            ("ASHA_RETRY_START_ON_UNCERTAIN", "retry"),
        ],
        &[],
        &[],
    );
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert!(!p.enabled, "\"off\" coerces to false");
    assert_eq!(p.max_retries, Some(5));
    assert_eq!(p.delay_s, 0.75);
    assert_eq!(p.on_uncertain, "retry");
}

#[test]
fn canonical_env_spellings_reach_the_policy() {
    let r = resolver(
        &[
            ("ASHA_DELAYS_OFF", "false"),
            ("ASHA_ASHA_STREAM_RECOVERY_START_MAX_RETRIES", "6"),
            ("ASHA_ASHA_STREAM_RECOVERY_STOP_MAX_RETRIES", "8"),
        ],
        &[],
        &[],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(6)
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.STOP").max_retries,
        Some(8)
    );
}

#[test]
fn env_beats_file_and_file_beats_the_registry_default() {
    // ENV > file.
    let r = resolver(
        &[("ASHA_RETRY_START_MAX_RETRIES", "6")],
        &[],
        &[("RETRY.START_MAX_RETRIES", Value::from(4))],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(6)
    );
    // File > registry default (3).
    let r = resolver(&[], &[], &[("RETRY.START_MAX_RETRIES", Value::from(4))]);
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(4)
    );
}

// ---------------------------------------------------------------------------
// CLI tier and ENV.CLI_OVER_ENV
// ---------------------------------------------------------------------------

#[test]
fn cli_overrides_reach_the_policy() {
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[
            ("retry_start_enabled", Value::Bool(false)),
            ("retry_start_max_retries", Value::from(2)),
            ("retry_stop_max_retries", Value::from(11)),
            ("retry_start_delay_s", Value::from(0.125)),
        ],
        &[],
    );
    let start = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert!(!start.enabled);
    assert_eq!(start.max_retries, Some(2));
    assert_eq!(start.delay_s, 0.125);
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.STOP").max_retries,
        Some(11)
    );
}

#[test]
fn canonical_cli_spellings_reach_the_policy() {
    let r = resolver(
        &[],
        &[("asha_stream_recovery_start_max_retries", Value::from(5))],
        &[],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(5)
    );
}

#[test]
fn cli_beats_file_and_default_env_wins_over_cli() {
    // CLI > file.
    let r = resolver(
        &[],
        &[("retry_start_max_retries", Value::from(12))],
        &[("RETRY.START_MAX_RETRIES", Value::from(4))],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(12)
    );
    // Default precedence: ENV wins over CLI.
    let r = resolver(
        &[("ASHA_RETRY_START_MAX_RETRIES", "2")],
        &[("retry_start_max_retries", Value::from(8))],
        &[],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(2),
        "ENV > CLI under the default order"
    );
}

#[test]
fn cli_over_env_flips_the_tier_order() {
    let r = resolver(
        &[
            ("ASHA_RETRY_START_MAX_RETRIES", "2"),
            ("ASHA_ENV_CLI_OVER_ENV", "true"),
        ],
        &[("retry_start_max_retries", Value::from(8))],
        &[],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").max_retries,
        Some(8),
        "ENV.CLI_OVER_ENV=true must let the CLI tier win"
    );
}

// ---------------------------------------------------------------------------
// Budget semantics: enabled / max / unlimited / uncertain
// ---------------------------------------------------------------------------

#[test]
fn a_disabled_policy_makes_the_initial_attempt_only() {
    let r = resolver(&[("ASHA_RETRY_START_ENABLED", "false")], &[], &[]);
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert!(!p.enabled);
    let writes = AtomicU64::new(0);
    let (outcome, attempts) = run_with_retry(
        &p,
        &AtomicBool::new(false),
        |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            WriteResult::Failed("test".into())
        },
        || true,
    );
    assert_eq!(attempts, 1, "disabled: the initial attempt only");
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert_eq!(outcome, FinalOutcome::Failed);
}

#[test]
fn unlimited_removes_the_numeric_cap() {
    // UNLIMITED=true makes max_retries None; the loop then runs until
    // Invalidation, ignoring the configured (smaller) cap.
    let r = resolver(
        &[
            ("ASHA_RETRY_START_UNLIMITED", "true"),
            ("ASHA_RETRY_START_MAX_RETRIES", "2"),
        ],
        &[],
        &[],
    );
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert!(p.unlimited);
    assert_eq!(p.max_retries, None);
    let writes = AtomicU64::new(0);
    let still_valid = || writes.load(Ordering::SeqCst) < 6;
    let (_outcome, attempts) = run_with_retry(
        &p,
        &AtomicBool::new(false),
        |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            WriteResult::Failed("test".into())
        },
        still_valid,
    );
    assert_eq!(
        attempts, 6,
        "unlimited: the loop must not stop at the configured cap of 2"
    );
}

#[test]
fn negative_retry_counts_clamp_to_zero() {
    let r = resolver(&[], &[], &[("RETRY.START_MAX_RETRIES", Value::from(-5))]);
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert_eq!(
        p.max_retries,
        Some(0),
        "the existing clamp keeps negative input at zero additional attempts"
    );
}

#[test]
fn undecodable_values_keep_the_registered_default() {
    // A value that fails coercion must keep the registry default (3),
    // Never the historical silent 0.
    let r = resolver(
        &[],
        &[],
        &[("RETRY.START_MAX_RETRIES", Value::from("not-a-number"))],
    );
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    assert_eq!(p.max_retries, Some(3));
}

#[test]
fn uncertain_writes_follow_on_uncertain() {
    // Default 'never': an UNCERTAIN first outcome is returned after
    // The initial attempt — never retried.
    let r = resolver(&[], &[], &[]);
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    let (outcome, attempts) = run_with_retry(
        &p,
        &AtomicBool::new(false),
        |_| WriteResult::Uncertain("timeout".into()),
        || true,
    );
    assert_eq!(outcome, FinalOutcome::Uncertain);
    assert_eq!(attempts, 1);

    // 'retry': the UNCERTAIN outcome is retried up to the budget.
    let r = resolver(&[("ASHA_RETRY_START_ON_UNCERTAIN", "retry")], &[], &[]);
    let p = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    let writes = AtomicU64::new(0);
    let (outcome, attempts) = run_with_retry(
        &p,
        &AtomicBool::new(false),
        |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            WriteResult::Uncertain("timeout".into())
        },
        || true,
    );
    assert_eq!(outcome, FinalOutcome::Uncertain);
    assert_eq!(
        attempts, 4,
        "1 initial + 3 additional under the default budget"
    );
    assert_eq!(writes.load(Ordering::SeqCst), 4);
}

// ---------------------------------------------------------------------------
// DELAYS.OFF
// ---------------------------------------------------------------------------

#[test]
fn delays_off_forces_start_and_stop_pacing_to_zero() {
    // Default master ON: even file values are forced to 0 s.
    let r = resolver(
        &[],
        &[],
        &[
            ("RETRY.START_DELAY_S", Value::from(5.0)),
            ("RETRY.STOP_DELAY_S", Value::from(6.0)),
        ],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").delay_s,
        0.0
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.STOP").delay_s,
        0.0
    );
}

#[test]
fn turning_the_master_off_restores_the_pacing_tiers() {
    // Master OFF: a file value flows.
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[],
        &[("RETRY.START_DELAY_S", Value::from(5.0))],
    );
    assert_eq!(
        OperationRetryPolicy::from_resolver(&r, "RETRY.START").delay_s,
        5.0
    );
    // Master OFF, nothing set: the registry default 0.5 s.
    let r = resolver(&[("ASHA_DELAYS_OFF", "false")], &[], &[]);
    for prefix in ["RETRY.START", "RETRY.STOP"] {
        assert_eq!(
            OperationRetryPolicy::from_resolver(&r, prefix).delay_s,
            0.5,
            "{prefix}.DELAY_S registered default is 0.5 s"
        );
    }
}

// ---------------------------------------------------------------------------
// The engine-level production path
// ---------------------------------------------------------------------------

#[test]
fn the_engine_resolves_and_applies_the_configured_start_budget() {
    // Full production path: StreamControlEngine::new resolves BOTH
    // Policies through from_resolver (the same construction the
    // Application makes) and the recovery dispatch applies the resolved
    // Budgets on the wire: RETRY.STOP_ENABLED=false → one Stop write;
    // RETRY.START_MAX_RETRIES=2 → 1 + 2 Start writes.
    let r = resolver(
        &[],
        &[],
        &[
            ("RETRY.START_MAX_RETRIES", Value::from(2)),
            ("RETRY.STOP_ENABLED", Value::Bool(false)),
        ],
    );
    let writer = Arc::new(CountingFailingWriter(AtomicU64::new(0)));
    // Auto-recovery off: the failed dispatch must not queue a second
    // Recovery pass on top of the counted retry loop.
    let mut settings = StreamControlSettings::from_resolver(&r);
    settings.auto_recover = false;
    let engine = StreamControlEngine::new(
        settings,
        &r,
        None,
        writer.clone() as Arc<dyn AshaWriter>,
        Arc::new(OneDevice),
        Logger::new("T"),
    );
    engine.request_stream_recovery("device-a");
    let writes = wait_writes_stable(&writer.0, 10.0);
    engine.shutdown();
    assert_eq!(
        writes, 4,
        "one Stop (disabled policy: initial attempt only) + 1 + 2 Start \
        writes — the configured budget reaches the wire loop"
    );
}

#[test]
fn the_engine_resolves_the_default_budget_of_three_retries() {
    // No tiers at all: the engine's real construction path yields the
    // Registered default budget (3 additional attempts) on the START
    // Side; STOP disabled so the count isolates the start budget.
    let r = resolver(&[], &[("retry_stop_enabled", Value::Bool(false))], &[]);
    let writer = Arc::new(CountingFailingWriter(AtomicU64::new(0)));
    let mut settings = StreamControlSettings::from_resolver(&r);
    settings.auto_recover = false;
    let engine = StreamControlEngine::new(
        settings,
        &r,
        None,
        writer.clone() as Arc<dyn AshaWriter>,
        Arc::new(OneDevice),
        Logger::new("T"),
    );
    engine.request_stream_recovery("device-a");
    let writes = wait_writes_stable(&writer.0, 10.0);
    engine.shutdown();
    assert_eq!(
        writes, 5,
        "one Stop (disabled) + 1 + 3 Start writes — the registered \
        default (3 retries) must reach the wire loop"
    );
}

// ---------------------------------------------------------------------------
// Sanity: the two policy families are independent
// ---------------------------------------------------------------------------

#[test]
fn start_and_stop_policies_resolve_independently() {
    let r = resolver(
        &[],
        &[],
        &[
            ("RETRY.START_MAX_RETRIES", Value::from(7)),
            ("RETRY.STOP_MAX_RETRIES", Value::from(1)),
            ("RETRY.STOP_ENABLED", Value::Bool(false)),
        ],
    );
    let start = OperationRetryPolicy::from_resolver(&r, "RETRY.START");
    let stop = OperationRetryPolicy::from_resolver(&r, "RETRY.STOP");
    assert_eq!(start.max_retries, Some(7));
    assert!(start.enabled);
    assert_eq!(stop.max_retries, Some(1));
    assert!(!stop.enabled);
}
