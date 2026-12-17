// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Coordinator policy and lifecycle tests.

use super::*;
use crate::app::device_lifecycle::{AshaIdentity, Side};
use crate::app::known_aids::KnownAidsStore;
use crate::app::known_aids_resolver::KnownAidResolver;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;

struct Deps {
    connects: AtomicUsize,
    volume_writes: StdMutex<Vec<(String, u8)>>,
    sink_starts: AtomicUsize,
    sink_stops: AtomicUsize,
    combiner: AtomicBool,
    combiner_stops: AtomicUsize,
    restarts: AtomicUsize,
    shutdowns: AtomicUsize,
    secondary_reconnect_calls: StdMutex<Vec<(String, String)>>,
    /// Test lever: make `connect` fail (the failure decision point).
    connect_ok: AtomicBool,
    /// Test lever: the next `take_terminal_not_available` consumes
    /// A terminal classification.
    terminal_next: AtomicBool,
    remove_on_timeout_calls: StdMutex<Vec<String>>,
}

impl Deps {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            connects: AtomicUsize::new(0),
            volume_writes: StdMutex::new(Vec::new()),
            sink_starts: AtomicUsize::new(0),
            sink_stops: AtomicUsize::new(0),
            combiner: AtomicBool::new(false),
            combiner_stops: AtomicUsize::new(0),
            restarts: AtomicUsize::new(0),
            shutdowns: AtomicUsize::new(0),
            secondary_reconnect_calls: StdMutex::new(Vec::new()),
            connect_ok: AtomicBool::new(true),
            terminal_next: AtomicBool::new(false),
            remove_on_timeout_calls: StdMutex::new(Vec::new()),
        })
    }
}

impl CoordinatorDeps for Deps {
    fn connect(&self, _mac: &str) -> bool {
        self.connects.fetch_add(1, Ordering::Relaxed);
        self.connect_ok.load(Ordering::Relaxed)
    }
    fn take_terminal_not_available(&self, _mac: &str) -> bool {
        self.terminal_next.swap(false, Ordering::Relaxed)
    }
    fn remove_on_timeout_if_enabled(&self, mac: &str) {
        self.remove_on_timeout_calls
            .lock()
            .unwrap()
            .push(mac.to_string());
    }
    fn set_trusted(&self, _mac: &str) -> bool {
        true
    }
    fn write_volume(&self, mac: &str, _uuid: &str, byte: u8) -> bool {
        self.volume_writes
            .lock()
            .unwrap()
            .push((mac.to_string(), byte));
        true
    }
    fn start_sink(&self, _mac: &str) -> bool {
        self.sink_starts.fetch_add(1, Ordering::Relaxed);
        true
    }
    fn stop_sink(&self) -> bool {
        self.sink_stops.fetch_add(1, Ordering::Relaxed);
        true
    }
    fn combiner_running(&self) -> bool {
        self.combiner.load(Ordering::Relaxed)
    }
    fn combiner_start(&self) -> bool {
        self.combiner.store(true, Ordering::Relaxed);
        true
    }
    fn combiner_stop(&self) -> bool {
        self.combiner_stops.fetch_add(1, Ordering::Relaxed);
        self.combiner.store(false, Ordering::Relaxed);
        true
    }
    fn request_restart(&self, _reason: &str) {
        self.restarts.fetch_add(1, Ordering::Relaxed);
    }
    fn request_shutdown(&self, _reason: &str) {
        self.shutdowns.fetch_add(1, Ordering::Relaxed);
    }
    fn start_secondary_reconnect(&self, mac: &str, name: &str) -> bool {
        self.secondary_reconnect_calls
            .lock()
            .unwrap()
            .push((mac.to_string(), name.to_string()));
        true
    }
    fn log(&self, _level: u8, _message: &str) {}
}

fn policy() -> Policy {
    Policy {
        audio_start_min_primary: 1,
        audio_start_min_secondary: 1,
        secondary_single_device_mode: true,
        secondary_single_device_max: 1,
        per_device_volume: true,
        volume_base: 16,
        clean_state: false,
        reset_on_failure: false,
        // The registered default DFU pattern (a DFU-mode device name
        // Is filtered exactly as in production).
        dfu_filter: regex::Regex::new(r"(?i)\bDFU\b").ok(),
        primary_devices: vec!["Left Aid".into()],
        secondary_devices: vec!["Right Aid".into()],
        blacklist: vec![],
        primary_only: false,
        secondary_only: false,
        max_devices: 2,
        secondary_max_connections: 0,
        auto_connect: true,
        poll_devices_enabled: true,
        loudness: true,
        volume_value: "0xff".into(),
        volume_sec_value: "0x80".into(),
        volume_uuid: "00e4ca9e-ab14-41e4-8823-f9e70c7e91df".into(),
        volume_sec_uuid: "00e4ca9e-ab14-41e4-8823-f9e70c7e91df".into(),
        gatt_allow: true,
        reconnect: false,
        secondary_reconnect: true,
        primary_reconnect: false,
    }
}

