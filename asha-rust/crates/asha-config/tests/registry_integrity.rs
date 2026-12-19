// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The registry's structural-integrity invariants.
//!
//! These pins hold `registry.json` — the canonical registry since B1 — to
//! Its audited shape, independent of the (legacy-Python) generator: the
//! Same invariant list demonstrated by the planning revision's jq checks
//! (24/24) and mirrored by the stdlib twin in
//! `asha-rust/scripts/extract_registry.py` (verify mode) and
//! `asha-rust/scripts/registry_check.sh` (jq). Together the four
//! Validators are derived from one invariant list (plan, validator
//! Divergence mitigation).

use std::collections::HashSet;

use asha_config::registry::REGISTRY;

#[test]
fn options_count_is_derived_with_a_shrink_sentinel() {
    // 715 = 705 + the combiner/sharing keys (AUDIO.COMBINER_ENABLED,
    // AUDIO.SHARING_ENABLED, AUDIO.SHARING_COUNT — the restored Python
    // design's live controls) + AUDIO.COMBINER_TAKE_DEFAULT (the
    // main-audio routing gate).
    // 705 = 699 (689 + the ten dual-device/routing/GUI keys) + the
    // three phase-80 recovery keys (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION,
    // ASHA.RESTART_SINK_MIN_PAUSE_SECONDS, AUDIO.ROUTING_RECONCILE_INTERVAL)
    // + the three dual-output keys (AUDIO.DUAL_BARRIER,
    // AUDIO.OUTPUT_VOLUME_MODE, AUDIO.OUTPUT_VOLUME_DEFAULT). The
    // earlier 699 pins predated the phase-80 additions.
    // 721 = 720 + ASHA.L2CAP_PENDING_BOUND_MS (the L2CAP
    // candidate-walk pending bound).
    // 734 = 721 + the thirteen r17 configurable-wait keys
    // (APP.CONNECT_ADAPTER_WAIT_BUDGET_S,
    // APP.CONNECT_IN_PROGRESS_FREE_RETRIES,
    // APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER,
    // APP.CONNECT_REFUSED_BACKOFF_CAP_X,
    // RECONN.ADAPTER_OFF_BUDGET_S,
    // RECONN.IN_PROGRESS_FREE_RETRIES,
    // RECONN.WAIT_SAFETY_SLICE_S, DBUS.WAIT_SAFETY_SLICE_S,
    // BTP.CONNECT_FAILURE_RECHECK_S,
    // BTP.CONNECT_IN_PROGRESS_RECHECK_S, BT.RPA_FRESHNESS_S,
    // AUDIO.PULSE_BACKOFF_CAP_S, AUDIO.PIPEWIRE_CALL_TIMEOUT_S).
    let n = REGISTRY.options.len();
    assert_eq!(REGISTRY.schema.len(), n, "schema diverged from options");
    assert!(
        n >= asha_config::registry::SENTINEL_MIN_OPTIONS,
        "registry SHRANK below the sentinel floor {}: {} options",
        asha_config::registry::SENTINEL_MIN_OPTIONS,
        n
    );
}

#[test]
fn options_are_keyed_by_unique_registered_names() {
    let mut seen = HashSet::new();
    for option in &REGISTRY.options {
        assert!(
            seen.insert(option.key.as_str()),
            "duplicate key {}",
            option.key
        );
    }
}

#[test]
fn schema_and_pinned_change_class_cover_exactly_the_options() {
    let keys: HashSet<&str> = REGISTRY.options.iter().map(|o| o.key.as_str()).collect();
    let schema_keys: HashSet<&str> = REGISTRY.schema.keys().map(|k| k.as_str()).collect();
    let pinned_keys: HashSet<&str> = REGISTRY
        .pinned_change_class
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(schema_keys, keys, "schema keyset differs from the options");
    assert_eq!(
        pinned_keys, keys,
        "pinned_change_class keyset differs from the options"
    );
}

