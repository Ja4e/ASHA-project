// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single-flight, generation-guarded `Device1.Connect` coordination.
//!
//! Requirements encoded here:
//!
//! * at most one outstanding `Connect` operation per device;
//! * no `Connect` is ever dispatched while the adapter is not READY
//!   (`Powered=false`, unavailable or transitional);
//! * a D-Bus reply timeout does NOT make the operation a definitive
//!   failure: the underlying call keeps running in its own waiter and
//!   subsequent callers reconcile against its outcome and the
//!   authoritative BlueZ `Connected` state — they never stack a second
//!   `Connect`;
//! * `InProgress` is treated as unresolved and reconciled against
//!   `Connected` for the in-progress window; no second `Connect` is
//!   dispatched while unresolved;
//! * adapter generation changes invalidate pending/open operations and
//!   reject stale asynchronous completions without mutating state.

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::ObjectPath;
use zbus::DBusError;

use crate::adapter_power::{AdapterPower, AdapterPowerSnapshot, AdapterPowerState};
use crate::connect_failure::{classify_error, ConnectFailure, ConnectFailureKind};
use crate::resolver::Resolver;
use crate::settings::DbusSettings;

const RECHECK_STEP: Duration = Duration::from_millis(150);

#[derive(Debug, Clone)]
enum Phase {
    Idle,
    Pending {
        op_id: u64,
        generation: u64,
        waiters: u32,
        /// Whether BlueZ already reported Connected=true BEFORE this
        /// Connect call was dispatched. An already-connected property
        /// is not evidence that THIS call succeeded (a failing Connect
        /// must still reconcile its real reply/terminal error).
        started_connected: bool,
    },
    /// The authoritative `Connected` state confirmed the pending call
    /// before its D-Bus reply arrived. The slot stays occupied until the
    /// actual call thread completes (one outstanding operation).
    PendingConnected {
        op_id: u64,
        generation: u64,
        waiters: u32,
    },
    /// The Connect call ended with an uncertain `InProgress` answer and
    /// is being reconciled against BlueZ `Connected` until `deadline`.
    Unresolved {
        generation: u64,
        kind: ConnectFailureKind,
        detail: String,
        deadline: Instant,
        waiters: u32,
    },
    /// A definitive failure whose reply is being re-checked against
    /// `Connected` before it is allowed to escalate (existing policy).
    Reconciling {
        generation: u64,
        failure: ConnectFailure,
        deadline: Instant,
        waiters: u32,
    },
    /// Result broadcast to every waiter currently registered in the
    /// phase; when all have acknowledged the phase becomes Idle.
    Completed {
        result: Result<(), ConnectFailure>,
        waiters: u32,
    },
}

impl Phase {
    fn waiters(&self) -> u32 {
        match self {
            Self::Pending { waiters, .. }
            | Self::PendingConnected { waiters, .. }
            | Self::Unresolved { waiters, .. }
            | Self::Reconciling { waiters, .. }
            | Self::Completed { waiters, .. } => *waiters,
            Self::Idle => 0,
        }
    }
}

struct Slot {
    phase: Mutex<Phase>,
    cv: Condvar,
}

impl Slot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            phase: Mutex::new(Phase::Idle),
            cv: Condvar::new(),
        })
    }

    /// Transition an ACTIVE phase to Completed (capturing the active
    /// waiter count), then wake all waiters. Never overwrites a result
    /// that was already settled (e.g. a generation invalidation that
    /// raced a reconciliation check).
    fn settle(&self, result: Result<(), ConnectFailure>) -> u32 {
        let mut phase = self.phase.lock_recover();
        match &*phase {
            Phase::Idle | Phase::Completed { .. } => return 0,
            _ => {}
        }
        let waiters = phase.waiters();
        let remaining = waiters;
        *phase = if waiters > 0 {
            Phase::Completed { result, waiters }
        } else {
            Phase::Idle
        };
        self.cv.notify_all();
        remaining
    }
}

#[cfg(test)]
type BeforeFinalProbeHook = Box<dyn FnOnce() + Send + 'static>;

/// Runtime resources used by the background Connect call thread.
#[derive(Clone)]
struct CallRuntime {
    conn: BlockingConnection,
    resolver: Arc<Resolver>,
    settings: DbusSettings,
    adapter_power: Arc<AdapterPower>,
    /// Unit-test-only deterministic hook placed after path/proxy
    /// preparation and immediately before the final authoritative
    /// adapter probe. Production builds have no hook.
    #[cfg(test)]
    before_final_probe: Arc<Mutex<Vec<BeforeFinalProbeHook>>>,
}

