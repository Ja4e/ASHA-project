// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `controller.rs`.

use super::*;

fn settings() -> ControllerSettings {
    ControllerSettings {
        off_on_exit: false,
        restart_enabled: true,
        unblock_on_failure: true,
        unblock_on_late_cancel: true,
        failure_threshold: 3,
        max_restarts: 0,
        command_timeout_s: 1.0,
        state_timeout_s: 0.05,
        poll_interval_s: 0.005,
        gdbus_command: vec!["gdbus".into()],
        busctl_command: vec!["busctl".into()],
        rfkill_device: PathBuf::from("/dev/null"),
        gnome_rfkill_service: String::new(),
        gnome_rfkill_path: String::new(),
        gnome_rfkill_iface: String::new(),
        gnome_airplane_property: String::new(),
        gnome_properties_iface: String::new(),
    }
}

/// A programmable backend: `initial` is what the kernel shows
/// Before anything runs; every SUCCESSFUL mutation advances the
/// Observed state to the next entry of `after_mutation` (the
/// Mutation changes the world). An empty `after_mutation` means
/// The state never changes (a stuck radio).
struct FakeBackend {
    gnome: bool,
    airplane_ok: bool,
    rfkill_ok: bool,
    current: Mutex<BlockState>,
    after_mutation: Mutex<std::collections::VecDeque<BlockState>>,
    calls: Mutex<Vec<&'static str>>,
}
impl FakeBackend {
    fn new(initial: BlockState, after_mutation: Vec<BlockState>) -> Self {
        Self {
            gnome: false,
            airplane_ok: true,
            rfkill_ok: true,
            current: Mutex::new(initial),
            after_mutation: Mutex::new(after_mutation.into()),
            calls: Mutex::new(Vec::new()),
        }
    }
    fn advance(&self) {
        if let Some(next) = self.after_mutation.lock().unwrap().pop_front() {
            *self.current.lock().unwrap() = next;
        }
    }
}
impl ControlBackend for FakeBackend {
    fn gnome_available(&mut self) -> bool {
        self.calls.lock().unwrap().push("probe");
        self.gnome
    }
    fn set_airplane(&mut self, on: bool) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(if on { "airplane_on" } else { "airplane_off" });
        if self.airplane_ok {
            self.advance();
        }
        self.airplane_ok
    }
    fn soft_block_all(&mut self, block: bool) -> bool {
        self.calls.lock().unwrap().push(if block {
            "rfkill_block"
        } else {
            "rfkill_unblock"
        });
        if self.rfkill_ok {
            self.advance();
        }
        self.rfkill_ok
    }
    fn bluetooth_blocked(&self) -> BlockState {
        *self.current.lock().unwrap()
    }
}

fn recovery(backend: FakeBackend) -> Arc<ControllerRecovery> {
    Arc::new(ControllerRecovery::new(settings(), Box::new(backend)))
}

#[test]
fn below_threshold_or_connected_primaries_never_recover() {
    let r = recovery(FakeBackend::new(BlockState::Unblocked, vec![]));
    assert_eq!(
        r.note_primary_failure(false),
        FailureDecision::Recorded,
        "failure 1 of 3"
    );
    assert_eq!(r.note_primary_failure(true), FailureDecision::Recorded);
    // A connected primary clears the run.
    r.note_primary_connected();
    assert_eq!(r.note_primary_failure(false), FailureDecision::Recorded);
    assert_eq!(r.note_primary_failure(false), FailureDecision::Recorded);
    assert_eq!(
        r.note_primary_failure(false),
        FailureDecision::RecoveryStarted
    );
}

#[test]
fn a_successful_cycle_runs_block_confirm_unblock_confirm() {
    // The world: unblocked initially; the block request lands it
    // Soft; the unblock request clears it again.
    let r = recovery(FakeBackend::new(
        BlockState::Unblocked,
        vec![BlockState::SoftBlocked, BlockState::Unblocked],
    ));
    let outcome = r.recover_once();
    assert_eq!(outcome, CycleOutcome::Recovered);
    let (failures, restarts, disabled) = r.counters();
    assert_eq!((failures, restarts, disabled), (0, 1, false));
}

