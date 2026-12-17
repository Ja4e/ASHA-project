// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connection coordinator — the application-level policy that
//! Python's `BluetoothScanner` + `BluetoothConnector` + device manager
//! Implemented around the transport.
//!
//! The transport (discovery, connect, GATT, pairing gate, secondary
//! Reconnect, BlueZ-restart recovery) is the `asha-bluetooth`
//! Manager, used NATIVELY — no FFI, no adapter layer. The
//! Coordinator owns:
//!
//! * the device registry: primary/secondary classification by
//!   configured name (`APP.PRIMARY_DEVICES` / `APP.SECONDARY_DEVICES`),
//!   the blacklist, the max-devices policy (`APP.MAX_DEVICES`,
//!   `APP.PRIMARY_ONLY`, `APP.SECONDARY_ONLY`, `--secondary-max-connections`);
//! * the auto-connect policy: an ASHA device that becomes Ready is
//!   connected when it satisfies the policy (`BT.AUTO_CONNECT`);
//! * the post-connect tail: trust/pair through the manager's gate
//!   (`BT.PAIR_BEFORE_CONNECT` is the manager's own gate) and the
//!   gATT volume application (`APP.LOUDNESS`, `GATT.VOLUME_VALUE` /
//!   `GATT.VOLUME_SEC_VALUE` on the ASHA volume characteristic);
//! * the disconnect policy: a lost primary requests a backend restart
//!   when `APP.RECONNECT`, otherwise shutdown; secondaries go through
//!   the manager's reconnect worker (`RECONN.SECONDARY_*`);
//! * the audio trigger: the combiner starts when at least one primary
//!   and one secondary are connected, stops when a side is lost.
//!
//! All state transitions are event-driven (the manager callback);
//! Nothing polls for device state. The single recovery coordinator
//! (readiness generations, acknowledged starts, stale-callback
//! Protection) stays inside the manager — untouched, not duplicated.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asha_bluetooth::manager::{AdapterPowerState, ManagerEvent, ManagerSettings};
use asha_core::poison::PoisonPolicy;
use serde_json::{json, Value};

use crate::logging::Logger;
use crate::sink::SinkLine;

mod policy;
mod settings;
#[cfg(test)]
mod tests;

pub use policy::Policy;
pub use settings::manager_settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Primary,
    Secondary,
}

#[derive(Debug, Clone)]
pub struct DeviceEntry {
    /// The MAC (identity; read by tests and diagnostics).
    #[allow(dead_code)]
    pub mac: String,
    pub name: String,
    pub kind: DeviceKind,
    pub connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Connect,
    SkipPolicy,
    SkipBlacklist,
    SkipDuplicate,
    SkipMaxDevices,
}

/// What the coordinator decided for one event (diagnostics + tests).
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    ConnectAttempted {
        mac: String,
        name: String,
    },
    Connected {
        mac: String,
        name: String,
        kind: DeviceKind,
    },
    Disconnected {
        mac: String,
        name: String,
        kind: DeviceKind,
    },
    VolumeApplied {
        mac: String,
        byte: u8,
    },
    SinkStart {
        mac: String,
    },
    SinkStop,
    CombinerStart,
    CombinerStop,
    RestartRequested {
        reason: String,
    },
    ShutdownRequested {
        reason: String,
    },
    NoOp {
        reason: String,
    },
}

/// The pluggable side effects (so tests can drive the policy without
/// A D-Bus manager).
pub trait CoordinatorDeps: Send + Sync {
    fn connect(&self, mac: &str) -> bool;
    fn set_trusted(&self, mac: &str) -> bool;
    fn write_volume(&self, mac: &str, uuid: &str, byte: u8) -> bool;
    fn start_sink(&self, mac: &str) -> bool;
    fn stop_sink(&self) -> bool;
    fn combiner_running(&self) -> bool;
    fn combiner_start(&self) -> bool;
    fn combiner_stop(&self) -> bool;
    /// Dispatch the secondary reconnect worker for a lost device
    /// (`manager.py:889-894`); false when no engine is wired.
    fn start_secondary_reconnect(&self, mac: &str, name: &str) -> bool;
    /// Connector.py:418-420: consume the terminal device-not-available
    /// Classification at the failure decision point (true = the failed
    /// Attempt ended terminally: BlueZ no longer exports the device
    /// Object). The default (no manager wired) is never terminal.
    fn take_terminal_not_available(&self, _mac: &str) -> bool {
        false
    }
    /// Connector.py:406-407: APP.REMOVE_ON_TIMEOUT's DIRECT backend
    /// Removal at the failure decision point — never through the
    /// Removal-policy register (the app decides from the resolved
    /// Flag; the default is a no-op).
    fn remove_on_timeout_if_enabled(&self, _mac: &str) {}
    fn request_restart(&self, reason: &str);
    fn request_shutdown(&self, reason: &str);
    #[allow(dead_code)]
    fn log(&self, level: u8, message: &str);
}

pub struct Coordinator {
    pub policy: Policy,
    /// Live configured device identity lists (names/MACs) updated by
    /// the first-run setup commit. None = use the immutable startup
    /// `policy` lists. Consulted before the policy so a committed
    /// setup takes effect immediately without restarting the manager.
    live_device_lists: Mutex<Option<(Vec<String>, Vec<String>)>>,
    /// Verified known-aid reader (GATT-verified `(hi_sync_id, side)`
    /// and transport-address history). Lets a rotated MAC be classified
    /// as its configured role without changing the canonical config
    /// schema. None in unit tests that do not wire known aids.
    known_aids_resolver: Option<Arc<crate::app::known_aids_resolver::KnownAidResolver>>,
    devices: Mutex<HashMap<String, DeviceEntry>>,
    processed: Mutex<HashSet<String>>,