impl CallRuntime {
    fn read_device_connected(&self, path: &str) -> Option<bool> {
        let conn = self.conn.clone();
        let service = self.settings.service_name.clone();
        let device_iface = self.settings.device_iface.clone();
        let path = path.to_owned();
        crate::gatt::GattClient::with_timeout(1.0, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service,
                ObjectPath::try_from(path.as_str())?,
                "org.freedesktop.DBus.Properties",
            )?;
            let reply = proxy.call_method("Get", &(device_iface, "Connected"))?;
            let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
            Ok(bool::try_from(value)?)
        })
        .ok()
    }

    fn device_path(&self, mac: &str) -> Option<String> {
        self.resolver.resolve_device_path(mac)
    }

    fn connected_now(&self, mac: &str) -> bool {
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            return false;
        };
        self.read_device_connected(&path) == Some(true)
    }

    fn probe_adapter_snapshot(&self) -> AdapterPowerSnapshot {
        let snapshot = self.adapter_power.snapshot();
        if snapshot.adapter_path.is_none() && !snapshot.available && snapshot.generation > 0 {
            // Adapter object removed/unavailable: no fallback default
            // path probe can reassert readiness until an adapter event.
            return snapshot;
        }
        let path = snapshot
            .adapter_path
            .unwrap_or_else(|| format!("/org/bluez/{}", self.settings.default_adapter));
        let conn = self.conn.clone();
        let settings = self.settings.clone();
        let probe_path = path.clone();
        let timeout = self.settings.adapter_property_timeout_s.max(0.001);
        let result = crate::gatt::GattClient::with_timeout(timeout, move || {
            crate::discovery::adapter_properties_with_settings(&conn, &probe_path, &settings)
        });
        match result {
            Ok(props) => {
                self.adapter_power.observe_properties(
                    Some(path),
                    Some(&props),
                    "connect-live-probe",
                );
            }
            Err(_) => {
                self.adapter_power
                    .observe_properties(Some(path), None, "connect-live-probe");
            }
        }
        self.adapter_power.snapshot()
    }

    fn run_connect(&self, mac: &str, op_id: u64, generation: u64) -> Result<(), ConnectFailure> {
        let attempts = self.settings.connect_path_resolve_attempts.max(1);
        for attempt in 1..=attempts {
            // Fast pre-check before doing path resolution work.
            let snapshot = self.probe_adapter_snapshot();
            if snapshot.generation != generation || snapshot.state != AdapterPowerState::Ready {
                return Err(not_ready_failure(&snapshot, "before Connect dispatch"));
            }
            let Some(path) = self.device_path(mac) else {
                return Err(ConnectFailure {
                    kind: ConnectFailureKind::Vanished,
                    detail: format!(
                        "org.freedesktop.DBus.Error.UnknownObject: no Device1 object for {mac}"
                    ),
                });
            };
            let obj_path = match ObjectPath::try_from(path.clone()) {
                Ok(p) => p,
                Err(e) => {
                    return Err(ConnectFailure {
                        kind: ConnectFailureKind::Refused,
                        detail: e.to_string(),
                    })
                }
            };
            let proxy = match zbus::blocking::Proxy::new(
                &self.conn,
                self.settings.service_name.clone(),
                obj_path,
                self.settings.device_iface.clone(),
            ) {
                Ok(p) => p,
                Err(e) => {
                    return Err(ConnectFailure {
                        kind: ConnectFailureKind::Refused,
                        detail: e.to_string(),
                    })
                }
            };
            #[cfg(test)]
            {
                let hook = self.before_final_probe.lock_recover().pop();
                if let Some(hook) = hook {
                    hook();
                }
            }
            // FINAL authoritative check immediately before dispatch,
            // after every path/proxy preparation step that could take a
            // D-Bus round trip: a power transition during preparation
            // must prevent Device1.Connect from being issued.
            let final_snapshot = self.probe_adapter_snapshot();
            if final_snapshot.generation != generation
                || final_snapshot.state != AdapterPowerState::Ready
            {
                return Err(not_ready_failure(
                    &final_snapshot,
                    "at final check before Connect dispatch",
                ));
            }
            let current_generation = self.adapter_power.generation();
            if current_generation != generation || !self.adapter_power.is_ready() {
                let snapshot = self.adapter_power.snapshot();
                return Err(not_ready_failure(
                    &snapshot,
                    "at final pre-dispatch generation check",
                ));
            }
            tracing::info!(
                "[BT-DEVICE] Connection dispatched: {mac} ({path}) generation={generation} op={op_id}"
            );
            match proxy.call_method("Connect", &()) {
                Ok(_) => {
                    // Re-read authoritative adapter state after the call:
                    // a power transition while the reply was pending makes
                    // this completion stale (the gate also checks the
                    // generation under its lock before mutating state).
                    let after = self.probe_adapter_snapshot();
                    if after.generation != generation || after.state != AdapterPowerState::Ready {
                        tracing::warn!(
                            "[BT-CONNECT] stale completion rejected mac={mac} op={op_id} \
                             generation={generation}->{} state={} (target=post-Connect)",
                            after.generation,
                            after.state
                        );
                        return Err(not_ready_failure(&after, "stale Connect completion"));
                    }
                    tracing::info!(
                        "[BT-DEVICE] Connection result: {mac} Connect succeeded (generation={generation})"
                    );
                    return Ok(());
                }
                Err(error) => {
                    let (name, message) = error_parts(&error);
                    let rendered = format!("{}", crate::gatt::CallFailure::Zbus(error));
                    let missing = self.settings.is_missing_object(&name, &message)
                        || self.settings.is_missing_object(&rendered, "");
                    if missing {
                        self.resolver
                            .drop_resolved_path_if_missing(mac, &path, &name, &message);
                        if attempt < attempts {
                            tracing::warn!(
                                "[BT-DEVICE] {mac}: the resolved object went missing \
                                 ({rendered}); dropping the stale path and re-resolving \
                                 (attempt {attempt}/{attempts}, \
                                 DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS)"
                            );
                            continue;
                        }
                    }
                    tracing::warn!(
                        "[BT-DEVICE] Connection result: {mac} Connect failed: {rendered} \
                         (retry governed by the dispatch policy)"
                    );
                    let kind = if missing {
                        ConnectFailureKind::Vanished
                    } else {
                        classify_error(&name, &message)
                    };
                    return Err(ConnectFailure {
                        kind,
                        detail: rendered,
                    });
                }
            }
        }
        unreachable!("the loop returns on its last attempt")
    }
}

