// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The 22 typed events (`core/events.py`).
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
    /// The original window's volume slider committed a value on
    /// release (the runtime write path).
    StreamVolumeCommit {
        mac: String,
        value: i8,
    },
    /// The result of a [`Event::StreamVolumeCommit`]: `observed` is the
    /// characteristic read-back (None on a read failure); `outcome` is
    /// `confirmed`, `mismatch`, `timeout`, `read-failed` or
    /// `sink-unavailable`.
    StreamVolumeResult {
        mac: String,
        requested: i8,
        observed: Option<i8>,
        outcome: String,
    },
    /// The result of a microphone-volume commit (same outcome set as
    /// [`Event::StreamVolumeResult`]).
    MicrophoneVolumeResult {
        mac: String,
        requested: u8,
        observed: Option<u8>,
        outcome: String,
    },
    /// The original window's controls changed state and the window
    /// should repaint from the fed model (a confirmed write or a
    /// failed read-back that must restore the observed value).
    OriginalRefreshRequested {
        reason: String,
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
            Event::StreamVolumeCommit { .. } => "StreamVolumeCommit",
            Event::StreamVolumeResult { .. } => "StreamVolumeResult",
            Event::MicrophoneVolumeResult { .. } => "MicrophoneVolumeResult",
            Event::OriginalRefreshRequested { .. } => "OriginalRefreshRequested",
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
        // All 22 events carry distinct names.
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
        ];
        let mut names: Vec<&str> = events.iter().map(Event::name).collect();
        names.sort_unstable();
        let total = names.len();
        names.dedup();
        assert_eq!(names.len(), total, "all event names are distinct");
    }
}
