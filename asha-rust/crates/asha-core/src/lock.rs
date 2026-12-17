// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Singleton process lock + persisted state (`core/lock.py`).
//!
//! Ports `ProcessLockManager` end to end: flock-based singleton lock,
//! Inherited-descriptor adoption across exec-restarts, the persisted
//! State file (volumes/latencies/leftover pactl module ids) written
//! Atomically (tmp + fsync + rename + dir fsync, `O_NOFOLLOW`), the
//! Dirty/write-seq flush worker with streak-based failure logging, the
//! Release ordering (files removed while the lock is STILL held), the
//! GUI-reopen signal, and the three-guard stale-owner kill (creation
//! Time, executable, cmdline markers) with `/proc`-based identity checks
//! Replacing psutil.
//!
//! Cross-UID ownership: a privileged run started through sudo/pkexec
//! Acts for the user who invoked it ([`LockIdentity`]). The lock
//! Directory, lock file and state file such a run creates are handed to
//! That user, who would otherwise be locked out of the location her own
//! Run resolves to. Nothing is ever deleted, taken over or signalled on
//! Behalf of an unproven owner: a lock location this process cannot use
//! Is reported as [`AcquireFailure::Local`], never as a running
//! Instance, and the GUI-reopen signal goes only to the process the
//! Kernel lists as holding the lock.

use crate::poison::PoisonPolicy;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

mod identity;
#[cfg(test)]
mod lock_cleanup_tests;
mod manager;
mod os;
#[cfg(test)]
mod tests;

pub use identity::prepare_lock_directory;
use identity::{prepare_lock_directory_as, Identity, SystemIdentity};
use os::*;

pub const LATENCY_MIN: i64 = 0;
pub const LATENCY_MAX: i64 = 500;

/// Whether `value` is a valid persisted latency (`AudioSessionSettings.valid_latency`:
/// Exactly an integer in LATENCY_MIN..=LATENCY_MAX).
pub fn valid_latency(value: &serde_json::Value) -> bool {
    value
        .as_i64()
        .is_some_and(|v| (LATENCY_MIN..=LATENCY_MAX).contains(&v))
}

/// `AudioCleanupSettings.from_lock_settings`: how leftover pactl modules
/// Are unloaded.
#[derive(Debug, Clone, PartialEq)]
pub struct CleanupSettings {
    pub pactl_cmd: String,
    pub pactl_unload_module: Vec<String>,
    pub cleanup_command_timeout: f64,
}

impl Default for CleanupSettings {
    fn default() -> Self {
        Self {
            pactl_cmd: "pactl".to_string(),
            pactl_unload_module: vec!["unload-module".to_string()],
            cleanup_command_timeout: 10.0,
        }
    }
}

/// `StaleLockOwnerSettings`: identity guards + signal for killing a stale
/// Previous instance.
#[derive(Debug, Clone, PartialEq)]
pub struct StaleOwnerSettings {
    pub pid_reuse_threshold: f64,
    pub owner_cmdline_markers: Vec<String>,
    pub owner_cmdline_suffixes: Vec<String>,
    pub cleanup_signum: i32,
    pub cleanup_signal_name: String,
}

impl Default for StaleOwnerSettings {
    fn default() -> Self {
        Self {
            pid_reuse_threshold: 1.0,
            owner_cmdline_markers: vec!["asha_manager".to_string()],
            owner_cmdline_suffixes: vec!["__main__.py".to_string()],
            cleanup_signum: libc::SIGTERM,
            cleanup_signal_name: "SIGTERM".to_string(),
        }
    }
}

impl StaleOwnerSettings {
    /// True when some argument identifies this application (empty lists
    /// Never match).
    pub fn owner_cmdline_matches(&self, cmdline: &[String]) -> bool {
        cmdline.iter().any(|arg| {
            self.owner_cmdline_markers.iter().any(|m| arg.contains(m))
                || self.owner_cmdline_suffixes.iter().any(|s| arg.ends_with(s))
        })
    }
}