fn error_parts(error: &zbus::Error) -> (String, String) {
    match error {
        zbus::Error::MethodError(name, description, _) => {
            (name.to_string(), description.clone().unwrap_or_default())
        }
        zbus::Error::FDO(boxed) => (
            DBusError::name(&**boxed).to_string(),
            DBusError::description(&**boxed).unwrap_or("").to_owned(),
        ),
        _ => (String::new(), error.to_string()),
    }
}

fn not_ready_failure(snapshot: &AdapterPowerSnapshot, context: &str) -> ConnectFailure {
    ConnectFailure {
        kind: ConnectFailureKind::NotReady,
        detail: format!(
            "adapter not ready ({context}): state={} Powered={:?} PowerState={:?} generation={}",
            snapshot.state, snapshot.powered, snapshot.power_state, snapshot.generation
        ),
    }
}

fn stale_generation_failure(
    mac: &str,
    expected: u64,
    current: &AdapterPowerSnapshot,
) -> ConnectFailure {
    ConnectFailure {
        kind: ConnectFailureKind::NotReady,
        detail: format!(
            "adapter generation changed while {mac} Connect was pending ({expected}->{}); \
             outstanding operation invalidated",
            current.generation
        ),
    }
}

fn cancelled_failure() -> ConnectFailure {
    ConnectFailure {
        kind: ConnectFailureKind::Refused,
        detail: "Connect wait cancelled (worker stop/shutdown)".to_owned(),
    }
}

fn release_counted_waiter(slot: &Slot, counted: &mut bool) {
    if !*counted {
        return;
    }
    *counted = false;
    let mut phase = slot.phase.lock_recover();
    match &mut *phase {
        Phase::Pending { waiters, .. }
        | Phase::PendingConnected { waiters, .. }
        | Phase::Unresolved { waiters, .. }
        | Phase::Reconciling { waiters, .. } => {
            *waiters = waiters.saturating_sub(1);
        }
        Phase::Completed { waiters, .. } => {
            *waiters = waiters.saturating_sub(1);
            if *waiters == 0 {
                *phase = Phase::Idle;
            }
        }
        Phase::Idle => {}
    }
}

/// Per-device single-flight connection coordinator.
pub(crate) struct ConnectGate {
    adapter_power: Arc<AdapterPower>,
    runtime: CallRuntime,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    next_op: AtomicU64,
    connect_timeout_s: f64,
    recheck_s: f64,
    in_progress_recheck_s: f64,
}

