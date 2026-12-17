// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The explicit Bluetooth-enable preflight (STARTUP.*, the
//! `startup.py::enable_bluetooth` service-and-rfkill half).
//!
//! When `APP.ENABLE_BLUETOOTH` is set, the manager runs this preflight
//! BEFORE the adapter-power wait (the D-Bus half lives in the
//! Coordinator): (1) the Bluetooth service check/start —
//! `SERVICE_STATUS_CMD` reports the service state the way
//! `systemctl is-active` does; an active or transitioning service is
//! Left alone, a startable state runs `SERVICE_START_CMD`; (2) the
//! Rfkill unblock — a Bluetooth soft block found under
//! `RFKILL_SYSFS_DIR` is cleared with `RFKILL_UNBLOCK_CMD`. A
//! Hardware hard block is NEVER overridden (it is reported and left
//! Alone). Every helper runs unprivileged first with
//! `LC_ALL=HELPER_LOCALE`; only a helper whose stderr matches a
//! `PERMISSION_ERROR_MARKERS` entry is rerun as `sudo -- <argv>`
//! (the fixed prefix, no shell). Anything unrecognized aborts the
//! Preflight — no blind elevated start.
//!
//! All twelve STARTUP.* keys are consumed here; the runner is a trait
//! So the tests drive the state machine without touching the system.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use asha_config::{ConfigResolver, TypeHint};

use crate::rfkill::{rfkill_rows, RfkillRow};

/// One helper invocation's observable result.
#[derive(Debug, Clone, PartialEq)]
pub struct HelperOutput {
    /// The exit status when the process ran to completion.
    pub exit: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// The process could not be spawned, or its bounded output could
    /// not be captured completely (command not found, capture limit,
    /// incomplete stream, read/wait failure).
    pub spawn_failed: bool,
}

impl HelperOutput {
    #[cfg(test)]
    fn ok_exit0() -> Self {
        Self {
            exit: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            spawn_failed: false,
        }
    }
    /// Whether the helper failed in a way a `sudo` rerun might fix.
    fn permission_denied(&self, markers: &[String]) -> bool {
        if markers.is_empty() || self.timed_out || self.spawn_failed {
            return false;
        }
        let stderr = self.stderr.to_ascii_lowercase();
        markers
            .iter()
            .any(|m| !m.is_empty() && stderr.contains(&m.to_ascii_lowercase()))
    }
}

/// How a helper is actually run. The real implementation shells out;
/// The tests substitute scripted responses.
pub trait HelperRunner {
    fn run(&self, argv: &[String], timeout_s: f64, locale: &str) -> HelperOutput;
}

/// The production runner: `LC_ALL=locale`, captured output, a poll
/// Loop that kills the child at the timeout (std has no
/// `wait_timeout`).
pub struct SystemRunner;

/// Keep the helper failure primary and append any kill/reap failures;
/// the shared runner's cleanup detail must not be discarded.
fn append_cleanup(message: String, cleanup_errors: &[String]) -> String {
    if cleanup_errors.is_empty() {
        return message;
    }
    format!("{message}; cleanup failed: {}", cleanup_errors.join("; "))
}

/// Preserve the wait error's own text and `ErrorKind`; the shared
/// runner already appended any cleanup failures to the message.
fn wait_failed_message(program: &str, error: &std::io::Error) -> String {
    format!(
        "{program:?} could not be waited on: {error} (kind: {:?})",
        error.kind()
    )
}

/// Map a shared-runner failure to the helper result, keeping every
/// category and the cleanup context intact.
fn map_run_error(program: &str, error: asha_core::subprocess::CommandRunError) -> HelperOutput {
    match error {
        asha_core::subprocess::CommandRunError::Spawn(_) => HelperOutput {
            exit: None,
            stdout: String::new(),
            stderr: format!("cannot run {program:?}"),
            timed_out: false,
            spawn_failed: true,
        },
        asha_core::subprocess::CommandRunError::TimedOut { cleanup_errors } => HelperOutput {
            exit: None,
            stdout: String::new(),
            stderr: append_cleanup(format!("{program:?} timed out"), &cleanup_errors),
            timed_out: true,
            spawn_failed: false,
        },
        asha_core::subprocess::CommandRunError::Wait(error) => HelperOutput {
            exit: None,
            stdout: String::new(),
            stderr: wait_failed_message(program, &error),
            timed_out: false,
            spawn_failed: true,
        },
        asha_core::subprocess::CommandRunError::Capture {
            message,
            cleanup_errors,
        } => HelperOutput {
            exit: None,
            stdout: String::new(),
            stderr: append_cleanup(
                format!("{program:?} output capture failed: {message}"),
                &cleanup_errors,
            ),
            timed_out: false,
            spawn_failed: true,
        },
    }
}

