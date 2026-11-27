// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression tests: the connection-health monitor (the
//! Python `bluetooth/connection_monitor.py` port).
//!
//! These tests drive the real `ConnectionHealthMonitor` over the real
//! Resolver-resolved `ConnectionMonitorSettings` (the five MONITOR.*
//! Keys) with scripted probe/view/report boundaries — the lifecycle,
//! TTL, loss-confirmation, unknown-probe, pacing and
//! Shutdown-join behaviors the Python monitor defined.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_app::app::connection_health::{
    ConnectedView, ConnectionHealthMonitor, ConnectionMonitorSettings, HealthProbe, LossReport,
    ProbeOutcome,
};
use asha_app::logging::Logger;
use asha_config::keymap::set_path;
use asha_config::loader::ConfigLoader;
use asha_config::resolver::ConfigResolver;
use serde_json::{Map, Value};

fn resolver(env: &[(&str, &str)], file: &[(&str, Value)]) -> ConfigResolver {
    let env_map: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let mut file_doc = Map::new();
    for (dotted, v) in file {
        set_path(&mut file_doc, dotted, v.clone());
    }
    ConfigResolver::new(
        ConfigLoader::with_env(
            Box::new(env_map),
            None,
            None,
            if file.is_empty() {
                None
            } else {
                Some(file_doc)
            },
            None,
        )
        .expect("loader"),
    )
}

/// A scripted probe: a queue of outcomes per mac, then a per-device
/// Default once the queue drains; records every probe call.
struct ScriptProbe {
    script: Mutex<ProbeScript>,
    calls: Mutex<Vec<String>>,
}

