// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The typed resolver over the loader: precedence-resolved raw values,
//! coercion, and the strict-int key list.
//!
//! Port of `loader.ConfigResolver`. Every returned value is an owned copy
//! (Python's `_independent` defensive copies are structurally impossible
//! to need here).

use serde_json::Value;

use crate::keymap::registered_id;
use crate::loader::ConfigLoader;
use crate::registry::{nested_get, Registry, TypeHint, REGISTRY};

use crate::value::ConfigValue;

/// Sentinel-free coercion: `None` is Python's `_COERCE_FAILED`.
///
/// Port of `ConfigResolver._coerce` including its historical quirks:
/// * `bool` -> `int` coercion FAILS (Python `type(True) is not int` and
///   `float("True")` raises);
/// * `float` strings round through f64 (`"2.9"` -> `2`);
/// * `list` coercion wraps any non-list, non-string scalar as `[val]`.
pub fn coerce(val: &Value, hint: TypeHint) -> Option<Value> {
    if val.is_null() {
        return None;
    }
    match hint {
        TypeHint::Bool => match val {
            Value::Bool(b) => Some(Value::Bool(*b)),
            Value::Number(n) => Some(Value::Bool(n.as_f64().unwrap_or(0.0) != 0.0)),
            Value::String(s) => match s.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Some(Value::Bool(true)),
                "false" | "0" | "no" | "off" => Some(Value::Bool(false)),
                _ => None,
            },
            _ => None,
        },
        TypeHint::Int => match val {
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Some(Value::from(i))
                } else if let Some(f) = n.as_f64() {
                    int_from_f64(f)
                } else {
                    None
                }
            }
            // str(val): "2.9" -> 2; "True"/"[1]" -> failure. A
            // `random:`/`static:` wrapper samples first (loader.py).
            Value::String(s) => {
                int_from_f64(number_or_sample(s).or_else(|| s.trim().parse::<f64>().ok())?)
            }
            _ => None,
        },
        TypeHint::Float => match val {
            Value::Number(n) => Some(Value::from(n.as_f64().unwrap_or(f64::NAN))),
            // A `random:`/`static:` wrapper samples first (loader.py:
            // `random:0.8,1.5` -> uniform(0.8, 1.5)); a plain numeric
            // string parses directly.
            Value::String(s) => Some(Value::from(
                number_or_sample(s).or_else(|| s.trim().parse::<f64>().ok())?,
            )),
            _ => None,
        },
        TypeHint::List => match val {
            Value::Array(a) => Some(Value::Array(a.clone())),
            Value::String(s) => {
                if s.trim_start().starts_with('[') {
                    let parsed: Value = serde_json::from_str(s).ok()?;
                    if parsed.is_array() {
                        Some(parsed)
                    } else {
                        None
                    }
                } else {
                    let items: Vec<Value> = s
                        .split(',')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(Value::from)
                        .collect();
                    Some(Value::Array(items))
                }
            }
            other => Some(Value::Array(vec![other.clone()])),
        },
        TypeHint::Dict => match val {
            Value::Object(m) => Some(Value::Object(m.clone())),
            Value::String(s) => {
                let parsed: Value = serde_json::from_str(s).ok()?;
                if parsed.is_object() {
                    Some(parsed)
                } else {
                    None
                }
            }
            _ => None,
        },
        TypeHint::Str => Some(val.clone()),
    }
}

/// Python `int(float(...))` with OverflowError/ValueError mapped to failure.
fn int_from_f64(f: f64) -> Option<Value> {
    if !f.is_finite() || f < i64::MIN as f64 || f >= i64::MAX as f64 {
        return None;
    }
    Some(Value::from(f.trunc() as i64))
}

/// One uniform [0,1) sample (xorshift64*, seeded from the clock + a
/// process-wide counter; statistical stand-in for Python's
/// `random.uniform`).
fn rand_f64() -> f64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut x = STATE.load(Ordering::Relaxed);
    if x == 0 {
        x = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
    }
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    STATE.store(x, Ordering::Relaxed);
    (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
}

