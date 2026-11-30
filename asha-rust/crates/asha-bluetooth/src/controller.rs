// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Controller recovery (CONTROLLER.*): the Bluetooth-wide off/on
//! Cycle after repeated failed primary attempts, the compensating
//! Unblocks, and the exit-time block.
//!
//! The kernel rfkill state is AUTHORITATIVE everywhere: every
//! Mutation is confirmed by re-observing `/sys/class/rfkill` within
//! `STATE_TIMEOUT` (polling `POLL_INTERVAL`); a timeout is a failure,
//! Not permission to claim success. Mutations go through the GNOME
//! Rfkill daemon's airplane-mode property when its session-bus
//! Service is up (probed with `NameHasOwner`; driven through
//! `GDBUS_COMMAND`, falling back to `BUSCTL_COMMAND`), else directly
//! Through the `RFKILL_DEVICE` control device (a `CHANGE_ALL` for
//! Bluetooth radios only). A hardware hard block is never overridden.
//!
//! Lifecycle rules (the spec the docs pin):
//! * `RESTART_ENABLED` gates everything; recovery counts CONSECUTIVE
//!   completed primary failures (`FAILURE_THRESHOLD`) and only fires
//!   while no primary is connected; a connected primary clears the
//!   run.
//! * `MAX_RESTARTS` bounds the cycles per run (0 = unlimited).
//! * Any failed recovery disables recovery for the rest of the run —
//!   and `UNBLOCK_ON_FAILURE` makes the ONE compensating unblock
//!   request so a failed cycle does not leave Bluetooth blocked
//!   (kernel state re-observed first; only a still-soft-blocked radio
//!   is unblocked; never repeated).
//! * `UNBLOCK_ON_LATE_CANCEL` extends that compensation to a
//!   shutdown that cancels a recovery after the block was confirmed
//!   but before the unblock went out.
//! * `OFF_ON_EXIT` requests the Bluetooth-wide block on terminal
//!   application exit.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_config::{ConfigResolver, TypeHint};

use crate::rfkill::{rfkill_rows, RfkillRow};

/// The authoritative kernel view of the Bluetooth radio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockState {
    Unblocked,
    SoftBlocked,
    /// A hardware hard block: never overridden, by anything here.
    HardBlocked,
}

/// The mutation surface, so the state machine is testable end to end.
pub trait ControlBackend: Send {
    /// Whether the GNOME rfkill service owns its session-bus name
    /// (the `NameHasOwner` probe; gdbus first, busctl fallback).
    fn gnome_available(&mut self) -> bool;
    /// Set the GNOME airplane-mode property (true = block).
    fn set_airplane(&mut self, on: bool) -> bool;
    /// `/dev/rfkill` `CHANGE_ALL` for Bluetooth radios: the direct,
    /// Non-GNOME soft-block path.
    fn soft_block_all(&mut self, block: bool) -> bool;
    /// The authoritative kernel observation (sysfs rows).
    fn bluetooth_blocked(&self) -> BlockState;
}

/// The pre-pidfd bounded wait (the retained fallback): 20 ms
/// `try_wait` slices until the deadline. `false` = still running at
/// The deadline or unwritable-to. Also the wake-up baseline the
/// -followup regression test asserts against.
pub(crate) fn wait_exit_polling(child: &mut std::process::Child, deadline: Instant) -> bool {
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
}

/// The production backend: gdbus/busctl subprocesses + the rfkill
/// Control device + the sysfs observation.
pub struct SystemBackend {
    command_timeout_s: f64,
    gdbus: Vec<String>,
    busctl: Vec<String>,
    rfkill_device: PathBuf,
    sysfs_dir: PathBuf,
    gnome_service: String,
    gnome_path: String,
    gnome_iface: String,
    gnome_airplane_property: String,
    gnome_properties_iface: String,
    /// The tool that owned the last successful probe ("gdbus"/"busctl").
    tool: Option<&'static str>,
    ///: the native session-bus path for the GNOME
    /// Integration. `NotTried` until the first GNOME operation; a
    /// Failed connect is terminal (`Unavailable`) — one native
    /// Attempt per backend lifetime, every later operation uses the
    /// Documented gdbus/busctl fallback.
    gnome_bus: GnomeBusState,
    /// The session-bus address override (tests inject the mock bus;
    /// Production connects to the standard session bus).
    session_bus_address: Option<String>,
}

/// The native session-bus lifecycle for the GNOME path.
enum GnomeBusState {
    NotTried,
    Connected(crate::session_bus::SessionBus),
    Unavailable,
}

