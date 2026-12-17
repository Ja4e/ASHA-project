// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connection-health monitor (; the Python
//! `bluetooth/connection_monitor.py` port).
//!
//! The event-driven BlueZ monitor (asha-bluetooth's `monitor.rs`)
//! Reports disconnects through `InterfacesRemoved` /
//! `PropertiesChanged` — but a missed signal (a D-Bus hiccup, a
//! Daemon-side state change outside the watched interfaces) would
//! Leave the application believing a dead link is alive. The Python
//! Manager ran a belt-and-braces poller for exactly this class; this
//! Module restores it on the same terms:
//!
//! * each pass walks the CONNECTED devices of the coordinator's
//!   authoritative state and probes the backend over D-Bus
//!   (`Device1.Connected`, the same verification the connector uses);
//! * `MONITOR.CHECK_TTL` (5 s) suppresses re-verification of a
//!   recently confirmed address (a "last verified-connected"
//!   timestamp — updated only AFTER a confirming probe, so a rapid
//!   disconnect/reconnect between passes is still caught);
//! * `MONITOR.LOSS_CONFIRMATION_CHECKS` (2) consecutive non-confirming
//!   probes within ONE pass are required before a loss is reported —
//!   a single flaky read never drops a device;
//! * a probe that cannot answer (backend error/panic) is UNKNOWN,
//!   never a loss: the device and its timestamp are left untouched
//!   and the next pass retries (connection_monitor.py:100-109);
//! * a confirmed loss is reported through the SAME
//!   `ManagerEvent::DeviceDisconnected` path the BlueZ monitor uses
//!   (`App::handle_event`): the coordinator's idempotent
//!   `on_disconnected` owns the teardown, reconnect scheduling and
//!   bus publication — there is no second recovery coordinator here;
//! * pacing: `MONITOR.ACTIVE_SLEEP` (10 s) while any device is
//!   registered, `MONITOR.IDLE_SLEEP` (1 s) otherwise — the sleep is
//!   interruptible, so `MONITOR.JOIN_TIMEOUT` (5 s) bounds shutdown;
//! * stale bookkeeping is pruned every pass (entries for macs no
//!   longer in the connected view), so RPA churn cannot leak entries.
//!
//! The monitor never initiates recovery itself: it only synthesizes
//! The disconnect event, after which the existing coordinator /
//! Stream-control / ACL-recovery machinery runs exactly as for a
//! BlueZ-reported disconnect (the ACL-recovery engine's
//! Expects-disconnect gate and the removal policy apply unchanged).

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::logging::Logger;

// ---------------------------------------------------------------------------
// Settings (MONITOR.* — wiring.py:911-915)
// ---------------------------------------------------------------------------

/// The connection-monitor settings (Python
/// `ConnectionMonitorSettings`): the five MONITOR.* keys.
#[derive(Debug, Clone)]
pub struct ConnectionMonitorSettings {
    pub active_sleep_s: f64,
    pub idle_sleep_s: f64,
    pub check_ttl_s: f64,
    pub join_timeout_s: f64,
    pub loss_confirmation_checks: u32,
}

impl Default for ConnectionMonitorSettings {
    fn default() -> Self {
        // The registry defaults (config/settings/asha.py:228-233).
        Self {
            active_sleep_s: 10.0,
            idle_sleep_s: 1.0,
            check_ttl_s: 5.0,
            join_timeout_s: 5.0,
            loss_confirmation_checks: 2,
        }
    }
}

/// `MONITOR.ENABLED` (default false): the master switch over the
/// Connection-health subsystem, resolved once at startup. The single
/// Construction path for the decision — `wire_connection_health`
/// Gates on this, so the default (and every override) lives in the
/// Registry, never in application code. An unparseable value is a
/// Disabled value: `false` is the safe default on every failure
/// Mode, matching the registered default.
pub fn monitor_enabled(resolver: &asha_config::resolver::ConfigResolver) -> bool {
    resolver
        .get(
            "MONITOR.ENABLED",
            asha_config::TypeHint::Bool,
            None,
            None,
            None,
        )
        .as_bool()
        .unwrap_or(false)
}