/// The Python loader's `random:`/`static:` wrappers (loader.py:41-92)
/// for numeric hints: `random:a,b` (uniform in [a,b]; a plain number
/// otherwise), `random:[a,b,c]` (one choice) and `static:v`. Sampled
/// per get, exactly like `ConfigLoader.get`'s `_parse(...).get()`.
fn number_or_sample(s: &str) -> Option<f64> {
    let t = s.trim();
    if let Some(spec) = t.strip_prefix("static:") {
        return spec.trim().parse::<f64>().ok();
    }
    let spec = t.strip_prefix("random:")?.trim();
    if let Some(inner) = spec.strip_prefix('[').and_then(|i| i.strip_suffix(']')) {
        // random:[a,b,c]: one of the listed numbers.
        let choices: Vec<f64> = inner
            .split(',')
            .filter_map(|p| p.trim().parse::<f64>().ok())
            .collect();
        if choices.is_empty() {
            return None;
        }
        return Some(choices[(rand_f64() * choices.len() as f64) as usize % choices.len()]);
    }
    let (a, b) = spec.split_once(',')?;
    let lo = a.trim().parse::<f64>().ok()?;
    let hi = b.trim().parse::<f64>().ok()?;
    if lo > hi {
        return None;
    }
    Some(lo + (hi - lo) * rand_f64())
}

/// The typed resolver.
pub struct ConfigResolver {
    loader: ConfigLoader,
    defaults: Value,
}

impl ConfigResolver {
    pub fn new(loader: ConfigLoader) -> Self {
        Self {
            loader,
            defaults: REGISTRY.defaults.clone(),
        }
    }

    /// The loader's hardware-profile resolution recorded during bootstrap,
    /// if profiles were enabled.
    pub fn hardware_profile(&self) -> Option<&crate::loader::ProfileResolution> {
        self.loader.hardware_profile.as_ref()
    }

    pub fn loader(&self) -> &ConfigLoader {
        &self.loader
    }

    /// Resolve `key` (either spelling) with precedence, fall back to the
    /// registered default, coerce to `hint`; a coercion failure yields
    /// `default`.
    pub fn get(
        &self,
        key: &str,
        hint: TypeHint,
        default: Option<Value>,
        cli_key: Option<&str>,
        env_key: Option<&str>,
    ) -> Value {
        let key = registered_id(key).to_string();
        let raw = self.loader.get_raw(&key, cli_key, env_key);
        let raw = match raw {
            Some(v) => v,
            None => {
                // Default fallback: the defaults tree is keyed by the
                // REGISTERED id (Python resolves it through
                // configuration_source_keys, whose defaults-tree spelling
                // is the registered id).
                let source = key.clone();
                match nested_get(&self.defaults, &source) {
                    Some(v) if !v.is_null() => v.clone(),
                    _ => default.clone().unwrap_or(Value::Null),
                }
            }
        };
        match coerce_key(&key, &raw, hint) {
            Some(v) => v,
            None => default.unwrap_or(Value::Null),
        }
    }

    /// Resolved raw value before coercion (public contract of the same
    /// name in Python).
    pub fn get_raw(
        &self,
        key: &str,
        cli_key: Option<&str>,
        env_key: Option<&str>,
    ) -> Option<Value> {
        self.loader.get_raw(key, cli_key, env_key)
    }

    /// Resolve and wrap in a [`ConfigValue`] (the numeric-wrapper accessor).
    pub fn get_cv(&self, key: &str, hint: TypeHint, default: Option<Value>) -> ConfigValue {
        let v = self.get(key, hint, default, None, None);
        ConfigValue::new(&v)
            .unwrap_or_else(|_| ConfigValue::new(&Value::Null).expect("null parses"))
    }

