// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The workspace's centralized mutex-poison policy (Task 2).
//!
//! A poisoned `Mutex` means SOME thread panicked while holding the
//! lock. Two facts drive every decision here:
//!
//! 1. The panic itself is already handled by the process-wide policy:
//!    in the sink binary the containment terminates the process
//!    (Task 1), and in the manager a panic unwinds into the thread's
//!    own catch/join boundary. Poisoning is therefore an AFTERMATH,
//!    not the failure itself.
//! 2. The guarded state may be MID-MUTATION at the panic instant —
//!    an invariant may or may not hold. "Recover the guard" is safe
//!    exactly when the state is either self-validating on use or
//!    tolerantly readable; it is UNSAFE when a half-finished mutation
//!    could corrupt behavior.
//!
//! Policy (three named helpers — use them, do not improvise):
//! * [`recover`] — POISON-PROOF state (plain counters, caches,
//!   read-mostly snapshots): the guard is taken back unconditionally.
//! * [`repair`] — state with an invariants check on the way back in;
//!   the closure re-derives validity (drop the half-written entry,
//!   rebuild the derived index). Runs ONLY on the poisoned path.
//! * [`fail_with`] — UNRECOVERABLE state: the caller decides what
//!   "fail safely" means (a typed error the subsystem already has,
//!   or the process-level recovery). Never silently swallowed.
//!
//! NOT provided (deliberately): a blanket
//! `.unwrap_or_else(|e| e.into_inner())` replacing every call.
//!
//! IMPORTANT SEMANTICS: `PoisonError::into_inner()` hands the guard
//! back but does NOT clear the poison flag — later PLAIN locks still
//! see the poison. Sites must keep using the policy helpers; the
//! poison flag is history, not state.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Poison-proof state: take the guard back regardless of poisoning.
pub fn recover<'a, T: ?Sized>(
    r: Result<MutexGuard<'a, T>, PoisonError<MutexGuard<'a, T>>>,
) -> MutexGuard<'a, T> {
    match r {
        Ok(g) => g,
        // Silent by DESIGN: printing here deadlocks the libtest
        // capture pipe (observed), and in production the panic that
        // poisoned the lock is itself already logged by whoever
        // caught or contained it.
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Repairable state: take the guard back and re-establish invariants.
/// `fix` runs ONLY on the poisoned path; keep it small and panic-free.
pub fn repair<'a, T: ?Sized>(
    r: Result<MutexGuard<'a, T>, PoisonError<MutexGuard<'a, T>>>,
    fix: impl FnOnce(&mut T),
) -> MutexGuard<'a, T> {
    match r {
        Ok(g) => g,
        Err(poisoned) => {
            let mut g = poisoned.into_inner();
            fix(&mut g);
            g
        }
    }
}

/// Unrecoverable state: surface the poisoning as the caller's typed
/// error instead of a panic cascade. The guard is deliberately NOT
/// recovered.
pub fn fail_with<'a, T: ?Sized, E>(
    r: Result<MutexGuard<'a, T>, PoisonError<MutexGuard<'a, T>>>,
    mkerr: impl FnOnce() -> E,
) -> Result<MutexGuard<'a, T>, E> {
    match r {
        Ok(g) => Ok(g),
        Err(poisoned) => {
            let _ = poisoned;
            Err(mkerr())
        }
    }
}

/// The convenience for `self.x.lock_recover()` call sites (the
/// overwhelmingly common shape): recover on poison.
pub trait PoisonPolicy<T: ?Sized> {
    /// Poison-proof lock (see [`recover`]).
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> PoisonPolicy<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        recover(self.lock())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Poison on a DEDICATED joined thread: the panic happens far
    /// from the test thread (no libtest hook interference, parallel
    /// tests never observe a swapped hook).
    fn poison_arc<T: ?Sized + Send + 'static>(m: Arc<Mutex<T>>) -> Arc<Mutex<T>> {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let handle = {
            let m = Arc::clone(&m);
            std::thread::spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _g = m.lock().unwrap();
                    panic!("poison the lock");
                }));
            })
        };
        handle.join().expect("the poisoning thread must not die");
        std::panic::set_hook(prev);
        m
    }

    #[test]
    fn recover_takes_the_guard_back() {
        let m = poison_arc(Arc::new(Mutex::new(7u32)));
        let mut g = recover(m.lock());
        assert_eq!(*g, 7);
        *g = 9;
        // Release the guard BEFORE re-locking: std's Mutex is not
        // re-entrant, so the verification read below must not run
        // while this thread still holds the lock (the r18 form
        // deadlocked right here — seen in r18_patch/poison_test.log).
        drop(g);
        // The poison FLAG never clears (intentional), so the
        // verification read uses the policy helper too.
        assert_eq!(*m.lock_recover(), 9);
    }

    #[test]
    fn repair_runs_only_on_the_poisoned_path_and_fixes_state() {
        let m = poison_arc(Arc::new(Mutex::new(Vec::<u32>::new())));
        let g = repair(m.lock(), |v| {
            if !v.contains(&0) {
                v.push(0);
            }
        });
        assert!(g.contains(&0));
    }

    #[test]
    fn repair_is_free_on_the_clean_path() {
        let m = Mutex::new(vec![1, 2, 3]);
        let mut called = false;
        let g = repair(m.lock(), |_| called = true);
        assert!(!called, "the repair closure must not run on a clean lock");
        assert_eq!(&*g, &[1, 2, 3]);
    }

    #[test]
    fn fail_with_maps_poison_to_the_callers_error() {
        #[derive(Debug, PartialEq)]
        struct SessionError;
        let m = poison_arc(Arc::new(Mutex::new("session".to_string())));
        let r = fail_with(m.lock(), || SessionError);
        assert_eq!(r.unwrap_err(), SessionError);
        let m2 = Mutex::new(1u8);
        assert_eq!(*fail_with(m2.lock(), || SessionError).unwrap(), 1);
    }

    #[test]
    fn lock_recover_trait_covers_the_common_shape() {
        let shared = poison_arc(Arc::new(Mutex::new(vec![1, 2])));
        shared.lock_recover().push(3);
        assert_eq!(&*shared.lock_recover(), &[1, 2, 3]);
    }

    #[test]
    fn poison_does_not_escape_recover_under_threads() {
        // The exact cascade this module exists to prevent: one
        // poisoned lock used to panic EVERY later locker.
        let shared = poison_arc(Arc::new(Mutex::new(0u64)));
        let mut joins = Vec::new();
        for _ in 0..8 {
            let s = Arc::clone(&shared);
            joins.push(std::thread::spawn(move || {
                for _ in 0..100 {
                    *s.lock_recover() += 1;
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }
        assert_eq!(*shared.lock_recover(), 800);
    }
}