#[test]
fn policy_reads_poll_devices_enabled_from_a_file_config() {
    let file: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(r#"{"APP": {"POLL_DEVICES_ENABLED": false}}"#).unwrap();
    let resolver = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(None, None, Some(file), None).unwrap(),
    );
    assert!(!Policy::from_resolver(&resolver).poll_devices_enabled);
    // The registered default (true) keeps automatic discovery on.
    let default = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(None, None, None, None).unwrap(),
    );
    assert!(Policy::from_resolver(&default).poll_devices_enabled);
    //... and the autostart gate follows the same key.
    assert!(!manager_settings(&resolver, true).autostart_discovery);
    assert!(manager_settings(&default, true).autostart_discovery);
}
#[test]
fn policy_reads_loudness_from_a_file_config() {
    let file: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
        r#"{"APP": {"PRIMARY_DEVICES": ["LeftAid"], "LOUDNESS": true}, "GATT": {"VOLUME_VALUE": "0xd8"}}"#,
    )
    .unwrap();
    let resolver = asha_config::resolver::ConfigResolver::new(
        asha_config::loader::ConfigLoader::new(None, None, Some(file), None).unwrap(),
    );
    let p = Policy::from_resolver(&resolver);
    assert!(
        p.loudness,
        "loudness must read the file's APP.LOUDNESS=true"
    );
    assert_eq!(p.volume_value, "0xd8");
}

#[test]
fn name_matching_is_the_python_substring_semantics() {
    // `Connector._filter_device` —
    // `any(p in name for p in primary_devices)`: a CASE-SENSITIVE
    // SUBSTRING match, so a configured "Left Aid" matches
    // "Left Aid (DFU)" or "My Left Aid 2" (the old Rust code used
    // Case-insensitive exact equality; finding).
    let p = policy();
    assert_eq!(p.classify("Left Aid"), Some(DeviceKind::Primary));
    assert_eq!(p.classify("Left Aid (DFU)"), Some(DeviceKind::Primary));
    assert_eq!(p.classify("My Left Aid 2"), Some(DeviceKind::Primary));
    assert_eq!(p.classify("Right Aid"), Some(DeviceKind::Secondary));
    assert_eq!(
        p.classify("Right Aid (backup)"),
        Some(DeviceKind::Secondary)
    );
    // Case-sensitive like the Python `in` operator.
    assert_eq!(p.classify("left aid"), None);
    assert_eq!(p.classify("Other Device"), None);
}

#[test]
fn dfu_mode_devices_are_filtered_before_any_connect() {
    // The legacy connector's DFU gate (APP.FILTER_DFU +
    // REGEX.DFU_PATTERN, default on): a DFU-mode hearing aid is
    // Rejected by name before any connect attempt.
    let p = policy();
    let mut connected = HashMap::new();
    let action = p.admit(
        &DeviceKind::Primary,
        "Left Aid DFU",
        "AA:BB:CC:DD:EE:01",
        &connected,
    );
    assert!(
        matches!(action, Action::SkipPolicy),
        "DFU name rejected: {action:?}"
    );
    connected.clear();
    let action = p.admit(
        &DeviceKind::Primary,
        "Left Aid",
        "AA:BB:CC:DD:EE:01",
        &connected,
    );
    assert!(
        matches!(action, Action::Connect),
        "normal names connect: {action:?}"
    );
}

#[test]
fn primary_ready_connects_applies_volume_starts_sink() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    let decisions = c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: "/org/bluez/hci0/dev_AA".into(),
    });
    assert!(decisions
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
    assert_eq!(deps.volume_writes.lock().unwrap().len(), 1);
    assert_eq!(deps.sink_starts.load(Ordering::Relaxed), 1);
    // No secondary yet: no combiner
    assert!(!deps.combiner.load(Ordering::Relaxed));
}