    /// The per-mac connect-failure cooldown gate (APP.CONNECT_FAILURE_*).
    pub cooldown: Option<std::sync::Arc<crate::app::connect_cooldown::ConnectCooldown>>,
    /// The connection-delay pacing gate (DELAY.*, delay.py): None when
    /// Disabled — the coordinator then never defers a connect.
    pub connection_delay:
        Option<std::sync::Arc<crate::app::connection_delay::ConnectionDelayManager>>,
    /// The BlueZ device-removal policies (REMOVAL.*,
    /// Removal_policy.py): the intentionally-removed register gates
    /// Dispatch and the secondary reconnect. Set once, in run (the
    /// Backend resolves the live manager lazily).
    pub removal: std::sync::OnceLock<std::sync::Arc<crate::app::removal_policy::RemovalPolicy>>,
    /// The controller recovery (CONTROLLER.*): counts
    /// Consecutive failed primary attempts and runs the
    /// Bluetooth-wide off/on cycle when the threshold fires while no
    /// Primary is connected. Set once, in run, only when
    /// RESTART_ENABLED or OFF_ON_EXIT is on.
    pub controller:
        std::sync::OnceLock<std::sync::Arc<asha_bluetooth::controller::ControllerRecovery>>,
    /// Macs whose connect an active delay gate declined (the Python
    /// Scanner's later re-match retries them; here the main loop's
    /// Deferred pass does).
    deferred: Mutex<HashSet<String>>,
    /// Authoritative adapter READY gate mirrored from the manager's
    /// AdapterPowerChanged events (default ready so pure coordinator
    /// tests without an adapter keep their historical behavior).
    adapter_ready: AtomicBool,
    adapter_generation: AtomicU64,
    last_adapter_state: Mutex<Option<AdapterPowerState>>,
    /// Devices whose DeviceRemoved arrived while the adapter was not
    /// READY: adapter-induced teardown, identity and retry history are
    /// preserved and the normal connect dispatch resumes when BlueZ
    /// re-exports the device after power-on.
    detached_devices: Mutex<HashSet<String>>,
    /// Devices that were connected when the adapter left READY. On the
    /// next READY their reconnect workers are re-armed if BlueZ kept
    /// the paired Device1 object instead of removing it.
    pending_adapter_recovery: Mutex<HashSet<String>>,
    /// The last volume byte the application APPLIED : the
    /// GUI manual write or a previous post-connect write recorded it,
    /// So a later post-connect write re-asserts what the user last
    /// Chose instead of the static `GATT.VOLUME_VALUE` /
    /// `GATT.VOLUME_SEC_VALUE` (the "keeps applying the older volume"
    /// Report: a reconnect must never undo the user's last choice).
    last_volume: Mutex<Option<u8>>,
    deps: Arc<dyn CoordinatorDeps>,
    logger: Logger,
}

/// Decode one requested volume byte string under
/// `ASHA.VOLUME_BYTE_BASE` (16): Python's `int(s, base)` shape — the
/// Base-matching `0x`/`0o`/`0b` prefix is accepted, anything
/// Undecodable falls back to the sink-side default 0xff.
fn volume_byte(value: &str, base: i64) -> u8 {
    let t: String = value.trim().chars().filter(|&c| c != '_').collect();
    let b = t.as_str();
    let b = match base {
        16 => b
            .strip_prefix("0x")
            .or_else(|| b.strip_prefix("0X"))
            .unwrap_or(b),
        8 => b
            .strip_prefix("0o")
            .or_else(|| b.strip_prefix("0O"))
            .unwrap_or(b),
        2 => b
            .strip_prefix("0b")
            .or_else(|| b.strip_prefix("0B"))
            .unwrap_or(b),
        _ => b,
    };
    if !(2..=36).contains(&base) || b.is_empty() {
        return 0xff;
    }
    i64::from_str_radix(b, base as u32)
        .map(|v| (v & 0xff) as u8)
        .unwrap_or(0xff)
}

impl Coordinator {
    pub fn new(policy: Policy, deps: Arc<dyn CoordinatorDeps>, logger: Logger) -> Self {
        Self {
            policy,
            live_device_lists: Mutex::new(None),
            known_aids_resolver: None,
            devices: Mutex::new(HashMap::new()),
            processed: Mutex::new(HashSet::new()),
            cooldown: None,
            connection_delay: None,
            removal: std::sync::OnceLock::new(),
            controller: std::sync::OnceLock::new(),
            deferred: Mutex::new(HashSet::new()),
            adapter_ready: AtomicBool::new(true),
            adapter_generation: AtomicU64::new(0),
            last_adapter_state: Mutex::new(None),
            detached_devices: Mutex::new(HashSet::new()),
            pending_adapter_recovery: Mutex::new(HashSet::new()),
            last_volume: Mutex::new(None),
            deps,
            logger,
        }
    }

    /// Record the last volume byte the application applied (the
    /// Application's `volume_applied` choke point calls this on every
    /// Confirmed write — GUI manual or post-connect): later
    /// Post-connect writes and the sink's `VOLUME` sync carry it.
    pub fn note_applied_volume(&self, byte: u8) {
        *self.last_volume.lock_recover() = Some(byte);
    }

