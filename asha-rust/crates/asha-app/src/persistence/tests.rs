// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `persistence.rs`.

use super::*;
use asha_config::loader::ConfigLoader;
use asha_config::resolver::ConfigResolver;
use asha_config::TypeHint;

fn settings(path: &str) -> LatencyPersistenceSettings {
    LatencyPersistenceSettings {
        enabled: true,
        config_path: path.to_string(),
        config_lock: true,
        cooldown: 0.0,
    }
}

fn volume_settings(path: &str, enabled: bool) -> VolumePersistenceSettings {
    VolumePersistenceSettings {
        enabled,
        config_path: path.to_string(),
        config_lock: true,
    }
}

fn channel_settings(path: &str) -> ChannelPersistenceSettings {
    ChannelPersistenceSettings {
        config_path: path.to_string(),
        config_lock: true,
    }
}

#[test]
fn channel_save_writes_both_keys_and_keeps_unrelated_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    // A user file with unrelated sections and keys.
    std::fs::write(
        &path,
        r#"{
  "AUDIO": {
"LAT1": 34,
"SINK1": "asha_null"
  },
  "BLUETOOTH": {
"DEVICES": "LeftAid RightAid"
  }
}"#,
    )
    .unwrap();
    let p = path.to_str().unwrap();
    assert_eq!(
        save_channels_to_config(&channel_settings(p), &logger, "left", "right"),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], json!("left"));
    assert_eq!(body["AUDIO"]["ROUTING"]["CHAN2"], json!("right"));
    // The legacy flat spelling never survives to shadow it.
    assert!(body["AUDIO"].get("CHAN1").is_none());
    // The unrelated values survive.
    assert_eq!(body["AUDIO"]["LAT1"], json!(34));
    assert_eq!(body["AUDIO"]["SINK1"], json!("asha_null"));
    assert_eq!(body["BLUETOOTH"]["DEVICES"], json!("LeftAid RightAid"));
    // No TEMP artifacts are left behind; the lock file is the
    // persistent flock anchor (a stable path, by design).
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != "config.json" && n != "config.json.lock")
        .collect();
    assert!(leftovers.is_empty(), "leftover files: {leftovers:?}");
    assert!(std::path::Path::new(&format!("{}/config.json.lock", dir.path().display())).exists());
}

#[test]
fn channel_save_removes_a_legacy_hierarchical_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    std::fs::write(&path, r#"{"AUDIO": {"CHANNEL": {"CHAN1": "left"}}}"#).unwrap();
    let p = path.to_str().unwrap();
    assert_eq!(
        save_channels_to_config(&channel_settings(p), &logger, "both", "both"),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // Both legacy locations are gone (they could never shadow the
    // saved canonical spelling); the canonical pair stands.
    assert!(body["AUDIO"].get("CHANNEL").is_none());
    assert!(body["AUDIO"].get("CHAN1").is_none());
    assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], json!("both"));
}

#[test]
fn channel_save_preserves_file_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    std::fs::write(&path, "{}").unwrap();
    let mode = 0o600;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    let p = path.to_str().unwrap();
    assert_eq!(
        save_channels_to_config(&channel_settings(p), &logger, "left", "both"),
        Ok(true)
    );
    let got = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(got, mode, "the original permissions survive the replace");
}

#[test]
fn channel_save_creates_a_fresh_file_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    let p = path.to_str().unwrap();
    assert_eq!(
        save_channels_to_config(&channel_settings(p), &logger, "left", "right"),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], json!("left"));
}

#[test]
fn channel_save_leaves_an_invalid_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    std::fs::write(&path, "not json at all").unwrap();
    let p = path.to_str().unwrap();
    assert_eq!(
        save_channels_to_config(&channel_settings(p), &logger, "left", "right"),
        Ok(false)
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "not json at all",
        "the invalid file is never rewritten"
    );
}