#[test]
fn post_connect_write_reasserts_the_last_applied_volume() {
    //: the user's most recent volume choice (a GUI manual
    // Write or an earlier post-connect write) must survive a
    // Reconnect; the static GATT.VOLUME_VALUE / VOLUME_SEC_VALUE
    // Are only the no-history fallback.
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    // The session seed (the configured ASHA.SINK_VOLUME):
    // -24 = 0xE8, applied at the first connect.
    c.seed_volume(Some(-24));
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    let decisions = c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: "/org/bluez/hci0/dev_AA".into(),
    });
    assert_eq!(deps.volume_writes.lock().unwrap().last().unwrap().1, 0xE8);
    assert!(decisions
        .iter()
        .any(|d| matches!(d, Decision::VolumeApplied { byte: 0xE8, .. })));

    // The user picks a new volume (0xD8 = -40): a device
    // Connecting afterwards gets the NEW value, not the static
    // Per-kind value (0x80 for a secondary).
    c.note_applied_volume(0xD8);
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: "/org/bluez/hci0/dev_BB".into(),
    });
    assert_eq!(deps.volume_writes.lock().unwrap().last().unwrap().1, 0xD8);

    // No history at all: the static per-kind fallback stands
    // (0xff — policy's GATT.VOLUME_VALUE).
    let deps2 = Deps::new();
    let c2 = Coordinator::new(
        policy(),
        Arc::clone(&deps2) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c2.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c2.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: "/org/bluez/hci0/dev_AA".into(),
    });
    assert_eq!(deps2.volume_writes.lock().unwrap().last().unwrap().1, 0xff);
}

#[test]
fn both_sides_connected_starts_combiner() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: mac.into(),
            alias: alias.into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: mac.into(),
            path: format!("/org/bluez/hci0/dev_{mac}"),
        });
    }
    assert!(deps.combiner.load(Ordering::Relaxed));
    // Secondary disconnect stops the combiner
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
    assert!(!deps.combiner.load(Ordering::Relaxed));
}

#[test]
fn primary_disconnect_without_reconnect_keeps_the_session_running() {
    // With APP.RECONNECT disabled the Python manager
    // Continues after a primary loss — no shutdown, no restart (the
    // Previous Rust code requested shutdown; finding).
    let deps = Deps::new();
    let mut p = policy();
    p.reconnect = false;
    let c = Coordinator::new(
        p,
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: String::new(),
    });
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
    assert_eq!(deps.shutdowns.load(Ordering::Relaxed), 0);
    assert_eq!(deps.restarts.load(Ordering::Relaxed), 0);
    // Stage D, default OFF: a primary loss keeps the historical
    // path (no worker dispatch; the restart policy decides).
    assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
}

#[test]
fn primary_disconnect_with_primary_reconnect_enabled_dispatches_the_shared_engine() {
    // RECONN.PRIMARY_ENABLED ON (the explicit opt-in): the same
    // engine owns primary recovery — worker dispatched, and the
    // restart path still runs per APP.RECONNECT.
    let deps = Deps::new();
    let mut p = policy();
    p.reconnect = false;
    p.primary_reconnect = true;
    let c = Coordinator::new(
        p,
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: String::new(),
    });
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
    let calls = deps.secondary_reconnect_calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        1,
        "the shared engine is dispatched for the primary"
    );
    assert_eq!(calls[0].0, "AA");
    assert_eq!(deps.restarts.load(Ordering::Relaxed), 0);
}

#[test]
fn primary_disconnect_with_combiner_stops_it_when_a_side_empties() {
    // Manager.py:872-876: the combiner stops when primary_count==0
    // OR secondary_count==0 — and is never started on disconnect.
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    // Both sides connected, combiner running (the connect flow).
    for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: mac.into(),
            alias: alias.into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: mac.into(),
            path: String::new(),
        });
    }
    assert!(deps.combiner.load(Ordering::Relaxed));
    // Primary loss empties the primary side: combiner stops.
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
    assert!(!deps.combiner.load(Ordering::Relaxed));
    assert_eq!(deps.shutdowns.load(Ordering::Relaxed), 0);
}

#[test]
fn secondary_loss_dispatches_the_reconnect_worker_once() {
    // Manager.py:889-894: RECONN.SECONDARY_ENABLED (the registered
    // Default) dispatches the reconnect worker with (mac, name).
    // A repeated disconnect event for the same device does not
    // Double-dispatch (the device is already disconnected).
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
    assert_eq!(
        *deps.secondary_reconnect_calls.lock().unwrap(),
        vec![("BB".to_string(), "Right Aid".to_string())]
    );
}

struct OkRemovalBackend;

impl crate::app::removal_policy::RemovalBackend for OkRemovalBackend {
    fn remove(&self, _mac: &str) -> bool {
        true
    }
}

struct FailingRemovalBackend;

