// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reconnect attempt-kind and adapter-wait tests.

use super::*;
use crate::connect_failure::ConnectFailureKind as K;
use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

/// A transport whose connect outcomes are scripted by KIND, with a
/// controllable adapter.
struct Scripted {
    script: Mutex<VecDeque<ConnectAttempt>>,
    connects: AtomicUsize,
    adapter_waits: AtomicUsize,
    adapter_up: AtomicBool,
    reconnected: AtomicUsize,
}
impl Scripted {
    fn new(script: Vec<ConnectAttempt>, adapter_up: bool) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into()),
            connects: AtomicUsize::new(0),
            adapter_waits: AtomicUsize::new(0),
            adapter_up: AtomicBool::new(adapter_up),
            reconnected: AtomicUsize::new(0),
        })
    }
}
impl ReconnectTransport for Scripted {
    fn try_connect(&self, _mac: &str) -> bool {
        false
    }
    fn try_connect_outcome(&self, _mac: &str) -> ConnectAttempt {
        self.connects.fetch_add(1, Ordering::SeqCst);
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ConnectAttempt::Connected)
    }
    fn device_present(&self, _mac: &str) -> bool {
        true
    }
    fn wait_adapter_powered(&self, _t: f64, stop: &dyn Fn() -> bool) -> bool {
        self.adapter_waits.fetch_add(1, Ordering::SeqCst);
        // Model the real wait's cancellation and its pacing.
        if stop() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
        self.adapter_up.load(Ordering::SeqCst)
    }
}

/// ONE counted attempt only: any failure that is counted sends the
/// worker dormant, so reaching `Connected` proves nothing was spent.
fn one_attempt_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        mode: "constant".into(),
        initial_delay_s: 0.02,
        max_delay_s: 0.02,
        max_attempts: 1,
        backoff_multiplier: 1.0,
        retry_attempts: 1,
        retry_delay_s: 0.01,
        immediate_first: true,
        ..ReconnectBackoff::default()
    }
}

fn engine(t: &Arc<Scripted>, backoff: ReconnectBackoff) -> Arc<SecondaryReconnectionManager> {
    let bus = asha_mock_bluez::MockBus::start();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    let resolver = crate::resolver::Resolver::new(
        blocking.clone(),
        async_conn.clone(),
        crate::settings::DbusSettings::default(),
    );
    let gate = crate::pairing::PairBeforeConnectGate::new(
        crate::settings::PairGateSettings { enabled: false },
        &crate::settings::DbusSettings::default(),
        blocking,
        resolver,
    );
    let transport: Arc<dyn ReconnectTransport> = Arc::clone(t) as Arc<dyn ReconnectTransport>;
    let m = SecondaryReconnectionManager::new(transport, gate, backoff);
    let t2 = Arc::clone(t);
    m.set_reconnected_callback(move |_| {
        t2.reconnected.fetch_add(1, Ordering::SeqCst);
    });
    m
}

const MAC: &str = "AA:AA:AA:AA:AA:09";

fn wait_until(pred: impl Fn() -> bool) {
    for _ in 0..600 {
        if pred() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("condition not reached in time");
}

#[test]
fn an_adapter_that_is_off_is_waited_out_not_counted() {
    let t = Scripted::new(
        vec![
            ConnectAttempt::Failed(K::NotReady),
            ConnectAttempt::Failed(K::NotReady),
        ],
        true,
    );
    let m = engine(&t, one_attempt_backoff());
    m.start(MAC, "left");
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    assert_eq!(
        t.connects.load(Ordering::SeqCst),
        3,
        "2 not-ready + the success"
    );
    assert_eq!(
        t.adapter_waits.load(Ordering::SeqCst),
        2,
        "one wait per not-ready"
    );
    assert_ne!(
        m.worker_state(MAC),
        Some(WorkerState::Dormant),
        "the not-ready answers were never counted as attempts"
    );
    m.stop_all();
}

#[test]
fn a_real_refusal_still_counts_and_ends_dormant() {
    // Control: the same budget (1 attempt) IS exhausted by a refusal.
    let t = Scripted::new(vec![ConnectAttempt::Failed(K::Refused)], true);
    let m = engine(&t, one_attempt_backoff());
    m.start(MAC, "left");
    wait_until(|| m.worker_state(MAC) == Some(WorkerState::Dormant));
    assert_eq!(t.adapter_waits.load(Ordering::SeqCst), 0);
    m.stop_all();
}

#[test]
fn an_adapter_that_stays_off_is_cancellable() {
    let t = Scripted::new(vec![ConnectAttempt::Failed(K::NotReady); 100_000], false);
    let m = engine(&t, one_attempt_backoff());
    m.start(MAC, "left");
    wait_until(|| t.adapter_waits.load(Ordering::SeqCst) >= 3);
    let t0 = Instant::now();
    m.cancel(MAC);
    wait_until(|| !m.worker_active(MAC));
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "cancel ends the wait"
    );
    assert_eq!(t.reconnected.load(Ordering::SeqCst), 0);
}

