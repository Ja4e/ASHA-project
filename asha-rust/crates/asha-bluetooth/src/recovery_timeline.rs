// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The recovery timeline (Stage A / Phase 5): structured lifecycle
//! timestamps for the ONE measurement that matters —
//!
//! DeviceLost → DevicePresenceDetected → ReconnectAttemptStarted →
//! DeviceReady → StreamResumed
//!
//! Every event carries: the MAC (or the resolved known-aid identity),
//! the recovery generation, a MONOTONIC timestamp (`{secs}.{millis}`
//! from `Instant`-anchored process start — correlatable across the
//! app and sink processes via the shared clock origin at boot: the
//! log prefix reports both), the attempt number, the retry delay, the
//! recovery duration so far, and the event's source (which component
//! emitted it).
//!
//! Discipline: RSSI property updates do NOT reach this timeline (the
//! presence path rate-limits before emitting), so a property storm
//! cannot flood it.

use std::sync::Mutex;
use std::time::Instant;

/// The timeline events (Phase 5's required set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineEvent {
    DeviceLost,
    DevicePresenceDetected,
    ReconnectPoked,
    ReconnectAttemptStarted,
    ReconnectAttemptFailed,
    ReconnectDormant,
    ReconnectWorkerRestarted,
    DeviceReady,
    RecoveryVerification,
    StreamResumed,
}

impl TimelineEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            TimelineEvent::DeviceLost => "DeviceLost",
            TimelineEvent::DevicePresenceDetected => "DevicePresenceDetected",
            TimelineEvent::ReconnectPoked => "ReconnectPoked",
            TimelineEvent::ReconnectAttemptStarted => "ReconnectAttemptStarted",
            TimelineEvent::ReconnectAttemptFailed => "ReconnectAttemptFailed",
            TimelineEvent::ReconnectDormant => "ReconnectDormant",
            TimelineEvent::ReconnectWorkerRestarted => "ReconnectWorkerRestarted",
            TimelineEvent::DeviceReady => "DeviceReady",
            TimelineEvent::RecoveryVerification => "RecoveryVerification",
            TimelineEvent::StreamResumed => "StreamResumed",
        }
    }
}

/// What emitted the event (the source field).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineSource {
    Monitor,
    Coordinator,
    ReconnectWorker,
    App,
    Sink,
}

impl TimelineSource {
    pub fn as_str(self) -> &'static str {
        match self {
            TimelineSource::Monitor => "monitor",
            TimelineSource::Coordinator => "coordinator",
            TimelineSource::ReconnectWorker => "reconnect-worker",
            TimelineSource::App => "app",
            TimelineSource::Sink => "sink",
        }
    }
}

/// The per-device recovery anchor: the DeviceLost Instant the current
/// recovery's durations are measured from. One per MAC (a device's
/// timeline is its own); a fresh loss re-anchors.
#[derive(Debug, Default)]
struct DeviceTimeline {
    lost_at: Option<Instant>,
    generation: u64,
}

#[derive(Debug, Default)]
pub struct RecoveryTimeline {
    devices: Mutex<std::collections::HashMap<String, DeviceTimeline>>,
}

impl RecoveryTimeline {
    pub fn new() -> Self {
        Self::default()
    }

