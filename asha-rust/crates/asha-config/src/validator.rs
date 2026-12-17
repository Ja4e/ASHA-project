// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Schema validation: structural file diagnostics and the per-key rule
//! Engine.
//!
//! Port of `ConfigValidator.file_diagnostics` and the `_validate_key`
//! Pipeline (`_wrapper_values` / `_plain_values` / `_coerced_value` /
//! `_check_list_items` / `_check_value_rules` / `_check_domain`), with
//! Canonical-name annotation applied to every message
//! (`keymap::rewrite_message`).
//!
//! **Not yet migrated:** the ~15 cross-setting "profile" validators that
//! Instantiate the frozen settings dataclasses (`settings/*.py`); see the
//! Migration report. The per-key schema engine and file diagnostics here
//! Cover every registered setting's own constraints.

use serde_json::{Map, Value};

use crate::keymap::{registered_id, rewrite_message};
use crate::loader::value_repr;
use crate::registry::{TypeHint, REGISTRY};
use crate::resolver::ConfigResolver;
use crate::value::ConfigValue;

/// Structural errors and non-fatal unknown/conflicting-key warnings of a
/// Configuration document.
pub fn file_diagnostics(data: &Map<String, Value>) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut known: std::collections::HashSet<String> =
        REGISTRY.options.iter().map(|o| o.key.clone()).collect();
    for alias in REGISTRY.file_aliases.values() {
        known.insert(alias.clone());
    }
    for canon in REGISTRY.canonical.values() {
        known.insert(canon.clone());
    }
    let prefixes: std::collections::HashSet<String> = known
        .iter()
        .flat_map(|k| {
            let parts: Vec<&str> = k.split('.').collect();
            (1..parts.len()).map(move |i| parts[..i].join("."))
        })
        .collect();

    fn walk(
        obj: &Map<String, Value>,
        prefix: &str,
        known: &std::collections::HashSet<String>,
        prefixes: &std::collections::HashSet<String>,
        errors: &mut Vec<String>,
        warnings: &mut Vec<String>,
    ) {
        for (name, value) in obj {
            let key = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            if known.contains(&key) {
                continue;
            }
            if prefixes.contains(&key) {
                if let Some(section) = value.as_object() {
                    walk(section, &key, known, prefixes, errors, warnings);
                } else {
                    errors.push(format!(
                        "{key}: {} ({}); expected section object",
                        value_repr(value),
                        py_type_name(value)
                    ));
                }
            } else {
                warnings.push(format!(
                    "{key}: {} ({}); unknown setting (ignored)",
                    value_repr(value),
                    py_type_name(value)
                ));
            }
        }
    }
    walk(data, "", &known, &prefixes, &mut errors, &mut warnings);

    // `lookup(key)`: nested dotted path into the document, MISSING -> None.
    let lookup = |key: &str| -> Option<&Value> {
        let mut node: Option<&Value> = None;
        for (i, part) in key.split('.').enumerate() {
            node = match (i, node) {
                (0, _) => data.get(part),
                (_, Some(current)) => current.get(part),
                (_, None) => None,
            };
        }
        node
    };
    for (canonical, alias) in &REGISTRY.file_aliases {
        if let (Some(x), Some(y)) = (lookup(canonical), lookup(alias)) {
            if x != y {
                warnings.push(format!(
                    "{canonical}={} conflicts with {alias}={}; compatibility alias {alias} wins within JSON",
                    value_repr(x),
                    value_repr(y)
                ));
            }
        }
    }
    for (alias, canonical) in &REGISTRY.compatibility_keys {
        if let (Some(x), Some(y)) = (lookup(canonical), lookup(alias)) {
            if !x.is_null() && !y.is_null() && x != y {
                warnings.push(format!(
                    "{canonical}={} conflicts with {alias}={}; canonical {canonical} wins within JSON",
                    value_repr(x),
                    value_repr(y)
                ));
            }
        }
    }
    // Canonical hierarchical names win over every older spelling.
    // A registered key that is ALSO a canonical section prefix (for
    // example AUDIO.BACKEND is both a legacy flat key and the parent
    // object of AUDIO.BACKEND.MODE / FALLBACK_POLICY) is a section
    // when the document holds the canonical nested object there — not
    // a legacy value. Treating that object as a legacy value produced
    // false conflict warnings on every generated canonical config.
    let canonical_sections: std::collections::HashSet<String> = REGISTRY
        .canonical
        .values()
        .flat_map(|canon| {
            let parts: Vec<&str> = canon.split('.').collect();
            (1..parts.len()).map(move |i| parts[..i].join("."))
        })
        .collect();
    let mut legacy_in_use: Vec<(String, String)> = Vec::new();
    for (rid, canon) in &REGISTRY.canonical {
        if rid == canon {
            continue;
        }
        let new_value = lookup(canon);
        let mut older = vec![rid.clone()];
        if let Some(alias) = REGISTRY.file_aliases.get(rid) {
            older.push(alias.clone());
        }
        for spelling in older {
            let Some(old_value) = lookup(&spelling) else {
                continue;
            };
            if canonical_sections.contains(&spelling) && old_value.is_object() {
                continue;
            }
            legacy_in_use.push((spelling.clone(), canon.clone()));
            if let Some(new_value) = new_value {
                if new_value != old_value {
                    warnings.push(format!(
                        "{canon}={} conflicts with legacy {spelling}={}; canonical {canon} wins within JSON",
                        value_repr(new_value),
                        value_repr(old_value)
                    ));
                }
            }
        }
    }
    if !legacy_in_use.is_empty() {
        let shown: Vec<String> = legacy_in_use
            .iter()
            .take(8)
            .map(|(old, new)| format!("{old} -> {new}"))
            .collect();
        let more = if legacy_in_use.len() > 8 {
            format!(" (+{} more)", legacy_in_use.len() - 8)
        } else {
            String::new()
        };
        warnings.push(format!(
            "{} setting(s) use legacy names that are still accepted; canonical names: {}{}",
            legacy_in_use.len(),
            shown.join(", "),
            more
        ));
    }
    (errors, warnings)
}

