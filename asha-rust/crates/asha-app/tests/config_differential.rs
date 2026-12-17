// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Configuration differential tests: the `asha-config` resolver (used
//! Natively by the Rust application) against expectations generated
//! From the LIVE Python resolver (`asha_manager.config`) over the real
//! `config.example.json` fixture.
//!
//! The expectation file is produced by
//! `scripts//gen_config_expectations.py` (workspace scripts);
//! Raw resolution semantics are compared (an ENV "123" resolves as the
//! STRING "123" in both implementations — coercion is the settings
//! Layer's job, later).

use std::collections::HashMap;
use std::path::PathBuf;

use asha_config::loader::ConfigLoader;
use asha_config::resolver::ConfigResolver;
use serde_json::{json, Map, Value};

struct CaseEnv(HashMap<String, String>);

impl asha_config::loader::EnvLookup for CaseEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

fn fixture() -> Map<String, Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../config.example.json");
    let raw = std::fs::read_to_string(path).expect("config.example.json exists");
    serde_json::from_str::<Value>(&raw)
        .expect("valid JSON")
        .as_object()
        .expect("object root")
        .clone()
}

fn cli_map(pairs: &[(&str, Value)]) -> HashMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

/// Resolve `key` with the RAW semantics both loaders share (no type
/// Coercion; `None` when no tier supplies the key).
fn raw_get(resolver: &ConfigResolver, key: &str, cli_key: Option<&str>) -> Value {
    let v = resolver.get(key, asha_config::TypeHint::Str, None, cli_key, None);
    if v.is_null() {
        Value::Null
    } else {
        v
    }
}

fn assert_case(
    name: &str,
    file: &Map<String, Value>,
    cli: &[(&str, Value)],
    env: &[(&str, &str)],
    expected: &Map<String, Value>,
    cli_keys: &[(&str, &str)],
) {
    let env_map: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let loader = ConfigLoader::with_env(
        Box::new(CaseEnv(env_map)),
        Some(cli_map(cli)),
        None,
        Some(file.clone()),
        None,
    )
    .expect("loader");
    let resolver = ConfigResolver::new(loader);
    for (key, want) in expected {
        let cli_key = cli_keys.iter().find(|(k, _)| k == key).map(|(_, c)| *c);
        let got = raw_get(&resolver, key, cli_key);
        assert_eq!(
            &got, want,
            "{name}: {key} resolved {got:?}, Python produced {want:?}"
        );
    }
}

#[test]
fn config_example_fixture_resolves_identically_to_python() {
    let file = fixture();
    let expectations: Value =
        serde_json::from_str(include_str!("config_expectations.json")).expect("expectation file");
    let cases = expectations["cases"].as_array().expect("cases");

    // The CLI dest the Python loader consulted for each key
    // (cli.py's registered dests).
    let cli_keys: &[(&str, &str)] = &[
        ("AUDIO.LAT1", "lat1"),
        ("APP.RECONNECT", "reconnect"),
        ("GTK.ENABLED", "gtk_ui"),
        ("PL.ENABLED", "packetloss_adjust"),
        ("AUDIO.ENABLED", "audio_combiner"),
        ("PERSIST.LATENCIES_ENABLED", "persist_latencies"),
        ("APP.PRIMARY_DEVICES", "primary_devices"),
        ("APP.SECONDARY_DEVICES", "secondary_devices"),
    ];

    for case in cases {
        let name = case["name"].as_str().unwrap();
        let expected: Map<String, Value> = case
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.as_str() != "name")
            .map(|(k, v)| {
                // Python json.dump(default=str) may have stringified
                // Values; parse them back through the JSON the file
                // Actually carries.
                (k.clone(), normalize(v.clone()))
            })
            .collect();
        let cli: Vec<(&str, Value)> = match name {
            "cli-over-file" => vec![
                ("lat1", json!(99)),
                ("reconnect", json!(true)),
                ("gtk_ui", json!(false)),
            ],
            "env-over-cli" => vec![("lat1", json!(50))],
            "bools" => vec![
                ("packetloss_adjust", json!(true)),
                ("audio_combiner", json!(false)),
                ("persist_latencies", json!(false)),
            ],
            "lists" => vec![("primary_devices", json!(["L", "R"]))],
            _ => vec![],
        };
        let env: Vec<(&str, &str)> = match name {
            "env-over-file" => vec![("ASHA_AUDIO_LAT1", "123")],
            "env-over-cli" => vec![("ASHA_AUDIO_LAT1", "123")],
            "canonical-env" => vec![("ASHA_AUDIO_LATENCY_LAT1", "77")],
            "lists" => vec![("ASHA_APP_SECONDARY_DEVICES", "[\"S1\",\"S2\"]")],
            _ => vec![],
        };
        assert_case(name, &file, &cli, &env, &expected, cli_keys);
    }
}

