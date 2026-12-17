// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end first-run setup against the mock BlueZ private bus (real
//! production `Application` bootstrap/run, mock BlueZ D-Bus service; no
//! real hardware): missing default config generation, event-driven ASHA
//! candidate discovery, role assignment, explicit confirmation, shared
//! manual pairing (Pair once, connection verified), canonical config
//! save, and live transition into normal management.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asha_app::app::Application;
use asha_app::RunOutcome;
use asha_gui::original::SetupRole;
use asha_mock_bluez::{ov, MethodBehavior, MockBus};
use serde_json::Value;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn wait_until(ms: u64, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    pred()
}

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn set(vars: &[(&str, Option<&str>)]) -> Self {
        let mut saved = Vec::new();
        for (key, value) in vars {
            saved.push(((*key).to_owned(), std::env::var(key).ok()));
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(v) => std::env::set_var(&key, v),
                None => std::env::remove_var(&key),
            }
        }
    }
}

fn asha_ro_props(right: bool, binaural: bool, hi_sync: u64) -> Vec<u8> {
    let caps = (if right { 0x01u8 } else { 0 }) | (if binaural { 0x02u8 } else { 0 });
    let mut v = vec![1u8, caps];
    v.extend_from_slice(&hi_sync.to_le_bytes());
    v.push(0); // feature map
    v.extend_from_slice(&[0, 0]); // render delay
    v.extend_from_slice(&[0, 0]); // reserved
    v.extend_from_slice(&2u16.to_le_bytes()); // G.722 codec
    assert_eq!(v.len(), 17);
    v
}