fn py_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Schema errors of every registered setting (the per-key engine).
pub fn validate(resolver: &ConfigResolver) -> Vec<String> {
    let (mut errors, _) = file_diagnostics(resolver.loader().file_data());
    let keys: Vec<String> = REGISTRY.schema.keys().cloned().collect();
    for key in &keys {
        let rule = &REGISTRY.schema[key];
        validate_key(resolver, key, rule, &mut errors);
    }
    errors
        .into_iter()
        .map(|message| rewrite_message(&message))
        .collect()
}

/// Schema errors for just `keys` (registered ids), without file
/// Diagnostics.
pub fn validate_keys(resolver: &ConfigResolver, keys: &[&str]) -> Vec<String> {
    let mut errors = Vec::new();
    for key in keys {
        if let Some(rule) = REGISTRY.schema.get(*key) {
            validate_key(resolver, key, rule, &mut errors);
        }
    }
    errors
        .into_iter()
        .map(|message| rewrite_message(&message))
        .collect()
}

/// Apply one schema rule to the effective (source-resolved or default)
/// Value of `key`.
pub fn validate_key(
    resolver: &ConfigResolver,
    key: &str,
    rule: &crate::registry::SchemaRule,
    errors: &mut Vec<String>,
) {
    let hint = TypeHint::from_name(&rule.ty).unwrap_or(TypeHint::Str);
    let mut env_key: Option<String> = None;
    if let Some(setting) = &rule.env_key_setting {
        let selected = resolver.get(setting, TypeHint::Str, None, None, None);
        if let Some(s) = selected.as_str() {
            if !s.is_empty() {
                env_key = Some(s.to_string());
            }
        }
    }
    let raw = resolver.get_raw(key, rule.cli_key.as_deref(), env_key.as_deref());
    let effective = raw.or_else(|| {
        // Base._nested_get(defaults, key): registered-id spelling.
        let rid = registered_id(key);
        resolver.nested_default(rid).cloned()
    });
    let Some(effective) = effective else {
        return;
    };

    let mut fail = |reason: &str| {
        errors.push(format!(
            "{key}: {} ({}); {reason}",
            value_repr(&effective),
            py_type_name(&effective)
        ));
    };

    let wrapped = effective
        .as_str()
        .is_some_and(|s| s.starts_with("random:") || s.starts_with("static:"));
    let values = if wrapped {
        wrapper_values(&effective, rule, &mut fail)
    } else {
        plain_values(
            resolver,
            key,
            rule,
            hint,
            &effective,
            env_key.as_deref(),
            &mut fail,
        )
    };
    if let Some(values) = values {
        check_domain(&values, rule, hint, wrapped, &mut fail);
    }
}

