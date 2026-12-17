// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The generated configuration registry.
//!
//! `registry.json` is produced by `scripts/extract_registry.py` from the
//! Live Python registry (`DEFAULTS`, `hierarchy.CANONICAL`, catalog,
//! `CONFIG_SCHEMA`) and embedded here; it is parsed once at first use.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

static REGISTRY_JSON: &str = include_str!("registry.json");

// INVARIANT: registry.json is embedded at compile time (include_str!) and
// validated by scripts/registry_check.sh / the registry tests; a parse failure
// means the embedded data itself is corrupt and the binary cannot run.
#[allow(clippy::expect_used)]
pub static REGISTRY: LazyLock<Registry> =
    LazyLock::new(|| Registry::from_json(REGISTRY_JSON).expect("embedded registry.json is valid"));

/// The REGISTRY-SHRINK SENTINEL (the deliberate maintenance policy):
/// every structural count assertion elsewhere is DERIVED from the
/// registry itself, so a registry that silently LOST keys would pass
/// all of them — this floor makes shrinkage loud.
/// Maintenance policy:
/// * ADD keys: do nothing (the floor is a MINIMUM, not a pin).
/// * INTENTIONALLY REMOVE keys: lower this in the same commit, with
///   the removal rationale beside it.
/// * Never raise it to "the current count" mechanically — that is
///   the stale-pin churn (715 -> 721 -> 734) this sentinel replaces.
pub const SENTINEL_MIN_OPTIONS: usize = 734;

/// Coercion type hints (`ConfigResolver.get(key, type_hint,...)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeHint {
    Bool,
    Int,
    Float,
    Str,
    List,
    Dict,
}

impl TypeHint {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "bool" => TypeHint::Bool,
            "int" => TypeHint::Int,
            "float" => TypeHint::Float,
            "str" => TypeHint::Str,
            "list" => TypeHint::List,
            "dict" => TypeHint::Dict,
            _ => return None,
        })
    }

    /// Python `hint.__name__` (used verbatim in validator messages).
    pub fn py_name(self) -> &'static str {
        match self {
            TypeHint::Bool => "bool",
            TypeHint::Int => "int",
            TypeHint::Float => "float",
            TypeHint::Str => "str",
            TypeHint::List => "list",
            TypeHint::Dict => "dict",
        }
    }
}

/// One registered setting: its registered id, default, every accepted
/// Spelling, and both CLI/ENV naming schemes.
#[derive(Debug, Clone, Deserialize)]
pub struct ConfigOption {
    /// Registered id (`APP.DEBUG`).
    #[serde(rename = "key")]
    pub key: String,
    pub default: Value,
    /// Every spelling in source-resolution order: canonical hierarchical
    /// Name first, then the registered id and its pre-existing aliases.
    pub source_keys: Vec<String>,
    pub cli_dest: String,
    pub cli_flag: String,
    pub env_name: String,
    pub canonical_key: String,
    pub canonical_cli_dest: String,
    pub canonical_cli_flag: String,
    pub canonical_env_name: String,
}

/// One schema rule. Common constraint fields are typed; the long tail is
/// Kept verbatim so new constraints never break the parse.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SchemaRule {
    #[serde(rename = "type", default)]
    pub ty: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub exclusive_min: bool,
    #[serde(default)]
    pub allow_random: bool,
    #[serde(default)]
    pub choices: Option<Vec<Value>>,
    #[serde(default)]
    pub cli_key: Option<String>,
    #[serde(default)]
    pub env_key_setting: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub allow_empty: bool,
    #[serde(default)]
    pub numeric_value: bool,
    #[serde(default)]
    pub requires_string: bool,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub min_groups: Option<usize>,
    #[serde(default)]
    pub empty_uses_default: bool,
    #[serde(default)]
    pub nonempty_executable: bool,
    #[serde(default)]
    pub nonempty_command: bool,
    #[serde(default)]
    pub argv: bool,
    #[serde(default)]
    pub command_matrix: bool,
    #[serde(default)]
    pub trace_tokens: bool,
    #[serde(default)]
    pub int_items: Option<(i64, i64)>,
    #[serde(default)]
    pub environment_prefix: bool,
}