#[test]
fn defaults_tree_sections_and_leaves_derive_from_the_options() {
    let sections = REGISTRY
        .defaults
        .as_object()
        .expect("defaults is a JSON object");
    // 37 sections: 36 + DELAYS (the delay master's own
    // Section). 701 leaves: 691 + the three phase-80 recovery keys
    // + the three dual-output keys (AUDIO +3) + AUDIO.COMBINER_
    // TAKE_DEFAULT (the main-audio routing gate).
    // 727 leaves = 714 + the thirteen r17 configurable-wait keys
    // (each registered with its default in this phase).
    assert!(
        sections.len() >= 30,
        "defaults lost sections: {}",
        sections.len()
    );
    let leaves: usize = sections
        .values()
        .map(|v| v.as_object().map_or(1, |m| m.len()))
        .sum();
    // 708 = 707 + the 2026-12-02 event-driven-recovery defaults
    // (RECONN: PRIMARY_ENABLED, PERSISTENT_RECOVERY,
    // PRESENCE_POKE_MIN_INTERVAL, MGMT_OBSERVER, BOND_RECOVERY_ENABLED
    // + ASHA.RUST_SINK_PRESERVE: five leaves, one flat ASHA leaf —
    // six leaves total).
    let n = REGISTRY.options.len();
    let aliases = REGISTRY.alias_ids.len();
    assert_eq!(
        leaves,
        n - aliases,
        "defaults leaf count diverged from options-minus-aliases"
    );
}

#[test]
fn canonical_maps_every_registered_name_onto_a_target() {
    // The 7 alias_ids collapse onto their targets: not a bijection.
    // 715 names / 708 targets: 709/702 + the three phase-80 recovery
    // keys, the three dual-output keys, the main-audio routing gate
    // + the six 2026-12-02 event-driven-recovery keys (each its own
    // canonical target).
    // 734 names / 727 targets: 721/714 + the thirteen r17
    // configurable-wait keys (each its own canonical target).
    let n = REGISTRY.options.len();
    assert_eq!(
        REGISTRY.canonical.len(),
        n,
        "canonical diverged from options"
    );
    let targets: HashSet<&str> = REGISTRY.canonical.values().map(|v| v.as_str()).collect();
    let aliases = REGISTRY.alias_ids.len();
    assert_eq!(targets.len(), n - aliases);
    assert_eq!(REGISTRY.alias_ids.len(), aliases);
    // The canonical keyset is exactly the registered options.
    let keys: HashSet<&str> = REGISTRY.options.iter().map(|o| o.key.as_str()).collect();
    let canonical_keys: HashSet<&str> = REGISTRY.canonical.keys().map(|k| k.as_str()).collect();
    assert_eq!(
        canonical_keys, keys,
        "canonical keyset differs from the options"
    );
}

#[test]
fn file_aliases_keys_are_registered() {
    // Their TARGETS are the keymap file-spelling namespace, validated at
    // Runtime by the keymap module — structural closure does not apply.
    assert_eq!(REGISTRY.file_aliases.len(), 8);
    let keys: HashSet<&str> = REGISTRY.options.iter().map(|o| o.key.as_str()).collect();
    for key in REGISTRY.file_aliases.keys() {
        assert!(
            keys.contains(key.as_str()),
            "file alias {key} is not a registered option"
        );
    }
}

#[test]
fn status_census_is_the_special_entry_accounting() {
    // 18 = 8 reserved + 7 compat-alias (exactly alias_ids) +
    // 2 accept-only-false + 1 deprecated.
    assert_eq!(REGISTRY.status.len(), 18);
    let count = |want: &str| {
        REGISTRY
            .status
            .values()
            .filter(|v| v.as_str() == want)
            .count()
    };
    assert_eq!(count("reserved"), 8);
    assert_eq!(count("compat-alias"), 7);
    assert_eq!(count("accept-only-false"), 2);
    assert_eq!(count("deprecated"), 1);
    let compat_alias: HashSet<&str> = REGISTRY
        .status
        .iter()
        .filter(|(_, v)| v.as_str() == "compat-alias")
        .map(|(k, _)| k.as_str())
        .collect();
    let alias_ids: HashSet<&str> = REGISTRY.alias_ids.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        compat_alias, alias_ids,
        "compat-alias statuses != alias_ids"
    );
}