impl ConnectGate {
    pub(crate) fn new(
        conn: BlockingConnection,
        resolver: Arc<Resolver>,
        settings: DbusSettings,
        adapter_power: Arc<AdapterPower>,
    ) -> Arc<Self> {
        let connect_timeout_s = settings.connect_timeout_s.max(0.001);
        let recheck_s = settings.connect_failure_recheck_s.max(0.0);
        let in_progress_recheck_s = settings.connect_in_progress_recheck_s.max(0.0);
        let runtime = CallRuntime {
            conn,
            resolver,
            settings,
            adapter_power: Arc::clone(&adapter_power),
            #[cfg(test)]
            before_final_probe: Arc::new(Mutex::new(Vec::new())),
        };
        let gate = Arc::new(Self {
            adapter_power,
            runtime,
            slots: Mutex::new(HashMap::new()),
            next_op: AtomicU64::new(1),
            connect_timeout_s,
            recheck_s,
            in_progress_recheck_s,
        });
        let weak = Arc::downgrade(&gate);
        gate.adapter_power.subscribe(move |snapshot| {
            if let Some(gate) = weak.upgrade() {
                gate.on_adapter_power_changed(snapshot);
            }
        });
        gate
    }

    fn slot(&self, key: &str) -> Arc<Slot> {
        let mut slots = self.slots.lock_recover();
        Arc::clone(slots.entry(key.to_owned()).or_insert_with(Slot::new))
    }

    /// Used by the monitor's device property handler to wake parked
    /// Connect waiters promptly on `Connected` changes.
    pub(crate) fn notify_device_event(&self) {
        let slots: Vec<Arc<Slot>> = self.slots.lock_recover().values().cloned().collect();
        for slot in slots {
            slot.cv.notify_all();
        }
    }

    pub(crate) fn probe_adapter_power_now(&self, _source: &'static str) -> AdapterPowerSnapshot {
        self.runtime.probe_adapter_snapshot()
    }

    fn on_adapter_power_changed(&self, snapshot: &AdapterPowerSnapshot) {
        let slots: Vec<(String, Arc<Slot>)> = self
            .slots
            .lock_recover()
            .iter()
            .map(|(k, s)| (k.clone(), Arc::clone(s)))
            .collect();
        for (mac, slot) in slots {
            let mut phase = slot.phase.lock_recover();
            let stale = match &*phase {
                Phase::Pending { generation, .. }
                | Phase::PendingConnected { generation, .. }
                | Phase::Unresolved { generation, .. }
                | Phase::Reconciling { generation, .. } => *generation != snapshot.generation,
                _ => false,
            };
            if !stale {
                continue;
            }
            let waiters = phase.waiters();
            let old_generation = match &*phase {
                Phase::Pending { generation, .. }
                | Phase::PendingConnected { generation, .. }
                | Phase::Unresolved { generation, .. }
                | Phase::Reconciling { generation, .. } => *generation,
                _ => snapshot.generation,
            };
            tracing::warn!(
                "[BT-CONNECT] pending/outstanding Connect invalidated mac={mac}: \
                 adapter generation {old_generation}->{} state={} (operation will not mutate new state)",
                snapshot.generation, snapshot.state
            );
            if waiters > 0 {
                *phase = Phase::Completed {
                    result: Err(stale_generation_failure(&mac, old_generation, snapshot)),
                    waiters,
                };
            } else {
                *phase = Phase::Idle;
            }
            slot.cv.notify_all();
        }
    }

    fn start_call(self: &Arc<Self>, key: &str, mac: &str, op_id: u64, generation: u64) {
        let gate = Arc::clone(self);
        let runtime = self.runtime.clone();
        let key_owned = key.to_owned();
        let mac_owned = mac.to_owned();
        let spawned = std::thread::Builder::new()
            .name(format!("asha-connect-{key}"))
            .spawn(move || {
                let result = runtime.run_connect(&mac_owned, op_id, generation);
                gate.complete(&key_owned, &mac_owned, op_id, generation, result);
            });
        if let Err(e) = spawned {
            tracing::error!("[BT-CONNECT] could not spawn Connect worker for {mac}: {e}");
            self.complete(
                key,
                mac,
                op_id,
                generation,
                Err(ConnectFailure {
                    kind: ConnectFailureKind::Refused,
                    detail: format!("connect worker spawn failed: {e}"),
                }),
            );
        }
    }