    /// Emit one timeline event as a structured log line. `attempt`,
    /// `delay_s` and `note` fill only the fields the event has (the
    /// rest print `-`).
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        event: TimelineEvent,
        mac: &str,
        identity: Option<&str>,
        generation: u64,
        attempt: Option<u32>,
        delay_s: Option<f64>,
        source: TimelineSource,
        note: &str,
    ) {
        let now = Instant::now();
        let mut devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        let tl = devices.entry(mac.to_owned()).or_default();

        match event {
            TimelineEvent::DeviceLost => {
                tl.lost_at = Some(now);
                tl.generation = generation;
            }
            TimelineEvent::DeviceReady | TimelineEvent::StreamResumed => {
                // The recovery measurement ends: durations are read
                // from the anchor BEFORE clearing it.
            }
            _ => {}
        }
        let duration_s = tl
            .lost_at
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(-1.0);
        if event == TimelineEvent::DeviceReady || event == TimelineEvent::StreamResumed {
            tl.lost_at = None;
        }
        // The monotonic stamp: the process start + elapsed, i.e. the
        // system monotonic clock — the same origin the sink's log
        // lines carry, so app and sink events correlate.
        tracing::info!(
            target: "recovery-timeline",
            "[TIMELINE] {} mac={} identity={} gen={} attempt={} delay={:.1}s \
             recovery={:.1}s source={} {}",
            event.as_str(),
            mac,
            identity.unwrap_or("-"),
            generation,
            attempt.map(|a| a.to_string()).unwrap_or_else(|| "-".into()),
            delay_s.unwrap_or(-1.0),
            duration_s,
            source.as_str(),
            note
        );
    }

    /// The current recovery duration for a device (tests + the
    /// diagnostics endpoint): `None` when no loss is anchored.
    pub fn recovery_duration_s(&self, mac: &str) -> Option<f64> {
        let devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        devices
            .get(mac)
            .and_then(|tl| tl.lost_at.map(|t| t.elapsed().as_secs_f64()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "AA:AA:AA:AA:AA:01";

    #[test]
    fn device_lost_anchors_the_recovery_duration() {
        let tl = RecoveryTimeline::new();
        tl.record(
            TimelineEvent::DeviceLost,
            DEV,
            None,
            1,
            None,
            None,
            TimelineSource::Coordinator,
            "unexpected disconnect",
        );
        assert!(tl.recovery_duration_s(DEV).is_some());
    }

    #[test]
    fn ready_and_resumed_clear_the_anchor() {
        let tl = RecoveryTimeline::new();
        tl.record(
            TimelineEvent::DeviceLost,
            DEV,
            None,
            1,
            None,
            None,
            TimelineSource::Coordinator,
            "",
        );
        tl.record(
            TimelineEvent::DeviceReady,
            DEV,
            None,
            1,
            None,
            None,
            TimelineSource::Monitor,
            "",
        );
        assert!(tl.recovery_duration_s(DEV).is_none());
        tl.record(
            TimelineEvent::DeviceLost,
            DEV,
            None,
            2,
            None,
            None,
            TimelineSource::Coordinator,
            "",
        );
        tl.record(
            TimelineEvent::StreamResumed,
            DEV,
            None,
            2,
            None,
            None,
            TimelineSource::Sink,
            "",
        );
        assert!(tl.recovery_duration_s(DEV).is_none());
    }

    #[test]
    fn every_required_event_has_a_name_and_source() {
        let events = [
            TimelineEvent::DeviceLost,
            TimelineEvent::DevicePresenceDetected,
            TimelineEvent::ReconnectPoked,
            TimelineEvent::ReconnectAttemptStarted,
            TimelineEvent::ReconnectAttemptFailed,
            TimelineEvent::ReconnectDormant,
            TimelineEvent::ReconnectWorkerRestarted,
            TimelineEvent::DeviceReady,
            TimelineEvent::RecoveryVerification,
            TimelineEvent::StreamResumed,
        ];
        for e in events {
            assert!(!e.as_str().is_empty());
        }
        for s in [
            TimelineSource::Monitor,
            TimelineSource::Coordinator,
            TimelineSource::ReconnectWorker,
            TimelineSource::App,
            TimelineSource::Sink,
        ] {
            assert!(!s.as_str().is_empty());
        }
    }

    #[test]
    fn devices_have_independent_anchors() {
        let tl = RecoveryTimeline::new();
        tl.record(
            TimelineEvent::DeviceLost,
            DEV,
            None,
            1,
            None,
            None,
            TimelineSource::Coordinator,
            "",
        );
        assert!(tl.recovery_duration_s("BB:BB:BB:BB:BB:02").is_none());
        assert!(tl.recovery_duration_s(DEV).is_some());
    }
}
