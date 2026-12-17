// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stage A secondary-reconnection engine tests.

use super::*;
use std::sync::atomic::AtomicUsize;

/// A fully scripted transport: fails N attempts then connects;
/// presence configurable; counts every call.
struct FakeTransport {
    fail_first: AtomicUsize,
    connect_calls: AtomicUsize,
    present: AtomicBool,
    reconnected: AtomicUsize,
}
impl FakeTransport {
    fn new(fail_first: usize) -> Arc<Self> {
        Arc::new(Self {
            fail_first: AtomicUsize::new(fail_first),
            connect_calls: AtomicUsize::new(0),
            present: AtomicBool::new(true),
            reconnected: AtomicUsize::new(0),
        })
    }
}
impl ReconnectTransport for FakeTransport {
    fn try_connect(&self, _mac: &str) -> bool {
        let n = self.connect_calls.fetch_add(1, Ordering::SeqCst);
        n >= self.fail_first.load(Ordering::SeqCst)
    }
    fn device_present(&self, _mac: &str) -> bool {
        self.present.load(Ordering::SeqCst)
    }
}

/// The poke-interruption backoff: 10 s initial delay — only a
/// POKE can cut the wait, so an early success proves interruption.
fn slow_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        mode: "constant".into(),
        initial_delay_s: 10.0,
        max_delay_s: 10.0,
        max_attempts: 2,
        backoff_multiplier: 1.0,
        retry_attempts: 1,
        retry_delay_s: 0.01,
        immediate_first: false,
        ..ReconnectBackoff::default()
    }
}

/// The exhaustion backoff: fast waits so dormancy/removal are
/// reached deterministically without arbitrary sleeps (the waits
/// are the worker's own, not the test's).
fn quick_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        mode: "constant".into(),
        initial_delay_s: 0.02,
        max_delay_s: 0.02,
        max_attempts: 2,
        backoff_multiplier: 1.0,
        retry_attempts: 1,
        retry_delay_s: 0.01,
        immediate_first: false,
        ..ReconnectBackoff::default()
    }
}

fn engine_with(
    t: &Arc<FakeTransport>,
    backoff: ReconnectBackoff,
) -> Arc<SecondaryReconnectionManager> {
    // The REAL gate over the in-repo mock bus, disabled:
    // `gate()` returns Disabled (allowed) without Bluetooth
    // traffic — the same construction the bus tests use.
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
    m.set_reconnected_callback(move |_mac| {
        t2.reconnected.fetch_add(1, Ordering::SeqCst);
    });
    m
}

const A: &str = "AA:AA:AA:AA:AA:01";
const B: &str = "BB:BB:BB:BB:BB:02";

fn wait_until(pred: impl Fn() -> bool) {
    for _ in 0..500 {
        if pred() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("condition not reached in time");
}

// 1. Poke interrupts a backoff wait immediately.
#[test]
fn poke_interrupts_backoff_immediately() {
    let t = FakeTransport::new(0); // connects on first attempt
    let m = engine_with(&t, slow_backoff());
    m.start(A, "left");
    // The worker is inside its 10 s pre-attempt wait.
    std::thread::sleep(Duration::from_millis(50));
    let t0 = Instant::now();
    assert_eq!(m.poke(A), PokeVerdict::Woken);
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "poke must not wait out the 10 s backoff"
    );
    m.stop_all();
}

// 2. Poke resets the next retry delay (the failure history is
//    obsolete once the aid is back): a poke during the SECOND
//    backoff leaves the next wait at the initial delay, not the
//    grown one. With constant mode this is the same value; the
//    reset semantics are exercised by the delay-reset path in the
//    worker (Poked => delay = initial). Here: grow-then-poke still
//    reconnects on the next attempt.
#[test]
fn poke_resets_delay_and_connects() {
    let t = FakeTransport::new(1); // first attempt fails
    let m = engine_with(&t, slow_backoff());
    m.configure_presence(0.0, true); // no rate limit for this test
    m.start(A, "left");
    // Poke 1 cuts the FIRST pre-attempt wait: attempt 1 (fails).
    m.poke(A);
    wait_until(|| t.connect_calls.load(Ordering::SeqCst) >= 1);
    // Attempt 1 failed; the worker now waits 10 s again. Poke 2:
    // retry at once at the reset (initial) delay — attempt 2
    // connects.
    let t0 = Instant::now();
    m.poke(A);
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    assert!(t0.elapsed() < Duration::from_secs(2));
    m.stop_all();
}

