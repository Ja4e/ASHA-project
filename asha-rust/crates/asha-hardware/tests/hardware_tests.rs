// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hardware crate tests: fixture-tree discovery, cache validation and
//! profile matching — the behavioral twin of the Python suite
//! (`test_hardware_profiles.py`, `test_hardware_inventory_cache.py`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use asha_hardware::cache;
use asha_hardware::profiles::{self, HardwareProfileSettings, MatchEntry, Requirement};
use asha_hardware::sysfs::{self, DiscoveredDevice, HardwareInventory};

// ---------------------------------------------------------------- fixtures

/// A fake sysfs tree builder (the Python suite's `fake()` fixture):
/// devices are directories under `<root>/devices/...` with the usual
/// attribute files; `bus/{pci,usb}/devices/<name>` are symlinks into
/// it.
struct FakeSysfs {
    root: PathBuf,
}

impl FakeSysfs {
    fn new(dir: &Path) -> Self {
        let root = dir.join("sys");
        for bus in ["bus/pci/devices", "bus/usb/devices", "devices"] {
            std::fs::create_dir_all(root.join(bus)).unwrap();
        }
        FakeSysfs { root }
    }

    fn device(
        &self,
        bus: &str,
        name: &str,
        parent: Option<&str>,
        attributes: &[(&str, &str)],
    ) -> PathBuf {
        // PCI names are 0000:00:14.3; USB device names 3-10 with
        // interfaces 3-10:1.0.
        let rel = match (bus, parent) {
            ("pci", _) => format!("pci0000:00/{name}"),
            ("usb", Some(parent)) => format!("{parent}/{name}"),
            ("usb", None) => format!("usb1/{name}"),
            _ => unreachable!(),
        };
        let dir = self.root.join("devices").join(&rel);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in attributes {
            std::fs::write(dir.join(file), format!("{text}\n")).unwrap();
        }
        let link = self.root.join(format!("bus/{bus}/devices/{name}"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        dir
    }

    fn interface(&self, device: &str, interface: &str, attributes: &[(&str, &str)]) {
        // An interface is a sibling entry whose resolved parent is the
        // device: link it under the device's own directory.
        let target = self
            .root
            .join("bus/usb/devices")
            .join(device)
            .join(interface);
        std::fs::create_dir_all(&target).unwrap();
        for (file, text) in attributes {
            std::fs::write(target.join(file), format!("{text}\n")).unwrap();
        }
        let link = self.root.join(format!("bus/usb/devices/{interface}"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
    }

    fn subdir(&self, path: &Path, name: &str) {
        std::fs::create_dir_all(path.join(name)).unwrap();
    }
}

fn pci_wifi(fake: &FakeSysfs, name: &str, driver: Option<&str>) -> PathBuf {
    let dir = fake.device(
        "pci",
        name,
        None,
        &[
            ("vendor", "0x8086"),
            ("device", "0x2720"),
            ("subsystem_vendor", "0x8086"),
            ("subsystem_device", "0x0001"),
            ("revision", "0x04"),
            ("class", "0x028000"),
        ],
    );
    fake.subdir(&dir, "ieee80211");
    if let Some(driver) = driver {
        let driver_dir = dir.join("drivers").join(driver);
        std::fs::create_dir_all(&driver_dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&driver_dir, dir.join("driver")).unwrap();
    }
    dir
}

fn usb_bluetooth(fake: &FakeSysfs, name: &str, with_interface: bool) {
    let dir = fake.device(
        "usb",
        name,
        None,
        &[
            ("idVendor", "0x8087"),
            ("idProduct", "0x0026"),
            ("bcdDevice", "0x0002"),
        ],
    );
    if with_interface {
        fake.interface(
            name,
            &format!("{name}:1.0"),
            &[
                ("bInterfaceClass", "e0"),
                ("bInterfaceSubClass", "01"),
                ("bInterfaceProtocol", "01"),
            ],
        );
    } else {
        for file in [
            ("bDeviceClass", "e0"),
            ("bDeviceSubClass", "01"),
            ("bDeviceProtocol", "01"),
        ] {
            std::fs::write(dir.join(file.0), format!("{}\n", file.1)).unwrap();
        }
    }
}

// ------------------------------------------------------------ normalize_hex

#[test]
fn hex_ids_are_normalized_and_bad_input_is_none() {
    use asha_hardware::sysfs::normalize_hex;
    assert_eq!(normalize_hex(Some("0x1A"), 4).as_deref(), Some("001a"));
    assert_eq!(normalize_hex(Some(" 8086 "), 4).as_deref(), Some("8086"));
    assert_eq!(normalize_hex(Some("12345"), 4), None, "too long");
    assert_eq!(normalize_hex(Some(""), 4), None, "empty");
    assert_eq!(normalize_hex(Some("xyz"), 4), None, "not hex");
}

// ---------------------------------------------------------------- discovery

#[test]
fn wifi_is_recognized_by_ieee80211_class_or_driver_and_ethernet_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSysfs::new(tmp.path());
    pci_wifi(&fake, "0000:00:14.3", None);
    // Ethernet: class 0x020000, no ieee80211.
    fake.device(
        "pci",
        "0000:00:1f.6",
        None,
        &[
            ("vendor", "0x8086"),
            ("device", "0x1234"),
            ("class", "0x020000"),
        ],
    );
    // Wireless class only.
    fake.device(
        "pci",
        "0000:01:00.0",
        None,
        &[
            ("vendor", "0x14c3"),
            ("device", "0x0608"),
            ("class", "0x028000"),
        ],
    );
    // Driver only (an rtw89 module name).
    let dir = fake.device(
        "pci",
        "0000:02:00.0",
        None,
        &[
            ("vendor", "0x10ec"),
            ("device", "0x8852"),
            ("class", "0x028000"),
        ],
    );
    let driver_dir = dir.join("drivers/rtw89_8852ae");
    std::fs::create_dir_all(&driver_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&driver_dir, dir.join("driver")).unwrap();

    let wifi = sysfs::discover_wifi(&fake.root);
    let names: Vec<&str> = wifi
        .iter()
        .map(|d| d.path.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(names, ["0000:00:14.3", "0000:01:00.0", "0000:02:00.0"]);
    assert!(wifi.iter().all(|d| d.bus == "pci"));
    // Identity is the normalized ID tuple, never the path.
    assert_eq!(wifi[0].value("vendor"), Some("8086"));
    assert_eq!(wifi[0].value("class"), Some("028000"));
    assert!(wifi[0].detected_by.contains(&"ieee80211"));
}

#[test]
fn wifi_with_missing_or_malformed_ids_is_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSysfs::new(tmp.path());
    let dir = fake.device(
        "pci",
        "0000:00:14.3",
        None,
        &[
            ("vendor", "zzzz"),
            ("device", "0x2720"),
            ("class", "0x028000"),
        ],
    );
    fake.subdir(&dir, "ieee80211");
    assert!(sysfs::discover_wifi(&fake.root).is_empty());
}

#[test]
fn usb_bluetooth_by_interface_class_driver_or_device_class() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSysfs::new(tmp.path());
    usb_bluetooth(&fake, "3-10", true);
    // Device-class only (no interfaces).
    usb_bluetooth(&fake, "1-2", false);
    let bluetooth = sysfs::discover_usb_bluetooth(&fake.root);
    let names: Vec<&str> = bluetooth
        .iter()
        .map(|d| d.path.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(names, ["1-2", "3-10"]);
    assert!(bluetooth[1].detected_by.contains(&"interface-class"));
    assert!(bluetooth[0].detected_by.contains(&"device-class"));
    assert_eq!(bluetooth[0].value("vendor"), Some("8087"));
}

#[test]
fn other_wireless_controllers_and_other_usb_devices_are_not_bluetooth() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSysfs::new(tmp.path());
    // e0/01/02 is not the Bluetooth triplet.
    fake.device(
        "usb",
        "2-3",
        None,
        &[("idVendor", "0x1234"), ("idProduct", "0x5678")],
    );
    fake.interface(
        "2-3",
        "2-3:1.0",
        &[
            ("bInterfaceClass", "e0"),
            ("bInterfaceSubClass", "01"),
            ("bInterfaceProtocol", "02"),
        ],
    );
    assert!(sysfs::discover_usb_bluetooth(&fake.root).is_empty());
}

#[test]
fn physical_relation_proves_only_ancestry() {
    let wifi = DiscoveredDevice {
        bus: "pci",
        ids: vec![],
        driver: None,
        detected_by: vec!["ieee80211"],
        path: String::new(),
        resolved_path: Some("/sys/devices/pci0000:00/0000:00:14.3".into()),
        ancestors: vec![
            "/sys/devices/pci0000:00/0000:00:14.3".into(),
            "/sys/devices/pci0000:00".into(),
        ],
        firmware_node: None,
    };
    let sibling_bluetooth = DiscoveredDevice {
        bus: "usb",
        ids: vec![],
        driver: None,
        detected_by: vec!["interface-class"],
        path: String::new(),
        resolved_path: Some("/sys/devices/pci0000:00/0000:00:14.7/usb1/1-2".into()),
        ancestors: vec!["/sys/devices/pci0000:00/0000:00:14.7/usb1/1-2".into()],
        firmware_node: None,
    };
    // A shared host bridge proves nothing (no parent/child relation).
    assert_eq!(
        sysfs::physical_relation(&wifi, &sibling_bluetooth),
        "unverified"
    );
    let child_bluetooth = DiscoveredDevice {
        ancestors: vec![
            "/sys/devices/pci0000:00/0000:00:14.3/usb1/1-2".into(),
            "/sys/devices/pci0000:00/0000:00:14.3".into(),
            "/sys/devices/pci0000:00".into(),
        ],
        resolved_path: Some("/sys/devices/pci0000:00/0000:00:14.3/usb1/1-2".into()),
        ..sibling_bluetooth
    };
    assert_eq!(
        sysfs::physical_relation(&wifi, &child_bluetooth),
        "ancestor"
    );
}

// ------------------------------------------------------------------- cache

fn inventory_of(fake: &FakeSysfs) -> HardwareInventory {
    sysfs::discover(&fake.root)
}

#[test]
fn cache_roundtrip_hits_and_a_change_invalidates() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSysfs::new(tmp.path());
    pci_wifi(&fake, "0000:00:14.3", None);
    usb_bluetooth(&fake, "3-10", true);
    let path = tmp.path().join("cache.json");

    let (first, report) = cache::cached_inventory(&path, &fake.root);
    assert_eq!(report.status, "created");
    assert!(report.written);
    assert_eq!(first, inventory_of(&fake));

    // An unchanged machine: a validated hit, no rewrite.
    let (second, report) = cache::cached_inventory(&path, &fake.root);
    assert_eq!(report.status, "hit");
    assert!(!report.written);
    assert_eq!(second, first);

    // A device appears: the cache must be rejected (stale) and
    // refreshed.
    usb_bluetooth(&fake, "4-2", true);
    let (third, report) = cache::cached_inventory(&path, &fake.root);
    assert_eq!(report.status, "invalidated");
    assert!(report.reason.contains("stale"));
    assert_eq!(third, inventory_of(&fake));
    assert_eq!(third.bluetooth.len(), 2);
}

#[test]
fn cache_rejects_malformed_documents_and_foreign_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSysfs::new(tmp.path());
    pci_wifi(&fake, "0000:00:14.3", None);
    let path = tmp.path().join("cache.json");

