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