impl crate::app::removal_policy::RemovalBackend for FailingRemovalBackend {
    fn remove(&self, _mac: &str) -> bool {
        false
    }
}

#[test]
fn intentional_removal_suppresses_reconnect_and_dispatch() {
    // Manager.py:892-897 + connector.py:1541-1543: a policy-removed
    // Secondary is not reconnected, and its rediscovery is refused
    // By the dispatch gate (no reconnect/pair/remove loop).
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let removal = crate::app::removal_policy::RemovalPolicy::new(
        crate::app::removal_policy::RemovalSettings {
            on_unexpected_disconnect: true,
            ..Default::default()
        },
        Arc::new(OkRemovalBackend),
        Logger::new("REMOVAL"),
    );
    let _ = c.removal.set(removal);
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    //  One more than the pre-fix count: the Python-scanner
    // Dispatch at ADDED time now fires a guarded connect attempt
    // (the readiness path keeps its verify-connect and tail).
    assert_eq!(deps.connects.load(Ordering::Relaxed), 2);
    // The unexpected loss: the policy removes the device (register)
    // And the secondary reconnect is SUPPRESSED.
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
    assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
    assert!(c
        .removal
        .get()
        .is_some_and(|r| r.is_intentionally_removed("BB")));
    // Rediscovery (a reordered/duplicate Added+Ready): the dispatch
    // Gate refuses — no second connect attempt.
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    //  One more than the pre-fix count: the Python-scanner
    // Dispatch at ADDED time now fires a guarded connect attempt
    // (the readiness path keeps its verify-connect and tail).
    assert_eq!(deps.connects.load(Ordering::Relaxed), 2);
}

#[test]
fn removal_backend_failure_preserves_the_normal_reconnect() {
    // A failed removal never changes the existing flow: the device
    // Stays registered as NOT removed, so the reconnect dispatches
    // Normally (removal_policy.py's failure contract).
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let removal = crate::app::removal_policy::RemovalPolicy::new(
        crate::app::removal_policy::RemovalSettings {
            on_unexpected_disconnect: true,
            ..Default::default()
        },
        Arc::new(FailingRemovalBackend),
        Logger::new("REMOVAL"),
    );
    let _ = c.removal.set(removal);
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
    assert_eq!(
        *deps.secondary_reconnect_calls.lock().unwrap(),
        vec![("BB".to_string(), "Right Aid".to_string())]
    );
}

#[test]
fn permanent_failure_routes_to_on_connect_failure_and_blocks_rediscovery() {
    // Connector.py:418-423: the CONSUMED terminal classification
    // Routes the failure decision point to ON_CONNECT_FAILURE (not
    // ON_RETRY_EXHAUSTED); the intentional-removal register then
    // Refuses the device's rediscovery (no reconnect/pair/remove
    // Loop), and APP.REMOVE_ON_TIMEOUT's direct hook ran first.
    let deps = Deps::new();
    deps.connect_ok.store(false, Ordering::Relaxed);
    deps.terminal_next.store(true, Ordering::Relaxed);
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let removal = crate::app::removal_policy::RemovalPolicy::new(
        crate::app::removal_policy::RemovalSettings {
            on_connect_failure: true,
            ..Default::default()
        },
        Arc::new(OkRemovalBackend),
        Logger::new("REMOVAL"),
    );
    let _ = c.removal.set(removal);
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
    // The direct removal hook ran (connector.py:406-407) BEFORE the
    // Policy call.
    assert_eq!(
        *deps.remove_on_timeout_calls.lock().unwrap(),
        vec!["BB".to_string()]
    );
    // The permanent classification was consumed at the decision
    // Point (one-shot).
    assert!(!deps.terminal_next.load(Ordering::Relaxed));
    // Registered as intentionally removed: rediscovery is refused.
    assert!(c
        .removal
        .get()
        .is_some_and(|r| r.is_intentionally_removed("BB")));
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    assert_eq!(
        deps.connects.load(Ordering::Relaxed),
        1,
        "the dispatch gate refuses the removed device"
    );
}