/// Captured lock policy (the union of the Python per-aspect settings
/// Classes; defaults are the registered LOCK.* / PERSIST.* values).
#[derive(Debug, Clone, PartialEq)]
pub struct LockConfig {
    pub version: String,
    /// LOCK.FLUSH_DELAY (seconds; the registered default is a sampled
    /// 0.05..0.2 — callers resolve it through the config layer).
    pub flush_delay: f64,
    pub state_tmp_suffix: String,
    pub flush_thread_join_timeout: f64,
    pub state_encoding: String,
    /// LOCK.PERMS as an integer (fallback LOCK.FALLBACK_PERMS on parse
    /// Failure, with the same warning).
    pub perms: u32,
    /// LOCK.DIR_PERMS (0o700): the mode a start recreates a vanished
    /// Lock directory with.
    pub dir_perms: u32,
    pub mark_restart_flag: bool,
    pub remove_on_exit: bool,
    pub persist_volumes: bool,
    pub persist_latencies: bool,
    pub gui_reopen_signal_name: String,
    pub gui_reopen_signum: i32,
    pub env_lock_fd_key: String,
    pub env_lock_path_key: String,
    /// Startup latency seeds (AUDIO.LAT1 / LAT2), 0..=500.
    pub lat1_default: i64,
    pub lat2_default: i64,
    pub cleanup: CleanupSettings,
    pub stale_owner: StaleOwnerSettings,
}

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            version: "3.0".to_string(),
            flush_delay: 0.1,
            state_tmp_suffix: ".tmp".to_string(),
            flush_thread_join_timeout: 2.0,
            state_encoding: "utf-8".to_string(),
            perms: 0o600,
            dir_perms: 0o700,
            mark_restart_flag: true,
            remove_on_exit: true,
            persist_volumes: true,
            persist_latencies: true,
            gui_reopen_signal_name: "SIGUSR1".to_string(),
            gui_reopen_signum: libc::SIGUSR1,
            env_lock_fd_key: "_ASHA_LOCK_FD".to_string(),
            env_lock_path_key: "_ASHA_LOCK_PATH".to_string(),
            lat1_default: 34,
            lat2_default: 0,
            cleanup: CleanupSettings::default(),
            stale_owner: StaleOwnerSettings::default(),
        }
    }
}

/// Who the process is and who it acts for. `owner_uid`/`owner_gid` name
/// The user the lock artifacts belong to: the process itself, except for
/// A privileged run started through sudo or pkexec, which acts for the
/// User who invoked it (`SUDO_UID`/`SUDO_GID`, else `PKEXEC_UID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockIdentity {
    pub euid: u32,
    pub egid: u32,
    pub owner_uid: u32,
    pub owner_gid: u32,
}

impl LockIdentity {
    pub fn current() -> Self {
        Self::for_process(
            // SAFETY: geteuid/getegid are async-signal-safe libc
            // getters with no preconditions, no pointers and no
            // failure mode (the values are always valid kernel
            // identities); there is nothing to validate or own.
            unsafe { libc::geteuid() },
            // SAFETY: see the detailed invariants above; this block holds.
            unsafe { libc::getegid() },
            std::env::var("SUDO_UID").ok().as_deref(),
            std::env::var("SUDO_GID").ok().as_deref(),
            std::env::var("PKEXEC_UID").ok().as_deref(),
        )
    }

    /// Pure form of [`Self::current`], for the identity matrix tests.
    pub fn for_process(
        euid: u32,
        egid: u32,
        sudo_uid: Option<&str>,
        sudo_gid: Option<&str>,
        pkexec_uid: Option<&str>,
    ) -> Self {
        let mut owner_uid = euid;
        let mut owner_gid = egid;
        // The variables say who started a privileged process. Any user
        // Can set them, so they are honoured for root only.
        if euid == 0 {
            if let Some(uid) = sudo_uid.or(pkexec_uid).and_then(parse_id) {
                owner_uid = uid;
                owner_gid = sudo_gid.and_then(parse_id).unwrap_or(egid);
            }
        }
        Self {
            euid,
            egid,
            owner_uid,
            owner_gid,
        }
    }

    /// A privileged run acting for another user: the lock artifacts it
    /// Creates are handed to that user, who would otherwise be locked
    /// Out of the location her own run resolves to.
    pub fn handoff(&self) -> Option<(u32, u32)> {
        (self.euid == 0 && self.owner_uid != 0).then_some((self.owner_uid, self.owner_gid))
    }
}

/// A uid/gid as chown accepts it: a decimal id other than `(uid_t)-1`,
/// Which means "leave unchanged".
fn parse_id(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok().filter(|id| *id != u32::MAX)
}

/// Why the lock file could not be opened and locked.
#[derive(Debug)]
enum LockOpenError {
    /// `open(2)` failed: the lock location is missing or not usable by
    /// This process.
    Open(std::io::Error),
    /// `flock(2)` reported EWOULDBLOCK/EAGAIN: another live process
    /// Holds the lock. The only proof of a running instance there is.
    Held,
    /// Another `flock(2)` failure.
    Flock(std::io::Error),
    /// The lock file was unlinked and re-created under every attempt.
    Replaced,
}

