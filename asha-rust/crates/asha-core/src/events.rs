// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The 23 typed events (`core/events.py` + the Rust-side RouteProbeDegraded).
//!
//! Python models these as dataclasses with a `name` class attribute; the
//! Rust equivalent is one enum whose `name()` returns the identical wire
//! string (log filters and tests match on these names).

use serde_json::Value;

/// `GattOperationResult.request_id`: Python allows `int | str`.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestId {
    Num(i64),
    Text(String),
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestId::Num(n) => write!(f, "{n}"),
            RequestId::Text(s) => write!(f, "{s}"),
        }
    }
}

/// One read-snapshot row of `GattReadbackUpdated` / `GattAppliedValueUpdated`.
#[derive(Debug, Clone, PartialEq)]
pub struct GattRow {
    pub mac: String,
    pub uuid: String,
    pub value: String,
}

/// One row of `GattOperationResult`-adjacent readback data.
#[derive(Debug, Clone, PartialEq)]
pub struct GattOperation {
    pub outcome: String,
    pub request_id: Option<RequestId>,
    pub source: String,
    pub operation: String,
    pub mac: String,
    pub uuid: String,
    pub backend: String,
    pub elapsed: f64,
    pub repetition: i64,
    pub requested_value: String,
    pub read_value: Option<Vec<u8>>,
    pub message: String,
}

impl Default for GattOperation {
    fn default() -> Self {
        Self {
            outcome: String::new(),
            request_id: None,
            source: String::new(),
            operation: String::new(),
            mac: String::new(),
            uuid: String::new(),
            backend: String::new(),
            elapsed: 0.0,
            repetition: 0,
            requested_value: String::new(),
            read_value: None,
            message: String::new(),
        }
    }
}

/// All typed events. Field names mirror the Python dataclasses.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    LatencyAdjusted {
        asha_latency: i64,
        bt_latency: i64,
        reason: String,
    },
    AshaStats {
        data: Value,
    },
    ManualLatencyChange {
        old_asha: i64,
        old_bt: i64,
        new_asha: i64,
        new_bt: i64,
    },
    UserLatencyChange {
        asha_latency: i64,
        bt_latency: i64,
    },
    DeviceConnected {
        mac: String,
    },
    /// A device's live telemetry changed (RSSI, battery, or a
    /// confirmed volume write): the GUI's device-info view refreshes.
    DeviceTelemetry {
        mac: String,
    },
    DeviceDisconnected {
        mac: String,
        device_name: String,
        dtype: String,
    },
    DeviceReconnected {
        mac: String,
    },
    AshaCritical {
        reason: String,
    },
    AshaDied,
    AshaRestart,
    GattTrigger,
    ManualGattTrigger {
        volume: String,
        request_id: i64,
    },
    ManualGattResult {
        request_id: i64,
        volume: String,
        state: String,
        message: String,
        outcome: String,
        mac: String,
        device_name: String,
    },
    AshaRemoveDevice {
        device_name: String,
    },
    AshaStarted,
    ConfigChanged {
        key: String,
        old_value: Value,
        new_value: Value,
        source: String,
        applied_live: bool,
        restart_backend: bool,
    },
    GuiReopenRequested,
    BackendRestartRequired {
        reason: String,
    },
    GattReadbackUpdated {
        rows: Vec<GattRow>,
    },
    GattOperationResult(GattOperation),
    GattAppliedValueUpdated {
        rows: Vec<GattRow>,
    },
    AshaStreamControlState {
        observed: String,
        requested: String,
        outcome: String,
        mac: String,
        message: String,
        generation: i64,
    },
    /// The system-volume authority's route probe FAILED (the default
    /// sink could not be looked up, or its observation errored): the
    /// user-visible degradation notice. An ABSENT default sink is
    /// normal and never publishes this; only a genuine failure does.
    /// An empty `message` marks "the probe is healthy again" (the
    /// previous notice is cleared). Published with the observation's
    /// epoch so the GUI can drop a stale async completion.
    RouteProbeDegraded {
        message: String,
        epoch: u64,
    },
}