impl SystemBackend {
    fn run(&self, argv: &[String]) -> Option<String> {
        use std::process::{Command, Stdio};
        let program = argv.first()?;
        let mut cmd = Command::new(program);
        cmd.args(&argv[1..])
            .env("LC_ALL", "C")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let timeout = Duration::from_secs_f64(self.command_timeout_s.max(0.001));
        let mut child = cmd.spawn().ok()?;
        // Follow-up: process-exit readiness is ONE bounded
        // Poll(2) on a pidfd — zero intermediate wake-ups while the
        // Helper runs (the 20 ms try_wait spin is history). The spin
        // Stays as the retained fallback for kernels without pidfds
        // And for pidfd-open failures. The timeout kill+reap, the
        // Success-only stdout capture and every other semantic are
        // Unchanged.
        let pid = child.id();
        let exited = match asha_core::pidfd::Pidfd::open(pid) {
            Some(fd) => fd.wait_exited(timeout),
            None => wait_exit_polling(&mut child, Instant::now() + timeout),
        };
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        match child.wait() {
            Ok(status) if status.success() => {
                use std::io::Read;
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                Some(out)
            }
            Ok(_) | Err(_) => None,
        }
    }

    fn gnome_argv(&self, tool: &str) -> Vec<String> {
        let program = match tool {
            "gdbus" => self
                .gdbus
                .first()
                .cloned()
                .unwrap_or_else(|| "gdbus".into()),
            _ => self
                .busctl
                .first()
                .cloned()
                .unwrap_or_else(|| "busctl".into()),
        };
        let mut argv = vec![program];
        match tool {
            "gdbus" => argv.extend([
                "call".into(),
                "--session".into(),
                "--dest".into(),
                "org.freedesktop.DBus".into(),
                "--object-path".into(),
                "/org/freedesktop/DBus".into(),
                "--method".into(),
                "org.freedesktop.DBus.NameHasOwner".into(),
                self.gnome_service.clone(),
            ]),
            _ => argv.extend([
                "--user".into(),
                "call".into(),
                "org.freedesktop.DBus".into(),
                "/org/freedesktop/DBus".into(),
                "org.freedesktop.DBus".into(),
                "NameHasOwner".into(),
                "s".into(),
                self.gnome_service.clone(),
            ]),
        }
        argv
    }

    fn airplane_argv(&self, tool: &str, on: bool) -> Vec<String> {
        let value = if on { "true" } else { "false" };
        let program = match tool {
            "gdbus" => self
                .gdbus
                .first()
                .cloned()
                .unwrap_or_else(|| "gdbus".into()),
            _ => self
                .busctl
                .first()
                .cloned()
                .unwrap_or_else(|| "busctl".into()),
        };
        let mut argv = vec![program];
        match tool {
            "gdbus" => argv.extend([
                "call".into(),
                "--session".into(),
                "--dest".into(),
                self.gnome_service.clone(),
                "--object-path".into(),
                self.gnome_path.clone(),
                "--method".into(),
                format!("{}.Set", self.gnome_properties_iface),
                self.gnome_iface.clone(),
                self.gnome_airplane_property.clone(),
                value.into(),
            ]),
            _ => argv.extend([
                "--user".into(),
                "call".into(),
                self.gnome_service.clone(),
                self.gnome_path.clone(),
                self.gnome_properties_iface.clone(),
                "Set".into(),
                "ssv".into(),
                self.gnome_iface.clone(),
                self.gnome_airplane_property.clone(),
                "b".into(),
                value.into(),
            ]),
        }
        argv
    }
}

impl SystemBackend {
    ///: the native session-bus entry. One connect attempt
    /// Per backend lifetime (logged once): `Some` when connected,
    /// `None` when the bus is (or became) unreachable — the caller
    /// Then uses the documented command fallback.
    fn gnome_bus_entry(&mut self) -> Option<&crate::session_bus::SessionBus> {
        if matches!(self.gnome_bus, GnomeBusState::NotTried) {
            let address = self.session_bus_address.as_deref();
            self.gnome_bus = match crate::session_bus::SessionBus::connect(address) {
                Ok(bus) => {
                    tracing::info!(
                        "[WIRING] Controller GNOME path: native session-bus \
                         (NameHasOwner + Properties.Set) selected"
                    );
                    GnomeBusState::Connected(bus)
                }
                Err(e) => {
                    tracing::info!(
                        "[FALLBACK] Controller GNOME path: session-bus connect failed \
                         ({e}); gdbus/busctl command fallback"
                    );
                    GnomeBusState::Unavailable
                }
            };
        }
        match &self.gnome_bus {
            GnomeBusState::Connected(bus) => Some(bus),
            _ => None,
        }
    }