    std::fs::write(&path, "{\"schema\": 1}").unwrap();
    let (_, report) = cache::cached_inventory(&path, &fake.root);
    assert_eq!(report.status, "invalidated");
    assert!(report.reason.contains("malformed"));

    // A well-formed document built for another sysfs root is stale.
    let evidence = cache::observe(&fake.root);
    let inventory = sysfs::discover(&fake.root);
    let document = cache::build_document(&inventory, &evidence, Path::new("/other/sys"), "t");
    std::fs::write(&path, serde_json::to_string(&document).unwrap()).unwrap();
    let (_, report) = cache::cached_inventory(&path, &fake.root);
    assert!(report.reason.contains("stale"), "reason: {}", report.reason);
}

// ---------------------------------------------------------------- profiles

fn requirement(fields: &[(&str, &str)]) -> Requirement {
    let mut parsed: Vec<(String, String)> = fields
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    parsed.sort();
    Requirement {
        bus: None,
        fields: parsed,
    }
}

fn profile(
    name: &str,
    priority: i64,
    entries: Vec<MatchEntry>,
) -> asha_hardware::profiles::HardwareProfile {
    asha_hardware::profiles::HardwareProfile {
        name: name.to_owned(),
        priority,
        match_any: entries,
        settings: Map::new(),
    }
}

