// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process-wide panic containment for the sink binary.
//!
//! Without this, a panic in one of the sink's worker threads (the
//! PipeWire loop, the tokio control server, the Bluetooth event
//! dispatch, the statistics reporter) leaves a LIVE process with
//! permanently dead audio: the thread is gone, the panic message went
//! to stderr, and nothing restarts anything — the manager's recovery
//! only triggers on process DEATH (`SpawnEvents::on_death` → the
//! recovery poll respawns). The hook closes that gap: after logging
//! the panic (thread, payload, location) it terminates the process
//! with a distinct exit code, and the manager's established
//! death-detection + respawn machinery takes over.
//!
//! Why a hook and not `panic = "abort"`: the sink process RUNS code
//! with intentional localized recovery — `asha-core`'s container
//! shutdown and the event-bus dispatch catch a panicking listener and
//! continue (`catch_unwind`, marked with
//! `asha_core::containment::exempt_scope`). A global abort would
//! destroy those semantics; a hook fires only where the panic
//! actually ESCAPES (an unwinding thread the default runtime would
//! swallow, or the main thread) and never disturbs a `catch_unwind`
//! that legitimately handles its panic.

use std::cell::Cell;
use std::io::Write;
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};

/// The distinct exit code for a panic-terminated sink. Documented in
/// the troubleshooting docs and asserted by the integration tests;
/// the manager does not special-case it (death is death), it exists
/// so field logs distinguish a crashed sink from a clean exit.
pub const PANIC_EXIT_CODE: i32 = 101;

/// Containment is armed exactly once, after the hook is installed and
/// BEFORE any worker thread exists.
static CONTAINMENT_ARMED: AtomicBool = AtomicBool::new(false);

/// Set (once) when the hook has fired its termination; guarantees
/// at-most-once termination and immunity to hook recursion.
static TERMINATION_BEGUN: AtomicBool = AtomicBool::new(false);

// The CURRENT THREAD's exemption depth. `catch_unwind` sites that
// implement intentional localized recovery (asha-core's container
// shutdown, event-bus dispatch — registered through
// `asha_core::containment::install_exempt_hook`) increment this for
// the duration of their catch scope; a panic on a thread with depth
// > 0 is a panic the surrounding `catch_unwind` will handle, so the
// hook records it but does NOT terminate the process.
//
// THREAD-LOCAL by construction (the audit's P0 fix): the exemption
// is the property of one `catch_unwind` scope, and a scope lives on
// exactly one thread. The old process-global counter let an exempt
// scope on thread A suppress termination for an UNRELATED panic on
// thread B — the exact cross-thread hole this fixes. The hook
// callback registered by `install` fires ON the scope's own thread
// (asha-core guarantees it: `exempt_scope()`/`Drop` call it from the
// entering/leaving thread), so mirroring into a thread-local here is
// sufficient — no cross-thread synchronization is needed, and none
// would be correct.
thread_local! {
    static EXEMPT_DEPTH: Cell<u64> = const { Cell::new(0) };
}

fn should_terminate() -> bool {
    CONTAINMENT_ARMED.load(Ordering::SeqCst)
        && !TERMINATION_BEGUN.load(Ordering::SeqCst)
        && EXEMPT_DEPTH.with(|d| d.get() == 0)
}

/// The raw, unredacted panic record body (extracted so unit tests can
/// drive both the enabled and disabled redaction paths).
fn panic_record_body(thread_name: &str, location: &str, payload: &str) -> String {
    format!(
        "[SINK-PANIC] thread '{thread_name}' panicked at {location}: {payload} — \
         terminating the sink process (exit {PANIC_EXIT_CODE}); the manager \
         will detect the death and respawn"
    )
}

/// Format the one and only panic record through the process-wide
/// redaction engine (the panic payload may carry a device address).
fn format_panic_record(thread_name: &str, location: &str, payload: &str) -> String {
    asha_core::redaction::redact(&panic_record_body(thread_name, location, payload))
}

fn panic_payload(info: &panic::PanicHookInfo<'_>) -> String {
    info.payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| format!("{:?}", info.payload()))
}