#[test]
fn transient_failure_never_reaches_the_permanent_policy() {
    // Connector.py:419-423: a TRANSIENT failure (no terminal
    // Classification) is never marked an intentional removal
    // Through the permanent path — only ON_RETRY_EXHAUSTED (off
    // Here) applies, so the device stays reconnectable.
    let deps = Deps::new();
    deps.connect_ok.store(false, Ordering::Relaxed);
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let removal = crate::app::removal_policy::RemovalPolicy::new(
        crate::app::removal_policy::RemovalSettings {
            on_connect_failure: true,
            ..Default::default()
        },
        Arc::new(OkRemovalBackend),
        Logger::new("REMOVAL"),
    );
    let _ = c.removal.set(removal);
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    assert!(
        !c.removal
            .get()
            .is_some_and(|r| r.is_intentionally_removed("BB")),
        "a transient failure is never an intentional removal"
    );
    // And the device remains dispatchable.
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "BB".into(),
        path: String::new(),
    });
    //  One more than the pre-fix count: the Python-scanner
    // Dispatch at ADDED time now fires a guarded connect attempt
    // (the readiness path keeps its verify-connect and tail).
    assert_eq!(deps.connects.load(Ordering::Relaxed), 3);
}

#[test]
fn primary_disconnect_with_reconnect_requests_restart() {
    let deps = Deps::new();
    let mut p = policy();
    p.reconnect = true;
    let c = Coordinator::new(
        p,
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: String::new(),
    });
    c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
    assert_eq!(deps.restarts.load(Ordering::Relaxed), 1);
}

#[test]
fn unclassified_and_blacklisted_devices_are_ignored() {
    let deps = Deps::new();
    let mut p = policy();
    p.blacklist = vec!["Left Aid".into()];
    let c = Coordinator::new(
        p,
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "CC".into(),
        alias: "Unknown".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "CC".into(),
        path: String::new(),
    });
    assert_eq!(deps.connects.load(Ordering::Relaxed), 0);
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: String::new(),
    });
    assert_eq!(deps.connects.load(Ordering::Relaxed), 0, "blacklisted");
}

#[test]
fn max_devices_limits_admission() {
    let deps = Deps::new();
    let mut p = policy();
    p.max_devices = 1;
    let c = Coordinator::new(
        p,
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: mac.into(),
            alias: alias.into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: mac.into(),
            path: String::new(),
        });
    }
    //  One more than the pre-fix count: the Python-scanner
    // Dispatch at ADDED time now fires a guarded connect attempt
    // (the readiness path keeps its verify-connect and tail).
    assert_eq!(deps.connects.load(Ordering::Relaxed), 2);
}

#[test]
fn sink_connected_false_line_triggers_disconnect_path() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: String::new(),
    });
    let out = c.on_sink_line(&SinkLine::Changed {
        mac: "AA".into(),
        key: "Connected".into(),
        value: "false".into(),
    });
    assert!(out
        .iter()
        .any(|d| matches!(d, Decision::Disconnected { .. })));
}

// ------------------------------------------------------------------
//: the Python scanner's dispatch at ADDED time
// (scanner.py::_maybe_dispatch): a newly tracked, classified,
// Not-yet-connected device gets ONE guarded connect attempt; an
// Already-connected sighting defers to the readiness adoption; a
// Known device never re-dispatches; unclassified never dispatch.
// ------------------------------------------------------------------

#[test]
fn added_time_dispatch_fires_once_for_new_devices() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let out = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    // One dispatch: ConnectAttempted is among the decisions.
    assert!(out
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { mac, .. } if mac == "AA")));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
    // Re-sighting (the monitor re-enumerates and re-emits Added for
    // Known devices): NO second dispatch.
    let out2 = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    assert!(!out2
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
}

#[test]
fn added_connected_device_skips_dispatch_adoption_via_ready() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    // The app-start-while-connected case: the Added sighting
    // Carries connected=true — dispatch is SKIPPED (the Python
    // Scanner's connection-state gate) and adoption happens at
    // Readiness.
    let out = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: true,
        rssi: 0,
        battery: None,
        advert: None,
    });
    assert!(!out
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 0);
    let ready = c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: String::new(),
    });
    assert!(ready
        .iter()
        .any(|d| matches!(d, Decision::Connected { .. })));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
}

#[test]
fn unclassified_and_secondary_added_devices_follow_policy() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    // Unclassified: never dispatched.
    let out = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "CC".into(),
        alias: "Unknown Gadget".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    assert!(!out
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 0);
    // A SECONDARY name match DOES dispatch at Added time (the
    // Python scanner's filter covered primary + secondary).
    let out2 = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "BB".into(),
        alias: "Right Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    assert!(out2
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { mac, .. } if mac == "BB")));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
}

