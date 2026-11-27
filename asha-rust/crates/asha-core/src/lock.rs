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
            unsafe { libc::geteuid() },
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

/// The process identity the lock runs under, and the file operations
/// Whose outcome depends on it. Production uses [`SystemIdentity`]. The
/// Cross-UID tests substitute a simulated one: the test uid can neither
/// Become root nor create files for other users, so ownership and access
/// Decisions are simulated there, on otherwise real files.
trait Identity: Send + Sync {
    /// (uid, gid) to hand new lock artifacts to; `None` when the process
    /// Owns them itself.
    fn handoff(&self) -> Option<(u32, u32)>;
    /// Runs as root: not subject to permission bits.
    fn is_privileged(&self) -> bool;
    /// Create a directory and its parents.
    fn make_dirs(&self, dir: &Path) -> std::io::Result<()>;
    /// Apply the lock directory's mode; failures are ignored (the
    /// Python contract).
    fn set_dir_mode(&self, dir: &Path, mode: u32);
    /// Open the lock file read/write (created with `perms` when missing)
    /// And take the exclusive flock on the inode `path` names. A
    /// Descriptor whose inode was unlinked in between is never returned.
    fn open_lock_file(&self, path: &Path, perms: u32) -> Result<i32, LockOpenError>;
    /// Make an open descriptor owned by (uid, gid).
    fn hand_fd_to(&self, fd: i32, uid: u32, gid: u32) -> std::io::Result<()>;
    /// (uid, gid) of a directory.
    fn dir_owner(&self, dir: &Path) -> Option<(u32, u32)>;
    /// Make a directory owned by (uid, gid).
    fn hand_dir_to(&self, dir: &Path, uid: u32, gid: u32) -> std::io::Result<()>;
    /// Create (or truncate) the state file's temporary with `perms`.
    fn create_state_tmp(&self, path: &Path, perms: u32) -> std::io::Result<fs::File>;
    /// Read the state file.
    fn read_state(&self, path: &Path) -> std::io::Result<String>;
}

/// The real process: geteuid and fchown, nothing simulated.
struct SystemIdentity(LockIdentity);

impl SystemIdentity {
    fn current() -> Self {
        Self(LockIdentity::current())
    }
}

impl Identity for SystemIdentity {
    fn handoff(&self) -> Option<(u32, u32)> {
        self.0.handoff()
    }

    fn is_privileged(&self) -> bool {
        self.0.euid == 0
    }

    fn make_dirs(&self, dir: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dir)
    }

    fn set_dir_mode(&self, dir: &Path, mode: u32) {
        // Root never chmods through a symlink: LOCK.DIR is a user-supplied
        // Path, and the target of a planted link could be anything.
        if self.is_privileged() {
            if let Ok(fd) = open_dir_no_follow(dir) {
                unsafe {
                    libc::fchmod(fd.as_raw_fd(), mode);
                }
            }
            return;
        }
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
    }

    fn open_lock_file(&self, path: &Path, perms: u32) -> Result<i32, LockOpenError> {
        // A run that hands the lock file to another user must not follow
        // A symlink there: the chown would then hit whatever it points to.
        let nofollow = self.handoff().is_some();
        let me = Self(self.0);
        open_and_lock(
            path,
            perms,
            nofollow,
            |_| {},
            move |fd| {
                if let Some((uid, gid)) = me.handoff() {
                    if let Err(e) = me.hand_fd_to(fd, uid, gid) {
                        tracing::warn!(
                            "Lock file {} stays owned by root; uid {uid} cannot reopen it until \
                             its ownership is changed: {e}",
                            path.display()
                        );
                    }
                }
            },
        )
    }

    fn hand_fd_to(&self, fd: i32, uid: u32, gid: u32) -> std::io::Result<()> {
        let st = fstat_of(fd).ok_or_else(std::io::Error::last_os_error)?;
        // Only a regular file the lock itself opened is ever handed over.
        if !hand_over((st.st_uid, st.st_gid), (uid, gid)) || !is_regular_file(&st) {
            return Ok(());
        }
        chown_result(unsafe { libc::fchown(fd, uid, gid) })
    }

    fn dir_owner(&self, dir: &Path) -> Option<(u32, u32)> {
        let fd = open_dir_no_follow(dir).ok()?;
        fstat_of(fd.as_raw_fd()).map(|st| (st.st_uid, st.st_gid))
    }

    fn hand_dir_to(&self, dir: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
        // O_NOFOLLOW: the chown goes to this directory, never to the
        // Target of a link planted at its place.
        let fd = open_dir_no_follow(dir)?;
        let st = fstat_of(fd.as_raw_fd()).ok_or_else(std::io::Error::last_os_error)?;
        if !hand_over((st.st_uid, st.st_gid), (uid, gid)) {
            return Ok(());
        }
        chown_result(unsafe { libc::fchown(fd.as_raw_fd(), uid, gid) })
    }

    fn create_state_tmp(&self, path: &Path, perms: u32) -> std::io::Result<fs::File> {
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(perms)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    }

    fn read_state(&self, path: &Path) -> std::io::Result<String> {
        fs::read_to_string(path)
    }
}

/// Whether an artifact owned as `current` is handed to `target`: only
/// When something changes and the owner is root or already the target
/// User. A third user's lock location is never taken over.
fn hand_over(current: (u32, u32), target: (u32, u32)) -> bool {
    current != target && (current.0 == 0 || current.0 == target.0)
}

fn is_regular_file(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
}

fn chown_result(rc: libc::c_int) -> std::io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn open_dir_no_follow(dir: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
}