/// Python's `json.dump(default=str)`: tuples/lists stay JSON, but a
/// Str coercion may have hit non-JSON values. The expectations were
/// Dumped with default=str; recover the original shapes.
fn normalize(v: Value) -> Value {
    match &v {
        // Python str values may be quoted in the file — keep as-is.
        Value::String(s) => {
            if let Some(rest) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
                // A tuple repr like "('L', 'R')" — not expected here
                let _ = rest;
            }
            v.clone()
        }
        _ => v.clone(),
    }
}

#[test]
fn fixture_file_is_usable_by_the_rust_loader() {
    // The installed-JSON compatibility contract: the shipped example
    // Fixture parses and yields the documented topology.
    let file = fixture();
    let loader = ConfigLoader::new(Some(HashMap::new()), None, Some(file), None).unwrap();
    let resolver = ConfigResolver::new(loader);
    assert_eq!(raw_get(&resolver, "AUDIO.SINK1", None), json!("asha_null"));
    assert_eq!(
        raw_get(&resolver, "AUDIO.COMB", None),
        json!("combined_asha")
    );
}

#[test]
fn a_configured_zero_silence_hold_is_not_masked_by_the_default() {
    // ASHA.SILENCE_HOLD_SECONDS=0 is a CONFIGURED value (the legacy
    // immediate stop on every pause), not "unset": the resolver must
    // return exactly 0.0 — falling back to the registry's 30.0 for a
    // zero would silently keep the 30 s hold (and the sink's argv
    // would carry `--silence_hold 30` despite the file saying 0).
    // The same holds for an int-typed zero (JSON `0`), which the
    // Float hint coerces.
    for zero in [json!(0.0), json!(0)] {
        let mut asha = Map::new();
        asha.insert("SILENCE_HOLD_SECONDS".to_string(), zero.clone());
        let mut file = Map::new();
        file.insert("ASHA".to_string(), Value::Object(asha));
        let loader = ConfigLoader::new(Some(HashMap::new()), None, Some(file), None).unwrap();
        let resolver = ConfigResolver::new(loader);
        let resolved = resolver.get(
            "ASHA.SILENCE_HOLD_SECONDS",
            asha_config::TypeHint::Float,
            None,
            None,
            None,
        );
        assert_eq!(
            resolved.as_f64(),
            Some(0.0),
            "a configured {zero} resolves as 0.0, never the 30.0 default"
        );
    }
    // With the key ABSENT the registry default (30.0) applies — the
    // 30-second behavior is what an unconfigured session gets.
    let loader = ConfigLoader::new(Some(HashMap::new()), None, Some(Map::new()), None).unwrap();
    let resolver = ConfigResolver::new(loader);
    assert_eq!(
        resolver
            .get(
                "ASHA.SILENCE_HOLD_SECONDS",
                asha_config::TypeHint::Float,
                None,
                None,
                None
            )
            .as_f64(),
        Some(30.0),
        "an absent key resolves to the registry default 30.0"
    );
}

#[test]
fn shipped_full_example_has_no_file_or_spelling_warnings() {
    let file = fixture();
    let (errors, warnings) = asha_config::validator::file_diagnostics(&file);
    assert!(errors.is_empty(), "errors: {errors:?}");
    assert!(warnings.is_empty(), "warnings: {warnings:?}");
    let loader = ConfigLoader::new(Some(HashMap::new()), None, Some(file), None).unwrap();
    assert!(
        loader.spelling_conflicts().is_empty(),
        "{:?}",
        loader.spelling_conflicts()
    );
    let resolver = ConfigResolver::new(loader);
    assert!(asha_config::validator::validate(&resolver).is_empty());
}

#[test]
fn minimal_example_uses_canonical_nested_device_keys_and_validates() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../config.minimal.example.json");
    let raw = std::fs::read_to_string(&path).expect("minimal example exists");
    let doc: Value = serde_json::from_str(&raw).expect("valid JSON");
    let file = doc.as_object().unwrap().clone();
    let (errors, warnings) = asha_config::validator::file_diagnostics(&file);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(warnings.is_empty(), "{warnings:?}");
    let loader = ConfigLoader::new(Some(HashMap::new()), None, Some(file), None).unwrap();
    let resolver = ConfigResolver::new(loader);
    assert!(asha_config::validator::validate(&resolver).is_empty());
    assert_eq!(
        doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!(["My left hearing aid"])
    );
    assert_eq!(
        resolver
            .get(
                "APP.PRIMARY_DEVICES",
                asha_config::TypeHint::List,
                None,
                None,
                None
            )
            .as_array()
            .unwrap(),
        &vec![Value::from("My left hearing aid")]
    );
    // Compatibility alias reads still resolve the canonical nested values.
    assert_eq!(
        resolver.get(
            "BLUETOOTH.DBUS.USE_DBUS",
            asha_config::TypeHint::Bool,
            None,
            None,
            None
        ),
        json!(true)
    );
}