#[test]
fn rotated_transport_address_adopts_configured_role_by_verified_identity_history() {
    let old_mac = "AA:00:00:00:00:01";
    let new_mac = "BB:00:00:00:00:02";
    let hi = 0x1122_3344_5566_7788u64;
    let store = Arc::new(KnownAidsStore::in_memory());
    // Verified once at the old address, then rotated and verified at
    // the new address (the store keeps the old MAC in transport
    // history; the canonical config still names the old MAC).
    store.remember(&AshaIdentity {
        mac: old_mac.to_owned(),
        side: Side::Left,
        hi_sync_id: hi,
        binaural: true,
        codecs: 2,
    });
    store.remember(&AshaIdentity {
        mac: new_mac.to_owned(),
        side: Side::Left,
        hi_sync_id: hi,
        binaural: true,
        codecs: 2,
    });
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::clone(&store))));
    let deps = Deps::new();
    let mut c = Coordinator::new(policy(), deps.clone(), Logger::new("TEST"));
    c.set_known_aids_resolver(resolver);
    c.set_configured_devices(vec![old_mac.to_owned()], vec![]);
    let decisions = c.on_event(&ManagerEvent::DeviceAdded {
        mac: new_mac.to_owned(),
        alias: "LeftAid".to_owned(),
        connected: false,
        rssi: -50,
        battery: None,
        advert: None,
    });
    assert!(
        decisions
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { mac, .. } if mac == new_mac)),
        "rotated MAC classified as the configured primary: {decisions:?}"
    );
    assert_eq!(
        c.devices()
            .into_iter()
            .find(|d| d.mac == new_mac)
            .map(|d| d.kind),
        Some(DeviceKind::Primary)
    );
}

#[test]
fn similar_names_are_distinct_and_name_substring_is_not_identity() {
    let mac = "AA:00:00:00:00:01";
    let store = Arc::new(KnownAidsStore::in_memory());
    store.remember(&AshaIdentity {
        mac: mac.to_owned(),
        side: Side::Left,
        hi_sync_id: 0x1122_3344_5566_7788,
        binaural: true,
        codecs: 2,
    });
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::clone(&store))));
    let deps = Deps::new();
    let mut c = Coordinator::new(policy(), deps, Logger::new("TEST"));
    c.set_known_aids_resolver(resolver);
    c.set_configured_devices(vec![mac.to_owned()], vec![]);
    // A DIFFERENT MAC with a very similar name is not the configured
    // device (the config entry is a MAC, never a name fragment here).
    let decisions = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "CC:00:00:00:00:99".to_owned(),
        alias: "LeftAid".to_owned(),
        connected: false,
        rssi: -50,
        battery: None,
        advert: None,
    });
    assert!(
        matches!(decisions.as_slice(), [Decision::NoOp { .. }]),
        "similar name at a different unverified MAC is not adopted: {decisions:?}"
    );
    // The exact configured/known MAC is classified.
    let decisions = c.on_event(&ManagerEvent::DeviceAdded {
        mac: mac.to_owned(),
        alias: "Renamed LeftAid".to_owned(),
        connected: false,
        rssi: -50,
        battery: None,
        advert: None,
    });
    assert!(decisions
        .iter()
        .any(|d| matches!(d, Decision::ConnectAttempted { mac: m, .. } if m == mac)));
}

// ---------------------------------------------------------------------
// Adapter power-off / power-on coordination (deterministic, pure policy)
// ---------------------------------------------------------------------

#[test]
fn streaming_power_off_cleans_sessions_once_and_never_starts_recovery_loops() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: mac.into(),
            alias: alias.into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: mac.into(),
            path: format!("/org/bluez/hci0/dev_{mac}"),
        });
    }
    assert!(
        deps.combiner.load(Ordering::Relaxed),
        "streaming topology up"
    );
    let connects_before = deps.connects.load(Ordering::Relaxed);
    let restarts_before = deps.restarts.load(Ordering::Relaxed);

    // Powered=false: sessions cleaned up once, no reconnect worker, no
    // partial restart/ASHA sink respawn churn.
    let decisions = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Off,
        powered: Some(false),
        power_state: Some("off".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 2,
    });
    assert!(decisions.iter().any(|d| matches!(d, Decision::SinkStop)));
    assert!(decisions
        .iter()
        .any(|d| matches!(d, Decision::CombinerStop)));
    assert_eq!(deps.sink_stops.load(Ordering::Relaxed), 1);
    assert_eq!(deps.combiner_stops.load(Ordering::Relaxed), 1);
    assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
    assert_eq!(deps.restarts.load(Ordering::Relaxed), restarts_before);
    assert_eq!(deps.connects.load(Ordering::Relaxed), connects_before);

    // Repeated adapter state events do not repeatedly stop/restart the
    // sink or dispatch recovery work.
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Disabling,
        powered: Some(false),
        power_state: Some("off-disabling".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 3,
    });
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Off,
        powered: Some(false),
        power_state: Some("off".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 4,
    });
    assert_eq!(deps.sink_stops.load(Ordering::Relaxed), 1);
    // DeviceDisconnected while the adapter is not READY is suppressed.
    let _ = c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
    assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
    assert_eq!(deps.restarts.load(Ordering::Relaxed), restarts_before);
}