#[test]
fn first_run_setup_pairs_saves_canonical_config_and_resumes_management() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_setup_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    // Two unpaired ASHA advertisers (left + right of one pair). They
    // expose the five ASHA characteristics and a seeded identity blob so
    // the post-Pair DeviceReady verifies the real ASHA identity.
    // A nearby non-ASHA BLE device (other service data) must never
    // enter the candidate list or receive pairing traffic.
    let tracker = bus.add_device("99:88:77:66:55:44", "Tracker", false);
    bus.set_service_data(&tracker, "180f", &[0x64]);

    let left_mac = "AA:00:00:00:00:01";
    let right_mac = "AA:00:00:00:00:02";
    let ro_uuid = "6333651e-c481-4a3e-9169-7c902aad37bb";
    let left_path = bus.add_device(left_mac, "LeftAid", false);
    let right_path = bus.add_device(right_mac, "RightAid", false);
    for (path, mac, right, name) in [
        (&left_path, left_mac, false, "LeftAid"),
        (&right_path, right_mac, true, "RightAid"),
    ] {
        bus.add_asha_characteristics(path);
        bus.set_service_data(
            path,
            "fdf0",
            &[1, if right { 0x03 } else { 0x02 }, 0x2D, 0x2C, 0x2B, 0x2A],
        );
        bus.set_property(path, "org.bluez.Device1", "ServicesResolved", ov(true));
        bus.seed_read(
            mac,
            ro_uuid,
            asha_ro_props(right, true, 0x0000_0000_2A2B_2C2D),
        );
        let _ = name;
    }

    let home_str = home.to_str().unwrap();
    let bus_addr = bus.address.clone();
    let _env = EnvGuard::set(&[
        ("HOME", Some(home_str)),
        ("ASHA_DBUS_ADDRESS", Some(bus_addr.as_str())),
        ("ASHA_MANUAL_PAIR_INITIAL_DELAY", Some("0")),
        ("ASHA_AUDIO_ENABLED", Some("false")),
        ("ASHA_APP_CONFIG_PATH", None),
        ("ASHA_APP_PRIMARY_DEVICES", None),
        ("ASHA_APP_SECONDARY_DEVICES", None),
        ("ASHA_APP_SESSION_DEVICES_PRIMARY_DEVICES", None),
        ("ASHA_APP_SESSION_DEVICES_SECONDARY_DEVICES", None),
        ("ASHA_GTK_ENABLED", None),
    ]);

    let mut cli = HashMap::new();
    cli.insert(
        "lock_dir".to_owned(),
        serde_json::json!(root.path().join("locks").to_string_lossy()),
    );
    // Also isolate the sink lookup from any release build in the tree.
    cli.insert(
        "asha_target_dir".to_owned(),
        serde_json::json!(format!("{}/target/release", env!("CARGO_MANIFEST_DIR"))),
    );
    let app = match Application::bootstrap(&cli) {
        Ok(app) => app,
        Err(asha_app::BootstrapFailure::Config(code, msg)) => {
            panic!("bootstrap config error {code}: {msg}")
        }
        Err(asha_app::BootstrapFailure::Startup(msg)) => panic!("bootstrap startup: {msg}"),
    };
    assert!(app.config.config_generated, "first run generated a default");
    assert_eq!(
        app.config.config_path,
        home.join(".config/asha_manager/config.json")
            .to_string_lossy()
    );
    let config_path = std::path::PathBuf::from(&app.config.config_path);
    assert!(config_path.is_file());
    assert_eq!(
        std::fs::metadata(&config_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let generated: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        generated["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([])
    );
    assert_eq!(
        generated["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
        serde_json::json!([])
    );

    let runner = Arc::clone(&app);
    let join = std::thread::spawn(move || runner.run());

    // Candidate discovery is event-driven through the single manager.
    assert!(
        wait_until(10_000, || {
            let model = app.setup_model();
            model.candidates.len() == 2 && model.visible && !model.configured
        }),
        "two ASHA candidates in setup model: {:?}",
        app.setup_model()
    );
    // Pairing is never automatic: no Pair/Connect before confirmation.
    assert!(
        !bus.calls()
            .iter()
            .any(|(_, m)| m == "Pair" || m == "Connect"),
        "no pairing traffic before user confirmation: {:?}",
        bus.calls()
    );
    let model = app.setup_model();
    assert!(
        model
            .candidates
            .iter()
            .all(|c| c.mac != "99:88:77:66:55:44"),
        "non-ASHA BLE device must not be a candidate: {:?}",
        model.candidates
    );
    let left = model
        .candidates
        .iter()
        .find(|c| c.mac == left_mac)
        .expect("left candidate");
    assert_eq!(left.display_name, "LeftAid");
    assert_eq!(left.mac, left_mac);

    // Select left + right roles, then review -> confirm.
    app.setup_set_role(left_mac, SetupRole::Left);
    app.setup_set_role(right_mac, SetupRole::Right);
    app.setup_review_save();
    let confirming = app.setup_model();
    assert!(confirming.confirm_prompt.is_some());
    assert_eq!(confirming.confirm_lines.len(), 2);
    assert!(
        !bus.calls().iter().any(|(_, m)| m == "Pair"),
        "still no Pair"
    );

    app.setup_confirm_save();
    assert!(
        wait_until(15_000, || {
            let Ok(raw) = std::fs::read_to_string(&config_path) else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
                return false;
            };
            doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"] == serde_json::json!([left_mac])
                && doc["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"]
                    == serde_json::json!([right_mac])
        }),
        "canonical device identities saved: {:?}; model={:?}; calls={:?}",
        std::fs::read_to_string(&config_path).ok(),
        app.setup_model(),
        bus.calls()
    );
    // Shared manual pairing did exactly one Pair per selected aid.
    for path in [&left_path, &right_path] {
        assert_eq!(
            bus.calls()
                .iter()
                .filter(|(p, m)| p == path && m == "Pair")
                .count(),
            1,
            "exactly one Pair for {path}: {:?}",
            bus.calls()
        );
    }
    // Setup view transitions back to the management UI (same window /
    // backend) and the saved identities are live configured devices.
    assert!(
        wait_until(8_000, || {
            let model = app.setup_model();
            !model.visible && model.configured
        }),
        "transition to management: {:?}",
        app.setup_model()
    );
    assert_eq!(app.configured_devices().primary, vec![left_mac.to_owned()]);
    assert_eq!(
        app.configured_devices().secondary,
        vec![right_mac.to_owned()]
    );
    // Normal management resumed: the coordinator adopted the replayed
    // devices and dispatched their Connect through the one manager.
    assert!(
        wait_until(10_000, || {
            [&left_path, &right_path].iter().all(|path| {
                bus.calls()
                    .iter()
                    .any(|(p, m)| p == *path && m == "Connect")
            })
        }),
        "coordinator adopted configured devices after commit: {:?}",
        bus.calls()
    );

    app.request_quit();
    let outcome = join.join().expect("run thread joined");
    assert!(matches!(outcome, RunOutcome::Success));
    // Config remains valid canonical JSON with unrelated defaults intact.
    let final_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        final_doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([left_mac])
    );
    assert_eq!(
        final_doc["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
        serde_json::json!([right_mac])
    );
}

#[test]
fn setup_discovery_actions_drive_the_single_manager_and_diagnostics_reports() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_actions_")
        .tempdir()
        .unwrap();
    let home = root.path().join("home");
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let home_str = home.to_str().unwrap();
    let bus_addr = bus.address.clone();
    let _env = EnvGuard::set(&[
        ("HOME", Some(home_str)),
        ("ASHA_DBUS_ADDRESS", Some(bus_addr.as_str())),
        ("ASHA_AUDIO_ENABLED", Some("false")),
        ("ASHA_MANUAL_PAIR_INITIAL_DELAY", Some("0")),
        ("ASHA_APP_CONFIG_PATH", None),
        ("ASHA_APP_PRIMARY_DEVICES", None),
        ("ASHA_APP_SECONDARY_DEVICES", None),
        ("ASHA_APP_SESSION_DEVICES_PRIMARY_DEVICES", None),
        ("ASHA_APP_SESSION_DEVICES_SECONDARY_DEVICES", None),
        ("ASHA_GTK_ENABLED", None),
    ]);
    let mut cli = HashMap::new();
    cli.insert(
        "lock_dir".to_owned(),
        serde_json::json!(root.path().join("locks").to_string_lossy()),
    );
    let app = match Application::bootstrap(&cli) {
        Ok(app) => app,
        Err(asha_app::BootstrapFailure::Config(code, msg)) => {
            panic!("bootstrap config error {code}: {msg}")
        }
        Err(asha_app::BootstrapFailure::Startup(msg)) => panic!("bootstrap startup: {msg}"),
    };
    let runner = Arc::clone(&app);
    let join = std::thread::spawn(move || runner.run());
    assert!(
        wait_until(10_000, || app.manager().is_some()),
        "manager started"
    );
    assert!(
        wait_until(10_000, || app.setup_model().discovery_owned),
        "initial autostart discovery owned: {:?}",
        app.setup_model()
    );
    app.setup_stop_discovery();
    assert!(
        wait_until(10_000, || {
            !app.setup_model().discovery_owned && !app.setup_model().discovery_requested
        }),
        "Stop Discovery releases discovery: {:?}",
        app.setup_model()
    );
    app.setup_start_discovery();
    assert!(
        wait_until(10_000, || app.setup_model().discovery_owned),
        "Start Discovery reacquires: {:?}",
        app.setup_model()
    );
    app.setup_retry_discovery();
    assert!(
        wait_until(10_000, || {
            app.setup_model().discovery_requested && app.setup_model().discovery_owned
        }),
        "Retry Discovery restarts the single session: {:?}",
        app.setup_model()
    );
    app.setup_diagnostics();
    assert!(
        wait_until(15_000, || {
            app.setup_model()
                .diagnostics_text
                .as_deref()
                .is_some_and(|t| t.contains("ASHA diagnostics"))
        }),
        "Diagnostics action collects the real report: {:?}",
        app.setup_model()
    );
    app.request_quit();
    assert!(matches!(
        join.join().expect("run joined"),
        RunOutcome::Success
    ));
}