#[test]
fn a_confirm_timeout_disables_recovery_and_refuses_to_rerun() {
    // The block request "succeeds" but the world never changes:
    // The confirm times out.
    let r = recovery(FakeBackend::new(BlockState::Unblocked, vec![]));
    let outcome = r.recover_once();
    assert_eq!(outcome, CycleOutcome::FailedConfirmBlock);
    assert!(r.counters().2, "recovery must be disabled after a failure");
    // The compensating unblock re-observed the kernel first: the
    // Radio is NOT blocked here, so nothing was sent. A second
    // Cycle is refused either way.
    assert_eq!(
        r.note_primary_failure(false),
        FailureDecision::Recorded,
        "a disabled recovery never restarts"
    );
}

#[test]
fn unblock_on_failure_false_leaves_the_block() {
    let mut s = settings();
    s.unblock_on_failure = false;
    // The block lands (Soft), the unblock request goes out, but
    // The world never confirms unblocked.
    let r = Arc::new(ControllerRecovery::new(
        s,
        Box::new(FakeBackend::new(
            BlockState::Unblocked,
            vec![BlockState::SoftBlocked],
        )),
    ));
    let outcome = r.recover_once();
    assert_eq!(outcome, CycleOutcome::FailedConfirmUnblock);
    assert!(r.counters().2);
}

#[test]
fn a_hard_block_fails_the_cycle_without_any_mutation() {
    let r = recovery(FakeBackend::new(BlockState::HardBlocked, vec![]));
    assert_eq!(r.recover_once(), CycleOutcome::FailedHardBlock);
}

#[test]
fn max_restarts_bounds_the_cycles() {
    let mut s = settings();
    s.max_restarts = 1;
    let r = Arc::new(ControllerRecovery::new(
        s,
        Box::new(FakeBackend::new(
            BlockState::Unblocked,
            vec![BlockState::SoftBlocked, BlockState::Unblocked],
        )),
    ));
    assert_eq!(r.recover_once(), CycleOutcome::Recovered);
    r.note_primary_failure(false);
    r.note_primary_failure(false);
    r.note_primary_failure(false);
    assert_eq!(
        r.note_primary_failure(false),
        FailureDecision::Recorded,
        "the budget is exhausted"
    );
}

#[test]
fn off_on_exit_blocks_but_never_past_a_hard_block() {
    let mut s = settings();
    s.off_on_exit = true;
    let r = Arc::new(ControllerRecovery::new(
        s,
        Box::new(FakeBackend::new(BlockState::Unblocked, vec![])),
    ));
    assert!(r.off_on_exit());

    let mut s2 = settings();
    s2.off_on_exit = true;
    let r2 = Arc::new(ControllerRecovery::new(
        s2,
        Box::new(FakeBackend::new(BlockState::HardBlocked, vec![])),
    ));
    // Hard-blocked: nothing was sent, reported as done.
    assert!(r2.off_on_exit());

    let mut s3 = settings();
    s3.off_on_exit = false;
    let r3 = Arc::new(ControllerRecovery::new(
        s3,
        Box::new(FakeBackend::new(BlockState::Unblocked, vec![])),
    ));
    assert!(!r3.off_on_exit(), "OFF_ON_EXIT=false never blocks");
}

#[test]
fn the_late_cancel_window_compensates() {
    // Simulate mid-cycle: recovering with the block requested.
    let r = recovery(FakeBackend::new(BlockState::SoftBlocked, vec![]));
    {
        let mut inner = r.inner.lock().unwrap();
        inner.recovering = true;
        inner.block_requested = true;
    }
    r.cancel();
    // The compensation ran once (the radio still shows Soft, so
    // The unblock request went out through the rfkill path).
    let inner = r.inner.lock().unwrap();
    assert!(inner.compensation_done);
}