    /// The startup seed: the configured startup volume
    /// (`ASHA.SINK_VOLUME` under `ASHA.STARTUP_VOLUME_ENABLED`), so
    /// The session's first post-connect write matches the config.
    pub fn seed_volume(&self, volume: Option<i64>) {
        *self.last_volume.lock_recover() = volume.map(|v| v.clamp(-128, 0) as i8 as u8);
    }

    /// The last applied volume byte (the seed, or the most recent
    /// Confirmed write): what a post-connect write re-asserts.
    pub fn last_volume(&self) -> Option<u8> {
        *self.last_volume.lock_recover()
    }

    #[allow(dead_code)]
    pub fn devices(&self) -> Vec<DeviceEntry> {
        self.devices.lock_recover().values().cloned().collect()
    }

    /// Update the live configured device identity lists (first-run
    /// setup commit). Takes effect for subsequent classification and
    /// manager event replays immediately.
    pub fn set_configured_devices(&self, primary: Vec<String>, secondary: Vec<String>) {
        *self.live_device_lists.lock_recover() = Some((primary, secondary));
    }

    /// Wire the verified known-aids resolver (bootstrap calls this
    /// once before the coordinator is shared).
    pub fn set_known_aids_resolver(
        &mut self,
        resolver: Arc<crate::app::known_aids_resolver::KnownAidResolver>,
    ) {
        self.known_aids_resolver = Some(resolver);
    }

    fn classify_device(&self, alias: &str, mac: &str) -> Option<DeviceKind> {
        let live = self.live_device_lists.lock_recover();
        let (primary, secondary): (&[String], &[String]) = match live.as_ref() {
            Some((primary, secondary)) => (primary.as_slice(), secondary.as_slice()),
            None => (
                self.policy.primary_devices.as_slice(),
                self.policy.secondary_devices.as_slice(),
            ),
        };
        if let Some(kind) = policy::classify_lists(primary, secondary, alias, mac) {
            return Some(kind);
        }
        // Rotation: a tracked MAC that resolves to a GATT-verified
        // known-aid identity (store last MAC, persisted address
        // history, or a live advert claim for that identity) matches a
        // configured EXACT MAC entry for that identity. Advert prefix /
        // name fragments never classify here.
        if let Some(resolver) = self.known_aids_resolver.as_ref() {
            if let Some(aid) = resolver.candidate_for(mac) {
                let macs = resolver.macs_for_identity(aid.hi_sync_id, aid.side);
                if let Some(kind) = policy::classify_identity_macs(primary, secondary, &macs) {
                    return Some(kind);
                }
            }
        }
        None
    }

    /// Adopt a device whose full GATT identity was verified at
    /// DeviceReady even though no candidate classification happened at
    /// Added time (e.g. a rotated address without an advert). Returns
    /// the classified kind when newly tracked.
    pub fn adopt_verified_device(
        &self,
        mac: &str,
        alias: &str,
        connected: bool,
    ) -> Option<DeviceKind> {
        if self.devices.lock_recover().contains_key(mac) {
            return None;
        }
        if self.policy.is_blacklisted(alias) || self.policy.is_blacklisted(mac) {
            return None;
        }
        let kind = self.classify_device(alias, mac)?;
        let name = if alias.trim().is_empty() {
            mac.to_owned()
        } else {
            alias.to_owned()
        };
        let mut devices = self.devices.lock_recover();
        if devices.contains_key(mac) {
            return None;
        }
        devices.insert(
            mac.to_owned(),
            DeviceEntry {
                mac: mac.to_owned(),
                name: name.clone(),
                kind,
                connected,
            },
        );
        drop(devices);
        self.logger.info(&format!(
            "[COORD] adopted verified hearing aid {name} ({mac}) as {kind:?} by its GATT-verified \
             identity (transport address rotation)"
        ));
        Some(kind)
    }

    /// Connected primaries (the combiner/audio-start rule counts
    /// Connected devices, like device_manager.primary_count).
    pub fn primary_count(&self) -> usize {
        self.devices
            .lock_recover()
            .values()
            .filter(|d| d.kind == DeviceKind::Primary && d.connected)
            .count()
    }

    pub fn secondary_count(&self) -> usize {
        self.devices
            .lock_recover()
            .values()
            .filter(|d| d.kind == DeviceKind::Secondary && d.connected)
            .count()
    }

    /// One manager event → the policy decision(s). This is the ONLY
    /// Place device state mutates, driven by the manager callback.
    pub fn on_event(&self, event: &ManagerEvent) -> Vec<Decision> {
        match event {
            ManagerEvent::DeviceAdded {
                mac,
                alias,
                connected,
                ..
            } => {
                if !self.policy.poll_devices_enabled {
                    // APP.POLL_DEVICES_ENABLED=false: the scanner's automatic
                    // Dispatch is gated before submission.
                    self.logger.debug(&format!(
                        "Automatic dispatch of {alias} skipped: APP.POLL_DEVICES_ENABLED=false"
                    ));
                    return vec![Decision::NoOp {
                        reason: "poll-devices-disabled".into(),
                    }];
                }
                self.on_added(mac, alias, *connected)
            }
            ManagerEvent::DeviceReady { mac, .. } => self.on_ready(mac),
            ManagerEvent::DeviceDisconnected { mac } => self.on_disconnected(mac),
            ManagerEvent::DeviceRemoved { mac } => self.on_removed(mac),
            ManagerEvent::Reconnected { mac } => self.on_ready(mac),
            ManagerEvent::BluezRestarted { .. } => {
                // The manager already invalidated its caches and
                // Re-registered everything; our registry follows: the
                // Devices are re-enumerated by the next events.
                self.logger
                    .info("BlueZ restarted: device registry follows the manager's re-enumeration");
                vec![Decision::NoOp {
                    reason: "bluez-restarted".into(),
                }]
            }
            ManagerEvent::AdapterPowerChanged {
                state, generation, ..
            } => self.on_adapter_power_changed(*state, *generation),
            _ => vec![],
        }
    }