fn asha_device_props(bus: &MockBus, path: &str, mac: &str, name: &str, right: bool, seed: bool) {
    let _ = name;
    bus.add_asha_characteristics(path);
    bus.set_service_data(
        path,
        "fdf0",
        &[1, if right { 0x03 } else { 0x02 }, 0x2D, 0x2C, 0x2B, 0x2A],
    );
    bus.set_property(path, "org.bluez.Device1", "ServicesResolved", ov(true));
    if seed {
        let ro_uuid = "6333651e-c481-4a3e-9169-7c902aad37bb";
        bus.seed_read(
            mac,
            ro_uuid,
            asha_ro_props(right, true, 0x0000_0000_2A2B_2C2D),
        );
    }
}

fn boot_first_run_with_delay(
    root: &std::path::Path,
    bus: &MockBus,
    initial_delay: &str,
) -> (
    Arc<Application>,
    std::thread::JoinHandle<RunOutcome>,
    std::path::PathBuf,
    EnvGuard,
) {
    let home = root.join("home");
    let home_str = home.to_str().unwrap();
    let bus_addr = bus.address.clone();
    let _env = EnvGuard::set(&[
        ("HOME", Some(home_str)),
        ("ASHA_DBUS_ADDRESS", Some(bus_addr.as_str())),
        ("ASHA_MANUAL_PAIR_INITIAL_DELAY", Some(initial_delay)),
        ("ASHA_AUDIO_ENABLED", Some("false")),
        ("ASHA_APP_CONFIG_PATH", None),
        ("ASHA_APP_PRIMARY_DEVICES", None),
        ("ASHA_APP_SECONDARY_DEVICES", None),
        ("ASHA_APP_SESSION_DEVICES_PRIMARY_DEVICES", None),
        ("ASHA_APP_SESSION_DEVICES_SECONDARY_DEVICES", None),
        ("ASHA_GTK_ENABLED", None),
    ]);
    let mut cli = HashMap::new();
    cli.insert(
        "lock_dir".to_owned(),
        serde_json::json!(root.join("locks").to_string_lossy()),
    );
    cli.insert(
        "asha_target_dir".to_owned(),
        serde_json::json!(format!("{}/target/release", env!("CARGO_MANIFEST_DIR"))),
    );
    let app = match Application::bootstrap(&cli) {
        Ok(app) => app,
        Err(asha_app::BootstrapFailure::Config(code, msg)) => {
            panic!("bootstrap config error {code}: {msg}")
        }
        Err(asha_app::BootstrapFailure::Startup(msg)) => panic!("bootstrap startup: {msg}"),
    };
    let config_path = std::path::PathBuf::from(&app.config.config_path);
    let runner = Arc::clone(&app);
    let join = std::thread::spawn(move || runner.run());
    (app, join, config_path, _env)
}

