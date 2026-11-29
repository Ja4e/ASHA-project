// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GUI's process-control state: the suspension flag behind the
//! original window's "Kill All Processes" / "Restart" buttons.
//!
//! The supervisor's recovery poll restarts a dead sink within one
//! main-loop tick (`APP.MAIN_LOOP_TICK`, 0.5 s) whenever a primary is
//! connected — a plain kill would be silently undone half a second
//! later. The flag is the missing half of the GUI's kill semantics:
//! `suspend()` arms it (the respawn is held off), `resume()` clears
//! it (the next poll, or an explicit restart, brings the session
//! back).
//!
//! Pure atomic state (no I/O, no GTK) so the transition contract is
//! unit-testable on machines without GTK4 development libraries.

use std::sync::atomic::{AtomicBool, Ordering};

/// The kill/restart suspension state. Shared through an `Arc`; every
/// method is thread-safe and lock-free.
#[derive(Debug)]
pub struct ProcessControl {
    suspended: AtomicBool,
}

impl Default for ProcessControl {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessControl {
    /// The unsuspended ground state (the behavior before any GUI
    /// kill: the supervisor's respawn runs).
    pub const fn new() -> Self {
        Self {
            suspended: AtomicBool::new(false),
        }
    }

    /// "Kill All Processes": arm the suspension. Returns whether THIS
    /// call armed it (a second kill while already suspended is a
    /// no-op, not a re-kill — the caller decides whether to log the
    /// idempotence).
    pub fn suspend(&self) -> bool {
        !self.suspended.swap(true, Ordering::SeqCst)
    }

    /// "Restart": clear the suspension. Idempotent.
    pub fn resume(&self) {
        self.suspended.store(false, Ordering::SeqCst);
    }

    /// Whether the supervisor's automatic sink respawn may run. The
    /// main loop consults this on EVERY poll; a GUI kill holds it
    /// false until the Restart button clears it.
    pub fn respawn_allowed(&self) -> bool {
        !self.suspended.load(Ordering::SeqCst)
    }

    /// Whether a GUI kill is currently holding the respawn off (the
    /// diagnostics view of the state).
    pub fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ground_state_allows_the_respawn() {
        let pc = ProcessControl::new();
        assert!(pc.respawn_allowed());
        assert!(!pc.is_suspended());
    }

    #[test]
    fn a_kill_suspends_the_respawn_until_restart_clears_it() {
        let pc = ProcessControl::new();
        assert!(pc.suspend(), "the first kill arms the suspension");
        assert!(!pc.respawn_allowed());
        assert!(pc.is_suspended());
        pc.resume();
        assert!(pc.respawn_allowed());
        assert!(!pc.is_suspended());
    }

    #[test]
    fn a_repeated_kill_is_an_idempotent_no_op() {
        let pc = ProcessControl::new();
        assert!(pc.suspend());
        assert!(!pc.suspend(), "the second kill does not re-arm");
        assert!(pc.is_suspended(), "still suspended after the repeat");
        pc.resume();
        assert!(
            pc.suspend(),
            "a kill after a restart re-arms (a fresh kill is a fresh kill)"
        );
    }

    #[test]
    fn a_restart_without_a_prior_kill_stays_unsuspended() {
        let pc = ProcessControl::new();
        pc.resume();
        assert!(pc.respawn_allowed());
    }

    #[test]
    fn the_state_is_shared_across_threads() {
        use std::sync::Arc;
        let pc = Arc::new(ProcessControl::new());
        let writer = {
            let pc = Arc::clone(&pc);
            std::thread::spawn(move || {
                pc.suspend();
            })
        };
        writer.join().unwrap();
        // The reader sees the other thread's arm.
        assert!(!pc.respawn_allowed());
    }
}
