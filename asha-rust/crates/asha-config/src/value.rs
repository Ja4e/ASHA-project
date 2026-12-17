// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `ConfigValue`: the numeric-wrapper syntax accepted by timing settings.
//!
//! Port of `loader.ConfigValue`: `2.0` / `"2.0"` / `"static:2.0"` is a
//! fixed value; `"random:1.0,3.0"` / `"random:1.0-3.0"` samples a range;
//! `"random:[1,2,3]"` samples a choice. Integer endpoints select integer
//! samples. Sampling happens at every [`ConfigValue::get`] call (in
//! Python, at the consumer's `.get()` — often construction time), which
//! this port preserves by sampling per call with a thread-local RNG.

use std::cell::Cell;

use serde_json::Value;

use crate::registry::TypeHint;

thread_local! {
    static RNG: Cell<(u64, u64)> = const { Cell::new((0x9E3779B97F4A7C15, 0xBF58476D1CE4E5B9)) };
}

fn next_u64() -> u64 {
    RNG.with(|state| {
        // splitmix64: a fixed-seed PRNG is deliberate. Python's `random`
        // module seeds from OS entropy; the *distribution* is the contract
        // (validation ranges), not the sequence.
        let (mut z, counter) = {
            let (s, c) = state.get();
            state.set((s.wrapping_add(0x9E3779B97F4A7C15), c.wrapping_add(1)));
            (s, c)
        };
        z = z.wrapping_add(counter);
        let mut x = z;
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
        x ^ (x >> 31)
    })
}

fn next_f64() -> f64 {
    (next_u64() >> 11) as f64 / (1u64 << 53) as f64
}

/// A parsed wrapper value.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigValue {
    mode: Mode,
    rand_min: Option<f64>,
    rand_max: Option<f64>,
    rand_choices: Option<Vec<Value>>,
    int_mode: bool,
    static_val: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Static,
    Random,
}

/// Python `_number_or_text`: int if it parses as one, else float, else the
/// original string. Exponent notation is floating point.
fn number_or_text(value: &str) -> Value {
    if let Ok(i) = value.trim().parse::<i64>() {
        Value::from(i)
    } else if let Ok(f) = value.trim().parse::<f64>() {
        Value::from(f)
    } else {
        Value::from(value.to_string())
    }
}

fn looks_int(s: &str) -> bool {
    let t = s.trim();
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    !body.is_empty() && body.chars().all(|c| c.is_ascii_digit())
}

impl ConfigValue {
    pub fn new(raw: &Value) -> Result<Self, String> {
        let mut value = ConfigValue {
            mode: Mode::Static,
            rand_min: None,
            rand_max: None,
            rand_choices: None,
            int_mode: false,
            static_val: None,
        };
        value.parse(raw)?;
        Ok(value)
    }

    /// A static `Null` value: the coercion-failure fallback of
    /// `ConfigResolver::get_cv` (never fails, unlike parsing raw text).
    pub(crate) fn null() -> Self {
        Self {
            mode: Mode::Static,
            rand_min: None,
            rand_max: None,
            rand_choices: None,
            int_mode: false,
            static_val: Some(Value::Null),
        }
    }

    fn parse(&mut self, raw: &Value) -> Result<(), String> {
        let Some(text) = raw.as_str() else {
            self.mode = Mode::Static;
            self.static_val = Some(raw.clone());
            return Ok(());
        };
        if let Some(spec) = text.strip_prefix("random:") {
            self.mode = Mode::Random;
            let spec = spec.trim();
            if spec.starts_with('[') && spec.ends_with(']') {
                let inner = &spec[1..spec.len() - 1];
                let mut parsed = Vec::new();
                for part in inner.split(',') {
                    let part = part.trim();
                    if !part.is_empty() {
                        parsed.push(number_or_text(part));
                    }
                }
                self.rand_choices = Some(parsed);
            } else if let Some((p0, p1)) = parse_range_dash(spec) {
                self.rand_min = Some(
                    p0.parse()
                        .map_err(|_| format!("Invalid random range: {spec}"))?,
                );
                self.rand_max = Some(
                    p1.parse()
                        .map_err(|_| format!("Invalid random range: {spec}"))?,
                );
                self.int_mode = looks_int(p0) && looks_int(p1);
            } else {
                let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
                if parts.len() == 2 {
                    self.rand_min = Some(
                        parts[0]
                            .parse()
                            .map_err(|_| format!("Invalid random range: {spec}"))?,
                    );
                    self.rand_max = Some(
                        parts[1]
                            .parse()
                            .map_err(|_| format!("Invalid random range: {spec}"))?,
                    );
                    self.int_mode = looks_int(parts[0]) && looks_int(parts[1]);
                } else {
                    return Err(format!("Invalid random range: {spec}"));
                }
            }
        } else if let Some(rest) = text.strip_prefix("static:") {
            self.mode = Mode::Static;
            let stripped = rest.trim();
            self.static_val = Some(number_or_text(stripped));
        } else {
            self.mode = Mode::Static;
            self.static_val = Some(number_or_text(text));
        }
        Ok(())
    }

    /// Whether this is a `random:`/`static:` wrapper.
    pub fn is_wrapper(&self) -> bool {
        self.mode == Mode::Random
    }

    /// `true` when the wrapper is `random:[]` (an empty choice list).
    pub fn wrapper_choices_empty(&self) -> Option<bool> {
        self.rand_choices.as_ref().map(|c| c.is_empty())
    }

    /// `true` when a range wrapper has `min > max`.
    pub fn range_reversed(&self) -> bool {
        self.mode == Mode::Random
            && self.rand_choices.is_none()
            && matches!((self.rand_min, self.rand_max), (Some(min), Some(max)) if min > max)
    }