fn boot_first_run(
    root: &std::path::Path,
    bus: &MockBus,
) -> (
    Arc<Application>,
    std::thread::JoinHandle<RunOutcome>,
    std::path::PathBuf,
    EnvGuard,
) {
    boot_first_run_with_delay(root, bus, "0")
}

#[test]
fn partial_pairing_failure_saves_only_verified_selection_and_retry_never_repeats_pair() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_partial_")
        .tempdir()
        .unwrap();
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let left_mac = "AA:00:00:00:00:01";
    let right_mac = "AA:00:00:00:00:02";
    let left_path = bus.add_device(left_mac, "LeftAid", false);
    let right_path = bus.add_device(right_mac, "RightAid", false);
    asha_device_props(&bus, &left_path, left_mac, "LeftAid", false, true);
    // Right pairs/connects but has NO valid GATT identity payload yet:
    // it must NOT be considered verified or saved.
    asha_device_props(&bus, &right_path, right_mac, "RightAid", true, false);
    let (app, join, config_path, _env) = boot_first_run(root.path(), &bus);
    assert!(wait_until(15_000, || {
        let model = app.setup_model();
        model.candidates.len() == 2 && model.visible && !model.configured
    }));
    app.setup_set_role(left_mac, SetupRole::Left);
    app.setup_set_role(right_mac, SetupRole::Right);
    app.setup_review_save();
    app.setup_confirm_save();
    assert!(
        wait_until(20_000, || {
            let model = app.setup_model();
            model.status_message.as_deref().is_some_and(|s| {
                s.contains("Saved 1 of 2")
                    && s.contains("RightAid")
                    && s.to_ascii_lowercase().contains("failed")
            })
        }),
        "partial status reported accurately: {:?}",
        app.setup_model()
    );
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([left_mac])
    );
    assert_eq!(
        doc["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
        serde_json::json!([])
    );
    // Both devices got exactly one Pair; the right one failed GATT
    // identity verification after pairing.
    for path in [&left_path, &right_path] {
        assert_eq!(
            bus.calls()
                .iter()
                .filter(|(p, m)| p == path && m == "Pair")
                .count(),
            1,
            "one Pair per selected aid on the first attempt: {:?}",
            bus.calls()
        );
    }
    // Seed the missing identity, then retry: the already-successful
    // left aid must NOT be paired again; only the right is re-verified
    // and both are committed.
    let ro_uuid = "6333651e-c481-4a3e-9169-7c902aad37bb";
    bus.seed_read(
        right_mac,
        ro_uuid,
        asha_ro_props(true, true, 0x0000_0000_2A2B_2C2D),
    );
    app.setup_review_save();
    app.setup_confirm_save();
    assert!(
        wait_until(20_000, || {
            let Ok(raw) = std::fs::read_to_string(&config_path) else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
                return false;
            };
            doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"] == serde_json::json!([left_mac])
                && doc["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"]
                    == serde_json::json!([right_mac])
        }),
        "retry commits both verified devices: model={:?} calls={:?}",
        app.setup_model(),
        bus.calls()
    );
    for path in [&left_path, &right_path] {
        assert_eq!(
            bus.calls()
                .iter()
                .filter(|(p, m)| p == path && m == "Pair")
                .count(),
            1,
            "retry never duplicates Pair for already-successful devices: {:?}",
            bus.calls()
        );
    }
    app.request_quit();
    assert!(matches!(join.join().unwrap(), RunOutcome::Success));
}