fn inventory(wifi: usize, bluetooth: usize) -> HardwareInventory {
    let wifi_device = DiscoveredDevice {
        bus: "pci",
        ids: vec![
            ("vendor".into(), "8086".into()),
            ("device".into(), "2720".into()),
        ],
        driver: None,
        detected_by: vec!["ieee80211"],
        path: String::new(),
        resolved_path: None,
        ancestors: vec![],
        firmware_node: None,
    };
    let bluetooth_device = DiscoveredDevice {
        bus: "usb",
        ids: vec![
            ("vendor".into(), "8087".into()),
            ("device".into(), "0026".into()),
        ],
        driver: None,
        detected_by: vec!["interface-class"],
        path: String::new(),
        resolved_path: None,
        ancestors: vec![],
        firmware_node: None,
    };
    HardwareInventory {
        wifi: vec![wifi_device; wifi],
        bluetooth: vec![bluetooth_device; bluetooth],
    }
}

#[test]
fn the_documented_example_parses_with_normalized_ids() {
    let data = json!({
        "profiles": {
            "laptop-combo": {
                "priority": 10,
                "match_any": [
                    {"wifi": {"vendor": "0x8086", "device": "2720"},
                     "bluetooth": {"vendor": "8087", "device": "0x0026"}}
                ],
                "settings": {"BT.USE_DBUS": true}
            }
        }
    });
    let parsed = profiles::parse_profiles(&data).unwrap();
    assert_eq!(parsed.len(), 1);
    let profile = &parsed["laptop-combo"];
    assert_eq!(profile.priority, 10);
    let entry = &profile.match_any[0];
    assert_eq!(
        entry.wifi.as_ref().unwrap().fields,
        vec![
            ("device".to_owned(), "2720".into()),
            ("vendor".to_owned(), "8086".into())
        ]
    );
    assert_eq!(
        entry.bluetooth.as_ref().unwrap().fields[0],
        ("device".to_owned(), "0026".into())
    );
}

