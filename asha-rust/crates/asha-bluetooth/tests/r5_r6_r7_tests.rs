// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later
//! R5/R6/R7 tests: re-find-before-reconnect + unavailable backoff,
//! the fail-closed bond classifier, and the stream-ready gate.
use asha_bluetooth::pairing_diagnostics::{
    bond_log_line, classify_failure, recovery_action, should_repair, BondSnapshot, FailureClass,
    PairOutcome,
};
use asha_bluetooth::reconnect::{
    ReconnectBackoff, ReconnectTransport, SecondaryReconnectionManager,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---------- R6 ----------
#[test]
fn r6_confirmed_missing_key_triggers_repair() {
    assert_eq!(
        recovery_action(
            "org.bluez.Error.Failed",
            "br-connection-authentication-failed: PIN or Key Missing"
        ),
        Some(FailureClass::MissingKey)
    );
}

#[test]
fn r6_transient_failure_preserves_the_bond() {
    assert_eq!(
        classify_failure("o.b.Error.Failed", "Operation already in progress"),
        FailureClass::Transient
    );
    assert!(!should_repair(FailureClass::Transient));
}

#[test]
fn r6_auth_failure_without_evidence_preserves_the_bond() {
    let class = classify_failure("o.b.Error.Failed", "br-connection-authentication-failed");
    assert_eq!(class, FailureClass::AuthFailure);
    assert!(!should_repair(class));
}

#[test]
fn r4_the_diag_line_carries_the_facts_and_no_key_claims() {
    let line = bond_log_line(
        "AA:00:00:00:00:01",
        &PairOutcome::Completed,
        &BondSnapshot {
            paired: true,
            trusted: Some(true),
            bonded_confirmed: true,
            address: Some("AA:00:00:00:00:01".into()),
            object_path: Some("/org/bluez/hci0/dev_AA".into()),
        },
    );
    assert!(
        line.contains("Paired=true")
            && line.contains("bond=confirmed")
            && line.contains("not exposed")
    );
}

// ---------- R5 ----------
struct FakeTransport {
    connect_calls: AtomicUsize,
    find_calls: AtomicUsize,
    /// What find_current_address returns.
    current: Mutex<Option<(String, bool)>>,
    /// try_connect succeeds after N failures.
    succeed_after: AtomicUsize,
    last_not_available: AtomicBool,
}
impl ReconnectTransport for FakeTransport {
    fn try_connect(&self, _mac: &str) -> bool {
        let n = self.connect_calls.fetch_add(1, Ordering::SeqCst);
        n >= self.succeed_after.load(Ordering::SeqCst)
    }
    fn device_present(&self, _mac: &str) -> bool {
        true
    }
    fn find_current_address(&self, mac: &str) -> (String, bool) {
        self.find_calls.fetch_add(1, Ordering::SeqCst);
        let cur = self.current.lock().unwrap().clone();
        match cur {
            Some((a, o)) => (a, o),
            None => (mac.to_owned(), false),
        }
    }
    fn last_failure_not_available(&self) -> bool {
        self.last_not_available.load(Ordering::SeqCst)
    }
}

fn quick_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        mode: "constant".into(),
        initial_delay_s: 0.01,
        max_delay_s: 0.02,
        max_attempts: 5,
        backoff_multiplier: 1.0,
        retry_attempts: 1,
        retry_delay_s: 0.01,
        immediate_first: false,
        ..ReconnectBackoff::default()
    }
}

#[test]
fn r5_the_worker_re_finds_the_current_address_each_attempt() {
    // The gate over the MOCK bus (no session bus in this sandbox):
    // disabled, so it passes without any D-Bus traffic.
    let bus = asha_mock_bluez::MockBus::start();
    let dbus = asha_bluetooth::settings::DbusSettings::default();
    let conn = zbus::blocking::Connection::from(bus.client_async());
    let resolver = asha_bluetooth::resolver::Resolver::new(conn.clone(), bus.client_async(), dbus);
    let gate = asha_bluetooth::pairing::PairBeforeConnectGate::new(
        asha_bluetooth::settings::PairGateSettings { enabled: false },
        &asha_bluetooth::settings::DbusSettings::default(),
        conn,
        resolver,
    );
    let transport = Arc::new(FakeTransport {
        connect_calls: AtomicUsize::new(0),
        find_calls: AtomicUsize::new(0),
        current: Mutex::new(Some(("BB:00:00:00:00:99".to_owned(), true))),
        succeed_after: AtomicUsize::new(0),
        last_not_available: AtomicBool::new(false),
    });
    let mgr = SecondaryReconnectionManager::new(transport.clone(), gate, quick_backoff());
    mgr.start("AA:00:00:00:00:01", "Aid");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        transport.find_calls.load(Ordering::SeqCst) >= 1,
        "re-find ran before connecting"
    );
    assert!(
        mgr.worker_active("AA:00:00:00:00:01")
            || transport.connect_calls.load(Ordering::SeqCst) >= 1
    );
    mgr.stop_all();
}

// ---------- R7 ----------
#[test]
fn r7_start_is_refused_when_mandatory_readiness_is_missing() {
    use asha_sink::side::StreamReadiness;
    // Everything present: ready.
    assert!(StreamReadiness::check(true, Some(0x0021), true, true).ready);
    // Each missing mandatory piece refuses with its reason.
    assert!(!StreamReadiness::check(false, Some(1), true, true).ready);
    assert!(StreamReadiness::check(false, Some(1), true, true)
        .missing
        .contains("ReadOnlyProperties"));
    assert!(!StreamReadiness::check(true, None, true, true).ready);
    assert!(StreamReadiness::check(true, Some(0), true, true)
        .missing
        .contains("PSM"));
    assert!(!StreamReadiness::check(true, Some(1), false, true).ready);
    assert!(StreamReadiness::check(true, Some(1), false, true)
        .missing
        .contains("CoC"));
    assert!(!StreamReadiness::check(true, Some(1), true, false).ready);
    assert!(StreamReadiness::check(true, Some(1), true, false)
        .missing
        .contains("writable"));
}