/// The parsed registry.
pub struct Registry {
    /// Factory defaults as the nested registered-id hierarchy
    /// (`DEFAULTS["SECTION"]["KEY"]`).
    pub defaults: Value,
    /// Registered id -> canonical hierarchical name.
    /// Order-preserving (IndexMap): the Python side iterates its
    /// CANONICAL_BY_ID in registry insertion order, and the loader's
    /// Legacy-name diagnostics build a user-visible message from that
    /// Iteration — the Rust replay must reproduce the identical order
    /// (differential case _sink_launcher_keys_no_unknown_warning).
    pub canonical: IndexMap<String, String>,
    /// Registered id -> pinned runtime-edit classification (string class,
    /// Or a boolean for entries whose class is not a simple string).
    pub pinned_change_class: HashMap<String, Value>,
    /// Registered ids that are not plain active settings.
    pub status: HashMap<String, String>,
    /// Ids the loader treats as alternate spellings of another id.
    pub alias_ids: HashSet<String>,
    /// Order-preserving for the same reason as `canonical`: the conflict
    /// Warnings iterate this table and Python iterates its dict in
    /// Insertion order.
    pub compatibility_keys: IndexMap<String, String>,
    /// JSON-file legacy locations that alias a canonical key.
    /// Order-preserving for the same reason as `canonical`.
    pub file_aliases: IndexMap<String, String>,
    pub cli_aliases: HashMap<String, String>,
    pub options: Vec<ConfigOption>,
    pub schema: HashMap<String, SchemaRule>,
    /// Keys whose int coercion must not silently truncate fraction input.
    pub int_strict_keys: HashSet<String>,
    pub profile_excluded: HashSet<String>,
    by_key: HashMap<String, usize>,
    by_canonical: HashMap<String, usize>,
}

impl Registry {
    fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Raw {
            defaults: Value,
            // The three order-preserving maps MUST deserialize as IndexMap:
            // Serde_json's preserve_order parses JSON objects in document
            // Order, and Python's message order is the document order of
            // The generated registry.json.
            canonical: IndexMap<String, String>,
            pinned_change_class: HashMap<String, Value>,
            status: HashMap<String, String>,
            alias_ids: HashSet<String>,
            compatibility_keys: IndexMap<String, String>,
            file_aliases: IndexMap<String, String>,
            cli_aliases: HashMap<String, String>,
            options: Vec<ConfigOption>,
            schema: HashMap<String, SchemaRule>,
            int_strict_keys: HashSet<String>,
            profile_excluded: HashSet<String>,
        }
        let raw: Raw = serde_json::from_str(json)?;
        let by_key = raw
            .options
            .iter()
            .enumerate()
            .map(|(i, o)| (o.key.clone(), i))
            .collect();
        let by_canonical = raw
            .options
            .iter()
            .enumerate()
            // Canonical names are owned by their primary id only — alias
            // Ids (PRIMARY_ID_BY_CANONICAL in Python) never own a
            // Canonical name, so a canonical lookup resolves to the
            // Primary owner even when the alias appears later in the list.
            .filter(|(_, o)| !raw.alias_ids.contains(&o.key))
            .map(|(i, o)| (o.canonical_key.clone(), i))
            .collect();
        Ok(Self {
            defaults: raw.defaults,
            canonical: raw.canonical,
            pinned_change_class: raw.pinned_change_class,
            status: raw.status,
            alias_ids: raw.alias_ids,
            compatibility_keys: raw.compatibility_keys,
            file_aliases: raw.file_aliases,
            cli_aliases: raw.cli_aliases,
            options: raw.options,
            schema: raw.schema,
            int_strict_keys: raw.int_strict_keys,
            profile_excluded: raw.profile_excluded,
            by_key,
            by_canonical,
        })
    }

    pub fn option(&self, name: &str) -> Option<&ConfigOption> {
        if let Some(i) = self.by_key.get(name) {
            return Some(&self.options[*i]);
        }
        if let Some(i) = self.by_canonical.get(name) {
            return Some(&self.options[*i]);
        }
        None
    }

    pub fn default_of(&self, key: &str) -> Option<&Value> {
        self.option(key).map(|o| &o.default)
    }

    /// Nested lookup `SECTION.KEY` in the defaults tree (registered-id
    /// Spelling, as `ConfigResolver._nested_get(defaults, key)`).
    pub fn nested_default(&self, dotted: &str) -> Option<&Value> {
        let mut node = &self.defaults;
        for part in dotted.split('.') {
            node = node.get(part)?;
        }
        Some(node)
    }

    /// Whether a hardware profile may supply `key` (profile-excluded keys
    /// Decide where the configuration sources themselves are read).
    pub fn profile_excluded(&self, key: &str) -> bool {
        self.profile_excluded.contains(key) || key.starts_with("ENV.")
    }
}