#[test]
fn int_strict_and_profile_excluded_subset_the_options() {
    // 59 = 56 + the three int keys (AUDIO.START_MIN_SIDES,
    // GTK.ORIGINAL_VOLUME_THROTTLE_MS, GTK.WINDOW_MIN_WIDTH).
    assert_eq!(REGISTRY.int_strict_keys.len(), 59);
    assert_eq!(REGISTRY.profile_excluded.len(), 6);
    let keys: HashSet<&str> = REGISTRY.options.iter().map(|o| o.key.as_str()).collect();
    for key in &REGISTRY.int_strict_keys {
        assert!(
            keys.contains(key.as_str()),
            "int_strict key {key} is not registered"
        );
    }
    for key in &REGISTRY.profile_excluded {
        assert!(
            keys.contains(key.as_str()),
            "profile_excluded key {key} is not registered"
        );
    }
}

#[test]
fn compatibility_keys_are_registered_aliases() {
    assert!(!REGISTRY.compatibility_keys.is_empty());
    let keys: HashSet<&str> = REGISTRY.options.iter().map(|o| o.key.as_str()).collect();
    for (alias, target) in &REGISTRY.compatibility_keys {
        assert!(
            keys.contains(alias.as_str()),
            "compatibility alias {alias} is not registered"
        );
        assert!(
            keys.contains(target.as_str()),
            "compatibility target {target} is not registered"
        );
    }
}

#[test]
fn every_option_carries_cli_flag_and_env_name() {
    // The data doc_check consumes once it reads the registry instead of
    // Importing the Python CLI parser / DEFAULTS (B2).
    for option in &REGISTRY.options {
        assert!(!option.cli_flag.is_empty(), "{} lacks cli_flag", option.key);
        assert!(!option.env_name.is_empty(), "{} lacks env_name", option.key);
        assert!(
            !option.canonical_cli_flag.is_empty(),
            "{} lacks canonical_cli_flag",
            option.key
        );
        assert!(
            !option.canonical_env_name.is_empty(),
            "{} lacks canonical_env_name",
            option.key
        );
    }
    // The legacy flag spellings table is present.
    assert!(
        REGISTRY.cli_aliases.len() > 150,
        "cli_aliases suspiciously small: {}",
        REGISTRY.cli_aliases.len()
    );
}

#[test]
fn derived_counts_move_with_the_registry_not_with_the_code() {
    let n = REGISTRY.options.len();
    let aliases = REGISTRY.alias_ids.len();
    let sections = REGISTRY.defaults.as_object().expect("object");
    let leaves: usize = sections
        .values()
        .map(|v| v.as_object().map_or(1, |m| m.len()))
        .sum();
    assert_eq!(leaves, n - aliases);
    let targets: HashSet<&str> = REGISTRY.canonical.values().map(|v| v.as_str()).collect();
    assert_eq!(targets.len(), n - aliases);
}

#[test]
fn duplicate_keys_still_fail_in_every_index() {
    let n = REGISTRY.options.len();
    let unique: HashSet<&str> = REGISTRY.options.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(unique.len(), n, "options contain a duplicate key");
    assert_eq!(REGISTRY.schema.len(), n, "schema contains a duplicate key");
    assert_eq!(
        REGISTRY.canonical.len(),
        n,
        "canonical contains a duplicate key"
    );
}

#[test]
fn the_shrink_sentinel_is_not_a_stale_high_pin() {
    let n = REGISTRY.options.len();
    assert!(
        n >= asha_config::registry::SENTINEL_MIN_OPTIONS,
        "sentinel floor above the live count {n} — the churn pin is back"
    );
    assert!(n - asha_config::registry::SENTINEL_MIN_OPTIONS <= 32,
        "registry grew {} keys past the sentinel — re-floor it (raising the MINIMUM is always allowed)",
        n - asha_config::registry::SENTINEL_MIN_OPTIONS);
}