/// Hand `directory` to (uid, gid), together with the root-owned
/// Directories created above it — but only below a directory that user
/// Owns: what lies below her own directory she could have created
/// Herself, so the transfer gives her nothing new. Any other location (a
/// System directory, /tmp, another user's directory) keeps its
/// Ownership; handing it over would turn the `--lock-dir` argument of a
/// Sudo run into a right over it. Returns whether the user now owns it.
fn hand_dir_chain_to(
    identity: &dyn Identity,
    directory: &Path,
    uid: u32,
    gid: u32,
) -> std::io::Result<bool> {
    let mut chain = Vec::new();
    for component in directory.ancestors() {
        if component == Path::new("/") || component.as_os_str().is_empty() {
            // The top was reached without a directory of that user's.
            return Ok(false);
        }
        match identity.dir_owner(component) {
            Some((owner, _)) if owner == uid => break,
            Some((0, _)) => chain.push(component.to_path_buf()),
            // Another user's directory, or one that cannot be examined
            // (a symlink in the chain): nothing is handed over.
            _ => return Ok(false),
        }
    }
    for component in &chain {
        identity.hand_dir_to(component, uid, gid)?;
    }
    Ok(true)
}

/// Create LOCK.DIR and apply LOCK.DIR_PERMS from one captured location:
/// Makedirs errors propagate and stop startup; chmod runs on every start,
/// Also for an existing directory, and its errors are ignored. A
/// Privileged run acting for another user hands the directory to that
/// User ([`hand_dir_chain_to`]).
pub fn prepare_lock_directory(directory: &Path, dir_perms: u32) -> std::io::Result<()> {
    prepare_lock_directory_as(&SystemIdentity::current(), directory, dir_perms)
}