impl ConnectionMonitorSettings {
    /// Resolve the five keys through the real resolver. Coercion
    /// Failures and unregistered spellings fall back to the registry
    /// Default (never a consumer-side literal).
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let getf = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::Float, registered, None, None)
                .as_f64()
        };
        let geti = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::Int, registered, None, None)
                .as_i64()
        };
        let d = Self::default();
        Self {
            active_sleep_s: getf("MONITOR.ACTIVE_SLEEP")
                .unwrap_or(d.active_sleep_s)
                .max(0.0),
            idle_sleep_s: getf("MONITOR.IDLE_SLEEP")
                .unwrap_or(d.idle_sleep_s)
                .max(0.0),
            check_ttl_s: getf("MONITOR.CHECK_TTL").unwrap_or(d.check_ttl_s).max(0.0),
            join_timeout_s: getf("MONITOR.JOIN_TIMEOUT")
                .unwrap_or(d.join_timeout_s)
                .max(0.0),
            loss_confirmation_checks: geti("MONITOR.LOSS_CONFIRMATION_CHECKS")
                .unwrap_or(d.loss_confirmation_checks as i64)
                .max(1) as u32,
        }
    }
}

// ---------------------------------------------------------------------------
// Boundaries (the Python's backend / device_manager / event_bus)
// ---------------------------------------------------------------------------

/// One probe's outcome. The Python's backend could answer (bool) or
/// Raise (unknown); the Rust boundary makes the tri-state explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The backend confirmed the device is connected.
    Connected,
    /// The backend answered: not connected (the object is gone or
    /// Reports Connected=false) — counts toward loss confirmation.
    NotConfirmed,
    /// The probe could not answer (backend error): state unknown,
    /// NEVER treated as lost (connection_monitor.py:100-109).
    Unknown,
}

/// The backend probe (Python `backend.is_connected`).
pub trait HealthProbe: Send + Sync {
    fn probe(&self, mac: &str) -> ProbeOutcome;
}

/// The connected-device view (Python `device_manager.list_connected`
/// + the primary/secondary counts that pace active vs idle).
pub trait ConnectedView: Send + Sync {
    /// (mac, name) of every device the authoritative state currently
    /// Believes connected.
    fn connected(&self) -> Vec<(String, String)>;
    /// Whether any device is registered (primary or secondary) — the
    /// Active-sleep pacing condition (connection_monitor.py:122-126).
    fn any_registered(&self) -> bool;
}

/// The loss reporter: one confirmed connection loss (Python
/// `device_manager.remove` + `DeviceDisconnected` publication).
pub trait LossReport: Send + Sync {
    fn report_loss(&self, mac: &str, name: &str);
}

// ---------------------------------------------------------------------------
// The monitor
// ---------------------------------------------------------------------------