    pub fn adapter_ready(&self) -> bool {
        self.adapter_ready.load(Ordering::SeqCst)
    }

    pub fn adapter_generation(&self) -> u64 {
        self.adapter_generation.load(Ordering::SeqCst)
    }

    /// React to the authoritative adapter power state machine. On
    /// non-READY: clean up active stream sessions once (stop sink /
    /// combiner) and suppress ordinary reconnect/restart loops while
    /// preserving device identity and retry history. On READY: resume
    /// deferred connects and normal readiness/sink recovery.
    pub fn on_adapter_power_changed(
        &self,
        state: AdapterPowerState,
        generation: u64,
    ) -> Vec<Decision> {
        let was_ready = self.adapter_ready.swap(state.is_ready(), Ordering::SeqCst);
        self.adapter_generation.store(generation, Ordering::SeqCst);
        let state_changed = {
            let mut last = self.last_adapter_state.lock_recover();
            let changed = *last != Some(state);
            *last = Some(state);
            changed
        };
        let mut out = Vec::new();
        if !state.is_ready() {
            let connected: Vec<DeviceEntry> = self
                .devices
                .lock_recover()
                .values()
                .filter(|d| d.connected)
                .cloned()
                .collect();
            let mut stopped_sink = false;
            let mut stopped_combiner = false;
            for entry in connected {
                if let Some(d) = self.devices.lock_recover().get_mut(&entry.mac) {
                    d.connected = false;
                }
                self.pending_adapter_recovery
                    .lock_recover()
                    .insert(entry.mac.clone());
                out.push(Decision::Disconnected {
                    mac: entry.mac.clone(),
                    name: entry.name.clone(),
                    kind: entry.kind,
                });
                if entry.kind == DeviceKind::Primary && !stopped_sink {
                    self.deps.stop_sink();
                    out.push(Decision::SinkStop);
                    stopped_sink = true;
                }
            }
            if (self.deps.combiner_running() || was_ready) && self.deps.combiner_running() {
                self.deps.combiner_stop();
                out.push(Decision::CombinerStop);
                stopped_combiner = true;
            }
            tracing::info!(
                "[COORD] adapter state={} generation={}: sessions cleaned up \
                 (sink_stopped={}, combiner_stopped={}); reconnect workers suspended, \
                 no reconnect loop or ASHA sink restart dispatched",
                state,
                generation,
                stopped_sink,
                stopped_combiner
            );
            if state_changed {
                self.logger.info(&format!(
                    "[COORD] adapter {} (generation {}): recovery suspended; sessions cleaned up",
                    state, generation
                ));
            }
            out.push(Decision::NoOp {
                reason: format!("adapter {state} generation {generation}: recovery suspended"),
            });
            out
        } else {
            tracing::info!(
                "[COORD] adapter state=READY generation={}: resuming normal readiness/sink \
                 recovery (deferred connects: {})",
                generation,
                self.deferred.lock_recover().len()
            );
            if state_changed || !was_ready {
                self.logger.info(&format!(
                    "[COORD] adapter READY (generation {}): pending recovery resumed",
                    generation
                ));
            }
            out.extend(self.retry_deferred_connects());
            let pending: Vec<String> = self
                .pending_adapter_recovery
                .lock_recover()
                .drain()
                .collect();
            for mac in pending {
                if self.detached_devices.lock_recover().contains(&mac) {
                    continue;
                }
                if self
                    .removal
                    .get()
                    .is_some_and(|r| r.is_intentionally_removed(&mac))
                {
                    continue;
                }
                let Some(entry) = self.devices.lock_recover().get(&mac).cloned() else {
                    continue;
                };
                if entry.connected {
                    continue;
                }
                let reconnect = match entry.kind {
                    DeviceKind::Primary => self.policy.primary_reconnect,
                    DeviceKind::Secondary => self.policy.secondary_reconnect,
                };
                if reconnect && self.deps.start_secondary_reconnect(&mac, &entry.name) {
                    tracing::info!(
                        "[COORD] adapter READY generation={generation}: re-armed reconnect \
                         worker for {mac} ({:?})",
                        entry.kind
                    );
                }
            }
            out.push(Decision::NoOp {
                reason: format!("adapter READY generation {generation}: recovery resumed"),
            });
            out
        }
    }