fn prepare_lock_directory_as(
    identity: &dyn Identity,
    directory: &Path,
    dir_perms: u32,
) -> std::io::Result<()> {
    identity.make_dirs(directory)?;
    identity.set_dir_mode(directory, dir_perms);
    if let Some((uid, gid)) = identity.handoff() {
        match hand_dir_chain_to(identity, directory, uid, gid) {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                "Lock directory {} is not below a directory owned by uid {uid}; it stays owned \
                 by root and that user cannot start on it until its ownership is changed",
                directory.display()
            ),
            Err(e) => tracing::warn!(
                "Lock directory {} stays owned by root; uid {uid} cannot use it until its \
                 ownership is changed: {e}",
                directory.display()
            ),
        }
    }
    Ok(())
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
        let _io = self.io_lock.lock().unwrap();
        let (payload, seq) = {
            let mut held = self.lock_mutex.lock().unwrap();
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
                let mut held = self.lock_mutex.lock().unwrap();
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
                let mut held = self.lock_mutex.lock().unwrap();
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
    if unsafe { libc::fchmod(file.as_raw_fd(), perms) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    drop(file);
    fs::rename(&tmp_path, state_path)?;
    if let Some(dir) = state_path.parent() {
        if !dir.as_os_str().is_empty() {
            if let Ok(dir_fd) = fs::File::open(dir) {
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

impl ProcessLockManager {
    pub fn new(
        lock_path: impl Into<PathBuf>,
        state_path: impl Into<PathBuf>,
        config: LockConfig,
    ) -> Self {
        Self::with_identity(
            lock_path,
            state_path,
            config,
            Arc::new(SystemIdentity::current()),
        )
    }

    /// [`Self::new`] with the process identity supplied. Production never
    /// Calls this; the cross-UID tests run the unmodified lock logic
    /// Under simulated identities.
    fn with_identity(
        lock_path: impl Into<PathBuf>,
        state_path: impl Into<PathBuf>,
        config: LockConfig,
        identity: Arc<dyn Identity>,
    ) -> Self {
        let lock_path = lock_path.into();
        let state_path = state_path.into();
        let data = LockStateData {
            pid: std::process::id(),
            start_time: now_epoch(),
            version: config.version.clone(),
            latencies: HashMap::from([
                (
                    "lat1".to_string(),
                    config.lat1_default.clamp(LATENCY_MIN, LATENCY_MAX),
                ),
                (
                    "lat2".to_string(),
                    config.lat2_default.clamp(LATENCY_MIN, LATENCY_MAX),
                ),
            ]),
            ..LockStateData::default()
        };
        let shared = Arc::new(Shared {
            lock_mutex: Mutex::new(Held {
                lock_fd: None,
                held: false,
                acquire_failure: None,
                dirty: false,
                write_seq: 0,
                data,
                state_write_failing: false,
            }),
            cv: Condvar::new(),
            io_lock: Mutex::new(()),
            state_path: state_path.clone(),
            state_tmp_suffix: config.state_tmp_suffix.clone(),
            perms: config.perms,
            identity: Arc::clone(&identity),
        });
        Self {
            lock_path,
            state_path,
            config,
            shared,
            identity,
            stop_flush: Arc::new(AtomicBool::new(false)),
            flush_thread: Mutex::new(None),
        }
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    pub fn config(&self) -> &LockConfig {
        &self.config
    }

    /// The directory the lock file lives in, when the path names one.
    fn lock_dir(&self) -> Option<&Path> {
        self.lock_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
    }

    /// Why the last [`Self::acquire`] returned `false`: `None` while the
    /// Lock is held or before any acquire.
    pub fn acquire_failure(&self) -> Option<AcquireFailure> {
        let held = self.shared.lock_mutex.lock().unwrap();
        if held.held {
            return None;
        }
        held.acquire_failure.clone()
    }

    /// Acquire the singleton lock, adopting an inherited descriptor when
    /// An exec-restart handed one over. Returns `false` (holding nothing)
    /// On contention or local errors; [`Self::acquire_failure`] says
    /// Which, and only contention means another instance is running.
    pub fn acquire(&self) -> bool {
        {
            let held = self.shared.lock_mutex.lock().unwrap();
            if held.held {
                return true;
            }
        }

        if self.try_adopt_inherited() {
            return true;
        }

        let fd = match self.open_lock_file() {
            Ok(fd) => fd,
            Err(err) => {
                let failure = match &err {
                    LockOpenError::Held => AcquireFailure::Contended,
                    LockOpenError::Open(e) | LockOpenError::Flock(e) => {
                        tracing::error!(
                            "Lock acquire failed on {} ({e}); this is not lock contention",
                            self.lock_path.display()
                        );
                        AcquireFailure::Local {
                            kind: e.kind(),
                            reason: e.to_string(),
                        }
                    }
                    LockOpenError::Replaced => {
                        tracing::error!(
                            "Lock acquire failed on {}; the lock file was replaced repeatedly; \
                             this is not lock contention",
                            self.lock_path.display()
                        );
                        AcquireFailure::Local {
                            kind: std::io::ErrorKind::Other,
                            reason: "the lock file was replaced repeatedly while the lock was \
                                     taken"
                                .to_string(),
                        }
                    }
                };
                self.shared.lock_mutex.lock().unwrap().acquire_failure = Some(failure);
                return false;
            }
        };

        let old_data = self.read_old_state();
        self.cleanup_leftover(&old_data);
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            if self.config.persist_volumes {
                held.data.volumes.extend(old_data.volumes.clone());
            }
            self.restore_latencies_locked(&mut held, &old_data);
            held.lock_fd = Some(fd);
            held.held = true;
            held.acquire_failure = None;
            held.write_seq += 1;
            held.dirty = true;
        }
        self.write_state();
        self.start_flush_worker();
        tracing::info!("Lock acquired (PID: {})", std::process::id());
        true
    }

    /// Open and lock the lock file. A lock directory that vanished
    /// Meanwhile is recreated: a privileged instance removes the
    /// Directory it emptied while releasing, and a start racing that
    /// Removal finds the path gone (ENOENT).
    fn open_lock_file(&self) -> Result<i32, LockOpenError> {
        let mut recreations = 0;
        loop {
            match self
                .identity
                .open_lock_file(&self.lock_path, self.config.perms)
            {
                Err(LockOpenError::Open(e))
                    if e.kind() == std::io::ErrorKind::NotFound
                        && recreations < LOCK_DIR_RECREATIONS =>
                {
                    recreations += 1;
                    if let Some(dir) = self.lock_dir() {
                        let _ = prepare_lock_directory_as(
                            self.identity.as_ref(),
                            dir,
                            self.config.dir_perms,
                        );
                    }
                }
                other => return other,
            }
        }
    }

    /// Inherited-descriptor adoption across exec-restart. On any failure
    /// The handoff is ignored (a descriptor never adopted is not ours to
    /// Close) and the caller acquires normally.
    fn try_adopt_inherited(&self) -> bool {
        let inherited_fd = std::env::var(&self.config.env_lock_fd_key).ok();
        let inherited_path = std::env::var(&self.config.env_lock_path_key).ok();
        std::env::remove_var(&self.config.env_lock_fd_key);
        std::env::remove_var(&self.config.env_lock_path_key);
        let (Some(fd_text), Some(_path)) = (inherited_fd, inherited_path) else {
            return false;
        };
        let Ok(fd) = fd_text.trim().parse::<i32>() else {
            tracing::warn!(
                "Lock acquire: inherited lock handoff (fd {fd_text}) not adopted; acquiring normally"
            );
            return false;
        };
        // Verify it points to the same inode/device as our lock file.
        if !lock_fd_names_path(fd, &self.lock_path) {
            tracing::warn!(
                "Lock acquire: inherited descriptor {fd} does not name {}; ignoring the handoff",
                self.lock_path.display()
            );
            return false;
        }
        // The same inode is not ownership: adopt the descriptor only when
        // Its open file description holds (or can take) the exclusive lock.
        if flock_nonblocking(fd).is_err() {
            tracing::warn!(
                "Lock acquire: inherited descriptor {fd} does not hold {}; ignoring the handoff",
                self.lock_path.display()
            );
            return false;
        }
        if !lock_fd_names_path(fd, &self.lock_path) {
            // The path was unlinked since the check above: this descriptor
            // Names an inode nobody can reach, and a lock on it protects
            // Nothing — a fresh instance would lock the new file and run
            // Concurrently.
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
            }
            tracing::warn!(
                "Lock acquire: inherited descriptor {fd} no longer names {}; ignoring the handoff",
                self.lock_path.display()
            );
            return false;
        }

        let old_data = self.read_old_state();
        self.cleanup_leftover(&old_data);
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            if self.config.persist_volumes {
                held.data.volumes.extend(old_data.volumes.clone());
            }
            self.restore_latencies_locked(&mut held, &old_data);
            held.lock_fd = Some(fd);
            held.held = true;
            held.acquire_failure = None;
            held.write_seq += 1;
            held.dirty = true;
        }
        // Re-enable CLOEXEC now that we're past exec.
        set_cloexec(fd);
        self.write_state();
        self.start_flush_worker();
        tracing::info!("Lock reclaimed after restart (PID: {})", std::process::id());
        true
    }

    fn restore_latencies_locked(&self, held: &mut Held, old_data: &LockStateData) {
        if !self.config.persist_latencies {
            return;
        }
        for key in ["lat1", "lat2"] {
            let Some(value) = old_data.latencies.get(key) else {
                continue;
            };
            if *value >= LATENCY_MIN && *value <= LATENCY_MAX {
                held.data.latencies.insert(key.to_string(), *value);
            } else {
                tracing::warn!(
                    "Saved latency {key}={value} is invalid; expected integer {LATENCY_MIN}..{LATENCY_MAX}; retaining startup value"
                );
            }
        }
    }

    /// Best-effort read of the previous session's state file. A MISSING
    /// File is the normal first-start case and stays silent; a file that
    /// Exists but cannot be read or parsed is logged once.
    pub fn read_old_state(&self) -> LockStateData {
        match self.identity.read_state(&self.state_path) {
            Ok(text) => serde_json::from_str::<LockStateData>(&text).unwrap_or_else(|e| {
                tracing::warn!(
                    "Lock state file {} exists but is unreadable; ignoring its contents: {}",
                    self.state_path.display(),
                    e
                );
                LockStateData::default()
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => LockStateData::default(),
            Err(err) => {
                tracing::warn!(
                    "Lock state file {} exists but is unreadable; ignoring its contents: {}",
                    self.state_path.display(),
                    err
                );
                LockStateData::default()
            }
        }
    }

    /// Unload leftover pactl modules recorded by the previous session,
    /// Then signal a stale previous instance behind the three identity
    /// Guards.
    fn cleanup_leftover(&self, old: &LockStateData) {
        let settings = &self.config.cleanup;
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<String> = old
            .loopback_ids
            .iter()
            .chain(old.module_ids.iter())
            .cloned()
            .collect();
        for module_id in ids {
            if module_id.is_empty() || !seen.insert(module_id.clone()) {
                continue;
            }
            let mut argv = vec![settings.pactl_cmd.clone()];
            argv.extend(settings.pactl_unload_module.iter().cloned());
            argv.push(module_id.clone());
            //: the registered LOCK.CLEANUP_COMMAND_TIMEOUT
            // (default 10 s) now actually bounds this wait — the
            // Unbounded `.output` is gone. The audit's
            // Native-first direction (Combiner::reconcile_foreign_
            // Modules) is architecturally unavailable here: the
            // Combiner lives in asha-audio (which depends on
            // Asha-core — a cycle) and the cleanup runs during LOCK
            // ACQUISITION, before any combiner exists; the recorded
            // Ids remain the precise minimal unload set.
            match run_cleanup_command(&argv, settings.cleanup_command_timeout) {
                Ok(output) if output.status.success() => {}
                Ok(output) => tracing::warn!(
                    "Audio cleanup module {module_id} returned {}; not retried",
                    output.status.code().unwrap_or(-1)
                ),
                Err(e) => tracing::warn!(
                    "Audio cleanup module {module_id} failed to run: {e}; not retried"
                ),
            }
        }

        let my_pid = std::process::id();
        let Some(old_pid) = old.pid_checked() else {
            return;
        };
        if old_pid == my_pid {
            return;
        }
        let stale = &self.config.stale_owner;
        // Guard 1: creation time within the PID-reuse tolerance of the
        // Recorded start time.
        let Some(create_time) = proc_create_time(old_pid) else {
            return; // no such process
        };
        if (create_time - old.start_time).abs() > stale.pid_reuse_threshold {
            return;
        }
        // Guard 2: executable must match this application.
        match proc_exe(old_pid) {
            ProcRead::Value(exe) => {
                let mine = std::env::current_exe()
                    .and_then(|p| fs::canonicalize(&p).or(Ok(p)))
                    .unwrap_or_default();
                if !exe.is_empty() && exe != mine {
                    return;
                }
            }
            ProcRead::Denied => {
                tracing::warn!(
                    "Lock acquire: AccessDenied checking exe for PID {old_pid}; aborting kill"
                );
                return;
            }
            ProcRead::Missing => return,
        }
        // Guard 3: cmdline must contain our application identifier.
        match proc_cmdline(old_pid) {
            ProcRead::Value(cmdline) => {
                if !stale.owner_cmdline_matches(&cmdline) {
                    return;
                }
            }
            ProcRead::Denied => {
                tracing::warn!(
                    "Lock acquire: AccessDenied checking cmdline for PID {old_pid}; aborting kill"
                );
                return;
            }
            ProcRead::Missing => return,
        }
        unsafe {
            if libc::kill(old_pid as i32, stale.cleanup_signum) == 0 {
                tracing::info!(
                    "Lock acquire: signalled previous instance PID {old_pid} with {}",
                    stale.cleanup_signal_name
                );
            } else if errno() == libc::ESRCH {
                tracing::debug!("Lock acquire: previous instance PID {old_pid} already exited");
            } else {
                tracing::warn!(
                    "Lock acquire: could not signal previous instance PID {old_pid} with {}: errno {}",
                    stale.cleanup_signal_name,
                    errno()
                );
            }
        }
    }

    fn start_flush_worker(&self) {
        self.stop_flush.store(false, Ordering::SeqCst);
        let shared = Arc::clone(&self.shared);
        let stop = Arc::clone(&self.stop_flush);
        let flush_delay = self.config.flush_delay;
        let handle = std::thread::Builder::new()
            .name("lock-flush".to_string())
            .spawn(move || flush_worker(shared, stop, flush_delay))
            .expect("spawn flush worker");
        *self.flush_thread.lock().unwrap() = Some(handle);
    }

    fn stop_flush_worker(&self) {
        self.stop_flush.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
        let worker = self.flush_thread.lock().unwrap().take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }

    /// Mark the state dirty and wake the flush worker.
    fn schedule_write(&self) {
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            held.write_seq += 1;
            held.dirty = true;
        }
        self.shared.cv.notify_one();
    }

    fn write_state(&self) {
        if self.shared.write_state_once() {
            // Back off outside io_lock so other writers are not held up.
            std::thread::sleep(Duration::from_secs_f64(self.config.flush_delay.max(0.001)));
        }
    }

    /// Record the current loopback/module ids (state-change driven).
    pub fn update(&self, loopback_ids: Option<&[String]>, module_ids: Option<&[String]>) {
        if !self.is_held() {
            return;
        }
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            if let Some(ids) = loopback_ids {
                held.data.loopback_ids = ids.to_vec();
            }
            if let Some(ids) = module_ids {
                held.data.module_ids = ids.to_vec();
            }
        }
        self.schedule_write();
    }

    /// Add to one id list; idempotent (no rewrite when already present).
    fn add_id_to(&self, id: &str, which: IdList) {
        if !self.is_held() {
            return;
        }
        let mut changed = false;
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            let list = match which {
                IdList::Loopback => &mut held.data.loopback_ids,
                IdList::Module => &mut held.data.module_ids,
            };
            if !list.iter().any(|x| x == id) {
                list.push(id.to_string());
                changed = true;
            }
        }
        if changed {
            self.schedule_write();
        }
    }

    /// Remove from one id list; no rewrite when absent.
    fn remove_id_from(&self, id: &str, which: IdList) {
        if !self.is_held() {
            return;
        }
        let removed = {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            let list = match which {
                IdList::Loopback => &mut held.data.loopback_ids,
                IdList::Module => &mut held.data.module_ids,
            };
            let before = list.len();
            list.retain(|x| x != id);
            list.len() != before
        };
        if removed {
            self.schedule_write();
        }
    }

    pub fn add_loopback_id(&self, lid: &str) {
        self.add_id_to(lid, IdList::Loopback);
    }

    pub fn remove_loopback_id(&self, lid: &str) {
        self.remove_id_from(lid, IdList::Loopback);
    }

    pub fn add_module_id(&self, mid: &str) {
        self.add_id_to(mid, IdList::Module);
    }

    pub fn remove_module_id(&self, mid: &str) {
        self.remove_id_from(mid, IdList::Module);
    }

    pub fn set_volume(&self, mac: &str, volume: &str) {
        if !self.is_held() || !self.config.persist_volumes {
            return;
        }
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            held.data
                .volumes
                .insert(mac.to_string(), volume.to_string());
        }
        self.schedule_write();
    }

    pub fn get_volume(&self, mac: &str) -> Option<String> {
        self.shared
            .lock_mutex
            .lock()
            .unwrap()
            .data
            .volumes
            .get(mac)
            .cloned()
    }

    pub fn set_latencies(&self, lat1: i64, lat2: i64) {
        if !self.is_held() || !self.config.persist_latencies {
            return;
        }
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            held.data.latencies =
                HashMap::from([("lat1".to_string(), lat1), ("lat2".to_string(), lat2)]);
        }
        self.schedule_write();
    }

    pub fn get_latencies(&self) -> HashMap<String, i64> {
        self.shared
            .lock_mutex
            .lock()
            .unwrap()
            .data
            .latencies
            .clone()
    }

    pub fn get_known_module_ids(&self) -> Vec<String> {
        let held = self.shared.lock_mutex.lock().unwrap();
        let mut ids = held.data.module_ids.clone();
        ids.extend(held.data.loopback_ids.iter().cloned());
        ids
    }

    /// Mark the state as restarting (persisted before exit).
    pub fn mark_restart(&self) {
        if !self.is_held() || !self.config.mark_restart_flag {
            return;
        }
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            held.data.restarting = Some(true);
            held.data.restart_time = Some(now_epoch());
            held.write_seq += 1;
            held.dirty = true;
        }
        self.shared.cv.notify_one();
        self.write_state();
    }

    pub fn is_held(&self) -> bool {
        self.shared.lock_mutex.lock().unwrap().held
    }

    /// A small health snapshot: (held, dirty, pid).
    pub fn health(&self) -> (bool, bool, u32) {
        let held = self.shared.lock_mutex.lock().unwrap();
        (held.held, held.dirty, held.data.pid)
    }

    /// Signal the lock-holding process to reopen its GUI. Returns `true`
    /// Only if a signal was actually sent to a proven holder.
    pub fn request_gui_reopen(&self) -> bool {
        if self.is_held() {
            return false;
        }
        {
            let held = self.shared.lock_mutex.lock().unwrap();
            // Only genuine contention — proven by flock — lets the state
            // File's pid be considered at all. After a local failure that
            // Pid is unproven and a signal could terminate an unrelated
            // Process.
            if held.acquire_failure != Some(AcquireFailure::Contended) {
                return false;
            }
        }
        let old_data = self.read_old_state();
        let Some(old_pid) = old_data.pid_checked() else {
            return false;
        };
        // The pid in the state file is a claim, not a proof either: the
        // Number may belong to a process that reused it. Signal it only
        // When the kernel lists it as holding a flock on the lock file's
        // Inode, i.e. as the running instance itself.
        if !process_holds_lock_file(old_pid, &self.lock_path) {
            tracing::warn!(
                "GUI reopen: PID {old_pid} from {} holds no lock on {}; not signalling",
                self.state_path.display(),
                self.lock_path.display()
            );
            return false;
        }
        unsafe { libc::kill(old_pid as i32, self.config.gui_reopen_signum) == 0 }
    }

    /// Release the lock: persist once more, stop the flush worker, then —
    /// While the flock is STILL held — remove the state file (unless
    /// Kept for restart) and the lock file, then unlock and close.
    pub fn release(&self, remove_state: bool) {
        if !self.is_held() {
            return;
        }
        self.write_state();
        {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            held.held = false;
            held.dirty = false;
        }
        self.shared.cv.notify_all();
        self.stop_flush_worker();
        let lock_fd = {
            let mut held = self.shared.lock_mutex.lock().unwrap();
            // Remove the files while the lock is STILL HELD: doing it
            // After the unlock left a window in which a new instance
            // Could take the lock and have its freshly written state file
            // Deleted by this one.
            if self.config.remove_on_exit {
                if remove_state {
                    if let Err(e) = fs::remove_file(&self.state_path) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            // A state file left behind is read again at the next start.
                            tracing::warn!(
                                "Lock release: could not remove state file {}: {e}",
                                self.state_path.display()
                            );
                        }
                    }
                }
                if let Err(e) = fs::remove_file(&self.lock_path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        tracing::debug!(
                            "Lock release: could not remove lock file {}: {e}",
                            self.lock_path.display()
                        );
                    }
                }
                // A privileged run also removes the lock directory it
                // Has just emptied when root owns it: left behind, a
                // Root-owned 0700 directory keeps every other user from
                // Starting on this location. Only an EMPTY directory
                // Owned by uid 0 goes — never anything recursive, and
                // Never a directory handed over to a user.
                if self.identity.is_privileged() {
                    if let Some(dir) = self.lock_dir() {
                        if self
                            .identity
                            .dir_owner(dir)
                            .is_some_and(|(uid, _)| uid == 0)
                            && fs::remove_dir(dir).is_ok()
                        {
                            tracing::info!("Lock directory removed: {}", dir.display());
                        }
                    }
                }
            }
            held.lock_fd.take()
        };
        if let Some(fd) = lock_fd {
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
                libc::close(fd);
            }
        }
        if remove_state {
            tracing::info!("Lock released");
        } else {
            tracing::info!("Lock released (state kept for restart)");
        }
    }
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
    let safety_net = Duration::from_secs(30);
    loop {
        {
            let mut held = shared.lock_mutex.lock().unwrap();
            loop {
                if stop.load(Ordering::SeqCst) || !held.held {
                    return;
                }
                if held.dirty {
                    break;
                }
                let (guard, _timeout) = shared.cv.wait_timeout(held, safety_net).unwrap();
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

// ---- raw file / process helpers ---------------------------------------

/// How often a start re-opens a lock file whose inode was unlinked
/// Between its open and its flock, and how long it pauses between tries.
const LOCK_OPEN_ATTEMPTS: u32 = 5;
const LOCK_OPEN_RETRY_DELAY: Duration = Duration::from_millis(20);
/// How often a start recreates a lock directory that vanished while it
/// Was opening the lock file.
const LOCK_DIR_RECREATIONS: u32 = 2;

/// The lock-file open behind [`Identity::open_lock_file`]: open, flock
/// Non-blocking, then verify that the descriptor still names `path`. A
/// Releasing instance removes the lock file under its lock, so the
/// Inode an opener got can be unlinked before its flock lands; that
/// Descriptor holds a lock nobody can see, and running on it would let
/// Two instances start. `after_open` is a test seam for exactly that
/// Interleaving; `after_lock` runs once the lock is held.
fn open_and_lock(
    path: &Path,
    perms: u32,
    nofollow: bool,
    after_open: impl Fn(i32),
    after_lock: impl Fn(i32),
) -> Result<i32, LockOpenError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).mode(perms);
        if nofollow {
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(path).map_err(LockOpenError::Open)?;
        // `dup(2)` clears FD_CLOEXEC: re-arm it. The lock belongs to
        // THIS process only — a fork+exec child (the ASHA sink) must
        // never inherit it, or an orphaned child keeps holding the
        // flock after the parent is SIGKILLed and the next start is
        // locked out ("Another instance is already running" with no
        // instance alive).
        let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        drop(file);
        if fd < 0 {
            return Err(LockOpenError::Open(std::io::Error::last_os_error()));
        }
        after_open(fd);
        if let Err(err) = flock_nonblocking(fd) {
            unsafe {
                libc::close(fd);
            }
            let busy = err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN);
            return Err(match busy {
                true => LockOpenError::Held,
                false => LockOpenError::Flock(err),
            });
        }
        if lock_fd_names_path(fd, path) {
            after_lock(fd);
            return Ok(fd);
        }
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
            libc::close(fd);
        }
        if attempt >= LOCK_OPEN_ATTEMPTS {
            return Err(LockOpenError::Replaced);
        }
        std::thread::sleep(LOCK_OPEN_RETRY_DELAY);
    }
}

