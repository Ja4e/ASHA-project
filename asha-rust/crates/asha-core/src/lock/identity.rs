// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process identity and cross-UID ownership rules for the process lock.

use super::os::{fstat_of, open_and_lock};
use super::*;

/// The process identity the lock runs under, and the file operations
/// Whose outcome depends on it. Production uses [`SystemIdentity`]. The
/// Cross-UID tests substitute a simulated one: the test uid can neither
/// Become root nor create files for other users, so ownership and access
/// Decisions are simulated there, on otherwise real files.
pub(super) trait Identity: Send + Sync {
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
pub(super) struct SystemIdentity(LockIdentity);

impl SystemIdentity {
    pub(super) fn current() -> Self {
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
                // SAFETY: the fd comes from open_dir_no_follow
                // (O_NOFOLLOW|O_DIRECTORY): it names THIS directory,
                // never a symlink target, so fchmod cannot act on a
                // planted link; the guard is alive for the call and
                // closes the fd via its own Drop. fchmod only
                // inspects the inode's mode — no memory borrowed.
                // SAFETY: see the detailed invariants above; this block holds.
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
        // SAFETY: `fd` is the raw descriptor of the lock file the
        // process itself opened (validated above as a regular file via
        // st_uid/st_gid), still open and exclusively flock'd by this
        // process; fchown operates on that inode only. uid/gid come from
        // the parsed lock identity — valid kernel ids (hand_over() gates).
        // SAFETY: see the detailed invariants above; this block holds.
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
        // SAFETY: the File guard is alive on this line (the fd cannot
        // be closed or reused concurrently — single-threaded setup
        // scope), and it names the temp file this process created;
        // uid/gid are the handoff pair validated by hand_over().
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
pub(super) fn hand_over(current: (u32, u32), target: (u32, u32)) -> bool {
    current != target && (current.0 == 0 || current.0 == target.0)
}

pub(super) fn is_regular_file(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
}

pub(super) fn chown_result(rc: libc::c_int) -> std::io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(super) fn open_dir_no_follow(dir: &Path) -> std::io::Result<fs::File> {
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
pub(super) fn hand_dir_chain_to(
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

pub(super) fn prepare_lock_directory_as(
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