    fn complete(
        &self,
        key: &str,
        mac: &str,
        op_id: u64,
        generation: u64,
        result: Result<(), ConnectFailure>,
    ) {
        let slot = self.slot(key);
        let current_generation = self.adapter_power.generation();
        let mut phase = slot.phase.lock_recover();
        let matches = match &*phase {
            Phase::Pending {
                op_id: id,
                generation: g,
                ..
            }
            | Phase::PendingConnected {
                op_id: id,
                generation: g,
                ..
            } => *id == op_id && *g == generation,
            _ => false,
        };
        if current_generation != generation || !matches {
            tracing::warn!(
                "[BT-CONNECT] stale completion rejected mac={mac} op={op_id} \
                 generation={generation} current_generation={current_generation}: \
                 state does not match the current adapter generation/operation"
            );
            slot.cv.notify_all();
            return;
        }
        // `Pending` and `PendingConnected` share the same completion
        // policy: only the actual Connect reply (or the existing
        // reconciliation of a failed reply against the authoritative
        // Connected state) decides the outcome. An earlier Connected=true
        // observation is not a success result by itself.
        let waiters = phase.waiters();
        match result {
            Ok(()) => {
                tracing::info!(
                    "[BT-CONNECT] Connect completed mac={mac} op={op_id} generation={generation}"
                );
                *phase = if waiters > 0 {
                    Phase::Completed {
                        result: Ok(()),
                        waiters,
                    }
                } else {
                    Phase::Idle
                };
            }
            Err(failure) if failure.kind == ConnectFailureKind::InProgress => {
                let deadline =
                    Instant::now() + Duration::from_secs_f64(self.in_progress_recheck_s.max(0.0));
                tracing::info!(
                    "[BT-CONNECT] InProgress mac={mac} op={op_id} generation={generation}: \
                     reconciling against BlueZ state until {:?}",
                    deadline.saturating_duration_since(Instant::now())
                );
                *phase = Phase::Unresolved {
                    generation,
                    kind: failure.kind,
                    detail: failure.detail,
                    deadline,
                    waiters,
                };
            }
            Err(failure) => {
                let window = match failure.kind {
                    ConnectFailureKind::Vanished | ConnectFailureKind::NotReady => 0.0,
                    _ => self.recheck_s,
                };
                if window > 0.0 {
                    let deadline = Instant::now() + Duration::from_secs_f64(window);
                    *phase = Phase::Reconciling {
                        generation,
                        failure,
                        deadline,
                        waiters,
                    };
                } else {
                    *phase = if waiters > 0 {
                        Phase::Completed {
                            result: Err(failure),
                            waiters,
                        }
                    } else {
                        Phase::Idle
                    };
                }
            }
        }
        slot.cv.notify_all();
    }

    /// Shutdown/teardown invalidation: release every waiter currently
    /// parked on unresolved/pending connect state with a definite
    /// error. Any late background completion will be rejected as stale
    /// (its operation no longer matches the slot).
    pub(crate) fn invalidate_all(&self, reason: &'static str) {
        let slots: Vec<(String, Arc<Slot>)> = self
            .slots
            .lock_recover()
            .iter()
            .map(|(k, s)| (k.clone(), Arc::clone(s)))
            .collect();
        for (mac, slot) in slots {
            let mut phase = slot.phase.lock_recover();
            let waiters = match &*phase {
                Phase::Pending { .. }
                | Phase::PendingConnected { .. }
                | Phase::Unresolved { .. }
                | Phase::Reconciling { .. } => phase.waiters(),
                Phase::Idle | Phase::Completed { .. } => continue,
            };
            tracing::warn!(
                "[BT-CONNECT] pending/outstanding Connect invalidated mac={mac} \
                 reason={reason} generation={} waiters={waiters}",
                self.adapter_power.generation()
            );
            *phase = if waiters > 0 {
                Phase::Completed {
                    result: Err(ConnectFailure {
                        kind: ConnectFailureKind::Refused,
                        detail: format!("Connect wait invalidated ({reason})"),
                    }),
                    waiters,
                }
            } else {
                Phase::Idle
            };
            slot.cv.notify_all();
        }
    }

    /// The single entry point for connection dispatch.
    pub(crate) fn connect(self: &Arc<Self>, mac: &str) -> Result<(), ConnectFailure> {
        self.connect_impl(mac, None)
    }

    /// Worker/application-cancellable form of [`Self::connect`]. A
    /// cancellation only wakes the local waiter: the outstanding
    /// Connect operation remains guarded in the slot until it resolves
    /// or the adapter generation/device operation resets, so no second
    /// Connect is stacked on top of a possibly-still-executing call.
    pub(crate) fn connect_cancellable(
        self: &Arc<Self>,
        mac: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), ConnectFailure> {
        self.connect_impl(mac, Some(cancelled))
    }