impl ScriptProbe {
    /// (mac, name, queued outcomes, default once drained).
    fn new(script: Vec<(&'static str, &'static str, Vec<ProbeOutcome>, ProbeOutcome)>) -> Self {
        Self {
            script: Mutex::new(
                script
                    .into_iter()
                    .map(|(mac, name, oks, default)| (mac, name.to_string(), oks, default))
                    .collect(),
            ),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl HealthProbe for ScriptProbe {
    fn probe(&self, mac: &str) -> ProbeOutcome {
        self.calls.lock().unwrap().push(mac.to_string());
        let mut script = self.script.lock().unwrap();
        for (m, _, oks, default) in script.iter_mut() {
            if *m == mac {
                if oks.is_empty() {
                    return *default;
                }
                return oks.remove(0);
            }
        }
        ProbeOutcome::NotConfirmed
    }
}

/// The view over the devices the authoritative state believes
/// Connected (mutable for the tests).
struct ScriptView {
    connected: Mutex<Vec<(String, String)>>,
    registered: AtomicBool,
}

impl ConnectedView for ScriptView {
    fn connected(&self) -> Vec<(String, String)> {
        self.connected.lock().unwrap().clone()
    }
    fn any_registered(&self) -> bool {
        self.registered.load(Ordering::SeqCst)
    }
}

/// The loss recorder. With `trim`, a reported loss also removes the
/// Mac from the scripted view — modelling the coordinator's
/// Connected-flip the real `handle_event` performs (so a reported
/// Device is never re-probed).
#[derive(Default)]
struct RecordLoss {
    losses: Mutex<Vec<String>>,
    trim: Option<Arc<ScriptView>>,
}
impl LossReport for RecordLoss {
    fn report_loss(&self, mac: &str, _name: &str) {
        self.losses.lock().unwrap().push(mac.to_string());
        if let Some(view) = &self.trim {
            view.connected.lock().unwrap().retain(|(m, _)| m != mac);
        }
    }
}

/// The loss path that trims the view (the realistic coordinator
/// Behavior).
fn monitor_with_trim(
    settings: ConnectionMonitorSettings,
    probe: Arc<ScriptProbe>,
    view: Arc<ScriptView>,
) -> (Arc<ConnectionHealthMonitor>, Arc<RecordLoss>) {
    let losses = Arc::new(RecordLoss {
        losses: Mutex::new(Vec::new()),
        trim: Some(Arc::clone(&view)),
    });
    let m = ConnectionHealthMonitor::new(
        settings,
        probe,
        view,
        Arc::clone(&losses) as Arc<dyn LossReport>,
        Logger::new("T"),
    );
    (m, losses)
}

fn fast_settings() -> ConnectionMonitorSettings {
    // Pacing tight enough for tests, TTL zero (probe every pass) —
    // The structural behaviors under test do not depend on the
    // Production pacing values.
    ConnectionMonitorSettings {
        active_sleep_s: 0.02,
        idle_sleep_s: 0.02,
        check_ttl_s: 0.0,
        join_timeout_s: 2.0,
        loss_confirmation_checks: 2,
    }
}

fn monitor<P: HealthProbe + 'static, V: ConnectedView + 'static>(
    settings: ConnectionMonitorSettings,
    probe: Arc<P>,
    view: Arc<V>,
) -> (Arc<ConnectionHealthMonitor>, Arc<RecordLoss>) {
    let losses = Arc::new(RecordLoss::default());
    let m = ConnectionHealthMonitor::new(
        settings,
        probe,
        view,
        Arc::clone(&losses) as Arc<dyn LossReport>,
        Logger::new("T"),
    );
    (m, losses)
}

fn wait_until(deadline_s: f64, f: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(deadline_s);
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

// ---------------------------------------------------------------------------
// Settings resolution
// ---------------------------------------------------------------------------

#[test]
fn monitor_settings_resolve_the_registered_defaults() {
    let r = resolver(&[], &[]);
    let s = ConnectionMonitorSettings::from_resolver(&r);
    assert_eq!(s.active_sleep_s, 10.0);
    assert_eq!(s.idle_sleep_s, 1.0);
    assert_eq!(s.check_ttl_s, 5.0);
    assert_eq!(s.join_timeout_s, 5.0);
    assert_eq!(s.loss_confirmation_checks, 2);
}

#[test]
fn monitor_settings_resolve_overrides_from_every_tier() {
    // File (registered flat spelling).
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[("MONITOR.ACTIVE_SLEEP", Value::from(3.0))],
    );
    assert_eq!(
        ConnectionMonitorSettings::from_resolver(&r).active_sleep_s,
        3.0
    );
    // Canonical hierarchical spelling.
    let r = resolver(
        &[("ASHA_DELAYS_OFF", "false")],
        &[("BLUETOOTH.CONNECTION.MONITOR.IDLE_SLEEP", Value::from(0.5))],
    );
    assert_eq!(
        ConnectionMonitorSettings::from_resolver(&r).idle_sleep_s,
        0.5
    );
    // ENV (registered + canonical spellings).
    let r = resolver(
        &[
            ("ASHA_MONITOR_CHECK_TTL", "7.0"),
            ("ASHA_MONITOR_LOSS_CONFIRMATION_CHECKS", "3"),
        ],
        &[],
    );
    let s = ConnectionMonitorSettings::from_resolver(&r);
    assert_eq!(s.check_ttl_s, 7.0);
    assert_eq!(s.loss_confirmation_checks, 3);
    // The canonical ENV spelling.
    let r = resolver(
        &[("ASHA_BLUETOOTH_CONNECTION_MONITOR_JOIN_TIMEOUT", "9.0")],
        &[],
    );
    assert_eq!(
        ConnectionMonitorSettings::from_resolver(&r).join_timeout_s,
        9.0
    );
    // An undecodable value keeps the registered default.
    let r = resolver(&[], &[("MONITOR.JOIN_TIMEOUT", Value::from("soon"))]);
    assert_eq!(
        ConnectionMonitorSettings::from_resolver(&r).join_timeout_s,
        5.0
    );
}

// ---------------------------------------------------------------------------
// Loss confirmation
// ---------------------------------------------------------------------------

#[test]
fn a_confirmed_loss_after_the_configured_checks_is_reported() {
    // Two non-confirming probes (LOSS_CONFIRMATION_CHECKS=2) → one
    // Loss report; the loss trims the view (the coordinator's
    // Connected-flip), so the device is never re-probed afterwards.
    let probe = Arc::new(ScriptProbe::new(vec![(
        "AA:AA:AA:AA:AA:01",
        "Left Aid",
        vec![ProbeOutcome::NotConfirmed, ProbeOutcome::NotConfirmed],
        ProbeOutcome::Connected,
    )]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:AA:AA:AA:AA:01".into(), "Left Aid".into())]),
        registered: AtomicBool::new(true),
    });
    let (m, losses) = monitor_with_trim(fast_settings(), Arc::clone(&probe), Arc::clone(&view));
    assert!(m.start());
    assert!(
        wait_until(3.0, || !losses.losses.lock().unwrap().is_empty()),
        "the confirmed loss must be reported"
    );
    m.stop();
    assert_eq!(losses.losses.lock().unwrap().clone(), ["AA:AA:AA:AA:AA:01"]);
    // Exactly the two confirmation probes — the trimmed view means no
    // Re-probe and no second report.
    let calls = probe.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "probe calls: {calls:?}");
}

#[test]
fn a_single_flaky_probe_never_drops_the_device() {
    // First probe fails, second confirms: NO loss (one non-confirming
    // Probe is below LOSS_CONFIRMATION_CHECKS=2). Afterwards the
    // Drained script keeps confirming.
    let probe = Arc::new(ScriptProbe::new(vec![(
        "AA:AA:AA:AA:AA:02",
        "Left Aid",
        vec![ProbeOutcome::NotConfirmed, ProbeOutcome::Connected],
        ProbeOutcome::Connected,
    )]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:AA:AA:AA:AA:02".into(), "Left Aid".into())]),
        registered: AtomicBool::new(true),
    });
    let (m, losses) = monitor(fast_settings(), Arc::clone(&probe), view);
    assert!(m.start());
    std::thread::sleep(Duration::from_millis(300));
    m.stop();
    assert!(
        losses.losses.lock().unwrap().is_empty(),
        "a single flaky probe must never report a loss"
    );
}

#[test]
fn an_unknown_probe_is_never_a_loss() {
    // Unknown answers keep flowing: no loss, no timestamp damage.
    let probe = Arc::new(ScriptProbe::new(vec![(
        "AA:AA:AA:AA:AA:03",
        "Left Aid",
        vec![ProbeOutcome::Unknown, ProbeOutcome::Unknown],
        ProbeOutcome::Unknown,
    )]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:AA:AA:AA:AA:03".into(), "Left Aid".into())]),
        registered: AtomicBool::new(true),
    });
    let (m, losses) = monitor(fast_settings(), probe, view);
    assert!(m.start());
    std::thread::sleep(Duration::from_millis(300));
    m.stop();
    assert!(
        losses.losses.lock().unwrap().is_empty(),
        "an UNKNOWN probe must never be treated as a loss"
    );
}

#[test]
fn the_loss_requires_the_full_consecutive_sequence() {
    // Confirmed, then unknown, then not-confirmed twice: the pass
    // That reaches two CONSECUTIVE non-confirmations reports; the
    // Interleaved confirm/unknown resets nothing falsely. Scripted so
    // The first pass confirms (ttl 0 → re-probe next pass), second
    // Pass unknown, third+fourth not-confirmed → loss; the drained
    // Default confirms afterwards (no second report).
    let probe = Arc::new(ScriptProbe::new(vec![(
        "AA:AA:AA:AA:AA:04",
        "Left Aid",
        vec![
            ProbeOutcome::Connected,
            ProbeOutcome::Unknown,
            ProbeOutcome::NotConfirmed,
            ProbeOutcome::NotConfirmed,
        ],
        ProbeOutcome::Connected,
    )]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:AA:AA:AA:AA:04".into(), "Left Aid".into())]),
        registered: AtomicBool::new(true),
    });
    let (m, losses) = monitor_with_trim(fast_settings(), probe, view);
    assert!(m.start());
    assert!(
        wait_until(3.0, || !losses.losses.lock().unwrap().is_empty()),
        "the eventual consecutive non-confirmations must report"
    );
    std::thread::sleep(Duration::from_millis(150));
    m.stop();
    assert_eq!(losses.losses.lock().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// TTL
// ---------------------------------------------------------------------------

#[test]
fn check_ttl_suppresses_repeated_probes_of_a_confirmed_device() {
    // TTL 5 s: one confirming probe, then the next passes (within
    // 5 s) must NOT re-probe.
    let probe = Arc::new(ScriptProbe::new(vec![(
        "AA:AA:AA:AA:AA:05",
        "Left Aid",
        vec![ProbeOutcome::Connected],
        ProbeOutcome::Connected,
    )]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:AA:AA:AA:AA:05".into(), "Left Aid".into())]),
        registered: AtomicBool::new(true),
    });
    let mut settings = fast_settings();
    settings.check_ttl_s = 5.0;
    settings.active_sleep_s = 0.03;
    let (m, losses) = monitor(settings, Arc::clone(&probe), view);
    assert!(m.start());
    std::thread::sleep(Duration::from_millis(300));
    m.stop();
    let calls = probe.calls.lock().unwrap().len();
    assert!(
        calls <= 1,
        "TTL must suppress re-probing a recently confirmed device (calls: {calls})"
    );
    assert!(losses.losses.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Stale bookkeeping / view changes
// ---------------------------------------------------------------------------

#[test]
fn a_device_leaving_the_view_is_not_reprobed_or_reported() {
    // Device B disappears from the connected view (its entry is
    // Pruned) — neither a loss report nor further probes for it.
    let probe = Arc::new(ScriptProbe::new(vec![
        (
            "AA:AA:AA:AA:AA:06",
            "A",
            vec![ProbeOutcome::Connected],
            ProbeOutcome::Connected,
        ),
        (
            "BB:BB:BB:BB:BB:06",
            "B",
            vec![ProbeOutcome::Connected],
            ProbeOutcome::Connected,
        ),
    ]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![
            ("AA:AA:AA:AA:AA:06".into(), "A".into()),
            ("BB:BB:BB:BB:BB:06".into(), "B".into()),
        ]),
        registered: AtomicBool::new(true),
    });
    let mut settings = fast_settings();
    settings.check_ttl_s = 60.0; // confirmed entries are not re-probed
    let (m, losses) = monitor(settings, Arc::clone(&probe), Arc::clone(&view));
    assert!(m.start());
    assert!(wait_until(3.0, || probe.calls.lock().unwrap().len() >= 2));
    // B leaves the view (a BlueZ-reported disconnect already handled
    // It): the monitor must not synthesize a second loss.
    view.connected
        .lock()
        .unwrap()
        .retain(|(m, _)| m != "BB:BB:BB:BB:BB:06");
    std::thread::sleep(Duration::from_millis(200));
    m.stop();
    assert!(
        losses
            .losses
            .lock()
            .unwrap()
            .iter()
            .all(|m| m != "BB:BB:BB:BB:BB:06"),
        "a device that left the view must never be reported by the monitor"
    );
}

// ---------------------------------------------------------------------------
// Pacing
// ---------------------------------------------------------------------------

#[test]
fn idle_pacing_applies_when_nothing_is_registered() {
    // No registered devices → the idle sleep paces the loop: within
    // 300 ms at idle_sleep 0.2, the view is read at most a handful of
    // Times (a busy loop would read it thousands of times).
    struct CountingView {
        reads: AtomicU64,
        connected: Mutex<Vec<(String, String)>>,
    }
    impl ConnectedView for CountingView {
        fn connected(&self) -> Vec<(String, String)> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.connected.lock().unwrap().clone()
        }
        fn any_registered(&self) -> bool {
            false
        }
    }
    let probe = Arc::new(ScriptProbe::new(vec![]));
    let view = Arc::new(CountingView {
        reads: AtomicU64::new(0),
        connected: Mutex::new(vec![]),
    });
    let mut settings = fast_settings();
    settings.idle_sleep_s = 0.2;
    let (m, _losses) = monitor(settings, probe, view.clone());
    assert!(m.start());
    std::thread::sleep(Duration::from_millis(300));
    m.stop();
    let reads = view.reads.load(Ordering::SeqCst);
    assert!(
        reads <= 4,
        "idle pacing must keep the loop slow (view reads: {reads})"
    );
    assert!(reads >= 1, "at least one pass must have run");
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

#[test]
fn start_is_idempotent_and_stop_is_bounded() {
    let probe = Arc::new(ScriptProbe::new(vec![]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![]),
        registered: AtomicBool::new(false),
    });
    let (m, _) = monitor(fast_settings(), probe, view);
    assert!(m.start());
    assert!(!m.start(), "a second start while running must be refused");
    let t0 = Instant::now();
    assert!(m.stop(), "stop must join the worker in time");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "the join must respect MONITOR.JOIN_TIMEOUT"
    );
    // Stopping twice stays a no-op success.
    assert!(m.stop());
    // And a fresh start works after the stop.
    assert!(m.start());
    m.stop();
}

#[test]
fn stopping_interrupts_a_pending_sleep_immediately() {
    // Active_sleep 30 s: stop must NOT wait for the sleep to run
    // Out — the condvar wakes the worker at once.
    let probe = Arc::new(ScriptProbe::new(vec![]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![]),
        registered: AtomicBool::new(false),
    });
    let mut settings = fast_settings();
    settings.idle_sleep_s = 30.0;
    settings.active_sleep_s = 30.0;
    let (m, _) = monitor(settings, probe, view);
    assert!(m.start());
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    assert!(m.stop());
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "stop must interrupt the pending sleep (took {:?})",
        t0.elapsed()
    );
}

#[test]
fn a_panic_in_one_pass_never_kills_the_loop() {
    // A probe that panics: the pass is caught, logged, and the loop
    // Keeps running (the next pass confirms normally).
    struct PanicThenConfirm {
        panics: AtomicU64,
        confirmed: AtomicBool,
    }
    impl HealthProbe for PanicThenConfirm {
        fn probe(&self, _mac: &str) -> ProbeOutcome {
            if self.panics.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("scripted probe panic");
            }
            self.confirmed.store(true, Ordering::SeqCst);
            ProbeOutcome::Connected
        }
    }
    let probe = Arc::new(PanicThenConfirm {
        panics: AtomicU64::new(0),
        confirmed: AtomicBool::new(false),
    });
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:AA:AA:AA:AA:07".into(), "Left Aid".into())]),
        registered: AtomicBool::new(true),
    });
    let (m, losses) = monitor(fast_settings(), probe.clone(), view);
    assert!(m.start());
    assert!(
        wait_until(3.0, || probe.confirmed.load(Ordering::SeqCst)),
        "the loop must survive the panicking pass and probe again"
    );
    m.stop();
    assert!(losses.losses.lock().unwrap().is_empty());
}

