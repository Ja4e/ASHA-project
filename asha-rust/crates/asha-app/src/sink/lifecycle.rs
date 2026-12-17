// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sink session spawn, readiness, teardown and recovery lifecycle.

use super::*;

impl AshaProcessManager {
    /// [`Self::start`] plus a RESPAWN GATE: `gate` is re-checked at the
    /// two decision points inside the start-lock critical section -
    /// at entry and immediately before the process spawn. The recovery
    /// poll passes `ProcessControl::respawn_allowed`: a GUI "Kill All"
    /// that arms the suspension while a respawn is in flight therefore
    /// either aborts the spawn before it happens or (if the spawn
    /// already passed) lets the kill's [`Self::stop_exclusive`] reap
    /// the fresh session under the same lock - the poll can no longer
    /// resurrect a session the user just killed.
    pub fn start_gated(
        &self,
        gate: &dyn Fn() -> bool,
        events: SpawnEvents,
    ) -> Option<Arc<SinkProcess>> {
        // Serialize the whole stop-then-spawn: a concurrent start
        // (Restart worker vs poll), a stop_exclusive (Kill All) or a
        // second spawn cannot interleave with this check-then-spawn -
        // two interleaved starts both saw "no session" and orphaned
        // the first process; a kill interleaving mid-spawn resurrected
        // what it had just stopped.
        let _start_guard = self.start_lock.lock_recover();
        if !gate() {
            // The kill won the race before we touched anything: no
            // stop, no spawn, nothing torn down.
            return None;
        }
        // One session at a time: an existing process is terminated and
        // Reaped first (kill_existing + the death poll).
        let had_session = self.session.lock_recover().is_some();
        self.stop();
        if had_session && self.kill_settle_delay > 0.0 {
            // ASHA.KILL_SETTLE_DELAY (1.0): the replacement-start pause
            // After the old process cleanup completed.
            self.logger.debug(&format!(
                "ASHA.KILL_SETTLE_DELAY: pausing {:.2}s after the old process cleanup",
                self.kill_settle_delay
            ));
            std::thread::sleep(std::time::Duration::from_secs_f64(self.kill_settle_delay));
        }

        let Some((exe, source)) = self.resolve_executable_detailed() else {
            // Name every directory searched and why each missed, so a
            // Wrong ASHA.TARGET_DIR (the 2026-11-22 field run pointed
            // At a stale extraction while the sink sat next to the
            // Manager) is visible at a glance instead of a bare "not
            // Found".
            let candidates = self.search_names().join(", ");
            let mut searched = String::new();
            if !self.target_dir.is_empty() {
                let state = if std::path::Path::new(&self.target_dir).is_dir() {
                    "no candidate matched"
                } else {
                    "DIRECTORY MISSING"
                };
                searched.push_str(&format!(
                    " ASHA.TARGET_DIR '{}' ({state}),",
                    self.target_dir
                ));
            }
            if let Ok(manager) = std::env::current_exe() {
                if let Some(dir) = manager.parent() {
                    searched.push_str(&format!(" the manager's directory '{}',", dir.display()));
                }
            }
            searched.push_str(" PATH");
            self.logger.error(&format!(
                "ASHA executable not found: searched{searched} for [{candidates}] — build the \
                 sink (cargo build --release -p asha-sink-app) or point ASHA.TARGET_DIR (env \
                 ASHA_ASHA_TARGET_DIR / canonical ASHA_ASHA_SINK_SOURCE_TARGET_DIR) at the \
                 directory holding it"
            ));
            return None;
        };
        if source != ResolutionSource::TargetDir && !self.target_dir.is_empty() {
            self.logger.warn(&format!(
                "configured ASHA.TARGET_DIR '{}' matched no sink executable; using {} instead \
                 ('{}') — the configured directory is stale or holds none of [{candidates}]",
                self.target_dir,
                source.label(),
                exe,
                candidates = self.search_names().join(", ")
            ));
        }
        self.logger.info(&format!(
            "ASHA sink resolved from {}: {}",
            source.label(),
            exe
        ));
        let cmd = self
            .launch
            .command(&exe, *self.volume_override.lock_recover());
        Self::warn_if_sink_tree_differs(&exe, &self.logger);
        self.logger
            .info(&format!("Launching ASHA sink: {}", cmd.join(" ")));

        // The gate's LAST re-check, immediately before the process
        // exists: a Kill All that armed the suspension while the
        // resolve ran still aborts here - nothing spawns, nothing has
        // to be torn back down.
        if !gate() {
            self.logger.warn(
                "respawn gate closed before the spawn (the GUI Kill All won the race); \
                 no ASHA sink spawned",
            );
            return None;
        }

        // The session remembers which executable it runs (Stage D:
        // the preserve policy applies only to the Rust sink).
        let exe_name = cmd[0].clone();
        let mut command = Command::new(&cmd[0]);
        // LOG.ZBUS_DEBUG forward : the sink's tracing bridge
        // Gates zbus's per-message DEBUG chatter on this env.
        command.env(
            "ASHA_LOG_ZBUS_DEBUG",
            if self.zbus_debug { "1" } else { "0" },
        );
        // LOG.REDACT_SENSITIVE forward : the salt makes the
        // Sink emit the SAME tokens as this process (the manager
        // Re-redacts the mirrored [SINK-OUTPUT] lines as an idempotent
        // No-op; a shared salt keeps standalone sink logs correlatable
        // With the manager's). The extras ride along unit-separator
        // Joined so arbitrary strings survive the env round-trip.
        let redaction = asha_core::redaction::forwarded_config();
        command.env("ASHA_LOG_REDACT", if redaction.enabled { "1" } else { "0" });
        command.env("ASHA_LOG_REDACT_SALT", format!("{:016x}", redaction.salt));
        if !redaction.extras.is_empty() {
            command.env(
                "ASHA_LOG_REDACT_EXTRA",
                asha_core::redaction::join_extras(&redaction.extras),
            );
        }
        command
            .args(&cmd[1..])
            // Piped by default; the pty path overrides with the slave
            // (the manager's VOLUME sync rides stdin).
            .stdin(Stdio::piped())
            .process_group(0); // start_new_session-equivalent group ownership

        let (mut pty_master, mut pty_master_write) =
            wire_sink_stdio(&mut command, self.launch.use_pty);

        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.logger
                    .error(&format!("Failed to launch ASHA sink: {e}"));
                return None;
            }
        };
        let pid = child.id();
        self.logger.debug(&format!(
            "[SINK-LIFECYCLE] ASHA_PROCESS_CREATED pid={pid} pty={}",
            self.launch.use_pty
        ));

        // The stream source: the pty master or the piped stdout. The
        // Raw fd is kept for the poll-based reader loop (select's
        // Replacement). In the PIPED fallback the sink's stderr is a
        // Separate pipe: it gets its own forwarding reader, both so
        // The output is not lost and so a chatty sink can never block
        // On a full stderr pipe (the PTY path merges the two streams
        // Into one and needs no second reader).
        use std::os::fd::AsRawFd;
        let mut stderr_helper = match child.stderr.take() {
            Some(mut stderr) => {
                let shutdown_flag = Arc::clone(&self.shutdown);
                // The stderr-forwarding helper for the piped fallback.
                // Its handle is retained on the session and joined on
                // every teardown path; a spawn failure fails the launch
                // cleanly instead of leaking the already-spawned child.
                let helper = spawn_stderr_helper(
                    "asha-sink-stderr",
                    "mirror the sink's direct stderr into the manager log",
                    move || {
                        let mut buf: Vec<u8> = Vec::new();
                        let mut chunk = [0u8; 4096];
                        loop {
                            if shutdown_flag.load(Ordering::Relaxed) {
                                break;
                            }
                            match stderr.read(&mut chunk) {
                                Ok(0) | Err(_) => {
                                    forward_trailing_partial(&mut buf);
                                    break;
                                }
                                Ok(k) => {
                                    buf.extend_from_slice(&chunk[..k]);
                                    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                                        let line: Vec<u8> = buf.drain(..=pos).collect();
                                        let text = String::from_utf8_lossy(&line[..pos]);
                                        forward_sink_output_line(text.trim_end_matches('\r'));
                                    }
                                    forward_oversize_head(&mut buf);
                                }
                            }
                        }
                    },
                );
                if helper.is_none() {
                    self.abort_spawned_child(pid, &mut child);
                    return None;
                }
                helper
            }
            None => None,
        };
        let (stream, stream_fd): (Box<dyn std::io::Read + Send>, i32) =
            if let Some(master) = pty_master.take() {
                let fd = master.as_raw_fd();
                (Box::new(master), fd)
            } else {
                match child.stdout.take() {
                    Some(out) => {
                        let fd = out.as_raw_fd();
                        (Box::new(out), fd)
                    }
                    None => {
                        self.abort_spawned_child(pid, &mut child);
                        if let Some(handle) = stderr_helper.take() {
                            let _ = handle.join();
                        }
                        return None;
                    }
                }
            };

        let dead = Arc::new(AtomicBool::new(false));
        let callbacks = Arc::new(CallbackGate::new());
        let reader_callbacks = Arc::clone(&callbacks);
        let dead_cb = Arc::clone(&dead);
        let shutdown = Arc::clone(&self.shutdown);
        // The reader's own pidfd : a second kernel handle to
        // The same child, folded into the reader's existing poll set
        // So the exit wakes the reader the moment it happens instead
        // Of at the next EOF/timeout observation. A short drain grace
        // After the exit still lets trailing output land (the EOF
        // Path normally fires first).
        let reader_pidfd = asha_core::pidfd::Pidfd::open(pid);
        let on_line = events.on_line;
        let on_death = events.on_death;
        let on_timeout = events.on_timeout;
        // Raw-output forwarding: every complete line the sink prints
        // Is mirrored into the application logger ([SINK-OUTPUT]) so
        // Bluetooth/ASHA diagnostics from the sink are diagnosable
        // Without attaching to the PTY. The forwarding happens in
        // This single reader thread (no duplicate output); parsing
        // Below is unchanged.
        // The output watchdog state (asha_monitor.py:1672-1741): armed
        // By a READY_PATTERN line, disarmed by a state transition or a
        // Props-read line; fires when APP.TIMEOUT_QS elapses.
        let mut watchdog = OutputWatchdog::new(self.timeout_qs);
        let ready_re = self.ready_re.clone();
        let props_marker = self.ready_marker.clone();
        let markers = self.parser_markers.clone();
        let session_reader_spawn_check = spawn_sink_reader(move || {
            let mut stream = stream;
            // The select-shaped loop (`select.select(...,
            // Select_timeout)`): poll the stream with a short
            // Bound, feed complete lines, check the deadline at the
            // Loop top exactly like the Python reader.
            let mut timed_out = false;
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 4096];
            //: once the pidfd reports the exit, drain any
            // Trailing output for a short grace, then land the
            // Death path (the EOF/EIO path normally beats this).
            let mut drain_deadline: Option<std::time::Instant> = None;
            loop {
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
                if watchdog.expired(std::time::Instant::now()) {
                    timed_out = true;
                    break;
                }
                if let Some(dl) = drain_deadline {
                    if std::time::Instant::now() >= dl {
                        forward_trailing_partial(&mut buf);
                        break;
                    }
                }
                let poll_ms = watchdog
                    .remaining(std::time::Instant::now())
                    .map(|r| (r.as_millis() as i32).min(200))
                    .unwrap_or(200);
                // Fd=-1 entries are ignored by poll(2): one fixed
                // Set serves both shapes (with/without a pidfd).
                let mut pfds = [
                    libc::pollfd {
                        fd: stream_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: -1,
                        events: 0,
                        revents: 0,
                    },
                ];
                let nfds = if let Some(fd) = reader_pidfd.as_ref() {
                    pfds[1] = libc::pollfd {
                        fd: fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    2
                } else {
                    1
                };
                // SAFETY: poll(2) on owned fds, bounded by poll_ms.
                let n = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, poll_ms) };
                let proc_exited = pfds.get(1).is_some_and(|p| (p.revents & libc::POLLIN) != 0);
                if proc_exited && drain_deadline.is_none() {
                    drain_deadline =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(250));
                }
                // POLLHUP/POLLERR on the stream also demand a read
                // (it answers 0/EIO — the exit paths); gating on
                // POLLIN alone would spin against a hung-up fd.
                let stream_readable =
                    (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0;
                if n > 0 && stream_readable {
                    match stream.read(&mut chunk) {
                        Ok(0) => {
                            // EOF: the sink exited — the trailing
                            // Partial line is still real output.
                            forward_trailing_partial(&mut buf);
                            break;
                        }
                        Ok(k) => {
                            buf.extend_from_slice(&chunk[..k]);
                            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                                let line: Vec<u8> = buf.drain(..=pos).collect();
                                let l = String::from_utf8_lossy(&line[..pos]).to_string();
                                // Mirror the raw line into the
                                // Application logger BEFORE the
                                // Structured parse (the forwarded
                                // Copy is a separate string; the
                                // Parse below is untouched).
                                forward_sink_output_line(l.trim_end_matches('\r'));
                                handle_sink_line(
                                    &l,
                                    &ready_re,
                                    &props_marker,
                                    &markers,
                                    &mut watchdog,
                                    &on_line,
                                );
                            }
                            // Bound a newline-less run (a runaway
                            // Producer) so the buffer cannot grow
                            // Without limit.
                            forward_oversize_head(&mut buf);
                        }
                        Err(_) => {
                            // EIO: the pty slave closed — the sink
                            // Exited; the trailing partial line is
                            // Still real output.
                            forward_trailing_partial(&mut buf);
                            break;
                        }
                    }
                }
            }
            dead_cb.store(true, Ordering::SeqCst);
            // Only a session whose readiness SUCCEEDED may fire a
            // lifecycle callback. A child that dies during startup
            // waits here until start_gated suppresses callbacks.
            if reader_callbacks.wait_for_decision() {
                if timed_out {
                    // `_on_session_timeout` then the reader returns
                    // WITHOUT the death path: the restart comes from
                    // the Timeout event itself, never from a second
                    // Process-death observation.
                    on_timeout();
                } else {
                    on_death();
                }
            }
        });
        // [T3 closing] The reader is the ONLY consumer of the
        // sink's stdout — a failed spawn means a silent sink
        // (output lost with zero trace). The JoinHandle stays
        // detached by intent (the session owns the reap chain
        // via the pidfd), but the FAILURE is loud, never a
        // silent .ok() drop.
        let reader = match session_reader_spawn_check {
            Ok(handle) => handle,
            Err(e) => {
                // [T3 closing] The reader is the ONLY consumer of
                // the sink's stdout; without it a spawned sink is
                // a zombie producer nobody reads. The spawn
                // failure must synchronously tear down the child
                // group and stderr helper before returning the same
                // None every other launch failure uses.
                tracing::error!("[WORKER-SPAWN-FAIL] asha-sink-stream: {e} — sink output is lost");
                self.abort_spawned_child(pid, &mut child);
                if let Some(handle) = stderr_helper.take() {
                    let _ = handle.join();
                }
                return None;
            }
        };

        // The command channel: a dup of the pty master (the sink's
        // Stdin is the slave), or the piped stdin handle. The master
        // Itself moves into the reader thread; the dup lives here.
        let command_channel = match pty_master_write.take() {
            Some(f) => Some(SinkCommandChannel::Pty(f)),
            None => child.stdin.take().map(SinkCommandChannel::Pipe),
        };
        let session = Arc::new(SinkProcess {
            child: Mutex::new(Some(child)),
            reader: Mutex::new(Some(reader)),
            stderr_helper: Mutex::new(stderr_helper.take()),
            callbacks: Arc::clone(&callbacks),
            pty_master: None, // consumed by the reader thread
            commands: Mutex::new(command_channel),
            dead: Arc::clone(&dead),
            pid,
            exe_name: exe_name.to_owned(),
            pidfd: asha_core::pidfd::Pidfd::open(pid),
        });

        // The live session for the manager-side command channel
        // (VOLUME); replaced on the next start.
        *self.current.lock_recover() = Some(Arc::clone(&session));

        // Readiness wait: the marker must appear within the timeout;
        // A death during the wait fails the start.: the wait
        // Itself is one bounded pidfd poll (the fallback keeps the
        // Legacy 50 ms slices) — the full `ready_timeout` still runs
        // (the settle semantics are unchanged; only the death-detect
        // Granularity changed from 50 ms to immediate).
        if !self.ready_marker.is_empty() {
            let died = self.await_exit(
                &session,
                std::time::Duration::from_secs_f64(self.ready_timeout.max(0.0)),
            );
            if died {
                self.logger.error("ASHA terminated during readiness wait");
                // A failed readiness is NOT a live-session death:
                // suppress the reader's lifecycle callbacks, clear the
                // stale current slot (ptr_eq-guarded: never clear a
                // newer session), and synchronously reap the group.
                self.clear_current_if(&session);
                self.reap_failed_start(&session);
                return None;
            }
            self.logger.debug(&format!(
                "[SINK-PROCESS] readiness wait finished (marker={})",
                self.ready_marker
            ));
        } else if self.ready_re.is_none() {
            // ASHA.STARTUP_DELAY (0.5): the fallback settling after
            // Spawning when neither a startup marker nor a ready
            // Pattern is configured (the Python's no-marker settle
            // Sleep).
            if self.startup_delay > 0.0 {
                self.logger.debug(&format!(
                    "ASHA.STARTUP_DELAY: settling {:.2}s after spawn (no ready marker)",
                    self.startup_delay
                ));
                std::thread::sleep(std::time::Duration::from_secs_f64(self.startup_delay));
            }
        }

        // Readiness succeeded: arm the reader callbacks BEFORE the
        // session becomes visible, then publish the session slot. A
        // session that dies during startup never reaches this point.
        session.callbacks.arm();
        *self.session.lock_recover() = Some(Arc::clone(&session));
        Some(session)
    }

    /// Clear `current` only if it still points at `target` — a stale
    /// cleanup from an old session must never erase a newer session.
    pub(super) fn clear_current_if(&self, target: &Arc<SinkProcess>) {
        let mut current = self.current.lock_recover();
        if current
            .as_ref()
            .is_some_and(|slot| Arc::ptr_eq(slot, target))
        {
            *current = None;
        }
    }

    /// Synchronously kill the owned process group (`force_kill_signal`,
    /// then SIGKILL if a configured force signal was not already
    /// SIGKILL), reap the child, and join its helper handles. Used by
    /// failed-start teardown and by paths that own non-reader threads.
    fn abort_spawned_child(&self, pid: u32, child: &mut Child) {
        self.kill_group_now(pid);
        let _ = child.kill();
        let _ = child.wait();
    }

    fn kill_group_now(&self, pid: u32) {
        let force = self.force_kill_signal;
        // SAFETY: killpg targets the process group we created at spawn
        // (pgid == child pid via process_group(0)); signals only a
        // validated integer signal id, no memory is passed. ESRCH on
        // an already-reaped group is harmless.
        unsafe {
            libc::killpg(pid as i32, force);
        }
        if force != libc::SIGKILL {
            // SAFETY: same owned process group; SIGKILL is the final
            // guarantee that no process in the group survives a
            // failed-start teardown when ASHA.FORCE_KILL_SIGNAL was
            // configured to a weaker signal.
            unsafe {
                libc::killpg(pid as i32, libc::SIGKILL);
            }
        }
    }

    fn join_stderr_helper(&self, session: &SinkProcess) {
        if let Some(handle) = session.stderr_helper.lock_recover().take() {
            let _ = handle.join();
        }
    }

    /// Failed-start teardown: never fires lifecycle callbacks, kills the
    /// whole owned group, reaps the child, and joins both helper threads
    /// before returning so the next spawn cannot overlap the old one.
    fn reap_failed_start(&self, session: &Arc<SinkProcess>) {
        session.callbacks.suppress();
        self.kill_group_now(session.pid);
        if let Some(mut child) = session.child.lock_recover().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        session.dead.store(true, Ordering::SeqCst);
        if let Some(handle) = session.reader.lock_recover().take() {
            let _ = handle.join();
        }
        self.join_stderr_helper(session);
    }

    /// Terminate the live session: signal the process group, wait
    /// `terminate_wait`, then SIGKILL; always reap.
    pub fn stop(&self) {
        let Some(session) = self.session.lock_recover().take() else {
            return;
        };
        self.clear_current_if(&session);
        self.reap(&session);
    }

    /// [`Self::stop`] serialized against [`Self::start_gated`] by the
    /// start lock: the GUI "Kill All" (suspend, then stop) cannot
    /// interleave with an in-flight respawn. With the suspension
    /// armed first, every ordering ends with the session down -
    /// either the respawn's gate check aborts the spawn, or this stop
    /// reaps the session the respawn just stored - never a resurrect.
    pub fn stop_exclusive(&self) {
        let _start_guard = self.start_lock.lock_recover();
        self.stop();
    }

    /// Bounded exit wait : with a pidfd, ONE `poll(2)` call
    /// Observes the exit — zero intermediate wake-ups and no PID-reuse
    /// Window. Without pidfds (kernels <5.3) the legacy death poll
    /// (`ASHA.KILL_POLL_INTERVAL`) is the documented fallback. Returns
    /// Whether the exit was observed within `bound`.
    fn await_exit(&self, session: &SinkProcess, bound: std::time::Duration) -> bool {
        if let Some(fd) = session.pidfd.as_ref() {
            return fd.wait_exited(bound);
        }
        let deadline = std::time::Instant::now() + bound;
        while std::time::Instant::now() < deadline && session.is_running() {
            std::thread::sleep(std::time::Duration::from_secs_f64(
                self.kill_poll_interval.max(0.005),
            ));
        }
        !session.is_running()
    }

    /// `_kill_current_session("timeout")`: terminate the stuck session
    /// From the reader's timeout path. Unlike [`Self::stop`] this never
    /// Joins the reader — the reader itself is exiting (the Python
    /// Comment: the sink is unresponsive but may still be ALIVE;
    /// Killing it prevents an orphaned child holding the PipeWire sink
    /// While a replacement starts).
    pub fn kill_current_session(&self) {
        let Some(session) = self.session.lock_recover().take() else {
            return;
        };
        self.clear_current_if(&session);
        // The timeout path skips the graceful SIGINT phase — the sink
        // Is by definition unresponsive here — and goes straight to
        // The terminate chain + ASHA.FORCE_KILL_SIGNAL.
        // SAFETY: killpg to the process GROUP WE created (pgid is
        // the sink's pid via process_group(0) at spawn, never a group
        // we do not own); terminate_signal is the validated config
        // signal; no memory passed; the exit is awaited right below.
        unsafe {
            libc::killpg(session.pid as i32, self.terminate_signal);
        }
        let exited = self.await_exit(
            &session,
            std::time::Duration::from_secs_f64(self.terminate_wait.max(0.0)),
        );
        if !exited {
            self.logger
                .warn("ASHA process refused to terminate; forcing");
            // SAFETY: our own process group (pgid == the sink's pid,
            // created by process_group(0) at spawn) and the validated
            // ASHA.FORCE_KILL_SIGNAL; the killpg precedes the child's
            // own kill+wait reap below, and no memory is passed.
            unsafe {
                libc::killpg(session.pid as i32, self.force_kill_signal);
            }
        }
        // Ensure the whole owned group is gone even when the leader
        // exited before the force signal (a descendant could still hold
        // the PipeWire sink or the stderr pipe), then reap the leader.
        self.kill_group_now(session.pid);
        if let Some(mut child) = session.child.lock_recover().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Called from the reader's timeout path: NEVER join the reader
        // (we ARE that thread), but the stderr helper is a different
        // thread and must not leak.
        self.join_stderr_helper(&session);
        session.dead.store(true, Ordering::SeqCst);
    }

    fn reap(&self, session: &SinkProcess) {
        // ASHA.SHUTDOWN_SIGNAL (SIGINT) + SHUTDOWN_GRACE_TIMEOUT (5 s):
        // The Python's graceful nonpersistent-exit phase, FIRST — the
        // Sink's PipeWire loop tears down cleanly on SIGINT. A prompt
        // Exit never reaches the terminate chain.
        // SAFETY: the graceful SIGINT to OUR OWN process group (the
        // pgid is the sink's pid, set by process_group(0) at spawn);
        // shutdown_signal is the validated ASHA.SHUTDOWN_SIGNAL. No
        // memory is passed; await_exit bounds the wait right below.
        unsafe {
            libc::killpg(session.pid as i32, self.shutdown_signal);
        }
        let exited = self.await_exit(
            session,
            std::time::Duration::from_secs_f64(self.shutdown_grace_timeout.max(0.0)),
        );
        // The terminate chain (ASHA.TERMINATE_SIGNAL + TERMINATE_WAIT):
        // Only when the graceful phase did not land.
        if !exited {
            // Signal the process group we own (the Python's
            // _owned_groups discipline: only groups we created).
            // SAFETY: the pgid is the sink's own pid (the group was
            // created at spawn) and terminate_signal is the validated
            // config signal; killpg passes no memory and the exit is
            // awaited right below.
            unsafe {
                libc::killpg(session.pid as i32, self.terminate_signal);
            }
            let exited2 = self.await_exit(
                session,
                std::time::Duration::from_secs_f64(self.terminate_wait.max(0.0)),
            );
            if !exited2 {
                self.logger
                    .warn("ASHA process refused to terminate; forcing");
                // ASHA.FORCE_KILL_SIGNAL (SIGKILL).
                // SAFETY: our own group (pgid == the sink's pid from
                // process_group(0) at spawn), the validated config
                // signal, no memory; the child's kill+wait reap
                // follows below.
                unsafe {
                    libc::killpg(session.pid as i32, self.force_kill_signal);
                }
            }
        }
        // Kill whatever remains of the owned process group BEFORE the
        // leader is reaped: a descendant may still hold the PipeWire
        // sink or the output pipes, and signalling before the wait
        // avoids a PID-reuse window. This is what lets the reader and
        // stderr-helper joins below complete even when a descendant
        // ignored the graceful/terminate signals.
        self.kill_group_now(session.pid);
        if let Some(mut child) = session.child.lock_recover().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = session.reader.lock_recover().take() {
            let _ = handle.join();
        }
        self.join_stderr_helper(session);
        session.dead.store(true, Ordering::SeqCst);
    }

    /// Whether a session is live.
    pub fn is_running(&self) -> bool {
        self.session
            .lock_recover()
            .as_ref()
            .is_some_and(|s| s.is_running())
    }

    /// Stage D: whether the LIVE session is the Rust sink (the
    /// preserve policy's applicability test — the C++ sink is never
    /// preserved).
    pub fn rust_sink_running(&self) -> bool {
        let session = self.session.lock_recover();
        session
            .as_ref()
            .is_some_and(|s| s.is_running() && s.exe_name.contains("asha-sink-app"))
    }

    /// Stage D: the ENSURE-RUNNING spawn — a live Rust sink is
    /// REUSED, never replaced. `start`/`start_gated` stay exactly as
    /// they are (unconditional replacement, the C++ path's contract);
    /// this is the recovery path's counterpart: after a primary
    /// disconnect, the still-running sink (its PipeWire node intact)
    /// survives, and a later primary reconnect re-attaches to it
    /// instead of destroying and re-creating the process and node.
    ///
    /// The RESPAWN GATE is honored exactly as `start_gated`'s (a
    /// suspended "Kill All" aborts here too); a dead-but-present
    /// session (the sink exited on its own) is reaped and respawned —
    /// ensure-running never "ensures" a zombie.
    pub fn ensure_running(
        &self,
        gate: &dyn Fn() -> bool,
        events: SpawnEvents,
    ) -> Option<Arc<SinkProcess>> {
        // Fast path under the session lock: a live session is the
        // answer (no stop, no spawn, no PipeWire churn).
        {
            let session = self.session.lock_recover();
            if let Some(s) = session.as_ref() {
                if s.is_running() {
                    return Some(Arc::clone(s));
                }
            }
        }
        // No live session: fall through to the full start_gated path
        // (it stops the dead session, honors the gate, spawns anew).
        self.start_gated(gate, events)
    }

    /// Process-terminal shutdown signal (begin_shutdown): the reader
    /// Thread exits promptly instead of blocking on the stream.
    pub fn begin_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.stop();
    }

    /// (ASHA.PERSIST_ON_EXIT): the shutdown flag WITHOUT the
    /// Session termination — the manager's poll/reader machinery
    /// Stops, the sink CHILD keeps running (detached; a process
    /// Supervisor or the user owns it from here).
    pub fn begin_shutdown_persisting(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}
