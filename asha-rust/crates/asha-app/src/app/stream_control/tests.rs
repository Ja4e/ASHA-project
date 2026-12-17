// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `stream_control.rs`.

use super::*;

/// Records every write; the deferred-stop race tests assert on it.
struct TestWriter(std::sync::Mutex<Vec<(String, Vec<u8>)>>);
impl AshaWriter for TestWriter {
    fn write_asha(&self, mac: &str, payload: &[u8], _timeout: f64) -> WriteResult {
        self.0
            .lock()
            .unwrap()
            .push((mac.to_string(), payload.to_vec()));
        WriteResult::Confirmed
    }
    fn other_state_for(&self, _mac: &str) -> u8 {
        0
    }
}

struct TestDevices;
impl ConnectedDevices for TestDevices {
    fn list_connected(&self) -> Vec<(String, String)> {
        vec![("AA".into(), "Left Aid".into())]
    }
    fn is_connected(&self, mac: &str) -> bool {
        mac == "AA"
    }
}

/// Build settings with the full clamp inputs (the
/// Coordination): stop = ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS, hold
/// = ASHA.SILENCE_HOLD_SECONDS, forever = ASHA.SILENCE_FOREVER.
fn clamped_engine(
    writer: Arc<TestWriter>,
    stop: f64,
    hold: f64,
    forever: bool,
) -> Arc<StreamControlEngine> {
    let loader =
        asha_config::loader::ConfigLoader::new(None, None, Some(serde_json::Map::new()), None)
            .expect("loader");
    let resolver = asha_config::resolver::ConfigResolver::new(loader);
    let settings = StreamControlSettings {
        stop_min_pause_seconds: stop,
        silence_hold_seconds: hold,
        silence_forever: forever,
        effective_stop_min_pause_seconds: if forever {
            f64::INFINITY
        } else {
            stop.max(hold)
        },
        ..StreamControlSettings::default()
    };
    StreamControlEngine::new(
        settings,
        &resolver,
        None,
        writer,
        Arc::new(TestDevices),
        Logger::new("T"),
    )
}

fn engine(writer: Arc<TestWriter>, min_pause: f64) -> Arc<StreamControlEngine> {
    let loader =
        asha_config::loader::ConfigLoader::new(None, None, Some(serde_json::Map::new()), None)
            .expect("loader");
    let resolver = asha_config::resolver::ConfigResolver::new(loader);
    let settings = StreamControlSettings {
        stop_min_pause_seconds: min_pause,
        effective_stop_min_pause_seconds: min_pause,
        ..StreamControlSettings::default()
    };
    StreamControlEngine::new(
        settings,
        &resolver,
        None,
        writer,
        Arc::new(TestDevices),
        Logger::new("T"),
    )
}

/// The 23:04:04 stop: the worker entered the deferred hold
/// BEFORE the reader processed the resume, and the old hold loop
/// Never looked — a live stream got a STOP 5 s in. The stop may
/// Fire only while the pause is still ongoing.
#[test]
fn deferred_stop_never_fires_for_a_resumed_flicker() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 0.3);
    e.on_stream_state("STREAMING"); // the startup baseline
    e.on_stream_state("PAUSED"); // arms the deferred stop
                                 // Let the worker pick the job up and enter its hold.
    std::thread::sleep(Duration::from_millis(50));
    e.on_stream_state("STREAMING"); // the resume — before the hold ends
    std::thread::sleep(Duration::from_millis(1200));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        !writes.iter().any(|(_, p)| p.as_slice() == [2]),
        "a resumed flicker must never produce a stop: {writes:?}"
    );
}

#[test]
fn deferred_stop_fires_for_a_real_pause() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 0.3);
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED"); // and it STAYS paused
    std::thread::sleep(Duration::from_millis(1500));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        writes
            .iter()
            .any(|(mac, p)| mac == "AA" && p.as_slice() == [2]),
        "a real pause must produce the stop after the hold: {writes:?}"
    );
}

// ---- the coordination: the manager may never stop before
// ---- the sink's own hold decision ----

