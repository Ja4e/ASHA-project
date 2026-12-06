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
use std::sync::{Arc, Mutex};

use asha_bluetooth::manager::{ManagerEvent, ManagerSettings};
use serde_json::{json, Value};

use crate::logging::Logger;
use crate::sink::SinkLine;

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

pub struct Policy {
    pub primary_devices: Vec<String>,
    pub secondary_devices: Vec<String>,
    pub blacklist: Vec<String>,
    pub primary_only: bool,
    pub secondary_only: bool,
    pub max_devices: usize,
    pub secondary_max_connections: usize,
    /// APP.SECONDARY_SINGLE_DEVICE_MODE / _MAX
    /// (device_manager.reserve_slot): in single-device mode the
    /// Effective secondary cap substitutes SECONDARY_SINGLE_DEVICE_MAX
    /// For SECONDARY_MAX_CONNECTIONS (0 removes the secondary cap).
    /// The global MAX_DEVICES reservation cap still applies, and the
    /// Secondary cap counts SECONDARIES only (`_scount`), never the
    /// Whole connected table.
    pub secondary_single_device_mode: bool,
    pub secondary_single_device_max: usize,
    /// GATT.PER_DEVICE_VOLUME (device_manager.get_vol): false always
    /// Uses the configured volume byte, ignoring remembered
    /// Per-device values.
    pub per_device_volume: bool,
    /// APP.AUDIO_START_MIN_PRIMARY / _SECONDARY (wiring.py): the
    /// Connected-count gate for the audio (combiner) start.
    pub audio_start_min_primary: usize,
    pub audio_start_min_secondary: usize,
    /// ASHA.VOLUME_BYTE_BASE (16): the numeric base decoding one
    /// Requested ASHA volume string (GATT.VOLUME_VALUE /
    /// GATT.VOLUME_SEC_VALUE, e.g. "0xff").
    pub volume_base: i64,
    /// APP.CLEAN_STATE (asha_monitor.set_clean_state): true suppresses
    /// The automatic post-connect GATT volume write (the one-shot
    /// State-change sequence's Rust analog).
    pub clean_state: bool,
    /// APP.RESET_ON_FAILURE (connector.set_reset_on_failure): true
    /// Clears the tracked devices when a PRIMARY connect fails before
    /// The sink ever started (the full-reset rollback).
    pub reset_on_failure: bool,
    /// BT.AUTO_CONNECT (documented; the manager owns the discovery
    /// Gating, the coordinator consults it in tests).
    #[allow(dead_code)]
    pub auto_connect: bool,
    /// APP.POLL_DEVICES_ENABLED: false disables all scanner-owned automatic
    /// Discovery — no discovery autostart and no automatic dispatch of
    /// Discovered devices (manual Pair/Connect/GATT and separately
    /// Established connections stay governed by their own settings).
    pub poll_devices_enabled: bool,
    pub loudness: bool,
    pub volume_value: String,
    pub volume_sec_value: String,
    pub volume_uuid: String,
    /// GATT.VOLUME_SEC_ID (default 00e4ca9e-ab14-41e4-8823-f9e70c7e91df):
    /// The volume characteristic for SECONDARY devices (gatt_manager.py:60
    /// Selects per dtype; the Rust previously used the primary UUID for
    /// Both kinds — identical only while both keys carry the default).
    pub volume_sec_uuid: String,
    /// GATT.ALLOW (default true): the master gate over the automatic
    /// GATT volume sequence (gatt_manager.py:40-44: not allowed ->
    /// NOT_ATTEMPTED, skip).
    pub gatt_allow: bool,
    pub reconnect: bool,
    /// RECONN.SECONDARY_ENABLED (the manager's reconnect worker owns
    /// The mechanism; tests consult the policy bit).
    #[allow(dead_code)]
    pub secondary_reconnect: bool,
    /// Stage D: primary loss dispatches to the same reconnect engine.
    pub primary_reconnect: bool,
    /// APP.FILTER_DFU + REGEX.DFU_PATTERN: DFU-mode hearing aids are
    /// Rejected by NAME before any connect attempt (the legacy
    /// Connector's `filtered by DFU policy` gate). None when the
    /// Filter is disabled or the pattern is invalid (the registry
    /// Default stays a valid regex).
    pub dfu_filter: Option<regex::Regex>,
}

