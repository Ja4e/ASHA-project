// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `startup.rs`.

use super::*;
use std::sync::Mutex;

/// The legacy-transport fake: the native node cannot be opened,
/// So the step must take the documented command fallback — the
/// Shape every legacy test exercises.
fn unavailable_native() -> UnavailableNative {
    UnavailableNative
}
struct UnavailableNative;
impl NativeRfkill for UnavailableNative {
    fn unblock_all(&self) -> crate::rfkill::RfkillWriteOutcome {
        crate::rfkill::RfkillWriteOutcome::OpenUnavailable(Some(libc::ENOENT))
    }
}

fn settings() -> StartupSettings {
    StartupSettings {
        command_timeout_s: 1.0,
        property_call_timeout_s: 1.0,
        rfkill_sysfs_dir: PathBuf::from("/nonexistent"),
        rfkill_device: PathBuf::from("/dev/rfkill"),
        service_status_cmd: vec![
            "systemctl".into(),
            "is-active".into(),
            "bluetooth.service".into(),
        ],
        service_start_cmd: vec![
            "systemctl".into(),
            "--no-ask-password".into(),
            "start".into(),
            "bluetooth.service".into(),
        ],
        rfkill_unblock_cmd: vec!["rfkill".into(), "unblock".into(), "bluetooth".into()],
        helper_locale: "C".into(),
        permission_error_markers: vec!["permission denied".into()],
        service_active_states: vec!["active".into()],
        service_transition_states: vec!["activating".into(), "reloading".into()],
        service_startable_states: vec!["inactive".into(), "failed".into()],
        service_startable_exit_codes: vec![0, 3],
    }
}

/// A runner with scripted responses per argv head; records every
/// Invocation (including sudo reruns) for the assertions.
struct FakeRunner {
    calls: Mutex<Vec<Vec<String>>>,
    outputs: Mutex<std::collections::VecDeque<HelperOutput>>,
}
impl FakeRunner {
    fn new(outputs: Vec<HelperOutput>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            outputs: Mutex::new(outputs.into()),
        }
    }
}
impl HelperRunner for FakeRunner {
    fn run(&self, argv: &[String], _timeout: f64, _locale: &str) -> HelperOutput {
        self.calls.lock().unwrap().push(argv.to_vec());
        self.outputs
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(HelperOutput::ok_exit0)
    }
}

fn out0(stdout: &str) -> HelperOutput {
    HelperOutput {
        exit: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
        timed_out: false,
        spawn_failed: false,
    }
}

#[test]
fn active_service_and_clear_radio_start_nothing() {
    let runner = FakeRunner::new(vec![out0("active\n")]);
    let rows = vec![RfkillRow {
        name: "hci0".into(),
        soft: false,
        hard: false,
    }];
    let report = bluetooth_preflight(&settings(), &runner, &rows, &unavailable_native(), None);
    assert_eq!(report.service, ServiceStep::Active);
    assert_eq!(report.rfkill, RfkillStep::NotBlocked);
    assert!(!report.aborted);
    assert_eq!(
        runner.calls.lock().unwrap().len(),
        1,
        "only the status check ran"
    );
}

#[test]
fn inactive_service_with_exit_3_starts_once() {
    let runner = FakeRunner::new(vec![
        HelperOutput {
            exit: Some(3),
            stdout: "inactive\n".into(),
            stderr: String::new(),
            timed_out: false,
            spawn_failed: false,
        },
        out0(""),
    ]);
    let report = bluetooth_preflight(&settings(), &runner, &[], &unavailable_native(), None);
    assert_eq!(report.service, ServiceStep::Started);
    assert_eq!(report.rfkill, RfkillStep::NoRadios);
    assert!(!report.aborted);
    let calls = runner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1][3], "bluetooth.service", "the start command ran");
}

