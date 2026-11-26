// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: per-device lifecycle records.
//!
//! One [`DeviceLifecycleEntry`] per tracked device (a routing target
//! Or a hearing aid) carrying exactly the nine required fields:
//! Identity, current lifecycle state, requested state, acknowledgement
//! Status, actual streaming state, readiness generation, last
//! Successful transition, last error, and recovery status.
//!
//! The records are EVENT-driven: every transition comes from an
//! Observed event (a backend operation's acknowledgement, a streaming
//! Observation, a disconnect) — never from a fixed sleep. Every
//! Transition is generation-guarded: an event tagged with a
//! Generation OLDER than the entry's is a stale callback from a
//! Previous incarnation of the device and is REJECTED (the method
//! Returns `false`), so a stale callback can never mutate a newer
//! Device generation's state .
//!
//! The table itself does not decide anything: the existing
//! Coordinators (the connection coordinator, the combiner state
//! Machine, the stream-control engine) remain the single decision
//! Owners — this is the observation record they and the GUI read.

use std::collections::BTreeMap;
use std::time::Instant;

/// The observed lifecycle phase of one device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecyclePhase {
    /// Not requested, not observed.
    Idle,
    /// A start was requested; acknowledgement pending.
    StartRequested,
    /// The backend acknowledged the start request.
    Acknowledged,
    /// Actual streaming observed for this device.
    Streaming,
    /// A stop was requested; teardown pending.
    Stopping,
    /// The stopped state was observed.
    Stopped,
    /// A terminal failure (recoverable — see [`RecoveryStatus`]).
    Failed,
}

impl LifecyclePhase {
    /// Whether this phase reports actual streaming.
    pub fn is_streaming(&self) -> bool {
        matches!(self, LifecyclePhase::Streaming)
    }
}

/// The requested state (what the owning policy asked for).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestedState {
    Started,
    Stopped,
}

/// The acknowledgement status of the outstanding request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AckStatus {
    /// No request outstanding.
    None,
    /// Requested, not yet acknowledged.
    Pending,
    /// Acknowledged by the device/backend.
    Acked,
    /// The request itself failed (the reason).
    Failed(String),
}

/// The independent per-device recovery lifecycle ("Recovery"):
/// Each device recovers on its own schedule without interrupting the
/// Healthy device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryStatus {
    /// No recovery in progress.
    None,
    /// A recovery attempt is in flight (since when, which attempt).
    Recovering { since: Instant, attempt: u32 },
    /// A recovery completed successfully (the last recovery's time).
    Recovered { at: Instant },
}

/// One device's lifecycle record — the nine tracked fields
/// (identity, phase, requested, ack, streaming, generation,
/// Last transition, last error, recovery).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLifecycleEntry {
    /// Device identity (stable: a MAC, a sink name, a target id —
    /// Whatever the owning subsystem keys on).
    pub identity: String,
    /// Current lifecycle state.
    pub phase: LifecyclePhase,
    /// Requested state.
    pub requested: Option<RequestedState>,
    /// Acknowledgement status.
    pub ack: AckStatus,
    /// Actual streaming state.
    pub streaming: bool,
    /// Readiness generation (bumped when the device is re-created or
    /// Re-connected; older generations' events are stale).
    pub generation: u64,
    /// Last successful transition (when).
    pub last_transition: Option<Instant>,
    /// Last error (the most recent failure text).
    pub last_error: Option<String>,
    /// Recovery status.
    pub recovery: RecoveryStatus,
}

impl DeviceLifecycleEntry {
    /// A fresh entry for `identity` at `generation` (a device's first
    /// Observation — typically generation 1).
    pub fn new(identity: impl Into<String>, generation: u64) -> Self {
        DeviceLifecycleEntry {
            identity: identity.into(),
            phase: LifecyclePhase::Idle,
            requested: None,
            ack: AckStatus::None,
            streaming: false,
            generation,
            last_transition: None,
            last_error: None,
            recovery: RecoveryStatus::None,
        }
    }

    /// Whether an event tagged `generation` may mutate this entry:
    /// Events for an OLDER generation are stale callbacks from a
    /// Previous incarnation and are rejected.
    pub fn accepts(&self, generation: u64) -> bool {
        generation >= self.generation
    }

    fn note_transition(&mut self) {
        self.last_transition = Some(Instant::now());
    }