#[test]
fn an_in_flight_connect_is_retried_for_free_a_bounded_number_of_times() {
    // Fewer in-progress answers than the free-retry bound: never counted.
    let t = Scripted::new(
        vec![
            ConnectAttempt::Failed(K::InProgress),
            ConnectAttempt::Failed(K::InProgress),
        ],
        true,
    );
    let m = engine(&t, one_attempt_backoff());
    m.start(MAC, "left");
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    assert_eq!(t.connects.load(Ordering::SeqCst), 3);
    assert_eq!(t.adapter_waits.load(Ordering::SeqCst), 0);
    m.stop_all();
}

#[test]
fn in_progress_free_retries_are_bounded_then_count() {
    // More in-progress answers than the bound: the 4th onward counts,
    // so a permanently "in progress" device still ends dormant.
    let t = Scripted::new(vec![ConnectAttempt::Failed(K::InProgress); 50], true);
    let m = engine(&t, one_attempt_backoff());
    m.start(MAC, "left");
    wait_until(|| m.worker_state(MAC) == Some(WorkerState::Dormant));
    // Each attempt makes `retry_attempts` (1) connect calls; the free
    // retries add IN_PROGRESS_FREE_RETRIES more before it counts.
    assert_eq!(
        t.connects.load(Ordering::SeqCst),
        1 + IN_PROGRESS_FREE_RETRIES as usize
    );
    m.stop_all();
}

// ---- r17: the settings-driven free-lane bounds. ----

#[test]
fn default_backoff_equals_the_r16_constants() {
    let b = ReconnectBackoff::default();
    assert_eq!(b.adapter_off_budget_s, ADAPTER_OFF_BUDGET_S);
    assert_eq!(b.in_progress_free_retries, IN_PROGRESS_FREE_RETRIES);
    assert_eq!(b.wait_safety_slice_s, ADAPTER_WAIT_SLICE_S);
}

#[test]
fn the_free_retry_bound_is_configurable() {
    // RECONN.IN_PROGRESS_FREE_RETRIES = 1: the SECOND in-flight
    // answer already counts.
    let b = ReconnectBackoff {
        in_progress_free_retries: 1,
        ..one_attempt_backoff()
    };
    let t = Scripted::new(vec![ConnectAttempt::Failed(K::InProgress); 50], true);
    let m = engine(&t, b);
    m.start(MAC, "left");
    wait_until(|| m.worker_state(MAC) == Some(WorkerState::Dormant));
    assert_eq!(t.connects.load(Ordering::SeqCst), 2, "1 free + 1 counted");
    m.stop_all();
}

