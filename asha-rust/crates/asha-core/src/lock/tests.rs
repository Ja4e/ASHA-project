// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process-lock lifecycle and persistence tests.

use super::*;

fn manager(dir: &tempfile::TempDir) -> ProcessLockManager {
    ProcessLockManager::new(
        dir.path().join("process.lock"),
        dir.path().join("process.state"),
        LockConfig::default(),
    )
}

#[test]
fn acquire_release_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    assert!(!mgr.is_held());
    assert!(mgr.acquire());
    assert!(mgr.is_held());
    assert!(mgr.lock_path().exists());
    assert!(mgr.state_path().exists());
    let data: LockStateData =
        serde_json::from_str(&fs::read_to_string(mgr.state_path()).unwrap()).unwrap();
    assert_eq!(data.pid, std::process::id());
    assert_eq!(data.version, "3.0");
    assert_eq!(data.latencies["lat1"], 34);
    assert_eq!(data.latencies["lat2"], 0);
    mgr.release(true);
    assert!(!mgr.is_held());
    assert!(!mgr.lock_path().exists());
    assert!(!mgr.state_path().exists());
}

#[test]
fn second_manager_is_contended() {
    let dir = tempfile::tempdir().unwrap();
    let first = manager(&dir);
    assert!(first.acquire());
    let second = manager(&dir);
    assert!(!second.acquire());
    // (request_gui_reopen is not exercised here: the state file names
    // THIS process, and signalling our own pid would kill the test.)
    first.release(true);
    let third = manager(&dir);
    assert!(third.acquire());
    third.release(true);
}

#[test]
fn volumes_and_ids_persist_across_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let first = manager(&dir);
    assert!(first.acquire());
    first.set_volume("AA:BB", "0xC0");
    first.set_latencies(120, 90);
    first.add_loopback_id("42");
    first.add_module_id("7");
    first.add_module_id("7"); // idempotent
    assert_eq!(first.get_volume("AA:BB"), Some("0xC0".to_string()));
    first.release(false);
    assert!(!first.lock_path().exists());
    assert!(first.state_path().exists());

    let second = manager(&dir);
    assert!(second.acquire());
    assert_eq!(second.get_volume("AA:BB"), Some("0xC0".to_string()));
    let lats = second.get_latencies();
    assert_eq!(lats["lat1"], 120);
    assert_eq!(lats["lat2"], 90);
    second.remove_loopback_id("42");
    second.release(true);
}

#[test]
fn mark_restart_persists_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    assert!(mgr.acquire());
    mgr.mark_restart();
    let data: LockStateData =
        serde_json::from_str(&fs::read_to_string(mgr.state_path()).unwrap()).unwrap();
    assert_eq!(data.restarting, Some(true));
    assert!(data.restart_time.is_some());
    mgr.release(true);
}

#[test]
fn invalid_saved_latency_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("process.state");
    let bad = serde_json::json!({
        "pid": 999999, "version": "3.0",
        "latencies": {"lat1": 9999, "lat2": 12},
        "volumes": {"AA:BB": "0x01"}, "start_time": 0.0
    });
    fs::write(&state_path, serde_json::to_string(&bad).unwrap()).unwrap();
    let mgr = manager(&dir);
    assert!(mgr.acquire());
    let lats = mgr.get_latencies();
    assert_eq!(lats["lat1"], 34, "out-of-range saved latency rejected");
    assert_eq!(lats["lat2"], 12, "in-range saved latency restored");
    mgr.release(true);
}

#[test]
fn gui_reopen_requires_a_proven_holder() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    assert!(!mgr.request_gui_reopen());
    fs::write(
        mgr.state_path(),
        serde_json::to_string(&serde_json::json!({"pid": 1, "version": "3.0"})).unwrap(),
    )
    .unwrap();
    assert!(!mgr.request_gui_reopen());
}

#[test]
fn stale_owner_cmdline_matching() {
    let s = StaleOwnerSettings::default();
    assert!(s.owner_cmdline_matches(&[
        "python3".to_string(),
        "asha_manager/__main__.py".to_string()
    ]));
    assert!(s.owner_cmdline_matches(&["./asha_manager".to_string()]));
    assert!(!s.owner_cmdline_matches(&["bash".to_string()]));
    assert!(!s.owner_cmdline_matches(&[]));
}

#[test]
fn release_without_acquire_is_a_noop() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    mgr.release(true);
    assert!(!mgr.is_held());
}

#[test]
fn prepare_lock_directory_creates_with_perms() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("nested/asha_manager");
    prepare_lock_directory(&target, 0o700).unwrap();
    let meta = fs::metadata(&target).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    prepare_lock_directory(&target, 0o700).unwrap();
}
