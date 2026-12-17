// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Construction of `BluetoothManager` settings from the resolved config.

use super::*;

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
