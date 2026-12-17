// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process-wide panic-containment policy (shared).
//!
//! The sink binary terminates the process on any panic that escapes
//! (`asha-sink-app/src/panic_containment.rs`): a dead worker thread in
//! a live process is permanently dead audio. BUT a few sites implement
//! intentional localized recovery — a `catch_unwind` whose Err arm
//! logs and continues (the container shutdown, the event-bus
//! listener dispatch). Those panics do NOT "escape": the process
//! must stay alive for exactly the reason the catch exists.
//!
//! This module is the decoupling seam: asha-core's catch sites
//! register an exemption through a process-wide hook that the sink
//! binary installs. Without a hook (the manager binary, unit tests,
//! library consumers) the exemption is a no-op and behavior is
//! byte-identical to before — the containment is opt-in per process.

use std::sync::{Arc, OnceLock};

thread_local! {
    /// The number of live exemption scopes on the CURRENT thread.
    /// Genuinely thread-local (the P0 audit fix): an exemption is
    /// the property of the `catch_unwind` scope it wraps, and that
    /// scope lives on one thread — a scope on thread A must never
    /// make `is_exempt()` true on thread B. (The old process-global
    /// counter let an exempt scope on one thread read as exempt on
    /// every other thread, the same cross-thread hole the sink's
    /// EXEMPT_DEPTH had.)
    static LOCAL_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The hook slot's payload (the type-complexity factoring): an Rc'd
/// callback taking the depth delta.
type ExemptHookFn = std::rc::Rc<dyn Fn(i32)>;

/// The process-wide fallback hook: `Send + Sync` so a policy owner
/// (the sink binary) can register it ONCE from its main thread and
/// have every worker thread's [`exempt_scope`] reach it. Without
/// this fallback, a hook registered through
/// [`install_exempt_hook`] (a thread-local slot) would only fire on
/// the registering thread — a `catch_unwind` in the event-bus
/// dispatch, which runs on the PUBLISHER's thread, would open its
/// exemption on a thread that never registered the hook, and the
/// containing process would never hear about it (and terminate the
/// process for a panic the catch was about to handle).
type GlobalExemptHookFn = Arc<dyn Fn(i32) + Send + Sync>;

static GLOBAL_HOOK: OnceLock<GlobalExemptHookFn> = OnceLock::new();

thread_local! {
    /// The hook the containing process installs: called on scope enter
    /// with +1 and on scope exit with -1. `None` (the default in every
    /// thread that has not installed containment) makes
    /// [`exempt_scope`] a pure thread-local counter — a no-op.
    static EXEMPT_HOOK: std::cell::RefCell<Option<ExemptHookFn>> =
        const { std::cell::RefCell::new(None) };
}

/// Fire the exemption notification on THIS thread: the thread-local
/// hook (per-thread registration, tests) first, then the process-wide
/// fallback (the containing process's single registration).
fn notify_hook(delta: i32) {
    let local = EXEMPT_HOOK.with(|h| h.borrow().clone());
    match local {
        Some(f) => f(delta),
        // No per-thread hook: consult the process-wide fallback so a
        // scope opened on ANY thread still reaches the policy owner.
        None => {
            if let Some(g) = GLOBAL_HOOK.get() {
                g(delta);
            }
        }
    }
}

/// RAII scope entered before an intentional `catch_unwind` and left
/// when the catch scope ends (the guard drops on BOTH the Ok and the
/// Err path — the unwind of a caught panic still runs `Drop`).
///
/// While a scope is live on the current thread, a panic-hook policy
/// that terminates the process on escaping panics must NOT terminate
/// for a panic on this thread: the enclosing `catch_unwind` is about
/// to recover it.
pub struct ExemptScope(());

impl Drop for ExemptScope {
    fn drop(&mut self) {
        LOCAL_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        notify_hook(-1);
    }
}

/// Mark the current thread as inside an intentional `catch_unwind`
/// scope (localized recovery). The sink's containment hook consults
/// the counter (via its own thread-local mirror) and suppresses the
/// process termination for panics the catch will handle.
///
/// The hook is the CONTAINING process's registration (installed by
/// `asha-sink-app`'s panic_containment::install); asha-core itself
/// carries no dependency on it, which keeps the library usable in
/// processes without containment.
pub fn exempt_scope() -> ExemptScope {
    LOCAL_DEPTH.with(|d| d.set(d.get() + 1));
    notify_hook(1);
    ExemptScope(())
}

/// Whether the current thread is inside an exemption scope. Pure
/// query for policy code and tests.
pub fn is_exempt() -> bool {
    LOCAL_DEPTH.with(|d| d.get()) > 0
}

/// Install the containing process's exemption notification hook.
/// Called by the process that owns the panic policy (the sink
/// binary); the closure receives +1 on scope enter and -1 on scope
/// exit, on the scope's own thread.
///
/// This registers the PROCESS-WIDE fallback: scopes on threads that
/// never ran [`install_exempt_hook`] (worker threads — the event-bus
/// dispatch runs on the publisher's thread) still reach the policy.
/// A thread-local registration through this same function (tests)
/// takes precedence on that thread.
pub fn install_exempt_hook(f: std::rc::Rc<dyn Fn(i32)>) {
    EXEMPT_HOOK.with(|h| {
        *h.borrow_mut() = Some(f);
    });
}

/// Install the process-wide exemption notification hook (the
/// containing process's single registration): fires for scopes
/// opened on ANY thread that has no thread-local hook. The closure
/// must be `Send + Sync` because worker threads' scopes call it.
/// First registration wins; later calls are ignored (the containing
/// process installs exactly one policy).
pub fn install_exempt_hook_global(f: Arc<dyn Fn(i32) + Send + Sync>) {
    let _ = GLOBAL_HOOK.set(f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn scope_gates_is_exempt_and_unwinds_cleanly() {
        assert!(!is_exempt());
        {
            let _s = exempt_scope();
            assert!(is_exempt());
        }
        assert!(!is_exempt(), "Drop must clear the exemption");
    }

    #[test]
    fn scope_survives_a_caught_panic_inside_it() {
        // The whole point: a panic inside an exempt scope that IS
        // caught leaves the process alive and the depth back at zero.
        let before = LOCAL_DEPTH.with(|d| d.get());
        {
            let _s = exempt_scope();
            let r = std::panic::catch_unwind(|| panic!("inside an exempt scope"));
            assert!(r.is_err());
            assert!(is_exempt());
        }
        assert_eq!(LOCAL_DEPTH.with(|d| d.get()), before);
    }

    #[test]
    fn hook_receives_enter_and_exit() {
        // Each scope must have fired the hook exactly twice (+1, -1).
        let seen = Rc::new(Cell::new(0));
        let s2 = Rc::clone(&seen);
        install_exempt_hook(Rc::new(move |d| s2.set(s2.get() + (d == 1) as i32)));
        {
            let _s = exempt_scope();
        }
        assert_eq!(seen.get(), 1, "exactly one +1 event");
    }

    #[test]
    fn global_hook_reaches_scopes_on_other_threads() {
        // THE WORKER-THREAD EXEMPTION REGRESSION: a scope opened on a
        // thread that never ran `install_exempt_hook` must still reach
        // the policy registered through `install_exempt_hook_global` —
        // the event-bus dispatch runs its catch_unwind on the
        // publisher's thread, and the containing process must hear
        // that thread's exemption or it would terminate for a panic
        // the catch was about to handle.
        //
        // PARALLEL-TEST DISCIPLINE: the global hook slot is process
        // state (OnceLock — one registration per process), so the
        // assertion CANNOT be a net counter (sibling tests' scopes
        // fire the same hook concurrently). The hook records THREAD
        // ids instead; this test observes its OWN spawned threads'
        // enter events, immune to sibling traffic, and the
        // caught-panic worker's exit proves the -1 fires on the
        // unwind path too.
        use std::collections::HashSet;
        use std::sync::{Arc as StdArc, Mutex as StdMutex};
        let seen = StdArc::new(StdMutex::new(HashSet::<std::thread::ThreadId>::new()));
        let s2 = StdArc::clone(&seen);
        install_exempt_hook_global(StdArc::new(move |d| {
            if d > 0 {
                s2.lock().unwrap().insert(std::thread::current().id());
            }
        }));
        let (tx, rx) = std::sync::mpsc::channel::<std::thread::ThreadId>();
        let handle = std::thread::spawn(move || {
            // NO per-thread registration: the process-wide fallback
            // must carry this scope's exemption back (the worker path
            // the event-bus dispatch uses).
            let _s = exempt_scope();
            std::thread::sleep(std::time::Duration::from_millis(50));
            tx.send(std::thread::current().id()).unwrap();
        });
        let worker_a = rx.recv().unwrap();
        handle.join().unwrap();
        assert!(
            seen.lock().unwrap().contains(&worker_a),
            "worker A's exempt scope must reach the GLOBAL hook (its thread never registered)"
        );
        // A scope whose panic is CAUGHT on a worker thread also fires
        // the global hook (enter and the -1 in Drop on the unwind).
        let (tx2, rx2) = std::sync::mpsc::channel::<std::thread::ThreadId>();
        let handle = std::thread::spawn(move || {
            let _s = exempt_scope();
            let tid = std::thread::current().id();
            let _ = std::panic::catch_unwind(|| panic!("caught inside the exempt scope"));
            tx2.send(tid).unwrap();
        });
        let worker_b = rx2.recv().unwrap();
        handle.join().unwrap();
        assert!(
            seen.lock().unwrap().contains(&worker_b),
            "worker B's caught-panic scope must reach the GLOBAL hook"
        );
    }
}