#[test]
fn invalid_definitions_are_reported_with_their_location() {
    let data = json!({
        "profiles": {
            "bad": {
                "priority": 5000,
                "match_any": [{"wifi": {"vendor": "zzzz"}}],
                "settings": {}
            }
        }
    });
    let error = profiles::parse_profiles(&data).unwrap_err();
    let joined = error.errors.join("\n");
    assert!(joined.contains("profiles.bad.priority"), "{joined}");
    assert!(
        joined.contains("profiles.bad.match_any[0].wifi.vendor"),
        "{joined}"
    );
    let data = json!({
        "profiles": {"bus-only": {"match_any": [{"wifi": {"bus": "pci"}}], "settings": {}}}
    });
    let error = profiles::parse_profiles(&data).unwrap_err();
    assert!(
        error
            .errors
            .iter()
            .any(|e| e.contains("needs at least one identifier")),
        "{:?}",
        error.errors
    );
}

#[test]
fn profile_settings_are_validated_like_configuration() {
    let data = json!({
        "profiles": {
            "bad-settings": {
                "match_any": [{"wifi": {"vendor": "8086"}}],
                "settings": {"NOT_A_SETTING": 1}
            }
        }
    });
    let error = profiles::parse_profiles(&data).unwrap_err();
    assert!(
        error
            .errors
            .iter()
            .any(|e| e.contains("unknown setting") || e.contains("NOT_A_SETTING")),
        "{:?}",
        error.errors
    );
    // A profile may not relocate configuration.
    let data = json!({
        "profiles": {
            "relocator": {
                "match_any": [{"wifi": {"vendor": "8086"}}],
                "settings": {"FILES.CONFIG": "/elsewhere.json"}
            }
        }
    });
    if let Ok(parsed) = profiles::parse_profiles(&data) {
        // FILES.CONFIG is profile-excluded only if it is a registered
        // key; assert the mechanism through the error or the accepted
        // profile's empty settings.
        assert!(parsed
            .get("relocator")
            .map(|p| p.settings.is_empty())
            .unwrap_or(false));
    } else {
        let error = profiles::parse_profiles(&data).unwrap_err();
        assert!(error
            .errors
            .iter()
            .any(|e| e.contains("cannot be set by a profile") || e.contains("unknown setting")));
    }
}