/// Endpoints/choices of a `random:`/`static:` wrapper; `None` after a
/// Failure (key done).
fn wrapper_values(
    effective: &Value,
    rule: &crate::registry::SchemaRule,
    fail: &mut dyn FnMut(&str),
) -> Option<Vec<Value>> {
    if !rule.allow_random {
        fail("random:/static: syntax is not supported by this consumer");
        return None;
    }
    let text = effective.as_str().unwrap_or_default();
    match ConfigValue::new(&Value::from(text)) {
        Ok(cv) => {
            let values = cv.wrapper_values();
            if let Some(choices) = cv.wrapper_choices_empty() {
                let _ = choices;
                fail("invalid wrapper: empty random choice list");
                return None;
            }
            if cv.range_reversed() {
                fail("invalid wrapper: range minimum exceeds maximum");
                return None;
            }
            Some(values)
        }
        Err(e) => {
            fail(&format!("invalid wrapper: {e}"));
            None
        }
    }
}

/// The coerced value of an unwrapped setting for the domain check; `None`
/// Ends the key.
fn plain_values(
    resolver: &ConfigResolver,
    key: &str,
    rule: &crate::registry::SchemaRule,
    hint: TypeHint,
    effective: &Value,
    env_key: Option<&str>,
    fail: &mut dyn FnMut(&str),
) -> Option<Vec<Value>> {
    if effective.is_null() && !rule.required {
        return None;
    }
    // Shape check and typed resolution.
    if hint == TypeHint::Str
        && !effective.is_string()
        && !(rule.numeric_value && !rule.requires_string && effective.is_number())
    {
        fail("expected string");
        return None;
    }
    if hint == TypeHint::List && !(effective.is_string() || effective.is_array()) {
        fail("expected list or comma-separated/JSON list string");
        return None;
    }
    let resolved = resolver.get(key, hint, None, rule.cli_key.as_deref(), env_key);
    if resolved.is_null() {
        // Python uses a distinct _MISSING sentinel; a Null resolution is
        // The failure shape here (Null is never a valid coerced value for
        // Schema-validated keys).
        fail(&format!("expected {}; coercion failed", hint.py_name()));
        return None;
    }
    let val = resolved;
    if (hint == TypeHint::List || hint == TypeHint::Dict)
        && !matches!(
            (&val, hint),
            (Value::Array(_), TypeHint::List) | (Value::Object(_), TypeHint::Dict)
        )
    {
        fail(&format!("expected {}", hint.py_name()));
        return None;
    }
    let mut val = val;
    if hint == TypeHint::List && !check_list_items(rule, &val, fail) {
        return None;
    }
    if !check_value_rules(key, rule, &val, fail) {
        return None;
    }
    if rule.numeric_value {
        if val == "" && rule.allow_empty {
            return None;
        }
        // Python: `float(val)` — a plain JSON number (15.0) resolves to
        // A number and is accepted directly; a numeric STRING ("15.0")
        // Parses; anything else fails. (: the previous
        // `val.as_str` form rejected every plain-number spelling the
        // Oracle and docs/config/README.md#numeric-wrappers accept,
        // Leaving only `random:`/`static:` wrappers usable.)
        let parsed = match &val {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        match parsed {
            Some(f) => val = Value::from(f),
            None => {
                fail("expected numeric timing value");
                return None;
            }
        }
    }
    Some(vec![val])
}

/// List item rules; `false` ends the key (a command-matrix, trace-token or
/// Integer rule is final).
fn check_list_items(
    rule: &crate::registry::SchemaRule,
    val: &Value,
    fail: &mut dyn FnMut(&str),
) -> bool {
    let Some(items) = val.as_array() else {
        return true;
    };
    if rule.command_matrix {
        if items.iter().any(|cmd| {
            let Some(commands) = cmd.as_array() else {
                return true;
            };
            commands.is_empty() || commands.iter().any(|a| !a.is_string())
        }) {
            fail("expected list of nonempty command lists containing strings");
        }
        return false;
    }
    if rule.trace_tokens {
        if items.iter().any(|item| {
            !matches!(
                item,
                Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
            )
        }) {
            fail("expected scalar trace tokens, not nested lists or objects");
        }
        return false;
    }
    if let Some((low, high)) = rule.int_items {
        if items.iter().any(|item| {
            !matches!(item, Value::Number(n) if n.is_i64() || n.is_u64())
                || !(low as f64 <= item.as_f64().unwrap_or(f64::NAN)
                    && item.as_f64().unwrap_or(f64::NAN) <= high as f64)
        }) {
            fail(&format!("expected list of integers {low}..{high}"));
        }
        return false;
    }
    if items.iter().any(|item| !item.is_string()) {
        fail("expected list of strings; command arguments/names cannot be objects or numbers");
        return false;
    }
    true
}

/// Environment-prefix, executable/argv/command, regex and UUID-format
/// Rules. `false` ends the key; a failed regex is recorded and checking
/// Continues.
fn check_value_rules(
    key: &str,
    rule: &crate::registry::SchemaRule,
    val: &Value,
    fail: &mut dyn FnMut(&str),
) -> bool {
    if rule.environment_prefix {
        if let Some(s) = val.as_str() {
            if s.contains('\0')
                || s.contains('=')
                || s.starts_with("random:")
                || s.starts_with("static:")
            {
                fail(
                    "ENV.PREFIX must be a literal string without NUL or =; empty string is allowed",
                );
                return false;
            }
        }
    }
    if rule.nonempty_executable {
        match val.as_str() {
            Some(s) if !s.is_empty() && !s.contains('\0') => {}
            _ => {
                fail("expected nonempty executable without NUL");
                return false;
            }
        }
    }
    if rule.argv {
        if let Some(items) = val.as_array() {
            if items
                .iter()
                .any(|arg| arg.as_str().map(|s| s.contains('\0')).unwrap_or(true))
            {
                fail("expected argv without NUL");
                return false;
            }
        }
    }
    if rule.nonempty_command {
        let ok = val.as_array().is_some_and(|items| {
            !items.is_empty()
                && items[0].as_str().is_some_and(|s| !s.is_empty())
                && items
                    .iter()
                    .all(|arg| arg.as_str().is_some_and(|s| !s.contains('\0')))
        });
        if !ok {
            fail("expected nonempty command argv without NUL");
            return false;
        }
    }
    if rule.regex {
        if let Some(pattern) = val.as_str() {
            match regex::Regex::new(pattern) {
                Ok(compiled) => {
                    let min_groups = rule.min_groups.unwrap_or(0);
                    if (!pattern.is_empty() || !rule.empty_uses_default)
                        && compiled.captures_len() < min_groups + 1
                    {
                        fail(&format!(
                            "expected at least {min_groups} capture groups; scanner reads groups 1 and 3"
                        ));
                    }
                }
                Err(e) => {
                    fail(&format!("expected valid regular expression: {e}"));
                }
            }
        }
    }
    if key == "DBUS.UUID_BASE_FMT" {
        if let Some(fmt) = val.as_str() {
            if let Err(e) = check_percent_format(fmt) {
                fail(&format!(
                    "expected UUID expansion format accepting one string: {e}"
                ));
            }
        }
    }
    true
}

/// Python `val % 'abcd'`: exactly one string conversion, no stray specs.
fn check_percent_format(fmt: &str) -> Result<(), String> {
    let mut count = 0;
    let mut chars = fmt.char_indices();
    while let Some((i, c)) = chars.next() {
        if c != '%' {
            continue;
        }
        let rest = &fmt[i + 1..];
        if let Some(next) = rest.chars().next() {
            if next == '%' {
                chars.next();
                continue;
            }
        }
        // Skip optional flags/width/precision then the conversion char.
        let conv = rest
            .chars()
            .find(|c| c.is_ascii_alphabetic())
            .ok_or_else(|| "incomplete format".to_string())?;
        if conv != 's' && conv != 'r' && conv != 'a' {
            return Err(format!("unsupported conversion character {conv:?}"));
        }
        count += 1;
    }
    if count != 1 {
        return Err(format!("expected exactly one conversion, found {count}"));
    }
    Ok(())
}

/// Finite numeric domain (min/exclusive min/max) and choices; stops at the
/// First domain failure.
fn check_domain(
    values: &[Value],
    rule: &crate::registry::SchemaRule,
    hint: TypeHint,
    wrapped: bool,
    fail: &mut dyn FnMut(&str),
) {
    for val in values {
        if wrapped || hint == TypeHint::Int || hint == TypeHint::Float || rule.numeric_value {
            let Some(f) = val.as_f64() else {
                fail("expected finite numeric value/domain");
                return;
            };
            if !f.is_finite() {
                fail("expected finite numeric value/domain");
                return;
            }
            if let Some(min) = rule.min {
                if f < min || (rule.exclusive_min && f == min) {
                    let comparison = if rule.exclusive_min { ">" } else { ">=" };
                    fail(&format!(
                        "expected {comparison} {min} (all wrapper endpoints/choices must satisfy the domain)"
                    ));
                    return;
                }
            }
            if let Some(max) = rule.max {
                if f > max {
                    fail(&format!(
                        "expected <= {max} (all wrapper endpoints/choices must satisfy the domain)"
                    ));
                    return;
                }
            }
        }
        if let Some(choices) = &rule.choices {
            let in_choices = choices.iter().any(|c| match (val, c) {
                (Value::String(s), Value::String(cs)) => s == cs,
                (a, b) => a == b,
            });
            if !in_choices {
                let shown: Vec<String> = choices.iter().map(|c| format!("'{c}'")).collect();
                fail(&format!("expected one of [{}]", shown.join(", ")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::ConfigLoader;
    use std::collections::HashMap;

    fn resolver_with(
        file: Option<Map<String, Value>>,
        env: Option<HashMap<String, String>>,
    ) -> ConfigResolver {
        let env: Box<dyn crate::loader::EnvLookup> = match env {
            Some(map) => Box::new(map),
            None => Box::new(HashMap::<String, String>::new()),
        };
        ConfigResolver::new(ConfigLoader::with_env(env, None, None, file, None).unwrap())
    }

    #[test]
    fn defaults_validate_cleanly() {
        let resolver = resolver_with(None, None);
        let errors = validate(&resolver);
        assert!(errors.is_empty(), "errors: {errors:#?}");
    }

    #[test]
    fn range_violations() {
        let mut file = Map::new();
        file.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            audio.insert("LAT1".to_string(), Value::from(9999));
            Value::Object(audio)
        });
        let resolver = resolver_with(Some(file), None);
        let errors = validate(&resolver);
        assert!(
            errors.iter().any(|e| e.contains("AUDIO.LAT1")),
            "{errors:#?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("canonical")),
            "{errors:#?}"
        );
    }

    #[test]
    fn bool_violations() {
        let mut file = Map::new();
        file.insert("CONTROLLER".to_string(), {
            let mut section = Map::new();
            section.insert("OFF_ON_EXIT".to_string(), Value::from("maybe"));
            Value::Object(section)
        });
        let resolver = resolver_with(Some(file), None);
        let errors = validate(&resolver);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("CONTROLLER.OFF_ON_EXIT") && e.contains("coercion failed")),
            "{errors:#?}"
        );
    }

    #[test]
    fn unknown_settings_are_warned_not_erred() {
        let mut file = Map::new();
        file.insert("NOT_A_SECTION".to_string(), Value::from(1));
        file.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            audio.insert("TOTALLY_UNKNOWN".to_string(), Value::from(true));
            Value::Object(audio)
        });
        let (errors, warnings) = file_diagnostics(&file);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            warnings.iter().any(|w| w.contains("TOTALLY_UNKNOWN")),
            "{warnings:?}"
        );
    }

    #[test]
    fn section_must_be_object() {
        let mut file = Map::new();
        file.insert("AUDIO".to_string(), Value::from(5));
        let (errors, _) = file_diagnostics(&file);
        assert!(
            errors.iter().any(|e| e.contains("expected section object")),
            "{errors:?}"
        );
    }

    #[test]
    fn file_alias_conflicts_warn() {
        // FILE_ALIASES maps the registered-id file location to its
        // Historical (mixed-case) legacy location; when BOTH carry a value
        // And they differ, a warning is emitted and the legacy location
        // Wins within the JSON tier. Use a fixed, deterministic pair with
        // Paths of different depths (2 and 3 levels).
        let mut file = Map::new();
        crate::keymap::set_path(&mut file, "GATT.VOLUME_VALUE", Value::from(2));
        crate::keymap::set_path(&mut file, "GATT.Volume.Value", Value::from(1));
        let (errors, warnings) = file_diagnostics(&file);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            warnings.iter().any(|w| w.contains(
                "GATT.VOLUME_VALUE=2 conflicts with GATT.Volume.Value=1; \
                 compatibility alias GATT.Volume.Value wins within JSON"
            )),
            "warnings={warnings:?}"
        );
        // Identical values in both locations produce no conflict warning.
        let mut file = Map::new();
        crate::keymap::set_path(&mut file, "GATT.VOLUME_VALUE", Value::from(1));
        crate::keymap::set_path(&mut file, "GATT.Volume.Value", Value::from(1));
        let (_, warnings) = file_diagnostics(&file);
        assert!(
            !warnings.iter().any(|w| w.contains("conflicts with")),
            "warnings={warnings:?}"
        );
    }

    #[test]
    fn random_wrappers_validate_endpoints() {
        let mut env = HashMap::new();
        env.insert(
            "ASHA_AUDIO_SINK_WAIT_TIMEOUT".to_string(),
            "random:15,25".to_string(),
        );
        let resolver = resolver_with(None, Some(env));
        // The default itself is a random range; validating the full schema
        // Exercises the wrapper path.
        let errors = validate(&resolver);
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn choices_domain() {
        let errors = validate_keys(
            &resolver_with(None, None),
            &["GTK.GATT.RESOLUTION_STRATEGY"],
        );
        assert!(errors.is_empty());
        // An invalid choice via env.
        let mut env = HashMap::new();
        env.insert(
            "ASHA_GTK_GATT_RESOLUTION_STRATEGY".to_string(),
            "bogus".to_string(),
        );
        let errors = validate_keys(
            &resolver_with(None, Some(env)),
            &["GTK.GATT.RESOLUTION_STRATEGY"],
        );
        assert!(!errors.is_empty(), "invalid choice must fail: {errors:?}");
    }

    #[test]
    fn regex_rules() {
        // REGEX.DEVICE_PATTERN carries a `regex: true` schema rule; its
        // Canonical spelling is BLUETOOTH.DISCOVERY.ENUMERATION.DEVICE_PATTERN,
        // So the derived canonical ENV name is
        // ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_DEVICE_PATTERN.
        let mut env = HashMap::new();
        env.insert(
            "ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_DEVICE_PATTERN".to_string(),
            "(unclosed".to_string(),
        );
        let errors = validate_keys(&resolver_with(None, Some(env)), &["REGEX.DEVICE_PATTERN"]);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("valid regular expression")),
            "{errors:?}"
        );
        // A valid pattern with enough capture groups passes.
        let mut env = HashMap::new();
        env.insert(
            "ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_DEVICE_PATTERN".to_string(),
            r"(\w+)\s+(\w+)\s+(\w+)".to_string(),
        );
        let errors = validate_keys(&resolver_with(None, Some(env)), &["REGEX.DEVICE_PATTERN"]);
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn percent_format_check() {
        assert!(check_percent_format("base-%s").is_ok());
        assert!(check_percent_format("base-%%").is_err()); // zero conversions
        assert!(check_percent_format("%s-%s").is_err()); // two
        assert!(check_percent_format("%d").is_err()); // not a string conversion
    }

    #[test]
    fn canonical_nested_audio_backend_section_is_not_a_legacy_conflict() {
        let mut file = Map::new();
        file.insert("AUDIO".to_owned(), {
            let mut audio = Map::new();
            audio.insert("BACKEND".to_owned(), {
                let mut backend = Map::new();
                backend.insert("MODE".to_owned(), Value::from("legacy"));
                backend.insert("FALLBACK_POLICY".to_owned(), Value::from("once"));
                Value::Object(backend)
            });
            Value::Object(audio)
        });
        let (errors, warnings) = file_diagnostics(&file);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            !warnings.iter().any(|w| w.contains("AUDIO.BACKEND")),
            "canonical nested section must not warn: {warnings:?}"
        );
    }

    #[test]
    fn flat_legacy_audio_backend_value_still_warns() {
        let mut file = Map::new();
        file.insert("AUDIO".to_owned(), {
            let mut audio = Map::new();
            audio.insert("BACKEND".to_owned(), Value::from("native-only"));
            Value::Object(audio)
        });
        let (_, warnings) = file_diagnostics(&file);
        assert!(
            warnings.iter().any(|w| w.contains("AUDIO.BACKEND")),
            "a real legacy flat value must still warn: {warnings:?}"
        );
    }
}
