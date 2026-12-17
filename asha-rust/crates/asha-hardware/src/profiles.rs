// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hardware-matched configuration profiles.
//!
//! Definitions live in their own JSON file, never in the application
//! configuration. Everything here is pure policy: parsing and
//! validating definitions, matching them against a
//! [`HardwareInventory`] and choosing at most one profile. Discovery
//! is [`crate::sysfs`]; merging into the effective configuration is
//! the loader's profile tier. Matching uses hardware IDs only, never
//! names or device paths.
//!
//! Matching policy (conservative, see
//! [`physical_relation`][crate::sysfs::physical_relation]): sysfs
//! cannot prove that a Wi-Fi PCI function and a USB Bluetooth device
//! are the same physical adapter. An entry that names both sides
//! therefore matches only when exactly one device satisfies each
//! side; several candidates on either side make the entry ambiguous
//! and it is skipped with a diagnostic. An entry naming one side
//! needs no pairing.
//!
//! Port of `asha_manager/hardware/profiles.py`. The
//! settings-registry validation uses the `asha-config` crate (the
//! behavioral port of the Python config system), so a profile's
//! `settings` are validated exactly like configuration files.
//!
//! # Boundary (documented)
//!
//! The application still resolves profiles through the Python
//! package; this crate is the Rust migration of the same behavior
//! (differentially tested) and the future in-process consumer. No
//! FFI surface is exposed yet.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::cache;
use crate::paths::resolve_beside_config;
use crate::sysfs::{self, physical_relation, DiscoveredDevice, HardwareInventory};

pub const PROFILE_FILE_NAME: &str = "hardware_profiles.json";
pub const EMPTY_PROFILE_FILE: &str = "{\n  \"profiles\": {}\n}\n";
const MAX_MATCH_ENTRIES: usize = 64;
const PRIORITY_RANGE: (i64, i64) = (-1000, 1000);
const MAX_NAME_LEN: usize = 64;

/// The `HARDWARE_PROFILES.*` settings (read before any profile
/// applies) — the port of the Python `HardwareProfileSettings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareProfileSettings {
    pub enabled: bool,
    pub config_path: String,
    pub cache_enabled: bool,
    pub cache_path: String,
}

impl Default for HardwareProfileSettings {
    fn default() -> Self {
        // The registry defaults (HARDWARE_PROFILES.*): enabled, the
        // file beside the application configuration, cache on.
        HardwareProfileSettings {
            enabled: true,
            config_path: String::new(),
            cache_enabled: true,
            cache_path: String::new(),
        }
    }
}

/// One side's requirement: a bus and sorted `(field, value)` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    pub bus: Option<String>,
    pub fields: Vec<(String, String)>,
}

/// One `match_any` entry: optional Wi-Fi and Bluetooth sides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchEntry {
    pub wifi: Option<Requirement>,
    pub bluetooth: Option<Requirement>,
}

/// One validated profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareProfile {
    pub name: String,
    pub priority: i64,
    pub match_any: Vec<MatchEntry>,
    pub settings: Map<String, Value>,
}

/// The selection outcome: at most one profile, every matched name,
/// and the diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub selected: Option<HardwareProfile>,
    pub matched: Vec<String>,
    pub messages: Vec<(String, String)>,
}

/// What the profile stage decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileResolution {
    pub settings: Map<String, Value>,
    pub selected: Option<String>,
    pub path: PathBuf,
    pub messages: Vec<(String, String)>,
}

/// Invalid profile file or definitions; `errors` holds one
/// actionable line each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileError {
    pub errors: Vec<String>,
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.errors.join("; "))
    }
}
impl std::error::Error for ProfileError {}

/// Deterministic location: empty `configured` →
/// `hardware_profiles.json` beside the application configuration
/// file; `~` expands; a relative path is relative to that directory,
/// never the working directory.
pub fn resolve_profile_path(configured: &str, app_config_path: &str) -> PathBuf {
    resolve_beside_config(configured, app_config_path, PROFILE_FILE_NAME)
}