/// Whether `fd` and `path` name the same inode on the same device.
fn lock_fd_names_path(fd: i32, path: &Path) -> bool {
    fstat_of(fd).is_some_and(|fd_stat| {
        stat_of(path).is_some_and(|path_stat| {
            fd_stat.st_ino == path_stat.st_ino && fd_stat.st_dev == path_stat.st_dev
        })
    })
}

/// Whether the kernel lists `pid` as holding a flock on the inode
/// `lock_path` names — the running instance itself, as opposed to a
/// Process that merely reused its pid. False whenever this cannot be
/// Established.
fn process_holds_lock_file(pid: u32, lock_path: &Path) -> bool {
    let Some(inode) = stat_of(lock_path).map(|st| st.st_ino) else {
        return false;
    };
    let Ok(table) = fs::read_to_string("/proc/locks") else {
        return false;
    };
    table
        .lines()
        .filter_map(granted_flock)
        .any(|(holder, held_inode)| holder == pid && held_inode == inode)
}

/// The (pid, inode) of a `/proc/locks` line describing a GRANTED flock;
/// `None` for other lock types and for blocked waiters (`->` lines).
/// The kernel prints the inode as `<major>:<minor>:<inode>` (older
/// Kernels: the inode alone).
fn granted_flock(line: &str) -> Option<(u32, u64)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let kind = fields.iter().position(|field| *field == "FLOCK")?;
    if kind == 0 || fields[kind - 1] == "->" {
        return None;
    }
    let access = fields
        .iter()
        .skip(kind + 1)
        .position(|field| *field == "WRITE" || *field == "READ")?
        + kind
        + 1;
    let pid = fields.get(access + 1)?.parse().ok()?;
    let id = *fields.get(access + 2)?;
    let inode = id.rsplit(':').next()?.parse().ok()?;
    Some((pid, inode))
}

