// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression coverage for the plain numeric timing spellings (the
//! Verified defect). Python's validator ends with
//! `float(val)`, so a plain JSON number (`15.0`) and a numeric string
//! (`"15.0"`) are both accepted for every numeric-value timing key, and
//! `docs/config/README.md#numeric-wrappers` documents `2.0` /
//! `"2.0"` / `"static:2.0"` as equivalent fixed-value spellings. The
//! Rust validator previously parsed only `val.as_str`, so every
//! Non-wrapper spelling was rejected with "expected numeric timing
//! Value" — only `random:`/`static:` wrappers remained usable. The
//! Expected behavior encoded here was verified against the original
//! Python implementation (see _BEHAVIORAL_EQUIVALENCE_MATRIX.md,
//! "Configuration parsing and precedence").

use std::collections::HashMap;

use asha_config::loader::ConfigLoader;
use asha_config::resolver::ConfigResolver;
use asha_config::{validator, TypeHint};
use serde_json::{json, Map, Value};

fn doc_with(spelling: Value) -> Map<String, Value> {
    json!({
        "APP": {"PRIMARY_DEVICES": ["L"]},
        "AUDIO": {"ROUTING": {"SINK_WAIT_TIMEOUT": spelling}}
    })
    .as_object()
    .expect("object")
    .clone()
}

fn resolver_for(spelling: Value) -> ConfigResolver {
    let loader = ConfigLoader::with_env(
        Box::new(HashMap::<String, String>::new()),
        None,
        None,
        Some(doc_with(spelling)),
        None,
    )
    .expect("loader");
    ConfigResolver::new(loader)
}

fn sink_wait_errors(spelling: Value) -> Vec<String> {
    validator::validate(&resolver_for(spelling))
        .into_iter()
        .filter(|e| e.contains("SINK_WAIT_TIMEOUT"))
        .collect()
}

// The three documented fixed-value spellings all validate (the Python
// Oracle accepts all three).
#[test]
fn plain_number_timing_value_is_accepted_like_the_python_oracle() {
    assert!(
        sink_wait_errors(json!(15.0)).is_empty(),
        "a plain JSON number is a documented fixed-value spelling"
    );
}

#[test]
fn plain_numeric_string_timing_value_is_accepted_like_the_python_oracle() {
    assert!(
        sink_wait_errors(json!("15.0")).is_empty(),
        "a numeric string is a documented fixed-value spelling"
    );
}

#[test]
fn static_wrapper_timing_value_still_validates() {
    assert!(
        sink_wait_errors(json!("static:15.0")).is_empty(),
        "the static: wrapper keeps working"
    );
}

// The check is not loosened: non-numeric text still fails. The Python
// Oracle rejects it at the float coercion with "expected float;
// Coercion failed" — the same message this produces.
#[test]
fn non_numeric_timing_text_still_fails() {
    let errs = sink_wait_errors(json!("soon"));
    assert_eq!(
        errs,
        vec![
            "AUDIO.SINK_WAIT_TIMEOUT: 'soon' (str); expected float; coercion failed [canonical: AUDIO.ROUTING.SINK_WAIT_TIMEOUT]"
                .to_string()
        ],
        "non-numeric text must stay rejected with the oracle's message"
    );
}

// The consumer sees the identical value for all three spellings (the
// Oracle probe consumed 15.0 for the number and string spellings).
#[test]
fn all_fixed_value_spellings_resolve_to_the_same_consumed_value() {
    for spelling in [json!(15.0), json!("15.0"), json!("static:15.0")] {
        let resolver = resolver_for(spelling.clone());
        let cv = resolver.get_cv("AUDIO.SINK_WAIT_TIMEOUT", TypeHint::Float, None);
        assert_eq!(
            cv.get(),
            Value::from(15.0),
            "spelling {spelling} must consume as 15.0"
        );
    }
}
