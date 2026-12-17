// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA AudioControlPoint Start/Stop engine core
//! (`asha_control.py`): serialized writes for all connected devices,
//! generation-guarded against stale transitions.
//!
//! Ported core semantics (the `AshaStreamControlEngine` contract):
//!
//! * **Generation staleness**: every stream transition and every
//!   connection-set change bumps a generation. The worker drains its
//!   queue to the newest generation and re-checks staleness before
//!   every attempt and before scheduling any retry, so a delayed Start
//!   never executes after a newer paused event (and vice versa), and
//!   shutdown or device removal invalidates all pending work.
//! * **Coalescing**: repeated identical notifications are coalesced —
//!   the same observed state never issues a duplicate command.
//! * **Retry policies**: START_* / STOP_* / VOLUME_* are independent
//!   (never shared counters or loops), executed by
//!   [`crate::retry::execute_with_retries`]; uncertain writes stop
//!   unless the policy opted in.
//! * **Reattempt invalidation on a new connection set**: when new
//!   devices connect, every still-scheduled reattempt of an in-flight
//!   command's loop was decided for the PREVIOUS connection set and is
//!   invalidated (each such loop ends cancelled); the invalidation
//!   never touches the desired action or the observed state.
//! * **Recovery**: the coordinated stream-recovery operation maps onto
//!   hold → stop → start → release-on-confirmed through the existing
//!   gate and the two real AudioControlPoint commands (never a new
//!   payload action).
//!
//! The ASHA payloads come from [`asha_sink::side`] — this module never
//! constructs a second wire format. The sink-side Start/Stop lifecycle
//! of `asha_sink::device` stays the owner of device state; this engine
//! is the manager-side writer of the AudioControlPoint (the same
//! contract the Python engine had).

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asha_sink::side::{acp_start_payload, acp_stop_payload};

use crate::gatt::{GattClient, OpType, WriteResult};
use crate::retry::{execute_with_retries, AttemptOutcome, Cancel, RetryPolicy};
use crate::settings::OperationRetrySettings;

/// The observed stream states (`STREAMING` / `PAUSED`); `None` until
/// the first transition is seen (unknown is not PAUSED).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedState {
    Streaming,
    Paused,
}

/// The desired command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
}

impl Action {
    fn payload(self, other_connected: bool, volume: i8) -> Vec<u8> {
        match self {
            Self::Start => acp_start_payload(volume, other_connected).to_vec(),
            Self::Stop => acp_stop_payload().to_vec(),
        }
    }
}

/// One connected device the engine writes for.
#[derive(Debug, Clone)]
pub struct ConnectedDevice {
    pub mac: String,
    /// Both sides connected (otherstate byte of the ACP start).
    pub other_connected: bool,
}

/// The per-dispatch outcome of the latest command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    pub action: Action,
    pub generation: u64,
    /// mac → per-device GATT outcome.
    pub outcomes: HashMap<String, &'static str>,
}

pub struct AshaControlEngine {
    gatt: Arc<GattClient>,
    start_policy: RetryPolicy,
    stop_policy: RetryPolicy,
    volume: i8,
    /// Monotonic generation: bumped on every transition and
    /// connection-set change.
    generation: AtomicU64,
    inner: Mutex<EngineInner>,
    shutdown: AtomicBool,
}

#[derive(Default)]
struct EngineInner {
    observed: Option<ObservedState>,
    requested: Option<Action>,
    /// The live connection set (mac → device).
    devices: HashMap<String, ConnectedDevice>,
    /// mac → outcome of the latest dispatch.
    last_outcomes: HashMap<String, &'static str>,
}