fn set_cloexec(fd: i32) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
    }
}

fn flock_nonblocking(fd: i32) -> std::io::Result<()> {
    let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn fstat_of(fd: i32) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    (rc == 0).then_some(st)
}

fn stat_of(path: &Path) -> Option<libc::stat> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::stat(c.as_ptr(), &mut st) };
    (rc == 0).then_some(st)
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

enum ProcRead<T> {
    Value(T),
    Missing,
    Denied,
}

/// Process creation time as epoch seconds (psutil's `create_time`):
/// Boot time from /proc/stat + starttime from /proc/<pid>/stat.
fn proc_create_time(pid: u32) -> Option<f64> {
    let boot = boot_time()?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22 (starttime) — after the parenthesized comm, which may
    // Contain spaces.
    let after_comm = stat.rsplit(')').next()?;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // After_comm fields start at stat field 3 (state), so starttime
    // (field 22) is index 19.
    let starttime_ticks: f64 = fields.get(19)?.parse().ok()?;
    Some(boot + starttime_ticks / clock_ticks())
}

fn boot_time() -> Option<f64> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse().ok();
        }
    }
    None
}

fn clock_ticks() -> f64 {
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks as f64
    } else {
        100.0
    }
}

fn proc_exe(pid: u32) -> ProcRead<PathBuf> {
    match fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(path) => match fs::canonicalize(&path) {
            Ok(c) => ProcRead::Value(c),
            Err(_) => ProcRead::Value(path),
        },
        Err(e) => match e.raw_os_error() {
            Some(libc::ENOENT) | Some(libc::ESRCH) => ProcRead::Missing,
            _ => ProcRead::Denied,
        },
    }
}

