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

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

/// The ONE process-wide monotonic clock anchor: every RecoveryTimeline
/// instance created in this process (and the app bootstrap's explicit
/// `anchor()` call) measures elapsed timestamps from this same Instant.
/// This replaces the broken per-record `now.elapsed()` fallback and
/// keeps snapshots correlatable across timelines.
static PROCESS_ANCHOR: OnceLock<Instant> = OnceLock::new();

pub fn process_anchor() -> Instant {
    *PROCESS_ANCHOR.get_or_init(Instant::now)
}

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

/// One timeline entry as retained for the diagnostic snapshot
/// (T2, r20 closing): the structured fields of the log line, kept
/// IN MEMORY with a hard bound so a recovery storm cannot grow the
/// manager unbounded. The ring keeps the MOST RECENT entries; the
/// log file remains the full history — the snapshot is the
/// `--diagnose` surface, not an archive.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineEntry {
    /// Monotonic seconds since process start (the log prefix's
    /// shared clock origin: app and sink stamps correlate).
    pub elapsed_s: f64,
    pub event: TimelineEvent,
    pub mac: String,
    pub identity: Option<String>,
    pub generation: u64,
    pub attempt: Option<u32>,
    pub delay_s: Option<f64>,
    pub recovery_so_far_s: Option<f64>,
    pub source: TimelineSource,
    pub note: String,
}

/// The bound of the in-memory ring (the diagnose surface). 64
/// entries ≈ one full recovery cycle per device pair with retries —
/// enough for "recent recovery history", small enough to copy in
/// one lock hold.
const SNAPSHOT_BOUND: usize = 64;

#[derive(Debug, Default)]
struct DumpState {
    /// The manager's state-directory mirror path. None = in-memory only
    /// (tests that do not enable the mirror, the sink's own timeline).
    path: Option<std::path::PathBuf>,
    /// Monotonic generation bumped by every event (and by enabling the
    /// mirror) so the writer can coalesce any number of notifications
    /// into one write of the LATEST snapshot.
    requested_gen: u64,
    written_gen: u64,
    stop: bool,
    writer_present: bool,
}

#[derive(Debug)]
struct DumpShared {
    state: Mutex<DumpState>,
    cv: Condvar,
}

impl DumpShared {
    fn new() -> Self {
        Self {
            state: Mutex::new(DumpState::default()),
            cv: Condvar::new(),
        }
    }
}

pub struct RecoveryTimeline {
    devices: Mutex<std::collections::HashMap<String, DeviceTimeline>>,
    /// Shared with the dedicated writer thread so the writer snapshots
    /// the latest history OUTSIDE every lock and no single record() call
    /// ever performs file I/O.
    history: Arc<Mutex<VecDeque<TimelineEntry>>>,
    /// The anchor `record()` timestamps are measured from, set once by
    /// the app bootstrap (or overridden in tests).
    started: Mutex<Option<Instant>>,
    /// Construction-time fallback captured from the process-wide anchor;
    /// used only until/unless `anchor()` is called.
    origin: Instant,
    /// The coalescing writer's shared state + one dedicated thread
    /// spawned once when the mirror is enabled.
    dump: Arc<DumpShared>,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// The wire shape of one history entry on disk (T2): everything
/// human-readable strings; the diagnose side parses leniently.
#[derive(serde::Serialize)]
struct SerdeEntry {
    elapsed_s: f64,
    event: &'static str,
    mac: String,
    identity: Option<String>,
    generation: u64,
    attempt: Option<u32>,
    delay_s: Option<f64>,
    recovery_so_far_s: Option<f64>,
    source: &'static str,
    note: String,
}

impl From<&TimelineEntry> for SerdeEntry {
    fn from(e: &TimelineEntry) -> Self {
        Self {
            elapsed_s: e.elapsed_s,
            event: e.event.as_str(),
            mac: e.mac.clone(),
            identity: e.identity.clone(),
            generation: e.generation,
            attempt: e.attempt,
            delay_s: e.delay_s,
            recovery_so_far_s: e.recovery_so_far_s,
            source: e.source.as_str(),
            note: e.note.clone(),
        }
    }
}

impl Default for RecoveryTimeline {
    fn default() -> Self {
        Self::new()
    }
}

impl RecoveryTimeline {
    pub fn new() -> Self {
        Self {
            devices: Mutex::new(std::collections::HashMap::new()),
            history: Arc::new(Mutex::new(VecDeque::new())),
            started: Mutex::new(None),
            origin: process_anchor(),
            dump: Arc::new(DumpShared::new()),
            writer: Mutex::new(None),
        }
    }