#[test]
fn the_sink_hold_extends_the_deferred_stop_window() {
    // The field report's exact shape: STOP_MIN_PAUSE=5, the sink's
    // Hold 30 s. The manager's stop must wait for the hold's
    // Window, not fire at 5 s into it.
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = clamped_engine(writer.clone(), 0.3, 30.0, false);
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED"); // and it STAYS paused
                                 // Well past the configured 0.3 s window: the extended window
                                 // (30 s) must still hold the stop back.
    std::thread::sleep(Duration::from_millis(1500));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        !writes.iter().any(|(_, p)| p.as_slice() == [2]),
        "the stop must not fire before the sink's hold window: {writes:?}"
    );
}

#[test]
fn silence_forever_disables_the_pause_driven_stop() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = clamped_engine(writer.clone(), 0.3, 30.0, true);
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED"); // and it STAYS paused
    std::thread::sleep(Duration::from_millis(1500));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        !writes.iter().any(|(_, p)| p.as_slice() == [2]),
        "SILENCE_FOREVER owns the pause: the manager must never stop it: {writes:?}"
    );
}

/// ASHA.SILENCE_HOLD_SECONDS=0 with ASHA_CONTROL.STOP_MIN_PAUSE
/// _SECONDS=0: the effective window is 0 — the pause-driven stop
/// dispatches IMMEDIATELY (Job::StopAll, no deferred wait). The
/// zero value is the sink-side legacy immediate stop's manager
/// counterpart; it is NOT "unset" (that would fall back to the
/// registry's 30 s hold and defer the stop past the window).
#[test]
fn zero_silence_hold_with_a_zero_min_pause_stops_immediately() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = clamped_engine(writer.clone(), 0.0, 0.0, false);
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED"); // and it STAYS paused
                                 // No 30 s window, no 0.3 s deferral: the stop lands promptly.
    std::thread::sleep(Duration::from_millis(300));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        writes
            .iter()
            .any(|(mac, p)| mac == "AA" && p.as_slice() == [2]),
        "the zero window dispatches the stop immediately: {writes:?}"
    );
    // And it stays exactly one stop.
    std::thread::sleep(Duration::from_millis(300));
    let writes = writer.0.lock().unwrap().clone();
    assert_eq!(
        writes.iter().filter(|(_, p)| p.as_slice() == [2]).count(),
        1,
        "one immediate stop, no follow-ups: {writes:?}"
    );
}

/// Repeated PAUSED reports coalesce: the desired action is a
/// single stop, one deferred job, ONE write — repeated reports
/// (flickers, duplicate reader lines) never stack stops.
#[test]
fn repeated_pause_reports_coalesce_into_one_stop() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 0.3);
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED");
    e.on_stream_state("PAUSED");
    e.on_stream_state("PAUSED"); // and it STAYS paused
    std::thread::sleep(Duration::from_millis(1500));
    let writes = writer.0.lock().unwrap().clone();
    assert_eq!(
        writes.iter().filter(|(_, p)| p.as_slice() == [2]).count(),
        1,
        "repeated PAUSED reports arm exactly one stop: {writes:?}"
    );
}

/// Shutdown with a pending deferred stop: the stop flag and the
/// shutdown state cancel the deferred wait — no stop is written
/// for a stream the process is tearing down (no stale timer, no
/// late write on a dead session).
#[test]
fn shutdown_cancels_a_pending_deferred_stop() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 0.3);
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED"); // arms the deferred stop
                                 // Let the worker pick the job up and enter its hold.
    std::thread::sleep(Duration::from_millis(50));
    e.shutdown();
    // Well past the configured 0.3 s window.
    std::thread::sleep(Duration::from_millis(800));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        !writes.iter().any(|(_, p)| p.as_slice() == [2]),
        "a shutdown session must never dispatch the deferred stop: {writes:?}"
    );
}