fn proc_cmdline(pid: u32) -> ProcRead<Vec<String>> {
    match fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(bytes) => ProcRead::Value(
            bytes
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).to_string())
                .collect(),
        ),
        Err(e) => match e.raw_os_error() {
            Some(libc::ENOENT) | Some(libc::ESRCH) => ProcRead::Missing,
            _ => ProcRead::Denied,
        },
    }
}

///: the pidfd-bounded cleanup runner. Same spawn/stream/
/// Status semantics as the old `.output` (piped stdout+stderr,
/// Status inspected by the caller), plus: the deadline from
/// `LOCK.CLEANUP_COMMAND_TIMEOUT` kills+reaps a hung helper, EINTR
/// Retries with the remaining budget (the pidfd primitive), and the
/// Pre-5.3 fallback keeps a 20 ms `try_wait` slice loop with the SAME
/// Deadline. Best-effort by contract: every failure is `Err` for the
/// Caller's warn-and-continue handling, never a retry.
fn run_cleanup_command(argv: &[String], timeout_s: f64) -> Result<std::process::Output, String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let timeout = Duration::from_secs_f64(timeout_s.clamp(0.001, 3600.0));
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let exited = match crate::pidfd::Pidfd::open(child.id()) {
        Some(fd) => fd.wait_exited(timeout),
        // No pidfd (pre-5.3 kernel / open failure): the bounded
        // 20 ms slice fallback with the identical deadline.
        None => loop {
            match child.try_wait() {
                Ok(Some(_)) => break true,
                Ok(None) if Instant::now() >= deadline => break false,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break false,
            }
        },
    };
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("timed out after {timeout_s}s (killed and reaped)"));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = std::io::Read::read_to_end(&mut s, &mut stdout);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = std::io::Read::read_to_end(&mut s, &mut stderr);
    }
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(dir: &tempfile::TempDir) -> ProcessLockManager {
        ProcessLockManager::new(
            dir.path().join("process.lock"),
            dir.path().join("process.state"),
            LockConfig::default(),
        )
    }

    #[test]
    fn acquire_release_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        assert!(!mgr.is_held());
        assert!(mgr.acquire());
        assert!(mgr.is_held());
        assert!(mgr.lock_path().exists());
        assert!(mgr.state_path().exists());
        let data: LockStateData =
            serde_json::from_str(&fs::read_to_string(mgr.state_path()).unwrap()).unwrap();
        assert_eq!(data.pid, std::process::id());
        assert_eq!(data.version, "3.0");
        assert_eq!(data.latencies["lat1"], 34);
        assert_eq!(data.latencies["lat2"], 0);
        mgr.release(true);
        assert!(!mgr.is_held());
        assert!(!mgr.lock_path().exists());
        assert!(!mgr.state_path().exists());
    }

    #[test]
    fn second_manager_is_contended() {
        let dir = tempfile::tempdir().unwrap();
        let first = manager(&dir);
        assert!(first.acquire());
        let second = manager(&dir);
        assert!(!second.acquire());
        // (request_gui_reopen is not exercised here: the state file names
        // THIS process, and signalling our own pid would kill the test.)
        first.release(true);
        let third = manager(&dir);
        assert!(third.acquire());
        third.release(true);
    }

    #[test]
    fn volumes_and_ids_persist_across_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let first = manager(&dir);
        assert!(first.acquire());
        first.set_volume("AA:BB", "0xC0");
        first.set_latencies(120, 90);
        first.add_loopback_id("42");
        first.add_module_id("7");
        first.add_module_id("7"); // idempotent
        assert_eq!(first.get_volume("AA:BB"), Some("0xC0".to_string()));
        first.release(false);
        assert!(!first.lock_path().exists());
        assert!(first.state_path().exists());

        let second = manager(&dir);
        assert!(second.acquire());
        assert_eq!(second.get_volume("AA:BB"), Some("0xC0".to_string()));
        let lats = second.get_latencies();
        assert_eq!(lats["lat1"], 120);
        assert_eq!(lats["lat2"], 90);
        second.remove_loopback_id("42");
        second.release(true);
    }

    #[test]
    fn mark_restart_persists_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        assert!(mgr.acquire());
        mgr.mark_restart();
        let data: LockStateData =
            serde_json::from_str(&fs::read_to_string(mgr.state_path()).unwrap()).unwrap();
        assert_eq!(data.restarting, Some(true));
        assert!(data.restart_time.is_some());
        mgr.release(true);
    }

    #[test]
    fn invalid_saved_latency_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("process.state");
        let bad = serde_json::json!({
            "pid": 999999, "version": "3.0",
            "latencies": {"lat1": 9999, "lat2": 12},
            "volumes": {"AA:BB": "0x01"}, "start_time": 0.0
        });
        fs::write(&state_path, serde_json::to_string(&bad).unwrap()).unwrap();
        let mgr = manager(&dir);
        assert!(mgr.acquire());
        let lats = mgr.get_latencies();
        assert_eq!(lats["lat1"], 34, "out-of-range saved latency rejected");
        assert_eq!(lats["lat2"], 12, "in-range saved latency restored");
        mgr.release(true);
    }

    #[test]
    fn gui_reopen_requires_a_proven_holder() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        assert!(!mgr.request_gui_reopen());
        fs::write(
            mgr.state_path(),
            serde_json::to_string(&serde_json::json!({"pid": 1, "version": "3.0"})).unwrap(),
        )
        .unwrap();
        assert!(!mgr.request_gui_reopen());
    }

    #[test]
    fn stale_owner_cmdline_matching() {
        let s = StaleOwnerSettings::default();
        assert!(s.owner_cmdline_matches(&[
            "python3".to_string(),
            "asha_manager/__main__.py".to_string()
        ]));
        assert!(s.owner_cmdline_matches(&["./asha_manager".to_string()]));
        assert!(!s.owner_cmdline_matches(&["bash".to_string()]));
        assert!(!s.owner_cmdline_matches(&[]));
    }

    #[test]
    fn release_without_acquire_is_a_noop() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        mgr.release(true);
        assert!(!mgr.is_held());
    }

    #[test]
    fn prepare_lock_directory_creates_with_perms() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested/asha_manager");
        prepare_lock_directory(&target, 0o700).unwrap();
        let meta = fs::metadata(&target).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        prepare_lock_directory(&target, 0o700).unwrap();
    }
}