    fn on_added(&self, mac: &str, alias: &str, connected: bool) -> Vec<Decision> {
        let Some(kind) = self.classify_device(alias, mac) else {
            return vec![Decision::NoOp {
                reason: format!("unclassified device {alias}"),
            }];
        };
        if self.policy.is_blacklisted(alias) || self.policy.is_blacklisted(mac) {
            return vec![Decision::NoOp {
                reason: format!("blacklisted {alias}"),
            }];
        }
        // The monitor re-enumerates periodically and re-emits
        // DeviceAdded for KNOWN devices: never clobber the live
        // Connection state with a fresh entry.
        let was_detached = self.detached_devices.lock_recover().remove(mac);
        let newly_tracked = {
            let mut devices = self.devices.lock_recover();
            if devices.contains_key(mac) {
                false
            } else {
                devices.insert(
                    mac.to_string(),
                    DeviceEntry {
                        mac: mac.to_string(),
                        name: alias.to_string(),
                        kind,
                        connected: false,
                    },
                );
                true
            }
        };
        if !newly_tracked && !(was_detached && !connected && self.adapter_ready()) {
            return vec![Decision::NoOp {
                reason: format!("tracked {alias} as {kind:?}"),
            }];
        }
        let mut out = vec![Decision::NoOp {
            reason: format!("tracked {alias} as {kind:?}"),
        }];
        // The Python scanner's dispatch (scanner.py::_maybe_dispatch):
        // A NEWLY tracked device whose name matched a configured
        // Filter is submitted to the connector once — GATT resolution
        // And ASHA validation happen DURING the connection, never as
        // A precondition of the dispatch. An already-connected device
        // (the adoption path: app start while the aid was connected)
        // Skips the dispatch and is adopted by the readiness path.
        if connected {
            out.push(Decision::NoOp {
                reason: format!(
                    "{mac} ({alias}) already connected at sighting; dispatch skipped, \
                     awaiting readiness"
                ),
            });
            return out;
        }
        let entry = self.devices.lock_recover().get(mac).cloned();
        let Some(entry) = entry else {
            return out;
        };
        let connected_now: HashMap<String, DeviceEntry> = self
            .devices
            .lock_recover()
            .iter()
            .filter(|(_, d)| d.connected)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        match self
            .policy
            .admit(&entry.kind, &entry.name, mac, &connected_now)
        {
            Action::Connect => {
                if let Some(decline) = self.connect_declined(mac) {
                    out.push(decline);
                } else {
                    self.connect_attempt(mac, &entry, &mut out);
                }
            }
            Action::SkipDuplicate => out.push(Decision::NoOp {
                reason: format!("already connected {mac}"),
            }),
            Action::SkipBlacklist => out.push(Decision::NoOp {
                reason: format!("blacklisted {mac}"),
            }),
            Action::SkipPolicy => out.push(Decision::NoOp {
                reason: format!("policy excludes {mac}"),
            }),
            Action::SkipMaxDevices => out.push(Decision::NoOp {
                reason: format!("max devices reached; skip {mac}"),
            }),
        }
        out
    }

    /// The pre-attempt dispatch gates shared by the added-time and
    /// Readiness-time connect paths (the Python connector's guarded
    /// Decision points): intentional removal, the connection delay
    /// (deferring the mac for the main loop's retry pass), and the
    /// Connect-failure cooldown. Returns the declining `NoOp` when a
    /// Gate blocks the attempt, `None` when the connect may proceed.
    fn connect_declined(&self, mac: &str) -> Option<Decision> {
        // The intentionally-removed dispatch gate
        // (connector.py:1541-1543): a mac removed by a policy
        // Decision this session is never rediscovered into a
        // Reconnect/pair/remove loop.
        if let Some(removal) = self.removal.get() {
            if removal.is_intentionally_removed(mac) {
                return Some(Decision::NoOp {
                    reason: format!("{mac} intentionally removed this session (REMOVAL policy)"),
                });
            }
        }
        // Adapter READY gate: never dispatch Connect while the adapter
        // is OFF/DISABLING/RESTORING/unavailable. Keep the device in
        // the deferred set so READY resumes normal dispatch promptly.
        if !self.adapter_ready() {
            self.deferred.lock_recover().insert(mac.to_string());
            return Some(Decision::NoOp {
                reason: format!("adapter not ready: {mac} connect deferred until READY"),
            });
        }
        // The connection-delay dispatch gate
        // (connector.py:747-748): an active gate declines the
        // Connect cheaply — the device is re-dispatched by the
        // Main loop's deferred pass (the Python scanner's
        // Later re-match).
        if let Some(delay) = &self.connection_delay {
            if delay.is_active(std::time::Instant::now()) {
                self.deferred.lock_recover().insert(mac.to_string());
                return Some(Decision::NoOp {
                    reason: format!("connection delay active for {mac}"),
                });
            }
        }
        // The cooldown gate sits BEFORE the connect attempt: a
        // Cooling mac is rejected cheaply, in memory (no
        // Worker, no slot, no retry storm). Adoption of an
        // Already-connected device happens elsewhere and is
        // Never blocked by this gate.
        if let Some(cooldown) = &self.cooldown {
            if let crate::app::connect_cooldown::CooldownVerdict::Cooling { remaining } =
                cooldown.gate(mac)
            {
                return Some(Decision::NoOp {
                    reason: format!(
                        "{mac} cooling down ({remaining:.1}s left after connect failures)"
                    ),
                });
            }
        }
        None
    }