#[test]
fn a_missing_observed_value_never_satisfies_a_specified_one() {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "wants-subsystem".to_owned(),
        profile(
            "wants-subsystem",
            0,
            vec![MatchEntry {
                wifi: Some(requirement(&[
                    ("vendor", "8086"),
                    ("subsystem_device", "9999"),
                ])),
                bluetooth: None,
            }],
        ),
    );
    // The inventory's Wi-Fi device has no subsystem_device id.
    let selection = profiles::select_profile(&profiles, &inventory(1, 0));
    assert!(selection.selected.is_none());
}

#[test]
fn ambiguous_pairing_is_skipped_with_a_diagnostic_never_guessed() {
    let mut parsed = BTreeMap::new();
    parsed.insert(
        "combo".to_owned(),
        profile(
            "combo",
            0,
            vec![MatchEntry {
                wifi: Some(requirement(&[("vendor", "8086")])),
                bluetooth: Some(requirement(&[("vendor", "8087")])),
            }],
        ),
    );
    // Two Bluetooth candidates: the two-sided entry is ambiguous.
    let selection = profiles::select_profile(&parsed, &inventory(1, 2));
    assert!(selection.selected.is_none());
    assert!(
        selection
            .messages
            .iter()
            .any(|(level, text)| level == "info" && text.contains("ambiguous pairing")),
        "{:?}",
        selection.messages
    );
    // A single-sided entry needs no pairing even with several devices.
    parsed.insert(
        "wifi-only".to_owned(),
        profile(
            "wifi-only",
            0,
            vec![MatchEntry {
                wifi: Some(requirement(&[("vendor", "8086")])),
                bluetooth: None,
            }],
        ),
    );
    let selection = profiles::select_profile(&parsed, &inventory(1, 3));
    assert_eq!(selection.selected.unwrap().name, "wifi-only");
}

