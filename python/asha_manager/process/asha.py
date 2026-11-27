import codecs
import fcntl
import os
import pty
import select
import shutil
import signal
import subprocess
import threading
import time

import psutil

from . import helper_text

from ..config.settings import AshaSinkSourceSettings, ExistingSinkCleanupSettings, AshaTerminationSignalSettings, AshaLaunchCommandSettings, AshaStartupReadinessSettings, AshaCapabilitySettings, ProcessSettings, BuildCommandSettings, AshaCleanupTimingSettings


class AshaProcessManager:
    def __init__(self, settings: ProcessSettings, logger, requested_volume=None):
        self._startup_readiness_settings = AshaStartupReadinessSettings.capture(settings)
        self._launch_command_settings = AshaLaunchCommandSettings.capture(settings)
        self._termination_signal_settings = AshaTerminationSignalSettings.capture(settings)
        self._existing_cleanup_settings = ExistingSinkCleanupSettings.capture(settings)
        self._capability_settings = AshaCapabilitySettings.capture(settings)
        self._cleanup_timing = AshaCleanupTimingSettings.from_process_settings(settings)
        self._build_commands = BuildCommandSettings.from_process_settings(settings)
        # Binary location and source/build policy: validated and
        # resolved once, before any lock or process resource exists.
        self._source_settings = AshaSinkSourceSettings.capture(settings)
        # Last GUI-requested volume (RequestedVolumeState, wired by
        # bootstrap): every launch AFTER a GTK request feeds the requested
        # byte to the sink converted with hex_to_volume; the running sink
        # is never adjusted (ASHA.SINK_VOLUME semantics), so the first
        # launch keeps the configured value and the next one -- the second
        # session onward -- carries the requested byte.  None (minimal/test
        # wiring) keeps the configured value on every launch.
        self._requested_volume = requested_volume
        self.settings = settings
        self.logger = logger
        self._target_path = None
        self._terminate_events = {}
        self._terminate_lock = threading.Lock()
        self._use_process_group = settings.use_process_group
        # Only groups created by this manager may be signalled as groups.
        # Foreign/pre-existing processes retain the conservative PID-only path.
        self._owned_groups = set()

    # ------------------------------------------------------------------
    # Lifecycle event helpers (DEBUG-level, integrated with the existing
    # logger; the [SINK-LIFECYCLE] prefix makes them greppable as a
    # sequence alongside the [SNAPSHOT]/[SINK-OUTPUT]/[DISPATCH-TRACE] tags)
    # ------------------------------------------------------------------

    def _lc(self, event: str, message: str, *args):
        self.logger.debug("[SINK-LIFECYCLE] %s %s", event, message % args if args else message)

    def resolve_signal(self, name, default):
        """Resolve a signal name like 'SIGINT' to its number."""
        try:
            return getattr(signal, str(name).upper(), default)
        except Exception:
            return default

    def _signal_target(self, pid, sig):
        with self._terminate_lock:
            group_owned = pid in self._owned_groups
        if group_owned:
            os.killpg(pid, sig)
        else:
            os.kill(pid, sig)

    def send_signal(self, pid, name) -> bool:
        """Send one signal to pid.  Returns True when delivered.

        Accepts a resolved signal.Signals member (captured termination profile)
        or, for direct callers, a name resolved by the historical resolver.
        """
        if isinstance(name, signal.Signals):
            sig, name = name, name.name  # log the name, not the integer text
        else:
            sig = self.resolve_signal(name, signal.SIGTERM)
        try:
            self._signal_target(pid, sig)
            return True
        except ProcessLookupError:
            self._lc("ASHA_SIGNAL_TARGET_GONE", "pid=%s signal=%s (already exited)", pid, name)
            return False
        except Exception as e:
            self.logger.debug("[SINK-PROCESS] send_signal(pid=%s, %s) failed: %s", pid, name, e)
            return False

    def wait_exit(self, proc, timeout) -> bool:
        """Bounded wait for the child to exit.  True = exited (and reaped)."""
        if proc is None:
            return False
        deadline = time.monotonic() + timeout
        try:
            proc.wait(timeout=timeout)
            with self._terminate_lock:
                group_owned = proc.pid in self._owned_groups
            if group_owned:
                # A dead/reaped leader does not prove that its children exited.
                # Keep the same caller budget; never extend it for descendants.
                while True:
                    try:
                        os.killpg(proc.pid, 0)
                    except ProcessLookupError:
                        with self._terminate_lock:
                            self._owned_groups.discard(proc.pid)
                        break
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return False
                    time.sleep(min(self._cleanup_timing.kill_poll_interval, remaining))
            return True
        except Exception:
            return False

    def close_session_fds(self, proc, master_fd, is_pty):
        """Close the Python-side descriptors of one ASHA session.

        Idempotent and never raises: the PTY master (pty mode) or the
        captured stdout (pipe mode) is this process's ownership stake in
        the session; releasing it is required in BOTH lifecycle modes
        (persistent detach and full graceful teardown)."""
        if is_pty:
            if master_fd is not None and master_fd >= 0:
                try:
                    os.close(master_fd)
                except OSError:
                    pass
        else:
            if proc is not None and getattr(proc, "stdout", None) is not None:
                try:
                    proc.stdout.close()
                except Exception:
                    pass

    def reap(self, proc, timeout):
        """Bounded waitpid-equivalent; returns the returncode or None."""
        if proc is None:
            return None
        try:
            return proc.wait(timeout=timeout)
        except Exception:
            return None

    def pid_alive(self, pid):
        """True/False when determinable, None otherwise."""
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False
        except Exception:
            return None

    def _get_target_path(self):
        if self._target_path:
            return self._target_path
        exe = self._source_settings.executable_path
        if os.path.isfile(exe):
            self._target_path = os.path.realpath(exe)
            self._note_internal_source_staleness()
        return self._target_path

    def _note_internal_source_staleness(self):
        """Warn once when the internal build predates the bundled source.

        An existing internal checkout is never re-seeded (an existing binary is
        used as is), so after the application is upgraded the binary can come
        from an older bundled sink -- one that may lack control commands this
        version relies on. Comparing the two commit manifests makes that visible.
        """
        source = self._source_settings
        if not source.internal or getattr(self, '_internal_staleness_noted', False):
            return
        self._internal_staleness_noted = True
        try:
            with open(os.path.join(source.clone_path, source.source_commit_file), 'r', encoding='utf-8') as fh:
                built = fh.read().strip()
            with open(source.source_commit_path, 'r', encoding='utf-8') as fh:
                bundled = fh.read().strip()
        except OSError:
            return
        if built != bundled:
            self.logger.warning(
                "[SINK-PROCESS] the internal sink build in %s was seeded from commit %s but this application "
                "bundles %s; remove that directory to rebuild from the bundled source",
                source.clone_path, built, bundled)

    def is_running(self) -> bool:
        target = self._get_target_path()
        if not target:
            return False
        for proc in psutil.process_iter(["exe"]):
            try:
                if proc.info["exe"] and os.path.samefile(proc.info["exe"], target):
                    return True
            except Exception:
                pass
        return False

    def kill_existing(self):
        # CLEANUP.SIGNAL / CLEANUP.PROC_NAME: construction profile, validated
        # before any effects (unknown names no longer fall back to SIGTERM).
        cleanup = self._existing_cleanup_settings
        sig = cleanup.cleanup_signum
        target = self._get_target_path()
        my_uid = os.getuid()
        my_pid = os.getpid()
        proc_name = cleanup.proc_name
        for proc in psutil.process_iter(["pid", "uids", "exe", "name"]):
            try:
                uids = proc.info.get("uids")
                if uids and hasattr(uids, "real") and uids.real != my_uid:
                    continue
                # This application is never an existing sink, even when a
                # configured PROC_NAME happens to equal its own process name.
                if proc.info.get("pid") == my_pid:
                    continue
                matched = False
                if target and proc.info.get("exe"):
                    try:
                        matched = os.path.samefile(proc.info["exe"], target)
                    except Exception:
                        pass
                basis = "exe" if matched else None
                if not matched and proc_name and proc.info.get("name") == proc_name:
                    matched, basis = True, "name"
                if matched:
                    try:
                        os.kill(proc.info["pid"], sig)
                    except ProcessLookupError:
                        continue    # exited between the scan and the signal: nothing left to clean up
                    except OSError as exc:
                        # A matched stale sink that cannot be signalled will
                        # usually make the new start fail; do not hide why.
                        self.logger.warning(
                            "Stale ASHA process pid=%s (match=%s) could not be signalled with %s: %s",
                            proc.info["pid"], basis, cleanup.cleanup_signal, exc)
                        continue
                    self._lc("ASHA_STALE_SIGNALLED", "pid=%s signal=%s match=%s",
                             proc.info["pid"], cleanup.cleanup_signal, basis)
            except Exception:
                pass

    def _verify_checkout(self, clone_dir) -> bool:
        """Compare the checkout identity with EXPECTED_COMMIT when VERIFY_COMMIT is on.

        'external' sink source: the checkout is verified with the configured
        GIT_REV_PARSE_CMD (the historical behavior, unchanged). 'internal'
        sink source: the checkout was seeded from the bundled copy and has no
        .git, so its identity is the stripped content of the bundled commit
        manifest (SOURCE_COMMIT_FILE); the same exact comparison and the same
        error messages apply. VERIFY_COMMIT off or an empty pin never verifies
        (an empty pin is only reachable for the internal source; the external
        source refuses it earlier).
        """
        source = self._source_settings
        if not (source.expected_commit and source.verify_commit):
            return True
        commands = self._build_commands
        try:
            if source.internal:
                with open(os.path.join(clone_dir, source.source_commit_file), 'r', encoding='utf-8') as fh:
                    actual_commit = fh.read().strip()
            else:
                # ASHA_BUILD.GIT_REV_PARSE_CMD.
                result = subprocess.run(
                    list(commands.git_rev_parse_cmd),
                    cwd=clone_dir, capture_output=True, text=True, check=True, timeout=commands.revision_timeout,
                    **helper_text.current().popen_kwargs()
                )
                actual_commit = result.stdout.strip()
        except subprocess.CalledProcessError as e:
            self.logger.error("Could not verify commit: %s", e)
            return False
        except Exception as e:
            self.logger.error("Could not verify commit: %s", e, exc_info=True)
            return False
        if actual_commit != source.expected_commit:
            self.logger.error(
                "ASHA clone commit mismatch: expected %s, got %s. Aborting.",
                source.expected_commit,
                actual_commit,
            )
            return False
        return True

    # Outcome of _seed_from_vendored_source:
    #   'seeded'      -- CLONE_DIR was materialized from the vendored source
    #                    (identity recorded from the manifest at seed time).
    #   'unavailable' -- seeding not configured or the source directory does not
    #                    exist; the caller falls back to the network clone.
    #   'refused'     -- the seed source is present but unusable (unreadable or
    #                    mismatching manifest, copy or rename failure): abort the
    #                    build attempt, never fall back to the network clone.
    def _seed_from_vendored_source(self, clone_dir) -> str:
        """Materialize the internal checkout from the application's bundled sink source.

        The bundled tree is copied through a temporary sibling directory and
        moved into place with a single rename, so CLONE_DIR never appears in a
        partially populated state. The manifest named by SOURCE_COMMIT_FILE must
        be readable (identity requirement, independent of VERIFY_COMMIT); its
        stripped content is compared with EXPECTED_COMMIT exactly when
        VERIFY_COMMIT is on. A seed that cannot be completed or identified is a
        refusal: the pinned source this application shipped cannot be trusted by
        silently switching to a different origin (the network clone).
        """
        source = self._source_settings
        if not source.source_dir or not os.path.isdir(source.source_path):
            self.logger.error(
                "ASHA.SINK_SOURCE is 'internal' but the bundled sink source %r (ASHA_BUILD.SOURCE_DIR) "
                "does not exist; there is no network fallback for the internal source. Install the "
                "application with its native/ directory, fix ASHA_BUILD.SOURCE_DIR, or use "
                "ASHA.SINK_SOURCE 'external'.", source.source_path)
            return 'unavailable'
        try:
            with open(source.source_commit_path, 'r', encoding='utf-8') as fh:
                vendored_commit = fh.read().strip()
        except Exception as e:
            self.logger.error(
                "Bundled sink source %s has no readable %s manifest (%s); refusing to seed. "
                "Fix ASHA_BUILD.SOURCE_DIR or use ASHA.SINK_SOURCE 'external'.",
                source.source_path, source.source_commit_file, e)
            return 'refused'
        if source.verify_commit and source.expected_commit and vendored_commit != source.expected_commit:
            self.logger.error(
                "Bundled sink source commit mismatch: expected %s, manifest says %s. Aborting.",
                source.expected_commit, vendored_commit)
            return 'refused'
        staging = f"{clone_dir}.seed-{os.getpid()}"
        try:
            if os.path.exists(staging):
                shutil.rmtree(staging, ignore_errors=True)
            shutil.copytree(source.source_path, staging)
            os.rename(staging, clone_dir)
        except Exception as e:
            shutil.rmtree(staging, ignore_errors=True)
            self.logger.error(
                "Failed to seed ASHA source from %s into %s: %s", source.source_path, clone_dir, e,
                exc_info=True)
            return 'refused'
        self.logger.info(
            "[SINK-PROCESS] seeded the internal ASHA source from the bundled copy %s (commit %s) into %s",
            source.source_path, vendored_commit, clone_dir)
        return 'seeded'

    def _auto_build(self) -> bool:
        commands = self._build_commands
        source = self._source_settings
        if not source.auto_build:
            return True

        # SECURITY: Auto-build without commit verification is dangerous.
        # Require an explicit EXPECTED_COMMIT when auto-build is enabled.  The
        # captured profile already refuses this combination before any effect;
        # the check stays at the point of use.
        if not source.internal and not source.expected_commit:
            self.logger.error(
                "SECURITY: auto_build is enabled but expected_commit is empty. "
                "Set APP.EXPECTED_COMMIT to a known-good commit hash, or disable auto_build."
            )
            return False

        clone_dir = source.clone_path
        build_dir = source.build_dir
        exe = source.executable_path
        if os.path.isfile(exe):
            return True

        if not os.path.isdir(clone_dir):
            if source.internal:
                # Internal source: seeded from the copy bundled with this
                # application (needs neither git nor the network; a seeded tree
                # has no .git, its identity is the bundled manifest). Never
                # falls back to the network clone.
                if self._seed_from_vendored_source(clone_dir) != 'seeded':
                    return False
            else:
                try:
                    # ASHA_BUILD.GIT_CMD.
                    subprocess.run(
                        list(commands.git_cmd)
                        + [source.repo_url, clone_dir], check=True, timeout=commands.clone_timeout)
                except Exception as e:
                    self.logger.error("Failed to clone ASHA repository: %s", e, exc_info=True)
                    return False
        if not self._verify_checkout(clone_dir):
            return False

        os.makedirs(build_dir, exist_ok=True)
        # ASHA_BUILD.BUILD_LOCK_FILE / BUILD_LOCK_PERMS.
        lock_file = source.build_lock_path
        fd = None
        lock_acquired = False
        try:
            fd = os.open(lock_file, os.O_CREAT | os.O_RDWR, source.build_lock_perms)
            deadline = time.monotonic() + commands.lock_timeout
            while True:
                if time.monotonic() >= deadline:
                    raise TimeoutError('Build lock acquisition deadline expired')
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    lock_acquired = True
                    break
                except BlockingIOError:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        raise TimeoutError('Build lock acquisition deadline expired') from None
                    time.sleep(min(commands.lock_poll_interval, remaining))
            if not os.path.isfile(exe):
                # ASHA_BUILD.CMAKE_CMD / MAKE_CMD.
                subprocess.run(
                    list(commands.cmake_cmd + commands.cmake_args),
                    cwd=build_dir, check=True, timeout=commands.configure_timeout)
                subprocess.run(
                    list(commands.make_cmd + commands.make_args),
                    cwd=build_dir, check=True, timeout=commands.build_timeout)
        except subprocess.CalledProcessError as e:
            self.logger.error("Build failed: %s", e)
            return False
        except Exception as e:
            self.logger.error("Build failed: %s", e, exc_info=True)
            return False
        finally:
            if fd is not None:
                try:
                    if lock_acquired:
                        fcntl.flock(fd, fcntl.LOCK_UN)
                finally:
                    os.close(fd)

        if self._capability_settings.auto_setcap:
            try:
                # APP.SETCAP_TIMEOUT.
                subprocess.run(
                    list(self._capability_settings.setcap_cmd) + [exe], check=True,
                    timeout=self._capability_settings.setcap_timeout)
            except Exception:
                self.logger.warning("setcap may have failed; continuing")

        return True

    def start(self):
        cleanup = self._cleanup_timing
        t_start = time.monotonic()
        if self.is_running():
            self.logger.debug("[SINK-PROCESS] existing process found; killing before start")
            self.kill_existing()
            # Poll until the old process actually dies instead of blind sleep
            deadline = time.monotonic() + cleanup.kill_existing_deadline
            while self.is_running():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                time.sleep(min(cleanup.kill_poll_interval, remaining))
            if self.is_running():
                self.logger.error("Existing ASHA process refused to die; aborting start")
                return None
            self.logger.debug(
                "[SINK-PROCESS] existing process gone after %.3fs", time.monotonic() - t_start)
            # Separate post-disappearance gap, never a substitute for checking exit.
            # No claim that elapsed time establishes Bluetooth/audio readiness.
            if cleanup.kill_settle_delay > 0:
                time.sleep(cleanup.kill_settle_delay)
        if not self._auto_build():
            return None
        exe = self._get_target_path()
        if not exe:
            return None
        launch = self._launch_command_settings
        use_pty = launch.use_pty
        # Wrapper normalization (None/"" none, string one token, None/"" entries
        # dropped) and argv validation happened at capture, before any effects.
        # Field direction (2026-10-16): a volume requested through the GTK UI
        # (RequestedVolumeState, recorded from ManualGattTrigger) feeds the
        # sink on every launch AFTER the request -- the running sink is never
        # adjusted, so the first launch keeps the configured ASHA.SINK_VOLUME
        # and the next one (the second session onward) carries the requested
        # byte converted with hex_to_volume (the exact inverse of the sink's
        # two's-complement encoding; the sink's --volume rejects values > 0).
        requested = (self._requested_volume.signed_volume()
                     if self._requested_volume is not None else None)
        if requested is None:
            cmd = launch.command(exe)
        else:
            cmd = launch.command(exe, volume=requested)
            self.logger.info(
                "Sink launch --volume %s (last GUI-requested byte %s)",
                requested, self._requested_volume.volume())
        master_fd = None
        proc = None
        started_ok = False
        try:
            if use_pty:
                master_fd, slave_fd = pty.openpty()
                try:
                    proc = subprocess.Popen(
                        cmd, start_new_session=self._use_process_group, stdin=slave_fd, stdout=slave_fd,
                        stderr=slave_fd, close_fds=launch.close_fds
                    )
                except Exception:
                    os.close(master_fd)
                    master_fd = None
                    raise
                finally:
                    os.close(slave_fd)
            else:
                proc = subprocess.Popen(
                    cmd, start_new_session=self._use_process_group, stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT, close_fds=launch.close_fds
                )
                master_fd = proc.stdout.fileno()
            if self._use_process_group:
                with self._terminate_lock:
                    self._owned_groups.add(proc.pid)
            self._lc("ASHA_PROCESS_CREATED", "pid=%s cmd=%r pty=%s", proc.pid, cmd, use_pty)

            ready_marker = self._startup_readiness_settings.startup_ready_marker
            ready_timeout = self._startup_readiness_settings.startup_ready_timeout
            wait_t0 = time.monotonic()
            if ready_marker:
                deadline = wait_t0 + ready_timeout
                buf = ""
                line_buf = ""
                # Bound the marker-scan buffer: `ready_marker in buf` is O(len)
                # per chunk and buf grew without limit when the marker was
                # delayed. The tail always holds any just-completed marker
                # (cap >> marker length), so detection semantics are unchanged.
                buf_cap = max(len(ready_marker) * 2, 4096)
                marker_found = False
                # PARSER.ENCODING / PARSER.DECODE_ERRORS (the ASHA output codec).
                # Incremental: a character split across reads is reassembled.
                # With strict, undecodable output fails this start (below).
                decoder = codecs.getincrementaldecoder(
                    self._startup_readiness_settings.parser_encoding)(
                    self._startup_readiness_settings.parser_decode_errors)

                def _flush_line_buf():
                    # The marker check below matches against `buf` (the
                    # full accumulated text) without requiring a
                    # trailing newline, so it can -- and, per a real
                    # reproduction, reliably does under some timing --
                    # `break` the instant the marker text itself has
                    # arrived but before the newline that would end it
                    # arrives in a later read.  Without this, that
                    # final line sits in line_buf, never reaching the
                    # `for line in complete` raw-logging loop (complete
                    # is only ever populated by a "\n" split), so the
                    # single most useful line of ASHA startup output --
                    # the ready marker itself -- was silently dropped
                    # whenever this race went the unlucky way. Called at
                    # every loop exit (marker found, timeout, process
                    # death) so nothing buffered is ever lost.
                    nonlocal line_buf
                    remainder = line_buf.rstrip("\r")
                    if remainder:
                        self.logger.info("[SINK-OUTPUT] %s", remainder)
                    line_buf = ""

                flags_original = fcntl.fcntl(master_fd, fcntl.F_GETFL)
                fcntl.fcntl(master_fd, fcntl.F_SETFL, flags_original | os.O_NONBLOCK)
                self.logger.debug(
                    "[SINK-PROCESS] waiting for ready marker %r (timeout=%.1fs)",
                    ready_marker, ready_timeout)
                while time.monotonic() < deadline:
                    if proc.poll() is not None:
                        self.logger.error("ASHA terminated during readiness wait")
                        _flush_line_buf()
                        return None
                    ready, _, _ = select.select([master_fd], [], [], self._startup_readiness_settings.select_timeout)
                    if ready:
                        try:
                            data = os.read(master_fd, self._startup_readiness_settings.read_buf_size)
                            if data:
                                text = decoder.decode(data)
                                buf += text
                                # Check BEFORE trimming: ASHA.READ_BUF_SIZE may be larger
                                # than the cap, and one read could then carry the marker
                                # and more than `buf_cap` characters after it.
                                marker_now = ready_marker in buf
                                if len(buf) > buf_cap:
                                    buf = buf[-buf_cap:]
                                # Route every line to DEBUG as it arrives,
                                # not just whether the marker eventually
                                # showed up -- this is the ASHA startup
                                # output that must not be silently
                                # hidden, and it is otherwise the single
                                # least-observable phase of the connect
                                # path (a synchronous wait with no
                                # progress indication at all).
                                line_buf += text
                                *complete, line_buf = line_buf.split("\n")
                                for line in complete:
                                    line = line.rstrip("\r")
                                    if line:
                                        self.logger.info("[SINK-OUTPUT] %s", line)
                                if marker_now:
                                    self.logger.asha("ASHA ready marker detected")
                                    marker_found = True
                                    _flush_line_buf()
                                    break
                        except BlockingIOError:
                            pass
                else:
                    self.logger.warning("ASHA ready marker not detected within timeout; proceeding")
                    _flush_line_buf()
                self.logger.debug(
                    "[SINK-PROCESS] readiness wait finished in %.3fs (marker_found=%s)",
                    time.monotonic() - wait_t0, marker_found)
            else:
                time.sleep(self._startup_readiness_settings.startup_delay)
                if proc.poll() is not None:
                    self.logger.error("ASHA terminated immediately")
                    return None

            # Preserve existing flags instead of overwriting
            flags = fcntl.fcntl(master_fd, fcntl.F_GETFL)
            fcntl.fcntl(master_fd, fcntl.F_SETFL, flags | os.O_NONBLOCK)
            self.logger.asha("ASHA sink started (PID: %d)", proc.pid)
            started_ok = True
            self._lc("ASHA_PROCESS_STARTED", "pid=%s startup=%.3fs", proc.pid, time.monotonic() - t_start)
            self.logger.debug(
                "[SINK-PROCESS] start() total %.3fs (PID %d)", time.monotonic() - t_start, proc.pid)
            return (proc.pid, proc, master_fd, use_pty)

        except Exception as e:
            self.logger.error("Failed to start ASHA: %s", e, exc_info=True)
            return None

        finally:
            if not started_ok and proc is not None:
                self.terminate(proc.pid, proc, master_fd, use_pty)
                master_fd = None  # terminate owns descriptor cleanup
            if not started_ok and master_fd is not None:
                if use_pty:
                    try:
                        os.close(master_fd)
                    except OSError:
                        pass
                elif proc is not None and proc.stdout is not None:
                    try:
                        proc.stdout.close()
                    except OSError:
                        pass

    @staticmethod
    def _pause_or_reap(proc, interval):
        """Pause up to ``interval`` between liveness probes, returning early when the child exits.

        The sink is a direct child: once it exits it stays a zombie, and ``kill(pid, 0)`` keeps
        succeeding, until someone reaps it.  Sleeping through each probe therefore always burned the
        whole probe window (retry_count x poll_interval, 2 s by default) even when the child exited
        at once.  Waiting on the child instead wakes the loop the moment it exits and reaps it, so the
        next probe sees it gone.  When the child is already reaped (descendants may still be alive in
        its process group) or is not a real Popen, this is the plain sleep it replaces.
        """
        if getattr(proc, 'returncode', 0) is None:
            try:
                proc.wait(timeout=interval)
            except subprocess.TimeoutExpired:
                pass
            return
        time.sleep(interval)

    def terminate(self, pid, proc, master_fd, is_pty, wake_write_fd=None):
        with self._terminate_lock:
            evt = self._terminate_events.get(pid)
            if evt is None:
                evt = threading.Event()
                self._terminate_events[pid] = evt
                do_terminate = True
            else:
                do_terminate = False
        if not do_terminate:
            evt.wait(timeout=self._cleanup_timing.terminate_wait_timeout)
            return
        try:
            if wake_write_fd is not None:
                os.write(wake_write_fd, b"\x00")
            signals = self._termination_signal_settings
            sig_term, sig_kill = signals.terminate_signum, signals.force_kill_signum
            try:
                self._signal_target(pid, sig_term)
            except Exception as exc:
                # The poll/escalation below still decides the outcome.
                self.logger.debug("ASHA terminate: %s to PID %s failed: %s",
                                  signals.terminate_signal, pid, exc)
            for _ in range(self._cleanup_timing.kill_retry_count):
                try:
                    self._signal_target(pid, 0)
                    self._pause_or_reap(proc, self._cleanup_timing.kill_poll_interval)
                except ProcessLookupError:
                    break
            else:
                try:
                    self._signal_target(pid, sig_kill)
                except Exception as exc:
                    self.logger.debug("ASHA terminate: %s to PID %s failed: %s",
                                      signals.force_kill_signal, pid, exc)
            # Guard proc.wait(timeout=2) after SIGKILL against TimeoutExpired.
            try:
                proc.wait(timeout=self._cleanup_timing.post_sigkill_wait_timeout)
            except subprocess.TimeoutExpired:
                self.logger.warning(
                    "ASHA process %s exit not confirmed after termination (%s, force %s)",
                    pid, signals.terminate_signal, signals.force_kill_signal)
        finally:
            try:
                self.close_session_fds(proc, master_fd, is_pty)
            finally:
                with self._terminate_lock:
                    self._owned_groups.discard(pid)
                    self._terminate_events.pop(pid, None)
                    evt.set()