#[test]
fn zero_pacing_disables_the_monitor() {
    let probe = Arc::new(ScriptProbe::new(vec![]));
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![]),
        registered: AtomicBool::new(false),
    });
    let mut settings = fast_settings();
    settings.active_sleep_s = 0.0;
    settings.idle_sleep_s = 0.0;
    let (m, _) = monitor(settings, probe, view);
    assert!(!m.start(), "both sleeps at zero disables the monitor");
    assert!(m.stop());
}

// ---------------------------------------------------------------------
// MONITOR.ENABLED — the master switch
// ---------------------------------------------------------------------
// The gate decision is the pub helper: the registered default, the
// Explicit overrides and the precedence (ENV > file > registry) are
// Exercised against the real resolver, exactly as wire_connection_health
// Consumes them.

/// One scripted probe interaction: (the probe label, the device, the
/// per-round outcomes, the final outcome).
type ProbeScript = Vec<(&'static str, String, Vec<ProbeOutcome>, ProbeOutcome)>;

#[test]
fn monitor_enabled_defaults_to_false() {
    // No env, no file: the registry default (false) must flow through.
    let r = resolver(&[], &[]);
    assert!(
        !(asha_app::app::connection_health::monitor_enabled(&r)),
        "MONITOR.ENABLED must default to false"
    );
}

#[test]
fn monitor_enabled_explicit_false_stays_disabled() {
    let r = resolver(&[], &[("MONITOR.ENABLED", serde_json::Value::Bool(false))]);
    assert!(
        !(asha_app::app::connection_health::monitor_enabled(&r)),
        "an explicit file value of false keeps the subsystem disabled"
    );
}

#[test]
fn monitor_enabled_explicit_true_enables() {
    let r = resolver(&[], &[("MONITOR.ENABLED", serde_json::Value::Bool(true))]);
    assert!(
        asha_app::app::connection_health::monitor_enabled(&r),
        "an explicit file value of true enables the subsystem"
    );
}

#[test]
fn monitor_enabled_env_overrides_a_false_file_value() {
    // The standard precedence: ENV beats the loaded file tier.
    let r = resolver(
        &[("ASHA_MONITOR_ENABLED", "true")],
        &[("MONITOR.ENABLED", serde_json::Value::Bool(false))],
    );
    assert!(
        asha_app::app::connection_health::monitor_enabled(&r),
        "ASHA_MONITOR_ENABLED=true must win over a false file value"
    );
}

#[test]
fn monitor_enabled_unparseable_value_is_the_safe_disabled_default() {
    // A type-mismatched value must not panic the gate or enable the
    // Subsystem: false is the safe default on every failure mode.
    let r = resolver(
        &[],
        &[("MONITOR.ENABLED", serde_json::Value::from("garbage"))],
    );
    assert!(
        !(asha_app::app::connection_health::monitor_enabled(&r)),
        "an unparseable MONITOR.ENABLED value disables the subsystem"
    );
}

// -------------------------------------------: the poke-able pacing

struct CountingProbe {
    calls: std::sync::atomic::AtomicUsize,
}

impl HealthProbe for CountingProbe {
    fn probe(&self, _mac: &str) -> ProbeOutcome {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ProbeOutcome::Connected
    }
}

#[test]
fn a_poke_wakes_the_idle_pacing_at_once() {
    //: while idle the pacing sleep is a condvar wait; the
    // App's poke (a device-set change) wakes the loop within the test
    // Bound instead of sleeping out the 10 s idle window.
    let probe = Arc::new(CountingProbe {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let view = Arc::new(ScriptView {
        connected: Mutex::new(Vec::new()),
        registered: AtomicBool::new(false),
    });
    let (m, _losses) = monitor(
        ConnectionMonitorSettings {
            active_sleep_s: 10.0,
            idle_sleep_s: 10.0,
            check_ttl_s: 0.0,
            join_timeout_s: 2.0,
            loss_confirmation_checks: 1,
        },
        Arc::clone(&probe),
        Arc::clone(&view),
    );
    assert!(m.start());
    // Idle: nothing happens (no device connected — no probe, no CPU).
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(probe.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    // A device registers + connects; the poke must produce a probe
    // Within the bound — the pacing window is 10 s, so the poke is
    // The only path that can run the pass this fast.
    view.registered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    view.connected
        .lock()
        .unwrap()
        .push(("AA:BB:CC:DD:EE:01".into(), "LeftAid".into()));
    m.poke();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while probe.calls.load(std::sync::atomic::Ordering::SeqCst) == 0
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        probe.calls.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the poke must wake the idle monitor"
    );
    assert!(m.stop());
}

#[test]
fn stop_is_still_bounded_after_the_poke_change() {
    // The pacing sleep waits on the wake latch now; stop notifies
    // It — a 10 s active window must still join inside the budget.
    let probe = Arc::new(CountingProbe {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let view = Arc::new(ScriptView {
        connected: Mutex::new(vec![("AA:BB:CC:DD:EE:02".into(), "RightAid".into())]),
        registered: AtomicBool::new(true),
    });
    let (m, _losses) = monitor(
        ConnectionMonitorSettings {
            active_sleep_s: 10.0,
            idle_sleep_s: 10.0,
            check_ttl_s: 0.0,
            join_timeout_s: 2.0,
            loss_confirmation_checks: 1,
        },
        Arc::clone(&probe),
        view,
    );
    assert!(m.start());
    let t0 = std::time::Instant::now();
    assert!(m.stop());
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
}