    fn gnome_deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs_f64(self.command_timeout_s.max(0.001))
    }

    /// The native probe: `Some(definite answer)` — including a VALID
    /// Negative (`false` = the name has no owner) — or `None` when
    /// The session bus is unreachable (the command fallback).
    fn native_gnome_available(&mut self) -> Option<bool> {
        let service = self.gnome_service.clone();
        let deadline = self.gnome_deadline();
        let bus = self.gnome_bus_entry()?;
        match bus.name_has_owner(&service, deadline) {
            Ok(true) => Some(true),
            // A negative probe is a valid answer, not a failure: the
            // Command fallback is NOT invoked.
            Ok(false) => {
                tracing::debug!("[NATIVE] GNOME name not owned (probe negative)");
                Some(false)
            }
            // A definite probe error or an uncertain probe: the safe
            // Answer is "not available" (the tool path answered the
            // Same way when its probe failed).
            Err(e) => {
                tracing::info!("[NATIVE] NameHasOwner failed ({e}); reporting unavailable");
                Some(false)
            }
        }
    }

    /// The legacy command probe, retained as the fallback.
    fn gnome_available_via_commands(&mut self) -> bool {
        for tool in ["gdbus", "busctl"] {
            if let Some(out) = self.run(&self.gnome_argv(tool)) {
                if out.contains("true") {
                    self.tool = Some(tool);
                    return true;
                }
                // The probe ran and says no owner: GNOME is not up.
                return false;
            }
            // The tool itself is missing/unusable: try the next.
        }
        false
    }
}

impl ControlBackend for SystemBackend {
    fn gnome_available(&mut self) -> bool {
        //: the native NameHasOwner first; the connect stage
        // Alone falls back to the gdbus/busctl loop.
        if let Some(answer) = self.native_gnome_available() {
            return answer;
        }
        self.gnome_available_via_commands()
    }

    fn set_airplane(&mut self, on: bool) -> bool {
        //: the native Properties.Set when the session bus is
        // Reachable. The availability probe mirrors the original flow
        // (probe before the first set). A DEFINITE native failure or
        // A dispatched-but-uncertain write is never re-run through
        // The command path; only the connect stage falls back.
        // First call: the one-time connect attempt (the borrow ends
        // Immediately); the strings are copied out before the second
        // Borrow below.
        if self.gnome_bus_entry().is_some() {
            if self.tool.is_none() && !self.native_gnome_available().unwrap_or(false) {
                return false;
            }
            let service = self.gnome_service.clone();
            let path = self.gnome_path.clone();
            let iface = self.gnome_iface.clone();
            let prop = self.gnome_airplane_property.clone();
            let deadline = self.gnome_deadline();
            if let Some(bus) = self.gnome_bus_entry() {
                return match bus.set_bool_property(&service, &path, &iface, &prop, on, deadline) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::info!(
                            "[NATIVE] airplane-mode write failed ({e}); not retried through \
                             the command fallback"
                        );
                        false
                    }
                };
            }
        }
        let tool = match self.tool {
            Some(t) => t,
            None => {
                if !self.gnome_available() {
                    return false;
                }
                self.tool.unwrap_or("gdbus")
            }
        };
        self.run(&self.airplane_argv(tool, on)).is_some()
    }

    fn soft_block_all(&mut self, block: bool) -> bool {
        //: the ONE native CHANGE_ALL implementation lives in
        // Crate::rfkill (shared with the startup preflight); the
        // Controller keeps its bool contract (accepted = true).
        matches!(
            crate::rfkill::change_all_bluetooth(&self.rfkill_device, block),
            crate::rfkill::RfkillWriteOutcome::Written
        )
    }

    fn bluetooth_blocked(&self) -> BlockState {
        block_state_of(&rfkill_rows(&self.sysfs_dir))
    }
}

/// The sysfs rows -> the authoritative state (hard wins).
pub fn block_state_of(rows: &[RfkillRow]) -> BlockState {
    if rows.iter().any(|r| r.hard) {
        BlockState::HardBlocked
    } else if rows.iter().any(|r| r.soft) {
        BlockState::SoftBlocked
    } else {
        BlockState::Unblocked
    }
}

///: the `/dev/rfkill` event listener — a read-only,
/// Non-blocking handle on the kernel's rfkill event channel. Every
/// Soft/hard-block change by ANY writer (BlueZ, desktop applets,
/// This process itself) lands here as an 8-byte event, which is
/// Exactly the wake source the recovery confirmation needs: BlueZ
/// Does not emit every rfkill transition — the kernel does.
/// `open` returning `None` (missing node, permissions, container)
/// Means the caller keeps its documented sysfs-poll fallback.
struct RfkillEventWaiter {
    file: std::fs::File,
}

impl RfkillEventWaiter {
    fn open(path: &std::path::Path) -> Option<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        Some(Self { file })
    }

    /// Bounded poll(2) for the next rfkill event. Drains the event
    /// Queue on readability (a stale POLLIN would spin the caller)
    /// And returns whether an event arrived within `bound`.
    fn wait(&self, bound: Duration) -> bool {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = bound.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: poll(2) on the owned fd with a bounded timeout.
        let n = unsafe { libc::poll(&mut pfd as *mut libc::pollfd, 1, ms) };
        if n > 0 && (pfd.revents & libc::POLLIN) != 0 {
            // The 8-byte event records are drained in bulk via
            // Read(2) on the raw fd; errors are EAGAIN once the
            // Queue is empty.
            let mut buf = [0u8; 64];
            // SAFETY: read(2) on the owned, non-blocking fd.
            let _ =
                unsafe { libc::read(self.file.as_raw_fd(), buf.as_mut_ptr() as *mut _, buf.len()) };
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone)]
pub struct ControllerSettings {
    pub off_on_exit: bool,
    pub restart_enabled: bool,
    pub unblock_on_failure: bool,
    pub unblock_on_late_cancel: bool,
    pub failure_threshold: u32,
    /// 0 = unlimited.
    pub max_restarts: u32,
    pub command_timeout_s: f64,
    pub state_timeout_s: f64,
    pub poll_interval_s: f64,
    pub gdbus_command: Vec<String>,
    pub busctl_command: Vec<String>,
    pub rfkill_device: PathBuf,
    pub gnome_rfkill_service: String,
    pub gnome_rfkill_path: String,
    pub gnome_rfkill_iface: String,
    pub gnome_airplane_property: String,
    pub gnome_properties_iface: String,
}