// 3. RSSI-like pokes respect the per-MAC rate limit.
#[test]
fn pokes_are_rate_limited_per_mac() {
    let t = FakeTransport::new(usize::MAX); // never connects
    let m = engine_with(&t, slow_backoff());
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(m.poke(A), PokeVerdict::Woken);
    // The RSSI storm: many pokes within the window.
    for _ in 0..10 {
        assert_eq!(m.poke(A), PokeVerdict::RateLimited);
    }
    m.stop_all();
}

// 4. Different MACs have independent rate limits.
#[test]
fn rate_limits_are_independent_per_mac() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, slow_backoff());
    m.start(A, "left");
    m.start(B, "right");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(m.poke(A), PokeVerdict::Woken);
    assert_eq!(m.poke(B), PokeVerdict::Woken); // B not limited by A
    assert_eq!(m.poke(A), PokeVerdict::RateLimited);
    assert_eq!(m.poke(B), PokeVerdict::RateLimited);
    m.stop_all();
}

// 5. Exhausted workers enter Dormant (and stay registered).
#[test]
fn exhausted_worker_goes_dormant() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    m.start(A, "left");
    wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
    assert!(!m.worker_active(A));
    assert!(m.tracked(A), "a dormant device stays registered");
    m.stop_all();
}

// 6. Presence restarts a dormant worker.
#[test]
fn presence_restarts_dormant_worker() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    m.start(A, "left");
    wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
    // The aid returns: the transport now succeeds.
    t.fail_first.store(0, Ordering::SeqCst);
    let t0 = Instant::now();
    assert_eq!(m.poke(A), PokeVerdict::Woken);
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "restart is immediate"
    );
    m.stop_all();
}

// 7. Duplicate presence events do not create duplicate workers.
#[test]
fn duplicate_presence_one_worker() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    m.start(A, "left");
    wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
    // A burst of pokes: each restart supersedes the previous, but
    // there is never more than ONE entry for the MAC.
    for _ in 0..5 {
        m.poke(A);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            m.workers.lock().unwrap().len(),
            1,
            "exactly one worker entry per MAC"
        );
    }
    m.stop_all();
}

// 8. Cancellation wins over poke.
#[test]
fn cancellation_wins_over_poke() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, slow_backoff());
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(50));
    m.cancel(A);
    // A poke racing the cancellation must not revive it.
    let v = m.poke(A);
    assert_ne!(v, PokeVerdict::Woken, "a cancelled worker is never revived");
    wait_until(|| !m.tracked(A));
    assert_eq!(t.reconnected.load(Ordering::SeqCst), 0);
    m.stop_all();
}

// 9. Stale generations cannot update the new worker's state.
#[test]
fn stale_generation_cannot_mutate_new_worker() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    m.start(A, "left");
    // Worker 1 alive (mid-wait): a start now genuinely SUPERSEDES.
    std::thread::sleep(Duration::from_millis(5));
    m.start(A, "left");
    // Worker 1 (quick backoff, 2 attempts) exhausts and reaches
    // its dormant-transition check: its generation no longer
    // matches, so it must leave the entry alone — worker 2 (slow
    // backoff? no: same quick policy) still owns generation 2.
    // Wait for worker 1 to be gone, then verify worker 2 was not
    // corrupted into worker 1's state: the entry's generation is
    // 2 (worker 1 may have driven it to Dormant only if IT was
    // current — it was not).
    wait_until(|| {
        let ws = m.workers.lock().unwrap();
        ws.get(A).is_some_and(|w| w.generation == 2)
    });
    // Give any stale mutation a chance to land, then re-verify.
    std::thread::sleep(Duration::from_millis(200));
    let (gen, _state) = {
        let ws = m.workers.lock().unwrap();
        let w = ws.get(A).unwrap();
        (w.generation, w.state)
    };
    assert_eq!(gen, 2, "worker 1 must never own the entry again");
    m.stop_all();
}