#[test]
fn failed_config_write_never_claims_saved_and_retry_saves_without_pairing_again() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_savefail_")
        .tempdir()
        .unwrap();
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let mac = "AA:00:00:00:00:01";
    let path = bus.add_device(mac, "LeftAid", false);
    asha_device_props(&bus, &path, mac, "LeftAid", false, true);
    let (app, join, config_path, _env) = boot_first_run(root.path(), &bus);
    assert!(wait_until(15_000, || {
        let model = app.setup_model();
        model.candidates.len() == 1 && model.visible && !model.configured
    }));
    app.setup_set_role(mac, SetupRole::Monaural);
    app.setup_review_save();
    // Corrupt the config after bootstrap: the save must fail and the
    // UI must NOT claim saved (nor close the setup view).
    std::fs::write(&config_path, "not json at all").unwrap();
    app.setup_confirm_save();
    assert!(
        wait_until(20_000, || {
            let model = app.setup_model();
            model
                .status_message
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains("not saved") && model.visible)
        }),
        "failed config write reported as NOT saved: {:?}",
        app.setup_model()
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "not json at all"
    );
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &path && m == "Pair")
            .count(),
        1
    );
    // Fix the config, retry: no duplicate Pair, config committed.
    std::fs::write(&config_path, "{}").unwrap();
    app.setup_review_save();
    app.setup_confirm_save();
    assert!(
        wait_until(20_000, || {
            let Ok(raw) = std::fs::read_to_string(&config_path) else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
                return false;
            };
            doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"] == serde_json::json!([mac])
        }),
        "retry saves after config repaired: model={:?}",
        app.setup_model()
    );
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &path && m == "Pair")
            .count(),
        1,
        "retry after failed save must not pair again: {:?}",
        bus.calls()
    );
    app.request_quit();
    assert!(matches!(join.join().unwrap(), RunOutcome::Success));
}