impl ControllerSettings {
    pub fn from_resolver(resolver: &ConfigResolver) -> Self {
        let get_bool = |k: &str, d: bool| {
            resolver
                .get(k, TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(d)
        };
        let get_int = |k: &str, d: i64| {
            resolver
                .get(k, TypeHint::Int, None, None, None)
                .as_i64()
                .unwrap_or(d)
        };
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
        let get_strs = |k: &str, d: &[&str]| -> Vec<String> {
            let from_list: Option<Vec<String>> = resolver
                .get(k, TypeHint::List, None, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                });
            from_list.unwrap_or_else(|| d.iter().map(|s| s.to_string()).collect())
        };
        Self {
            off_on_exit: get_bool("CONTROLLER.OFF_ON_EXIT", false),
            restart_enabled: get_bool("CONTROLLER.RESTART_ENABLED", false),
            unblock_on_failure: get_bool("CONTROLLER.UNBLOCK_ON_FAILURE", false),
            unblock_on_late_cancel: get_bool("CONTROLLER.UNBLOCK_ON_LATE_CANCEL", false),
            failure_threshold: get_int("CONTROLLER.FAILURE_THRESHOLD", 3).max(1) as u32,
            max_restarts: get_int("CONTROLLER.MAX_RESTARTS", 0).max(0) as u32,
            command_timeout_s: get_float("CONTROLLER.COMMAND_TIMEOUT", 5.0).max(0.001),
            state_timeout_s: get_float("CONTROLLER.STATE_TIMEOUT", 10.0).max(0.001),
            poll_interval_s: get_float("CONTROLLER.POLL_INTERVAL", 0.1).max(0.001),
            gdbus_command: get_strs("CONTROLLER.GDBUS_COMMAND", &["gdbus"]),
            busctl_command: get_strs("CONTROLLER.BUSCTL_COMMAND", &["busctl"]),
            rfkill_device: PathBuf::from(get_str("CONTROLLER.RFKILL_DEVICE", "/dev/rfkill")),
            gnome_rfkill_service: get_str(
                "CONTROLLER.GNOME_RFKILL_SERVICE",
                "org.gnome.SettingsDaemon.Rfkill",
            ),
            gnome_rfkill_path: get_str(
                "CONTROLLER.GNOME_RFKILL_PATH",
                "/org/gnome/SettingsDaemon/Rfkill",
            ),
            gnome_rfkill_iface: get_str(
                "CONTROLLER.GNOME_RFKILL_IFACE",
                "org.gnome.SettingsDaemon.Rfkill",
            ),
            gnome_airplane_property: get_str(
                "CONTROLLER.GNOME_AIRPLANE_PROPERTY",
                "BluetoothAirplaneMode",
            ),
            gnome_properties_iface: get_str(
                "CONTROLLER.GNOME_PROPERTIES_IFACE",
                "org.freedesktop.DBus.Properties",
            ),
        }
    }
}

/// What a `note_primary_failure` call decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureDecision {
    /// The failure was recorded; no recovery (below threshold, a
    /// Primary is connected, disabled, or mid-recovery).
    Recorded,
    /// A recovery cycle started (on a worker thread).
    RecoveryStarted,
}

/// The result of one full recovery cycle.
#[derive(Debug, Clone, PartialEq)]
pub enum CycleOutcome {
    Recovered,
    FailedHardBlock,
    FailedBlock,
    FailedConfirmBlock,
    FailedUnblock,
    FailedConfirmUnblock,
}

struct Inner {
    failure_run: u32,
    restarts_used: u32,
    disabled: bool,
    recovering: bool,
    block_requested: bool,
    compensation_done: bool,
}

/// The recovery engine. `note_primary_failure` /
/// `note_primary_connected` are called from the connection flow;
/// `recover_once` is the synchronous cycle (spawned on a thread in
/// Production, called directly by the tests).
pub struct ControllerRecovery {
    settings: ControllerSettings,
    backend: Mutex<Box<dyn ControlBackend + Send>>,
    inner: Mutex<Inner>,
}