#[test]
fn power_restore_resumes_pending_deferred_connects() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Off,
        powered: Some(false),
        power_state: Some("off".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 1,
    });
    let decisions = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    assert!(decisions
        .iter()
        .any(|d| matches!(d, Decision::NoOp { reason } if reason.contains("adapter not ready"))));
    assert_eq!(deps.connects.load(Ordering::Relaxed), 0);

    let decisions = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Ready,
        powered: Some(true),
        power_state: Some("on".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 2,
    });
    assert_eq!(
        deps.connects.load(Ordering::Relaxed),
        1,
        "deferred connect resumed on READY: {decisions:?}"
    );
}

#[test]
fn adapter_induced_removal_preserves_identity_and_does_not_loop() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: "/org/bluez/hci0/dev_AA".into(),
    });
    let restarts_before = deps.restarts.load(Ordering::Relaxed);
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Off,
        powered: Some(false),
        power_state: Some("off".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 2,
    });
    let _ = c.on_event(&ManagerEvent::DeviceRemoved { mac: "AA".into() });
    assert!(
        c.devices().iter().any(|d| d.mac == "AA"),
        "adapter-induced removal keeps the coordinator identity entry"
    );
    assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
    assert_eq!(deps.restarts.load(Ordering::Relaxed), restarts_before);

    // READY + re-export of the same identity resumes the normal connect
    // dispatch once (no duplicate loop, identity preserved).
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Ready,
        powered: Some(true),
        power_state: Some("on".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 3,
    });
    let connects_before = deps.connects.load(Ordering::Relaxed);
    let _ = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: -50,
        battery: None,
        advert: None,
    });
    assert_eq!(deps.connects.load(Ordering::Relaxed), connects_before + 1);
}

#[test]
fn repeated_adapter_cycles_cleanup_and_restart_sink_and_combiner_once_per_cycle() {
    let deps = Deps::new();
    let c = Coordinator::new(
        policy(),
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    let bring_up = || {
        for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
            c.on_event(&ManagerEvent::DeviceAdded {
                mac: mac.into(),
                alias: alias.into(),
                connected: false,
                rssi: 0,
                battery: None,
                advert: None,
            });
            c.on_event(&ManagerEvent::DeviceReady {
                mac: mac.into(),
                path: format!("/org/bluez/hci0/dev_{mac}"),
            });
        }
    };
    bring_up();
    assert_eq!(deps.sink_starts.load(Ordering::Relaxed), 1);
    assert!(deps.combiner.load(Ordering::Relaxed));
    assert_eq!(deps.sink_stops.load(Ordering::Relaxed), 0);
    assert_eq!(deps.combiner_stops.load(Ordering::Relaxed), 0);
    let restarts_before = deps.restarts.load(Ordering::Relaxed);

    for cycle in 0..3u64 {
        let reconnect_calls_before_off = deps.secondary_reconnect_calls.lock().unwrap().len();
        let off = c.on_event(&ManagerEvent::AdapterPowerChanged {
            state: asha_bluetooth::manager::AdapterPowerState::Off,
            powered: Some(false),
            power_state: Some("off".into()),
            available: true,
            adapter_path: Some("/org/bluez/hci0".into()),
            generation: 10 + cycle * 4,
        });
        assert_eq!(
            off.iter()
                .filter(|d| matches!(d, Decision::Disconnected { .. }))
                .count(),
            2
        );
        assert!(off.iter().any(|d| matches!(d, Decision::SinkStop)));
        assert!(off.iter().any(|d| matches!(d, Decision::CombinerStop)));
        assert_eq!(
            deps.sink_stops.load(Ordering::Relaxed),
            cycle as usize + 1,
            "sink stopped exactly once per OFF cycle"
        );
        assert_eq!(
            deps.combiner_stops.load(Ordering::Relaxed),
            cycle as usize + 1,
            "combiner stopped exactly once per OFF cycle"
        );
        assert_eq!(
            deps.sink_starts.load(Ordering::Relaxed),
            cycle as usize + 1,
            "no sink respawn while OFF"
        );
        assert_eq!(deps.restarts.load(Ordering::Relaxed), restarts_before);
        assert_eq!(
            deps.secondary_reconnect_calls.lock().unwrap().len(),
            reconnect_calls_before_off,
            "no reconnect worker dispatch while OFF"
        );

        // Repeated non-ready states in the same OFF period do not
        // re-stop sessions or dispatch recovery.
        let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
            state: asha_bluetooth::manager::AdapterPowerState::Disabling,
            powered: Some(false),
            power_state: Some("off-disabling".into()),
            available: true,
            adapter_path: Some("/org/bluez/hci0".into()),
            generation: 11 + cycle * 4,
        });
        let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
            state: asha_bluetooth::manager::AdapterPowerState::Off,
            powered: Some(false),
            power_state: Some("off".into()),
            available: true,
            adapter_path: Some("/org/bluez/hci0".into()),
            generation: 12 + cycle * 4,
        });
        assert_eq!(deps.sink_stops.load(Ordering::Relaxed), cycle as usize + 1);
        assert_eq!(
            deps.combiner_stops.load(Ordering::Relaxed),
            cycle as usize + 1
        );
        assert_eq!(
            deps.secondary_reconnect_calls.lock().unwrap().len(),
            reconnect_calls_before_off
        );

        let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
            state: asha_bluetooth::manager::AdapterPowerState::Ready,
            powered: Some(true),
            power_state: Some("on".into()),
            available: true,
            adapter_path: Some("/org/bluez/hci0".into()),
            generation: 13 + cycle * 4,
        });
        bring_up();
        assert_eq!(
            deps.sink_starts.load(Ordering::Relaxed),
            cycle as usize + 2,
            "sink start requested once on recovery for the primary"
        );
        assert!(deps.combiner.load(Ordering::Relaxed));
        assert_eq!(deps.sink_stops.load(Ordering::Relaxed), cycle as usize + 1);
        assert_eq!(
            deps.combiner_stops.load(Ordering::Relaxed),
            cycle as usize + 1
        );
        assert_eq!(deps.restarts.load(Ordering::Relaxed), restarts_before);
        let calls = deps.secondary_reconnect_calls.lock().unwrap().clone();
        assert_eq!(
            calls.iter().filter(|(mac, _)| mac == "BB").count(),
            cycle as usize + 1,
            "secondary reconnect worker re-armed once per READY"
        );
        assert!(
            calls.iter().all(|(mac, _)| mac != "AA"),
            "primary reconnect stays policy-gated (RECONN.PRIMARY_ENABLED=false)"
        );
    }
}