    fn connect_impl(
        self: &Arc<Self>,
        mac: &str,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<(), ConnectFailure> {
        let is_cancelled = || cancelled.is_some_and(|f| f());
        if is_cancelled() {
            return Err(cancelled_failure());
        }
        let pre = self.runtime.probe_adapter_snapshot();
        if pre.state != AdapterPowerState::Ready {
            return Err(not_ready_failure(&pre, "pre-dispatch"));
        }
        let key = mac.trim().to_ascii_lowercase();
        let slot = self.slot(&key);
        let start = Instant::now();
        let pending_deadline = start + Duration::from_secs_f64(self.connect_timeout_s);
        let started_connected = self.runtime.connected_now(mac);
        // Whether this caller is counted in the current phase's waiter
        // count (so resolution broadcast must be acknowledged).
        let mut counted = false;
        loop {
            if is_cancelled() {
                if counted {
                    release_counted_waiter(&slot, &mut counted);
                }
                return Err(cancelled_failure());
            }
            let mut spawn: Option<(u64, u64)> = None;
            let mut wait_pending: Option<(u64, u64, Instant, bool)> = None;
            let mut wait_pending_connected: Option<(u64, u64, Instant)> = None;
            let mut wait_reconcile: Option<(Instant, ConnectFailure)> = None;
            let mut wait_unresolved: Option<(u64, Instant, ConnectFailureKind, String)> = None;
            let mut return_result: Option<Result<(), ConnectFailure>> = None;

            {
                let mut phase = slot.phase.lock_recover();
                match &mut *phase {
                    Phase::Idle => {
                        counted = false;
                        let snapshot = self.adapter_power.snapshot();
                        if snapshot.state != AdapterPowerState::Ready {
                            return_result = Some(Err(not_ready_failure(&snapshot, "pre-dispatch")));
                        } else {
                            let generation = snapshot.generation;
                            let op_id = self.next_op.fetch_add(1, Ordering::Relaxed);
                            *phase = Phase::Pending {
                                op_id,
                                generation,
                                waiters: 1,
                                started_connected,
                            };
                            counted = true;
                            spawn = Some((op_id, generation));
                            // Loop again to wait on the freshly-created
                            // Pending phase.
                        }
                    }
                    Phase::Pending {
                        op_id,
                        generation,
                        waiters,
                        started_connected,
                    } => {
                        let current_generation = self.adapter_power.generation();
                        if *generation != current_generation
                            || self.adapter_power.state() != AdapterPowerState::Ready
                        {
                            let snapshot = self.adapter_power.snapshot();
                            let result = Err(stale_generation_failure(mac, *generation, &snapshot));
                            let w = *waiters;
                            *phase = if w > 0 {
                                Phase::Completed { result, waiters: w }
                            } else {
                                Phase::Idle
                            };
                            slot.cv.notify_all();
                            continue;
                        }
                        if !counted {
                            *waiters = waiters.saturating_add(1);
                            counted = true;
                        }
                        wait_pending =
                            Some((*op_id, *generation, pending_deadline, *started_connected));
                    }
                    Phase::PendingConnected {
                        op_id,
                        generation,
                        waiters,
                    } => {
                        let current_generation = self.adapter_power.generation();
                        if *generation != current_generation
                            || self.adapter_power.state() != AdapterPowerState::Ready
                        {
                            let snapshot = self.adapter_power.snapshot();
                            let result = Err(stale_generation_failure(mac, *generation, &snapshot));
                            let w = *waiters;
                            *phase = if w > 0 {
                                Phase::Completed { result, waiters: w }
                            } else {
                                Phase::Idle
                            };
                            slot.cv.notify_all();
                            continue;
                        }
                        if !counted {
                            *waiters = waiters.saturating_add(1);
                            counted = true;
                        }
                        wait_pending_connected = Some((*op_id, *generation, pending_deadline));
                    }
                    Phase::Completed { result, waiters } => {
                        let res = result.clone();
                        if counted {
                            *waiters = waiters.saturating_sub(1);
                            counted = false;
                            if *waiters == 0 {
                                *phase = Phase::Idle;
                            }
                        }
                        return_result = Some(res);
                    }
                    Phase::Reconciling {
                        generation,
                        failure,
                        deadline,
                        waiters,
                    } => {
                        let current_generation = self.adapter_power.generation();
                        if *generation != current_generation
                            || self.adapter_power.state() != AdapterPowerState::Ready
                        {
                            let snapshot = self.adapter_power.snapshot();
                            let result = Err(stale_generation_failure(mac, *generation, &snapshot));
                            let w = *waiters;
                            *phase = if w > 0 {
                                Phase::Completed { result, waiters: w }
                            } else {
                                Phase::Idle
                            };
                            slot.cv.notify_all();
                            continue;
                        }
                        if !counted {
                            *waiters = waiters.saturating_add(1);
                            counted = true;
                        }
                        wait_reconcile = Some((*deadline, failure.clone()));
                    }
                    Phase::Unresolved {
                        generation,
                        kind,
                        detail,
                        deadline,
                        waiters,
                    } => {
                        let current_generation = self.adapter_power.generation();
                        if *generation != current_generation
                            || self.adapter_power.state() != AdapterPowerState::Ready
                        {
                            let snapshot = self.adapter_power.snapshot();
                            let result = Err(stale_generation_failure(mac, *generation, &snapshot));
                            let w = *waiters;
                            *phase = if w > 0 {
                                Phase::Completed { result, waiters: w }
                            } else {
                                Phase::Idle
                            };
                            slot.cv.notify_all();
                            continue;
                        }
                        if !counted {
                            *waiters = waiters.saturating_add(1);
                            counted = true;
                        }
                        wait_unresolved = Some((*generation, *deadline, *kind, detail.clone()));
                    }
                }
            }

            if let Some((op_id, generation)) = spawn {
                self.start_call(&key, mac, op_id, generation);
                continue;
            }
            if let Some(result) = return_result {
                return result;
            }

            if let Some((op_id, generation, deadline, started_connected)) = wait_pending {
                // Reconcile against the authoritative Connected state
                // before and while waiting — unless the device was
                // already connected before THIS call was dispatched (an
                // old Connected=true cannot prove this Connect succeeded).
                if !started_connected
                    && self.runtime.connected_now(mac)
                    && self.adapter_power.is_ready()
                    && self.adapter_power.generation() == generation
                {
                    let mut phase = slot.phase.lock_recover();
                    let transitioned = if let Phase::Pending {
                        op_id: id,
                        generation: g,
                        waiters,
                        ..
                    } = &mut *phase
                    {
                        if *id == op_id && *g == generation {
                            // Keep this waiter counted: the operation is
                            // still outstanding and the slot must not be
                            // released (or the waiter lost) if the call
                            // completes before this caller loops back.
                            let waiters = *waiters;
                            *phase = Phase::PendingConnected {
                                op_id,
                                generation,
                                waiters,
                            };
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if transitioned {
                        slot.cv.notify_all();
                    }
                    continue;
                }
                let now = Instant::now();
                if now >= deadline {
                    let mut phase = slot.phase.lock_recover();
                    match &mut *phase {
                        Phase::Pending {
                            op_id: id, waiters, ..
                        } if *id == op_id => {
                            if counted {
                                *waiters = waiters.saturating_sub(1);
                            }
                            tracing::warn!(
                                "[BT-CONNECT] Connect reply timeout mac={mac} op={op_id} \
                                 generation={generation}: outcome unresolved (NOT failure); \
                                 no second Connect will be dispatched while unresolved"
                            );
                            return Err(ConnectFailure {
                                kind: ConnectFailureKind::Timeout,
                                detail: format!(
                                    "Connect reply timeout for {mac} (op={op_id}, \
                                     generation={generation}); outcome remains unresolved and \
                                     is reconciled against BlueZ state"
                                ),
                            });
                        }
                        Phase::Completed { .. } => {
                            // A result arrived concurrently: process it.
                            continue;
                        }
                        _ => continue,
                    }
                }
                let bound = deadline.saturating_duration_since(now).min(RECHECK_STEP);
                let guard = slot.phase.lock_recover();
                let (_g, _) = slot
                    .cv
                    .wait_timeout(guard, bound)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }

            if let Some((op_id, generation, deadline)) = wait_pending_connected {
                // Connected=true is a property observation, not the
                // Connect reply: keep waiting for the outstanding call to
                // resolve (or this caller's bounded deadline) so a
                // transient link-up cannot mask a later failed reply and
                // exit the reconnect worker with no retry.
                let now = Instant::now();
                if now >= deadline {
                    if self.adapter_power.generation() != generation
                        || self.adapter_power.state() != AdapterPowerState::Ready
                    {
                        // Let the loop re-validate the stale generation.
                        continue;
                    }
                    let still_connected = self.runtime.connected_now(mac);
                    let mut phase = slot.phase.lock_recover();
                    match &mut *phase {
                        Phase::PendingConnected {
                            op_id: id,
                            generation: g,
                            waiters,
                        } if *id == op_id && *g == generation => {
                            if self.adapter_power.generation() != generation
                                || self.adapter_power.state() != AdapterPowerState::Ready
                            {
                                continue;
                            }
                            if counted {
                                *waiters = waiters.saturating_sub(1);
                            }
                            if still_connected {
                                // Keep the slot occupied until the call
                                // thread actually completes; this waiter's
                                // bounded wait is done and BlueZ's
                                // authoritative state still says connected.
                                return Ok(());
                            }
                            tracing::warn!(
                                "[BT-CONNECT] Connect reply timeout mac={mac} op={op_id} \
                                 generation={generation}: outcome unresolved (NOT failure); \
                                 no second Connect will be dispatched while unresolved"
                            );
                            return Err(ConnectFailure {
                                kind: ConnectFailureKind::Timeout,
                                detail: format!(
                                    "Connect reply timeout for {mac} (op={op_id}, \
                                     generation={generation}); outcome remains unresolved and \
                                     is reconciled against BlueZ state"
                                ),
                            });
                        }
                        Phase::Completed { .. } => continue,
                        _ => continue,
                    }
                } else {
                    let bound = deadline.saturating_duration_since(now).min(RECHECK_STEP);
                    let guard = slot.phase.lock_recover();
                    let (_g, _) = slot
                        .cv
                        .wait_timeout(guard, bound)
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
            }

            if let Some((deadline, failure)) = wait_reconcile {
                if self.runtime.connected_now(mac) && self.adapter_power.is_ready() {
                    slot.settle(Ok(()));
                    continue;
                }
                if Instant::now() >= deadline {
                    slot.settle(Err(failure));
                    continue;
                }
                let bound = deadline
                    .saturating_duration_since(Instant::now())
                    .min(RECHECK_STEP);
                let guard = slot.phase.lock_recover();
                let (_g, _) = slot
                    .cv
                    .wait_timeout(guard, bound)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }

            if let Some((generation, deadline, kind, detail)) = wait_unresolved {
                if self.runtime.connected_now(mac) && self.adapter_power.is_ready() {
                    slot.settle(Ok(()));
                    continue;
                }
                if Instant::now() >= deadline {
                    let mut phase = slot.phase.lock_recover();
                    match &mut *phase {
                        Phase::Unresolved {
                            generation: g,
                            deadline: d,
                            waiters,
                            ..
                        } if *g == generation && *d == deadline => {
                            if counted {
                                *waiters = waiters.saturating_sub(1);
                            }
                            tracing::warn!(
                                "[BT-CONNECT] InProgress reconciliation window elapsed for \
                                 {mac}: keeping the device blocked (no second Connect while \
                                 the earlier operation may still be executing); recover via \
                                 Connected=true, adapter generation change, or shutdown"
                            );
                            return Err(ConnectFailure { kind, detail });
                        }
                        Phase::Completed { .. } => continue,
                        _ => continue,
                    }
                }
                let bound = deadline
                    .saturating_duration_since(Instant::now())
                    .min(RECHECK_STEP);
                let guard = slot.phase.lock_recover();
                let (_g, _) = slot
                    .cv
                    .wait_timeout(guard, bound)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use asha_mock_bluez::{ov, MockBus};

    #[test]
    fn final_authoritative_probe_after_preparation_catches_power_off() {
        let bus = MockBus::start();
        let adapter = bus.add_manager_interfaces();
        let mac = "AA:BB:CC:DD:EE:FF";
        let device = bus.add_device(mac, "LeftHA", false);
        let _chars = bus.add_asha_characteristics(&device);
        let async_conn = bus.client_async();
        let blocking = zbus::blocking::Connection::from(async_conn.clone());
        let settings = DbusSettings::default();
        let resolver = Resolver::new(blocking.clone(), async_conn, settings.clone());
        let adapter_power = Arc::new(AdapterPower::new());
        adapter_power.observe_values(
            Some("/org/bluez/hci0".into()),
            Some(true),
            Some("on".into()),
            true,
            "test",
        );
        let gate = ConnectGate::new(blocking, resolver, settings, Arc::clone(&adapter_power));
        // Simulate a power transition racing during the path/proxy
        // preparation between the early probe and the final check:
        // mutate the mock adapter state silently right before the final
        // authoritative probe.
        let adapter_hook = Arc::clone(&adapter);
        let state_hook = Arc::clone(&bus.state);
        gate.runtime
            .before_final_probe
            .lock()
            .unwrap()
            .push(Box::new(move || {
                {
                    let mut a = adapter_hook.lock().unwrap();
                    a.powered = false;
                    a.power_state = "off".to_owned();
                    a.discovering = false;
                }
                {
                    let mut state = state_hook.lock().unwrap();
                    if let Some(props) = state
                        .objects
                        .get_mut("/org/bluez/hci0")
                        .and_then(|ifaces| ifaces.get_mut("org.bluez.Adapter1"))
                    {
                        props.insert("Powered".to_owned(), ov(false));
                        props.insert("PowerState".to_owned(), ov("off".to_owned()));
                    }
                }
            }));
        let failure = gate.connect(mac).expect_err("power off during preparation");
        assert_eq!(failure.kind, ConnectFailureKind::NotReady);
        assert_eq!(
            bus.calls()
                .iter()
                .filter(|(_, method)| method == "Connect")
                .count(),
            0,
            "no Connect may be dispatched after the final check observed OFF"
        );
        gate.invalidate_all("test-shutdown");
    }
}