    /// The schema's type hint for `key` (validators drive off this).
    pub fn hint_of(key: &str) -> TypeHint {
        REGISTRY
            .schema
            .get(registered_id(key))
            .and_then(|rule| TypeHint::from_name(&rule.ty))
            .unwrap_or(TypeHint::Str)
    }

    /// Nested lookup in the defaults tree (`_nested_get`).
    pub fn nested_default(&self, dotted: &str) -> Option<&Value> {
        nested_get(&self.defaults, dotted)
    }

    pub fn registry(&self) -> &'static Registry {
        &REGISTRY
    }
}

/// `ConfigResolver._coerce_key`: int-strict keys must not silently
/// truncate fractional input (`int(str(raw))`).
pub fn coerce_key(key: &str, raw: &Value, hint: TypeHint) -> Option<Value> {
    let key = registered_id(key);
    if hint == TypeHint::Int && REGISTRY.int_strict_keys.contains(key) {
        let text = match raw {
            Value::String(s) => s.clone(),
            other => python_str(other),
        };
        return text.trim().parse::<i64>().ok().map(Value::from);
    }
    if hint == TypeHint::Int && key == "ASHA.READ_BUF_SIZE" {
        let text = match raw {
            Value::String(s) => s.clone(),
            other => python_str(other),
        };
        if let Ok(i) = text.trim().parse::<i64>() {
            return Some(Value::from(i));
        }
        // Fall through to the historical coercion below.
    }
    coerce(raw, hint)
}