// 10. Device removal cleans up recovery state.
#[test]
fn device_removal_cleans_up() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(10));
    // The device is removed from the manager mid-recovery: the
    // worker's next presence check ends it and the entry is gone
    // (whether it was mid-backoff or at the dormant transition).
    t.present.store(false, Ordering::SeqCst);
    wait_until(|| !m.tracked(A));
    // A poke for a removed device: not tracked, no worker.
    assert_eq!(m.poke(A), PokeVerdict::NotTracked);
    m.stop_all();
}

// 11. Shutdown terminates active and dormant workers.
#[test]
fn shutdown_terminates_active_and_dormant() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    m.start(A, "left");
    m.start(B, "right");
    wait_until(|| m.worker_state(A) == Some(WorkerState::Dormant));
    // A dormant + an active worker; stop_all clears both.
    m.stop_all();
    assert!(!m.tracked(A));
    assert!(!m.tracked(B));
    assert_eq!(m.poke(A), PokeVerdict::NotTracked);
    assert_eq!(m.poke(B), PokeVerdict::NotTracked);
}

// 12. Spurious notifications do not trigger incorrect retries.
#[test]
fn spurious_wakeups_do_not_retry_early() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, slow_backoff());
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(80));
    // No poke happened. A condvar spurious wakeup (if any) must
    // re-check the deadline: with a 10 s backoff and only 80 ms
    // elapsed, ZERO connect attempts may have been made (the
    // first attempt happens only after the initial wait).
    assert_eq!(
        t.connect_calls.load(Ordering::SeqCst),
        0,
        "no connect attempt before the first backoff elapses"
    );
    m.stop_all();
}

/// A poke for an untracked MAC is NotTracked (no worker created —
/// unbounded worker creation is impossible: poke never spawns for
/// unknown devices).
#[test]
fn poke_never_creates_workers() {
    let t = FakeTransport::new(0);
    let m = engine_with(&t, slow_backoff());
    assert_eq!(m.poke("CC:CC:CC:CC:CC:03"), PokeVerdict::NotTracked);
    assert!(!m.tracked("CC:CC:CC:CC:CC:03"));
    m.stop_all();
}

// ---- The poke_last lifecycle (finding 6) ----
// The per-MAC rate-limit timestamps must die with the tracking
// they throttle: repeated discovery/reconnect cycles over the
// process lifetime can never grow the map without bound.

/// 1. Repeated pokes of one tracked device leave exactly ONE
///    entry (the map is keyed by MAC; re-pokes refresh it).
#[test]
fn repeated_pokes_of_one_device_leave_one_entry() {
    // A device that NEVER connects: its worker stays tracked, so
    // the stamp survives (a connectable device would clean up on
    // success — the next test covers that removal path).
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, slow_backoff());
    // A real (large) rate window: the first poke RECORDS its
    // stamp; every later poke within the window is rate-limited
    // (keeping the existing stamp) — one MAC, one entry.
    m.configure_presence(60.0, true);
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(50));
    m.poke(A); // accepted: records the stamp
    for _ in 0..5 {
        let _ = m.poke(A); // rate-limited within the window
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(m.tracked(A), "the never-connecting worker stays tracked");
    assert_eq!(m.poke_last_len(), 1, "one MAC, one timestamp");
    m.stop_all();
}

/// 2. Device removal cleanup: when the worker's bookkeeping goes
///    (the device vanished from the transport), its poke
///    timestamp goes with it.
#[test]
fn device_removal_cleans_the_poke_timestamp() {
    // Never connects: the worker stays tracked (and its poke
    // stamp alive) until the DEVICE REMOVAL path cleans up.
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    // A SHORT window (not 60 s): the first poke lands its stamp,
    // and a SECOND poke — after the window expires — is the
    // deterministic CLEANUP DRIVER. Under load the worker can
    // exhaust its attempts (and go DORMANT, ending its present
    // polling) BEFORE the test flips `present`: no later loop
    // pass would ever observe the removal, the dormant entry
    // never cleans up, and the old 2.5 s wait_until timed out.
    // The second poke either wakes the sleeping backoff (the
    // next pass sees present == false and breaks) or RESTARTS
    // the dormant worker (whose first pass sees the removal and
    // cleans up) — both paths reach the same state, no timing
    // assumption.
    m.configure_presence(0.05, true);
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(20));
    assert_ne!(m.poke(A), PokeVerdict::RateLimited);
    assert_eq!(m.poke_last_len(), 1);
    assert!(m.tracked(A), "the never-connecting worker stays tracked");
    // The device leaves the transport: the worker's exhaustion
    // path cleans up (device_present == false breaks the loop and
    // removes the bookkeeping — the poke timestamp follows).
    t.present.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(60)); // the poke window expires
    m.poke(A); // wake-or-restart: either way the removal is observed
    wait_until(|| !m.tracked(A));
    assert_eq!(
        m.poke_last_len(),
        0,
        "the poke timestamp died with the tracking"
    );
    m.stop_all();
}