    /// Set the clock anchor for snapshot timestamps (the app calls this
    /// right after construction with the process-wide anchor; before
    /// it, elapsed stamps fall back to the construction-time process
    /// anchor — monotonic, shared, and never the broken `now.elapsed()`).
    pub fn anchor(&self, start: Instant) {
        let mut s = self.started.lock().unwrap_or_else(|e| e.into_inner());
        *s = Some(start);
    }

    /// READ-ONLY recent-history snapshot (T2): the newest-first
    /// entries the diagnose surface reports. Copying happens under
    /// ONE lock hold; the caller gets owned data, never a guard.
    /// Strictly read-only: nothing in this module mutates through
    /// this path.
    pub fn snapshot_recent(&self) -> Vec<TimelineEntry> {
        let h = self.history.lock().unwrap_or_else(|e| e.into_inner());
        h.iter().rev().cloned().collect()
    }

    /// Enable the on-disk diagnose mirror (T2): the newest-first
    /// snapshot is ATOMICALLY written (tmp+rename) by ONE dedicated,
    /// coalescing writer thread. Called ONCE by the app bootstrap with
    /// the state-directory file; best-effort — a diagnostic-IO failure
    /// must NEVER break the recovery path, so write errors are swallowed
    /// by the writer (the in-memory ring and log lines remain the
    /// authoritative record). `record()` itself never does file I/O.
    pub fn set_dump_path(&self, path: std::path::PathBuf) {
        {
            let mut st = self.dump.state.lock().unwrap_or_else(|e| e.into_inner());
            st.path = Some(path);
            st.requested_gen = st.requested_gen.wrapping_add(1);
            self.dump.cv.notify_all();
        }
        self.ensure_writer();
    }

    fn ensure_writer(&self) {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if writer.is_some() {
            return;
        }
        let history = Arc::clone(&self.history);
        let shared = Arc::clone(&self.dump);
        match std::thread::Builder::new()
            .name("recovery-timeline-writer".to_string())
            .spawn(move || writer_loop(history, shared))
        {
            Ok(handle) => {
                {
                    let mut st = self.dump.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.writer_present = true;
                    self.dump.cv.notify_all();
                }
                *writer = Some(handle);
            }
            Err(e) => {
                tracing::warn!(
                    target: "recovery-timeline",
                    "could not spawn recovery-timeline writer: {e}"
                );
            }
        }
    }