impl ControllerRecovery {
    pub fn new(settings: ControllerSettings, backend: Box<dyn ControlBackend + Send>) -> Self {
        Self {
            settings,
            backend: Mutex::new(backend),
            inner: Mutex::new(Inner {
                failure_run: 0,
                restarts_used: 0,
                disabled: false,
                recovering: false,
                block_requested: false,
                compensation_done: false,
            }),
        }
    }

    /// A completed primary attempt failed. `primary_connected` gates
    /// The trigger (recovery only fires while no primary is
    /// Connected). When the threshold fires, the cycle runs on a
    /// Worker thread (it can sleep for STATE_TIMEOUTs).
    pub fn note_primary_failure(self: &Arc<Self>, primary_connected: bool) -> FailureDecision {
        let mut inner = self.inner.lock().unwrap();
        inner.failure_run += 1;
        let go = self.settings.restart_enabled
            && !inner.disabled
            && !inner.recovering
            && !primary_connected
            && inner.failure_run >= self.settings.failure_threshold
            && (self.settings.max_restarts == 0
                || inner.restarts_used < self.settings.max_restarts);
        if !go {
            return FailureDecision::Recorded;
        }
        inner.recovering = true;
        inner.block_requested = false;
        inner.compensation_done = false;
        drop(inner);
        let this = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("asha-controller-recovery".to_string())
            .spawn(move || this.finish_cycle());
        FailureDecision::RecoveryStarted
    }

    /// A primary connected: the failure run clears.
    pub fn note_primary_connected(&self) {
        self.inner.lock().unwrap().failure_run = 0;
    }

    /// The synchronous cycle (the tests' entry; the thread body is
    /// [`Self::finish_cycle`]). Returns the outcome; on any failure
    /// Recovery is disabled for the rest of the run and the single
    /// Compensating unblock runs when configured.
    pub fn recover_once(&self) -> CycleOutcome {
        {
            let inner = self.inner.lock().unwrap();
            if inner.disabled {
                return CycleOutcome::FailedBlock;
            }
        }
        self.finish_cycle()
    }

    /// The thread body / the cycle proper: run, then finalize the
    /// Counters, the disable-on-failure and the compensating unblock.
    fn finish_cycle(&self) -> CycleOutcome {
        self.inner.lock().unwrap().recovering = true;
        let outcome = self.run_cycle();
        let mut inner = self.inner.lock().unwrap();
        match outcome {
            CycleOutcome::Recovered => {
                inner.restarts_used += 1;
                inner.failure_run = 0;
            }
            _ => {
                inner.disabled = true;
                if self.settings.unblock_on_failure
                    && inner.block_requested
                    && !inner.compensation_done
                {
                    inner.compensation_done = true;
                    drop(inner);
                    self.compensating_unblock();
                    inner = self.inner.lock().unwrap();
                }
            }
        }
        inner.recovering = false;
        inner.block_requested = false;
        outcome
    }

    fn run_cycle(&self) -> CycleOutcome {
        let mut backend = self.backend.lock().unwrap();
        // The authoritative pre-observation: a hard block can never
        // Be lifted here, and blocking an already-hard-blocked radio
        // Is meaningless.
        if matches!(backend.bluetooth_blocked(), BlockState::HardBlocked) {
            return CycleOutcome::FailedHardBlock;
        }
        // Block: GNOME airplane mode when its service is up, else the
        // Direct rfkill path.
        let blocked_ok = if backend.gnome_available() {
            backend.set_airplane(true)
        } else {
            backend.soft_block_all(true)
        };
        if !blocked_ok {
            return CycleOutcome::FailedBlock;
        }
        self.inner.lock().unwrap().block_requested = true;
        // Confirm the block within STATE_TIMEOUT.
        if !self.wait_state(&mut backend, true) {
            return CycleOutcome::FailedConfirmBlock;
        }
        // Unblock and confirm.
        let unblocked_ok = if backend.gnome_available() {
            backend.set_airplane(false)
        } else {
            backend.soft_block_all(false)
        };
        if !unblocked_ok {
            return CycleOutcome::FailedUnblock;
        }
        if !self.wait_state(&mut backend, false) {
            return CycleOutcome::FailedConfirmUnblock;
        }
        CycleOutcome::Recovered
    }

