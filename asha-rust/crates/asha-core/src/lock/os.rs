// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Raw file, process and netlink-free /proc helpers for the process lock.

use super::*;

// ---- raw file / process helpers ---------------------------------------

/// How often a start re-opens a lock file whose inode was unlinked
/// Between its open and its flock, and how long it pauses between tries.
pub(super) const LOCK_OPEN_ATTEMPTS: u32 = 5;
pub(super) const LOCK_OPEN_RETRY_DELAY: Duration = Duration::from_millis(20);
/// How often a start recreates a lock directory that vanished while it
/// Was opening the lock file.
pub(super) const LOCK_DIR_RECREATIONS: u32 = 2;

/// The lock-file open behind [`Identity::open_lock_file`]: open, flock
/// Non-blocking, then verify that the descriptor still names `path`. A
/// Releasing instance removes the lock file under its lock, so the
/// Inode an opener got can be unlinked before its flock lands; that
/// Descriptor holds a lock nobody can see, and running on it would let
/// Two instances start. `after_open` is a test seam for exactly that
/// Interleaving; `after_lock` runs once the lock is held.
pub(super) fn open_and_lock(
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
        // SAFETY: `file`'s guard is alive (valid fd for the call);
        // F_DUPFD_CLOEXEC duplicates it so the new fd cannot leak
        // into a child (CLOEXEC) while the original is dropped on
        // the next line — ownership of the LOCK transfers to the
        // returned fd, owned by this function from here on.
        // SAFETY: see the detailed invariants above; this block holds.
        let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        drop(file);
        if fd < 0 {
            return Err(LockOpenError::Open(std::io::Error::last_os_error()));
        }
        after_open(fd);
        if let Err(err) = flock_nonblocking(fd) {
            // SAFETY: fd is this function's own duplicate that could
            // not be locked — no session ever saw it — so closing it
            // neither races another close nor leaks.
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
        // SAFETY: the post-lock sanity check failed, so fd is this
        // function's own duplicate (no session ever saw it); the
        // unlock+close pair releases it exactly once, passes no
        // memory, and fd is never reused after the close.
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
pub(super) fn lock_fd_names_path(fd: i32, path: &Path) -> bool {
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
pub(super) fn process_holds_lock_file(pid: u32, lock_path: &Path) -> bool {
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
pub(super) fn granted_flock(line: &str) -> Option<(u32, u64)> {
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

pub(super) fn set_cloexec(fd: i32) {
    // SAFETY: fd is a freshly-created raw descriptor owned by the
    // caller for the duration of this function (single-threaded
    // setup path); F_GETFD/F_SETFD only touch the fd's flag word. A
    // failed F_GETFD (-1) ORs into -1 and F_SETFD then fails
    // harmlessly — the caller never relies on CLOEXEC being set here.
    // SAFETY: see the detailed invariants above; this block holds.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
    }
}

pub(super) fn flock_nonblocking(fd: i32) -> std::io::Result<()> {
    // SAFETY: fd is the owned duplicate at lock-open time (sole
    // owner until this returns Ok — the session stores it only on
    // success); LOCK_EX|LOCK_NB is a single advisory call with no
    // memory, and the return code is fully checked by the caller.
    let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(super) fn fstat_of(fd: i32) -> Option<libc::stat> {
    // SAFETY: libc::stat is a POD C struct of plain integers — all
    // zero is a valid bit pattern (no references, no niche); fstat
    // only WRITES it; the fd is owned by the caller for the call's
    // duration and &mut st is a valid, aligned, exclusively-borrowed
    // local.
    // SAFETY: see the detailed invariants above; this block holds.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: see the detailed invariants above; this block holds.
    let rc = unsafe { libc::fstat(fd, &mut st) };
    (rc == 0).then_some(st)
}

pub(super) fn stat_of(path: &Path) -> Option<libc::stat> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: c is a NUL-terminated CString (no interior NULs —
    // CString::new rejected them), valid as_ptr() for the call;
    // libc::stat is a POD-integers struct valid at all zero and &mut
    // st is an aligned exclusive local. The stat-by-name TOCTOU is
    // inherent and is why the callers re-validate through the fd.
    // SAFETY: see the detailed invariants above; this block holds.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: see the detailed invariants above; this block holds.
    let rc = unsafe { libc::stat(c.as_ptr(), &mut st) };
    (rc == 0).then_some(st)
}

pub(super) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub(super) enum ProcRead<T> {
    Value(T),
    Missing,
    Denied,
}

/// Process creation time as epoch seconds (psutil's `create_time`):
/// Boot time from /proc/stat + starttime from /proc/<pid>/stat.
pub(super) fn proc_create_time(pid: u32) -> Option<f64> {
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

pub(super) fn boot_time() -> Option<f64> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse().ok();
        }
    }
    None
}

pub(super) fn clock_ticks() -> f64 {
    // SAFETY: sysconf with the fixed libc _SC_CLK_TCK constant has
    // no preconditions and no memory; the (possibly -1) result is
    // range-checked immediately below before use.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks as f64
    } else {
        100.0
    }
}

pub(super) fn proc_exe(pid: u32) -> ProcRead<PathBuf> {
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

pub(super) fn proc_cmdline(pid: u32) -> ProcRead<Vec<String>> {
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

///: the bounded cleanup runner. Same spawn/stream/status semantics
/// as the old `.output` (piped stdout+stderr, status inspected by the
/// caller), plus: both streams are drained concurrently while the
/// child runs and bounded to 1 MiB per stream; the monotonic deadline
/// from `LOCK.CLEANUP_COMMAND_TIMEOUT` kills+reaps a hung helper; the
/// pidfd and EINTR retry with remaining budget (or the pre-5.3 20 ms
/// `try_wait` fallback with the same deadline) live in the shared
/// runner. Truncated or incomplete streams are `Err`, never partial
/// `Output`. Best-effort by contract: every failure is `Err` for the
/// caller's warn-and-continue handling, never a retry.
pub(super) fn run_cleanup_command(
    argv: &[String],
    timeout_s: f64,
) -> Result<std::process::Output, String> {
    use std::process::{Command, Stdio};
    use std::time::Duration;
    let timeout = Duration::from_secs_f64(timeout_s.clamp(0.001, 3600.0));
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match crate::subprocess::run_command_bounded(
        &mut cmd,
        timeout,
        crate::subprocess::DEFAULT_CAPTURE_LIMIT,
    ) {
        Ok(out) => {
            if out.stdout.truncated || out.stderr.truncated {
                return Err(format!(
                    "output exceeded the {} byte capture limit",
                    crate::subprocess::DEFAULT_CAPTURE_LIMIT
                ));
            }
            let incomplete = match (out.stdout.incomplete, out.stderr.incomplete) {
                (true, true) => Some("stdout and stderr"),
                (true, false) => Some("stdout"),
                (false, true) => Some("stderr"),
                (false, false) => None,
            };
            if let Some(streams) = incomplete {
                return Err(format!(
                    "output was incomplete ({streams} did not reach EOF within the drain grace)"
                ));
            }
            Ok(std::process::Output {
                status: out.status,
                stdout: out.stdout.bytes,
                stderr: out.stderr.bytes,
            })
        }
        Err(crate::subprocess::CommandRunError::Spawn(e)) => Err(e.to_string()),
        Err(crate::subprocess::CommandRunError::TimedOut { cleanup_errors }) => {
            Err(timeout_message(timeout_s, &cleanup_errors))
        }
        Err(crate::subprocess::CommandRunError::Wait(e)) => Err(e.to_string()),
        Err(crate::subprocess::CommandRunError::Capture {
            message,
            cleanup_errors,
        }) => Err(capture_message(&message, &cleanup_errors)),
    }
}

/// Keep the operation failure primary and append any kill/reap
/// failures. Only claim "(killed and reaped)" when the shared runner
/// reported no cleanup failure.
pub(super) fn timeout_message(timeout_s: f64, cleanup_errors: &[String]) -> String {
    let message = format!("timed out after {timeout_s}s");
    if cleanup_errors.is_empty() {
        format!("{message} (killed and reaped)")
    } else {
        append_cleanup(message, cleanup_errors)
    }
}

pub(super) fn capture_message(message: &str, cleanup_errors: &[String]) -> String {
    append_cleanup(message.to_string(), cleanup_errors)
}

fn append_cleanup(message: String, cleanup_errors: &[String]) -> String {
    if cleanup_errors.is_empty() {
        return message;
    }
    format!("{message}; cleanup failed: {}", cleanup_errors.join("; "))
}
