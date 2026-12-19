// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authoritative adapter power state and generation.
//!
//! `Powered` is the authoritative boolean (`org.bluez.Adapter1`);
//! `PowerState` is optional supplemental transition information (older
//! BlueZ releases do not expose it, so a missing `PowerState` with
//! `Powered=true` is READY). The state machine is deliberately small:
//!
//! * `READY`       — `Powered=true` and settled (`PowerState` absent or `on`)
//! * `DISABLING`   — `PowerState` reports a disabling transition
//! * `OFF`         — `Powered=false` (or unreadable/unavailable)
//! * `RESTORING`   — a power-on transition is in progress / not yet settled
//!
//! Every actual transition bumps a monotonic power `generation`.
//! Outstanding connection operations capture the generation they were
//! started under; a completion whose generation is no longer current is
//! stale and must not mutate state.

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use zbus::zvariant::OwnedValue;

/// Authoritative adapter power state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterPowerState {
    /// Powered and settled: discovery/Connect/readiness work may run.
    Ready,
    /// A power-off transition is in progress.
    Disabling,
    /// Powered off / unavailable (or no adapter observed).
    Off,
    /// A power-on transition is in progress / semantics not settled.
    Restoring,
}

impl AdapterPowerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "READY",
            Self::Disabling => "DISABLING",
            Self::Off => "OFF",
            Self::Restoring => "RESTORING",
        }
    }

    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

impl std::fmt::Display for AdapterPowerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Immutable snapshot of the adapter power coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterPowerSnapshot {
    pub state: AdapterPowerState,
    /// Last authoritative `Powered` value (`None` = unreadable/absent).
    pub powered: Option<bool>,
    /// Optional `PowerState` string as BlueZ reported it.
    pub power_state: Option<String>,
    /// Whether the adapter object was present and readable.
    pub available: bool,
    /// The tracked adapter object path, when known.
    pub adapter_path: Option<String>,
    /// Monotonic generation, bumped on every actual power/availability
    /// transition.
    pub generation: u64,
}

impl Default for AdapterPowerSnapshot {
    fn default() -> Self {
        Self {
            state: AdapterPowerState::Off,
            powered: None,
            power_state: None,
            available: false,
            adapter_path: None,
            generation: 0,
        }
    }
}

/// Result of applying one observed adapter state.
#[derive(Debug, Clone)]
pub struct AdapterPowerTransition {
    pub changed: bool,
    pub generation_changed: bool,
    pub old: AdapterPowerSnapshot,
    pub new: AdapterPowerSnapshot,
    pub source: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerStateKind {
    Missing,
    On,
    Off,
    OffBlocked,
    Enabling,
    Disabling,
    Unknown,
}

fn parse_power_state(power_state: Option<&str>) -> PowerStateKind {
    match power_state
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None => PowerStateKind::Missing,
        Some("on") => PowerStateKind::On,
        Some("off") => PowerStateKind::Off,
        Some("off-blocked") => PowerStateKind::OffBlocked,
        Some("off-enabling") | Some("on-enabling") | Some("enabling") | Some("restoring") => {
            PowerStateKind::Enabling
        }
        Some("off-disabling") | Some("on-disabling") | Some("disabling") => {
            PowerStateKind::Disabling
        }
        Some(_) => PowerStateKind::Unknown,
    }
}

fn classify_internal(
    powered: Option<bool>,
    power_state: Option<&str>,
    power_state_unknown: bool,
) -> AdapterPowerState {
    if power_state_unknown {
        // A property that is present but invalidated/unparseable is
        // NOT the same as an older BlueZ without PowerState: never
        // treat it as settled-on. Powered=false remains authoritative
        // OFF; Powered=true waits for an authoritative re-read.
        return match powered {
            Some(true) => AdapterPowerState::Restoring,
            _ => AdapterPowerState::Off,
        };
    }
    let kind = parse_power_state(power_state);
    match kind {
        PowerStateKind::Disabling => AdapterPowerState::Disabling,
        PowerStateKind::Enabling => AdapterPowerState::Restoring,
        PowerStateKind::On | PowerStateKind::Missing => match powered {
            Some(true) => AdapterPowerState::Ready,
            Some(false) | None => AdapterPowerState::Off,
        },
        PowerStateKind::Off | PowerStateKind::OffBlocked => match powered {
            // Contradictory Powered=true + off/off-blocked is never
            // READY; wait for a consistent authoritative state.
            Some(true) => AdapterPowerState::Restoring,
            Some(false) | None => AdapterPowerState::Off,
        },
        PowerStateKind::Unknown => match powered {
            Some(true) => AdapterPowerState::Restoring,
            Some(false) | None => AdapterPowerState::Off,
        },
    }
}