#[test]
fn concurrent_channel_saves_cannot_corrupt_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"AUDIO": {}}"#).unwrap();
    // Both sides flip concurrently (the advisory lock + the atomic
    // rename keep the file a valid JSON object carrying the final
    // pair — never a torn or interleaved document).
    let left = std::thread::spawn({
        let path = path.clone();
        move || {
            for mode in ["both", "left", "both", "left"] {
                assert_eq!(
                    save_channels_to_config(
                        &channel_settings(path.to_str().unwrap()),
                        &Logger::new("TEST"),
                        mode,
                        "right"
                    ),
                    Ok(true)
                );
            }
        }
    });
    for mode in ["both", "right", "both", "right"] {
        assert_eq!(
            save_channels_to_config(
                &channel_settings(path.to_str().unwrap()),
                &Logger::new("TEST"),
                "left",
                mode
            ),
            Ok(true)
        );
    }
    left.join().unwrap();
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
        .expect("the file stays valid JSON under concurrent saves");
    assert!(body["AUDIO"]["ROUTING"]["CHAN1"].is_string());
    assert!(body["AUDIO"]["ROUTING"]["CHAN2"].is_string());
}
#[test]
fn volume_round_trip_and_update() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    let p = path.to_str().unwrap();
    assert_eq!(
        save_volume_to_config(&volume_settings(p, true), &logger, -24),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], json!(-24));
    // A later applied volume updates the same canonical cell.
    assert_eq!(
        save_volume_to_config(&volume_settings(p, true), &logger, -40),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], json!(-40));
}

#[test]
fn volume_legacy_flat_location_is_migrated_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::json!({"ASHA": {"SINK_VOLUME": -10}}).to_string(),
    )
    .unwrap();
    let logger = Logger::new("TEST");
    assert_eq!(
        save_volume_to_config(&volume_settings(path.to_str().unwrap(), true), &logger, -33),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], json!(-33));
    assert!(body["ASHA"].get("SINK_VOLUME").is_none());
}

#[test]
fn volume_disabled_persistence_never_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    assert_eq!(
        save_volume_to_config(
            &volume_settings(path.to_str().unwrap(), false),
            &logger,
            -24
        ),
        Ok(false)
    );
    assert!(!path.exists(), "PERSIST.VOLUMES_ENABLED=false never writes");
}

#[test]
fn volume_non_object_section_is_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let before = serde_json::json!({"ASHA": "not-an-object"}).to_string();
    std::fs::write(&path, &before).unwrap();
    let logger = Logger::new("TEST");
    assert_eq!(
        save_volume_to_config(&volume_settings(path.to_str().unwrap(), true), &logger, -24),
        Ok(false)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn save_then_load_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    assert_eq!(
        save_latencies_to_config(&settings(path.to_str().unwrap()), &logger, 120, 40),
        Ok(true)
    );
    let (lat1, lat2) = load_latencies_from_config(&settings(path.to_str().unwrap()), &logger);
    assert_eq!((lat1, lat2), (Some(120), Some(40)));
}

#[test]
fn legacy_location_is_migrated_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::json!({"AUDIO": {"LAT1": 10, "LAT2": 20, "LATENCY": {}}}).to_string(),
    )
    .unwrap();
    let logger = Logger::new("TEST");
    assert_eq!(
        save_latencies_to_config(&settings(path.to_str().unwrap()), &logger, 100, 200),
        Ok(true)
    );
    let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(body["AUDIO"]["LATENCY"]["LAT1"], json!(100));
    assert_eq!(body["AUDIO"]["LATENCY"]["LAT2"], json!(200));
    assert!(body["AUDIO"].get("LAT1").is_none());
    assert!(body["AUDIO"].get("LAT2").is_none());
}

#[test]
fn invalid_file_is_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "not json").unwrap();
    let logger = Logger::new("TEST");
    assert_eq!(
        save_latencies_to_config(&settings(path.to_str().unwrap()), &logger, 1, 2),
        Ok(false)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
}

#[test]
fn disabled_persistence_never_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut s = settings(path.to_str().unwrap());
    s.enabled = false;
    let logger = Logger::new("TEST");
    assert_eq!(save_latencies_to_config(&s, &logger, 1, 2), Ok(false));
    assert!(!path.exists());
}