impl HelperRunner for SystemRunner {
    fn run(&self, argv: &[String], timeout_s: f64, locale: &str) -> HelperOutput {
        let Some(program) = argv.first() else {
            return HelperOutput {
                exit: None,
                stdout: String::new(),
                stderr: "empty argv".to_string(),
                timed_out: false,
                spawn_failed: true,
            };
        };
        let mut cmd = Command::new(program);
        cmd.args(&argv[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !locale.is_empty() {
            cmd.env("LC_ALL", locale);
        }
        let timeout = Duration::from_secs_f64(timeout_s.clamp(0.001, 3600.0));
        // The shared runner drains stdout and stderr concurrently while
        // the helper runs (pidfd folded into the poll set, or the 20 ms
        // try_wait fallback), bounds each stream to 1 MiB, and kills+
        // reaps the immediate child at the monotonic deadline.
        match asha_core::subprocess::run_command_bounded(
            &mut cmd,
            timeout,
            asha_core::subprocess::DEFAULT_CAPTURE_LIMIT,
        ) {
            Ok(out) => {
                if out.stdout.truncated || out.stderr.truncated {
                    return HelperOutput {
                        exit: None,
                        stdout: String::new(),
                        stderr: format!(
                            "{program:?} output exceeded the {} byte capture limit",
                            asha_core::subprocess::DEFAULT_CAPTURE_LIMIT
                        ),
                        timed_out: false,
                        spawn_failed: true,
                    };
                }
                let incomplete = match (out.stdout.incomplete, out.stderr.incomplete) {
                    (true, true) => Some("stdout and stderr"),
                    (true, false) => Some("stdout"),
                    (false, true) => Some("stderr"),
                    (false, false) => None,
                };
                if let Some(streams) = incomplete {
                    return HelperOutput {
                        exit: None,
                        stdout: String::new(),
                        stderr: format!(
                            "{program:?} output was incomplete ({streams} did not reach EOF \
                             within the drain grace)"
                        ),
                        timed_out: false,
                        spawn_failed: true,
                    };
                }
                // Preserve read_to_string's old invalid-UTF-8 result:
                // an invalid stream yielded an empty string.
                HelperOutput {
                    exit: out.status.code(),
                    stdout: String::from_utf8(out.stdout.bytes).unwrap_or_default(),
                    stderr: String::from_utf8(out.stderr.bytes).unwrap_or_default(),
                    timed_out: false,
                    spawn_failed: false,
                }
            }
            Err(error) => map_run_error(program, error),
        }
    }
}

/// The twelve STARTUP.* settings.
#[derive(Debug, Clone)]
pub struct StartupSettings {
    pub command_timeout_s: f64,
    pub property_call_timeout_s: f64,
    pub rfkill_sysfs_dir: PathBuf,
    ///: the native `/dev/rfkill` control node for the
    /// Preflight unblock — resolved from CONTROLLER.RFKILL_DEVICE
    /// (the same kernel node the controller writes; no separate
    /// Setting exists and none is added).
    pub rfkill_device: PathBuf,
    pub service_status_cmd: Vec<String>,
    pub service_start_cmd: Vec<String>,
    pub rfkill_unblock_cmd: Vec<String>,
    pub helper_locale: String,
    pub permission_error_markers: Vec<String>,
    pub service_active_states: Vec<String>,
    pub service_transition_states: Vec<String>,
    pub service_startable_states: Vec<String>,
    pub service_startable_exit_codes: Vec<i64>,
}

impl StartupSettings {
    pub fn from_resolver(resolver: &ConfigResolver) -> Self {
        let get_float = |k: &str, d: f64| {
            resolver
                .get(k, TypeHint::Float, None, None, None)
                .as_f64()
                .unwrap_or(d)
        };
        let get_str = |k: &str, d: &str| {
            resolver
                .get(k, TypeHint::Str, None, None, None)
                .as_str()
                .unwrap_or(d)
                .to_string()
        };
        let get_strs = |k: &str| -> Vec<String> {
            resolver
                .get(k, TypeHint::List, None, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let get_ints = |k: &str| -> Vec<i64> {
            resolver
                .get(k, TypeHint::List, None, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| {
                            v.as_i64()
                                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            command_timeout_s: get_float("STARTUP.COMMAND_TIMEOUT", 30.0).max(0.001),
            property_call_timeout_s: get_float("STARTUP.PROPERTY_CALL_TIMEOUT", 2.0).max(0.001),
            rfkill_sysfs_dir: PathBuf::from(get_str(
                "STARTUP.RFKILL_SYSFS_DIR",
                crate::rfkill::DEFAULT_RFKILL_SYSFS_DIR,
            )),
            rfkill_device: PathBuf::from(get_str("CONTROLLER.RFKILL_DEVICE", "/dev/rfkill")),
            service_status_cmd: get_strs("STARTUP.SERVICE_STATUS_CMD"),
            service_start_cmd: get_strs("STARTUP.SERVICE_START_CMD"),
            rfkill_unblock_cmd: get_strs("STARTUP.RFKILL_UNBLOCK_CMD"),
            helper_locale: get_str("STARTUP.HELPER_LOCALE", "C"),
            permission_error_markers: get_strs("STARTUP.PERMISSION_ERROR_MARKERS"),
            service_active_states: get_strs("STARTUP.SERVICE_ACTIVE_STATES"),
            service_transition_states: get_strs("STARTUP.SERVICE_TRANSITION_STATES"),
            service_startable_states: get_strs("STARTUP.SERVICE_STARTABLE_STATES"),
            service_startable_exit_codes: get_ints("STARTUP.SERVICE_STARTABLE_EXIT_CODES"),
        }
    }
}

/// What the service step decided.
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceStep {
    /// `SERVICE_STATUS_CMD` is empty: the check (and any start) is
    /// Skipped — hosts without systemd.
    SkippedNoCommand,
    /// Already running: nothing started.
    Active,
    /// Activating/reloading: startup continues without a start
    /// Request.
    Transitioning,
    /// Stopped and `SERVICE_START_CMD` ran.
    Started,
}

/// What the rfkill step decided.
#[derive(Debug, Clone, PartialEq)]
pub enum RfkillStep {
    /// No Bluetooth rfkill rows at all: unmanaged, nothing to do.
    NoRadios,
    /// No row blocked.
    NotBlocked,
    /// A soft block was found and `RFKILL_UNBLOCK_CMD` ran.
    SoftBlockCleared,
    /// A hardware hard block is present: reported, never overridden.
    HardBlockUntouched,
}

/// The preflight's overall result (the log lines are the user-facing
/// Narrative, in execution order).
#[derive(Debug, Clone)]
pub struct PreflightReport {
    pub service: ServiceStep,
    pub rfkill: RfkillStep,
    /// True when a step hit an unrecognized state or a helper failed:
    /// The preflight stopped; the caller decides whether to continue
    /// Into discovery anyway.
    pub aborted: bool,
    pub log: Vec<String>,
}

/// Run one helper, escalating to `sudo -- <argv>` exactly once when
/// The unprivileged run failed with a permission marker.
fn run_with_sudo_retry(
    runner: &dyn HelperRunner,
    argv: &[String],
    settings: &StartupSettings,
) -> HelperOutput {
    let first = runner.run(argv, settings.command_timeout_s, &settings.helper_locale);
    if first.exit == Some(0) || !first.permission_denied(&settings.permission_error_markers) {
        return first;
    }
    let mut escalated: Vec<String> = vec!["sudo".to_string(), "--".to_string()];
    escalated.extend(argv.iter().cloned());
    runner.run(
        &escalated,
        settings.command_timeout_s,
        &settings.helper_locale,
    )
}

/// The unit name from the default-shaped status command
/// (`systemctl is-active <unit>`). Custom commands return None: the
/// Unit is embedded in the argv, so a custom command keeps the
/// Command path byte-for-byte (documented in the report).
fn unit_from_status_cmd(cmd: &[String]) -> Option<String> {
    (cmd.len() == 3 && cmd[0] == "systemctl" && cmd[1] == "is-active").then(|| cmd[2].clone())
}

/// The unit name from the default-shaped start command
/// (`systemctl --no-ask-password start <unit>`).
fn unit_from_start_cmd(cmd: &[String]) -> Option<String> {
    (cmd.len() == 4 && cmd[0] == "systemctl" && cmd[1] == "--no-ask-password" && cmd[2] == "start")
        .then(|| cmd[3].clone())
}

/// The service check + start step (spec: `systemctl is-active`
/// Semantics).: the native systemd1 D-Bus path runs FIRST
/// When a client is available and the commands keep their default
/// Shapes; the documented command path is the fallback for
/// Connect/name-absent stages and for custom commands.
fn service_step(
    runner: &dyn HelperRunner,
    settings: &StartupSettings,
    log: &mut Vec<String>,
    systemd: Option<&crate::systemd1::Systemd1>,
) -> (ServiceStep, bool) {
    if settings.service_status_cmd.is_empty() {
        log.push("service check skipped: STARTUP.SERVICE_STATUS_CMD is empty".to_string());
        return (ServiceStep::SkippedNoCommand, false);
    }
    //: the native status — Manager.GetUnit + the unit's
    // ActiveState/SubState (the is-active vocabulary, so the
    // Registry classification applies unchanged). The synthesized
    // Exit code follows the `systemctl is-active` contract (0 when
    // Active, 3 otherwise).
    if let (Some(client), Some(unit)) =
        (systemd, unit_from_status_cmd(&settings.service_status_cmd))
    {
        let (deadline, _) = crate::systemd1::Systemd1::budget_from(settings.command_timeout_s);
        match client.unit_states(&unit, deadline) {
            Ok((state, sub)) => {
                log.push(format!(
                    "[NATIVE] systemd1 ActiveState for {unit}: {state} ({sub})"
                ));
                let exit: i64 = if state == "active" { 0 } else { 3 };
                return classify_and_start(runner, settings, log, systemd, state, exit);
            }
            Err(crate::systemd1::SystemdError::NoSuchUnit) => {
                log.push(format!(
                    "[NATIVE] systemd1 reports no such unit {unit}; mapped to inactive \
                     (exit 3) — the is-active contract"
                ));
                return classify_and_start(
                    runner,
                    settings,
                    log,
                    systemd,
                    "inactive".to_string(),
                    3,
                );
            }
            Err(crate::systemd1::SystemdError::NameAbsent) => {
                log.push(format!(
                    "[FALLBACK] org.freedesktop.systemd1 not owned on the bus; using \
                     STARTUP.SERVICE_STATUS_CMD (target: {})",
                    settings
                        .service_status_cmd
                        .first()
                        .map(String::as_str)
                        .unwrap_or("<empty>")
                ));
            }
            Err(e) => {
                // A definite read failure or an uncertain read: never
                // Re-run through the command path (a duplicate read
                // Could mask the real outcome class).
                log.push(format!(
                    "[NATIVE] systemd1 status failed ({e}); preflight aborted — not retried"
                ));
                return (ServiceStep::SkippedNoCommand, true);
            }
        }
    }
    let out = runner.run(
        &settings.service_status_cmd,
        settings.command_timeout_s,
        &settings.helper_locale,
    );
    let state = out
        .stdout
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let exit = out.exit.unwrap_or(-1);
    if out.timed_out || out.spawn_failed {
        log.push(format!(
            "service check failed to run ({:?}); preflight aborted",
            out.stderr
        ));
        return (ServiceStep::SkippedNoCommand, true);
    }
    classify_and_start(runner, settings, log, systemd, state, i64::from(exit))
}

/// The shared classification + (eligible) start attempt. The state
/// String is the `is-active`/ActiveState vocabulary; the registry
/// Sets decide.: the start is native-first (StartUnit with
/// The "fail" job mode) when a client and a default-shaped start
/// Command exist; AccessDenied maps onto the EXISTING sudo
/// Escalation policy (the command path, plain then sudo on the
/// Permission markers); a dispatched-but-uncertain StartUnit is
/// NEVER re-run.
#[allow(clippy::too_many_arguments)]
fn classify_and_start(
    runner: &dyn HelperRunner,
    settings: &StartupSettings,
    log: &mut Vec<String>,
    systemd: Option<&crate::systemd1::Systemd1>,
    state: String,
    exit: i64,
) -> (ServiceStep, bool) {
    if exit == 0 && settings.service_active_states.contains(&state) {
        log.push(format!("bluetooth.service already {state}"));
        return (ServiceStep::Active, false);
    }
    if settings.service_transition_states.contains(&state) {
        log.push(format!(
            "bluetooth.service is {state}; continuing without a start request"
        ));
        return (ServiceStep::Transitioning, false);
    }
    let startable = settings.service_startable_states.contains(&state);
    if startable && settings.service_startable_exit_codes.contains(&exit) {
        if settings.service_start_cmd.is_empty() {
            log.push(format!(
                "bluetooth.service is {state} (exit {exit}) but STARTUP.SERVICE_START_CMD \
                 is empty; nothing started"
            ));
            return (ServiceStep::Transitioning, false);
        }
        //: the native StartUnit — `systemctl --no-ask-password
        // Start` makes the SAME D-Bus call (StartUnit never prompts;
        // Polkit denial surfaces as AccessDenied and routes onto the
        // Existing sudo policy below).
        if let (Some(client), Some(unit)) =
            (systemd, unit_from_start_cmd(&settings.service_start_cmd))
        {
            let (deadline, _) = crate::systemd1::Systemd1::budget_from(settings.command_timeout_s);
            match client.start_unit(&unit, deadline) {
                Ok(()) => {
                    log.push(format!(
                        "[NATIVE] systemd1 StartUnit accepted for {unit} (job mode fail)"
                    ));
                    return (ServiceStep::Started, false);
                }
                Err(crate::systemd1::SystemdError::NameAbsent) => {
                    log.push(format!(
                        "[FALLBACK] org.freedesktop.systemd1 not owned on the bus; using \
                         STARTUP.SERVICE_START_CMD (target: {})",
                        settings
                            .service_start_cmd
                            .first()
                            .map(String::as_str)
                            .unwrap_or("<empty>")
                    ));
                }
                Err(crate::systemd1::SystemdError::AccessDenied) => {
                    log.push(
                        "[FALLBACK] StartUnit AccessDenied; STARTUP.SERVICE_START_CMD with \
                         the sudo escalation policy"
                            .to_string(),
                    );
                }
                Err(e) => {
                    // A definite failure or a dispatched-but-uncertain
                    // Outcome: never re-run, never escalate.
                    log.push(format!(
                        "[NATIVE] StartUnit failed ({e}); not retried; preflight aborted"
                    ));
                    return (ServiceStep::SkippedNoCommand, true);
                }
            }
        }
        let started = run_with_sudo_retry(runner, &settings.service_start_cmd, settings);
        if started.exit == Some(0) {
            log.push(format!(
                "bluetooth.service was {state}; STARTUP.SERVICE_START_CMD ran"
            ));
            return (ServiceStep::Started, false);
        }
        log.push(format!(
            "STARTUP.SERVICE_START_CMD failed (exit {:?}, {:?}); preflight aborted",
            started.exit, started.stderr
        ));
        return (ServiceStep::SkippedNoCommand, true);
    }
    log.push(format!(
        "service check reported an unrecognized state {state:?} (exit {exit}); preflight \
         aborted — no blind elevated start"
    ));
    (ServiceStep::SkippedNoCommand, true)
}

/// The rfkill unblock step: soft blocks are cleared, hard blocks are
/// Reported and never touched.
fn rfkill_step(
    runner: &dyn HelperRunner,
    settings: &StartupSettings,
    rows: &[RfkillRow],
    native: &dyn NativeRfkill,
    log: &mut Vec<String>,
) -> (RfkillStep, bool) {
    if rows.is_empty() {
        log.push("no Bluetooth rfkill radios under STARTUP.RFKILL_SYSFS_DIR".to_string());
        return (RfkillStep::NoRadios, false);
    }
    let hard: Vec<&RfkillRow> = rows.iter().filter(|r| r.hard).collect();
    let soft: Vec<&RfkillRow> = rows.iter().filter(|r| !r.hard && r.soft).collect();
    if !hard.is_empty() {
        let names: Vec<&str> = hard.iter().map(|r| r.name.as_str()).collect();
        log.push(format!(
            "hardware hard block present ({names:?}); never overridden — flip the \
             physical switch"
        ));
        return (RfkillStep::HardBlockUntouched, false);
    }
    if soft.is_empty() {
        log.push("Bluetooth rfkill radios are not blocked".to_string());
        return (RfkillStep::NotBlocked, false);
    }
    if settings.rfkill_unblock_cmd.is_empty() {
        log.push(
            "a Bluetooth soft block is present but STARTUP.RFKILL_UNBLOCK_CMD is empty; \
             the block stays"
                .to_string(),
        );
        // An empty command DISABLES the unblock (the documented
        // Semantics are preserved: the native path does not bypass
        // The setting).
        return (RfkillStep::NotBlocked, true);
    }
    //: the native `/dev/rfkill` CHANGE_ALL first — the same
    // Implementation the controller uses. The command stays as the
    // Fallback for transport-stage open failures ONLY: a failed or
    // Short (uncertain) write is never re-run through it.
    match native.unblock_all() {
        crate::rfkill::RfkillWriteOutcome::Written => {
            log.push("Bluetooth soft block cleared natively (/dev/rfkill CHANGE_ALL)".to_string());
            return (RfkillStep::SoftBlockCleared, false);
        }
        crate::rfkill::RfkillWriteOutcome::OpenUnavailable(errno) => {
            log.push(format!(
                "[FALLBACK] native /dev/rfkill unavailable (open errno {errno:?}); using \
                 STARTUP.RFKILL_UNBLOCK_CMD (target: {})",
                settings
                    .rfkill_unblock_cmd
                    .first()
                    .map(String::as_str)
                    .unwrap_or("<empty>")
            ));
        }
        crate::rfkill::RfkillWriteOutcome::WriteFailed(_) => {
            log.push(
                "native /dev/rfkill write failed; not retried through the command fallback \
                 (uncertain-outcome rule); preflight aborted"
                    .to_string(),
            );
            return (RfkillStep::NotBlocked, true);
        }
    }
    let out = run_with_sudo_retry(runner, &settings.rfkill_unblock_cmd, settings);
    if out.exit == Some(0) {
        log.push("Bluetooth soft block cleared by STARTUP.RFKILL_UNBLOCK_CMD".to_string());
        return (RfkillStep::SoftBlockCleared, false);
    }
    log.push(format!(
        "STARTUP.RFKILL_UNBLOCK_CMD failed (exit {:?}, {:?}); preflight aborted",
        out.exit, out.stderr
    ));
    (RfkillStep::NotBlocked, true)
}

///: the native rfkill transport the preflight uses FIRST.
/// Tests substitute a fake; the production struct wraps the ONE
/// Shared CHANGE_ALL implementation (crate::rfkill).
pub trait NativeRfkill: Send {
    fn unblock_all(&self) -> crate::rfkill::RfkillWriteOutcome;
}

/// The production transport: the `/dev/rfkill` control node.
pub struct DevRfkill {
    path: PathBuf,
}

impl DevRfkill {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl NativeRfkill for DevRfkill {
    fn unblock_all(&self) -> crate::rfkill::RfkillWriteOutcome {
        crate::rfkill::change_all_bluetooth(&self.path, false)
    }
}

/// The full preflight against injected rows (tests) — the production
/// Entry is [`run_bluetooth_preflight`].
pub fn bluetooth_preflight(
    settings: &StartupSettings,
    runner: &dyn HelperRunner,
    rows: &[RfkillRow],
    native: &dyn NativeRfkill,
    systemd: Option<&crate::systemd1::Systemd1>,
) -> PreflightReport {
    let mut log = Vec::new();
    let (service, aborted_service) = service_step(runner, settings, &mut log, systemd);
    let (rfkill, aborted_rfkill) = if aborted_service {
        // The service half aborted: the rfkill half still runs (an
        // Unblock is harmless and may be exactly what a wedged
        // Service needs), but the report carries the abort.
        let (step, aborted) = rfkill_step(runner, settings, rows, native, &mut log);
        (step, aborted)
    } else {
        rfkill_step(runner, settings, rows, native, &mut log)
    };
    PreflightReport {
        service,
        rfkill,
        aborted: aborted_service || aborted_rfkill,
        log,
    }
}

/// The production entry: read the real rfkill rows and run the
/// Helpers on this host.
pub fn run_bluetooth_preflight(settings: &StartupSettings) -> PreflightReport {
    let rows = rfkill_rows(&settings.rfkill_sysfs_dir);
    let native = DevRfkill::new(settings.rfkill_device.clone());
    //: the native systemd1 client — the system bus, or the
    // ASHA_DBUS_ADDRESS integration-test hook (the same override the
    // Manager honors). A connect failure IS the documented
    // Transport-stage fallback: the service half runs the command
    // Path unchanged. Logged once, at subsystem initialization.
    let bus_address = std::env::var("ASHA_DBUS_ADDRESS").ok();
    let systemd = crate::systemd1::Systemd1::connect(bus_address.as_deref()).ok();
    if systemd.is_some() {
        tracing::info!("[WIRING] Startup service preflight: native systemd1 D-Bus path selected");
    } else {
        tracing::info!(
            "[WIRING] Startup service preflight: systemd1 connect failed; \
             STARTUP.SERVICE_*_CMD fallback path"
        );
    }
    bluetooth_preflight(settings, &SystemRunner, &rows, &native, systemd.as_ref())
}

// --------------------------------------- follow-up: pidfd waits

#[cfg(test)]
mod pidfd_tests;
#[cfg(test)]
mod tests;