    /// One guarded connection attempt (the Python connector's attempt
    /// Body): the decision, the transport call, and the failure
    /// Decision point. Returns `true` when the connect succeeded.
    fn connect_attempt(&self, mac: &str, entry: &DeviceEntry, out: &mut Vec<Decision>) -> bool {
        out.push(Decision::ConnectAttempted {
            mac: mac.to_string(),
            name: entry.name.clone(),
        });
        if !self.deps.connect(mac) {
            // Connector.py:396-431 — the guarded off-loop
            // Failure decision point (a FULL attempt that
            // Returned False has by definition exhausted its
            // Tries or ended terminally):
            // 1. APP.REMOVE_ON_TIMEOUT's direct backend removal
            // (never the policy register), then
            // 2. the ON_CONNECT_FAILURE / ON_RETRY_EXHAUSTED
            // Policies with the CONSUMED terminal
            // Classification (permanent vs transient:
            // A transient failure never enters the
            // Intentional-removal register through the
            // Permanent path).
            self.deps.remove_on_timeout_if_enabled(mac);
            let permanent = self.deps.take_terminal_not_available(mac);
            self.logger.debug(&format!(
                "Failure decision point for {mac}: permanent={permanent}"
            ));
            if let Some(removal) = self.removal.get() {
                removal.remove_for_connection_failure(mac, permanent, true);
            }
            if let Some(cooldown) = &self.cooldown {
                cooldown.record_failure(mac);
            }
            // (CONTROLLER.*): a completed failed PRIMARY
            // Attempt feeds the recovery counter; the trigger only
            // Fires while no primary is connected.
            if entry.kind == DeviceKind::Primary {
                let primary_connected = {
                    let devices = self.devices.lock_recover();
                    devices
                        .values()
                        .any(|d| d.kind == DeviceKind::Primary && d.connected)
                };
                if let Some(controller) = self.controller.get() {
                    let decision = controller.note_primary_failure(primary_connected);
                    if decision == asha_bluetooth::controller::FailureDecision::RecoveryStarted {
                        self.logger.warn(
                            "[CONTROLLER] consecutive primary failures reached \
                             CONTROLLER.FAILURE_THRESHOLD; the Bluetooth-wide off/on \
                             recovery cycle started",
                        );
                    }
                }
                // APP.RESET_ON_FAILURE (connector.py:1003): a failed
                // PRIMARY attempt before anything streams (no primary
                // Connected — the Python's `not runtime.asha_started`)
                // Rolls the device table back to empty.
                if self.policy.reset_on_failure && !primary_connected {
                    self.clear_all();
                    self.logger.info(
                        "APP.RESET_ON_FAILURE: primary connect failed before any stream; \
                         device table cleared",
                    );
                }
            }
            self.logger
                .warn(&format!("Connect failed for {}", entry.name));
            return false;
        }
        if let Some(cooldown) = &self.cooldown {
            cooldown.record_success(mac);
        }
        // A connected primary clears the controller's failure run.
        if entry.kind == DeviceKind::Primary {
            if let Some(controller) = self.controller.get() {
                controller.note_primary_connected();
            }
        }
        true
    }

    fn on_ready(&self, mac: &str) -> Vec<Decision> {
        let entry = {
            let devices = self.devices.lock_recover();
            devices.get(mac).cloned()
        };
        // An untracked device (not classified at Added time, e.g. an
        // Empty alias on the first sighting) is classified on Ready
        // From the manager's current view — the Python scanner's
        // Re-evaluation on the connect path.
        let entry = match entry {
            Some(e) => e,
            None => {
                return vec![Decision::NoOp {
                    reason: format!("ready for untracked {mac}"),
                }]
            }
        };
        let connected: HashMap<String, DeviceEntry> = self
            .devices
            .lock_recover()
            .iter()
            .filter(|(_, d)| d.connected)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut out = Vec::new();
        match self.policy.admit(&entry.kind, &entry.name, mac, &connected) {
            Action::Connect => {
                // The shared dispatch gates (intentional removal,
                // Connection delay, cooldown) — the same ones the
                // Added-time dispatch path applies.
                if let Some(decline) = self.connect_declined(mac) {
                    return vec![decline];
                }
                if !self.connect_attempt(mac, &entry, &mut out) {
                    return out;
                }
                // Post-connect tail: trust (the pairing gate governs),
                // Then the GATT volume when loudness is on.
                self.deps.set_trusted(mac);
                if let Some(d) = self.devices.lock_recover().get_mut(mac) {
                    d.connected = true;
                }
                out.push(Decision::Connected {
                    mac: mac.to_string(),
                    name: entry.name.clone(),
                    kind: entry.kind,
                });
                if self.policy.gatt_allow && self.policy.loudness && !self.policy.clean_state {
                    // The last applied volume wins : the
                    // User's most recent choice — GUI manual write or
                    // An earlier post-connect write — must survive a
                    // Reconnect; the static per-kind GATT.VOLUME_*
                    // Values are the no-history fallback.
                    // GATT.PER_DEVICE_VOLUME (device_manager.get_vol):
                    // False skips the remembered value entirely — the
                    // Configured per-kind byte is always written.
                    // APP.CLEAN_STATE (asha_monitor.set_clean_state):
                    // True suppresses the automatic sequence entirely
                    // (the Python's one-shot trigger gate).
                    let configured = volume_byte(
                        if entry.kind == DeviceKind::Primary {
                            &self.policy.volume_value
                        } else {
                            &self.policy.volume_sec_value
                        },
                        self.policy.volume_base,
                    );
                    let byte = if self.policy.per_device_volume {
                        self.last_volume.lock_recover().unwrap_or(configured)
                    } else {
                        configured
                    };
                    // Gatt_manager.py:60: the secondary kind writes its
                    // Own characteristic (GATT.VOLUME_SEC_ID).
                    let uuid = if entry.kind == DeviceKind::Primary {
                        &self.policy.volume_uuid
                    } else {
                        &self.policy.volume_sec_uuid
                    };
                    if self.deps.write_volume(mac, uuid, byte) {
                        out.push(Decision::VolumeApplied {
                            mac: mac.to_string(),
                            byte,
                        });
                    }
                }
                // The post-connect tail's final phase
                // (connector.py:1431-1437): arm the pacing gate. The
                // Python tail aborts before this when a shutdown is
                // Already in flight; the coordinator has no shutdown
                // Visibility — arming during teardown is inert (the
                // Gate dies with the process), noted in the // audit.
                if let Some(delay) = &self.connection_delay {
                    delay.start(
                        if entry.kind == DeviceKind::Primary {
                            "primary"
                        } else {
                            "secondary"
                        },
                        self.primary_count(),
                        self.secondary_count(),
                        std::time::Instant::now(),
                    );
                }
                // The sink starts for a PRIMARY connection (the ASHA
                // Stream owner); secondaries join the combiner.
                if entry.kind == DeviceKind::Primary && self.deps.start_sink(mac) {
                    out.push(Decision::SinkStart {
                        mac: mac.to_string(),
                    });
                }
                out.extend(self.evaluate_combiner());
            }
            Action::SkipDuplicate => out.push(Decision::NoOp {
                reason: format!("already connected {mac}"),
            }),
            Action::SkipBlacklist => out.push(Decision::NoOp {
                reason: format!("blacklisted {mac}"),
            }),
            Action::SkipPolicy => out.push(Decision::NoOp {
                reason: format!("policy excludes {mac}"),
            }),
            Action::SkipMaxDevices => out.push(Decision::NoOp {
                reason: format!("max devices reached; skip {mac}"),
            }),
        }
        out
    }