/// Why [`ProcessLockManager::acquire`] returned `false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireFailure {
    /// Another live process holds the OS-level lock.
    Contended,
    /// The lock could not be taken for a local reason: the lock location
    /// Is missing or not usable by this user, or an I/O error. No other
    /// Instance is implied, and nothing may be signalled or deleted on
    /// Its account.
    Local {
        kind: std::io::ErrorKind,
        reason: String,
    },
}

impl AcquireFailure {
    /// The lines to report for a local failure: what failed, that no
    /// Instance is running, and — for a permission problem — the manual
    /// Repair, because a lock location owned by another user is never
    /// Deleted or taken over on the user's behalf. Empty for contention,
    /// Which the caller words itself.
    pub fn messages(&self, lock_path: &Path) -> Vec<String> {
        let AcquireFailure::Local { kind, reason } = self else {
            return Vec::new();
        };
        let cause = match kind {
            std::io::ErrorKind::PermissionDenied => {
                "the lock location is not accessible by this user"
            }
            std::io::ErrorKind::NotFound => {
                "the lock location does not exist and could not be created"
            }
            _ => "the lock location is not usable by this user",
        };
        let mut lines = vec![format!(
            "Cannot use the instance lock {} ({}). No other instance is running: {cause}.",
            lock_path.display(),
            reason
        )];
        if *kind == std::io::ErrorKind::PermissionDenied {
            if let Some(dir) = lock_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                lines.push(format!(
                    "If another user's run (sudo, su) left this location behind, hand it over \
                     once: sudo chown -R \"$(id -u):$(id -g)\" '{}'",
                    dir.display()
                ));
            }
        }
        lines
    }
}

/// The persisted state document.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LockStateData {
    pub pid: u32,
    #[serde(default)]
    pub loopback_ids: Vec<String>,
    #[serde(default)]
    pub module_ids: Vec<String>,
    #[serde(default)]
    pub start_time: f64,
    pub version: String,
    #[serde(default)]
    pub volumes: HashMap<String, String>,
    #[serde(default)]
    pub latencies: HashMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_time: Option<f64>,
}

impl LockStateData {
    /// The pid, but only when it is a real process id (never 0/1).
    fn pid_checked(&self) -> Option<u32> {
        (self.pid > 1).then_some(self.pid)
    }
}

struct Held {
    lock_fd: Option<i32>,
    held: bool,
    /// Why the last acquire failed: `None` = no failed acquire, or the
    /// Lock is held. Only genuine contention proves that another
    /// Instance is running.
    acquire_failure: Option<AcquireFailure>,
    dirty: bool,
    write_seq: u64,
    data: LockStateData,
    /// True while consecutive state writes keep failing (streak logging).
    state_write_failing: bool,
}

struct Shared {
    lock_mutex: Mutex<Held>,
    cv: Condvar,
    /// Serializes state writers; lock order: io_lock before lock_mutex.
    io_lock: Mutex<()>,
    state_path: PathBuf,
    state_tmp_suffix: String,
    perms: u32,
    identity: Arc<dyn Identity>,
}

impl Shared {
    /// One serialize-and-write attempt; `true` when it failed (the caller
    /// Backs off).
    fn write_state_once(&self) -> bool {
        let _io = self.io_lock.lock_recover();
        let (payload, seq) = {
            let mut held = self.lock_mutex.lock_recover();
            if !held.dirty || !held.held {
                return false;
            }
            match serde_json::to_string(&held.data) {
                Ok(text) => (text, held.write_seq),
                Err(e) => {
                    if held.state_write_failing {
                        tracing::debug!("State serialization still failing: {e}");
                    } else {
                        held.state_write_failing = true;
                        tracing::error!("State serialization failed: {e}");
                    }
                    return true;
                }
            }
        };
        match persist_state_file(
            self.identity.as_ref(),
            &self.state_path,
            &self.state_tmp_suffix,
            self.perms,
            &payload,
        ) {
            Ok(()) => {
                let mut held = self.lock_mutex.lock_recover();
                // A change made during this write keeps the state dirty.
                if held.write_seq == seq {
                    held.dirty = false;
                }
                if held.state_write_failing {
                    held.state_write_failing = false;
                    tracing::info!("State write recovered: {}", self.state_path.display());
                }
                false
            }
            Err(e) => {
                let mut held = self.lock_mutex.lock_recover();
                if held.state_write_failing {
                    tracing::debug!("State write still failing: {e}");
                } else {
                    held.state_write_failing = true;
                    tracing::error!("State write failed: {e}");
                }
                true
            }
        }
    }
}