impl Policy {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get_strs = |key: &str| -> Vec<String> {
            resolver
                .get(key, asha_config::TypeHint::List, None, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let get_bool = |key: &str, default: bool| {
            resolver
                .get(key, asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(default)
        };
        Self {
            primary_devices: get_strs("APP.PRIMARY_DEVICES"),
            secondary_devices: get_strs("APP.SECONDARY_DEVICES"),
            blacklist: get_strs("APP.BLACKLIST"),
            primary_only: get_bool("APP.PRIMARY_ONLY", false),
            secondary_only: get_bool("APP.SECONDARY_ONLY", false),
            max_devices: resolver
                .get(
                    "APP.MAX_DEVICES",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(2) as usize,
            secondary_max_connections: resolver
                .get(
                    "APP.SECONDARY_MAX_CONNECTIONS",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(0) as usize,
            secondary_single_device_mode: get_bool("APP.SECONDARY_SINGLE_DEVICE_MODE", true),
            secondary_single_device_max: resolver
                .get(
                    "APP.SECONDARY_SINGLE_DEVICE_MAX",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(1)
                .max(0) as usize,
            per_device_volume: get_bool("GATT.PER_DEVICE_VOLUME", true),
            audio_start_min_primary: resolver
                .get(
                    "APP.AUDIO_START_MIN_PRIMARY",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(1)
                .max(0) as usize,
            volume_base: resolver
                .get(
                    "ASHA.VOLUME_BYTE_BASE",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .filter(|b| (2..=36).contains(b))
                .unwrap_or(16),
            clean_state: get_bool("APP.CLEAN_STATE", false),
            reset_on_failure: get_bool("APP.RESET_ON_FAILURE", false),
            audio_start_min_secondary: resolver
                .get(
                    "APP.AUDIO_START_MIN_SECONDARY",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(1)
                .max(0) as usize,
            auto_connect: get_bool("BT.AUTO_CONNECT", true),
            poll_devices_enabled: get_bool("APP.POLL_DEVICES_ENABLED", true),
            loudness: get_bool("APP.LOUDNESS", false),
            volume_value: resolver
                .get(
                    "GATT.VOLUME_VALUE",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("0xff")
                .to_string(),
            volume_sec_value: resolver
                .get(
                    "GATT.VOLUME_SEC_VALUE",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("0xff")
                .to_string(),
            volume_uuid: resolver
                .get(
                    "GATT.VOLUME_ID",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("00e4ca9e-ab14-41e4-8823-f9e70c7e91df")
                .to_string(),
            volume_sec_uuid: resolver
                .get(
                    "GATT.VOLUME_SEC_ID",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("00e4ca9e-ab14-41e4-8823-f9e70c7e91df")
                .to_string(),
            gatt_allow: resolver
                .get("GATT.ALLOW", asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(true),
            reconnect: get_bool("APP.RECONNECT", false),
            dfu_filter: {
                let enabled = resolver
                    .get(
                        "APP.FILTER_DFU",
                        asha_config::TypeHint::Bool,
                        None,
                        None,
                        None,
                    )
                    .as_bool()
                    .unwrap_or(true);
                if !enabled {
                    None
                } else {
                    resolver
                        .get(
                            "REGEX.DFU_PATTERN",
                            asha_config::TypeHint::Str,
                            None,
                            None,
                            None,
                        )
                        .as_str()
                        .and_then(|p| regex::Regex::new(p).ok())
                }
            },

            secondary_reconnect: get_bool("RECONN.SECONDARY_ENABLED", true),
            // Stage D: primary devices use the SAME reconnect engine
            // (one engine, one generation discipline). Default OFF —
            // the historical primary path (stop sink + APP.RECONNECT
            // restart) is the registered behavior; the shared engine
            // for primaries is an explicit opt-in. The restart
            // request stays as the fallback when this is on or off.
            primary_reconnect: get_bool("RECONN.PRIMARY_ENABLED", false),
        }
    }

    /// Classify a device by name: the configured primary list, then
    /// The secondary list; unknown names are not managed.
    ///
    /// Python semantics (`Connector._filter_device`): a configured name
    /// Matches when it is a CASE-SENSITIVE SUBSTRING of the actual
    /// Device name — `any(p in name for p in primary_devices)` — so
    /// "LeftAid" matches "LeftAid (DFU)". (The previous Rust code used
    /// Case-insensitive exact equality; finding.)
    pub fn classify(&self, name: &str) -> Option<DeviceKind> {
        if self
            .primary_devices
            .iter()
            .any(|n| name.contains(n.as_str()))
        {
            Some(DeviceKind::Primary)
        } else if self
            .secondary_devices
            .iter()
            .any(|n| name.contains(n.as_str()))
        {
            Some(DeviceKind::Secondary)
        } else {
            None
        }
    }

    pub fn is_blacklisted(&self, mac_or_name: &str) -> bool {
        self.blacklist
            .iter()
            .any(|n| n.eq_ignore_ascii_case(mac_or_name))
    }

    /// The decision for a device that became Ready (services
    /// Resolved): connect or skip, with the reason.
    pub fn admit(
        &self,
        kind: &DeviceKind,
        name: &str,
        mac: &str,
        connected: &HashMap<String, DeviceEntry>,
    ) -> Action {
        if let Some(dfu) = &self.dfu_filter {
            if dfu.is_match(name) {
                // A DFU-mode device is firmware-updating hardware, not
                // An audio sink: rejected by name, before any connect
                // Attempt (the legacy `filtered by DFU policy`).
                return Action::SkipPolicy;
            }
        }
        if self.is_blacklisted(name) || self.is_blacklisted(mac) {
            return Action::SkipBlacklist;
        }
        if *kind == DeviceKind::Primary && self.secondary_only {
            return Action::SkipPolicy;
        }
        if *kind == DeviceKind::Secondary && self.primary_only {
            return Action::SkipPolicy;
        }
        if connected.contains_key(mac) {
            return Action::SkipDuplicate;
        }
        // Two separate caps (device_manager.reserve_slot): the global
        // MAX_DEVICES reservation over the whole connected table, and
        // The secondary cap over SECONDARIES only
        // (`_scount + sec_pending` — a primary never consumes a
        // Secondary slot). In single-device mode
        // SECONDARY_SINGLE_DEVICE_MAX substitutes for
        // SECONDARY_MAX_CONNECTIONS.
        if self.max_devices > 0 && connected.len() >= self.max_devices {
            return Action::SkipMaxDevices;
        }
        if *kind == DeviceKind::Secondary {
            let sec_count = connected
                .values()
                .filter(|e| e.kind == DeviceKind::Secondary)
                .count();
            let cap = if self.secondary_single_device_mode {
                self.secondary_single_device_max
            } else {
                self.secondary_max_connections
            };
            if cap > 0 && sec_count >= cap {
                return Action::SkipMaxDevices;
            }
        }
        Action::Connect
    }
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
            devices: Mutex::new(HashMap::new()),
            processed: Mutex::new(HashSet::new()),
            cooldown: None,
            connection_delay: None,
            removal: std::sync::OnceLock::new(),
            controller: std::sync::OnceLock::new(),
            deferred: Mutex::new(HashSet::new()),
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
        *self.last_volume.lock().unwrap() = Some(byte);
    }

    /// The startup seed: the configured startup volume
    /// (`ASHA.SINK_VOLUME` under `ASHA.STARTUP_VOLUME_ENABLED`), so
    /// The session's first post-connect write matches the config.
    pub fn seed_volume(&self, volume: Option<i64>) {
        *self.last_volume.lock().unwrap() = volume.map(|v| v.clamp(-128, 0) as i8 as u8);
    }

    /// The last applied volume byte (the seed, or the most recent
    /// Confirmed write): what a post-connect write re-asserts.
    pub fn last_volume(&self) -> Option<u8> {
        *self.last_volume.lock().unwrap()
    }

    #[allow(dead_code)]
    pub fn devices(&self) -> Vec<DeviceEntry> {
        self.devices.lock().unwrap().values().cloned().collect()
    }

    /// Connected primaries (the combiner/audio-start rule counts
    /// Connected devices, like device_manager.primary_count).
    pub fn primary_count(&self) -> usize {
        self.devices
            .lock()
            .unwrap()
            .values()
            .filter(|d| d.kind == DeviceKind::Primary && d.connected)
            .count()
    }

    pub fn secondary_count(&self) -> usize {
        self.devices
            .lock()
            .unwrap()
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
            _ => vec![],
        }
    }

    fn on_added(&self, mac: &str, alias: &str, connected: bool) -> Vec<Decision> {
        let Some(kind) = self.policy.classify(alias) else {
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
        let newly_tracked = {
            let mut devices = self.devices.lock().unwrap();
            !devices.contains_key(mac)
                && devices
                    .insert(
                        mac.to_string(),
                        DeviceEntry {
                            mac: mac.to_string(),
                            name: alias.to_string(),
                            kind,
                            connected: false,
                        },
                    )
                    .is_none()
        };
        if !newly_tracked {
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
        let entry = self.devices.lock().unwrap().get(mac).cloned();
        let Some(entry) = entry else {
            return out;
        };
        let connected_now: HashMap<String, DeviceEntry> = self
            .devices
            .lock()
            .unwrap()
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
        // The connection-delay dispatch gate
        // (connector.py:747-748): an active gate declines the
        // Connect cheaply — the device is re-dispatched by the
        // Main loop's deferred pass (the Python scanner's
        // Later re-match).
        if let Some(delay) = &self.connection_delay {
            if delay.is_active(std::time::Instant::now()) {
                self.deferred.lock().unwrap().insert(mac.to_string());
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
                    let devices = self.devices.lock().unwrap();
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
            let devices = self.devices.lock().unwrap();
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
            .lock()
            .unwrap()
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
                if let Some(d) = self.devices.lock().unwrap().get_mut(mac) {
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
                        self.last_volume.lock().unwrap().unwrap_or(configured)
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
        let entry = self.devices.lock().unwrap().get(mac).cloned();
        let Some(entry) = entry else {
            return vec![];
        };
        if !entry.connected {
            return vec![];
        }
        self.disconnect_teardown(mac, entry)
    }

    /// The primary/secondary disconnect flow (state + teardown
    /// Decisions).
    fn disconnect_teardown(&self, mac: &str, entry: DeviceEntry) -> Vec<Decision> {
        if let Some(d) = self.devices.lock().unwrap().get_mut(mac) {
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
        if let Some(removal) = self.removal.get() {
            removal.remove_for_unexpected_disconnect(mac);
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
            DeviceKind::Secondary => {
                // Manager.py:889-897: with RECONN.SECONDARY_ENABLED the
                // Reconnect worker owns secondary reconnection (backoff,
                // Cancellation and generation guards live in the
                // Engine). An intentionally-removed device is NOT
                // Reconnected: the removal policy decided, and a
                // Reconnect worker here would fight it into a
                // Reconnect/pair/remove loop (manager.py:892-897).
                if self.policy.secondary_reconnect {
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
            .lock()
            .unwrap()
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
        let deferred: Vec<String> = self.deferred.lock().unwrap().drain().collect();
        if deferred.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        for mac in &deferred {
            let still_known_unconnected = self
                .devices
                .lock()
                .unwrap()
                .get(mac)
                .is_some_and(|d| !d.connected);
            if still_known_unconnected {
                out.extend(self.on_ready(mac));
            }
        }
        out
    }

    fn on_removed(&self, mac: &str) -> Vec<Decision> {
        if let Some(cooldown) = &self.cooldown {
            cooldown.clear(mac);
        }
        let entry = self.devices.lock().unwrap().remove(mac);
        let Some(entry) = entry else {
            return vec![];
        };
        self.processed.lock().unwrap().remove(mac);
        if entry.connected {
            self.on_disconnected(mac)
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
            .lock()
            .unwrap()
            .values()
            .filter(|e| e.connected)
            .map(|e| (e.mac.clone(), e.name.clone()))
            .collect()
    }

    pub fn is_device_connected(&self, mac: &str) -> bool {
        self.devices
            .lock()
            .unwrap()
            .get(mac)
            .is_some_and(|e| e.connected)
    }

    pub fn sink_needed(&self) -> bool {
        self.primary_count() >= 1
    }

    pub fn clear_all(&self) {
        self.devices.lock().unwrap().clear();
        self.processed.lock().unwrap().clear();
    }

    /// The partial-restart rollback with its two scopes gated
    /// Separately (RECONN.PARTIAL_RESTART_CLEAR_DEVICES /
    /// _CLEAR_PROCESSED, both default True — `clear_all` is the
    /// Both-on case).
    pub fn clear_selective(&self, devices: bool, processed: bool) {
        if devices {
            self.devices.lock().unwrap().clear();
        }
        if processed {
            self.processed.lock().unwrap().clear();
        }
    }
}

/// Build the manager settings from the resolved configuration (the
/// Production D-Bus mode; tests inject a bus address).
pub fn manager_settings(
    resolver: &asha_config::ConfigResolver,
    system_bus: bool,
) -> ManagerSettings {
    // ASHA_DBUS_ADDRESS: the documented integration-test hook (the
    // Mock_bluez private bus); production leaves it unset and uses the
    // System bus.
    let bus_address = std::env::var("ASHA_DBUS_ADDRESS")
        .ok()
        .filter(|a| !a.is_empty());
    ManagerSettings {
        system_bus,
        bus_address,
        // APP.POLL_DEVICES_ENABLED=false: the scanner owns all automatic
        // Discovery, so it does not start (and never stops manual discovery).
        autostart_discovery: resolver
            .get(
                "BT.AUTOSTART_DISCOVERY",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(true)
            && resolver
                .get(
                    "APP.POLL_DEVICES_ENABLED",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
        // The Python scanner's name filters (manager.py:106/138: the
        // Primary/secondary device lists handed to the scanner, whose
        // `_matches_filters` dispatched on name BEFORE any GATT
        // Knowledge): the monitor reports a discovered device as a
        // Connection candidate when its name matches one of these —
        // ASHA characteristic validation still happens at readiness.
        monitor: asha_bluetooth::monitor::MonitorSettings {
            name_filters: {
                // The same list read as Policy::from_resolver's
                // Get_strs (APP.PRIMARY_DEVICES +
                // APP.SECONDARY_DEVICES — the Python scanner's filter
                // Lists).
                let get_strs = |key: &str| -> Vec<String> {
                    resolver
                        .get(key, asha_config::TypeHint::List, None, None, None)
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let mut filters = get_strs("APP.PRIMARY_DEVICES");
                filters.extend(get_strs("APP.SECONDARY_DEVICES"));
                filters
            },
            // BT.RSSI_PAIRED / BT.RSSI_UNPAIRED (both -127..=0; 0
            // disables): the RSSI auto-connect thresholds the
            // monitor's maybe_auto_connect consults on every
            // observed advertisement. -127 (the registry default)
            // accepts every observable signal; 0 restores the old
            // "no RSSI-based auto-connect" behavior.
            rssi_paired: resolver
                .get(
                    "BT.RSSI_PAIRED",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(-127)
                .clamp(-127, 0) as i16,
            rssi_unpaired: resolver
                .get(
                    "BT.RSSI_UNPAIRED",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(-127)
                .clamp(-127, 0) as i16,
            ..asha_bluetooth::monitor::MonitorSettings::default()
        },
        // APP.ENABLE_BLUETOOTH: the Python startup preflight's power
        // Half (startup.py::enable_bluetooth -> wait_until_ready),
        // Budgeted by DBUS.STARTUP_TIMEOUT.: the preflight
        // Wait is event-driven (Adapter1 PropertiesChanged wakes it);
        // The DBUS.STARTUP_POLL_INTERVAL cadence was retired.
        adapter_power: asha_bluetooth::manager::AdapterPowerSettings {
            enabled: resolver
                .get(
                    "APP.ENABLE_BLUETOOTH",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(false),
            timeout_s: resolver
                .get(
                    "DBUS.STARTUP_TIMEOUT",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(20.0)
                .max(0.0),
        },
        // DBUS.CALL/CONNECT/PAIR_TIMEOUT: the registry
        // Drives the per-call deadlines (env > file > registry default,
        // The resolver's own precedence — the same ASHA_DBUS_* env
        // Names the loader maps).
        // BTP.DEVICE_NOT_AVAILABLE_MARKER (default "not available"):
        // The connector's terminal missing-device classification text.
        device_not_available_marker: resolver
            .get(
                "BTP.DEVICE_NOT_AVAILABLE_MARKER",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("not available")
            .to_string(),
        //.1: the WHOLE DbusSettings snapshot resolves
        // Through the real resolver (asha-bluetooth's
        // `DbusSettings::from_resolver`): ENV > CLI > file > profile >
        // Registry default for every consumed DBUS.* key — the
        // Identities, caches/limits, classification lists, timeouts
        // And margins included — with the registry default as the
        // Coercion-failure fallback. (The wiring resolved
        // Only the call/connect/pair/discovery/power-off/agent-wire/
        // Adapter-property/probe timeouts here and left the rest on
        // The ENV-only `from_env_with_defaults` path, so a
        // Configuration-file value for e.g. DBUS.GATT_TIMEOUT_S or
        // DBUS.MISSING_OBJECT_ERROR_MARKERS never reached the bus.)
        dbus: asha_bluetooth::settings::DbusSettings::from_resolver(resolver),
        // `DBUS.AGENT_AUTO_AUTHORIZE` (default true, the
        // Fix): approve the Just Works pairing confirmation for
        // Devices the manager itself tracks. The original canceled
        // Every authorization request — a headless manager refusing
        // Its own aid's pairing kills the link (SMP "numeric
        // Comparison failed" -> disconnect).
        // `DBUS.AGENT_CAPABILITY` ("NoInputNoOutput", the Python
        // Default): the IO capability sent with RegisterAgent. The
        // Known BlueZ spellings map to the same 'static strs; an
        // Unknown value falls back to the registered default.
        agent: asha_bluetooth::manager::AgentOptions {
            auto_authorize: resolver
                .get(
                    "DBUS.AGENT_AUTO_AUTHORIZE",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
            capability: match resolver
                .get(
                    "DBUS.AGENT_CAPABILITY",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
            {
                Some("DisplayOnly") => "DisplayOnly",
                Some("DisplayYesNo") => "DisplayYesNo",
                Some("KeyboardOnly") => "KeyboardOnly",
                Some("KeyboardDisplay") => "KeyboardDisplay",
                _ => "NoInputNoOutput",
            },
            ..asha_bluetooth::manager::AgentOptions::default()
        },
        // BT.AD_TYPE / AD_LOCAL_NAME / AD_INCLUDES /
        // AD_LEGACY_ADVERTISING and APP.DISABLE_ADVERTISEMENT: the
        // Application's LE advertisement, registered like the Python
        // Manager's (its default: advertise "ASHA Stream" as a
        // Peripheral). DISABLE_ADVERTISEMENT=true (or an empty
        // Local name) suppresses the registration.
        advertisement: {
            let disabled = resolver
                .get(
                    "APP.DISABLE_ADVERTISEMENT",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(false);
            if disabled {
                None
            } else {
                let get_str = |key: &str, default: &str| {
                    resolver
                        .get(key, asha_config::TypeHint::Str, None, None, None)
                        .as_str()
                        .unwrap_or(default)
                        .to_string()
                };
                let get_strs = |key: &str, default: Vec<String>| {
                    let v = resolver.get(key, asha_config::TypeHint::List, None, None, None);
                    v.as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect::<Vec<String>>()
                        })
                        .filter(|l: &Vec<String>| !l.is_empty())
                        .unwrap_or(default)
                };
                Some(asha_bluetooth::advertise::AdvertisementProfile {
                    ad_type: get_str("BT.AD_TYPE", "peripheral"),
                    local_name: get_str("BT.AD_LOCAL_NAME", "ASHA Stream"),
                    includes: get_strs("BT.AD_INCLUDES", vec!["tx-power".to_string()]),
                    legacy_advertising: resolver
                        .get(
                            "BT.AD_LEGACY_ADVERTISING",
                            asha_config::TypeHint::Bool,
                            None,
                            None,
                            None,
                        )
                        .as_bool()
                        .unwrap_or(false),
                    ..asha_bluetooth::advertise::AdvertisementProfile::default()
                })
            }
        },
        // `DBUS.DISCOVERY_IN_PROGRESS_ERRORS` (["org.bluez.Error
        //.InProgress"]): the discovery Start/Stop in-progress error
        // Classification, resolved through the registry (the
        // Phase-62 wiring left the hardcoded default list).
        // SCAN.RECONCILE_INTERVAL (30.0;): the scanner's slow
        // Missed-signal safety net — the loop is event-driven now, so
        // This is a reconciliation cadence, not the driver. The legacy
        // SCAN.POLL_INTERVAL / SCAN.DBUS_POLL_INTERVAL spellings stay
        // File-compat aliases (resolved after, they only apply when
        // The primary is unset).
        scan_reconcile_interval_s: {
            let primary = resolver.get(
                "SCAN.RECONCILE_INTERVAL",
                asha_config::TypeHint::Float,
                None,
                None,
                None,
            );
            let legacy = resolver.get(
                "SCAN.POLL_INTERVAL",
                asha_config::TypeHint::Float,
                None,
                None,
                None,
            );
            let fallback = resolver.get(
                "SCAN.DBUS_POLL_INTERVAL",
                asha_config::TypeHint::Float,
                None,
                None,
                None,
            );
            primary
                .as_f64()
                .or_else(|| legacy.as_f64())
                .or_else(|| fallback.as_f64())
                .unwrap_or(30.0)
                .max(0.01)
        },
        in_progress_markers: resolver
            .get(
                "DBUS.DISCOVERY_IN_PROGRESS_ERRORS",
                asha_config::TypeHint::List,
                None,
                None,
                None,
            )
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| vec!["org.bluez.Error.InProgress".to_owned()]),
        ..ManagerSettings::default()
    }
}

#[allow(dead_code)]
fn _unused(v: Value) -> Value {
    json!(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    struct Deps {
        connects: AtomicUsize,
        volume_writes: StdMutex<Vec<(String, u8)>>,
        sink_starts: AtomicUsize,
        combiner: AtomicBool,
        restarts: AtomicUsize,
        shutdowns: AtomicUsize,
        secondary_reconnect_calls: StdMutex<Vec<(String, String)>>,
        /// Test lever: make `connect` fail (the failure decision point).
        connect_ok: AtomicBool,
        /// Test lever: the next `take_terminal_not_available` consumes
        /// A terminal classification.
        terminal_next: AtomicBool,
        remove_on_timeout_calls: StdMutex<Vec<String>>,
    }

    impl Deps {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                connects: AtomicUsize::new(0),
                volume_writes: StdMutex::new(Vec::new()),
                sink_starts: AtomicUsize::new(0),
                combiner: AtomicBool::new(false),
                restarts: AtomicUsize::new(0),
                shutdowns: AtomicUsize::new(0),
                secondary_reconnect_calls: StdMutex::new(Vec::new()),
                connect_ok: AtomicBool::new(true),
                terminal_next: AtomicBool::new(false),
                remove_on_timeout_calls: StdMutex::new(Vec::new()),
            })
        }
    }

    impl CoordinatorDeps for Deps {
        fn connect(&self, _mac: &str) -> bool {
            self.connects.fetch_add(1, Ordering::Relaxed);
            self.connect_ok.load(Ordering::Relaxed)
        }
        fn take_terminal_not_available(&self, _mac: &str) -> bool {
            self.terminal_next.swap(false, Ordering::Relaxed)
        }
        fn remove_on_timeout_if_enabled(&self, mac: &str) {
            self.remove_on_timeout_calls
                .lock()
                .unwrap()
                .push(mac.to_string());
        }
        fn set_trusted(&self, _mac: &str) -> bool {
            true
        }
        fn write_volume(&self, mac: &str, _uuid: &str, byte: u8) -> bool {
            self.volume_writes
                .lock()
                .unwrap()
                .push((mac.to_string(), byte));
            true
        }
        fn start_sink(&self, _mac: &str) -> bool {
            self.sink_starts.fetch_add(1, Ordering::Relaxed);
            true
        }
        fn stop_sink(&self) -> bool {
            true
        }
        fn combiner_running(&self) -> bool {
            self.combiner.load(Ordering::Relaxed)
        }
        fn combiner_start(&self) -> bool {
            self.combiner.store(true, Ordering::Relaxed);
            true
        }
        fn combiner_stop(&self) -> bool {
            self.combiner.store(false, Ordering::Relaxed);
            true
        }
        fn request_restart(&self, _reason: &str) {
            self.restarts.fetch_add(1, Ordering::Relaxed);
        }
        fn request_shutdown(&self, _reason: &str) {
            self.shutdowns.fetch_add(1, Ordering::Relaxed);
        }
        fn start_secondary_reconnect(&self, mac: &str, name: &str) -> bool {
            self.secondary_reconnect_calls
                .lock()
                .unwrap()
                .push((mac.to_string(), name.to_string()));
            true
        }
        fn log(&self, _level: u8, _message: &str) {}
    }

    fn policy() -> Policy {
        Policy {
            audio_start_min_primary: 1,
            audio_start_min_secondary: 1,
            secondary_single_device_mode: true,
            secondary_single_device_max: 1,
            per_device_volume: true,
            volume_base: 16,
            clean_state: false,
            reset_on_failure: false,
            // The registered default DFU pattern (a DFU-mode device name
            // Is filtered exactly as in production).
            dfu_filter: regex::Regex::new(r"(?i)\bDFU\b").ok(),
            primary_devices: vec!["Left Aid".into()],
            secondary_devices: vec!["Right Aid".into()],
            blacklist: vec![],
            primary_only: false,
            secondary_only: false,
            max_devices: 2,
            secondary_max_connections: 0,
            auto_connect: true,
            poll_devices_enabled: true,
            loudness: true,
            volume_value: "0xff".into(),
            volume_sec_value: "0x80".into(),
            volume_uuid: "00e4ca9e-ab14-41e4-8823-f9e70c7e91df".into(),
            volume_sec_uuid: "00e4ca9e-ab14-41e4-8823-f9e70c7e91df".into(),
            gatt_allow: true,
            reconnect: false,
            secondary_reconnect: true,
            primary_reconnect: false,
        }
    }

    #[test]
    fn policy_reads_poll_devices_enabled_from_a_file_config() {
        let file: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"APP": {"POLL_DEVICES_ENABLED": false}}"#).unwrap();
        let resolver = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(None, None, Some(file), None).unwrap(),
        );
        assert!(!Policy::from_resolver(&resolver).poll_devices_enabled);
        // The registered default (true) keeps automatic discovery on.
        let default = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(None, None, None, None).unwrap(),
        );
        assert!(Policy::from_resolver(&default).poll_devices_enabled);
        //... and the autostart gate follows the same key.
        assert!(!manager_settings(&resolver, true).autostart_discovery);
        assert!(manager_settings(&default, true).autostart_discovery);
    }
    #[test]
    fn policy_reads_loudness_from_a_file_config() {
        let file: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            r#"{"APP": {"PRIMARY_DEVICES": ["LeftAid"], "LOUDNESS": true}, "GATT": {"VOLUME_VALUE": "0xd8"}}"#,
        )
        .unwrap();
        let resolver = asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(None, None, Some(file), None).unwrap(),
        );
        let p = Policy::from_resolver(&resolver);
        assert!(
            p.loudness,
            "loudness must read the file's APP.LOUDNESS=true"
        );
        assert_eq!(p.volume_value, "0xd8");
    }

    #[test]
    fn name_matching_is_the_python_substring_semantics() {
        // `Connector._filter_device` —
        // `any(p in name for p in primary_devices)`: a CASE-SENSITIVE
        // SUBSTRING match, so a configured "Left Aid" matches
        // "Left Aid (DFU)" or "My Left Aid 2" (the old Rust code used
        // Case-insensitive exact equality; finding).
        let p = policy();
        assert_eq!(p.classify("Left Aid"), Some(DeviceKind::Primary));
        assert_eq!(p.classify("Left Aid (DFU)"), Some(DeviceKind::Primary));
        assert_eq!(p.classify("My Left Aid 2"), Some(DeviceKind::Primary));
        assert_eq!(p.classify("Right Aid"), Some(DeviceKind::Secondary));
        assert_eq!(
            p.classify("Right Aid (backup)"),
            Some(DeviceKind::Secondary)
        );
        // Case-sensitive like the Python `in` operator.
        assert_eq!(p.classify("left aid"), None);
        assert_eq!(p.classify("Other Device"), None);
    }

    #[test]
    fn dfu_mode_devices_are_filtered_before_any_connect() {
        // The legacy connector's DFU gate (APP.FILTER_DFU +
        // REGEX.DFU_PATTERN, default on): a DFU-mode hearing aid is
        // Rejected by name before any connect attempt.
        let p = policy();
        let mut connected = HashMap::new();
        let action = p.admit(
            &DeviceKind::Primary,
            "Left Aid DFU",
            "AA:BB:CC:DD:EE:01",
            &connected,
        );
        assert!(
            matches!(action, Action::SkipPolicy),
            "DFU name rejected: {action:?}"
        );
        connected.clear();
        let action = p.admit(
            &DeviceKind::Primary,
            "Left Aid",
            "AA:BB:CC:DD:EE:01",
            &connected,
        );
        assert!(
            matches!(action, Action::Connect),
            "normal names connect: {action:?}"
        );
    }

    #[test]
    fn primary_ready_connects_applies_volume_starts_sink() {
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        let decisions = c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: "/org/bluez/hci0/dev_AA".into(),
        });
        assert!(decisions
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
        assert_eq!(deps.volume_writes.lock().unwrap().len(), 1);
        assert_eq!(deps.sink_starts.load(Ordering::Relaxed), 1);
        // No secondary yet: no combiner
        assert!(!deps.combiner.load(Ordering::Relaxed));
    }

    #[test]
    fn post_connect_write_reasserts_the_last_applied_volume() {
        //: the user's most recent volume choice (a GUI manual
        // Write or an earlier post-connect write) must survive a
        // Reconnect; the static GATT.VOLUME_VALUE / VOLUME_SEC_VALUE
        // Are only the no-history fallback.
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        // The session seed (the configured ASHA.SINK_VOLUME):
        // -24 = 0xE8, applied at the first connect.
        c.seed_volume(Some(-24));
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        let decisions = c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: "/org/bluez/hci0/dev_AA".into(),
        });
        assert_eq!(deps.volume_writes.lock().unwrap().last().unwrap().1, 0xE8);
        assert!(decisions
            .iter()
            .any(|d| matches!(d, Decision::VolumeApplied { byte: 0xE8, .. })));

        // The user picks a new volume (0xD8 = -40): a device
        // Connecting afterwards gets the NEW value, not the static
        // Per-kind value (0x80 for a secondary).
        c.note_applied_volume(0xD8);
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: "/org/bluez/hci0/dev_BB".into(),
        });
        assert_eq!(deps.volume_writes.lock().unwrap().last().unwrap().1, 0xD8);

        // No history at all: the static per-kind fallback stands
        // (0xff — policy's GATT.VOLUME_VALUE).
        let deps2 = Deps::new();
        let c2 = Coordinator::new(
            policy(),
            Arc::clone(&deps2) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c2.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c2.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: "/org/bluez/hci0/dev_AA".into(),
        });
        assert_eq!(deps2.volume_writes.lock().unwrap().last().unwrap().1, 0xff);
    }

    #[test]
    fn both_sides_connected_starts_combiner() {
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
            c.on_event(&ManagerEvent::DeviceAdded {
                mac: mac.into(),
                alias: alias.into(),
                connected: false,
                rssi: 0,
                battery: None,
                advert: None,
            });
            c.on_event(&ManagerEvent::DeviceReady {
                mac: mac.into(),
                path: format!("/org/bluez/hci0/dev_{mac}"),
            });
        }
        assert!(deps.combiner.load(Ordering::Relaxed));
        // Secondary disconnect stops the combiner
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
        assert!(!deps.combiner.load(Ordering::Relaxed));
    }

    #[test]
    fn primary_disconnect_without_reconnect_keeps_the_session_running() {
        // With APP.RECONNECT disabled the Python manager
        // Continues after a primary loss — no shutdown, no restart (the
        // Previous Rust code requested shutdown; finding).
        let deps = Deps::new();
        let mut p = policy();
        p.reconnect = false;
        let c = Coordinator::new(
            p,
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: String::new(),
        });
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
        assert_eq!(deps.shutdowns.load(Ordering::Relaxed), 0);
        assert_eq!(deps.restarts.load(Ordering::Relaxed), 0);
        // Stage D, default OFF: a primary loss keeps the historical
        // path (no worker dispatch; the restart policy decides).
        assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn primary_disconnect_with_primary_reconnect_enabled_dispatches_the_shared_engine() {
        // RECONN.PRIMARY_ENABLED ON (the explicit opt-in): the same
        // engine owns primary recovery — worker dispatched, and the
        // restart path still runs per APP.RECONNECT.
        let deps = Deps::new();
        let mut p = policy();
        p.reconnect = false;
        p.primary_reconnect = true;
        let c = Coordinator::new(
            p,
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: String::new(),
        });
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
        let calls = deps.secondary_reconnect_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "the shared engine is dispatched for the primary"
        );
        assert_eq!(calls[0].0, "AA");
        assert_eq!(deps.restarts.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn primary_disconnect_with_combiner_stops_it_when_a_side_empties() {
        // Manager.py:872-876: the combiner stops when primary_count==0
        // OR secondary_count==0 — and is never started on disconnect.
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        // Both sides connected, combiner running (the connect flow).
        for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
            c.on_event(&ManagerEvent::DeviceAdded {
                mac: mac.into(),
                alias: alias.into(),
                connected: false,
                rssi: 0,
                battery: None,
                advert: None,
            });
            c.on_event(&ManagerEvent::DeviceReady {
                mac: mac.into(),
                path: String::new(),
            });
        }
        assert!(deps.combiner.load(Ordering::Relaxed));
        // Primary loss empties the primary side: combiner stops.
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
        assert!(!deps.combiner.load(Ordering::Relaxed));
        assert_eq!(deps.shutdowns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn secondary_loss_dispatches_the_reconnect_worker_once() {
        // Manager.py:889-894: RECONN.SECONDARY_ENABLED (the registered
        // Default) dispatches the reconnect worker with (mac, name).
        // A repeated disconnect event for the same device does not
        // Double-dispatch (the device is already disconnected).
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
        assert_eq!(
            *deps.secondary_reconnect_calls.lock().unwrap(),
            vec![("BB".to_string(), "Right Aid".to_string())]
        );
    }

    struct OkRemovalBackend;

    impl crate::app::removal_policy::RemovalBackend for OkRemovalBackend {
        fn remove(&self, _mac: &str) -> bool {
            true
        }
    }

    struct FailingRemovalBackend;

    impl crate::app::removal_policy::RemovalBackend for FailingRemovalBackend {
        fn remove(&self, _mac: &str) -> bool {
            false
        }
    }

    #[test]
    fn intentional_removal_suppresses_reconnect_and_dispatch() {
        // Manager.py:892-897 + connector.py:1541-1543: a policy-removed
        // Secondary is not reconnected, and its rediscovery is refused
        // By the dispatch gate (no reconnect/pair/remove loop).
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        let removal = crate::app::removal_policy::RemovalPolicy::new(
            crate::app::removal_policy::RemovalSettings {
                on_unexpected_disconnect: true,
                ..Default::default()
            },
            Arc::new(OkRemovalBackend),
            Logger::new("REMOVAL"),
        );
        let _ = c.removal.set(removal);
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        //  One more than the pre-fix count: the Python-scanner
        // Dispatch at ADDED time now fires a guarded connect attempt
        // (the readiness path keeps its verify-connect and tail).
        assert_eq!(deps.connects.load(Ordering::Relaxed), 2);
        // The unexpected loss: the policy removes the device (register)
        // And the secondary reconnect is SUPPRESSED.
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
        assert!(deps.secondary_reconnect_calls.lock().unwrap().is_empty());
        assert!(c
            .removal
            .get()
            .is_some_and(|r| r.is_intentionally_removed("BB")));
        // Rediscovery (a reordered/duplicate Added+Ready): the dispatch
        // Gate refuses — no second connect attempt.
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        //  One more than the pre-fix count: the Python-scanner
        // Dispatch at ADDED time now fires a guarded connect attempt
        // (the readiness path keeps its verify-connect and tail).
        assert_eq!(deps.connects.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn removal_backend_failure_preserves_the_normal_reconnect() {
        // A failed removal never changes the existing flow: the device
        // Stays registered as NOT removed, so the reconnect dispatches
        // Normally (removal_policy.py's failure contract).
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        let removal = crate::app::removal_policy::RemovalPolicy::new(
            crate::app::removal_policy::RemovalSettings {
                on_unexpected_disconnect: true,
                ..Default::default()
            },
            Arc::new(FailingRemovalBackend),
            Logger::new("REMOVAL"),
        );
        let _ = c.removal.set(removal);
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "BB".into() });
        assert_eq!(
            *deps.secondary_reconnect_calls.lock().unwrap(),
            vec![("BB".to_string(), "Right Aid".to_string())]
        );
    }

    #[test]
    fn permanent_failure_routes_to_on_connect_failure_and_blocks_rediscovery() {
        // Connector.py:418-423: the CONSUMED terminal classification
        // Routes the failure decision point to ON_CONNECT_FAILURE (not
        // ON_RETRY_EXHAUSTED); the intentional-removal register then
        // Refuses the device's rediscovery (no reconnect/pair/remove
        // Loop), and APP.REMOVE_ON_TIMEOUT's direct hook ran first.
        let deps = Deps::new();
        deps.connect_ok.store(false, Ordering::Relaxed);
        deps.terminal_next.store(true, Ordering::Relaxed);
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        let removal = crate::app::removal_policy::RemovalPolicy::new(
            crate::app::removal_policy::RemovalSettings {
                on_connect_failure: true,
                ..Default::default()
            },
            Arc::new(OkRemovalBackend),
            Logger::new("REMOVAL"),
        );
        let _ = c.removal.set(removal);
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
        // The direct removal hook ran (connector.py:406-407) BEFORE the
        // Policy call.
        assert_eq!(
            *deps.remove_on_timeout_calls.lock().unwrap(),
            vec!["BB".to_string()]
        );
        // The permanent classification was consumed at the decision
        // Point (one-shot).
        assert!(!deps.terminal_next.load(Ordering::Relaxed));
        // Registered as intentionally removed: rediscovery is refused.
        assert!(c
            .removal
            .get()
            .is_some_and(|r| r.is_intentionally_removed("BB")));
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        assert_eq!(
            deps.connects.load(Ordering::Relaxed),
            1,
            "the dispatch gate refuses the removed device"
        );
    }

    #[test]
    fn transient_failure_never_reaches_the_permanent_policy() {
        // Connector.py:419-423: a TRANSIENT failure (no terminal
        // Classification) is never marked an intentional removal
        // Through the permanent path — only ON_RETRY_EXHAUSTED (off
        // Here) applies, so the device stays reconnectable.
        let deps = Deps::new();
        deps.connect_ok.store(false, Ordering::Relaxed);
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        let removal = crate::app::removal_policy::RemovalPolicy::new(
            crate::app::removal_policy::RemovalSettings {
                on_connect_failure: true,
                ..Default::default()
            },
            Arc::new(OkRemovalBackend),
            Logger::new("REMOVAL"),
        );
        let _ = c.removal.set(removal);
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        assert!(
            !c.removal
                .get()
                .is_some_and(|r| r.is_intentionally_removed("BB")),
            "a transient failure is never an intentional removal"
        );
        // And the device remains dispatchable.
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "BB".into(),
            path: String::new(),
        });
        //  One more than the pre-fix count: the Python-scanner
        // Dispatch at ADDED time now fires a guarded connect attempt
        // (the readiness path keeps its verify-connect and tail).
        assert_eq!(deps.connects.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn primary_disconnect_with_reconnect_requests_restart() {
        let deps = Deps::new();
        let mut p = policy();
        p.reconnect = true;
        let c = Coordinator::new(
            p,
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: String::new(),
        });
        c.on_event(&ManagerEvent::DeviceDisconnected { mac: "AA".into() });
        assert_eq!(deps.restarts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unclassified_and_blacklisted_devices_are_ignored() {
        let deps = Deps::new();
        let mut p = policy();
        p.blacklist = vec!["Left Aid".into()];
        let c = Coordinator::new(
            p,
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "CC".into(),
            alias: "Unknown".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "CC".into(),
            path: String::new(),
        });
        assert_eq!(deps.connects.load(Ordering::Relaxed), 0);
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: String::new(),
        });
        assert_eq!(deps.connects.load(Ordering::Relaxed), 0, "blacklisted");
    }

    #[test]
    fn max_devices_limits_admission() {
        let deps = Deps::new();
        let mut p = policy();
        p.max_devices = 1;
        let c = Coordinator::new(
            p,
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        for (mac, alias) in [("AA", "Left Aid"), ("BB", "Right Aid")] {
            c.on_event(&ManagerEvent::DeviceAdded {
                mac: mac.into(),
                alias: alias.into(),
                connected: false,
                rssi: 0,
                battery: None,
                advert: None,
            });
            c.on_event(&ManagerEvent::DeviceReady {
                mac: mac.into(),
                path: String::new(),
            });
        }
        //  One more than the pre-fix count: the Python-scanner
        // Dispatch at ADDED time now fires a guarded connect attempt
        // (the readiness path keeps its verify-connect and tail).
        assert_eq!(deps.connects.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn sink_connected_false_line_triggers_disconnect_path() {
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: String::new(),
        });
        let out = c.on_sink_line(&SinkLine::Changed {
            mac: "AA".into(),
            key: "Connected".into(),
            value: "false".into(),
        });
        assert!(out
            .iter()
            .any(|d| matches!(d, Decision::Disconnected { .. })));
    }

    // ------------------------------------------------------------------
    //: the Python scanner's dispatch at ADDED time
    // (scanner.py::_maybe_dispatch): a newly tracked, classified,
    // Not-yet-connected device gets ONE guarded connect attempt; an
    // Already-connected sighting defers to the readiness adoption; a
    // Known device never re-dispatches; unclassified never dispatch.
    // ------------------------------------------------------------------

    #[test]
    fn added_time_dispatch_fires_once_for_new_devices() {
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        let out = c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        // One dispatch: ConnectAttempted is among the decisions.
        assert!(out
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { mac, .. } if mac == "AA")));
        assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
        // Re-sighting (the monitor re-enumerates and re-emits Added for
        // Known devices): NO second dispatch.
        let out2 = c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        assert!(!out2
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
        assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn added_connected_device_skips_dispatch_adoption_via_ready() {
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        // The app-start-while-connected case: the Added sighting
        // Carries connected=true — dispatch is SKIPPED (the Python
        // Scanner's connection-state gate) and adoption happens at
        // Readiness.
        let out = c.on_event(&ManagerEvent::DeviceAdded {
            mac: "AA".into(),
            alias: "Left Aid".into(),
            connected: true,
            rssi: 0,
            battery: None,
            advert: None,
        });
        assert!(!out
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
        assert_eq!(deps.connects.load(Ordering::Relaxed), 0);
        let ready = c.on_event(&ManagerEvent::DeviceReady {
            mac: "AA".into(),
            path: String::new(),
        });
        assert!(ready
            .iter()
            .any(|d| matches!(d, Decision::Connected { .. })));
        assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unclassified_and_secondary_added_devices_follow_policy() {
        let deps = Deps::new();
        let c = Coordinator::new(
            policy(),
            Arc::clone(&deps) as Arc<dyn CoordinatorDeps>,
            Logger::new("T"),
        );
        // Unclassified: never dispatched.
        let out = c.on_event(&ManagerEvent::DeviceAdded {
            mac: "CC".into(),
            alias: "Unknown Gadget".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        assert!(!out
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { .. })));
        assert_eq!(deps.connects.load(Ordering::Relaxed), 0);
        // A SECONDARY name match DOES dispatch at Added time (the
        // Python scanner's filter covered primary + secondary).
        let out2 = c.on_event(&ManagerEvent::DeviceAdded {
            mac: "BB".into(),
            alias: "Right Aid".into(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        assert!(out2
            .iter()
            .any(|d| matches!(d, Decision::ConnectAttempted { mac, .. } if mac == "BB")));
        assert_eq!(deps.connects.load(Ordering::Relaxed), 1);
    }
}