impl Event {
    /// The event name (identical to the Python class-level `name`).
    pub fn name(&self) -> &'static str {
        match self {
            Event::LatencyAdjusted { .. } => "LatencyAdjusted",
            Event::AshaStats { .. } => "AshaStats",
            Event::ManualLatencyChange { .. } => "ManualLatencyChange",
            Event::UserLatencyChange { .. } => "UserLatencyChange",
            Event::DeviceConnected { .. } => "DeviceConnected",
            Event::DeviceTelemetry { .. } => "DeviceTelemetry",
            Event::DeviceDisconnected { .. } => "DeviceDisconnected",
            Event::DeviceReconnected { .. } => "DeviceReconnected",
            Event::AshaCritical { .. } => "AshaCritical",
            Event::AshaDied => "AshaDied",
            Event::AshaRestart => "AshaRestart",
            Event::GattTrigger => "GattTrigger",
            Event::ManualGattTrigger { .. } => "ManualGattTrigger",
            Event::ManualGattResult { .. } => "ManualGattResult",
            Event::AshaRemoveDevice { .. } => "AshaRemoveDevice",
            Event::AshaStarted => "AshaStarted",
            Event::ConfigChanged { .. } => "ConfigChanged",
            Event::GuiReopenRequested => "GuiReopenRequested",
            Event::BackendRestartRequired { .. } => "BackendRestartRequired",
            Event::GattReadbackUpdated { .. } => "GattReadbackUpdated",
            Event::GattOperationResult(_) => "GattOperationResult",
            Event::GattAppliedValueUpdated { .. } => "GattAppliedValueUpdated",
            Event::AshaStreamControlState { .. } => "AshaStreamControlState",
            Event::RouteProbeDegraded { .. } => "RouteProbeDegraded",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_the_python_event_names() {
        assert_eq!(
            Event::LatencyAdjusted {
                asha_latency: 34,
                bt_latency: 0,
                reason: "auto".to_string()
            }
            .name(),
            "LatencyAdjusted"
        );
        assert_eq!(Event::AshaDied.name(), "AshaDied");
        assert_eq!(Event::GuiReopenRequested.name(), "GuiReopenRequested");
        assert_eq!(
            Event::AshaStreamControlState {
                observed: String::new(),
                requested: String::new(),
                outcome: String::new(),
                mac: String::new(),
                message: String::new(),
                generation: 0,
            }
            .name(),
            "AshaStreamControlState"
        );
        // All 23 events carry distinct names.
        let events = [
            Event::LatencyAdjusted {
                asha_latency: 0,
                bt_latency: 0,
                reason: String::new(),
            },
            Event::AshaStats { data: Value::Null },
            Event::ManualLatencyChange {
                old_asha: 0,
                old_bt: 0,
                new_asha: 0,
                new_bt: 0,
            },
            Event::UserLatencyChange {
                asha_latency: 0,
                bt_latency: 0,
            },
            Event::DeviceConnected { mac: String::new() },
            Event::DeviceDisconnected {
                mac: String::new(),
                device_name: String::new(),
                dtype: String::new(),
            },
            Event::DeviceReconnected { mac: String::new() },
            Event::AshaCritical {
                reason: String::new(),
            },
            Event::AshaDied,
            Event::AshaRestart,
            Event::GattTrigger,
            Event::ManualGattTrigger {
                volume: String::new(),
                request_id: 0,
            },
            Event::ManualGattResult {
                request_id: 0,
                volume: String::new(),
                state: String::new(),
                message: String::new(),
                outcome: String::new(),
                mac: String::new(),
                device_name: String::new(),
            },
            Event::AshaRemoveDevice {
                device_name: String::new(),
            },
            Event::AshaStarted,
            Event::ConfigChanged {
                key: String::new(),
                old_value: Value::Null,
                new_value: Value::Null,
                source: String::new(),
                applied_live: true,
                restart_backend: false,
            },
            Event::GuiReopenRequested,
            Event::BackendRestartRequired {
                reason: String::new(),
            },
            Event::GattReadbackUpdated { rows: vec![] },
            Event::GattOperationResult(GattOperation::default()),
            Event::GattAppliedValueUpdated { rows: vec![] },
            Event::AshaStreamControlState {
                observed: String::new(),
                requested: String::new(),
                outcome: String::new(),
                mac: String::new(),
                message: String::new(),
                generation: 0,
            },
            Event::RouteProbeDegraded {
                message: String::new(),
                epoch: 0,
            },
        ];
        let mut names: Vec<&str> = events.iter().map(Event::name).collect();
        names.sort_unstable();
        let total = names.len();
        names.dedup();
        assert_eq!(names.len(), total, "all event names are distinct");
    }
}
