// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process teardown and signal-handler installation for [`super::Application`].

use super::*;

impl Application {
    /// The process-terminal teardown (the Python shutdown contract:
    /// Idempotent steps, latency persistence first, lock release
    /// Last, the watchdog armed after the completed sequence).
    pub fn shutdown(&self) {
        let (lat1, lat2) = self.runtime.get_latencies();
        let settings = LatencyPersistenceSettings::from_resolver(&self.config.resolver);
        let _ = save_latencies_to_config(&settings, &self.logger, lat1, lat2);

        self.runtime.shutdown_event.set();
        #[cfg(feature = "gui")]
        self.stop_gui();
        // Stop/join every owned setup worker (pairing/save, discovery
        // action queue, diagnostics) BEFORE the Bluetooth manager
        // teardown: cancellation is observed via the shutdown event,
        // and no setup worker can issue D-Bus traffic after manager
        // shutdown begins.
        self.stop_setup_workers();
        // The connection-health monitor stops FIRST: its synthesized
        // Disconnects belong to the running session and must never
        // Race the teardown below (the join is bounded by
        // MONITOR.JOIN_TIMEOUT).
        if let Some(monitor) = self.connection_health.lock_recover().take() {
            monitor.stop();
        }
        // Stage B: the mgmt observer's reader thread joins here.
        self.observation_hub.shutdown();
        // Begin_shutdown flags first (abort in-flight starts), then
        // The subsystems in dependency order.
        // ASHA.PERSIST_ON_EXIT : true intentionally leaves
        // The sink CHILD running — the manager's poll/reader machinery
        // Still stops (the shutdown flag), but no termination signal
        // Is sent to the live session; the detachment is recorded.
        // False (the default) is the graceful owned-sink shutdown.
        let persist_on_exit = self
            .config
            .resolver
            .get(
                "ASHA.PERSIST_ON_EXIT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false);
        if persist_on_exit {
            self.logger
                .info("ASHA.PERSIST_ON_EXIT: leaving the ASHA sink child running (detached)");
            self.sink.begin_shutdown_persisting();
        } else {
            self.sink.begin_shutdown();
        }
        {
            let mut comb = self.combiner.lock_recover();
            comb.begin_shutdown();
            if comb.is_running() {
                comb.stop(self.make_backend().as_mut());
                self.logger.info(
                    "Audio combiner stopped (shutdown): the modules are unloaded \
                     and the default sink is restored",
                );
            }
            self.observe_sharing_topology(&comb, None);
        }
        //: stop the long-lived `pactl subscribe`
        // Subscription (kills the child, joins the reader thread).
        if let Some(sub) = self.pulse_sub.as_ref() {
            sub.stop();
        }
        if let Some(engine) = self.stream_control.lock_recover().take() {
            engine.shutdown();
        }
        if let Some(engine) = self.secondary_reconnect.lock_recover().take() {
            engine.stop_all();
        }
        // The removal exit policy (removal_policy.py): the failure
        // Paths freeze first, then ON_EXIT removes every connected
        // Device — after the sessions are cancelled, BEFORE the
        // Backend teardown (a removal failure never blocks shutdown).
        if let Some(removal) = self.coordinator.removal.get() {
            removal.begin_shutdown();
            removal.remove_for_exit(&self.coordinator.connected_macs());
        }
        // APP.DISCONNECT_ON_EXIT (manager.py shutdown +
        // BluetoothDBusLifecycle.disconnect): on terminal exit power the
        // Adapter off (the agent is unregistered by the manager's own
        // Teardown below). Default false: the adapter is left as found.
        let disconnect_on_exit = self
            .config
            .resolver
            .get(
                "APP.DISCONNECT_ON_EXIT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false);
        if disconnect_on_exit {
            if let Some(m) = self.manager() {
                match m.set_adapter_powered(false) {
                    Ok(()) => self
                        .logger
                        .info("APP.DISCONNECT_ON_EXIT: Bluetooth adapter powered off"),
                    Err(e) => self.logger.warn(&format!(
                        "APP.DISCONNECT_ON_EXIT: power-off failed; shutdown continuing: {e}"
                    )),
                }
            }
        }
        if let Some(m) = self.manager() {
            m.shutdown();
        }
        // CONTROLLER.* : the late-cancel compensation window
        // First (UNBLOCK_ON_LATE_CANCEL — a recovery cancelled between
        // The confirmed block and the unblock), then the OFF_ON_EXIT
        // Bluetooth-wide block request. A hardware hard block is never
        // Overridden inside either.
        if let Some(controller) = self.coordinator.controller.get() {
            controller.cancel();
            controller.off_on_exit();
        }
        self.lock.release(true);
        self.logger.info("Application shutdown complete");
        // Follow-up: the signal watcher stops AFTER the
        // Completed sequence (bounded join; idempotent; Drop also
        // Stops). Holding no application locks, it never deadlocked
        // The sequence above.
        if let Some(w) = self.signal_watcher.lock_recover().take() {
            w.stop();
        }

        // The forced-exit watchdog: a stuck worker still holding the
        // Process `watchdog_timeout` seconds after the completed
        // Sequence forces the exit.
        if self.shutdown_watchdog_timeout > 0.0 {
            let timeout = self.shutdown_watchdog_timeout;
            match std::thread::Builder::new()
                .name("shutdown-watchdog".to_string())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs_f64(timeout));
                    eprintln!(
                        "Process did not exit within {timeout}s of shutdown \
                         (likely a worker thread blocked) - forcing exit."
                    );
                    std::process::exit(exit_code_forced_shutdown());
                }) {
                // [T3 closing] The watchdog is the LAST safety net of
                // shutdown; if IT cannot spawn, the process might hang
                // forever — eprintln goes to the console, the only
                // channel guaranteed alive this late.
                Ok(_handle) => {}
                Err(e) => eprintln!(
                    "[WORKER-SPAWN-FAIL] shutdown-watchdog: {e} (shutdown watchdog unavailable)"
                ),
            }
        }
    }

    pub(super) fn install_signal_handlers(&self) {
        // Follow-up: SIGINT/SIGTERM/SIGHUP are BLOCKED
        // Process-wide (main, before the first thread spawns) and
        // Consumed by the dedicated signalfd watcher thread, which
        // Converts them into the shutdown event AT ONCE — the main
        // Loop's wait_timeout wakes on the set, so the 0.5 s tick no
        // Longer gates the response to a termination signal. The
        // Legacy libc::signal atomic-flip handlers (observed at the
        // Tick) remain the documented fallback when the block or the
        // Watcher could not start.
        //
        // LOCK.GUI_REOPEN_SIGNAL (SIGUSR1 default; SIGUSR2 supported)
        // Keeps the atomic-flip handler: it is a feature event, not a
        // Termination signal.
        // SAFETY: handle_sigusr1 is async-signal-safe (a single
        // SeqCst store to a static AtomicBool — no allocation, no
        // locks, no libc calls inside the handler); libc::signal's
        // handler pointer is that extern "C" fn cast, a documented
        // sighandler_t shape; registration happens on the main
        // thread before the run loop selects on signals.
        // SAFETY: see the detailed invariants above; this block holds.
        unsafe {
            let reopen = handle_sigusr1 as extern "C" fn(i32);
            let sig = match self
                .config
                .resolver
                .get(
                    "LOCK.GUI_REOPEN_SIGNAL",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("SIGUSR1")
                .trim()
                .to_ascii_uppercase()
                .as_str()
            {
                "SIGUSR2" => libc::SIGUSR2,
                _ => libc::SIGUSR1,
            };
            libc::signal(sig, reopen as *const () as libc::sighandler_t);
        }
        if crate::app::signal_watcher::signals_blocked_process_wide() {
            let runtime = Arc::clone(&self.runtime);
            let watcher = crate::app::signal_watcher::SignalWatcher::start(move || {
                // The EVENT is the coordinator trigger (idempotent —
                // Repeated signals are acknowledged, never duplicate
                // Shutdown requests). The mirror flag keeps the
                // In-flight settle loops' 50 ms behavior
                // Byte-identical; it is written from the watcher
                // Thread, not a signal handler.
                SIG_SHUTDOWN.store(true, Ordering::SeqCst);
                runtime.shutdown_event.set();
            });
            match watcher {
                Some(w) => {
                    *self.signal_watcher.lock_recover() = Some(w);
                    self.logger.info(
                        "[WIRING] Signal watcher: signalfd (SIGINT/SIGTERM/SIGHUP -> shutdown                          event, immediate)",
                    );
                }
                None => self.install_legacy_termination_handlers(),
            }
        } else {
            self.install_legacy_termination_handlers();
        }
    }

    /// The pre-watcher mechanism, kept as the documented fallback:
    /// Unblock the termination set (main may have blocked it) and
    /// Flip the atomic from a libc::signal handler; the main loop
    /// Observes the flag at its tick.
    pub(super) fn install_legacy_termination_handlers(&self) {
        self.logger.warn(
            "[WIRING] Signal watcher unavailable: legacy libc::signal handlers              (tick-latency response)",
        );
        // SAFETY: handle_sig is async-signal-safe (a single SeqCst
        // store to a static AtomicBool); the three libc::signal
        // registrations pass that extern "C" fn cast to
        // sighandler_t, run once on the main thread (the legacy
        // fallback path — the watcher above was unavailable).
        let _ = crate::app::signal_watcher::unblock_shutdown_signals();
        // SAFETY: see the detailed invariants above; this block holds.
        unsafe {
            let handler = handle_sig as extern "C" fn(i32);
            libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
            libc::signal(libc::SIGHUP, handler as *const () as libc::sighandler_t);
        }
    }
}