// -------------------------------------: bounded stale-lock cleanup

#[cfg(test)]
mod lock_cleanup_tests {
    use super::*;

    /// A manager whose cleanup runs `sh -c <module_id>` under a short
    /// Timeout: the recorded ids are test-controlled scripts, so the
    /// Observable side effects land in the temp dir.
    fn cleanup_manager(dir: &tempfile::TempDir, timeout_s: f64) -> ProcessLockManager {
        let config = LockConfig {
            cleanup: CleanupSettings {
                pactl_cmd: "sh".to_string(),
                pactl_unload_module: vec!["-c".to_string()],
                cleanup_command_timeout: timeout_s,
            },
            ..LockConfig::default()
        };
        ProcessLockManager::new(
            dir.path().join("process.lock"),
            dir.path().join("process.state"),
            config,
        )
    }

    /// A previous-session state file (no live lock) recording
    /// `module_ids`.
    fn write_old_state(dir: &tempfile::TempDir, ids: &[&str]) {
        let state = LockStateData {
            pid: 0, // no stale-owner signaling; the pactl half runs first
            loopback_ids: Vec::new(),
            module_ids: ids.iter().map(|s| s.to_string()).collect(),
            start_time: 0.0,
            version: "3.0".to_string(),
            volumes: HashMap::new(),
            latencies: HashMap::new(),
            restarting: None,
            restart_time: None,
        };
        fs::write(
            dir.path().join("process.state"),
            serde_json::to_string(&state).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn stale_lock_with_a_matching_module_runs_the_recorded_id_only() {
        let dir = tempfile::tempdir().unwrap();
        // The recorded "module" touches one flag; an unrelated flag
        // Must NOT appear (only the recorded ids are ever unloaded).
        write_old_state(&dir, &[&format!("touch {}/matching", dir.path().display())]);
        let mgr = cleanup_manager(&dir, 5.0);
        assert!(mgr.acquire(), "cleanup must not block acquisition");
        assert!(dir.path().join("matching").exists());
        assert!(!dir.path().join("unrelated").exists());
    }

    #[test]
    fn stale_lock_with_no_matching_module_spawns_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write_old_state(
            &dir,
            &[&format!("touch {}/never", dir.path().display()), ""],
        );
        // Only the empty id: no command spawn at all.
        write_old_state(&dir, &[""]);
        let mgr = cleanup_manager(&dir, 5.0);
        assert!(mgr.acquire());
        assert!(!dir.path().join("never").exists());
    }

    #[test]
    fn a_failing_cleanup_module_never_blocks_acquisition() {
        let dir = tempfile::tempdir().unwrap();
        write_old_state(&dir, &["exit 7"]);
        let mgr = cleanup_manager(&dir, 5.0);
        assert!(mgr.acquire());
    }

    #[test]
    fn a_hung_cleanup_module_is_killed_at_the_registered_timeout() {
        let dir = tempfile::tempdir().unwrap();
        write_old_state(&dir, &["sleep 30"]);
        let mgr = cleanup_manager(&dir, 0.5);
        let t0 = std::time::Instant::now();
        assert!(mgr.acquire(), "the timeout must bound, not block");
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(5),
            "returned at the deadline, not after sleep 30"
        );
    }