/// 3. Reconnect after cleanup: a fresh cycle starts with a CLEAN
///    rate-limit slate (a stale timestamp from the dead cycle
///    must not throttle the new cycle's first poke).
///
/// RECONN.IMMEDIATE_FIRST (the default): a fresh worker's first
/// attempt runs the moment `start` lands (no initial delay). The
/// probe uses a transport whose first connect succeeds, with a
/// slow initial delay: with `immediate_first` the reconnected
/// callback fires in well under that delay.
#[test]
fn immediate_first_attempts_at_once() {
    let t = FakeTransport::new(0); // every connect succeeds
    let mut backoff = slow_backoff();
    backoff.immediate_first = true;
    let m = engine_with(&t, backoff);
    let reconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&reconnected);
    m.set_reconnected_callback(move |_mac| {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let start = std::time::Instant::now();
    assert!(m.start(A, "immediate"), "the worker starts");
    // The FIRST attempt succeeds immediately: the callback lands
    // without ever waiting the 10 s initial delay.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline
        && !reconnected.load(std::sync::atomic::Ordering::SeqCst)
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        reconnected.load(std::sync::atomic::Ordering::SeqCst),
        "the immediate first attempt reconnected"
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "no initial delay elapsed before the first attempt"
    );
}

#[test]
fn reconnect_after_cleanup_is_not_throttled() {
    let t = FakeTransport::new(0);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(3.0, true); // the real default window
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(20));
    m.poke(A); // records a timestamp
    t.present.store(false, Ordering::SeqCst);
    wait_until(|| !m.tracked(A));
    assert_eq!(m.poke_last_len(), 0);
    // The device returns; a new cycle starts; its FIRST poke must
    // land (Woken), not be rate-limited by the dead cycle's stamp.
    // The transport is switched to never-connect BEFORE the new
    // start: an immediately-successful reconnect would clean up
    // the new entry (Connected -> cleanup_owned) and the poke
    // would race that removal (NotTracked, not Woken) — the
    // assertion targets the RATE-LIMIT slate, which a worker
    // sitting in its backoff exercises identically.
    t.fail_first.store(usize::MAX, Ordering::SeqCst);
    t.present.store(true, Ordering::SeqCst);
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        m.poke(A),
        PokeVerdict::Woken,
        "a fresh cycle's first poke is not throttled by the old timestamp"
    );
    m.stop_all();
}

/// 4. An untracked device can never accumulate a timestamp: poke
///    of an untracked MAC is NotTracked and drops any entry.
#[test]
fn untracked_poke_drops_its_timestamp() {
    let t = FakeTransport::new(0);
    let m = engine_with(&t, slow_backoff());
    m.configure_presence(60.0, true); // a real window: the stamp lands
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(50));
    m.poke(A);
    assert_eq!(m.poke_last_len(), 1);
    // An untracked MAC pokes: NotTracked, and no entry appears.
    let _ = m.poke(B);
    assert!(!m.tracked(B));
    assert_eq!(
        m.poke_last_len(),
        1,
        "the untracked B never gained an entry"
    );
    m.stop_all();
}

/// 5. Concurrent pokes and cleanup: hammer poke() while a worker
///    cycles out — no deadlock, no panic, bounded map (the
///    workers->poke_last lock order is one-directional).
#[test]
fn concurrent_pokes_and_cleanup_stay_bounded() {
    let t = FakeTransport::new(0);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    m.start(A, "left");
    std::thread::sleep(Duration::from_millis(20));
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let mut pokers = Vec::new();
    for _ in 0..4 {
        let m2 = Arc::clone(&m);
        let s2 = Arc::clone(&stop);
        pokers.push(std::thread::spawn(move || {
            while !s2.load(Ordering::SeqCst) {
                let _ = m2.poke(A);
                std::thread::sleep(Duration::from_millis(1));
            }
        }));
    }
    // Cycle the device out while poking.
    t.present.store(false, Ordering::SeqCst);
    wait_until(|| !m.tracked(A));
    stop.store(true, Ordering::SeqCst);
    for h in pokers {
        h.join().expect("poker thread must not panic");
    }
    assert!(
        m.poke_last_len() <= 1,
        "bounded map after concurrent pokes + cleanup: {}",
        m.poke_last_len()
    );
    m.stop_all();
}