    /// A start was requested for this device (generation-guarded). An
    /// In-flight recovery status SURVIVES this (a recovery attempt
    /// IS a start request); a completed one is cleared.
    pub fn request_start(&mut self, generation: u64) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        self.requested = Some(RequestedState::Started);
        self.phase = LifecyclePhase::StartRequested;
        self.ack = AckStatus::Pending;
        self.streaming = false;
        if matches!(self.recovery, RecoveryStatus::Recovered { .. }) {
            self.recovery = RecoveryStatus::None;
        }
        true
    }

    /// The start request was acknowledged (generation-guarded).
    pub fn acknowledge_start(&mut self, generation: u64) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        self.ack = AckStatus::Acked;
        self.phase = LifecyclePhase::Acknowledged;
        self.note_transition();
        true
    }

    /// Actual streaming observed (generation-guarded; the phase moves
    /// To [`LifecyclePhase::Streaming`] and a completed recovery is
    /// Recorded).
    pub fn mark_streaming(&mut self, generation: u64) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        let was_recovering = matches!(self.recovery, RecoveryStatus::Recovering { .. });
        self.streaming = true;
        self.phase = LifecyclePhase::Streaming;
        self.ack = AckStatus::Acked;
        self.last_error = None;
        if was_recovering {
            self.recovery = RecoveryStatus::Recovered { at: Instant::now() };
        }
        self.note_transition();
        true
    }

    /// Streaming was lost / the device failed (generation-guarded):
    /// The failure is recorded and the phase moves to `Failed`
    /// WITHOUT touching any other device's entry.
    pub fn mark_lost(&mut self, generation: u64, reason: &str) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        self.streaming = false;
        self.phase = LifecyclePhase::Failed;
        self.last_error = Some(reason.to_owned());
        true
    }

    /// An operation error that does NOT imply the device is gone
    /// (generation-guarded): recorded as the last error.
    pub fn report_error(&mut self, generation: u64, reason: &str) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        self.last_error = Some(reason.to_owned());
        true
    }

    /// A stop was requested (generation-guarded).
    pub fn request_stop(&mut self, generation: u64) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        self.requested = Some(RequestedState::Stopped);
        self.phase = LifecyclePhase::Stopping;
        self.ack = AckStatus::Pending;
        true
    }

    /// The stopped state was observed (generation-guarded).
    pub fn mark_stopped(&mut self, generation: u64) -> bool {
        if !self.accepts(generation) {
            return false;
        }
        self.generation = generation;
        self.streaming = false;
        self.phase = LifecyclePhase::Stopped;
        self.ack = AckStatus::Acked;
        self.note_transition();
        true
    }

    /// A recovery attempt began for this device (its own lifecycle;
    /// The healthy device's entry is untouched).
    pub fn begin_recovery(&mut self, attempt: u32) {
        self.recovery = RecoveryStatus::Recovering {
            since: Instant::now(),
            attempt,
        };
    }

    /// The device was re-created at a NEW generation (re-connect,
    /// Server restart): the runtime identity is new, so the entry
    /// Resets and older-generation events become stale.
    pub fn bump_generation(&mut self, generation: u64) -> bool {
        if generation <= self.generation {
            return false;
        }
        self.generation = generation;
        self.phase = LifecyclePhase::Idle;
        self.requested = None;
        self.ack = AckStatus::None;
        self.streaming = false;
        self.last_error = None;
        self.recovery = RecoveryStatus::None;
        true
    }
}

/// The identity-keyed table of lifecycle entries (a `BTreeMap` so the
/// Snapshot order is deterministic for logs and the GUI).
#[derive(Debug, Clone, Default)]
pub struct DeviceLifecycleTable {
    entries: BTreeMap<String, DeviceLifecycleEntry>,
}