#[test]
fn saver_cooldown_and_force() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = settings(dir.path().join("config.json").to_str().unwrap());
    s.cooldown = 60.0; // a real cooldown window
    let mut saver = LatencyConfigSaver::new(s);
    let logger = Logger::new("TEST");
    assert!(saver.save(&logger, 5, 6, false));
    assert!(!saver.save(&logger, 7, 8, false), "cooldown suppresses");
    assert!(saver.flush(&logger, 7, 8), "force bypasses cooldown");
}

#[test]
fn device_save_writes_canonical_nested_keys_and_removes_legacy_flat_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    std::fs::write(
        &path,
        r#"{
  "APP": {
    "DEBUG": true,
    "PRIMARY_DEVICES": ["OldLeft"],
    "SECONDARY_DEVICES": ["OldRight"],
    "SESSION": {
      "MODE": {"MANUAL_PAIRING": false},
      "DEVICES": {"MAX_DEVICES": 2}
    }
  },
  "AUDIO": {"LAT1": 34}
}"#,
    )
    .unwrap();
    let settings = DevicePersistenceSettings {
        config_path: path.to_string_lossy().into_owned(),
        config_lock: true,
    };
    assert!(
        save_devices_to_config(&settings, &logger, &["AA:BB:CC:DD:EE:01".to_owned()], &[],)
            .unwrap()
    );
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        saved["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        json!(["AA:BB:CC:DD:EE:01"])
    );
    assert_eq!(
        saved["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
        json!([])
    );
    assert_eq!(saved["APP"]["SESSION"]["DEVICES"]["MAX_DEVICES"], json!(2));
    assert_eq!(saved["APP"]["DEBUG"], json!(true));
    assert_eq!(saved["AUDIO"]["LAT1"], json!(34));
    assert!(saved["APP"].get("PRIMARY_DEVICES").is_none());
    assert!(saved["APP"].get("SECONDARY_DEVICES").is_none());
    // Resolves through the canonical alias path and validates cleanly.
    let map = saved.as_object().unwrap().clone();
    let loader = ConfigLoader::new(None, None, Some(map), None).unwrap();
    let resolver = ConfigResolver::new(loader);
    assert_eq!(
        resolver
            .get("APP.PRIMARY_DEVICES", TypeHint::List, None, None, None)
            .as_array()
            .unwrap(),
        &vec![Value::from("AA:BB:CC:DD:EE:01")]
    );
    assert!(asha_config::validator::validate(&resolver).is_empty());
}