/// Map `(Powered, optional PowerState)` onto the authoritative state.
///
/// `Powered=false` is authoritative OFF (never READY, even if a stale
/// `PowerState` still says `on`). A missing `PowerState` (older BlueZ)
/// defaults to the settled value implied by `Powered`. Explicit
/// transitional strings map to DISABLING/RESTORING; unknown or
/// contradictory supplemental values never produce READY.
pub fn classify_adapter_state(
    powered: Option<bool>,
    power_state: Option<&str>,
) -> AdapterPowerState {
    classify_internal(powered, power_state, false)
}

pub fn powered_from_props(props: &HashMap<String, OwnedValue>) -> Option<bool> {
    props
        .get("Powered")
        .and_then(|v| v.downcast_ref::<bool>().ok())
}

pub fn power_state_from_props(props: &HashMap<String, OwnedValue>) -> Option<String> {
    props
        .get("PowerState")
        .and_then(|v| v.downcast_ref::<String>().ok())
        .map(|s| s.to_string())
}

fn power_state_invalid_in_props(props: &HashMap<String, OwnedValue>) -> bool {
    props.contains_key("PowerState") && power_state_from_props(props).is_none()
}

/// `adapter_ready` semantics over a property map: `Powered` and the
/// optional settled `PowerState`. A present-but-invalid PowerState is
/// not treated as missing/older-BlueZ.
pub fn adapter_ready_from_props(props: &HashMap<String, OwnedValue>) -> bool {
    classify_internal(
        powered_from_props(props),
        power_state_from_props(props).as_deref(),
        power_state_invalid_in_props(props),
    ) == AdapterPowerState::Ready
}

type Listener = Arc<dyn Fn(&AdapterPowerSnapshot) + Send + Sync>;

#[derive(Default)]
struct Inner {
    snapshot: AdapterPowerSnapshot,
    /// PowerState property was present but invalidated/malformed, so
    /// its absence must not be mistaken for older-BlueZ missing state.
    power_state_unknown: bool,
}

/// Shared, observable adapter power state.
pub struct AdapterPower {
    inner: Mutex<Inner>,
    cv: Condvar,
    listeners: Mutex<Vec<Listener>>,
}

impl Default for AdapterPower {
    fn default() -> Self {
        Self::new()
    }
}

