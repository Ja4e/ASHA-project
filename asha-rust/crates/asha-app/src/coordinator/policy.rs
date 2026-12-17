// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Connection-policy configuration and admission rules.

use super::*;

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

/// Apply the configured primary/secondary match lists: a name fragment
/// (case-sensitive substring, preserving the Python semantics) or an
/// exact MAC address (case-insensitive, for saved GUI identities).
pub fn classify_lists(
    primary: &[String],
    secondary: &[String],
    name: &str,
    mac: &str,
) -> Option<DeviceKind> {
    let matches = |list: &[String]| {
        let mac = mac.trim();
        list.iter().any(|entry| {
            !entry.is_empty()
                && (name.contains(entry.as_str())
                    || (!mac.is_empty() && entry.trim().eq_ignore_ascii_case(mac)))
        })
    };
    if matches(primary) {
        Some(DeviceKind::Primary)
    } else if matches(secondary) {
        Some(DeviceKind::Secondary)
    } else {
        None
    }
}

/// Apply the persisted canonical device lists against a verified
/// known-aid identity's transport-address set (current + historical
/// rotated-away MACs). Only exact MAC entries participate — a name
/// substring is never treated as identity proof, and similar names
/// never collapse two devices.
pub fn classify_identity_macs(
    primary: &[String],
    secondary: &[String],
    macs: &[String],
) -> Option<DeviceKind> {
    let matches = |list: &[String]| {
        list.iter().any(|entry| {
            let entry = entry.trim();
            !entry.is_empty()
                && macs
                    .iter()
                    .any(|mac| entry.eq_ignore_ascii_case(mac.trim()))
        })
    };
    if matches(primary) {
        Some(DeviceKind::Primary)
    } else if matches(secondary) {
        Some(DeviceKind::Secondary)
    } else {
        None
    }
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
    /// "LeftAid" matches "LeftAid (DFU)". A configured entry that is a
    /// full MAC address (the first-run GUI saves identities this way)
    /// also matches the device MAC case-insensitively.
    pub fn classify(&self, name: &str) -> Option<DeviceKind> {
        classify_lists(&self.primary_devices, &self.secondary_devices, name, "")
    }

    /// Classify using both the advertised name and the device MAC.
    pub fn classify_device(&self, name: &str, mac: &str) -> Option<DeviceKind> {
        classify_lists(&self.primary_devices, &self.secondary_devices, name, mac)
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