#[test]
fn device_save_leaves_malformed_and_bad_shape_files_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let logger = Logger::new("TEST");
    for (name, body) in [
        ("malformed.json", "not json"),
        ("bad_app.json", "{\"APP\": 5}"),
        ("bad_session.json", "{\"APP\": {\"SESSION\": []}}"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        let settings = DevicePersistenceSettings {
            config_path: path.to_string_lossy().into_owned(),
            config_lock: true,
        };
        assert!(!save_devices_to_config(&settings, &logger, &["M".to_owned()], &[]).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    }
}

#[test]
fn device_save_normalizes_duplicates_and_rejects_cross_list_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let logger = Logger::new("TEST");
    std::fs::write(
        &path,
        r#"{"APP": {"SESSION": {"DEVICES": {}}}, "KEEP": true}"#,
    )
    .unwrap();
    let settings = DevicePersistenceSettings {
        config_path: path.to_string_lossy().into_owned(),
        config_lock: true,
    };
    // Duplicates within a list collapse (MACs case-insensitively,
    // names exactly), preserving first-seen order.
    assert_eq!(
        save_devices_to_config(
            &settings,
            &logger,
            &[
                " AA:BB:CC:DD:EE:01 ".to_owned(),
                "aa:bb:cc:dd:ee:01".to_owned(),
                "LeftAid".to_owned(),
                "LeftAid".to_owned(),
            ],
            &["RightAid".to_owned(), "RightAid".to_owned()],
        ),
        Ok(true)
    );
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        saved["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        json!(["AA:BB:CC:DD:EE:01", "LeftAid"])
    );
    assert_eq!(
        saved["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
        json!(["RightAid"])
    );
    assert_eq!(saved["KEEP"], json!(true));
    // The same identity in both primary and secondary is rejected and
    // the existing file is left untouched.
    let before = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        save_devices_to_config(
            &settings,
            &logger,
            &["AA:BB:CC:DD:EE:01".to_owned()],
            &["aa:bb:cc:dd:ee:01".to_owned()],
        ),
        Ok(false)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn device_save_rejects_bad_nested_devices_shape_and_lock_failures() {
    let dir = tempfile::tempdir().unwrap();
    let logger = Logger::new("TEST");
    for (name, body) in [
        ("bad_devices.json", r#"{"APP":{"SESSION":{"DEVICES":[]}}}"#),
        (
            "bad_devices_num.json",
            r#"{"APP":{"SESSION":{"DEVICES":5}}}"#,
        ),
        (
            "comments.json",
            "{\n  // comments are not JSON for this loader\n  \"APP\": {}\n}",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        let settings = DevicePersistenceSettings {
            config_path: path.to_string_lossy().into_owned(),
            config_lock: true,
        };
        assert_eq!(
            save_devices_to_config(&settings, &logger, &["M".to_owned()], &[]),
            Ok(false),
            "{name} must be left untouched"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.') && n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files leaked: {leftovers:?}");
    }
    // A lock path that cannot be opened (it is a directory) is an
    // explicit error, never silently bypassed.
    let path = dir.path().join("lockfail.json");
    std::fs::write(&path, "{}").unwrap();
    std::fs::create_dir(path.with_extension("json.lock")).unwrap();
    let settings = DevicePersistenceSettings {
        config_path: path.to_string_lossy().into_owned(),
        config_lock: true,
    };
    assert!(save_devices_to_config(&settings, &logger, &["M".to_owned()], &[]).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
}

#[test]
fn concurrent_device_saves_preserve_one_complete_pair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"AUDIO":{"LAT1":34}}"#).unwrap();
    let first = {
        let path = path.clone();
        std::thread::spawn(move || {
            let settings = DevicePersistenceSettings {
                config_path: path.to_string_lossy().into_owned(),
                config_lock: true,
            };
            for i in 0..15 {
                let pair = (
                    format!("AA:00:00:00:00:{i:02X}"),
                    format!("BB:00:00:00:00:{i:02X}"),
                );
                assert_eq!(
                    save_devices_to_config(&settings, &Logger::new("TEST"), &[pair.0], &[pair.1],),
                    Ok(true)
                );
            }
        })
    };
    let second = {
        let path = path.clone();
        std::thread::spawn(move || {
            let settings = DevicePersistenceSettings {
                config_path: path.to_string_lossy().into_owned(),
                config_lock: true,
            };
            for i in 0..15 {
                let pair = (
                    format!("CC:00:00:00:00:{i:02X}"),
                    format!("DD:00:00:00:00:{i:02X}"),
                );
                assert_eq!(
                    save_devices_to_config(&settings, &Logger::new("TEST"), &[pair.0], &[pair.1],),
                    Ok(true)
                );
            }
        })
    };
    first.join().unwrap();
    second.join().unwrap();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let primary = saved["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"][0]
        .as_str()
        .unwrap();
    let secondary = saved["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"][0]
        .as_str()
        .unwrap();
    // The two keys must come from the SAME write (same thread and
    // same index i — never a torn primary-from-one / secondary-from-
    // another pair).
    match &primary[..2] {
        "AA" => assert_eq!(&secondary[..2], "BB"),
        "CC" => assert_eq!(&secondary[..2], "DD"),
        other => panic!("unexpected primary prefix {other}"),
    }
    assert_eq!(primary[14..], secondary[14..]);
    assert_eq!(saved["AUDIO"]["LAT1"], json!(34));
    let map = saved.as_object().unwrap().clone();
    let loader = ConfigLoader::new(None, None, Some(map), None).unwrap();
    let resolver = ConfigResolver::new(loader);
    assert!(asha_config::validator::validate(&resolver).is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.') && n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp files leaked: {leftovers:?}");
}