/// Create parent directories and an inert empty profile file when
/// none exists. Never overwrites (exclusive create) and never writes
/// an active profile. Returns a warning text when permissions or the
/// filesystem prevent it, else `None`.
pub fn ensure_profile_file(path: &Path) -> Option<String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            use std::io::Write;
            let _ = file.write_all(EMPTY_PROFILE_FILE.as_bytes());
            None
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
        Err(e) => Some(format!(
            "{}: cannot create the profile file ({e})",
            path.display()
        )),
    }
}

/// Parsed JSON, or `None` when the file does not exist. Anything else
/// wrong raises `ProfileError`.
pub fn load_profile_file(path: &Path) -> Result<Option<Value>, ProfileError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| ProfileError {
                errors: vec![format!("{}: invalid JSON: {e}", path.display())],
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ProfileError {
            errors: vec![format!(
                "{}: cannot read the profile file ({e})",
                path.display()
            )],
        }),
    }
}

// ------------------------------------------------------------ settings validation

/// The registered leaf keys a profile's `settings` names (either
/// spelling). Port of `_leaf_ids`.
fn leaf_ids(settings: &Map<String, Value>) -> Vec<String> {
    use asha_config::registry::REGISTRY;
    // The Python's _leaf_ids matches against configuration_options()
    // (the registered IDS) plus the alias/canonical/compatibility
    // name sets; a profile may spell a setting by id or canonical
    // name — both must be recognized.
    let mut names: std::collections::HashSet<&str> = REGISTRY
        .options
        .iter()
        .flat_map(|o| [o.key.as_str(), o.canonical_key.as_str()])
        .collect();
    for value in REGISTRY.file_aliases.values() {
        names.insert(value.as_str());
    }
    for key in REGISTRY.compatibility_keys.values() {
        names.insert(key.as_str());
    }
    for key in REGISTRY.canonical.values() {
        names.insert(key.as_str());
    }
    let mut found = Vec::new();
    fn walk(
        node: &Map<String, Value>,
        prefix: &str,
        names: &std::collections::HashSet<&str>,
        found: &mut Vec<String>,
    ) {
        for (key, value) in node {
            let dotted = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if names.contains(dotted.as_str()) {
                found.push(asha_config::keymap::registered_id(&dotted).to_owned());
            } else if let Some(map) = value.as_object() {
                walk(map, &dotted, names, found);
            }
        }
    }
    walk(settings, "", &names, &mut found);
    found
}

/// Errors for one profile's `settings` object: structure, unknown
/// names, settings a profile may not supply, and every value against
/// the registry schema (ENV/CLI never consulted). Port of
/// `validate_settings`.
pub fn validate_settings(settings: &Value, where_: &str) -> Vec<String> {
    use asha_config::loader::ConfigLoader;
    use asha_config::registry::REGISTRY;
    use asha_config::resolver::ConfigResolver;
    use asha_config::validator;

    let Some(map) = settings.as_object() else {
        return vec![format!(
            "{where_}: \"settings\" must be an object, got {}",
            type_name(settings)
        )];
    };
    let (errors, warnings) = validator::file_diagnostics(map);
    let mut problems: Vec<String> = errors
        .iter()
        .map(|text| format!("{where_}.settings: {text}"))
        .collect();
    // Advisories about accepted legacy spellings are harmless; unknown
    // names and contradictory spellings are mistakes a profile must
    // not carry.
    problems.extend(
        warnings
            .iter()
            .filter(|text| text.contains("unknown setting") || text.contains("conflicts with"))
            .map(|text| format!("{where_}.settings: {text}")),
    );
    let ids = leaf_ids(map);
    for key in &ids {
        if REGISTRY.profile_excluded(key) {
            problems.push(format!(
                "{where_}.settings: {key} locates or selects configuration and cannot be set by a profile"
            ));
        }
    }
    if !problems.is_empty() {
        return problems;
    }
    // An isolated loader (no ENV, no CLI) resolves the profile's own
    // file data; schema validation then sees exactly what a profile
    // would supply.
    let loader = ConfigLoader::new(
        None,
        Some("ASHA_HARDWARE_PROFILE_VALIDATION_ISOLATED".to_owned()),
        None,
        Some(map.clone()),
    );
    match loader {
        Ok(loader) => {
            let resolver = ConfigResolver::new(loader);
            let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            validator::validate_keys(&resolver, &id_refs)
                .into_iter()
                .map(|text| format!("{where_}.settings: {text}"))
                .collect()
        }
        Err(e) => vec![format!("{where_}.settings: {e}")],
    }
}