#[test]
fn a_zero_free_retry_bound_is_unbounded() {
    // The 0 sentinel: in-flight answers NEVER count — the worker
    // is only ended by success (scripted) or cancellation.
    let b = ReconnectBackoff {
        in_progress_free_retries: 0,
        ..one_attempt_backoff()
    };
    let t = Scripted::new(
        vec![
            ConnectAttempt::Failed(K::InProgress),
            ConnectAttempt::Failed(K::InProgress),
            ConnectAttempt::Failed(K::InProgress),
            ConnectAttempt::Failed(K::InProgress),
            ConnectAttempt::Connected,
        ],
        true,
    );
    let m = engine(&t, b);
    m.start(MAC, "left");
    // Each free in-flight retry waits the worker's fixed 1 s
    // step: four of them need a wider poll budget than the
    // default wait_until window.
    for _ in 0..1200 {
        if t.reconnected.load(Ordering::SeqCst) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(t.reconnected.load(Ordering::SeqCst), 1, "success reached");
    assert_eq!(t.connects.load(Ordering::SeqCst), 5, "all four were free");
    assert_ne!(m.worker_state(MAC), Some(WorkerState::Dormant));
    m.stop_all();
}

#[test]
fn the_adapter_off_budget_is_configurable() {
    // The Scripted transport's wait_adapter_powered returns the
    // adapter_up flag at once; each not-ready answer records one
    // slice of the budget. With the budget driven to a single
    // slice the SECOND not-ready counts (dormant at 1 attempt).
    let b = ReconnectBackoff {
        adapter_off_budget_s: 0.005, // below one fake wait slice
        ..one_attempt_backoff()
    };
    let t = Scripted::new(vec![ConnectAttempt::Failed(K::NotReady); 50], false);
    let m = engine(&t, b);
    m.start(MAC, "left");
    wait_until(|| m.worker_state(MAC) == Some(WorkerState::Dormant));
    assert_eq!(t.adapter_waits.load(Ordering::SeqCst), 1);
    m.stop_all();
}

#[test]
fn a_zero_adapter_off_budget_is_unbounded_and_cancellable() {
    // The 0 sentinel: not-ready answers NEVER count. The worker
    // loops until the script's success or a cancel — the cancel
    // still lands at once (shutdown always wins).
    let b = ReconnectBackoff {
        adapter_off_budget_s: 0.0,
        ..one_attempt_backoff()
    };
    let t = Scripted::new(vec![ConnectAttempt::Failed(K::NotReady); 100_000], false);
    let m = engine(&t, b);
    m.start(MAC, "left");
    wait_until(|| t.adapter_waits.load(Ordering::SeqCst) >= 5);
    assert_ne!(
        m.worker_state(MAC),
        Some(WorkerState::Dormant),
        "unbounded: never dormant while the adapter is off"
    );
    let t0 = Instant::now();
    m.cancel(MAC);
    wait_until(|| !m.worker_active(MAC));
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "cancel ends the unbounded wait"
    );
    assert_eq!(t.reconnected.load(Ordering::SeqCst), 0);
}

#[test]
fn the_wait_safety_slice_is_configurable() {
    // A 0 slice still waits (pure event-driven pacing): the
    // fake transport's wait is instantaneous either way, so the
    // observable contract is just "the wait still happens".
    let b = ReconnectBackoff {
        wait_safety_slice_s: 0.0,
        ..one_attempt_backoff()
    };
    let t = Scripted::new(
        vec![
            ConnectAttempt::Failed(K::NotReady),
            ConnectAttempt::Connected,
        ],
        true,
    );
    let m = engine(&t, b);
    m.start(MAC, "left");
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    assert_eq!(t.adapter_waits.load(Ordering::SeqCst), 1);
    m.stop_all();
}

#[test]
fn transports_without_typed_outcomes_keep_working() {
    // The default `try_connect_outcome` wraps the bool.
    struct Legacy;
    impl ReconnectTransport for Legacy {
        fn try_connect(&self, _mac: &str) -> bool {
            true
        }
        fn device_present(&self, _mac: &str) -> bool {
            true
        }
    }
    assert_eq!(Legacy.try_connect_outcome("x"), ConnectAttempt::Connected);
    assert!(Legacy.wait_adapter_powered(1.0, &|| false));
    struct Failing;
    impl ReconnectTransport for Failing {
        fn try_connect(&self, _mac: &str) -> bool {
            false
        }
        fn device_present(&self, _mac: &str) -> bool {
            true
        }
    }
    assert_eq!(
        Failing.try_connect_outcome("x"),
        ConnectAttempt::Failed(K::Refused)
    );
}