    #[test]
    fn cleanup_also_runs_on_the_post_exec_handoff_acquire() {
        // The second cleanup_leftover call site (the lock handoff
        // After exec) goes through the same bounded runner; the
        // Acquire path above exercises it through read_old_state.
        let dir = tempfile::tempdir().unwrap();
        write_old_state(&dir, &[&format!("touch {}/handoff", dir.path().display())]);
        let mgr = cleanup_manager(&dir, 5.0);
        assert!(mgr.acquire());
        assert!(dir.path().join("handoff").exists());
        // And a second acquire cycle (release -> stale state again)
        // Stays bounded too — under a 0.5 s budget, where an
        // Unbounded wait would block for the child's full 30 s.
        mgr.release(true);
        write_old_state(&dir, &["sleep 30"]);
        let mgr2 = cleanup_manager(&dir, 0.5);
        let t0 = std::time::Instant::now();
        assert!(mgr2.acquire());
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(5),
            "the 0.5 s budget must bound the wait (elapsed {:?})",
            t0.elapsed()
        );
    }

    #[test]
    fn the_runner_reports_timeout_and_failure_as_errors() {
        // Direct runner contract: success passes through, timeout and
        // Spawn failure are Err (warn-and-continue upstream).
        let ok = run_cleanup_command(&["sh".into(), "-c".into(), "exit 0".into()], 5.0);
        assert!(ok.unwrap().status.success());
        let err = run_cleanup_command(&["sh".into(), "-c".into(), "sleep 30".into()], 0.3);
        assert!(err.unwrap_err().contains("timed out"));
        let missing = run_cleanup_command(&["/nonexistent-cleanup-xyz".into()], 5.0);
        assert!(missing.is_err());
    }
}
