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
use std::time::{Duration, Instant};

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
    /// The process could not be spawned at all (command not found).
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
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(_) => {
                return HelperOutput {
                    exit: None,
                    stdout: String::new(),
                    stderr: format!("cannot run {program:?}"),
                    timed_out: false,
                    spawn_failed: true,
                }
            }
        };
        let timeout = Duration::from_secs_f64(timeout_s.clamp(0.001, 3600.0));
        // Follow-up: process-exit readiness is ONE bounded
        // Poll(2) on a pidfd — zero intermediate wake-ups while the
        // Helper runs (the 20 ms try_wait spin is history). The spin
        // Stays as the retained fallback (no pidfd / open failure).
        // The timeout kill+reap, the post-exit stream capture and
        // Every HelperOutput field are unchanged.
        let pid = child.id();
        let exited = match asha_core::pidfd::Pidfd::open(pid) {
            Some(fd) => fd.wait_exited(timeout),
            None => crate::controller::wait_exit_polling(&mut child, Instant::now() + timeout),
        };
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
            return HelperOutput {
                exit: None,
                stdout: String::new(),
                stderr: format!("{program:?} timed out"),
                timed_out: true,
                spawn_failed: false,
            };
        }
        match child.wait() {
            Ok(status) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut s) = child.stdout.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut stdout);
                }
                if let Some(mut s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut stderr);
                }
                HelperOutput {
                    exit: status.code(),
                    stdout,
                    stderr,
                    timed_out: false,
                    spawn_failed: false,
                }
            }
            Err(_) => HelperOutput {
                exit: None,
                stdout: String::new(),
                stderr: format!("{program:?} could not be waited on"),
                timed_out: false,
                spawn_failed: true,
            },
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

#[cfg(test)]
mod tests {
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report = bluetooth_preflight(
                    &settings(),
                    &runner,
                    &clear_rows(),
                    &native,
                    Some(&client),
                );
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
                let report =
                    bluetooth_preflight(&s, &runner, &clear_rows(), &native, Some(&client));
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
                let report =
                    bluetooth_preflight(&s, &runner, &clear_rows(), &native, Some(&client));
                assert_eq!(report.service, ServiceStep::Active);
                let calls = runner.calls.lock().unwrap();
                assert_eq!(calls.len(), 1, "custom shape: command path only");
                assert_eq!(calls[0][0], "busctl");
            }
        }
    }
}

// --------------------------------------- follow-up: pidfd waits

#[cfg(test)]
mod pidfd_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), script.into()]
    }

    #[test]
    fn a_normal_exit_reports_the_code_and_both_streams() {
        let out = SystemRunner.run(&sh("echo out; echo err 1>&2; exit 0"), 5.0, "C");
        assert_eq!(out.exit, Some(0));
        assert_eq!(out.stdout.trim(), "out");
        assert_eq!(out.stderr.trim(), "err");
        assert!(!out.timed_out && !out.spawn_failed);
    }

    #[test]
    fn an_unsuccessful_exit_reports_its_code() {
        let out = SystemRunner.run(&sh("exit 7"), 5.0, "C");
        assert_eq!(out.exit, Some(7));
        assert!(!out.timed_out && !out.spawn_failed);
    }

    #[test]
    fn a_live_helper_past_the_deadline_is_killed_and_reaped() {
        let t0 = Instant::now();
        let out = SystemRunner.run(&sh("sleep 5"), 0.5, "C");
        assert!(out.timed_out);
        assert_eq!(out.exit, None);
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_missing_program_is_a_spawn_failure() {
        let out = SystemRunner.run(&["/nonexistent/helper-xyz".to_string()], 5.0, "C");
        assert!(out.spawn_failed);
        assert!(!out.timed_out);
    }

    #[test]
    fn an_interrupted_wait_still_returns_the_childs_real_outcome() {
        // Cancellation/robustness: a stray caught signal EINTRs the
        // Mid-wait poll (the primitive retries with the remaining
        // Budget — exercised directly in asha-core's pidfd tests);
        // The helper's real outcome is still reported.
        let out = SystemRunner.run(&sh("sleep 1; exit 4"), 5.0, "C");
        assert_eq!(out.exit, Some(4));
        assert!(!out.timed_out);
    }
}