#[test]
fn permission_denied_escalates_to_sudo_once() {
    let denied = HelperOutput {
        exit: Some(1),
        stdout: String::new(),
        stderr: "Failed to start bluetooth.service: permission denied".into(),
        timed_out: false,
        spawn_failed: false,
    };
    let runner = FakeRunner::new(vec![
        HelperOutput {
            exit: Some(3),
            stdout: "inactive\n".into(),
            stderr: String::new(),
            timed_out: false,
            spawn_failed: false,
        },
        denied,
        out0(""),
    ]);
    let report = bluetooth_preflight(&settings(), &runner, &[], &unavailable_native(), None);
    assert_eq!(report.service, ServiceStep::Started);
    let calls = runner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2][0], "sudo");
    assert_eq!(calls[2][1], "--");
    assert_eq!(
        calls[2][2], "systemctl",
        "the SAME argv follows the fixed sudo prefix"
    );
}

#[test]
fn transitioning_service_never_starts() {
    let runner = FakeRunner::new(vec![out0("activating\n")]);
    let report = bluetooth_preflight(&settings(), &runner, &[], &unavailable_native(), None);
    assert_eq!(report.service, ServiceStep::Transitioning);
    assert!(!report.aborted);
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
}

#[test]
fn unrecognized_state_aborts_with_no_start() {
    let runner = FakeRunner::new(vec![out0("garbage-state\n")]);
    let report = bluetooth_preflight(&settings(), &runner, &[], &unavailable_native(), None);
    assert!(report.aborted);
    assert_eq!(
        runner.calls.lock().unwrap().len(),
        1,
        "no start was attempted"
    );
}