/// Python `str(val)` for the values that can reach `int(str(...))`.
fn python_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                if f == f.trunc() && f.abs() < 1e16 {
                    format!("{f:.1}")
                } else {
                    f.to_string()
                }
            }
        }
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(unused)]
    use super::*;
    use crate::loader::ConfigLoader;

    fn resolver() -> ConfigResolver {
        ConfigResolver::new(ConfigLoader::new(None, None, None, None).unwrap())
    }

    #[test]
    fn random_wrappers_sample_within_their_ranges() {
        // the Python loader samples `random:a,b`
        // (loader.py:41-92); the registry default for
        // AUDIO.MONITOR_INTERVAL is "random:0.8,1.5" — every get must
        // land inside the range (a plain coercion previously failed
        // and silently fell back to the caller's default).
        let r = resolver();
        for _ in 0..64 {
            let v = r
                .get("AUDIO.MONITOR_INTERVAL", TypeHint::Float, None, None, None)
                .as_f64()
                .unwrap();
            assert!(
                (0.8..=1.5).contains(&v),
                "MONITOR_INTERVAL sample {v} outside [0.8, 1.5]"
            );
        }
        // The other registered random timings sample in range too.
        for _ in 0..16 {
            let v = r
                .get("AUDIO.SINK_WAIT_TIMEOUT", TypeHint::Float, None, None, None)
                .as_f64()
                .unwrap();
            assert!((15.0..=25.0).contains(&v));
        }
    }

    #[test]
    fn random_wrapper_forms_match_the_python_loader() {
        // The sampler lives in `coerce` (loader.py's `_parse().get()`
        // equivalents): uniform ranges, choice lists, static wrappers
        // and failure on invalid ranges.
        let probe = |s: &str| coerce(&Value::from(s), TypeHint::Float).and_then(|v| v.as_f64());
        assert!((2.0..=4.0).contains(&probe("random:2.0,4.0").unwrap()));
        let c = probe("random:[1.5, 7.5, 9.25]").unwrap();
        assert!([1.5, 7.5, 9.25].contains(&c));
        assert_eq!(probe("static:3.5"), Some(3.5));
        // An invalid (inverted) range fails the coercion.
        assert!(probe("random:9,2").is_none());
        assert_eq!(probe("6.5"), Some(6.5));
        // Int hints sample through the same wrapper.
        let i = coerce(&Value::from("random:3,7"), TypeHint::Int)
            .and_then(|v| v.as_i64())
            .unwrap();
        assert!((3..=7).contains(&i));
    }

    #[test]
    fn bool_coercion_forms() {
        for text in ["true", "1", "yes", "on", "TRUE", "Yes"] {
            assert_eq!(
                coerce(&Value::from(text), TypeHint::Bool),
                Some(Value::Bool(true)),
                "{text}"
            );
        }
        for text in ["false", "0", "no", "off"] {
            assert_eq!(
                coerce(&Value::from(text), TypeHint::Bool),
                Some(Value::Bool(false)),
                "{text}"
            );
        }
        assert_eq!(coerce(&Value::from("maybe"), TypeHint::Bool), None);
        assert_eq!(
            coerce(&Value::from(0.0), TypeHint::Bool),
            Some(Value::Bool(false))
        );
        assert_eq!(
            coerce(&Value::from(2.5), TypeHint::Bool),
            Some(Value::Bool(true))
        );
    }

    #[test]
    fn int_coercion_quirks() {
        // Float strings round; booleans fail; lists fail.
        assert_eq!(
            coerce(&Value::from("2.9"), TypeHint::Int),
            Some(Value::from(2))
        );
        assert_eq!(coerce(&Value::from(true), TypeHint::Int), None);
        assert_eq!(
            coerce(&Value::from(2.9), TypeHint::Int),
            Some(Value::from(2))
        );
        assert_eq!(coerce(&Value::from("[1]"), TypeHint::Int), None);
        assert_eq!(coerce(&Value::from("nan"), TypeHint::Int), None);
        assert_eq!(coerce(&Value::from("1e400"), TypeHint::Int), None);
    }

    #[test]
    fn list_coercion_forms() {
        assert_eq!(
            coerce(&Value::from("a, b ,c"), TypeHint::List).unwrap(),
            Value::Array(vec![Value::from("a"), Value::from("b"), Value::from("c")])
        );
        assert_eq!(
            coerce(&Value::from("[1, 2]"), TypeHint::List).unwrap(),
            Value::Array(vec![Value::from(1), Value::from(2)])
        );
        assert_eq!(
            coerce(&Value::from("[1, 2]"), TypeHint::List).unwrap(),
            Value::Array(vec![Value::from(1), Value::from(2)])
        );
        // Non-JSON-array strings with '[' prefix fail.
        assert_eq!(coerce(&Value::from("[1, 2"), TypeHint::List), None);
        // A bare scalar wraps.
        assert_eq!(
            coerce(&Value::from(5), TypeHint::List).unwrap(),
            Value::Array(vec![Value::from(5)])
        );
        // Empty pieces are dropped.
        assert_eq!(
            coerce(&Value::from("a,,b,"), TypeHint::List).unwrap(),
            Value::Array(vec![Value::from("a"), Value::from("b")])
        );
    }

    #[test]
    fn int_strict_keys_reject_fractions() {
        // PL.THRESHOLD is on the strict list: "2.9" must fail, not floor.
        assert!(REGISTRY.int_strict_keys.contains("PL.THRESHOLD"));
        assert_eq!(
            coerce_key("PL.THRESHOLD", &Value::from("2.9"), TypeHint::Int),
            None
        );
        assert_eq!(
            coerce_key("PL.THRESHOLD", &Value::from("2"), TypeHint::Int),
            Some(Value::from(2))
        );
        // Non-strict keys floor ("2.9" -> 2).
        assert!(!REGISTRY.int_strict_keys.contains("AUDIO.LAT1"));
        assert_eq!(
            coerce_key("AUDIO.LAT1", &Value::from("2.9"), TypeHint::Int),
            Some(Value::from(2))
        );
        // ASHA.READ_BUF_SIZE falls back to the historical coercion.
        assert_eq!(
            coerce_key("ASHA.READ_BUF_SIZE", &Value::from("2.9"), TypeHint::Int),
            Some(Value::from(2))
        );
    }
}