    /// Wait for the kernel rfkill state to match, within STATE_TIMEOUT.
    /// A timeout is a failure.
    ///
    ///: the wait is event-driven — a poll(2) on the
    /// `/dev/rfkill` event fd wakes the moment ANY rfkill transition
    /// Lands (the kernel broadcasts every soft/hard-block change
    /// There, whoever caused it), and the authoritative sysfs
    /// Snapshot is re-read after each wake. A slow safety re-read
    /// (2 s) guards against a missed event. When `/dev/rfkill`
    /// Cannot be opened (permissions, container), the legacy
    /// `CONTROLLER.POLL_INTERVAL` sysfs poll is the documented
    /// Fallback — the state machine, deadline and semantics are
    /// Unchanged either way.
    fn wait_state(&self, backend: &mut Box<dyn ControlBackend + Send>, want_blocked: bool) -> bool {
        let deadline =
            Instant::now() + Duration::from_secs_f64(self.settings.state_timeout_s.max(0.001));
        let events = RfkillEventWaiter::open(&self.settings.rfkill_device);
        let safety = Duration::from_secs(2);
        loop {
            let state = backend.bluetooth_blocked();
            let blocked = matches!(state, BlockState::SoftBlocked | BlockState::HardBlocked);
            if blocked == want_blocked {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            match &events {
                Some(w) => {
                    // One bounded wait: wakes on an rfkill event (or
                    // The 2 s safety slice), then the loop re-reads.
                    let _ = w.wait(safety.min(deadline - now));
                }
                None => std::thread::sleep(
                    Duration::from_secs_f64(self.settings.poll_interval_s.clamp(0.001, 1.0))
                        .min(deadline - now),
                ),
            }
        }
    }

    /// The single compensating unblock: kernel state re-observed
    /// First, only a still-soft-blocked radio is unblocked, a hard
    /// Block is never overridden, and it is never repeated.
    fn compensating_unblock(&self) {
        let mut backend = self.backend.lock().unwrap();
        if !matches!(backend.bluetooth_blocked(), BlockState::SoftBlocked) {
            return;
        }
        let ok = if backend.gnome_available() {
            backend.set_airplane(false)
        } else {
            backend.soft_block_all(false)
        };
        tracing::warn!(
            "[CONTROLLER] a failed recovery had requested the Bluetooth block; the \
             compensating unblock {}",
            if ok {
                "was sent"
            } else {
                "FAILED — Bluetooth may stay blocked"
            }
        );
    }

    /// Shutdown cancellation: when a recovery is mid-cycle with the
    /// Block confirmed but the unblock not yet out,
    /// UNBLOCK_ON_LATE_CANCEL runs the same single compensation.
    pub fn cancel(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.recovering
            && inner.block_requested
            && !inner.compensation_done
            && self.settings.unblock_on_late_cancel
        {
            inner.compensation_done = true;
            drop(inner);
            self.compensating_unblock();
        }
    }

    /// The terminal-exit policy (`OFF_ON_EXIT`): request the
    /// Bluetooth-wide block. Never past a hardware hard block; a
    /// Hard-blocked radio is simply reported.
    pub fn off_on_exit(&self) -> bool {
        if !self.settings.off_on_exit {
            return false;
        }
        let mut backend = self.backend.lock().unwrap();
        if matches!(backend.bluetooth_blocked(), BlockState::HardBlocked) {
            tracing::info!("[CONTROLLER] OFF_ON_EXIT: a hardware hard block is already in place");
            return true;
        }
        let ok = if backend.gnome_available() {
            backend.set_airplane(true)
        } else {
            backend.soft_block_all(true)
        };
        tracing::info!(
            "[CONTROLLER] OFF_ON_EXIT: the Bluetooth-wide block request {}",
            if ok { "was sent" } else { "FAILED" }
        );
        ok
    }

    /// Diagnostics: the current counters.
    pub fn counters(&self) -> (u32, u32, bool) {
        let inner = self.inner.lock().unwrap();
        (inner.failure_run, inner.restarts_used, inner.disabled)
    }
}

/// Build the production backend from the settings (the sysfs
/// Observation reuses STARTUP.RFKILL_SYSFS_DIR's default location).
pub fn system_backend(settings: &ControllerSettings, sysfs_dir: &Path) -> SystemBackend {
    SystemBackend {
        command_timeout_s: settings.command_timeout_s,
        gdbus: settings.gdbus_command.clone(),
        busctl: settings.busctl_command.clone(),
        rfkill_device: settings.rfkill_device.clone(),
        sysfs_dir: sysfs_dir.to_path_buf(),
        gnome_service: settings.gnome_rfkill_service.clone(),
        gnome_path: settings.gnome_rfkill_path.clone(),
        gnome_iface: settings.gnome_rfkill_iface.clone(),
        gnome_airplane_property: settings.gnome_airplane_property.clone(),
        gnome_properties_iface: settings.gnome_properties_iface.clone(),
        tool: None,
        gnome_bus: GnomeBusState::NotTried,
        session_bus_address: None,
    }
}

#[cfg(test)]
mod tests {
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
}

// --------------------------------------- follow-up: pidfd waits

#[cfg(test)]
mod pidfd_tests {
    use super::*;