    /// Wait until the dedicated writer has persisted the latest snapshot
    /// requested so far. Called at shutdown and by tests that inspect the
    /// mirror immediately after recording. A writer that failed to start
    /// or failed to write never blocks shutdown.
    pub fn flush(&self) {
        let mut st = self.dump.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.writer_present {
            return;
        }
        let target = st.requested_gen;
        while st.writer_present && st.written_gen < target {
            st = self.dump.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn notify_dump_writer(&self) {
        let mut st = self.dump.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.path.is_some() {
            st.requested_gen = st.requested_gen.wrapping_add(1);
            self.dump.cv.notify_all();
        }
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
        let duration_s = {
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
                .map(|t| now.saturating_duration_since(t).as_secs_f64())
                .unwrap_or(-1.0);
            if event == TimelineEvent::DeviceReady || event == TimelineEvent::StreamResumed {
                tl.lost_at = None;
            }
            duration_s
        };
        let elapsed_s = {
            let anchor = self
                .started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unwrap_or(self.origin);
            now.saturating_duration_since(anchor).as_secs_f64()
        };
        // The monotonic stamp: the process start + elapsed, i.e. the
        // system monotonic clock — the same origin the sink's log
        // lines carry, so app and sink events correlate. NO LOCK IS
        // HELD while tracing runs.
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
        // The bounded in-memory copy for the read-only diagnose
        // snapshot (T2). Runs AFTER the log line: the log stays the
        // authoritative record even if the ring push somehow failed.
        // No lock is held after the push; the writer is only notified.
        let entry = TimelineEntry {
            elapsed_s,
            event,
            mac: mac.to_owned(),
            identity: identity.map(str::to_owned),
            generation,
            attempt,
            delay_s,
            recovery_so_far_s: (duration_s >= 0.0).then_some(duration_s),
            source,
            note: note.to_owned(),
        };
        {
            let mut h = self.history.lock().unwrap_or_else(|e| e.into_inner());
            if h.len() == SNAPSHOT_BOUND {
                h.pop_front();
            }
            h.push_back(entry);
        }
        // Coalesced, non-blocking notification to the ONE writer thread.
        // No file I/O happens on this event path.
        self.notify_dump_writer();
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

impl Drop for RecoveryTimeline {
    fn drop(&mut self) {
        // Flush the latest snapshot at shutdown before stopping the
        // writer so no queued event is lost when the manager exits.
        self.flush();
        {
            let mut st = self.dump.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stop = true;
            st.writer_present = false;
            self.dump.cv.notify_all();
        }
        if let Some(handle) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

fn write_snapshot_atomic(path: &std::path::Path, entries: &[TimelineEntry]) {
    let Ok(text) = serde_json::to_string(&entries.iter().map(SerdeEntry::from).collect::<Vec<_>>())
    else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The dedicated writer: wakes on notifications, snapshots the latest
/// in-memory history OUTSIDE all locks, writes atomically, and marks the
/// generation complete. Notifications arriving during a write coalesce
/// into ONE subsequent write of the then-latest snapshot; write order is
/// strictly the single writer's order.
fn writer_loop(history: Arc<Mutex<VecDeque<TimelineEntry>>>, shared: Arc<DumpShared>) {
    loop {
        let (target_gen, path) = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.requested_gen > st.written_gen {
                    if st.path.is_some() {
                        // Even on stop, drain one final pending snapshot so
                        // shutdown never loses the latest event.
                        break (st.requested_gen, st.path.clone());
                    }
                    // No mirror configured: acknowledge the generation so
                    // flush does not spin; enabling a path bumps it again.
                    st.written_gen = st.requested_gen;
                    shared.cv.notify_all();
                    continue;
                }
                if st.stop {
                    return;
                }
                st = shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let entries: Vec<TimelineEntry> = {
            let h = history.lock().unwrap_or_else(|e| e.into_inner());
            h.iter().rev().cloned().collect()
        };
        if let Some(path) = path {
            write_snapshot_atomic(&path, &entries);
        }
        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.written_gen < target_gen {
            st.written_gen = target_gen;
        }
        shared.cv.notify_all();
    }
}

#[cfg(test)]
mod t2_closing_tests {
    //! [T2 closing] The bounded in-memory ring and the diagnose
    //! mirror: snapshot_recent is newest-first and hard-bounded;
    //! set_dump_path makes record() write the mirror atomically —
    //! the file the separate --diagnose process reads.
    use super::*;

    const DEV: &str = "AA:AA:AA:AA:AA:01";

    #[test]
    fn snapshot_is_newest_first_and_bounded() {
        let tl = RecoveryTimeline::new();
        for i in 0..70 {
            tl.record(
                TimelineEvent::ReconnectAttemptStarted,
                DEV,
                None,
                1,
                Some(i),
                Some(0.5),
                TimelineSource::ReconnectWorker,
                "ring fill",
            );
        }
        let snap = tl.snapshot_recent();
        assert_eq!(snap.len(), 64, "the ring is hard-bounded at 64");
        assert_eq!(snap[0].attempt, Some(69), "newest first");
        assert_eq!(snap[63].attempt, Some(6), "the oldest kept is attempt 6");
    }

    #[test]
    fn dump_mirror_writes_the_bounded_snapshot_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asha_recovery_history.json");
        let tl = RecoveryTimeline::new();
        tl.set_dump_path(path.clone());
        tl.record(
            TimelineEvent::DeviceLost,
            DEV,
            Some("aid-L"),
            3,
            None,
            None,
            TimelineSource::Monitor,
            "lost",
        );
        tl.record(
            TimelineEvent::ReconnectAttemptFailed,
            DEV,
            Some("aid-L"),
            3,
            Some(2),
            Some(4.0),
            TimelineSource::ReconnectWorker,
            "reason=connect-refused",
        );
        tl.flush();
        assert!(path.exists(), "the mirror is written on record");
        // Lenient parse on the reader side — the exact shape
        // --diagnose consumes:
        let text = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let arr = v.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        // newest first:
        assert_eq!(arr[0]["event"], "ReconnectAttemptFailed");
        assert_eq!(arr[0]["attempt"], 2);
        assert_eq!(arr[0]["note"], "reason=connect-refused");
        assert_eq!(arr[0]["identity"], "aid-L");
        assert_eq!(arr[1]["event"], "DeviceLost");
        // no stale tmp left behind (atomic replace):
        assert!(!dir.path().join("asha_recovery_history.json.tmp").exists());
    }

    #[test]
    fn concurrent_records_coalesce_to_the_latest_snapshot_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asha_recovery_history.json");
        let tl = Arc::new(RecoveryTimeline::new());
        tl.set_dump_path(path.clone());
        let mut threads = Vec::new();
        for t in 0..8u32 {
            let tl = Arc::clone(&tl);
            threads.push(std::thread::spawn(move || {
                for i in 0..20u32 {
                    tl.record(
                        TimelineEvent::ReconnectAttemptStarted,
                        DEV,
                        None,
                        1,
                        Some(t * 100 + i),
                        Some(0.5),
                        TimelineSource::ReconnectWorker,
                        "concurrent",
                    );
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        tl.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let arr: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(arr.len(), 64, "bounded snapshot");
        let snap = tl.snapshot_recent();
        assert_eq!(arr.len(), snap.len());
        for (disk, mem) in arr.iter().zip(snap.iter()) {
            assert_eq!(disk["attempt"], serde_json::json!(mem.attempt.unwrap()));
            assert_eq!(disk["event"], mem.event.as_str());
        }
        assert!(!dir.path().join("asha_recovery_history.json.tmp").exists());
    }

    #[test]
    fn dump_write_failure_never_blocks_record_or_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        // A directory path cannot be atomically replaced by a file:
        // the writer's write fails, but record() and flush() must stay
        // non-blocking and return.
        let path = dir.path().to_path_buf();
        let tl = RecoveryTimeline::new();
        tl.set_dump_path(path);
        let t0 = Instant::now();
        for i in 0..50 {
            tl.record(
                TimelineEvent::ReconnectAttemptStarted,
                DEV,
                None,
                1,
                Some(i),
                None,
                TimelineSource::ReconnectWorker,
                "fails",
            );
        }
        tl.flush();
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "record/flush must not hang on a failed diagnostic mirror write"
        );
    }

    #[test]
    fn fallback_anchor_uses_a_real_shared_process_clock() {
        let tl = RecoveryTimeline::new();
        tl.record(
            TimelineEvent::ReconnectAttemptStarted,
            DEV,
            None,
            1,
            Some(1),
            None,
            TimelineSource::ReconnectWorker,
            "first",
        );
        let first = tl.snapshot_recent()[0].elapsed_s;
        std::thread::sleep(std::time::Duration::from_millis(30));
        tl.record(
            TimelineEvent::ReconnectAttemptStarted,
            DEV,
            None,
            1,
            Some(2),
            None,
            TimelineSource::ReconnectWorker,
            "second",
        );
        let snap = tl.snapshot_recent();
        let second = snap[0].elapsed_s;
        assert!(
            second >= first + 0.02,
            "fallback timestamps must be measured from a real anchor: first={first}, second={second}"
        );
        // Explicit anchor overrides the fallback and stays monotonic.
        let anchored = RecoveryTimeline::new();
        let origin = Instant::now() - std::time::Duration::from_secs(5);
        anchored.anchor(origin);
        anchored.record(
            TimelineEvent::DeviceLost,
            DEV,
            None,
            1,
            None,
            None,
            TimelineSource::Coordinator,
            "",
        );
        assert!(anchored.snapshot_recent()[0].elapsed_s >= 4.9);
    }

    #[test]
    fn shutdown_flush_persists_the_latest_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asha_recovery_history.json");
        {
            let tl = RecoveryTimeline::new();
            tl.set_dump_path(path.clone());
            for i in 0..40 {
                tl.record(
                    TimelineEvent::ReconnectAttemptFailed,
                    DEV,
                    None,
                    1,
                    Some(i),
                    None,
                    TimelineSource::ReconnectWorker,
                    "before drop",
                );
            }
            // No explicit flush here: Drop must flush the latest snapshot.
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let arr: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(arr.len(), 40);
        assert_eq!(
            arr[0]["attempt"], 39,
            "newest-first latest snapshot persisted"
        );
        assert_eq!(arr[39]["attempt"], 0);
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
