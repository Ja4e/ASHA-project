import atexit
import fcntl
import json
import os
import subprocess
import sys
import threading
import time

import psutil

from ..config.settings import AudioCleanupSettings, AudioSessionSettings, ThreadSettings, LockPersistenceSettings, LockStateSettings, GuiReopenSettings, StaleLockOwnerSettings, LockLocationSettings, LockFileModeSettings, LockHandoffSettings


# Bound at import: the state temp file is created through the real os.open even when
# os.open is replaced to fake a failure of the LOCK file open (the two are unrelated).
_OS_OPEN = os.open


def prepare_lock_directory(location):
    """Create LOCK.DIR and apply LOCK.DIR_PERMS from one captured location.

    Unchanged effect order: makedirs errors propagate and stop startup; chmod
    runs on every start, also for an existing directory, and its errors are
    ignored (for example a directory owned by another user keeps its mode).
    """
    location = LockLocationSettings.capture(location)
    os.makedirs(location.directory, exist_ok=True)
    try:
        os.chmod(location.directory, location.dir_perms)
    except Exception:
        pass


class ProcessLockManager:
    def __init__(self, lock_path: str, state_path: str, settings, logger, thread_settings=None):
        self._gui_reopen_settings = GuiReopenSettings.capture(settings)
        self._state_settings = LockStateSettings.capture(settings)
        self._persistence_settings = LockPersistenceSettings.capture(settings)
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self._cleanup_settings = AudioCleanupSettings.from_lock_settings(settings)
        self._stale_owner_settings = StaleLockOwnerSettings.capture(settings)
        self._file_modes = LockFileModeSettings.capture(settings)
        self._handoff_settings = LockHandoffSettings.capture(settings)
        # Configured latency seed: the same 0..500 integer rule
        # as restoration and the other AudioSessionSettings consumers.
        self._latency_seed = (AudioSessionSettings.check_latency('AUDIO.LAT1', settings.lat1_default),
                              AudioSessionSettings.check_latency('AUDIO.LAT2', settings.lat2_default))
        LockLocationSettings.check_paths(lock_path, state_path, self._state_settings.state_tmp_suffix)
        self._lock_path = lock_path
        self._state_path = state_path
        self._settings = settings
        self.logger = logger
        self._lock_fd = None
        self._held = False
        # Why the last acquire() failed: True = another instance holds the
        # lock (EWOULDBLOCK), False = a real I/O/permission error (nobody
        # may hold anything), None = no failed acquire yet.  Only genuine
        # contention proves the state file's pid names a live lock holder.
        self._acquire_contended = None
        self._version = self._state_settings.version
        self._flush_delay = self._state_settings.flush_delay
        self._perms_int = self._file_modes.mode
        if self._file_modes.parse_failed:
            logger.warning("LOCK.PERMS %r is not octal permission text; using LOCK.FALLBACK_PERMS %#o",
                           self._file_modes.perms, self._perms_int)
        self._lock_mutex = threading.RLock()
        self._cv = threading.Condition(self._lock_mutex)
        self._state_tmp_suffix = self._state_settings.state_tmp_suffix
        self._flush_thread_join_timeout = self._state_settings.flush_thread_join_timeout
        self._gui_reopen_signal = self._gui_reopen_settings.signal_name
        self._env_lock_fd_key = self._handoff_settings.env_lock_fd_key
        self._env_lock_path_key = self._handoff_settings.env_lock_path_key
        self._data = {
            "pid": os.getpid(),
            "loopback_ids": [],
            "module_ids": [],
            "start_time": time.time(),
            "version": self._version,
            "volumes": {},
            "latencies": dict(zip(("lat1", "lat2"), self._latency_seed)),
        }
        self._dirty = False
        # True while consecutive state writes keep failing.  The flush worker
        # retries every flush interval, so only the FIRST failure of a streak is
        # logged at ERROR (repeats go to DEBUG) and recovery is logged once.
        # Instance-owned: two managers never share streak state.
        self._state_write_failing = False
        # Bumped by every _mark_dirty(); a finished write clears _dirty only
        # when no newer change arrived while it was writing.
        self._write_seq = 0
        # Serializes state writers (flush worker, release(), mark_restart()):
        # one snapshot -> tmp write -> replace at a time.  Lock order:
        # _io_lock before _lock_mutex, never the reverse.
        self._io_lock = threading.Lock()
        self._flush_thread = None
        atexit.register(self._atexit)

    def _restore_latencies(self, old_data):
        # Seeds are already ENV/CLI/file-resolved. Only enabled restoration of
        # valid state replaces them, identically for inherited and fresh locks.
        if not self._persistence_settings.persist_latencies_enabled:
            return
        saved = old_data.get('latencies', {})
        if not isinstance(saved, dict):
            self.logger.warning("Saved latencies must be an object; retaining startup values")
            return
        for key in ('lat1', 'lat2'):
            if key not in saved:
                continue
            value = saved[key]
            if AudioSessionSettings.valid_latency(value):
                self._data['latencies'][key] = value
            else:
                self.logger.warning("Saved latency %s=%r is invalid; expected integer %d..%d; retaining startup value",
                                    key, value, AudioSessionSettings.LATENCY_MIN, AudioSessionSettings.LATENCY_MAX)

    def acquire(self) -> bool:
        if self._held:
            return True

        # --- Reclaim inherited lock fd from restart -----------------
        # Env-var names come from ENV.LOCK_FD_KEY / ENV.LOCK_PATH_KEY.
        # Taking the lock on the inherited descriptor adopts it. If a later
        # adoption step fails, the adoption is rolled back (the descriptor is
        # closed there) before acquiring normally. A descriptor that was never
        # adopted is not ours to close and is left alone.
        inherited_fd = os.environ.pop(self._env_lock_fd_key, None)
        inherited_path = os.environ.pop(self._env_lock_path_key, None)
        if inherited_fd is not None and inherited_path is not None:
            adopted_fd = None
            try:
                fd = int(inherited_fd)
                # Verify it points to the same inode/device as our lock file
                if (os.fstat(fd).st_ino == os.stat(self._lock_path).st_ino and
                        os.fstat(fd).st_dev == os.stat(self._lock_path).st_dev):
                    # The same inode is not ownership: adopt the descriptor only
                    # when its open file description holds (or can take) the
                    # exclusive lock; otherwise acquire normally below.
                    try:
                        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except OSError:
                        self.logger.warning("Lock acquire: inherited descriptor %s does not hold %s; "
                                            "ignoring the handoff", fd, self._lock_path)
                        raise
                    adopted_fd = fd
                    self._lock_fd = fd
                    self._held = True
                    # Re-enable CLOEXEC now that we're past execv
                    fcntl.fcntl(fd, fcntl.F_SETFD, fcntl.FD_CLOEXEC)
                    # Restore persisted volumes/latencies from old state
                    try:
                        old_data = self._read_old_state()
                    except Exception:
                        self.logger.warning("Lock reclaim: error reading old state file", exc_info=True)
                        old_data = {}
                    try:
                        self._cleanup_leftover(old_data)
                    except Exception:
                        self.logger.warning("Lock reclaim: error cleaning up leftover pactl modules",
                                            exc_info=True)
                    try:
                        if self._persistence_settings.persist_volumes_enabled and "volumes" in old_data:
                            self._data["volumes"].update(old_data["volumes"])
                        self._restore_latencies(old_data)
                    except Exception:
                        self.logger.warning("Lock reclaim: error restoring persisted volumes/latencies",
                                            exc_info=True)
                    self._mark_dirty()
                    self._write_state()
                    self._flush_thread = threading.Thread(
                        target=self._flush_worker, daemon=self._thread_settings.use_daemon_threads)
                    self._flush_thread.start()
                    self.logger.info("Lock reclaimed after restart (PID: %s)",
                                     self._data["pid"])
                    return True
            except Exception:
                if adopted_fd is not None:
                    self._roll_back_adoption(adopted_fd)
                self.logger.warning("Lock acquire: inherited lock handoff (fd %s) not adopted; "
                                    "acquiring normally", inherited_fd, exc_info=True)
        # -----------------------------------------------------------

        try:
            self._lock_fd = os.open(self._lock_path, os.O_CREAT | os.O_RDWR, self._perms_int)
            fcntl.fcntl(self._lock_fd, fcntl.F_SETFD, fcntl.FD_CLOEXEC)
            fcntl.flock(self._lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except (BlockingIOError, OSError) as exc:
            if self._lock_fd is not None:
                try:
                    os.close(self._lock_fd)
                except OSError:
                    pass
                self._lock_fd = None
            # Only EWOULDBLOCK means "held by another instance".  Anything
            # else (EACCES on a lock file left by another user, ENOENT,
            # EMFILE, ENOLCK ...) is a local failure that must be visible
            # and must never be mistaken for a live lock holder.
            self._acquire_contended = isinstance(exc, BlockingIOError)
            if not self._acquire_contended:
                self.logger.error("Lock acquire failed on %s (%s); this is not lock contention",
                                  self._lock_path, exc)
            return False

        # 1. Read old state (independent)
        try:
            old_data = self._read_old_state()
        except Exception:
            self.logger.warning("Lock acquire: error reading old state file", exc_info=True)
            old_data = {}

        # 2. Clean up leftover pactl modules (independent)
        try:
            self._cleanup_leftover(old_data)
        except Exception:
            self.logger.warning("Lock acquire: error cleaning up leftover pactl modules", exc_info=True)

        # 3. Restore persisted volumes/latencies (independent)
        try:
            if self._persistence_settings.persist_volumes_enabled and "volumes" in old_data:
                self._data["volumes"].update(old_data["volumes"])
            self._restore_latencies(old_data)
        except Exception:
            self.logger.warning("Lock acquire: error restoring persisted volumes/latencies", exc_info=True)

        self._held = True
        self._mark_dirty()
        self._write_state()
        self._flush_thread = threading.Thread(target=self._flush_worker, daemon=self._thread_settings.use_daemon_threads)
        self._flush_thread.start()
        self.logger.info("Lock acquired (PID: %s)", self._data["pid"])
        return True

    def _roll_back_adoption(self, fd: int):
        """Undo an inherited-descriptor adoption whose later step failed.

        Stops the flush worker the adoption started, if any, and resets the
        ownership state so the normal path starts from "not held"; then unlocks
        and closes the adopted descriptor. It is closed here, exactly once:
        ``_lock_fd`` no longer names it, so ``release()`` cannot close it again.
        """
        with self._lock_mutex:
            self._held = False
            self._dirty = False
            self._lock_fd = None
            worker, self._flush_thread = self._flush_thread, None
            self._cv.notify_all()
        if worker is not None and worker.is_alive():
            worker.join(timeout=self._flush_thread_join_timeout)
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        try:
            os.close(fd)
        except OSError:
            pass

    def _read_old_state(self) -> dict:
        """Best-effort read of the previous session's state file.

        A MISSING file is the normal first-start / cleaned-exit case and
        stays silent by contract.  A file that exists but cannot be read
        or parsed is logged HERE, once, with the path and the exception:
        the callers' own "error reading old state file" warnings never fire
        because this method does not re-raise, so without this log a torn
        write or corrupt file would silently drop persisted volumes,
        latencies and leftover pactl module ids.  The ``{}`` return
        contract is unchanged -- every caller keeps its cleanup and
        fallback semantics (MAINT-002).
        """
        try:
            with open(self._state_path, "r", encoding=self._state_settings.state_encoding) as f:
                return json.load(f)
        except FileNotFoundError:
            return {}
        except Exception as exc:
            self.logger.warning(
                "Lock state file %s exists but is unreadable; ignoring its contents: %s",
                self._state_path, exc)
            return {}

    def _cleanup_leftover(self, old: dict):
        my_pid = os.getpid()
        settings = self._cleanup_settings
        seen = set()
        for module_id in (*old.get("loopback_ids", []), *old.get("module_ids", [])):
            if not module_id or str(module_id) in seen:
                continue
            seen.add(str(module_id))
            argv = [settings.pactl_cmd, *settings.pactl_unload_module, str(module_id)]
            try:
                result = subprocess.run(argv, capture_output=True, check=False,
                                        timeout=settings.cleanup_command_timeout)
            except subprocess.TimeoutExpired:
                self.logger.warning("Audio cleanup module %s timed out; outcome unknown; not retried", module_id)
                continue
            if result.returncode != 0:
                self.logger.warning("Audio cleanup module %s returned %s; not retried", module_id, result.returncode)
        old_pid = old.get("pid")
        if old_pid and old_pid != my_pid:
            # CLEANUP.SIGNAL / LOCK.PID_REUSE_THRESHOLD: construction profile.
            stale = self._stale_owner_settings
            try:
                proc = psutil.Process(old_pid)
                # Guard 1: creation time within the captured PID-reuse tolerance
                # of the recorded start time.
                if abs(proc.create_time() - old.get("start_time", 0)) > stale.pid_reuse_threshold:
                    return
                # Guard 2: executable must match this interpreter.
                try:
                    proc_exe = proc.exe()
                    if proc_exe and os.path.realpath(proc_exe) != os.path.realpath(sys.executable):
                        return
                except psutil.NoSuchProcess:
                    return
                except psutil.AccessDenied:
                    self.logger.warning("Lock acquire: AccessDenied checking exe for PID %s; aborting kill", old_pid)
                    return
                # Guard 3: cmdline must contain our application identifier
                try:
                    cmdline = proc.cmdline()
                    # LOCK.OWNER_CMDLINE_MARKERS / OWNER_CMDLINE_SUFFIXES.
                    if not stale.owner_cmdline_matches(cmdline):
                        return
                except psutil.NoSuchProcess:
                    return
                except psutil.AccessDenied:
                    self.logger.warning(
                        "Lock acquire: AccessDenied checking cmdline for PID %s; aborting kill", old_pid
                    )
                    return
            except psutil.NoSuchProcess:
                return
            except Exception as exc:
                # An identity guard that cannot be evaluated withholds the signal,
                # like the explicit AccessDenied aborts above. It previously fell
                # through to the kill without the remaining identity checks.
                self.logger.warning(
                    "Lock acquire: cannot verify previous instance PID %s (%s); not signalled", old_pid, exc)
                return
            try:
                os.kill(old_pid, stale.cleanup_signum)
            except ProcessLookupError:
                # Exited between the identity checks and the signal.
                self.logger.debug("Lock acquire: previous instance PID %s already exited", old_pid)
            except Exception as exc:
                self.logger.warning("Lock acquire: could not signal previous instance PID %s with %s: %s",
                                    old_pid, stale.cleanup_signal, exc)
            else:
                self.logger.info("Lock acquire: signalled previous instance PID %s with %s",
                                 old_pid, stale.cleanup_signal)

    def mark_restart(self):
        if not self._held:
            return
        if not self._persistence_settings.mark_restart_flag:
            return
        with self._lock_mutex:
            self._data["restarting"] = True
            self._data["restart_time"] = time.time()
            self._mark_dirty()
            self._cv.notify()
        self._write_state()

    def _mark_dirty(self):
        # Caller holds _lock_mutex.
        self._write_seq += 1
        self._dirty = True

    def _schedule_write(self):
        with self._lock_mutex:
            self._mark_dirty()
            self._cv.notify()

    def _flush_worker(self):
        while True:
            with self._lock_mutex:
                while not self._dirty and self._held:
                    self._cv.wait(timeout=self._flush_delay)
                if not self._held:
                    break
                if not self._dirty:
                    continue
            try:
                self._write_state()
            except Exception:
                # _write_state_once already contains serialization and I/O
                # failures; this only keeps an unexpected escape from ending
                # the flush thread (state would silently stop persisting).
                # Back off like a failed write so a persistent fault cannot
                # become a hot loop.
                self.logger.error("Lock state flush worker: unexpected error; retrying", exc_info=True)
                time.sleep(self._flush_delay)

    def _write_state(self):
        if self._write_state_once():
            # Back off outside _io_lock so other writers are not held up.
            time.sleep(self._flush_delay)

    def _write_state_once(self):
        """One serialize-and-write attempt; True when it failed (the caller backs off)."""
        failed = False
        with self._io_lock:
            with self._lock_mutex:
                if not self._dirty or not self._held:
                    return False
                try:
                    data_copy = json.dumps(self._data).encode(self._state_settings.state_encoding)
                except Exception as e:
                    # The flush worker retries for as long as the state stays dirty.
                    # Without a back-off this was a hot loop that logged an ERROR
                    # with a traceback on every pass.  Report once per streak.
                    if self._state_write_failing:
                        self.logger.debug("State serialization still failing: %s", e)
                    else:
                        self._state_write_failing = True
                        self.logger.error("State serialization failed: %s", e, exc_info=True)
                    return True
                seq = self._write_seq
            try:
                tmp_path = self._state_path + self._state_tmp_suffix
                perms = self._perms_int

                def private_opener(path, flags):
                    # O_NOFOLLOW: never write through a symlink planted at the
                    # temp path.  The file is created with the configured mode
                    # (not the umask default) so it is never more open than
                    # LOCK.PERMS, not even before the chmod below.
                    return _OS_OPEN(path, flags | os.O_NOFOLLOW, perms)

                with open(tmp_path, "wb", opener=private_opener) as f:
                    f.write(data_copy)
                    f.flush()
                    os.fsync(f.fileno())
                os.chmod(tmp_path, self._perms_int)
                os.replace(tmp_path, self._state_path)
                # fsync directory for durability - guard empty dirname
                try:
                    dir_name = os.path.dirname(self._state_path)
                    if dir_name:
                        dir_fd = os.open(dir_name, os.O_DIRECTORY)
                        try:
                            os.fsync(dir_fd)
                        finally:
                            os.close(dir_fd)
                except Exception:
                    pass
                with self._lock_mutex:
                    # A change made during this write keeps the state dirty.
                    if self._write_seq == seq:
                        self._dirty = False
                if self._state_write_failing:
                    self._state_write_failing = False
                    self.logger.info("State write recovered: %s", self._state_path)
            except Exception as e:
                # Serialized by _io_lock.  A persistent failure (full or removed
                # state directory) would otherwise log an ERROR on every retry.
                if self._state_write_failing:
                    self.logger.debug("State write still failing: %s", e)
                else:
                    self._state_write_failing = True
                    self.logger.error("State write failed: %s", e)
                failed = True
        return failed

    def update(self, loopback_ids=None, module_ids=None):
        if not self._held:
            return
        with self._lock_mutex:
            if loopback_ids is not None:
                self._data["loopback_ids"] = list(loopback_ids)
            if module_ids is not None:
                self._data["module_ids"] = list(module_ids)
            self._schedule_write()

    def add_loopback_id(self, lid: str):
        if not self._held:
            return
        with self._lock_mutex:
            if lid not in self._data["loopback_ids"]:
                self._data["loopback_ids"].append(lid)
                self._schedule_write()

    def remove_loopback_id(self, lid: str):
        if not self._held:
            return
        with self._lock_mutex:
            if lid in self._data["loopback_ids"]:
                self._data["loopback_ids"].remove(lid)
                self._schedule_write()

    def add_module_id(self, mid: str):
        if not self._held:
            return
        with self._lock_mutex:
            if mid not in self._data["module_ids"]:
                self._data["module_ids"].append(mid)
                self._schedule_write()

    def remove_module_id(self, mid: str):
        if not self._held:
            return
        with self._lock_mutex:
            if mid in self._data["module_ids"]:
                self._data["module_ids"].remove(mid)
                self._schedule_write()

    def set_volume(self, mac: str, volume: str):
        if not self._held:
            return
        if not self._persistence_settings.persist_volumes_enabled:
            return
        with self._lock_mutex:
            self._data["volumes"][mac] = volume
            self._schedule_write()

    def get_volume(self, mac: str, default=None):
        with self._lock_mutex:
            return self._data["volumes"].get(mac, default)

    def set_latencies(self, lat1: int, lat2: int):
        if not self._held:
            return
        if not self._persistence_settings.persist_latencies_enabled:
            return
        with self._lock_mutex:
            self._data["latencies"] = {"lat1": lat1, "lat2": lat2}
            self._schedule_write()

    def get_latencies(self) -> dict[str, int]:
        with self._lock_mutex:
            return self._data.get("latencies", {})

    def get_known_module_ids(self) -> list[str]:
        with self._lock_mutex:
            return list(self._data.get("module_ids", [])) + list(self._data.get("loopback_ids", []))

    def release(self, remove_state: bool = True):
        if not self._held:
            return
        self._write_state()
        with self._lock_mutex:
            self._held = False
            self._dirty = False
            self._cv.notify_all()
        # A worker whose start() failed was never running and cannot be joined.
        if self._flush_thread is not None and self._flush_thread.is_alive():
            self._flush_thread.join(timeout=self._flush_thread_join_timeout)
        with self._lock_mutex:
            # Remove the files while the lock is STILL HELD: state file first,
            # then the lock file, then unlock.  Doing it after the unlock left a
            # window in which a new instance could take the lock and have its
            # freshly written state file deleted by this one, or run next to a
            # third instance on a re-created lock file.
            if self._persistence_settings.remove_on_exit:
                if remove_state:
                    try:
                        os.remove(self._state_path)
                    except FileNotFoundError:
                        pass
                    except Exception as exc:
                        # A state file left behind is read again at the next start.
                        self.logger.warning("Lock release: could not remove state file %s: %s",
                                            self._state_path, exc)
                try:
                    os.remove(self._lock_path)
                except FileNotFoundError:
                    pass
                except Exception as exc:
                    self.logger.debug("Lock release: could not remove lock file %s: %s", self._lock_path, exc)
            if self._lock_fd is not None:
                try:
                    fcntl.flock(self._lock_fd, fcntl.LOCK_UN)
                except OSError:
                    pass
                try:
                    os.close(self._lock_fd)
                except OSError:
                    pass
                self._lock_fd = None
        self.logger.info("Lock released%s", "" if remove_state else " (state kept for restart)")

    def health(self) -> dict:
        with self._lock_mutex:
            return {"held": self._held, "dirty": self._dirty, "pid": self._data.get("pid")}

    def request_gui_reopen(self) -> bool:
        """Signal the lock-holding process to reopen its GUI.
        Returns True if a signal was sent, False otherwise.
        """
        if self._held:
            return False
        if self._acquire_contended is False:
            # The failed acquire was a local error, not a live holder: the
            # state file's pid is unproven (possibly stale/recycled) and a
            # signal could terminate an unrelated process.
            return False
        old_data = self._read_old_state()
        old_pid = old_data.get("pid")
        if not old_pid:
            return False
        # The pid comes from a file: only a real process id is acceptable
        # (never a non-int, bool, 0/1, or a negative process-group /
        # broadcast target such as -1).
        if not isinstance(old_pid, int) or isinstance(old_pid, bool) or old_pid <= 1:
            return False
        try:
            # LOCK.GUI_REOPEN_SIGNAL is validated/resolved at construction using
            # the same contract as the handler in app/application.py.
            sig = self._gui_reopen_settings.signal_number
            os.kill(old_pid, sig)
            return True
        except Exception:
            return False

    def _atexit(self):
        if self._held:
            self.release()