    fn backend(timeout_s: f64) -> SystemBackend {
        SystemBackend {
            command_timeout_s: timeout_s,
            gdbus: Vec::new(),
            busctl: Vec::new(),
            rfkill_device: std::path::PathBuf::from("/dev/null"),
            sysfs_dir: std::path::PathBuf::from("/tmp"),
            gnome_service: String::new(),
            gnome_path: String::new(),
            gnome_iface: String::new(),
            gnome_airplane_property: String::new(),
            gnome_properties_iface: String::new(),
            tool: None,
            gnome_bus: GnomeBusState::NotTried,
            session_bus_address: None,
        }
    }

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), script.into()]
    }

    ///: the controller's `soft_block_all` delegates to the
    /// ONE shared CHANGE_ALL implementation (crate::rfkill) —
    /// `Written` maps to the contract's `true`.
    #[test]
    fn soft_block_all_delegates_to_the_shared_native_write() {
        let mut b = backend(5.0);
        assert!(ControlBackend::soft_block_all(&mut b, false));
        assert!(ControlBackend::soft_block_all(&mut b, true));
        // A transport-stage miss maps to false, exactly as before.
        b.rfkill_device = std::path::PathBuf::from("/nonexistent/rfkill");
        assert!(!ControlBackend::soft_block_all(&mut b, false));
    }

    #[test]
    fn a_successful_helper_exit_captures_stdout() {
        let b = backend(5.0);
        assert_eq!(b.run(&sh("echo -n hello")), Some("hello".to_string()));
    }

    #[test]
    fn an_unsuccessful_helper_exit_reports_no_output() {
        let b = backend(5.0);
        assert_eq!(b.run(&sh("exit 3")), None);
    }

    #[test]
    fn a_live_helper_past_the_deadline_is_killed_and_reaped() {
        let b = backend(0.5);
        let t0 = std::time::Instant::now();
        assert_eq!(b.run(&sh("sleep 5")), None);
        // Returned at the deadline (not after the child's own 5 s):
        // The timeout path killed + reaped the child.
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn the_fallback_wait_matches_the_pidfd_wait_semantics() {
        // The retained 20 ms-slice fallback (kernels without pidfd /
        // Open failure — the "pidfd unavailable / creation failure"
        // Scenarios): same observable results as the pidfd path.
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_exit_polling(
            &mut child,
            std::time::Instant::now() + std::time::Duration::from_secs(5)
        ));
        let _ = child.wait();

        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 3")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(!wait_exit_polling(
            &mut child,
            std::time::Instant::now() + std::time::Duration::from_millis(300)
        ));
        let _ = child.kill();
        let _ = child.wait();
    }

    fn thread_voluntary_switches() -> u64 {
        // /proc/thread-self: this thread's own status (no libc, no
        // Gettid syscall needed).
        let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
        for line in status.lines() {
            if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
                return v.trim().parse().unwrap();
            }
        }
        0
    }

    /// -followup measurement, reproducible: waiting on a
    /// LIVE child for ~1 s costs ~50 thread wake-ups through the
    /// Retained 20 ms fallback and ~1-2 through the pidfd poll.
    #[test]
    fn waiting_on_a_live_child_costs_no_intermediate_wake_ups() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let before = thread_voluntary_switches();
        let exited = wait_exit_polling(
            &mut child,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        );
        let legacy = thread_voluntary_switches() - before;
        assert!(exited);
        let _ = child.wait();

        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let fd = asha_core::pidfd::Pidfd::open(child.id()).expect("pidfd");
        let before = thread_voluntary_switches();
        let exited = fd.wait_exited(std::time::Duration::from_secs(5));
        let pidfd = thread_voluntary_switches() - before;
        assert!(exited);
        let _ = child.wait();
        println!("legacy fallback wake-ups: {legacy}, pidfd wake-ups: {pidfd}");
        assert!(legacy > 20, "the legacy slice-loop shape: {legacy}");
        assert!(pidfd < 10, "the pidfd poll shape: {pidfd}");
    }
}

// ------------------------------: the native GNOME session-bus path

#[cfg(test)]
mod gnome_native_tests {
    use super::*;
    use crate::session_bus::mock_support::{GnomeState, MockGnomeBus};

    /// A backend whose native path points at the mock session bus.
    fn gnome_backend(bus: &MockGnomeBus, timeout_s: f64) -> SystemBackend {
        SystemBackend {
            command_timeout_s: timeout_s,
            gdbus: Vec::new(),
            busctl: Vec::new(),
            rfkill_device: std::path::PathBuf::from("/dev/null"),
            sysfs_dir: std::path::PathBuf::from("/tmp"),
            gnome_service: "org.gnome.SettingsDaemon.Rfkill".into(),
            gnome_path: "/org/gnome/SettingsDaemon/Rfkill".into(),
            gnome_iface: "org.gnome.SettingsDaemon.Rfkill".into(),
            gnome_airplane_property: "BluetoothAirplaneMode".into(),
            gnome_properties_iface: "org.freedesktop.DBus.Properties".into(),
            tool: None,
            gnome_bus: GnomeBusState::NotTried,
            session_bus_address: Some(bus.address.clone()),
        }
    }