/// Format a JSON value like Python's `repr` (the error lines are the
/// observable contract shared with the Python implementation).
fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("'{s}'"),
        Value::Array(_) => "list".to_owned(),
        Value::Object(_) => "dict".to_owned(),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// ------------------------------------------------------------ parsing

fn side_spec(side: &str) -> (&'static str, &'static [(&'static str, usize)]) {
    if side == "wifi" {
        (
            "pci",
            &[
                ("vendor", 4),
                ("device", 4),
                ("subsystem_vendor", 4),
                ("subsystem_device", 4),
                ("revision", 2),
                ("class", 6),
            ],
        )
    } else {
        ("usb", &[("vendor", 4), ("device", 4), ("bcd_device", 4)])
    }
}

fn parse_side(side: &str, raw: &Value, where_: &str) -> (Option<Requirement>, Vec<String>) {
    let (expected_bus, fields) = side_spec(side);
    let Some(map) = raw.as_object() else {
        return (
            None,
            vec![format!(
                "{where_}.{side}: must be an object, got {}",
                type_name(raw)
            )],
        );
    };
    let mut errors = Vec::new();
    let mut bus = None;
    let mut parsed: Vec<(String, String)> = Vec::new();
    for (key, value) in map {
        if key == "bus" {
            match value.as_str() {
                Some(bus_value) if bus_value == expected_bus => bus = Some(bus_value.to_owned()),
                _ => errors.push(format!(
                    "{where_}.{side}.bus: {value:?}; only \"{expected_bus}\" is discovered for {side}"
                )),
            }
        } else if let Some(&(_, width)) = fields.iter().find(|(name, _)| name == key) {
            match value.as_str().and_then(|v| sysfs::normalize_hex(Some(v), width)) {
                Some(normalized) => parsed.push((key.clone(), normalized)),
                None => errors.push(format!(
                    "{where_}.{side}.{key}: {}; expected 1-{width} hex digits as text, optional 0x prefix",
                    py_repr(value)
                )),
            }
        } else {
            let allowed: Vec<&str> = std::iter::once("bus")
                .chain(fields.iter().map(|(name, _)| *name))
                .collect();
            errors.push(format!(
                "{where_}.{side}.{key}: unknown field (allowed: {})",
                allowed.join(", ")
            ));
        }
    }
    if errors.is_empty() && parsed.is_empty() {
        errors.push(format!(
            "{where_}.{side}: needs at least one identifier besides bus (an empty requirement would match any device)"
        ));
    }
    parsed.sort();
    (
        if errors.is_empty() {
            Some(Requirement {
                bus,
                fields: parsed,
            })
        } else {
            None
        },
        errors,
    )
}

fn parse_entry(raw: &Value, where_: &str) -> (Option<MatchEntry>, Vec<String>) {
    let Some(map) = raw.as_object() else {
        return (
            None,
            vec![format!(
                "{where_}: must be an object, got {}",
                type_name(raw)
            )],
        );
    };
    let mut errors = Vec::new();
    let mut sides: BTreeMap<&str, Option<Requirement>> = BTreeMap::new();
    for (key, value) in map {
        if key == "wifi" || key == "bluetooth" {
            let (requirement, side_errors) = parse_side(key, value, where_);
            errors.extend(side_errors);
            sides.insert(key, requirement);
        } else {
            errors.push(format!(
                "{where_}.{key}: unknown field (allowed: wifi, bluetooth)"
            ));
        }
    }
    if sides.is_empty() {
        errors.push(format!("{where_}: needs \"wifi\" and/or \"bluetooth\""));
    }
    (
        if errors.is_empty() {
            Some(MatchEntry {
                wifi: sides.get("wifi").cloned().flatten(),
                bluetooth: sides.get("bluetooth").cloned().flatten(),
            })
        } else {
            None
        },
        errors,
    )
}

fn valid_profile_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return false;
    }
    let Some(first) = name.chars().next() else {
        return false;
    };
    if !(first.is_ascii_alphanumeric()) {
        return false;
    }
    name.chars()
        .skip(1)
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Validated profiles keyed by name; raises `ProfileError` listing
/// every problem found.
pub fn parse_profiles(data: &Value) -> Result<BTreeMap<String, HardwareProfile>, ProfileError> {
    let Some(map) = data.as_object() else {
        return Err(ProfileError {
            errors: vec![format!(
                "profile file root must be an object, got {}",
                type_name(data)
            )],
        });
    };
    let mut errors: Vec<String> = map
        .keys()
        .filter(|key| key.as_str() != "profiles")
        .map(|key| format!("{key}: unknown top-level field (allowed: profiles)"))
        .collect();
    let Some(raw_profiles) = map.get("profiles") else {
        return Err(ProfileError {
            errors: vec![
                "\"profiles\" must be an object mapping profile names to definitions".into(),
            ],
        });
    };
    let Some(raw_profiles) = raw_profiles.as_object() else {
        return Err(ProfileError {
            errors: vec![
                "\"profiles\" must be an object mapping profile names to definitions".into(),
            ],
        });
    };
    let mut profiles = BTreeMap::new();
    for (name, raw) in raw_profiles {
        let where_ = format!("profiles.{name}");
        if !valid_profile_name(name) {
            errors.push(format!(
                "{where_}: invalid profile name (letters, digits, \"_\", \".\", \"-\"; at most 64 characters, starting alphanumeric)"
            ));
            continue;
        }
        let Some(raw) = raw.as_object() else {
            errors.push(format!(
                "{where_}: must be an object, got {}",
                type_name(raw)
            ));
            continue;
        };
        let before = errors.len();
        errors.extend(
            raw.keys()
                .filter(|key| !matches!(key.as_str(), "match_any" | "settings" | "priority"))
                .map(|key| {
                    format!(
                        "{where_}.{key}: unknown field (allowed: match_any, settings, priority)"
                    )
                }),
        );
        let priority = raw.get("priority").cloned().unwrap_or(Value::from(0));
        let priority = match priority.as_i64() {
            Some(priority) if (PRIORITY_RANGE.0..=PRIORITY_RANGE.1).contains(&priority) => priority,
            _ => {
                errors.push(format!(
                    "{where_}.priority: {}; expected an integer {}..{}",
                    py_repr(&priority),
                    PRIORITY_RANGE.0,
                    PRIORITY_RANGE.1
                ));
                0
            }
        };
        let raw_entries = raw.get("match_any");
        let mut entries = Vec::new();
        match raw_entries {
            Some(Value::Array(list)) if !list.is_empty() => {
                if list.len() > MAX_MATCH_ENTRIES {
                    errors.push(format!(
                        "{where_}.match_any: {} entries; at most {MAX_MATCH_ENTRIES}",
                        list.len()
                    ));
                } else {
                    for (index, raw_entry) in list.iter().enumerate() {
                        let (entry, entry_errors) =
                            parse_entry(raw_entry, &format!("{where_}.match_any[{index}]"));
                        errors.extend(entry_errors);
                        if let Some(entry) = entry {
                            entries.push(entry);
                        }
                    }
                }
            }
            _ => errors.push(format!(
                "{where_}.match_any: must be a non-empty list of hardware combinations"
            )),
        }
        let settings = match raw.get("settings") {
            None => {
                errors.push(format!("{where_}.settings: missing"));
                Map::new()
            }
            Some(settings) => {
                let settings_errors = validate_settings(settings, &where_);
                let clean = settings_errors.is_empty();
                errors.extend(settings_errors);
                if clean {
                    settings.as_object().cloned().unwrap_or_default()
                } else {
                    Map::new()
                }
            }
        };
        if errors.len() == before {
            profiles.insert(
                name.clone(),
                HardwareProfile {
                    name: name.clone(),
                    priority,
                    match_any: entries,
                    settings,
                },
            );
        }
    }
    if !errors.is_empty() {
        return Err(ProfileError { errors });
    }
    Ok(profiles)
}

// ------------------------------------------------------------ matching

fn satisfies(requirement: &Requirement, device: &DiscoveredDevice) -> bool {
    if let Some(bus) = &requirement.bus {
        if device.bus != bus.as_str() {
            return false;
        }
    }
    requirement
        .fields
        .iter()
        .all(|(name, value)| device.value(name) == Some(value.as_str()))
}

/// (matched, notes). Missing observed attributes never satisfy a
/// specified field.
pub fn match_profile(
    profile: &HardwareProfile,
    inventory: &HardwareInventory,
) -> (bool, Vec<String>) {
    let mut notes = Vec::new();
    for (index, entry) in profile.match_any.iter().enumerate() {
        let wifi = entry.wifi.as_ref().map(|requirement| {
            inventory
                .wifi
                .iter()
                .filter(|d| satisfies(requirement, d))
                .collect::<Vec<_>>()
        });
        let bluetooth = entry.bluetooth.as_ref().map(|requirement| {
            inventory
                .bluetooth
                .iter()
                .filter(|d| satisfies(requirement, d))
                .collect::<Vec<_>>()
        });
        if entry.wifi.is_some() && wifi.as_ref().map(|w| w.is_empty()).unwrap_or(true) {
            continue;
        }
        if entry.bluetooth.is_some() && bluetooth.as_ref().map(|b| b.is_empty()).unwrap_or(true) {
            continue;
        }
        if let (Some(wifi), Some(bluetooth)) = (wifi.as_ref(), bluetooth.as_ref()) {
            if wifi.len() > 1 || bluetooth.len() > 1 {
                notes.push(format!(
                    "profile {} match_any[{index}] skipped: ambiguous pairing ({} Wi-Fi and {} Bluetooth candidates; physical association cannot be verified)",
                    profile.name,
                    wifi.len(),
                    bluetooth.len()
                ));
                continue;
            }
            notes.push(format!(
                "profile {} match_any[{index}]: Wi-Fi and Bluetooth are both present; physical association is {}",
                profile.name,
                physical_relation(wifi[0], bluetooth[0])
            ));
        }
        return (true, notes);
    }
    (false, notes)
}

/// At most one profile, independent of JSON order and sysfs
/// enumeration order. One match wins. Several: the unique highest
/// `priority` wins; a tie at the top rejects them all with a
/// diagnostic. Profiles are never merged.
pub fn select_profile(
    profiles: &BTreeMap<String, HardwareProfile>,
    inventory: &HardwareInventory,
) -> Selection {
    let mut messages = Vec::new();
    let mut matched: Vec<&HardwareProfile> = Vec::new();
    for profile in profiles.values() {
        let (ok, notes) = match_profile(profile, inventory);
        messages.extend(notes.into_iter().map(|note| ("info".to_owned(), note)));
        if ok {
            matched.push(profile);
        }
    }
    let names: Vec<String> = matched.iter().map(|p| p.name.clone()).collect();
    if matched.is_empty() {
        return Selection {
            selected: None,
            matched: names,
            messages,
        };
    }
    let Some(top) = matched.iter().map(|p| p.priority).max() else {
        return Selection {
            selected: None,
            matched: names,
            messages,
        };
    };
    let leaders: Vec<&&HardwareProfile> = matched.iter().filter(|p| p.priority == top).collect();
    if matched.len() > 1 && leaders.len() > 1 {
        messages.push((
            "warning".to_owned(),
            format!(
                "hardware profiles {} all match with priority {top}; none applied (give them distinct \"priority\" values)",
                leaders.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
        ));
        return Selection {
            selected: None,
            matched: names,
            messages,
        };
    }
    Selection {
        selected: Some((*leaders[0]).clone()),
        matched: names,
        messages,
    }
}

// ------------------------------------------------------------ the whole stage

fn obtain_inventory(
    settings: &HardwareProfileSettings,
    app_config_path: &str,
    sysfs_root: Option<&Path>,
    messages: &mut Vec<(String, String)>,
) -> HardwareInventory {
    let root = PathBuf::from(sysfs_root.unwrap_or_else(|| Path::new(sysfs::SYSFS_ROOT)));
    if !settings.cache_enabled {
        return sysfs::get_inventory(&root, false);
    }
    let path = cache::resolve_cache_path(&settings.cache_path, app_config_path);
    let (found, report) = cache::cached_inventory(&path, &root);
    messages.extend(report.messages);
    found
}

/// The whole profile stage. Disabled: returns at once, touching
/// neither sysfs nor the filesystem. Enabled: a missing file is
/// initialized inert; an invalid file raises `ProfileError`; the
/// inventory is obtained only when at least one profile is defined:
/// from the validated inventory cache when `cache_enabled`, otherwise
/// by a (process-wide memoized) sysfs scan. `inventory` overrides
/// discovery for tests; `sysfs_root` selects another sysfs tree
/// (default: the live `/sys`).
pub fn resolve_hardware_profile(
    settings: &HardwareProfileSettings,
    app_config_path: &str,
    inventory: Option<HardwareInventory>,
    sysfs_root: Option<&Path>,
) -> Result<ProfileResolution, ProfileError> {
    let path = resolve_profile_path(&settings.config_path, app_config_path);
    if !settings.enabled {
        return Ok(ProfileResolution {
            settings: Map::new(),
            selected: None,
            path,
            messages: Vec::new(),
        });
    }
    let mut messages = Vec::new();
    let data = load_profile_file(&path)?;
    let Some(data) = data else {
        let warning = ensure_profile_file(&path);
        messages.push((
            if warning.is_some() {
                "warning".to_owned()
            } else {
                "info".to_owned()
            },
            warning.unwrap_or_else(|| {
                format!(
                    "hardware profiles: {} did not exist; created an empty one",
                    path.display()
                )
            }),
        ));
        return Ok(ProfileResolution {
            settings: Map::new(),
            selected: None,
            path,
            messages,
        });
    };
    let profiles = parse_profiles(&data)?;
    if profiles.is_empty() {
        messages.push((
            "info".to_owned(),
            format!("hardware profiles: {} defines no profiles", path.display()),
        ));
        return Ok(ProfileResolution {
            settings: Map::new(),
            selected: None,
            path,
            messages,
        });
    }
    let inventory = match inventory {
        Some(inventory) => inventory,
        None => obtain_inventory(settings, app_config_path, sysfs_root, &mut messages),
    };
    let selection = select_profile(&profiles, &inventory);
    messages.extend(selection.messages);
    let Some(selected) = selection.selected else {
        messages.push((
            "info".to_owned(),
            format!(
                "hardware profiles: none of {} defined profile(s) matched this machine",
                profiles.len()
            ),
        ));
        return Ok(ProfileResolution {
            settings: Map::new(),
            selected: None,
            path,
            messages,
        });
    };
    let others: Vec<&str> = selection
        .matched
        .iter()
        .filter(|n| n.as_str() != selected.name.as_str())
        .map(String::as_str)
        .collect();
    let suffix = if others.is_empty() {
        String::new()
    } else {
        format!(" (also matched: {}; priority decided)", others.join(", "))
    };
    messages.push((
        "info".to_owned(),
        format!(
            "hardware profile {:?} selected from {}{}",
            selected.name,
            path.display(),
            suffix
        ),
    ));
    Ok(ProfileResolution {
        settings: selected.settings.clone(),
        selected: Some(selected.name),
        path,
        messages,
    })
}