/// Nested dotted lookup in a JSON object (`_nested_get`).
pub fn nested_get<'a>(node: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut node = node;
    for part in dotted.split('.') {
        node = node.get(part)?;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_loads() {
        // 708 = 705 + the combiner/sharing keys (AUDIO.COMBINER_ENABLED,
        // AUDIO.SHARING_ENABLED, AUDIO.SHARING_COUNT)
        // 705 = 699 (689 + the ten dual-device/routing/GUI keys:
        // AUDIO.BACKEND, AUDIO.NATIVE_FALLBACK_POLICY, AUDIO.ROUTING_MODE,
        // AUDIO.TARGET1_MODE, AUDIO.TARGET2_MODE, AUDIO.START_MIN_SIDES,
        // AUDIO.START_CONCURRENT, GTK.DESIGN,
        // GTK.ORIGINAL_VOLUME_THROTTLE_MS, APP.DEVICE_LIFECYCLE_LOG)
        // + the phase-80 recovery keys (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION,
        // ASHA.RESTART_SINK_MIN_PAUSE_SECONDS, AUDIO.ROUTING_RECONCILE_INTERVAL —
        // the earlier 699 pin predated them)
        // + the dual-output keys (AUDIO.DUAL_BARRIER,
        // AUDIO.OUTPUT_VOLUME_MODE, AUDIO.OUTPUT_VOLUME_DEFAULT).
        // 709 = 703 + the six event-driven-recovery keys
        // (RECONN.PRIMARY_ENABLED, RECONN.PERSISTENT_RECOVERY,
        // RECONN.PRESENCE_POKE_MIN_INTERVAL, RECONN.MGMT_OBSERVER,
        // RECONN.BOND_RECOVERY_ENABLED, ASHA.RUST_SINK_PRESERVE —
        // the 2026-12-02 recovery phase).
        // 715 = 709 + the six event-driven-recovery keys
        // (RECONN.PRIMARY_ENABLED, RECONN.PERSISTENT_RECOVERY,
        // RECONN.PRESENCE_POKE_MIN_INTERVAL, RECONN.MGMT_OBSERVER,
        // RECONN.BOND_RECOVERY_ENABLED, ASHA.RUST_SINK_PRESERVE —
        // the 2026-12-02 recovery phase).
        // 721 = 720 + ASHA.L2CAP_PENDING_BOUND_MS (the L2CAP
        // candidate-walk fix's configurable pending bound).
        // 732 = 721 + the eleven r17 configurable-wait keys
        // (APP.CONNECT_ADAPTER_WAIT_BUDGET_S,
        // APP.CONNECT_IN_PROGRESS_FREE_RETRIES,
        // APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER,
        // APP.CONNECT_REFUSED_BACKOFF_CAP_X,
        // RECONN.ADAPTER_OFF_BUDGET_S,
        // RECONN.IN_PROGRESS_FREE_RETRIES,
        // RECONN.WAIT_SAFETY_SLICE_S,
        // BTP.CONNECT_FAILURE_RECHECK_S,
        // BTP.CONNECT_IN_PROGRESS_RECHECK_S,
        // DBUS.WAIT_SAFETY_SLICE_S, BT.RPA_FRESHNESS_S —
        // the 2026-12-11 r17 unbounded-wait phase), plus the two
        // audio waits (AUDIO.PULSE_BACKOFF_CAP_S,
        // AUDIO.PIPEWIRE_CALL_TIMEOUT_S).
        // DERIVED, not pinned: the indexes must agree with one
        // another; the shrinkage guard is the SENTINEL floor.
        let n = REGISTRY.options.len();
        assert_eq!(REGISTRY.schema.len(), n, "schema diverged from options");
        assert_eq!(
            REGISTRY.canonical.len(),
            n,
            "canonical diverged from options"
        );
        assert!(
            n >= SENTINEL_MIN_OPTIONS,
            "registry SHRANK below the sentinel floor {SENTINEL_MIN_OPTIONS}: \
             {n} options — if this removal is intentional, lower \
             SENTINEL_MIN_OPTIONS in the same commit with the rationale"
        );
        assert!(!REGISTRY.canonical.is_empty());
    }

    #[test]
    fn defaults_match_registered_options() {
        // Every option's default must be reachable through the nested
        // Registered-id tree exactly once (pure-literal registry).
        for option in &REGISTRY.options {
            let nested = REGISTRY.nested_default(&option.key);
            assert_eq!(
                nested,
                Some(&option.default),
                "nested default mismatch for {}",
                option.key
            );
        }
    }

    #[test]
    fn known_settings_resolve_in_both_spellings() {
        let opt = REGISTRY.option("APP.PRIMARY_DEVICES").unwrap();
        assert_eq!(opt.canonical_key, "APP.SESSION.DEVICES.PRIMARY_DEVICES");
        assert_eq!(opt.env_name, "ASHA_APP_PRIMARY_DEVICES");
        assert_eq!(
            opt.canonical_env_name,
            "ASHA_APP_SESSION_DEVICES_PRIMARY_DEVICES"
        );
        assert_eq!(opt.cli_flag, "--app-primary-devices");
        assert_eq!(
            REGISTRY.option("AUDIO.LAT1").unwrap().default,
            Value::from(34)
        );
        let rule = &REGISTRY.schema["AUDIO.LAT1"];
        assert_eq!(rule.ty, "int");
        assert_eq!(rule.min, Some(0.0));
        assert_eq!(rule.max, Some(500.0));
    }

    #[test]
    fn routing_settings_resolve_in_both_spellings() {
        // The ten additions: canonical-first source order,
        // Registered-id fallback, choices validation, nested defaults.
        let backend = REGISTRY.option("AUDIO.BACKEND").unwrap();
        assert_eq!(backend.default, Value::from("legacy"));
        assert_eq!(backend.source_keys[0], "AUDIO.BACKEND.MODE");
        assert_eq!(backend.env_name, "ASHA_AUDIO_BACKEND");
        assert_eq!(backend.canonical_env_name, "ASHA_AUDIO_BACKEND_MODE");
        assert_eq!(
            REGISTRY.schema["AUDIO.BACKEND"]
                .choices
                .as_ref()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["legacy", "native-preferred", "native-only"]
        );
        let routing = REGISTRY.option("AUDIO.ROUTING_MODE").unwrap();
        assert_eq!(routing.canonical_key, "AUDIO.ROUTING.MODE");
        assert_eq!(routing.cli_flag, "--audio-routing-mode");
        let min_sides = REGISTRY.option("AUDIO.START_MIN_SIDES").unwrap();
        assert_eq!(min_sides.default, Value::from(1));
        let rule = &REGISTRY.schema["AUDIO.START_MIN_SIDES"];
        assert_eq!(rule.ty, "int");
        assert_eq!(rule.min, Some(1.0));
        assert_eq!(rule.max, Some(2.0));
        let design = REGISTRY.option("GTK.DESIGN").unwrap();
        assert_eq!(design.default, Value::from("original"));
        assert_eq!(design.canonical_key, "UI.APPLICATION.DESIGN");
        assert_eq!(
            REGISTRY
                .option("APP.DEVICE_LIFECYCLE_LOG")
                .unwrap()
                .canonical_key,
            "LOGGING.DIAGNOSTICS.DEVICE_LIFECYCLE"
        );
        assert_eq!(
            REGISTRY.nested_default("GTK.ORIGINAL_VOLUME_THROTTLE_MS"),
            Some(&Value::from(500))
        );
    }

    #[test]
    fn alias_ids_never_own_canonical_names() {
        for id in &REGISTRY.alias_ids {
            let canon = &REGISTRY.canonical[id];
            let owner = REGISTRY.option(canon).expect("canonical is registered");
            assert_ne!(&owner.key, id, "{id} must not own {canon}");
        }
    }
}