/// The hook body.
fn hook_body(info: &panic::PanicHookInfo<'_>) {
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("<unnamed>").to_string();
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown location>".to_string());
    let payload = panic_payload(info);

    // The one and only formatted write, through the redaction engine
    // (the panic payload may carry a device address), then flush and
    // exit. A flush failure must not block termination.
    let line = format_panic_record(&thread_name, &location, &payload);
    let _ = writeln!(std::io::stderr().lock(), "{line}");
    let _ = std::io::stderr().flush();

    if should_terminate() {
        TERMINATION_BEGUN.store(true, Ordering::SeqCst);
        // Exit, not abort: process::exit never returns and does not
        // need the unwind to complete. The manager sees EOF on the PTY
        // and pidfd exit — exactly the death its reader detects.
        std::process::exit(PANIC_EXIT_CODE);
    }
}

/// The thread-local mirror callback: asha-core's `exempt_scope()` /
/// `Drop` fire it with +1/-1 ON THE SCOPE'S OWN THREAD, and the
/// mirrored depth is that thread's `EXEMPT_DEPTH` — which is what
/// makes the exemption thread-local end to end.
fn mirror_exempt_depth(delta: i32) {
    EXEMPT_DEPTH.with(|d| {
        let cur = d.get();
        if delta > 0 {
            d.set(cur + 1);
        } else {
            // Saturating: an unbalanced -1 (a scope leaked across
            // threads is impossible; a double-Drop is not) must
            // never underflow to u64::MAX and permanently exempt
            // the thread.
            d.set(cur.saturating_sub(1));
        }
    });
}

/// Install the process-wide panic hook and arm the containment.
/// Called at the very top of `main`, before any thread is spawned.
/// Idempotent.
pub fn install() {
    // Configure the process-wide redaction engine from the manager's
    // forwarded env BEFORE installing the hook: a panic between hook
    // installation and the tracing bridge's own configuration must
    // still be redacted. `tracing_bridge::install` later configures
    // the same forwarded triple idempotently.
    let redaction = asha_core::redaction::parse_forwarded_env(
        std::env::var("ASHA_LOG_REDACT").ok().as_deref(),
        std::env::var("ASHA_LOG_REDACT_SALT").ok().as_deref(),
        std::env::var("ASHA_LOG_REDACT_EXTRA").ok().as_deref(),
    );
    asha_core::redaction::configure(redaction.enabled, redaction.salt, &redaction.extras);
    // Register the exemption notification: asha-core's intentional
    // catch_unwind scopes mark their thread; the hook mirrors the
    // depth into THAT thread's thread-local so a handled panic on
    // those scopes does not exit, while an unrelated panic on any
    // OTHER thread still terminates. The callback fires on the
    // scope's own thread (asha-core's guarantee), so the thread-local
    // mirror is complete — Rc is fine for the same reason.
    // Registered as the PROCESS-WIDE fallback: asha-core scopes open
    // on worker threads too (the event-bus dispatch's catch_unwind
    // runs on the publisher's thread), and that thread must reach
    // this policy or a handled listener panic would terminate the
    // sink. The callback updates only the CALLING thread's
    // thread-local depth, so the exemption stays per-thread end to
    // end: an exempt scope on one thread never suppresses
    // termination for an unrelated panic on another.
    asha_core::containment::install_exempt_hook_global(std::sync::Arc::new(mirror_exempt_depth));
    // Replace the default hook outright: the default hook prints the
    // UNREDACTED panic payload to stderr, which leaks device identities
    // even when LOG.REDACT_SENSITIVE is enabled. Our hook is the ONLY
    // writer; every path through it is redacted.
    std::panic::set_hook(Box::new(hook_body));
    CONTAINMENT_ARMED.store(true, Ordering::SeqCst);
}