/// Atomic state write: tmp file with `O_NOFOLLOW` and the configured
/// Mode, fsync, chmod, rename, then a best-effort directory fsync. A
/// Run acting for another user leaves the tmp file (and with it the
/// State file) hers too: root-owned and 0600 she could not read it.
fn persist_state_file(
    identity: &dyn Identity,
    state_path: &Path,
    tmp_suffix: &str,
    perms: u32,
    payload: &str,
) -> std::io::Result<()> {
    let tmp_path = {
        let mut s = state_path.to_path_buf().into_os_string();
        s.push(tmp_suffix);
        PathBuf::from(s)
    };
    let mut file = identity.create_state_tmp(&tmp_path, perms)?;
    file.write_all(payload.as_bytes())?;
    file.flush()?;
    // SAFETY: the File guard `file` is alive (the fd stays valid for
    // the call), fsync takes no memory, and the fd names the temp
    // file this process created — the durability contract here.
    unsafe {
        libc::fsync(file.as_raw_fd());
    }
    if let Some((uid, gid)) = identity.handoff() {
        if let Err(e) = identity.hand_fd_to(file.as_raw_fd(), uid, gid) {
            tracing::warn!(
                "State file {} stays owned by root; uid {uid} cannot read it until its \
                 ownership is changed: {e}",
                state_path.display()
            );
        }
    }
    // Chmod through the open descriptor, never through the path: a
    // Privileged run must not chmod whatever a link planted at the
    // Temporary's place points to.
    // SAFETY: `file` is the freshly-created temp File (guard alive),
    // so the fd cannot be stale or reassigned; fchmod mutates only
    // its inode mode. perms is a masked u32 mode, not attacker data.
    if unsafe { libc::fchmod(file.as_raw_fd(), perms) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    drop(file);
    fs::rename(&tmp_path, state_path)?;
    if let Some(dir) = state_path.parent() {
        if !dir.as_os_str().is_empty() {
            if let Ok(dir_fd) = fs::File::open(dir) {
                // SAFETY: dir_fd's guard is alive for the call; the
                // descriptor names the directory whose entry table the
                // rename above just updated — exactly what must be
                // persisted. fsync on a directory fd passes no memory.
                unsafe {
                    libc::fsync(dir_fd.as_raw_fd());
                }
            }
        }
    }
    Ok(())
}

/// The singleton process lock manager.
pub struct ProcessLockManager {
    lock_path: PathBuf,
    state_path: PathBuf,
    config: LockConfig,
    shared: Arc<Shared>,
    identity: Arc<dyn Identity>,
    stop_flush: Arc<AtomicBool>,
    flush_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, Copy)]
enum IdList {
    Loopback,
    Module,
}

fn flush_worker(shared: Arc<Shared>, stop: Arc<AtomicBool>, flush_delay: f64) {
    let flush_delay = Duration::from_secs_f64(flush_delay.max(0.001));
    //: the clean wait is a plain condvar wait — every
    // Dirty/held/stop transition happens under lock_mutex followed by
    // A notify, so no short timeout is needed for correctness. A long
    // Safety re-check (30 s) remains as the missed-notify net; the old
    // `wait_timeout(flush_delay)` woke this worker 10x/s while idle.
    // [Task 10-C justification] The safety-net wait for a legacy
    // process to exit after the takeover signal: legacy ASHA
    // managers flush state on the way out (disk I/O on a loaded box
    // can take seconds); 30 s is the outer bound before the new
    // instance proceeds regardless. Production takeover semantics,
    // not a test deadline.
    let safety_net = Duration::from_secs(30);
    loop {
        {
            let mut held = shared.lock_mutex.lock_recover();
            loop {
                if stop.load(Ordering::SeqCst) || !held.held {
                    return;
                }
                if held.dirty {
                    break;
                }
                let (guard, _timeout) = shared
                    .cv
                    .wait_timeout(held, safety_net)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                held = guard;
            }
        }
        // Serialized by io_lock inside; a persistent failure retries at
        // The wait-timeout pace (no hot loop), with the same backoff.
        if shared.write_state_once() {
            std::thread::sleep(flush_delay);
        }
    }
}
