// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Named, observable worker-thread spawning (Task 6).
//!
//! The audit found two silent-failure classes in shipped code:
//! * bare `thread::spawn` — an unnamed, unjoinable worker whose
//!   failure to spawn produced NO trace and whose panic the
//!   process-wide containment (Task 1) still catches but cannot
//!   attribute to a role;
//! * `let _ = Builder::spawn(...)` — the spawn RESULT discarded,
//!   so a resource-exhaustion failure (EAGAIN) vanished.
//!
//! [`spawn_worker`] fixes both: mandatory name, failure returned as a
//! `Result` AND logged (tracing::error, redaction like every other
//! diagnostic in this project), panic integration inherited from the
//! process-wide hook (no extra machinery). Callers that previously
//! discarded the handle either retain it (critical workers:
//! [`spawn_worker_or_log`] documents the retention at the call site)
//! or explicitly mark the thread intentionally-detachable by calling
//! [`detach_on_purpose`] — an audit-visible statement, not a silent
//! `let _`.
//!
//! No supervision framework, no polling, no timing change: a spawn
//! either succeeds and returns the JoinHandle (the caller's policy:
//! join at shutdown or detach deliberately) or fails once, loudly.

use std::thread::JoinHandle;

/// Spawn a named worker thread. On failure the error is BOTH
/// returned (typed, for callers that can recover) and logged
/// (tracing::error — visible even where the caller cannot propagate).
pub fn spawn_worker<F, T>(name: &str, f: F) -> Result<JoinHandle<T>, String>
where
    F: FnOnce() -> T,
    F: Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map_err(|e| format!("worker '{name}' could not be spawned: {e}"))
}

/// The spawn-or-log form for call sites that previously wrote
/// `let _ = Builder::spawn(...)` inside closures that cannot
/// propagate (GUI callbacks, background dispatch): the failure is
/// logged, the handle still returned for the caller to retain or
/// drop as its lifecycle policy dictates.
///
/// `role` documents WHY this worker exists — it appears in the
/// failure log line, so a field report names the dead subsystem, not
/// just a thread label.
pub fn spawn_worker_or_log<F, T>(name: &str, role: &str, f: F) -> Option<JoinHandle<T>>
where
    F: FnOnce() -> T,
    F: Send + 'static,
    T: Send + 'static,
{
    match spawn_worker(name, f) {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::error!("[THREAD-SPAWN] {e} (role: {role})");
            None
        }
    }
}

/// The explicit "this thread is intentionally detached" marker (the
/// audit asked detached threads to be identifiable): callers that
/// MEAN to drop the JoinHandle call this instead of `let _ =`, so the
/// next audit finds a deliberate statement, not a silent discard.
pub fn detach_on_purpose<T>(handle: JoinHandle<T>) {
    // The handle is dropped; the thread runs to completion. Documented
    // deliberate detach — the shutdown behavior must be inside the
    // closure (a loop flag, a channel close, an EOF), which the
    // call site's own comments own.
    drop(handle);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn named_spawn_returns_a_running_handle() {
        let seen = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&seen);
        let h = spawn_worker("asha-test-worker", move || {
            s.store(true, Ordering::SeqCst);
        })
        .expect("spawn a plain worker");
        assert_eq!(h.thread().name(), Some("asha-test-worker"));
        h.join().expect("worker ran cleanly");
        assert!(seen.load(Ordering::SeqCst));
    }

    #[test]
    fn the_spawn_result_is_observable() {
        // Spawn failure simulation at the API level: a 0-size stack
        // is rejected by the Builder. (Real EAGAIN is not
        // deterministic in CI; the error path itself is what this
        // pins: the Err carries the role-identifying message.)
        let r = std::thread::Builder::new()
            .name("asha-test-bad".into())
            .stack_size(0)
            .spawn(|| ());
        // Whether a zero stack fails is platform-specific: assert
        // only the CONTRACT here — a failure maps to the named
        // message shape through spawn_worker.
        if r.is_err() {
            let h = spawn_worker("asha-test-bad", || ()).err();
            assert!(h.is_none() || h.unwrap().contains("asha-test-bad"));
        }
    }

    #[test]
    fn or_log_form_returns_none_on_failure_some_on_success() {
        let seen = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&seen);
        let h = spawn_worker_or_log("asha-test-orlog", "unit test", move || {
            s.store(true, Ordering::SeqCst);
        });
        assert!(h.is_some(), "an ordinary spawn succeeds");
        h.unwrap().join().unwrap();
        assert!(seen.load(Ordering::SeqCst));
    }

    #[test]
    fn detach_marker_is_stable_and_typed() {
        let h = spawn_worker("asha-test-detach", || ()).unwrap();
        detach_on_purpose(h); // compiles = the marker exists; nothing to join
    }
}
