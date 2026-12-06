// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `BT.PAIR_BEFORE_CONNECT`: pair an unpaired device BEFORE any
//! `Connect` (`pair_gate.py` + the D-Bus `pair_device` contract).
//!
//! One gate shared by every connection path (never overlapping Pair
//! Calls for the same device); disabled (the registered default) it
//! Passes through without any Bluetooth traffic. `DBUS
//!.PAIR_UNKNOWN_STATE_POLICY=fail_closed` (the default) blocks the
//! Connect when the pairing state cannot be determined.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::zvariant::ObjectPath;

use crate::resolver::Resolver;
use crate::settings::{PairGateSettings, PairUnknownStatePolicy};

/// Why the gate refused a connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerdict {
    /// The caller may issue `Connect`.
    Pass,
    /// The gate is disabled: connect-first behavior, no traffic.
    Disabled,
    /// The device is already paired or bonded.
    AlreadyPaired,
    /// The gate paired the device first.
    Paired,
    /// Unknown pairing state and the policy is fail-closed: no Pair, no
    /// Connect.
    FailClosed,
    /// The pair attempt definitively failed.
    PairFailed(String),
}

pub struct PairBeforeConnectGate {
    settings: PairGateSettings,
    unknown_policy: PairUnknownStatePolicy,
    /// `DBUS.PAIR_TIMEOUT` (10.0 default): the Pair reply deadline.
    pair_timeout_s: f64,
    /// The configured bus identities (DBUS.SERVICE_NAME /
    /// DBUS.PROPERTIES_IFACE / DBUS.DEVICE_IFACE) —.1.
    service_name: String,
    properties_iface: String,
    device_iface: String,
    /// `DBUS.PAIR_TIMEOUT_ERROR_MARKERS` (["NoReply"]): error markers
    /// That classify a Pair failure as a timeout (the outcome is
    /// Unknown — retryable) —.1.
    pair_timeout_markers: Vec<String>,
    conn: zbus::blocking::Connection,
    resolver: Arc<Resolver>,
    /// Per-mac serialization: a Pair is never issued concurrently for
    /// The same device.
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl PairBeforeConnectGate {
    pub fn new(
        settings: PairGateSettings,
        dbus: &crate::settings::DbusSettings,
        conn: zbus::blocking::Connection,
        resolver: Arc<Resolver>,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            unknown_policy: dbus.pair_unknown_state_policy,
            pair_timeout_s: dbus.pair_timeout_s,
            service_name: dbus.service_name.clone(),
            properties_iface: dbus.properties_iface.clone(),
            device_iface: dbus.device_iface.clone(),
            pair_timeout_markers: dbus.pair_timeout_error_markers.clone(),
            conn,
            resolver,
            locks: Mutex::new(HashMap::new()),
        })
    }

    fn mac_lock(&self, mac: &str) -> Arc<Mutex<()>> {
        let key = mac.trim().to_ascii_lowercase();
        let mut locks = self.locks.lock().unwrap();
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// True when the caller may issue `Connect` for this device. Never
    /// Panics: a gate failure refuses the connect but does not break
    /// The caller's attempt flow beyond the refusal.
    pub fn gate(&self, mac: &str) -> bool {
        // AlreadyPaired (the device is bonded — connect without
        // Pairing) and Paired (the gate just paired it) both ALLOW
        // The connect; excluding them would make a paired device
        // Permanently unconnectable through this gate.
        matches!(
            self.gate_detail(mac),
            GateVerdict::Pass
                | GateVerdict::Disabled
                | GateVerdict::AlreadyPaired
                | GateVerdict::Paired
        )
    }

    /// The verdict with its reason.
    /// An explicit Pair request (the backend's `pair_device` /
    /// `trust_and_pair`): AlreadyPaired is success; NotPaired issues
    /// The Pair; Unknown fails (the fail-closed contract — pairing an
    /// Unresolvable device is never attempted).
    pub fn pair(&self, mac: &str) -> bool {
        let ok = match self.pair_state(mac) {
            PairState::Paired => true,
            PairState::NotPaired => self.issue_pair(mac).is_ok(),
            PairState::Unknown => false,
        };
        // R4: one diagnostics line per explicit pairing outcome.
        let snapshot = self.bond_snapshot(mac);
        let outcome = if ok {
            crate::pairing_diagnostics::PairOutcome::Completed
        } else {
            crate::pairing_diagnostics::PairOutcome::Failed("Pair did not complete".into())
        };
        tracing::info!(
            "{}",
            crate::pairing_diagnostics::bond_log_line(mac, &outcome, &snapshot)
        );
        ok
    }

    /// R4: the bond-relevant snapshot of a device as BlueZ reports
    /// it (Paired/Trusted/addresses). Best-effort: an unreadable
    /// device yields the default snapshot (nothing confirmed).
    pub fn bond_snapshot(&self, mac: &str) -> crate::pairing_diagnostics::BondSnapshot {
        use crate::pairing_diagnostics::BondSnapshot;
        let path = self.resolver.resolve_device_path(mac);
        let read = |key: &str| -> Option<bool> {
            let path = path.clone()?;
            let proxy = zbus::blocking::Proxy::new(
                &self.conn,
                self.service_name.clone(),
                ObjectPath::try_from(path.as_str()).ok()?,
                self.properties_iface.clone(),
            )
            .ok()?;
            let reply = proxy
                .call_method("Get", &(self.device_iface.clone(), key.to_owned()))
                .ok()?;
            let v: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
            let b: bool = v.try_into().ok()?;
            Some(b)
        };
        let paired = read("Paired").unwrap_or(false);
        BondSnapshot {
            paired,
            trusted: read("Trusted"),
            bonded_confirmed: paired,
            address: Some(mac.to_owned()),
            object_path: path,
        }
    }

    pub fn gate_detail(&self, mac: &str) -> GateVerdict {
        if !self.settings.enabled {
            // Disabled: pass through without any Bluetooth traffic,
            // Preserving connect-first exactly.
            return GateVerdict::Disabled;
        }
        // Per-mac serialization across all connection paths.
        let mac_guard = self.mac_lock(mac);
        let _serial = mac_guard.lock().unwrap();
        match self.pair_state(mac) {
            PairState::Paired => GateVerdict::AlreadyPaired,
            PairState::NotPaired => match self.issue_pair(mac) {
                Ok(()) => GateVerdict::Paired,
                Err(e) => GateVerdict::PairFailed(e),
            },
            PairState::Unknown => {
                // Fail_closed (the registered default): no Pair, no
                // Connect. fail_open only proceeds on an explicit
                // Opt-in.
                if self.unknown_policy == PairUnknownStatePolicy::FailClosed {
                    tracing::warn!(
                        "[PAIR-GATE] {mac}: pairing state unknown and \
                         DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_closed; refusing to connect"
                    );
                    GateVerdict::FailClosed
                } else {
                    tracing::warn!(
                        "[PAIR-GATE] {mac}: pairing state unknown; proceeding \
                         (DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_open)"
                    );
                    GateVerdict::Pass
                }
            }
        }
    }

    fn pair_state(&self, mac: &str) -> PairState {
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            return PairState::Unknown;
        };
        let proxy = match zbus::blocking::Proxy::new(
            &self.conn,
            self.service_name.clone(),
            ObjectPath::try_from(path).unwrap_or_else(|_| "/".try_into().unwrap()),
            self.properties_iface.clone(),
        ) {
            Ok(p) => p,
            Err(_) => return PairState::Unknown,
        };
        // Read Paired (Bonded is not authoritative for GATT access)
        // Through org.freedesktop.DBus.Properties.Get on the device
        // Object (the Properties interface, not Device1).
        let reply = proxy.call_method("Get", &(self.device_iface.clone(), "Paired".to_owned()));
        let Ok(reply) = reply else {
            return PairState::Unknown;
        };
        let body = reply.body();
        let Ok(value) = body.deserialize::<zbus::zvariant::Value<'_>>() else {
            return PairState::Unknown;
        };
        match value.downcast_ref::<bool>() {
            Ok(true) => PairState::Paired,
            Ok(false) => PairState::NotPaired,
            Err(_) => PairState::Unknown,
        }
    }

    fn issue_pair(&self, mac: &str) -> Result<(), String> {
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            return Err(format!("no Device1 object for {mac}"));
        };
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            self.service_name.clone(),
            ObjectPath::try_from(path).unwrap_or_else(|_| "/".try_into().unwrap()),
            self.device_iface.clone(),
        )
        .map_err(|e| e.to_string())?;
        // `type=auto` device pairing (the dbus-python `pair_device`),
        // Bounded by DBUS.PAIR_TIMEOUT.
        let timeout = self.pair_timeout_s;
        let pair_timeout_markers = self.pair_timeout_markers.clone();
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(timeout, move || {
                proxy.call_method("Pair", &())?;
                Ok(())
            });
        // DBUS.PAIR_TIMEOUT_ERROR_MARKERS (["NoReply"]): a failure
        // Carrying a timeout marker classifies as a TIMEOUT (the
        // Outcome is unknown — the caller may retry), reported with
        // The marker so the caller can distinguish it from a
        // Definitive refusal.
        result.map_err(|e| {
            let rendered = format!("{e}");
            if pair_timeout_markers
                .iter()
                .any(|m| !m.is_empty() && rendered.contains(m.as_str()))
            {
                format!("pair timeout marker: {rendered}")
            } else {
                rendered
            }
        })?;
        Ok(())
    }
}

enum PairState {
    Paired,
    NotPaired,
    Unknown,
}