#[test]
fn setup_discovery_actions_are_serialized_and_adapter_loss_restore_is_clean() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_discovery_")
        .tempdir()
        .unwrap();
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let (app, join, _config, _env) = boot_first_run(root.path(), &bus);
    assert!(wait_until(15_000, || {
        app.manager().is_some() && app.setup_model().discovery_owned
    }));
    let start_count = |bus: &MockBus| {
        bus.calls()
            .iter()
            .filter(|(_, method)| method == "StartDiscovery")
            .count()
    };
    let initial_starts = start_count(&bus);
    for _ in 0..5 {
        app.setup_start_discovery();
    }
    app.setup_stop_discovery();
    app.setup_start_discovery();
    assert!(
        wait_until(15_000, || {
            let model = app.setup_model();
            model.discovery_requested
                && model.discovery_owned
                && model.status_message.is_none()
                && start_count(&bus) == initial_starts + 1
        }),
        "serialized Start/Stop/Start final state: model={:?} calls={:?}",
        app.setup_model(),
        bus.calls()
    );
    assert_eq!(
        start_count(&bus),
        initial_starts + 1,
        "repeated Start must not open duplicate discovery sessions: {:?}",
        bus.calls()
    );
    bus.remove_adapter();
    assert!(
        wait_until(15_000, || {
            let model = app.setup_model();
            !model.adapter_available && !model.discovery_owned
        }),
        "adapter loss observed: {:?}",
        app.setup_model()
    );
    bus.restore_adapter();
    assert!(
        wait_until(15_000, || {
            let model = app.setup_model();
            model.adapter_available && model.discovery_owned && model.discovery_requested
        }),
        "adapter restore reacquires discovery: {:?}",
        app.setup_model()
    );
    let started = std::time::Instant::now();
    app.request_quit();
    assert!(matches!(join.join().unwrap(), RunOutcome::Success));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "shutdown during discovery is bounded: {:?}",
        started.elapsed()
    );
    assert!(!adapter.lock().unwrap().discovering, "discovery released");
    assert!(bus.agent_registrations().is_empty());
    assert!(bus.gatt_registrations().is_empty());
}

#[test]
fn slow_pairing_does_not_block_actions_and_shutdown_cancels_and_joins_cleanly() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_slowpair_")
        .tempdir()
        .unwrap();
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let mac = "AA:00:00:00:00:01";
    let path = bus.add_device(mac, "LeftAid", false);
    asha_device_props(&bus, &path, mac, "LeftAid", false, true);
    let (app, join, config_path, _env) = boot_first_run_with_delay(root.path(), &bus, "30");
    assert!(wait_until(15_000, || {
        app.setup_model().candidates.len() == 1 && app.setup_model().visible
    }));
    app.setup_set_role(mac, SetupRole::Monaural);
    app.setup_review_save();
    let started = std::time::Instant::now();
    app.setup_confirm_save();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "confirm action must return without waiting on the slow pairing worker: {:?}",
        started.elapsed()
    );
    assert!(app.setup_model().busy, "pairing phase visible as busy");
    assert!(
        wait_until(10_000, || {
            app.setup_device_outcome_lines()
                .iter()
                .any(|(m, line)| m == mac && line.contains("pairing in progress"))
        }),
        "the worker is running in the slow initial delay: {:?}",
        app.setup_device_outcome_lines()
    );
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &path && m == "Pair")
            .count(),
        0,
        "no Pair submission happened yet"
    );
    let shutdown_started = std::time::Instant::now();
    app.request_quit();
    assert!(matches!(join.join().unwrap(), RunOutcome::Success));
    assert!(
        shutdown_started.elapsed() < Duration::from_secs(5),
        "shutdown cancels the delayed pairing wait and joins the worker promptly: {:?}",
        shutdown_started.elapsed()
    );
    assert!(!adapter.lock().unwrap().discovering);
    assert!(bus.agent_registrations().is_empty());
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &path && m == "Pair")
            .count(),
        0,
        "cancellation prevented any Pair submission"
    );
    let cfg = std::fs::read_to_string(&config_path).unwrap();
    let doc: Value = serde_json::from_str(&cfg).unwrap();
    assert_eq!(
        doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([])
    );
}