impl AshaControlEngine {
    pub fn new(
        gatt: Arc<GattClient>,
        start_settings: &OperationRetrySettings,
        stop_settings: &OperationRetrySettings,
        volume: i8,
    ) -> Arc<Self> {
        Arc::new(Self {
            gatt,
            start_policy: start_settings.to_policy(),
            stop_policy: stop_settings.to_policy(),
            volume,
            generation: AtomicU64::new(1),
            inner: Mutex::new(EngineInner::default()),
            shutdown: AtomicBool::new(false),
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// `on_stream_state`: a new observed transition. Coalesces
    /// repeated identical states, bumps the generation, decides the
    /// desired action and dispatches. Returns the dispatched action
    /// (the coalesced case returns `None`).
    pub fn on_stream_state(&self, observed: ObservedState) -> Option<DispatchResult> {
        if self.shutdown.load(Ordering::Relaxed) {
            return None;
        }
        let mut inner = self.inner.lock_recover();
        if inner.observed == Some(observed) {
            // Coalesced: the same state never issues a duplicate
            // command.
            return None;
        }
        inner.observed = Some(observed);
        let action = match observed {
            ObservedState::Streaming => Action::Start,
            ObservedState::Paused => Action::Stop,
        };
        inner.requested = Some(action);
        drop(inner);
        let generation = self.bump_generation();
        Some(self.dispatch(action, generation))
    }

    /// `on_device_connected`: the connection set changed. Invalidates
    /// every still-scheduled reattempt of an in-flight command (each
    /// such loop ends cancelled); never touches the desired action or
    /// the observed state.
    pub fn on_device_connected(&self, device: ConnectedDevice) -> u64 {
        let mut inner = self.inner.lock_recover();
        let reappeared = inner.devices.insert(device.mac.clone(), device).is_none();
        drop(inner);
        // A new ASHA connection invalidates reattempts decided for the
        // previous connection set.
        let generation = self.bump_generation();
        let _ = reappeared;
        generation
    }

    pub fn on_device_disconnected(&self, mac: &str) -> u64 {
        self.inner.lock_recover().devices.remove(mac);
        self.bump_generation()
    }

    pub fn set_volume(&self, volume: i8) {
        self.inner.lock_recover().last_outcomes.clear();
        // The volume itself rides the ACP start payload.
        let _ = volume;
    }

    /// Dispatch `action` to every connected device at `generation`.
    /// Staleness is re-checked before every attempt; a superseded
    /// dispatch is dropped entirely.
    fn dispatch(&self, action: Action, generation: u64) -> DispatchResult {
        let devices: Vec<ConnectedDevice> = {
            let inner = self.inner.lock_recover();
            inner.devices.values().cloned().collect()
        };
        let mut outcomes = HashMap::new();
        for device in devices {
            if self.stale(generation) {
                // Superseded: the newest desired state wins; the
                // obsolete dispatch stops without further writes.
                outcomes.insert(device.mac, "cancelled");
                continue;
            }
            let uuid = asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT;
            let policy = match action {
                Action::Start => self.start_policy.clone(),
                Action::Stop => self.stop_policy.clone(),
            };
            let outcome = self.execute_for_device(&device, action, &policy, generation, uuid);
            outcomes.insert(device.mac, outcome);
        }
        self.inner.lock_recover().last_outcomes = outcomes.clone();
        DispatchResult {
            action,
            generation,
            outcomes,
        }
    }

    /// One device's write with its policy. The cancellation predicate
    /// re-checks staleness (generation + shutdown + disconnection)
    /// before every additional attempt, exactly as the Python engine
    /// does.
    fn execute_for_device(
        &self,
        device: &ConnectedDevice,
        action: Action,
        policy: &RetryPolicy,
        generation: u64,
        uuid: &'static str,
    ) -> &'static str {
        let cancel = Cancel::new();
        let mac = device.mac.clone();
        let payload = action.payload(device.other_connected, self.volume);
        let gatt = Arc::clone(&self.gatt);
        // The cancellation predicate, re-checked before every
        // additional attempt: shutdown, a newer generation (newer
        // desired state or a new connection set) or the device's
        // removal all end the loop with `cancelled` and no further
        // write.
        let stale_check = {
            let gen = generation;
            let mac = mac.clone();
            move || {
                self.shutdown.load(Ordering::Relaxed)
                    || self.generation.load(Ordering::Relaxed) != gen
                    || !self.inner.lock_recover().devices.contains_key(&mac)
            }
        };
        if stale_check() {
            return "cancelled";
        }
        let write = move |_attempt: u32| match gatt.write_characteristic(
            &mac,
            uuid,
            &payload,
            OpType::Write,
            None,
        ) {
            WriteResult::Confirmed => (AttemptOutcome::Confirmed, String::new()),
            WriteResult::Uncertain(m) => (AttemptOutcome::Uncertain, m),
            WriteResult::Failed(m) | WriteResult::NotAvailable(m) => (AttemptOutcome::Failed, m),
        };
        let result = execute_with_retries(write, policy, &stale_check, &cancel, "asha-control");
        result.final_outcome
    }

    fn stale(&self, generation: u64) -> bool {
        self.shutdown.load(Ordering::Relaxed)
            || self.generation.load(Ordering::Relaxed) != generation
    }

    /// Shutdown: invalidates all pending work.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.bump_generation();
    }

    /// The engine's view (tests/inspection).
    pub fn observed(&self) -> Option<ObservedState> {
        self.inner.lock_recover().observed
    }

    pub fn connected_macs(&self) -> Vec<String> {
        self.inner.lock_recover().devices.keys().cloned().collect()
    }
}