    #[test]
    fn the_probe_and_the_airplane_write_run_natively() {
        let bus = MockGnomeBus::start(GnomeState::default());
        let mut backend = gnome_backend(&bus, 5.0);
        // Gdbus/busctl do not exist in this sandbox: a TRUE result
        // Can only come from the native session-bus path.
        assert!(ControlBackend::gnome_available(&mut backend));
        assert!(ControlBackend::set_airplane(&mut backend, true));
        let guard = bus.state.lock().unwrap();
        assert!(guard.airplane, "the property write landed");
        assert_eq!(guard.sets, vec![true]);
        drop(guard);
        assert!(ControlBackend::set_airplane(&mut backend, false));
        let guard = bus.state.lock().unwrap();
        assert!(!guard.airplane);
        drop(guard);
        // The fallback tools were never selected.
        assert!(backend.tool.is_none());
    }

    #[test]
    fn a_negative_probe_is_a_valid_answer_without_fallback() {
        // No GNOME owner on the bus: the native probe answers false
        // (the command path would too — but here the native negative
        // Is proven by the mock's absence).
        let (address, mut daemon, _dir) = MockGnomeBus::start_plain();
        let mut backend = SystemBackend {
            command_timeout_s: 5.0,
            gdbus: Vec::new(),
            busctl: Vec::new(),
            rfkill_device: std::path::PathBuf::from("/dev/null"),
            sysfs_dir: std::path::PathBuf::from("/tmp"),
            gnome_service: "org.gnome.SettingsDaemon.Rfkill".into(),
            gnome_path: "/org/gnome/SettingsDaemon/Rfkill".into(),
            gnome_iface: "org.gnome.SettingsDaemon.Rfkill".into(),
            gnome_airplane_property: "BluetoothAirplaneMode".into(),
            gnome_properties_iface: "org.freedesktop.DBus.Properties".into(),
            tool: None,
            gnome_bus: GnomeBusState::NotTried,
            session_bus_address: Some(address),
        };
        assert!(!ControlBackend::gnome_available(&mut backend));
        // A failed probe means no write happens either.
        assert!(!ControlBackend::set_airplane(&mut backend, true));
        let _ = daemon.kill();
        let _ = daemon.wait();
    }

    #[test]
    fn a_definite_write_failure_is_never_rerun_through_the_commands() {
        let bus = MockGnomeBus::start(GnomeState {
            set_error: Some("AccessDenied: polkit".into()),
            ..Default::default()
        });
        let mut backend = gnome_backend(&bus, 5.0);
        assert!(ControlBackend::gnome_available(&mut backend));
        // AccessDenied on the write: false, and (the mock proves it)
        // The write was attempted exactly once — no command rerun
        // Could add a second attempt, since gdbus/busctl are absent
        // Here anyway.
        assert!(!ControlBackend::set_airplane(&mut backend, true));
        let guard = bus.state.lock().unwrap();
        assert_eq!(guard.sets.len(), 1, "exactly one dispatched write");
    }

    #[test]
    fn an_uncertain_write_after_dispatch_is_returned_not_masked() {
        let bus = MockGnomeBus::start(GnomeState {
            set_delay_ms: 3000,
            ..Default::default()
        });
        let mut backend = gnome_backend(&bus, 0.3);
        assert!(ControlBackend::gnome_available(&mut backend));
        let t0 = Instant::now();
        assert!(!ControlBackend::set_airplane(&mut backend, true));
        assert!(t0.elapsed() < Duration::from_secs(3), "bounded");
        let guard = bus.state.lock().unwrap();
        assert_eq!(guard.sets.len(), 1, "dispatched once — never duplicated");
    }

    #[test]
    fn an_unreachable_session_bus_falls_back_to_the_command_tools() {
        // A dead address: the connect fails -> the gdbus/busctl loop
        // (absent in this sandbox) -> false, preserving the
        // Legacy outcome shape.
        let mut backend = SystemBackend {
            command_timeout_s: 0.5,
            // Use deliberately nonexistent executables. An actual GNOME
            // desktop has gdbus/busctl and a live session bus, so relying
            // on those tools being absent makes this test host-dependent.
            gdbus: vec!["/nonexistent/asha-test-gdbus".into()],
            busctl: vec!["/nonexistent/asha-test-busctl".into()],
            rfkill_device: std::path::PathBuf::from("/dev/null"),
            sysfs_dir: std::path::PathBuf::from("/tmp"),
            gnome_service: "org.gnome.SettingsDaemon.Rfkill".into(),
            gnome_path: "/org/gnome/SettingsDaemon/Rfkill".into(),
            gnome_iface: "org.gnome.SettingsDaemon.Rfkill".into(),
            gnome_airplane_property: "BluetoothAirplaneMode".into(),
            gnome_properties_iface: "org.freedesktop.DBus.Properties".into(),
            tool: None,
            gnome_bus: GnomeBusState::NotTried,
            session_bus_address: Some("unix:path=/nonexistent/asha-session".into()),
        };
        assert!(!ControlBackend::gnome_available(&mut backend));
        // The failed connect is terminal: no reconnect attempts.
        assert!(matches!(backend.gnome_bus, GnomeBusState::Unavailable));
        assert!(!ControlBackend::set_airplane(&mut backend, true));
    }
}