    fn on_disconnected(&self, mac: &str) -> Vec<Decision> {
        let entry = self.devices.lock_recover().get(mac).cloned();
        let Some(entry) = entry else {
            return vec![];
        };
        if !entry.connected {
            return vec![];
        }
        let suppress_recovery = !self.adapter_ready();
        self.disconnect_teardown(mac, entry, suppress_recovery)
    }

    /// The primary/secondary disconnect flow (state + teardown
    /// Decisions). `suppress_recovery` is set for adapter-induced
    /// disconnects: sessions are cleaned up once, but no ordinary
    /// reconnect worker / partial restart / removal loop is started.
    fn disconnect_teardown(
        &self,
        mac: &str,
        entry: DeviceEntry,
        suppress_recovery: bool,
    ) -> Vec<Decision> {
        if let Some(d) = self.devices.lock_recover().get_mut(mac) {
            d.connected = false;
        }
        let mut out = vec![Decision::Disconnected {
            mac: mac.to_string(),
            name: entry.name.clone(),
            kind: entry.kind,
        }];
        // Manager.py:862-878: the policy-driven removal on a
        // Monitor-reported loss while the application keeps running
        // (default off); a failure never changes the existing flow.
        // Suppressed for adapter-induced disconnects: an adapter
        // power-off must not trigger a destructive removal policy.
        if let Some(removal) = self.removal.get() {
            if !suppress_recovery {
                removal.remove_for_unexpected_disconnect(mac);
            }
        }
        // Manager.py:886: the delay gate resets (when configured)
        // BEFORE the secondary-reconnect dispatch — a reconnect is
        // Never delayed by a gate armed before the loss.
        if let Some(delay) = &self.connection_delay {
            delay.handle_disconnect(
                if entry.kind == DeviceKind::Primary {
                    "primary"
                } else {
                    "secondary"
                },
                self.primary_count(),
                self.secondary_count(),
            );
        }
        match entry.kind {
            DeviceKind::Primary => {
                // `_on_device_disconnected` (manager.py:855-905): the
                // Sink is torn down, and the audio combiner stops when
                // A side went empty (Python never STARTS the combiner
                // On the disconnect path). With APP.RECONNECT enabled a
                // Restart is scheduled; with reconnect DISABLED the
                // Python manager does NOTHING further — the application,
                // The remaining devices and the GUI keep running (the
                // Previous Rust code additionally requested shutdown;
                // Finding, fixed in).
                self.deps.stop_sink();
                out.push(Decision::SinkStop);
                if self.deps.combiner_running()
                    && (self.primary_count() == 0 || self.secondary_count() == 0)
                {
                    self.deps.combiner_stop();
                    out.push(Decision::CombinerStop);
                }
                // Stage D: the SAME engine owns primary recovery —
                // presence wake-up, dormancy and generation guards
                // apply identically. The intentionally-removed
                // guard mirrors the secondary branch (a removal
                // decision must never be fought by a worker).
                if suppress_recovery {
                    tracing::info!(
                        "[COORD] {mac} primary disconnect while adapter not READY: \
                         reconnect worker dispatch and ASHA sink restart suppressed"
                    );
                } else {
                    if self.policy.primary_reconnect {
                        let intentionally_removed = self
                            .removal
                            .get()
                            .is_some_and(|r| r.is_intentionally_removed(mac));
                        if !intentionally_removed {
                            self.deps.start_secondary_reconnect(mac, &entry.name);
                        } else {
                            self.logger.info(&format!(
                                "[REMOVAL] {mac} intentionally removed; primary reconnect suppressed"
                            ));
                        }
                    }
                    if self.policy.reconnect {
                        self.deps.request_restart("primary device lost");
                        out.push(Decision::RestartRequested {
                            reason: "primary device lost".into(),
                        });
                    }
                }
            }
            DeviceKind::Secondary => {
                // Manager.py:889-897: with RECONN.SECONDARY_ENABLED the
                // Reconnect worker owns secondary reconnection (backoff,
                // Cancellation and generation guards live in the
                // Engine). An intentionally-removed device is NOT
                // Reconnected: the removal policy decided, and a
                // Reconnect worker here would fight it into a
                // Reconnect/pair/remove loop (manager.py:892-897).
                if suppress_recovery {
                    tracing::info!(
                        "[COORD] {mac} secondary disconnect while adapter not READY: \
                         reconnect worker dispatch suppressed"
                    );
                } else if self.policy.secondary_reconnect {
                    let intentionally_removed = self
                        .removal
                        .get()
                        .is_some_and(|r| r.is_intentionally_removed(mac));
                    if !intentionally_removed {
                        self.deps.start_secondary_reconnect(mac, &entry.name);
                    } else {
                        self.logger.info(&format!(
                            "[REMOVAL] {mac} intentionally removed; secondary reconnect suppressed"
                        ));
                    }
                }
                // The combiner may need to stop when this side went
                // Empty.
                out.extend(self.evaluate_combiner());
            }
        }
        out
    }