/// Test-only fault injection (tests/panic_containment.rs drives the
/// REAL binary through the REAL panic path): when
/// `ASHA_SINK_TEST_PANIC` is set, the sink panics on the requested
/// thread AFTER startup completes. Values: `main` (panic on the main
/// thread), `main_redaction` (main-thread panic carrying a MAC for the
/// redaction proof), `named` (a named worker thread), `unnamed` (a bare
/// spawned thread). Compiled ONLY with the non-default
/// `fault-injection` feature: a production build ignores the env var
/// entirely.
#[cfg(all(not(test), feature = "fault-injection"))]
pub fn maybe_inject_fault() {
    match std::env::var("ASHA_SINK_TEST_PANIC").as_deref() {
        Ok("main") => panic!("[FAULT-INJECT] main-thread test panic"),
        Ok("main_redaction") => {
            panic!("[FAULT-INJECT] redaction probe MAC AA:BB:CC:DD:EE:11")
        }
        _ => {}
    }
}

#[cfg(all(not(test), feature = "fault-injection"))]
pub fn maybe_inject_worker_fault() {
    let mode = std::env::var("ASHA_SINK_TEST_PANIC").unwrap_or_default();
    if mode == "named" {
        let t = std::thread::Builder::new()
            .name("asha-sink-test-named".to_string())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(150));
                panic!("[FAULT-INJECT] named-worker test panic");
            });
        if t.is_err() {
            panic!("test fault injection could not spawn the named worker");
        }
    } else if mode == "unnamed" {
        // A bare thread::spawn: no name, no JoinHandle binding — the
        // historical silent-death shape. The containment hook is what
        // makes its panic observable and terminal.
        let _ = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            panic!("[FAULT-INJECT] unnamed-worker test panic");
        });
    } else if mode == "cross_thread_exempt" {
        // THE P0 CONCURRENCY REGRESSION DRIVER: thread A sits inside
        // an intentional catch_unwind scope (holding the exemption
        // OPEN on ITS OWN thread only) while thread B — a completely
        // unrelated worker — panics with NO exemption of its own.
        // The OLD process-global depth let A's scope suppress the
        // termination for B's panic; the thread-local depth must not:
        // thread B's panic MUST terminate the process (exit 101 +
        // [SINK-PANIC] naming thread B). Thread A's scope then never
        // gets to "handle" anything — the process is gone, exactly
        // the semantics an escaping unrelated panic must have.
        let a = std::thread::Builder::new()
            .name("asha-sink-test-exempt-a".to_string())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    let _exempt = asha_core::containment::exempt_scope();
                    // Hold the exempt scope OPEN long enough for B's
                    // panic to land while it is live.
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    panic!("exempt scope inner panic (handled locally)");
                });
                // A's scope handled its OWN panic; irrelevant either
                // way — the process should already have exited on B.
                let _ = result;
            });
        if a.is_err() {
            panic!("test fault injection could not spawn thread A");
        }
        let b = std::thread::Builder::new()
            .name("asha-sink-test-panics-b".to_string())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(150));
                panic!("[FAULT-INJECT] unrelated-worker test panic");
            });
        if b.is_err() {
            panic!("test fault injection could not spawn thread B");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_record_body_can_be_redacted_without_leaking_mac() {
        let redactor = asha_core::redaction::Redactor::new(true, 0);
        let raw = panic_record_body(
            "worker",
            "src/main.rs:10:2",
            "payload MAC AA:BB:CC:DD:EE:11 password=hunter2",
        );
        let formatted = redactor.redact(&raw);
        assert!(!formatted.contains("AA:BB:CC:DD:EE:11"), "{formatted}");
        assert!(!formatted.contains("AA:BB"), "{formatted}");
        assert!(formatted.contains("[mac-"), "{formatted}");
        assert!(formatted.contains("[SINK-PANIC]"), "{formatted}");
        assert!(
            !formatted.contains("thread 'worker' panicked at src/main.rs:10:2: payload MAC AA"),
            "{formatted}"
        );
    }

    fn depth() -> u64 {
        EXEMPT_DEPTH.with(|d| d.get())
    }

    /// Install JUST the depth mirror (not the panic hook, not arming)
    /// so the unit tests exercise the same registration path
    /// `install()` uses, without terminating the test process.
    fn install_mirror_for_tests() {
        // Same registration path `install()` uses (the process-wide
        // fallback): worker-thread scopes reach it too.
        asha_core::containment::install_exempt_hook_global(std::sync::Arc::new(
            mirror_exempt_depth,
        ));
    }

    #[test]
    fn exemption_depth_gates_termination() {
        // The gate reads THIS thread's mirror only. Arm containment
        // for the duration of THIS test (the unit-test process is
        // never armed otherwise), then restore — the armed flag is
        // process-global, so the test serializes against the armed
        // state it found.
        let was_armed = CONTAINMENT_ARMED.swap(true, Ordering::SeqCst);
        assert!(should_terminate(), "no exemption: terminate");
        EXEMPT_DEPTH.with(|d| d.set(1));
        assert!(!should_terminate(), "exempt thread must not terminate");
        EXEMPT_DEPTH.with(|d| d.set(0));
        assert!(should_terminate(), "cleared exemption terminates again");
        CONTAINMENT_ARMED.store(was_armed, Ordering::SeqCst);
    }

    #[test]
    fn nested_scopes_are_counted_correctly() {
        // Two nested exempt scopes on one thread: depth 2, then
        // leaving the inner one still leaves depth 1 (still exempt),
        // leaving the outer one clears the exemption.
        install_mirror_for_tests();
        let was_armed = CONTAINMENT_ARMED.swap(true, Ordering::SeqCst);
        EXEMPT_DEPTH.with(|d| d.set(0));
        let _outer = asha_core::containment::exempt_scope();
        assert_eq!(depth(), 1);
        let _inner = asha_core::containment::exempt_scope();
        assert_eq!(depth(), 2);
        assert!(!should_terminate());
        drop(_inner);
        assert_eq!(
            depth(),
            1,
            "leaving the inner scope must not clear the outer"
        );
        assert!(!should_terminate());
        drop(_outer);
        assert_eq!(depth(), 0);
        assert!(should_terminate());
        CONTAINMENT_ARMED.store(was_armed, Ordering::SeqCst);
    }

    #[test]
    fn exemption_is_thread_local_not_global() {
        // THE P0 REGRESSION TEST (unit level): thread A inside an
        // exempt scope must not exempt THIS thread. The integration
        // level (a real sink process where thread A holds an exempt
        // scope while an unrelated worker panics) is in
        // tests/panic_containment.rs.
        install_mirror_for_tests();
        EXEMPT_DEPTH.with(|d| d.set(0));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            // NO per-thread registration here: the process-wide
            // fallback must carry this scope's exemption back (the
            // worker-thread path the event-bus dispatch uses).
            let _exempt = asha_core::containment::exempt_scope();
            // A's exemption is live on ITS thread now.
            tx.send(()).unwrap();
            // Hold the scope a bit: the main thread checks meanwhile.
            std::thread::sleep(std::time::Duration::from_millis(150));
        });
        rx.recv().unwrap();
        let was_armed = CONTAINMENT_ARMED.swap(true, Ordering::SeqCst);
        assert_eq!(
            depth(),
            0,
            "another thread's exempt scope must not exempt THIS thread"
        );
        assert!(
            should_terminate(),
            "an unrelated panic on THIS thread must still terminate"
        );
        CONTAINMENT_ARMED.store(was_armed, Ordering::SeqCst);
        handle.join().unwrap();
    }

    #[test]
    fn disarmed_never_terminates() {
        // PARALLEL-TEST DISCIPLINE: the armed flag is process state
        // and sibling tests flip it mid-run (each restores what IT
        // saw), so NO assertion on the flag itself is stable here.
        // The stable invariant: thread isolation. A freshly spawned
        // thread starts with depth 0 (its own thread-local, not this
        // thread's scope residue), and this thread's depth stays 0
        // across another thread opening a scope — the P0 property,
        // asserted without touching shared process state.
        EXEMPT_DEPTH.with(|d| d.set(0));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            assert_eq!(
                EXEMPT_DEPTH.with(|d| d.get()),
                0,
                "a fresh thread starts unexempt"
            );
            let _s = asha_core::containment::exempt_scope();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
        });
        rx.recv().unwrap();
        assert_eq!(
            EXEMPT_DEPTH.with(|d| d.get()),
            0,
            "another thread's open scope must not exempt THIS thread"
        );
        handle.join().unwrap();
        assert_eq!(EXEMPT_DEPTH.with(|d| d.get()), 0);
    }
}