type CapturedTimeline = (
    TimelineEvent,
    String,
    Option<u32>,
    Option<f64>,
    TimelineSource,
    String,
);

fn capture_timeline(m: &Arc<SecondaryReconnectionManager>) -> Arc<Mutex<Vec<CapturedTimeline>>> {
    let events: Arc<Mutex<Vec<CapturedTimeline>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    m.set_timeline_callback(move |ev, mac, attempt, delay, source, note| {
        sink.lock().unwrap_or_else(|e| e.into_inner()).push((
            ev,
            mac.to_owned(),
            attempt,
            delay,
            source,
            note.to_owned(),
        ));
    });
    events
}

#[test]
fn reconnect_worker_publishes_attempt_and_dormancy_timeline_events() {
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    let events = capture_timeline(&m);
    m.start(A, "left");
    wait_until(|| {
        events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|e| e.0 == TimelineEvent::ReconnectDormant)
    });
    m.stop_all();
    let events = events.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let kinds: Vec<TimelineEvent> = events.iter().map(|e| e.0).collect();
    assert_eq!(
        kinds,
        vec![
            TimelineEvent::ReconnectAttemptStarted,
            TimelineEvent::ReconnectAttemptFailed,
            TimelineEvent::ReconnectAttemptStarted,
            TimelineEvent::ReconnectAttemptFailed,
            TimelineEvent::ReconnectDormant,
        ]
    );
    assert_eq!(events[0].2, Some(1));
    assert_eq!(events[0].4, TimelineSource::ReconnectWorker);
    assert_eq!(events[1].2, Some(1));
    assert_eq!(events[1].3, Some(0.02));
    assert_eq!(events[2].2, Some(2));
    assert_eq!(events[3].2, Some(2));
    assert!(events[4].5.contains("dormant"));
    assert!(events.iter().all(|e| e.1 == A));
}

#[test]
fn presence_poke_and_dormant_restart_publish_timeline_events() {
    // An active worker mid-backoff: the accepted poke is recorded.
    let t2 = FakeTransport::new(usize::MAX);
    let m2 = engine_with(&t2, slow_backoff());
    m2.configure_presence(0.0, true);
    let events2 = capture_timeline(&m2);
    m2.start(A, "left");
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(m2.poke(A), PokeVerdict::Woken);
    let captured2 = events2.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        captured2
            .iter()
            .any(|e| e.0 == TimelineEvent::ReconnectPoked),
        "{captured2:?}"
    );
    m2.stop_all();

    // A dormant worker restarted by presence publishes
    // ReconnectPoked, ReconnectWorkerRestarted, then the fresh
    // worker's ReconnectAttemptStarted (strict order).
    let t = FakeTransport::new(usize::MAX);
    let m = engine_with(&t, quick_backoff());
    m.configure_presence(0.0, true);
    let events = capture_timeline(&m);
    m.start(A, "left");
    wait_until(|| {
        events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|e| e.0 == TimelineEvent::ReconnectDormant)
    });
    let before = events.lock().unwrap_or_else(|e| e.into_inner()).len();
    t.fail_first.store(0, Ordering::SeqCst);
    assert_eq!(m.poke(A), PokeVerdict::Woken);
    wait_until(|| t.reconnected.load(Ordering::SeqCst) == 1);
    m.stop_all();
    let captured = events.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let after = &captured[before..];
    let kinds: Vec<TimelineEvent> = after.iter().map(|e| e.0).collect();
    assert_eq!(
        kinds,
        vec![
            TimelineEvent::ReconnectPoked,
            TimelineEvent::ReconnectWorkerRestarted,
            TimelineEvent::ReconnectAttemptStarted,
        ],
        "restart event precedes the fresh worker's first attempt"
    );
}