#[test]
fn empty_status_command_skips_the_service_half() {
    let mut s = settings();
    s.service_status_cmd.clear();
    let runner = FakeRunner::new(vec![]);
    let report = bluetooth_preflight(&s, &runner, &[], &unavailable_native(), None);
    assert_eq!(report.service, ServiceStep::SkippedNoCommand);
    assert!(!report.aborted);
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[test]
fn soft_block_is_cleared_and_hard_block_is_untouched() {
    // This exercises the RFKILL half in isolation: an empty
    // SERVICE_STATUS_CMD skips the service step entirely (the
    // Service-half state machine has its own tests above).
    let mut s = settings();
    s.service_status_cmd.clear();
    // Soft: the unblock command runs.
    let runner = FakeRunner::new(vec![out0("")]);
    let soft = vec![RfkillRow {
        name: "hci0".into(),
        soft: true,
        hard: false,
    }];
    let report = bluetooth_preflight(&s, &runner, &soft, &unavailable_native(), None);
    assert_eq!(report.service, ServiceStep::SkippedNoCommand);
    assert_eq!(report.rfkill, RfkillStep::SoftBlockCleared);
    assert!(!report.aborted);

    // Hard: no command ever runs.
    let runner = FakeRunner::new(vec![]);
    let hard = vec![RfkillRow {
        name: "hci0".into(),
        soft: true,
        hard: true,
    }];
    let report = bluetooth_preflight(&s, &runner, &hard, &unavailable_native(), None);
    assert_eq!(report.rfkill, RfkillStep::HardBlockUntouched);
    assert!(!report.aborted);
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[test]
fn a_timeout_is_a_failure_not_a_silent_success() {
    let timed_out = HelperOutput {
        exit: None,
        stdout: String::new(),
        stderr: String::new(),
        timed_out: true,
        spawn_failed: false,
    };
    let runner = FakeRunner::new(vec![timed_out]);
    let report = bluetooth_preflight(&settings(), &runner, &[], &unavailable_native(), None);
    assert!(report.aborted);
}
// --------------------------------: native rfkill preflight tests

mod rfkill_native_tests {
    use super::*;

    fn soft_rows() -> Vec<RfkillRow> {
        vec![RfkillRow {
            name: "hci0".into(),
            soft: true,
            hard: false,
        }]
    }

    struct FakeNative {
        outcome: crate::rfkill::RfkillWriteOutcome,
        calls: Mutex<u32>,
    }
    impl FakeNative {
        fn new(outcome: crate::rfkill::RfkillWriteOutcome) -> Self {
            Self {
                outcome,
                calls: Mutex::new(0),
            }
        }
    }
    impl NativeRfkill for FakeNative {
        fn unblock_all(&self) -> crate::rfkill::RfkillWriteOutcome {
            *self.calls.lock().unwrap() += 1;
            self.outcome.clone()
        }
    }

    #[test]
    fn native_success_clears_the_soft_block_without_any_command() {
        // The service status command is scripted (it is not the
        // Fallback under test); the rfkill command is NOT: any
        // Rfkill call is a bug.
        let runner = FakeRunner::new(vec![out0("active\n")]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
        let report = bluetooth_preflight(&settings(), &runner, &soft_rows(), &native, None);
        assert_eq!(report.rfkill, RfkillStep::SoftBlockCleared);
        assert!(!report.aborted);
        assert_eq!(*native.calls.lock().unwrap(), 1, "native tried once");
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "only the service status, no rfkill command");
        assert_eq!(calls[0][0], "systemctl");
        drop(calls);
        assert!(
            report.log.iter().any(|l| l.contains("cleared natively")),
            "log: {:?}",
            report.log
        );
    }

    #[test]
    fn native_write_failure_aborts_without_the_fallback() {
        // A failed (or short/uncertain) write must NEVER be re-run
        // Through the command path.
        let runner = FakeRunner::new(vec![out0("active\n")]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::WriteFailed(Some(
            libc::EIO,
        )));
        let report = bluetooth_preflight(&settings(), &runner, &soft_rows(), &native, None);
        assert_eq!(report.rfkill, RfkillStep::NotBlocked);
        assert!(report.aborted);
        let calls = runner.calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "only the service status — no duplicate attempt"
        );
        drop(calls);
        assert!(report
            .log
            .iter()
            .any(|l| l.contains("uncertain-outcome rule")));
    }

    #[test]
    fn open_failure_falls_back_to_the_command_exactly_once() {
        let runner = FakeRunner::new(vec![out0("active\n"), out0("")]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::OpenUnavailable(Some(
            libc::ENOENT,
        )));
        let report = bluetooth_preflight(&settings(), &runner, &soft_rows(), &native, None);
        assert_eq!(report.rfkill, RfkillStep::SoftBlockCleared);
        assert!(!report.aborted);
        assert_eq!(*native.calls.lock().unwrap(), 1);
        let calls = runner.calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            2,
            "service status + ONE rfkill command, no sudo rerun"
        );
        assert_eq!(calls[1][0], "rfkill");
        assert!(report.log.iter().any(|l| l.contains("[FALLBACK]")));
    }

    #[test]
    fn open_failure_with_a_failing_command_aborts() {
        let runner = FakeRunner::new(vec![
            out0("active\n"),
            HelperOutput {
                exit: Some(1),
                stdout: String::new(),
                stderr: "boom".into(),
                timed_out: false,
                spawn_failed: false,
            },
        ]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::OpenUnavailable(Some(
            libc::EACCES,
        )));
        let report = bluetooth_preflight(&settings(), &runner, &soft_rows(), &native, None);
        assert!(report.aborted);
        assert_eq!(report.rfkill, RfkillStep::NotBlocked);
    }

    #[test]
    fn an_empty_unblock_cmd_still_disables_the_unblock_despite_native() {
        // The documented semantics: an empty STARTUP.RFKILL_UNBLOCK_CMD
        // Means "the block stays" — the native path does not bypass
        // The setting.
        let mut s = settings();
        s.rfkill_unblock_cmd = Vec::new();
        let runner = FakeRunner::new(vec![out0("active\n")]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
        let report = bluetooth_preflight(&s, &runner, &soft_rows(), &native, None);
        assert_eq!(report.rfkill, RfkillStep::NotBlocked);
        assert!(report.aborted);
        assert_eq!(
            *native.calls.lock().unwrap(),
            0,
            "the setting gates the step"
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1, "service status only");
    }

    #[test]
    fn hard_block_and_unblocked_radios_never_touch_the_native_write() {
        let runner = FakeRunner::new(vec![out0("active\n")]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
        let hard = vec![RfkillRow {
            name: "hci0".into(),
            soft: true,
            hard: true,
        }];
        let report = bluetooth_preflight(&settings(), &runner, &hard, &native, None);
        assert_eq!(report.rfkill, RfkillStep::HardBlockUntouched);
        let clear = vec![RfkillRow {
            name: "hci0".into(),
            soft: false,
            hard: false,
        }];
        let report = bluetooth_preflight(&settings(), &runner, &clear, &native, None);
        assert_eq!(report.rfkill, RfkillStep::NotBlocked);
        assert_eq!(*native.calls.lock().unwrap(), 0, "never attempted");
    }

    #[test]
    fn no_radios_is_reported_without_native_or_command() {
        let runner = FakeRunner::new(vec![out0("active\n")]);
        let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
        let report = bluetooth_preflight(&settings(), &runner, &[], &native, None);
        assert_eq!(report.rfkill, RfkillStep::NoRadios);
        assert_eq!(*native.calls.lock().unwrap(), 0);
    }

    // ----------------: the native systemd1 service path

    mod systemd_native_tests {
        use super::*;
        use crate::systemd1::mock_support::{MockBehavior, MockBus};
        use crate::systemd1::Systemd1;

        fn clear_rows() -> Vec<RfkillRow> {
            vec![RfkillRow {
                name: "hci0".into(),
                soft: false,
                hard: false,
            }]
        }

        fn client(bus: &MockBus) -> Systemd1 {
            Systemd1::connect(Some(&bus.address)).unwrap()
        }

        fn behavior(state: &str) -> MockBehavior {
            MockBehavior {
                active_state: state.into(),
                sub_state: "running".into(),
                ..Default::default()
            }
        }

        #[test]
        fn active_service_runs_no_command_at_all() {
            let bus = MockBus::start(behavior("active"));
            let client = client(&bus);
            // If native D-Bus detection regresses, provide a valid
            // command fallback response so the failure is reported by
            // the explicit no-command assertion below, not as an
            // unrelated unrecognized-state result.
            let runner = FakeRunner::new(vec![out0("active\n")]);
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(
                report.service,
                ServiceStep::Active,
                "native report: {report:?}"
            );
            assert!(!report.aborted);
            assert!(runner.calls.lock().unwrap().is_empty(), "fully native");
            assert!(report
                .log
                .iter()
                .any(|l| l.contains("[NATIVE] systemd1 ActiveState")));
        }

        #[test]
        fn inactive_service_starts_natively_without_commands() {
            let bus = MockBus::start(behavior("inactive"));
            let client = client(&bus);
            let runner = FakeRunner::new(vec![]); // any command is a bug
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::Started);
            assert!(!report.aborted);
            assert!(runner.calls.lock().unwrap().is_empty());
            let guard = bus.state.lock().unwrap();
            assert_eq!(guard.1.start_unit.len(), 1, "StartUnit dispatched once");
            assert!(report.log.iter().any(|l| l.contains("StartUnit accepted")));
        }

        #[test]
        fn activating_service_transitions_without_a_start() {
            let bus = MockBus::start(behavior("activating"));
            let client = client(&bus);
            let runner = FakeRunner::new(vec![]);
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::Transitioning);
            let guard = bus.state.lock().unwrap();
            assert!(
                guard.1.start_unit.is_empty(),
                "no start while transitioning"
            );
        }

        #[test]
        fn missing_unit_maps_to_startable_then_start_fails_definitely() {
            // Is-active on an unloaded unit reports inactive (exit 3)
            // -> startable -> StartUnit on the missing unit is a
            // Definite failure: aborted, never re-run through the
            // Command path or sudo.
            let bus = MockBus::start(MockBehavior {
                active_state: "inactive".into(),
                sub_state: "dead".into(),
                get_unit_error: Some("unit bluetooth.service is not loaded".into()),
                // The start on the missing unit is also a definite
                // NoSuchUnit refusal.
                start_error: Some("NoSuchUnit: unit not loaded".into()),
                ..Default::default()
            });
            let client = client(&bus);
            let runner = FakeRunner::new(vec![]); // any command is a bug
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::SkippedNoCommand);
            assert!(report.aborted);
            assert!(runner.calls.lock().unwrap().is_empty());
        }

        #[test]
        fn name_absent_falls_back_to_the_status_command() {
            let (address, mut daemon, _dir) = MockBus::start_empty();
            let client = Systemd1::connect(Some(&address)).unwrap();
            let runner = FakeRunner::new(vec![out0("active\n")]);
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::Active);
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "the status command ran (fallback)");
            assert_eq!(calls[0][0], "systemctl");
            assert!(report.log.iter().any(|l| l.contains("[FALLBACK]")));
            drop(calls);
            let _ = daemon.kill();
            let _ = daemon.wait();
        }

        #[test]
        fn access_denied_on_the_read_aborts_without_fallback() {
            let bus = MockBus::start(MockBehavior {
                get_unit_error: Some("AccessDenied: polkit".into()),
                ..Default::default()
            });
            let client = client(&bus);
            let runner = FakeRunner::new(vec![]); // any command is a bug
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::SkippedNoCommand);
            assert!(report.aborted);
            assert!(runner.calls.lock().unwrap().is_empty());
        }

        #[test]
        fn start_access_denied_routes_onto_the_existing_sudo_policy() {
            // Native status says inactive (startable); StartUnit is
            // Denied -> the CONFIGURED start command runs, its
            // Permission-denied marker triggers the sudo rerun — the
            // Legacy policy, byte for byte.
            let bus = MockBus::start(MockBehavior {
                active_state: "inactive".into(),
                sub_state: "dead".into(),
                start_error: Some("AccessDenied: polkit".into()),
                ..Default::default()
            });
            let client = client(&bus);
            let denied = HelperOutput {
                exit: Some(1),
                stdout: String::new(),
                stderr: "Error: permission denied".into(),
                timed_out: false,
                spawn_failed: false,
            };
            let runner = FakeRunner::new(vec![denied, out0("")]);
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::Started);
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 2, "plain start, then sudo rerun");
            assert_eq!(calls[0][0], "systemctl");
            assert_eq!(calls[1][0], "sudo", "the escalation policy preserved");
            assert!(report
                .log
                .iter()
                .any(|l| l.contains("sudo escalation policy")));
        }

        #[test]
        fn start_definite_failure_is_returned_not_masked() {
            let bus = MockBus::start(MockBehavior {
                active_state: "inactive".into(),
                sub_state: "dead".into(),
                start_error: Some("start refused".into()),
                ..Default::default()
            });
            let client = client(&bus);
            let runner = FakeRunner::new(vec![]); // any command is a bug
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report =
                bluetooth_preflight(&settings(), &runner, &clear_rows(), &native, Some(&client));
            assert!(report.aborted);
            assert!(runner.calls.lock().unwrap().is_empty(), "no sudo, no rerun");
        }

        #[test]
        fn start_timeout_after_dispatch_is_never_rerun() {
            // The mock sleeps past the deadline AFTER recording the
            // Call: the uncertain outcome must not reach the command
            // Path or sudo.
            let bus = MockBus::start(MockBehavior {
                active_state: "inactive".into(),
                sub_state: "dead".into(),
                start_delay_ms: 3000,
                ..Default::default()
            });
            let client = client(&bus);
            let runner = FakeRunner::new(vec![]); // any command is a bug
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let mut s = settings();
            s.command_timeout_s = 0.3;
            let t0 = std::time::Instant::now();
            let report = bluetooth_preflight(&s, &runner, &clear_rows(), &native, Some(&client));
            assert!(report.aborted);
            assert!(t0.elapsed() < std::time::Duration::from_secs(3), "bounded");
            assert!(runner.calls.lock().unwrap().is_empty(), "no duplicate");
            assert!(report.log.iter().any(|l| l.contains("not retried")));
            let guard = bus.state.lock().unwrap();
            assert_eq!(guard.1.start_unit.len(), 1, "dispatched exactly once");
        }

        #[test]
        fn custom_status_commands_keep_the_command_path() {
            let bus = MockBus::start(behavior("active"));
            let client = client(&bus);
            let mut s = settings();
            s.service_status_cmd = vec![
                "busctl".into(),
                "is-active".into(),
                "bluetooth.service".into(),
            ];
            let runner = FakeRunner::new(vec![out0("active\n")]);
            let native = FakeNative::new(crate::rfkill::RfkillWriteOutcome::Written);
            let report = bluetooth_preflight(&s, &runner, &clear_rows(), &native, Some(&client));
            assert_eq!(report.service, ServiceStep::Active);
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "custom shape: command path only");
            assert_eq!(calls[0][0], "busctl");
        }
    }
}