#[test]
fn adapter_power_cycle_rearms_reconnect_worker_for_device_kept_by_bluez() {
    let deps = Deps::new();
    let mut p = policy();
    p.primary_reconnect = true;
    let c = Coordinator::new(
        p,
        Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
        Logger::new("T"),
    );
    c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: 0,
        battery: None,
        advert: None,
    });
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: "/org/bluez/hci0/dev_AA".into(),
    });
    assert_eq!(deps.sink_starts.load(Ordering::Relaxed), 1);

    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Off,
        powered: Some(false),
        power_state: Some("off".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 2,
    });
    assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());

    // BlueZ normally keeps the paired Device1 object across power-off
    // (no DeviceRemoved). READY must re-arm the reconnect worker.
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Ready,
        powered: Some(true),
        power_state: Some("on".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 3,
    });
    let calls = deps.secondary_reconnect_calls.lock().unwrap().clone();
    assert_eq!(calls, vec![("AA".to_string(), "Left Aid".to_string())]);

    // Re-discovery / duplicate READY does not start a second worker.
    let _ = c.on_event(&ManagerEvent::DeviceAdded {
        mac: "AA".into(),
        alias: "Left Aid".into(),
        connected: false,
        rssi: -45,
        battery: None,
        advert: None,
    });
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Ready,
        powered: Some(true),
        power_state: Some("on".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 4,
    });
    assert_eq!(deps.secondary_reconnect_calls.lock().unwrap().len(), 1);

    // The worker reconnects; the next power cycle re-arms once again.
    c.on_event(&ManagerEvent::DeviceReady {
        mac: "AA".into(),
        path: "/org/bluez/hci0/dev_AA".into(),
    });
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Off,
        powered: Some(false),
        power_state: Some("off".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 5,
    });
    let _ = c.on_event(&ManagerEvent::AdapterPowerChanged {
        state: asha_bluetooth::manager::AdapterPowerState::Ready,
        powered: Some(true),
        power_state: Some("on".into()),
        available: true,
        adapter_path: Some("/org/bluez/hci0".into()),
        generation: 6,
    });
    assert_eq!(deps.secondary_reconnect_calls.lock().unwrap().len(), 2);
}