impl AdapterPower {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            cv: Condvar::new(),
            listeners: Mutex::new(Vec::new()),
        }
    }

    pub fn snapshot(&self) -> AdapterPowerSnapshot {
        self.inner.lock_recover().snapshot.clone()
    }

    pub fn state(&self) -> AdapterPowerState {
        self.inner.lock_recover().snapshot.state
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock_recover().snapshot.generation
    }

    pub fn is_ready(&self) -> bool {
        self.inner.lock_recover().snapshot.state.is_ready()
    }

    pub fn is_off(&self) -> bool {
        let inner = self.inner.lock_recover();
        inner.snapshot.powered == Some(false) || !inner.snapshot.available
    }

    /// Subscribe to transitions. Listeners are invoked outside the lock,
    /// in registration order. A listener must not assume it holds any
    /// manager lock.
    pub fn subscribe(&self, listener: impl Fn(&AdapterPowerSnapshot) + Send + Sync + 'static) {
        self.listeners.lock_recover().push(Arc::new(listener));
    }

    /// Apply an authoritative property snapshot (or unavailability when
    /// `props` is `None`). Returns the transition.
    pub fn observe_properties(
        &self,
        path: Option<String>,
        props: Option<&HashMap<String, OwnedValue>>,
        source: &'static str,
    ) -> AdapterPowerTransition {
        let powered = props.and_then(powered_from_props);
        let power_state = props.and_then(power_state_from_props);
        let unknown = props.is_some_and(power_state_invalid_in_props);
        self.update(path, powered, power_state, unknown, props.is_some(), source)
    }

    /// Apply raw values.
    pub fn observe_values(
        &self,
        path: Option<String>,
        powered: Option<bool>,
        power_state: Option<String>,
        available: bool,
        source: &'static str,
    ) -> AdapterPowerTransition {
        self.update(path, powered, power_state, false, available, source)
    }

    /// Apply an Adapter1 `PropertiesChanged` signal: changed values are
    /// merged over the last snapshot; invalidated `Powered`/`PowerState`
    /// clear the corresponding known value. An invalidated (or
    /// malformed) `PowerState` marks the supplemental state unknown so
    /// `Powered=true` is RESTORING (never falsely READY as if BlueZ
    /// simply lacked the property). The read-merge-write is atomic with
    /// respect to other AdapterPower updates.
    pub fn observe_signal(
        &self,
        path: String,
        changed: &HashMap<String, zbus::zvariant::Value<'_>>,
        invalidated: &[String],
        source: &'static str,
    ) -> AdapterPowerTransition {
        let mut inner = self.inner.lock_recover();
        let old = inner.snapshot.clone();
        let mut powered = old.powered;
        let mut power_state = old.power_state.clone();
        let mut unknown = inner.power_state_unknown;
        if invalidated.iter().any(|k| k == "Powered") {
            powered = None;
        }
        if invalidated.iter().any(|k| k == "PowerState") {
            power_state = None;
            unknown = true;
        }
        if let Some(value) = changed.get("Powered") {
            if let Ok(v) = value.downcast_ref::<bool>() {
                powered = Some(v);
            } else {
                // Malformed authoritative property: fail not-ready.
                powered = None;
            }
        }
        if let Some(value) = changed.get("PowerState") {
            if let Ok(s) = value.downcast_ref::<String>() {
                power_state = Some(s);
                unknown = false;
            } else {
                power_state = None;
                unknown = true;
            }
        }
        let (transition, announce) = Self::apply_locked(
            &mut inner,
            Some(path),
            powered,
            power_state,
            unknown,
            true,
            source,
        );
        drop(inner);
        if announce {
            self.announce(&transition);
        }
        transition
    }

    fn update(
        &self,
        path: Option<String>,
        powered: Option<bool>,
        power_state: Option<String>,
        power_state_unknown: bool,
        available: bool,
        source: &'static str,
    ) -> AdapterPowerTransition {
        let mut inner = self.inner.lock_recover();
        let (transition, announce) = Self::apply_locked(
            &mut inner,
            path,
            powered,
            power_state,
            power_state_unknown,
            available,
            source,
        );
        drop(inner);
        if announce {
            self.announce(&transition);
        }
        transition
    }

    /// Update the inner state under its lock. Returns `(transition,
    /// should_announce)` where `should_announce` is true only for a
    /// significant transition (generation bump). Logging/listener
    /// invocation happens after the caller releases the lock.
    fn apply_locked(
        inner: &mut Inner,
        path: Option<String>,
        powered: Option<bool>,
        power_state: Option<String>,
        power_state_unknown: bool,
        available: bool,
        source: &'static str,
    ) -> (AdapterPowerTransition, bool) {
        let old = inner.snapshot.clone();
        let old_unknown = inner.power_state_unknown;
        let new_state = if !available {
            AdapterPowerState::Off
        } else {
            classify_internal(powered, power_state.as_deref(), power_state_unknown)
        };
        let mut new = AdapterPowerSnapshot {
            state: new_state,
            powered: if available { powered } else { None },
            power_state: if available { power_state } else { None },
            available,
            adapter_path: path,
            generation: old.generation,
        };
        let significant = new.state != old.state
            || new.powered != old.powered
            || new.available != old.available
            || new.adapter_path != old.adapter_path;
        let snapshot_changed = significant || new.power_state != old.power_state;
        if !snapshot_changed && power_state_unknown == old_unknown {
            return (
                AdapterPowerTransition {
                    changed: false,
                    generation_changed: false,
                    old: old.clone(),
                    new: old,
                    source,
                },
                false,
            );
        }
        if !significant {
            // Supplemental PowerState text/unknown refinement only
            // (e.g. missing -> "on" for the same READY state): update
            // the snapshot but do not bump generation or emit.
            inner.snapshot = new.clone();
            inner.power_state_unknown = power_state_unknown;
            return (
                AdapterPowerTransition {
                    changed: false,
                    generation_changed: false,
                    old,
                    new,
                    source,
                },
                false,
            );
        }
        new.generation = old.generation.saturating_add(1);
        inner.snapshot = new.clone();
        inner.power_state_unknown = power_state_unknown;
        let transition = AdapterPowerTransition {
            changed: true,
            generation_changed: new.generation != old.generation,
            old,
            new,
            source,
        };
        (transition, true)
    }

    fn announce(&self, transition: &AdapterPowerTransition) {
        let old = &transition.old;
        let new = &transition.new;
        if old.state != new.state {
            tracing::info!(
                "[BT-ADAPTER] power transition state={}->{} powered={:?}->{:?} \
                 power_state={:?}->{:?} path={:?} available={}->{} generation={}->{} source={}",
                old.state,
                new.state,
                old.powered,
                new.powered,
                old.power_state,
                new.power_state,
                new.adapter_path,
                old.available,
                new.available,
                old.generation,
                new.generation,
                transition.source,
            );
        } else {
            tracing::info!(
                "[BT-ADAPTER] power state update state={} powered={:?}->{:?} \
                 power_state={:?}->{:?} path={:?} available={}->{} generation={}->{} source={}",
                new.state,
                old.powered,
                new.powered,
                old.power_state,
                new.power_state,
                new.adapter_path,
                old.available,
                new.available,
                old.generation,
                new.generation,
                transition.source,
            );
        }
        if transition.generation_changed {
            tracing::debug!(
                "[BT-ADAPTER] generation changed {}->{} state={} source={}",
                old.generation,
                new.generation,
                new.state,
                transition.source
            );
        }
        let listeners = self.listeners.lock_recover().clone();
        self.cv.notify_all();
        for listener in listeners {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                listener(new);
            }));
            if result.is_err() {
                tracing::warn!("[BT-ADAPTER] adapter power listener panicked; ignored");
            }
        }
    }

    /// Wake every waiter (used on cancellation/shutdown paths so a wait
    /// that is blocked on this coordinator observes its stop flag).
    pub fn notify_all(&self) {
        self.cv.notify_all();
    }

    /// Event-driven wait until READY or the timeout elapses. `stop` is
    /// polled before each wait and after every wake. A missed-signal
    /// safety slice bounds each individual condvar wait; `0` means pure
    /// event-driven (cancellation callers must call [`Self::notify_all`]).
    pub fn wait_until_ready(
        &self,
        timeout_s: f64,
        safety_slice_s: f64,
        stop: &dyn Fn() -> bool,
    ) -> bool {
        let unbounded = timeout_s <= 0.0;
        let deadline = if unbounded {
            None
        } else {
            Some(Instant::now() + Duration::from_secs_f64(timeout_s.max(0.0)))
        };
        let slice = Duration::from_secs_f64(safety_slice_s.max(0.0));
        loop {
            if stop() {
                return false;
            }
            if self.is_ready() {
                return true;
            }
            let now = Instant::now();
            let bound: Option<Duration> = match deadline {
                Some(d) => {
                    if now >= d {
                        return false;
                    }
                    let remaining = d.saturating_duration_since(now);
                    if slice.is_zero() {
                        Some(remaining)
                    } else {
                        Some(slice.min(remaining))
                    }
                }
                None => {
                    if slice.is_zero() {
                        None
                    } else {
                        Some(slice)
                    }
                }
            };
            let guard = self.inner.lock_recover();
            match bound {
                Some(b) => {
                    let (g, _) = self
                        .cv
                        .wait_timeout(guard, b)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(g);
                }
                None => {
                    let g = self
                        .cv
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(g);
                }
            }
        }
    }

    /// Event-driven wait until the generation differs from `generation`,
    /// or timeout/stop. Returns the current snapshot when the generation
    /// moved (or `None` on timeout/stop).
    pub fn wait_until_generation_differs(
        &self,
        generation: u64,
        timeout_s: f64,
        safety_slice_s: f64,
        stop: &dyn Fn() -> bool,
    ) -> Option<AdapterPowerSnapshot> {
        let unbounded = timeout_s <= 0.0;
        let deadline = if unbounded {
            None
        } else {
            Some(Instant::now() + Duration::from_secs_f64(timeout_s.max(0.0)))
        };
        let slice = Duration::from_secs_f64(safety_slice_s.max(0.0));
        loop {
            if stop() {
                return None;
            }
            let snap = self.snapshot();
            if snap.generation != generation {
                return Some(snap);
            }
            let now = Instant::now();
            let bound: Option<Duration> = match deadline {
                Some(d) => {
                    if now >= d {
                        return None;
                    }
                    let remaining = d.saturating_duration_since(now);
                    if slice.is_zero() {
                        Some(remaining)
                    } else {
                        Some(slice.min(remaining))
                    }
                }
                None => {
                    if slice.is_zero() {
                        None
                    } else {
                        Some(slice)
                    }
                }
            };
            let guard = self.inner.lock_recover();
            match bound {
                Some(b) => {
                    let (g, _) = self
                        .cv
                        .wait_timeout(guard, b)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(g);
                }
                None => {
                    let g = self
                        .cv
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(g);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(entries: &[(&str, OwnedValue)]) -> HashMap<String, OwnedValue> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    fn ov_bool(v: bool) -> OwnedValue {
        let value: zbus::zvariant::Value<'static> = zbus::zvariant::Value::Bool(v);
        value.try_into().expect("owned bool")
    }

    fn ov_str(v: &str) -> OwnedValue {
        let value: zbus::zvariant::Value<'static> = zbus::zvariant::Value::from(v.to_owned());
        value.try_into().expect("owned str")
    }

    #[test]
    fn powered_is_authoritative_and_missing_power_state_is_ready() {
        assert_eq!(
            classify_adapter_state(Some(true), None),
            AdapterPowerState::Ready
        );
        assert_eq!(
            classify_adapter_state(Some(true), Some("on")),
            AdapterPowerState::Ready
        );
        assert_eq!(
            classify_adapter_state(Some(true), Some(" ON ")),
            AdapterPowerState::Ready
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("on")),
            AdapterPowerState::Off,
            "Powered=false must win over a stale PowerState"
        );
        assert_eq!(classify_adapter_state(None, None), AdapterPowerState::Off);
        assert_eq!(
            classify_adapter_state(None, Some("on")),
            AdapterPowerState::Off,
            "missing Powered is not READY even if PowerState says on"
        );
    }

    #[test]
    fn complete_power_state_classification_table() {
        // Known BlueZ transition strings.
        assert_eq!(
            classify_adapter_state(Some(true), Some("on-disabling")),
            AdapterPowerState::Disabling
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("off-disabling")),
            AdapterPowerState::Disabling
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("on-disabling")),
            AdapterPowerState::Disabling
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("off-enabling")),
            AdapterPowerState::Restoring
        );
        assert_eq!(
            classify_adapter_state(Some(true), Some("off-enabling")),
            AdapterPowerState::Restoring
        );
        assert_eq!(
            classify_adapter_state(Some(true), Some("on-enabling")),
            AdapterPowerState::Restoring
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("restoring")),
            AdapterPowerState::Restoring
        );
        // Settled/blocked states.
        assert_eq!(
            classify_adapter_state(Some(false), Some("off")),
            AdapterPowerState::Off
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("off-blocked")),
            AdapterPowerState::Off
        );
        assert_eq!(
            classify_adapter_state(Some(true), Some("off")),
            AdapterPowerState::Restoring,
            "contradictory Powered=true + off is never READY"
        );
        assert_eq!(
            classify_adapter_state(Some(true), Some("off-blocked")),
            AdapterPowerState::Restoring,
            "contradictory Powered=true + off-blocked is never READY"
        );
        // Unknown supplemental values never authorize READY.
        assert_eq!(
            classify_adapter_state(Some(true), Some("mystery")),
            AdapterPowerState::Restoring
        );
        assert_eq!(
            classify_adapter_state(Some(false), Some("mystery")),
            AdapterPowerState::Off
        );
        assert_eq!(
            classify_adapter_state(None, Some("mystery")),
            AdapterPowerState::Off
        );
    }

    #[test]
    fn malformed_power_state_property_is_not_treated_as_missing() {
        let map = props(&[
            ("Powered", ov_bool(true)),
            ("PowerState", OwnedValue::from(42u32)),
        ]);
        assert!(!adapter_ready_from_props(&map));
        let map = props(&[("Powered", ov_bool(true))]);
        assert!(adapter_ready_from_props(&map));
        let map = props(&[("Powered", ov_bool(true)), ("PowerState", ov_str("on"))]);
        assert!(adapter_ready_from_props(&map));
        let map = props(&[
            ("Powered", ov_bool(true)),
            ("PowerState", ov_str("off-blocked")),
        ]);
        assert!(!adapter_ready_from_props(&map));
    }

    #[test]
    fn transitions_bump_generation_and_notify_listeners() {
        let power = AdapterPower::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        power.subscribe(move |snap| sink.lock().unwrap().push(snap.clone()));
        let t0 = power.snapshot().generation;
        assert!(
            power
                .observe_values(
                    Some("/org/bluez/hci0".into()),
                    Some(true),
                    Some("on".into()),
                    true,
                    "test",
                )
                .changed
        );
        let ready = power.snapshot();
        assert_eq!(ready.state, AdapterPowerState::Ready);
        assert!(ready.generation > t0);
        // Identical observation is a no-op (no duplicate event/generation).
        let same = power.observe_values(
            Some("/org/bluez/hci0".into()),
            Some(true),
            Some("on".into()),
            true,
            "test",
        );
        assert!(!same.changed);
        assert_eq!(power.generation(), ready.generation);
        // Off transition bumps again.
        let off = power.observe_values(
            Some("/org/bluez/hci0".into()),
            Some(false),
            Some("off".into()),
            true,
            "test",
        );
        assert!(off.generation_changed);
        assert_eq!(power.state(), AdapterPowerState::Off);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn wait_until_ready_wakes_on_transition() {
        let power = Arc::new(AdapterPower::new());
        let p2 = Arc::clone(&power);
        let started = Instant::now();
        let handle = std::thread::spawn(move || p2.wait_until_ready(5.0, 1.0, &|| false));
        std::thread::sleep(Duration::from_millis(100));
        power.observe_values(
            Some("/org/bluez/hci0".into()),
            Some(true),
            Some("on".into()),
            true,
            "test",
        );
        assert!(handle.join().unwrap());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn observe_signal_handles_missing_power_state_and_invalidation() {
        let power = AdapterPower::new();
        let path = "/org/bluez/hci0".to_string();
        let changed: HashMap<String, zbus::zvariant::Value<'_>> =
            HashMap::from([("Powered".to_string(), zbus::zvariant::Value::Bool(true))]);
        power.observe_signal(path.clone(), &changed, &[], "test");
        assert_eq!(power.state(), AdapterPowerState::Ready);
        // PowerState invalidated alone: must NOT be assimilated to
        // older-BlueZ missing PowerState while Powered=true.
        let invalidated = vec!["PowerState".to_string()];
        power.observe_signal(path.clone(), &HashMap::new(), &invalidated, "test");
        assert!(
            !power.is_ready(),
            "invalidated PowerState must not remain READY"
        );
        assert_eq!(power.state(), AdapterPowerState::Restoring);
        assert_eq!(power.snapshot().power_state, None);
        // Authoritative re-read restores Ready.
        let full = props(&[("Powered", ov_bool(true)), ("PowerState", ov_str("on"))]);
        power.observe_properties(Some(path.clone()), Some(&full), "test");
        assert_eq!(power.state(), AdapterPowerState::Ready);
        // Powered invalidated: not ready.
        power.observe_signal(path, &HashMap::new(), &["Powered".to_string()], "test");
        assert!(!power.is_ready());
        assert_eq!(power.state(), AdapterPowerState::Off);
    }

    #[test]
    fn malformed_signal_values_fail_not_ready() {
        let power = AdapterPower::new();
        let path = "/org/bluez/hci0".to_string();
        let changed: HashMap<String, zbus::zvariant::Value<'_>> = HashMap::from([
            ("Powered".to_string(), zbus::zvariant::Value::Bool(true)),
            ("PowerState".to_string(), zbus::zvariant::Value::U32(5)),
        ]);
        power.observe_signal(path, &changed, &[], "test");
        assert_eq!(power.state(), AdapterPowerState::Restoring);
        assert!(!power.is_ready());
    }
}