#[test]
fn shutdown_during_a_hung_pair_reply_is_prompt_and_clean() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_hungpair_")
        .tempdir()
        .unwrap();
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let mac = "AA:00:00:00:00:01";
    let path = bus.add_device(mac, "LeftAid", false);
    asha_device_props(&bus, &path, mac, "LeftAid", false, true);
    let (app, join, config_path, _env) = boot_first_run(root.path(), &bus);
    assert!(wait_until(15_000, || {
        app.setup_model().candidates.len() == 1 && app.setup_model().visible
    }));
    app.setup_set_role(mac, SetupRole::Monaural);
    app.setup_review_save();
    // The Pair method never replies (a hung BlueZ call): shutdown must
    // interrupt the bounded reply wait and join the worker promptly
    // instead of blocking out the 60 s wire timeout.
    bus.state
        .lock()
        .unwrap()
        .pair_behavior
        .insert(path.clone(), MethodBehavior::Hang);
    app.setup_confirm_save();
    assert!(
        wait_until(10_000, || {
            bus.calls()
                .iter()
                .any(|(p, method)| p == &path && method == "Pair")
        }),
        "Pair submission in flight: {:?}",
        bus.calls()
    );
    let started = std::time::Instant::now();
    app.request_quit();
    assert!(matches!(join.join().unwrap(), RunOutcome::Success));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown must not wait out the hung Pair timeout: {:?}",
        started.elapsed()
    );
    assert!(!adapter.lock().unwrap().discovering);
    assert!(bus.agent_registrations().is_empty());
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
        serde_json::json!([])
    );
}

#[test]
fn rotated_mac_at_restart_is_adopted_by_verified_known_identity() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::Builder::new()
        .prefix("first_run_rotated_")
        .tempdir()
        .unwrap();
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let old_mac = "AA:00:00:00:00:01";
    let new_mac = "BB:00:00:00:00:02";
    let config_dir = root.path().join("home/.config/asha_manager");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.json"),
        serde_json::json!({
            "APP": {"SESSION": {"DEVICES": {
                "PRIMARY_DEVICES": [old_mac],
                "SECONDARY_DEVICES": []
            }}}
        })
        .to_string(),
    )
    .unwrap();
    // The GATT-verified identity was recorded at the OLD address; the
    // device now advertises the same ASHA identity at a NEW address.
    std::fs::write(
        config_dir.join("known_hearing_aids.json"),
        serde_json::json!({
            "version": 1,
            "aids": [{
                "hi_sync_id": 0x0000_0000_2A2B_2C2Du64,
                "side": "Left",
                "binaural": true,
                "codecs": 2,
                "last_mac": old_mac
            }]
        })
        .to_string(),
    )
    .unwrap();
    let path = bus.add_device(new_mac, "LeftAid", false);
    bus.add_asha_characteristics(&path);
    bus.set_service_data(&path, "fdf0", &[1, 0x02, 0x2D, 0x2C, 0x2B, 0x2A]);
    let (app, join, _config, _env) = boot_first_run(root.path(), &bus);
    // The rotated transport address is classified as the configured
    // primary (matched through the GATT-verified (hi_sync_id, side)
    // identity — never by advert prefix or name alone) and dispatched.
    assert!(
        wait_until(15_000, || {
            bus.calls()
                .iter()
                .any(|(p, method)| p == &path && method == "Connect")
        }),
        "rotated address adopted and connected: calls={:?} model={:?}",
        bus.calls(),
        app.setup_model()
    );
    app.request_quit();
    assert!(matches!(join.join().unwrap(), RunOutcome::Success));
}