impl DeviceLifecycleTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Get or create the entry for `identity` at `generation`.
    pub fn entry(&mut self, identity: &str, generation: u64) -> &mut DeviceLifecycleEntry {
        self.entries
            .entry(identity.to_owned())
            .or_insert_with(|| DeviceLifecycleEntry::new(identity, generation))
    }

    /// Observe (create if needed) without mutating state.
    pub fn observe(&mut self, identity: &str) -> &mut DeviceLifecycleEntry {
        let next = self
            .entries
            .values()
            .map(|e| e.generation)
            .max()
            .unwrap_or(0);
        self.entry(identity, next)
    }

    /// A read-only snapshot (deterministic order).
    pub fn snapshot(&self) -> Vec<&DeviceLifecycleEntry> {
        self.entries.values().collect()
    }

    /// The entry for `identity`, if tracked.
    pub fn get(&self, identity: &str) -> Option<&DeviceLifecycleEntry> {
        self.entries.get(identity)
    }

    /// Drop a device's entry (device removed for good).
    pub fn remove(&mut self, identity: &str) -> Option<DeviceLifecycleEntry> {
        self.entries.remove(identity)
    }

    /// How many devices are currently reporting actual streaming.
    pub fn streaming_count(&self) -> usize {
        self.entries.values().filter(|e| e.streaming).count()
    }

    /// A one-line status summary for the periodic APP.DEVICE_LIFECYCLE
    /// Log: `identity=phase[+recovery]` per device, deterministic
    /// Order.
    pub fn summary(&self) -> String {
        if self.entries.is_empty() {
            return "no devices tracked".to_owned();
        }
        self.entries
            .values()
            .map(|e| {
                let phase = phase_name(&e.phase);
                match &e.recovery {
                    RecoveryStatus::Recovering { attempt, .. } => {
                        format!("{}={}+recovering#{}", e.identity, phase, attempt)
                    }
                    _ => format!("{}={}", e.identity, phase),
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn phase_name(phase: &LifecyclePhase) -> &'static str {
    match phase {
        LifecyclePhase::Idle => "idle",
        LifecyclePhase::StartRequested => "start-requested",
        LifecyclePhase::Acknowledged => "acknowledged",
        LifecyclePhase::Streaming => "streaming",
        LifecyclePhase::Stopping => "stopping",
        LifecyclePhase::Stopped => "stopped",
        LifecyclePhase::Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_carries_the_nine_required_fields() {
        let e = DeviceLifecycleEntry::new("AA:BB:CC:DD:EE:FF", 1);
        assert_eq!(e.identity, "AA:BB:CC:DD:EE:FF");
        assert_eq!(e.phase, LifecyclePhase::Idle);
        assert_eq!(e.requested, None);
        assert_eq!(e.ack, AckStatus::None);
        assert!(!e.streaming);
        assert_eq!(e.generation, 1);
        assert_eq!(e.last_transition, None);
        assert_eq!(e.last_error, None);
        assert_eq!(e.recovery, RecoveryStatus::None);
    }

    #[test]
    fn full_transition_sequence_request_ack_stream() {
        let mut e = DeviceLifecycleEntry::new("asha_1", 1);
        assert!(e.request_start(1));
        assert_eq!(e.phase, LifecyclePhase::StartRequested);
        assert_eq!(e.ack, AckStatus::Pending);
        assert!(e.acknowledge_start(1));
        assert_eq!(e.phase, LifecyclePhase::Acknowledged);
        assert!(e.mark_streaming(1));
        assert!(e.streaming);
        assert_eq!(e.phase, LifecyclePhase::Streaming);
        assert!(e.last_transition.is_some());
        // A stop completes the cycle.
        assert!(e.request_stop(1));
        assert!(e.mark_stopped(1));
        assert_eq!(e.phase, LifecyclePhase::Stopped);
        assert!(!e.streaming);
    }

    #[test]
    fn stale_generation_events_are_rejected() {
        let mut e = DeviceLifecycleEntry::new("dev", 3);
        assert!(e.request_start(3));
        // A callback from generation 2 (the previous incarnation):
        // Rejected, state unchanged.
        assert!(!e.mark_streaming(2));
        assert!(!e.streaming);
        assert_eq!(e.phase, LifecyclePhase::StartRequested);
        assert!(!e.mark_lost(2, "stale"));
        assert_eq!(e.last_error, None);
        // Generation 3 still applies.
        assert!(e.acknowledge_start(3));
        // Generation 4 (a NEWER incarnation) applies too.
        assert!(e.mark_streaming(4));
        assert!(e.streaming);
    }

    #[test]
    fn bump_generation_resets_state_and_stales_the_old_one() {
        let mut e = DeviceLifecycleEntry::new("dev", 1);
        assert!(e.request_start(1));
        assert!(e.mark_streaming(1));
        assert!(e.bump_generation(2));
        assert_eq!(e.phase, LifecyclePhase::Idle);
        assert!(!e.streaming);
        // Old-generation event now stale.
        assert!(!e.mark_streaming(1));
        // A no-op bump is refused.
        assert!(!e.bump_generation(2));
    }

    #[test]
    fn failure_and_recovery_are_per_device() {
        let mut t = DeviceLifecycleTable::new();
        t.entry("A", 1).mark_streaming(1);
        let b = t.entry("B", 1);
        b.request_start(1);
        b.mark_lost(1, "start failed");
        let a = t.get("A").unwrap();
        assert!(a.streaming);
        assert_eq!(a.last_error, None);
        let b = t.get("B").unwrap();
        assert_eq!(b.phase, LifecyclePhase::Failed);
        assert_eq!(b.last_error.as_deref(), Some("start failed"));
        // B recovers alone.
        let b = t.entry("B", 1);
        b.begin_recovery(1);
        b.request_start(1);
        b.acknowledge_start(1);
        b.mark_streaming(1);
        let b = t.get("B").unwrap();
        assert!(matches!(b.recovery, RecoveryStatus::Recovered { .. }));
        // A was never touched.
        assert!(t.get("A").unwrap().streaming);
        assert_eq!(t.streaming_count(), 2);
    }

    #[test]
    fn summary_is_deterministic_and_includes_recovery() {
        let mut t = DeviceLifecycleTable::new();
        t.entry("B", 1).mark_streaming(1);
        t.entry("A", 1).mark_lost(1, "x");
        t.entry("A", 1).begin_recovery(2);
        assert_eq!(t.summary(), "A=failed+recovering#2 B=streaming");
        assert_eq!(DeviceLifecycleTable::new().summary(), "no devices tracked");
    }
}