    /// The endpoints/choices of a `random:` wrapper (validator input).
    pub fn wrapper_values(&self) -> Vec<Value> {
        if let Some(choices) = &self.rand_choices {
            return choices.clone();
        }
        if self.mode == Mode::Random {
            return vec![
                Value::from(self.rand_min.unwrap_or(0.0)),
                Value::from(self.rand_max.unwrap_or(0.0)),
            ];
        }
        vec![self.static_val.clone().unwrap_or(Value::Null)]
    }

    /// One sample: static values verbatim; ranges and choices sampled.
    pub fn get(&self) -> Value {
        if self.mode == Mode::Static {
            return self.static_val.clone().unwrap_or(Value::Null);
        }
        if let Some(choices) = &self.rand_choices {
            if choices.is_empty() {
                // Python raises; the caller's coercion maps failures to the
                // default, so surfacing Null is the closest faithful shape.
                return Value::Null;
            }
            let idx = (next_u64() % choices.len() as u64) as usize;
            return choices[idx].clone();
        }
        if let (Some(min), Some(max)) = (self.rand_min, self.rand_max) {
            if self.int_mode {
                let lo = min as i64;
                let hi = max as i64;
                let span = (hi - lo + 1) as u64;
                return Value::from(lo + (next_u64() % span) as i64);
            }
            return Value::from(min + next_f64() * (max - min));
        }
        self.static_val.clone().unwrap_or(Value::Null)
    }

    /// Coerced sample for a type hint (like `ConfigResolver.get_cv`).
    pub fn get_typed(&self, hint: TypeHint) -> Value {
        let sample = self.get();
        match crate::resolver::coerce(&sample, hint) {
            Some(v) => v,
            None => sample,
        }
    }
}

/// `^\s*(-?\d+(?:\.\d+)?)\s*-\s*(-?\d+(?:\.\d+)?)\s*$`
fn parse_range_dash(spec: &str) -> Option<(&str, &str)> {
    let spec = spec.trim();
    // Rightmost unambiguous '-' between two numbers: scan for the separator
    // that leaves a valid number on each side.
    let bytes = spec.as_bytes();
    let mut idx = None;
    for i in 0..bytes.len() {
        if bytes[i] == b'-'
            && i > 0
            && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.')
            && i + 1 < bytes.len()
        {
            idx = Some(i);
        }
    }
    let i = idx?;
    let (left, right) = (spec[..i].trim(), spec[i + 1..].trim());
    if valid_number(left) && valid_number(right) {
        Some((left, right))
    } else {
        None
    }
}

fn valid_number(s: &str) -> bool {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    !body.is_empty()
        && body
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || c == '.')
        && body.chars().all(|c| c.is_ascii_digit() || c == '.')
        && s.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_values() {
        let cv = ConfigValue::new(&Value::from(2.0)).unwrap();
        assert_eq!(cv.get(), Value::from(2.0));
        let cv = ConfigValue::new(&Value::from("2.0")).unwrap();
        assert_eq!(cv.get(), Value::from(2.0));
        let cv = ConfigValue::new(&Value::from("static:2.0")).unwrap();
        assert_eq!(cv.get(), Value::from(2.0));
        // "static:3" preserves the exact integer.
        let cv = ConfigValue::new(&Value::from("static:3")).unwrap();
        assert_eq!(cv.get(), Value::from(3));
        // Non-numeric text stays text.
        let cv = ConfigValue::new(&Value::from("plain")).unwrap();
        assert_eq!(cv.get(), Value::from("plain"));
        // JSON structures pass through.
        let cv = ConfigValue::new(&Value::from(true)).unwrap();
        assert_eq!(cv.get(), Value::from(true));
    }

    #[test]
    fn random_ranges() {
        let cv = ConfigValue::new(&Value::from("random:1.0,3.0")).unwrap();
        for _ in 0..100 {
            let v = cv.get().as_f64().unwrap();
            assert!((1.0..=3.0).contains(&v), "out of range: {v}");
        }
        // Integer endpoints select integer samples.
        let cv = ConfigValue::new(&Value::from("random:1-3")).unwrap();
        for _ in 0..100 {
            let v = cv.get().as_i64().unwrap();
            assert!((1..=3).contains(&v));
        }
        let cv = ConfigValue::new(&Value::from("random:1.5-2.5")).unwrap();
        for _ in 0..50 {
            let v = cv.get().as_f64().unwrap();
            assert!((1.5..=2.5).contains(&v));
        }
    }

    #[test]
    fn random_choices() {
        let cv = ConfigValue::new(&Value::from("random:[1,2,3]")).unwrap();
        for _ in 0..100 {
            let v = cv.get().as_i64().unwrap();
            assert!([1, 2, 3].contains(&v));
        }
        // Empty choice list is an error at sampling time in Python.
        let cv = ConfigValue::new(&Value::from("random:[]")).unwrap();
        assert!(cv.wrapper_values().is_empty());
    }

    #[test]
    fn invalid_ranges_are_rejected() {
        assert!(ConfigValue::new(&Value::from("random:abc,def")).is_err());
        assert!(ConfigValue::new(&Value::from("random:a-b-c,d")).is_err());
        assert!(ConfigValue::new(&Value::from("random:1,2,3")).is_err());
    }

    #[test]
    fn wrapper_values_expose_endpoints() {
        let cv = ConfigValue::new(&Value::from("random:1.0,3.0")).unwrap();
        assert!(cv.is_wrapper());
        assert_eq!(
            cv.wrapper_values(),
            vec![Value::from(1.0), Value::from(3.0)]
        );
        let cv = ConfigValue::new(&Value::from("static:7")).unwrap();
        assert_eq!(cv.wrapper_values(), vec![Value::from(7)]);
    }
}
