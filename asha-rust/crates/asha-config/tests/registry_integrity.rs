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
fn options_count_is_pinned() {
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
    assert_eq!(REGISTRY.options.len(), 721);
    assert_eq!(REGISTRY.schema.len(), 721);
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
fn defaults_tree_is_37_sections_and_707_leaves() {
    let sections = REGISTRY
        .defaults
        .as_object()
        .expect("defaults is a JSON object");
    // 37 sections: 36 + DELAYS (the delay master's own
    // Section). 701 leaves: 691 + the three phase-80 recovery keys
    // + the three dual-output keys (AUDIO +3) + AUDIO.COMBINER_
    // TAKE_DEFAULT (the main-audio routing gate).
    assert_eq!(sections.len(), 37, "defaults section count");
    let leaves: usize = sections
        .values()
        .map(|v| v.as_object().map_or(1, |m| m.len()))
        .sum();
    // 708 = 707 + the 2026-12-02 event-driven-recovery defaults
    // (RECONN: PRIMARY_ENABLED, PERSISTENT_RECOVERY,
    // PRESENCE_POKE_MIN_INTERVAL, MGMT_OBSERVER, BOND_RECOVERY_ENABLED
    // + ASHA.RUST_SINK_PRESERVE: five leaves, one flat ASHA leaf —
    // six leaves total).
    assert_eq!(
        leaves, 714,
        "defaults leaf count (shallow: one per section entry) — APP.BLACKLIST gained its Python default; DELAYS.OFF, APP.FIRST_ATTMEPT and MONITOR.ENABLED were later additions; the routing/GUI keys and the main-audio routing gate came last"
    );
}

#[test]
fn canonical_maps_715_registered_names_onto_685_targets() {
    // The 7 alias_ids collapse onto their targets: not a bijection.
    // 715 names / 708 targets: 709/702 + the three phase-80 recovery
    // keys, the three dual-output keys, the main-audio routing gate
    // + the six 2026-12-02 event-driven-recovery keys (each its own
    // canonical target).
    assert_eq!(REGISTRY.canonical.len(), 721);
    let targets: HashSet<&str> = REGISTRY.canonical.values().map(|v| v.as_str()).collect();
    assert_eq!(targets.len(), 714);
    assert_eq!(REGISTRY.alias_ids.len(), 7);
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
    // 58 = 56 + the two int keys (AUDIO.START_MIN_SIDES,
    // GTK.ORIGINAL_VOLUME_THROTTLE_MS).
    assert_eq!(REGISTRY.int_strict_keys.len(), 58);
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
