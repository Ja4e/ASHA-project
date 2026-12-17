// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `ProcessLockManager` lifecycle, state persistence and cleanup operations.

use super::*;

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
        let held = self.shared.lock_mutex.lock_recover();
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
            let held = self.shared.lock_mutex.lock_recover();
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
                self.shared.lock_mutex.lock_recover().acquire_failure = Some(failure);
                return false;
            }
        };

        let old_data = self.read_old_state();
        self.cleanup_leftover(&old_data);
        {
            let mut held = self.shared.lock_mutex.lock_recover();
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
            // SAFETY: fd is the inherited descriptor this process
            // owns (nothing else touches it), and flock(LOCK_UN) is
            // advisory-only — unlocking an inode no path names any
            // more is exactly the cleanup before dropping it.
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
            let mut held = self.shared.lock_mutex.lock_recover();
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
        // SAFETY: one signal to the PID read from the lock's own
        // state file (probe-validated as a live ASHA process right
        // above); cleanup_signum is a validated signal number from
        // the lock config. The check-then-kill race is inherent to
        // stale-lock cleanup and bounded by the flock taken after.
        // SAFETY: see the detailed invariants above; this block holds.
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
        match std::thread::Builder::new()
            .name("lock-flush".to_string())
            .spawn(move || flush_worker(shared, stop, flush_delay))
        {
            Ok(handle) => *self.flush_thread.lock_recover() = Some(handle),
            // The manager keeps owning the state in memory; only the
            // asynchronous flush cadence is lost (explicit writes still run).
            Err(e) => tracing::error!("Lock acquire: could not spawn flush worker: {e}"),
        }
    }

    fn stop_flush_worker(&self) {
        self.stop_flush.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
        let worker = self.flush_thread.lock_recover().take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }

    /// Mark the state dirty and wake the flush worker.
    fn schedule_write(&self) {
        {
            let mut held = self.shared.lock_mutex.lock_recover();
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
            let mut held = self.shared.lock_mutex.lock_recover();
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
            let mut held = self.shared.lock_mutex.lock_recover();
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
            let mut held = self.shared.lock_mutex.lock_recover();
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
            let mut held = self.shared.lock_mutex.lock_recover();
            held.data
                .volumes
                .insert(mac.to_string(), volume.to_string());
        }
        self.schedule_write();
    }

    pub fn get_volume(&self, mac: &str) -> Option<String> {
        self.shared
            .lock_mutex
            .lock_recover()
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
            let mut held = self.shared.lock_mutex.lock_recover();
            held.data.latencies =
                HashMap::from([("lat1".to_string(), lat1), ("lat2".to_string(), lat2)]);
        }
        self.schedule_write();
    }

    pub fn get_latencies(&self) -> HashMap<String, i64> {
        self.shared.lock_mutex.lock_recover().data.latencies.clone()
    }

    pub fn get_known_module_ids(&self) -> Vec<String> {
        let held = self.shared.lock_mutex.lock_recover();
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
            let mut held = self.shared.lock_mutex.lock_recover();
            held.data.restarting = Some(true);
            held.data.restart_time = Some(now_epoch());
            held.write_seq += 1;
            held.dirty = true;
        }
        self.shared.cv.notify_one();
        self.write_state();
    }

    pub fn is_held(&self) -> bool {
        self.shared.lock_mutex.lock_recover().held
    }

    /// A small health snapshot: (held, dirty, pid).
    pub fn health(&self) -> (bool, bool, u32) {
        let held = self.shared.lock_mutex.lock_recover();
        (held.held, held.dirty, held.data.pid)
    }

    /// Signal the lock-holding process to reopen its GUI. Returns `true`
    /// Only if a signal was actually sent to a proven holder.
    pub fn request_gui_reopen(&self) -> bool {
        if self.is_held() {
            return false;
        }
        {
            let held = self.shared.lock_mutex.lock_recover();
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
        // SAFETY: one advisory GUI-reopen signal to the previous
        // instance's PID, read from the lock state this process now
        // owns and probe-validated (a live asha-manager) immediately
        // above; gui_reopen_signum is a validated config signal. No
        // memory is passed.
        // SAFETY: see the detailed invariants above; this block holds.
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
            let mut held = self.shared.lock_mutex.lock_recover();
            held.held = false;
            held.dirty = false;
        }
        self.shared.cv.notify_all();
        self.stop_flush_worker();
        let lock_fd = {
            let mut held = self.shared.lock_mutex.lock_recover();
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
            // SAFETY: fd was take()n from the session exactly once —
            // sole ownership at this point (no concurrent close/UAF);
            // flock LOCK_UN then close on an owned raw fd, two
            // single-argument libc calls with no memory, and fd is
            // never reused after the close.
            // SAFETY: see the detailed invariants above; this block holds.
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