#[test]
fn priority_decides_and_equal_priority_is_rejected_not_resolved_by_order() {
    let mut parsed = BTreeMap::new();
    for (name, priority) in [("low", 1), ("high", 10)] {
        parsed.insert(
            name.to_owned(),
            profile(
                name,
                priority,
                vec![MatchEntry {
                    wifi: Some(requirement(&[("vendor", "8086")])),
                    bluetooth: None,
                }],
            ),
        );
    }
    let selection = profiles::select_profile(&parsed, &inventory(1, 0));
    assert_eq!(selection.selected.unwrap().name, "high");

    let mut tied = BTreeMap::new();
    for name in ["a", "b"] {
        tied.insert(
            name.to_owned(),
            profile(
                name,
                5,
                vec![MatchEntry {
                    wifi: Some(requirement(&[("vendor", "8086")])),
                    bluetooth: None,
                }],
            ),
        );
    }
    let selection = profiles::select_profile(&tied, &inventory(1, 0));
    assert!(selection.selected.is_none());
    assert!(
        selection
            .messages
            .iter()
            .any(|(level, text)| level == "warning" && text.contains("none applied")),
        "{:?}",
        selection.messages
    );
}

#[test]
fn the_whole_stage_disabled_touches_nothing_and_missing_files_are_created_inert() {
    let tmp = tempfile::tempdir().unwrap();
    let app_config = tmp.path().join("app.json");
    std::fs::write(&app_config, "{}").unwrap();

    // Disabled: no sysfs scan, no file creation.
    let resolution = profiles::resolve_hardware_profile(
        &HardwareProfileSettings {
            enabled: false,
            ..Default::default()
        },
        app_config.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();
    assert!(resolution.selected.is_none());
    assert!(!tmp.path().join("hardware_profiles.json").exists());

    // Enabled with no file: an inert empty profile is created and
    // nothing matches.
    let resolution = profiles::resolve_hardware_profile(
        &HardwareProfileSettings::default(),
        app_config.to_str().unwrap(),
        Some(inventory(1, 1)),
        None,
    )
    .unwrap();
    assert!(resolution.selected.is_none());
    assert!(resolution.path == tmp.path().join("hardware_profiles.json"));
    let created = std::fs::read_to_string(tmp.path().join("hardware_profiles.json")).unwrap();
    assert_eq!(created, profiles::EMPTY_PROFILE_FILE);

    // An existing file is never overwritten by initialization.
    std::fs::write(
        tmp.path().join("hardware_profiles.json"),
        "{\n  \"profiles\": {}\n}\n",
    )
    .unwrap();
    profiles::resolve_hardware_profile(
        &HardwareProfileSettings::default(),
        app_config.to_str().unwrap(),
        Some(inventory(1, 1)),
        None,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("hardware_profiles.json")).unwrap(),
        "{\n  \"profiles\": {}\n}\n"
    );
}

#[test]
fn a_matching_profile_is_selected_with_its_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let app_config = tmp.path().join("app.json");
    std::fs::write(&app_config, "{}").unwrap();
    std::fs::write(
        tmp.path().join("hardware_profiles.json"),
        r#"{"profiles": {"combo": {"priority": 3, "match_any": [
             {"wifi": {"vendor": "8086"}, "bluetooth": {"vendor": "8087"}}],
           "settings": {"BT.PAIR_BEFORE_CONNECT": true}}}}"#,
    )
    .unwrap();
    let resolution = profiles::resolve_hardware_profile(
        &HardwareProfileSettings::default(),
        app_config.to_str().unwrap(),
        Some(inventory(1, 1)),
        None,
    )
    .unwrap();
    assert_eq!(resolution.selected.as_deref(), Some("combo"));
    assert_eq!(
        resolution.settings.get("BT.PAIR_BEFORE_CONNECT"),
        Some(&Value::Bool(true))
    );
}

#[test]
fn default_and_relative_paths_are_deterministic_and_never_cwd_based() {
    let resolved = profiles::resolve_profile_path("", "/etc/app/config.json");
    assert_eq!(resolved, PathBuf::from("/etc/app/hardware_profiles.json"));
    let resolved = profiles::resolve_profile_path("sub/p.json", "/etc/app/config.json");
    assert_eq!(resolved, PathBuf::from("/etc/app/sub/p.json"));
    let cache = cache::resolve_cache_path("", "/etc/app/config.json");
    assert_eq!(
        cache,
        PathBuf::from("/etc/app/hardware_inventory_cache.json")
    );
}