    /// The connected macs (`device_manager.list_connected` — the
    /// Removal exit policy's device list).
    pub fn connected_macs(&self) -> Vec<String> {
        self.devices
            .lock_recover()
            .iter()
            .filter(|(_, d)| d.connected)
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// The deferred-connect retry pass (the Python scanner's later
    /// Re-match, connector.py:747's declined dispatch): devices whose
    /// Connect an active delay gate declined are re-dispatched once
    /// The gate allows; still-gated devices are re-deferred.
    pub fn retry_deferred_connects(&self) -> Vec<Decision> {
        if !self.adapter_ready() {
            return vec![];
        }
        let deferred: Vec<String> = self.deferred.lock_recover().drain().collect();
        if deferred.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        for mac in &deferred {
            let still_known_unconnected = self
                .devices
                .lock_recover()
                .get(mac)
                .is_some_and(|d| !d.connected);
            if still_known_unconnected {
                out.extend(self.on_ready(mac));
            }
        }
        out
    }

    fn on_removed(&self, mac: &str) -> Vec<Decision> {
        if !self.adapter_ready() {
            // Adapter-induced removal: BlueZ may tear device objects
            // down when the adapter powers off. Teardown the session
            // once, but keep the coordinator's device identity/entry
            // and NEVER enter an ordinary reconnect/restart loop.
            self.detached_devices.lock_recover().insert(mac.to_owned());
            let entry = self.devices.lock_recover().get(mac).cloned();
            let mut out = Vec::new();
            if let Some(entry) = entry {
                if entry.connected {
                    out.extend(self.disconnect_teardown(mac, entry, true));
                }
            }
            tracing::info!(
                "[COORD] adapter-induced device removal of {mac}: identity and retry \
                 history preserved; ordinary reconnect loop suppressed"
            );
            out.push(Decision::NoOp {
                reason: format!("adapter-induced removal of {mac}: recovery suppressed"),
            });
            return out;
        }
        self.detached_devices.lock_recover().remove(mac);
        if let Some(cooldown) = &self.cooldown {
            cooldown.clear(mac);
        }
        let entry = self.devices.lock_recover().remove(mac);
        let Some(entry) = entry else {
            return vec![];
        };
        self.processed.lock_recover().remove(mac);
        if entry.connected {
            // Clean up the active session without entering an ordinary
            // reconnect/restart loop from a removal event: a removal
            // racing ahead of the adapter's Powered=false notification
            // must not start recovery churn either.
            self.disconnect_teardown(mac, entry, true)
        } else {
            vec![]
        }
    }

    /// The combiner runs when both sides have at least one connection
    /// (the Python audio-start rule).
    fn evaluate_combiner(&self) -> Vec<Decision> {
        // APP.AUDIO_START_MIN_PRIMARY / _SECONDARY: the connected-count
        // Gate (both default 1).
        let want = self.primary_count() >= self.policy.audio_start_min_primary
            && self.secondary_count() >= self.policy.audio_start_min_secondary;
        let running = self.deps.combiner_running();
        if want && !running {
            if self.deps.combiner_start() {
                return vec![Decision::CombinerStart];
            }
        } else if !want && running {
            self.deps.combiner_stop();
            return vec![Decision::CombinerStop];
        }
        vec![]
    }

    /// A sink stream line: device state reported by the sink itself
    /// (the [CHG] Connected: false marker re-arms the GATT one-shot;
    /// Removal by name matches the registry).
    pub fn on_sink_line(&self, line: &SinkLine) -> Vec<Decision> {
        match line {
            SinkLine::Changed { mac, key, value } if key == "Connected" && value == "false" => {
                self.on_disconnected(mac)
            }
            _ => vec![],
        }
    }

    /// Whether the sink process should (re)start (primary connected,
    /// No live session) — the recovery poll's trigger.
    /// The connected devices (mac, name) — the authoritative state the
    /// Stream-control engine and the GUI read.
    pub fn connected_devices(&self) -> Vec<(String, String)> {
        self.devices
            .lock_recover()
            .values()
            .filter(|e| e.connected)
            .map(|e| (e.mac.clone(), e.name.clone()))
            .collect()
    }

    pub fn is_device_connected(&self, mac: &str) -> bool {
        self.devices
            .lock_recover()
            .get(mac)
            .is_some_and(|e| e.connected)
    }

    pub fn sink_needed(&self) -> bool {
        self.primary_count() >= 1
    }

    pub fn clear_all(&self) {
        self.devices.lock_recover().clear();
        self.processed.lock_recover().clear();
    }

    /// The partial-restart rollback with its two scopes gated
    /// Separately (RECONN.PARTIAL_RESTART_CLEAR_DEVICES /
    /// _CLEAR_PROCESSED, both default True — `clear_all` is the
    /// Both-on case).
    pub fn clear_selective(&self, devices: bool, processed: bool) {
        if devices {
            self.devices.lock_recover().clear();
        }
        if processed {
            self.processed.lock_recover().clear();
        }
    }
}

#[allow(dead_code)]
fn _unused(v: Value) -> Value {
    json!(v)
}