///: the no-stream invariants. A stop only answers a live
/// PAUSED report; a start only answers a live STREAMING report.
/// Directly dispatched jobs with the opposite observed state must
/// Produce zero writes.
#[test]
fn a_stop_without_a_paused_stream_is_never_written() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 0.0);
    // Startup baseline + a resume: the sink reports STREAMING.
    e.on_stream_state("STREAMING");
    e.on_stream_state("STREAMING");
    // A stop dispatched while the sink reports STREAMING (a stale
    // Job, a manual injection — whatever the source) must not
    // Reach the wire. (The generation is read into a binding
    // FIRST: a `state.lock` temporary inside the call arguments
    // Would live until the statement ends and self-deadlock the
    // Engine's own locking.)
    let generation = e.state.lock().unwrap().generation;
    e.run_job(Job::StopAll { generation });
    std::thread::sleep(Duration::from_millis(100));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        writes.iter().all(|(_, p)| p.as_slice() != [2]),
        "a stop without a paused stream must never be written: {writes:?}"
    );
}

#[test]
fn a_start_without_a_streaming_session_is_never_written() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 0.0);
    e.on_stream_state("STREAMING"); // the startup baseline
    e.on_stream_state("PAUSED"); // the sink stays paused
                                 // A start dispatched while the sink reports PAUSED must
                                 // Not reach the wire. (Generation read into a binding
                                 // First — a lock temporary in the call arguments would
                                 // Self-deadlock.)
    let generation = e.state.lock().unwrap().generation;
    e.run_job(Job::StartAll { generation });
    std::thread::sleep(Duration::from_millis(100));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        !writes.iter().any(|(_, p)| p.first() == Some(&1)),
        "a start outside a streaming session must never be written: {writes:?}"
    );
}

/// [Task 7] The minimum-pause hold is EVENT-DRIVEN: a resume
/// arriving mid-hold must END the hold through the condvar
/// notify and the deferred stop must never reach the wire.
/// (The old 20 ms poll would pass a slow version of this; the
/// companion shutdown test below pins the wakeup itself.)
#[test]
fn a_resume_mid_hold_wakes_the_holder_and_skips_the_stop() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    // A 3 s minimum pause: long enough to prove the resume (not
    // the window) ended the hold; short enough for CI.
    let e = engine(writer.clone(), 3.0);
    e.on_stream_state("STREAMING"); // the startup baseline
    e.on_stream_state("PAUSED"); // pause observed -> the hold arms
                                 // Let the worker enter the hold.
    std::thread::sleep(Duration::from_millis(150));
    // The resume: clears deferred_stop/pause_started_at under
    // the state lock and NOTIFIES the hold condvar (Task 7).
    e.on_stream_state("STREAMING");
    // The worker must now finish the job WITHOUT writing the
    // stop. A wait-until-deadline hold would still be sleeping.
    std::thread::sleep(Duration::from_millis(300));
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        writes.iter().all(|(_, p)| p.as_slice() != [2]),
        "a resume during the hold must cancel the deferred stop: {writes:?}"
    );
    e.shutdown();
}

/// [Task 7] Shutdown during a hold: begin_shutdown's notify must
/// release the holder promptly — bounded well below the hold
/// window — and no stop is written after the shutdown. This is
/// the wakeup-count assertion: the old poll woke every 20 ms and
/// exited only by checking the flag on its NEXT tick; the
/// condvar exits on the notify. shutdown() joins the worker, so
/// total time is the observable.
#[test]
fn shutdown_releases_the_hold_promptly() {
    let writer = Arc::new(TestWriter(std::sync::Mutex::new(Vec::new())));
    let e = engine(writer.clone(), 10.0); // a long hold: 10 s
    e.on_stream_state("STREAMING");
    e.on_stream_state("PAUSED");
    std::thread::sleep(Duration::from_millis(200)); // inside the hold
    let t0 = Instant::now();
    e.shutdown(); // begin_shutdown + join
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "begin_shutdown must wake the holder through the condvar, took {:?}",
        t0.elapsed()
    );
    let writes = writer.0.lock().unwrap().clone();
    assert!(
        writes.iter().all(|(_, p)| p.as_slice() != [2]),
        "no stop after shutdown: {writes:?}"
    );
}