/// Lifecycle state: the worker handle and its stop latch (each
/// `start` session owns its own; a stopping worker never observes a
/// Replacement session's flag — the Python's per-session `stop`
/// Event).
struct Lifecycle {
    stop: Arc<(Mutex<bool>, Condvar)>,
    ///: the poke latch — the app notifies it when the device
    /// Set changes so the pacing sleep ends at once and the loop
    /// Re-evaluates active-vs-idle (a registration while idle wakes
    /// The monitor instead of sleeping out the idle window; `stop`
    /// Notifies the same condvar, keeping the bounded-join contract).
    wake: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// The connection-health monitor: one worker thread, per-device TTL
/// Bookkeeping, loss confirmation before any report.
pub struct ConnectionHealthMonitor {
    settings: ConnectionMonitorSettings,
    probe: Arc<dyn HealthProbe>,
    view: Arc<dyn ConnectedView>,
    report: Arc<dyn LossReport>,
    logger: Logger,
    lifecycle: Mutex<Lifecycle>,
}

impl ConnectionHealthMonitor {
    pub fn new(
        settings: ConnectionMonitorSettings,
        probe: Arc<dyn HealthProbe>,
        view: Arc<dyn ConnectedView>,
        report: Arc<dyn LossReport>,
        logger: Logger,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            probe,
            view,
            report,
            logger,
            lifecycle: Mutex::new(Lifecycle {
                stop: Arc::new((Mutex::new(false), Condvar::new())),
                wake: Arc::new((Mutex::new(false), Condvar::new())),
                worker: None,
            }),
        })
    }

    /// Start the worker (Python `start`): `false` when one is already
    /// Running, when pacing is disabled (both sleeps zero), or when
    /// The thread cannot spawn. A failed spawn clears the session.
    pub fn start(self: &Arc<Self>) -> bool {
        let mut lc = self.lifecycle.lock_recover();
        if lc.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return false;
        }
        if self.settings.active_sleep_s <= 0.0 && self.settings.idle_sleep_s <= 0.0 {
            self.logger.info(
                "[HEALTH] connection monitor disabled: ACTIVE_SLEEP and IDLE_SLEEP are both 0",
            );
            return false;
        }
        // A fresh session: its own stop latch + poke latch.
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        lc.stop = Arc::clone(&stop);
        lc.wake = Arc::clone(&wake);
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("asha-connection-health".into())
            .spawn(move || {
                // The session returns only on stop; when the monitor
                // Is already gone the weak upgrade fails and the
                // Worker exits at once.
                if let Some(monitor) = weak.upgrade() {
                    monitor.run_session(&stop, &wake);
                }
            });
        match spawned {
            Ok(handle) => {
                lc.worker = Some(handle);
                self.logger.info(&format!(
                    "[HEALTH] connection monitor started (active {} s, idle {} s, ttl {} s, \
                     {} confirmation check(s), join {} s)",
                    self.settings.active_sleep_s,
                    self.settings.idle_sleep_s,
                    self.settings.check_ttl_s,
                    self.settings.loss_confirmation_checks,
                    self.settings.join_timeout_s
                ));
                true
            }
            Err(e) => {
                // Never forget a worker that started before reporting
                // Failure (the Python's start contract).
                if let Some(w) = lc.worker.take() {
                    let _ = w.join();
                }
                self.logger
                    .error(&format!("[HEALTH] connection monitor spawn failed: {e}"));
                false
            }
        }
    }

    /// One worker session (Python `_loop`): passes until stopped,
    /// Sleeping active or idle between them. A panicking pass is
    /// Caught and logged — the loop itself never dies silently.
    fn run_session(&self, stop: &Arc<(Mutex<bool>, Condvar)>, wake: &Arc<(Mutex<bool>, Condvar)>) {
        let mut last_check: HashMap<String, Instant> = HashMap::new();
        let mut failing = false;
        loop {
            if is_stopped(stop) {
                return;
            }
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.one_pass(stop, &mut last_check)
            })) {
                Ok(()) => failing = false,
                Err(_) => {
                    if failing {
                        self.logger
                            .debug("[HEALTH] connection pass still failing after a panic");
                    } else {
                        failing = true;
                        self.logger.warn(
                            "[HEALTH] connection pass panicked; will retry next interval \
                             (the loop stays up)",
                        );
                    }
                }
            }
            let sleep_s = if self.view.any_registered() {
                self.settings.active_sleep_s
            } else {
                self.settings.idle_sleep_s
            };
            //: the pacing sleep is poke-able — the app
            // Notifies `wake` on device-set changes, so the loop
            // Re-evaluates its pacing at once instead of sleeping out
            // The window; stop notifies the same latch.
            match pacing_sleep(stop, wake, sleep_s) {
                None => return,
                Some(true) => continue,
                Some(false) => {}
            }
        }
    }

    /// One collection pass (the Python `_loop` body). Returns early
    /// (the pass is abandoned, bookkeeping intact) once stopped.
    fn one_pass(
        &self,
        stop: &Arc<(Mutex<bool>, Condvar)>,
        last_check: &mut HashMap<String, Instant>,
    ) {
        let now = Instant::now();
        let connected = self.view.connected();
        // Stale-entry pruning: a "last verified-connected" timestamp is
        // Only meaningful for a CURRENTLY connected mac (the Python's
        // Reconciliation comment — one leaked entry per RPA churn
        // Generation otherwise).
        let connected_macs: Vec<String> = connected.iter().map(|(m, _)| m.clone()).collect();
        last_check.retain(|mac, _| connected_macs.iter().any(|m| m == mac));
        for (mac, name) in connected {
            // TTL: a recently VERIFIED address is not re-probed.
            if let Some(last) = last_check.get(&mac) {
                if now.duration_since(*last).as_secs_f64() < self.settings.check_ttl_s {
                    continue;
                }
            }
            // Loss confirmation: up to N probes within this pass; a
            // Confirming probe stops the sequence. Stopping between
            // Probes abandons the pass (timestamp untouched).
            let mut confirmed = false;
            let mut unknown = false;
            for _ in 0..self.settings.loss_confirmation_checks {
                if is_stopped(stop) {
                    return;
                }
                match self.probe_probe(&mac) {
                    ProbeOutcome::Connected => {
                        confirmed = true;
                        break;
                    }
                    ProbeOutcome::NotConfirmed => {}
                    ProbeOutcome::Unknown => {
                        // One device whose check cannot answer is
                        // UNKNOWN, never lost: keep the timestamp,
                        // Keep checking the remaining devices.
                        unknown = true;
                        break;
                    }
                }
            }
            if unknown {
                self.logger.error(&format!(
                    "[HEALTH] connection check for {name} failed (state unknown, not \
                     treated as lost)"
                ));
                continue;
            }
            if !confirmed {
                self.logger.warn(&format!(
                    "[HEALTH] {name} connection not confirmed after {} check(s); reporting \
                     the loss through the disconnect path",
                    self.settings.loss_confirmation_checks
                ));
                last_check.remove(&mac);
                self.report.report_loss(&mac, &name);
                continue;
            }
            // Only a CONFIRMED probe refreshes the timestamp: updating
            // Before checking would hide a rapid disconnect/reconnect.
            last_check.insert(mac, now);
        }
    }

    /// The probe call, panic-guarded (the Python's per-device
    /// Try/except): a panicking probe is an UNKNOWN answer.
    fn probe_probe(&self, mac: &str) -> ProbeOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.probe.probe(mac))) {
            Ok(outcome) => outcome,
            Err(_) => ProbeOutcome::Unknown,
        }
    }

    ///: wake the pacing sleep at once — the app calls this
    /// When the device set changes (a registration while idle, a
    /// Disconnect while active). The next pass re-evaluates the
    /// Active-vs-idle pacing; the monitor is otherwise unchanged.
    pub fn poke(&self) {
        let wake = Arc::clone(&self.lifecycle.lock_recover().wake);
        let (flag, cv) = &*wake;
        *flag.lock_recover() = true;
        cv.notify_all();
    }

    /// Stop the worker (Python `stop`): request cancellation, join
    /// With `MONITOR.JOIN_TIMEOUT`, warn when the worker remains.
    /// Returns true when the worker exited within the timeout.
    pub fn stop(&self) -> bool {
        let (stop, wake, worker) = {
            let mut lc = self.lifecycle.lock_recover();
            (Arc::clone(&lc.stop), Arc::clone(&lc.wake), lc.worker.take())
        };
        // Request cancellation: the stop flag plus BOTH condvars —
        // The pacing sleep waits on the wake latch, so notifying only
        // The stop condvar would leave the worker sleeping out its
        // Current window and break the bounded-join contract.
        {
            let (flag, cv) = &*stop;
            *flag.lock_recover() = true;
            cv.notify_all();
        }
        {
            let (_, cv) = &*wake;
            cv.notify_all();
        }
        let Some(worker) = worker else {
            return true;
        };
        // Bounded join: race the join against MONITOR.JOIN_TIMEOUT
        // (stable `join` has no timeout form). The joiner thread is
        // Detached: it exits as soon as the worker does (the worker
        // Only ever returns on the stop flag or its own weak-upgrade
        // Failure, so nothing is left blocking indefinitely).
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        // Named + failure-logged (Task 6): a join-race helper failing
        // to spawn makes the join look wedged forever; it must be loud.
        let _join_race = asha_core::worker::spawn_worker_or_log(
            "asha-connhealth-join-race",
            "report the connection-health worker's exit within the join budget",
            move || {
                let _ = worker.join();
                let _ = done_tx.send(());
            },
        );
        let joined = done_rx
            .recv_timeout(Duration::from_secs_f64(self.settings.join_timeout_s))
            .is_ok();
        if !joined {
            // A worker that outlived its join budget stays owned by
            // Its own weak reference (never joined again, never
            // Blocking shutdown).
            self.logger.warn(&format!(
                "[HEALTH] connection monitor did not stop within {:.3}s; worker remains owned",
                self.settings.join_timeout_s
            ));
            return false;
        }
        true
    }
}

fn is_stopped(stop: &Arc<(Mutex<bool>, Condvar)>) -> bool {
    *stop.0.lock_recover()
}

/// Python `stop.wait(sleep_time)`: interruptible sleep, `false` when
/// The stop flag fired.
///: the interruptible, poke-able pacing sleep. Returns
/// `None` when stopped, `Some(true)` when poked (the device set
/// Changed — re-evaluate the pacing at once), `Some(false)` when the
/// Full sleep elapsed. Bounded slices keep stop observable even if a
/// Notify were ever lost (each slice is a kernel sleep).
fn pacing_sleep(
    stop: &Arc<(Mutex<bool>, Condvar)>,
    wake: &Arc<(Mutex<bool>, Condvar)>,
    seconds: f64,
) -> Option<bool> {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds.max(0.001));
    loop {
        if is_stopped(stop) {
            return None;
        }
        let now = Instant::now();
        if now >= deadline {
            return Some(false);
        }
        let (flag, cv) = &**wake;
        let mut guard = flag.lock_recover();
        if *guard {
            *guard = false;
            return Some(true);
        }
        let bound = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(250));
        let (g, _timed_out) = cv
            .wait_timeout(guard, bound)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(g);
    }
}
