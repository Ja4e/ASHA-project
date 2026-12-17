// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Application run and main-loop methods.

use super::*;

impl Application {
    pub fn run(self: &Arc<Self>) -> RunOutcome {
        // APP.EXIT_CODE_SUCCESS / _STARTUP_FAILED / _LOCK_FAILED /
        // _FORCED_SHUTDOWN : resolved once, before any exit
        // Path can run.
        {
            let geti = |key: &str, default: i32| {
                self.config
                    .resolver
                    .get(key, asha_config::TypeHint::Int, None, None, None)
                    .as_i64()
                    .map(|v| v.clamp(0, 255) as i32)
                    .unwrap_or(default)
            };
            let _ = EXIT_CODES.set((
                geti("APP.EXIT_CODE_SUCCESS", 0),
                geti("APP.EXIT_CODE_STARTUP_FAILED", EXIT_STARTUP_FAILED),
                geti("APP.EXIT_CODE_LOCK_FAILED", EXIT_LOCK_FAILED),
                geti("APP.EXIT_CODE_FORCED_SHUTDOWN", EXIT_FORCED_SHUTDOWN),
            ));
        }
        // Lock held: the original Python entry asked the running instance
        // To reopen its GUI and exited SUCCESS once the signal was out
        // ("Existing instance signaled to reopen GUI. Exiting."); exit 2
        // (APP.EXIT_CODE_LOCK_FAILED) stayed for the no-signal paths (no
        // GUI requested, or the holder could not be signalled).
        if !self.lock.acquire() {
            // The subscription started in bootstrap owns a live
            // `pactl subscribe` child and reader thread. This instance
            // is exiting without taking the lock and never reaches
            // shutdown, so stop it here instead of leaking the child.
            if let Some(sub) = self.pulse_sub.as_ref() {
                sub.stop();
            }
            #[cfg(feature = "gui")]
            if self.gui_requested() {
                // Ask the running instance to bring its window back.
                if self.lock.request_gui_reopen() {
                    self.logger
                        .info("Existing instance signaled to reopen GUI. Exiting.");
                    return RunOutcome::Success;
                }
            }
            // Only flock contention means another instance is running.
            // A lock location this user cannot use is a different
            // Failure: it used to be reported with the same line, which
            // Sent users hunting for a process that did not exist.
            let failure = self.lock.acquire_failure();
            match failure {
                Some(failure @ AcquireFailure::Local { .. }) => {
                    for line in failure.messages(self.lock.lock_path()) {
                        self.logger.error(&line);
                    }
                }
                _ => self.logger.error("Another instance is already running."),
            }
            return RunOutcome::LockFailed;
        }
        // Explicit compatibility diagnostics for options this build
        // Does not act on: --enable-bluetooth now maps to the manager's
        // Full startup preflight  — the STARTUP.* service
        // Check/start and rfkill unblock below, then the adapter-power
        // Wait (the D-Bus half in the coordinator) before discovery
        // Starts — and the connection-delay pacing flags (no delay
        // Engine in the Rust architecture).
        if self
            .config
            .resolver
            .get(
                "APP.ENABLE_BLUETOOTH",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false)
        {
            //: the STARTUP.* preflight (the startup.py
            // Service-and-rfkill half of --enable-bluetooth).
            let startup =
                asha_bluetooth::startup::StartupSettings::from_resolver(&self.config.resolver);
            let report = asha_bluetooth::startup::run_bluetooth_preflight(&startup);
            for line in &report.log {
                self.logger.info(&format!("[STARTUP] {line}"));
            }
            if report.aborted {
                self.logger.warn(
                    "[STARTUP] the Bluetooth-enable preflight aborted; continuing \
                     with the adapter-power wait anyway",
                );
            }
        }
        if self
            .config
            .resolver
            .get(
                "APP.CONNECTION_DELAY",
                asha_config::TypeHint::Float,
                None,
                None,
                None,
            )
            .as_f64()
            .unwrap_or(0.0)
            > 0.0
        {
            self.logger.warn(
                "--connection-delay/--delay-only-after-both: the connection-delay \
                 pacing engine is not part of the Rust architecture; the delay is \
                 not applied",
            );
        }

        // Signal handlers go in BEFORE any long startup step: a
        // SIGTERM during the manager's readiness barrier or the sink
        // Spawn must take the graceful path (shutdown sequence, lock
        // Release), not the default kill.
        self.install_signal_handlers();

        // Initialize_bluetooth — AFTER the lock, exactly the Python
        // Startup order; a failure is a startup failure and the
        // Shutdown path below releases the lock.
        if let Err(e) = self.start_manager() {
            self.logger.error(&format!("Startup failed: {e}"));
            self.shutdown();
            return RunOutcome::StartupFailed(e);
        }

        // The stream-control engine: the single recovery
        // Coordinator, wired AFTER the manager owns the D-Bus session
        // And BEFORE the sink spawns (its stream-state lines feed the
        // Engine). Constructed only when either subsystem is enabled.
        self.wire_stream_control();
        // Stage B: the observation hub starts with the bluetooth
        // manager — mgmt observer (observe-only; EPERM degrades to a
        // log line), evidence + observations + timeline.
        if self
            .config
            .resolver
            .get(
                "RECONN.MGMT_OBSERVER",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(true)
        {
            self.observation_hub.start_mgmt_observer();
            self.observation_hub.attach();
        }
        self.wire_secondary_reconnect();
        self.wire_removal_policy();
        self.wire_connection_health();

        // Latency restoration: the lock state first, then the config
        // File (invalid values are ignored, the Python contract).
        let restored = self.lock.get_latencies();
        let mut lat1 = restored.get("lat1").copied();
        let mut lat2 = restored.get("lat2").copied();
        if lat1.is_none() {
            let settings = LatencyPersistenceSettings::from_resolver(&self.config.resolver);
            let (c1, c2) = load_latencies_from_config(&settings, &self.logger);
            lat1 = c1;
            lat2 = c2;
        }
        if let (Some(l1), Some(l2)) = (lat1, lat2) {
            self.runtime.set_latencies(l1, l2);
            if self.combiner_enabled {
                if let Err(reject) =
                    self.combiner
                        .lock_recover()
                        .set_latencies(l1, l2, self.make_backend().as_mut())
                {
                    self.logger
                        .warn(&format!("Latency restoration rejected: {reject:?}"));
                }
            }
            self.logger
                .info(&format!("Latencies restored: lat1={l1}, lat2={l2}"));
        }

        // The manager event callback drives the coordinator. The
        // Manager's readiness-generation + stale-callback protection
        // (inside asha-bluetooth) guarantees ordering; the first
        // (the first subscription replays the current device state,
        // So devices already present at startup are not lost).

        // The sink: spawn now (a configured primary implies the sink
        // Is expected from startup); the stream feeds the packet-loss
        // Engine and the coordinator.
        self.spawn_sink();

        #[cfg(feature = "gui")]
        if self.gui_requested() {
            self.start_gui();
        }

        // Audio: the combiner starts when both sides are connected —
        // The coordinator's decisions own that; evaluate now in case
        // The devices were already up. APP.AUDIO_START_MIN_PRIMARY /
        // _SECONDARY (wiring.py, both default 1) are the connected-
        // Count gate.
        if self.combiner_runtime_enabled()
            && !self.combiner.lock_recover().is_running()
            && self.coordinator.primary_count() >= self.coordinator.policy.audio_start_min_primary
            && self.coordinator.secondary_count()
                >= self.coordinator.policy.audio_start_min_secondary
        {
            self.try_start_combiner();
        }

        // (signal handlers were installed right after the lock)

        // The main loop.
        let tick = Duration::from_secs_f64(self.main_loop_tick);
        let outcome = self.main_loop(tick);
        match outcome {
            Ok(()) => {
                self.shutdown();
                RunOutcome::Success
            }
            Err(e) => {
                self.logger.error(&format!("Startup failed: {e}"));
                self.shutdown();
                RunOutcome::StartupFailed(e)
            }
        }
    }

    /// Application's own combiner-running view (the AppDeps twin
    /// serves the coordinator): the gate the hardware-volume bridge
    /// shares. Pipewire-gated like its only caller (the default build
    /// never reaches it — the zombie pass uses the runtime flag).
    #[cfg(feature = "pipewire")]
    pub(super) fn combiner_running(&self) -> bool {
        self.combiner_enabled && self.combiner.lock_recover().is_running()
    }

    pub(super) fn main_loop(self: &Arc<Self>, tick: Duration) -> Result<(), String> {
        let mut last_monitor = Instant::now();
        // The hardware-volume bridge's OWN event source (native
        // sessions only): one listener channel into the backend's
        // broadcast. The bridge's watched-node Props events arrive as
        // sink Change broadcasts on this channel; the drain below
        // filters them by the bridge's surface name.
        #[cfg(feature = "pipewire")]
        let hw_volume_events = self
            .routing
            .native_handle
            .as_ref()
            .and_then(|backend| backend.event_source());
        //: the main loop's own subscription listener — created
        // HERE (the channel is single-consumer and lives on this
        // Thread only).
        let listen_drain = self.pulse_sub.as_ref().map(|s| s.listen());
        let mut last_zombie = Instant::now();
        loop {
            if SIG_SHUTDOWN.load(Ordering::SeqCst) || self.runtime.shutdown_event.is_set() {
                return Ok(());
            }
            if SIG_GUI_REOPEN.swap(false, Ordering::SeqCst) {
                self.event_bus
                    .publish(&asha_core::events::Event::GuiReopenRequested);
            }
            // The restart path (AshaCritical / a lost primary with
            // Reconnect): a full backend cycle, serialized by the
            // Restart flag.
            if self.runtime.take_restart_request() {
                self.partial_restart()?;
            }
            // Sink recovery: a dead sink with a connected primary is
            // Restarted by the poll (bounded by the sink manager's own
            // Policy — no tight loop). A GUI Kill All holds the
            // respawn off (the suspension is exactly what separates a
            // kill from a crash: a crash is recovered, a kill stays
            // down until the Restart button). An adapter that is not
            // READY suppresses respawn immediately, even before the
            // coordinator event worker processes the power transition.
            let adapter_ready = match self.manager() {
                Some(manager) => manager.adapter_ready(),
                None => true,
            };
            if sink_recovery_allowed(
                self.sink.is_running(),
                self.coordinator.sink_needed(),
                adapter_ready,
                self.process_control.respawn_allowed(),
            ) {
                self.logger
                    .warn("ASHA sink died; restarting (recovery poll)");
                self.spawn_sink();
            }
            // APP.DEVICE_LIFECYCLE_LOG : the per-device
            // Lifecycle summary, logged only when it CHANGED.
            if self.device_lifecycle_log {
                if let Some(summary) = self.device_lifecycle.lock_recover().summary_if_changed() {
                    self.logger.info(&format!("[LIFECYCLE] {summary}"));
                }
            }
            // The hardware-volume bridge (native sessions, OUTPUT_
            // VOLUME_MODE=hardware, no combiner): the gate is
            // re-checked every tick (start when a surface appears,
            // stop when the combiner starts), and the watched node's
            // Props broadcasts are drained into the bridge. The drain
            // is bounded by this tick's queue — no polling of GATT or
            // PipeWire state, only of the event channel.
            #[cfg(feature = "pipewire")]
            {
                if let Some(source) = hw_volume_events.as_ref() {
                    while let Some(ev) = source.try_recv() {
                        if let asha_audio::pulse_subscribe::PulseEvent::Sink {
                            kind: PulseEventKind::Change,
                            name,
                        } = ev
                        {
                            self.hw_volume_on_event(&name);
                        }
                    }
                }
                self.hw_volume_ensure();
            }
            // The deferred-connect retry pass (the Python scanner's
            // Later re-match): connects an active delay gate declined
            // (connector.py:747) are re-dispatched here.
            for decision in self.coordinator.retry_deferred_connects() {
                self.log_decision(&decision);
                match decision {
                    Decision::RestartRequested { .. } => self.runtime.request_restart(),
                    Decision::ShutdownRequested { .. } => self.runtime.shutdown_event.set(),
                    _ => {}
                }
            }
            //: the pactl topology monitor is EVENT-driven —
            // Sink/module/server events from the long-lived `pactl
            // Subscribe` subscription trigger an IMMEDIATE
            // Verification pass (coalesced: everything queued during
            // One tick collapses into one pass, so a burst cannot
            // Stampede reconciliation); AUDIO.ROUTING_RECONCILE_
            // INTERVAL is only the slow missed-event net (the Python
            // Monitor thread's periodic contract) and
            // AUDIO.ZOMBIE_RECONCILE_INTERVAL the foreign-module net
            // For state no server event can observe.
            if self.combiner_runtime_enabled() {
                let running = self.combiner.lock_recover().is_running();
                let mut audio_event = false;
                let mut server_restarted = false;
                let mut system_volume_event = false;
                if let Some(ch) = listen_drain.as_ref() {
                    while let Some(ev) = ch.try_recv() {
                        if ev == asha_audio::pulse_subscribe::PulseEvent::ServerRestarted {
                            server_restarted = true;
                        } else if ev.is_audio_relevant() {
                            audio_event = true;
                        }
                        // The system volume authority's event drive: a
                        // sink change or a server change (the default
                        // sink moves) re-observes the authority —
                        // event-driven, never a periodic rewrite, and
                        // the observation only READS (the default sink
                        // is never written by the application).
                        if matches!(
                            ev,
                            asha_audio::pulse_subscribe::PulseEvent::Sink { .. }
                                | asha_audio::pulse_subscribe::PulseEvent::ServerChanged
                        ) {
                            system_volume_event = true;
                        }
                        //: a sink removal invalidates the
                        // Target that resolved to it (stale runtime
                        // Ids are never reused blindly).
                        if let asha_audio::pulse_subscribe::PulseEvent::Sink {
                            kind: PulseEventKind::Remove,
                            name,
                        } = &ev
                        {
                            self.target_registry.lock_recover().on_sink_removed(name);
                        }
                    }
                }
                if server_restarted {
                    self.on_audio_server_restarted();
                    last_monitor = Instant::now();
                }
                // The system observation: a short-lived worker (never
                // the run loop's thread), epoch-guarded inside the
                // authority, followed by the GUI model refresh.
                if system_volume_event
                    && self.output_volume.mode() == crate::app::combined_output::VolumeMode::System
                {
                    let authority = Arc::clone(&self.system_volume);
                    let controller = Arc::clone(&self.output_volume);
                    let bus = Arc::clone(&self.event_bus);
                    match std::thread::Builder::new()
                        .name("system-volume-observer".to_owned())
                        .spawn(move || {
                            if let Some(snapshot) = authority.observe_and_mirror() {
                                controller.note_system_observation(&snapshot);
                            }
                            // The route probe's outcome is user-visible:
                            // a genuine failure surfaces the notice, a
                            // healthy pass clears it (an absent sink
                            // never set one). The epoch guard makes a
                            // stale async completion unable to
                            // resurrect a cleared notice.
                            publish_route_probe_notice(&bus, &authority);
                            // The read-only slider's observed value
                            // refreshes with the model.
                            bus.publish(&asha_core::events::Event::DeviceTelemetry {
                                mac: String::new(),
                            });
                        }) {
                        Ok(_handle) => {}
                        // [T6] A failed spawn is an observable dead worker, never a silent drop.
                        Err(e) => {
                            tracing::error!("[WORKER-SPAWN-FAIL] system-volume-observer: {e}")
                        }
                    }
                }
                if !server_restarted && running {
                    if audio_event {
                        self.monitor_pass();
                        last_monitor = Instant::now();
                    } else if last_monitor.elapsed() >= self.monitor_interval {
                        last_monitor = Instant::now();
                        self.monitor_pass();
                    }
                }
                if last_zombie.elapsed() >= self.zombie_interval {
                    last_zombie = Instant::now();
                    self.zombie_pass();
                }
            }
            if self.runtime.shutdown_event.wait_timeout(tick) {
                return Ok(());
            }
        }
    }
}

/// Sink-respawn gate for the main-loop recovery poll. Adapter
/// readiness is checked here directly (in addition to the coordinator
/// state) so an event-worker lag cannot respawn the ASHA sink while the
/// adapter is OFF/transitional.
fn sink_recovery_allowed(
    sink_running: bool,
    sink_needed: bool,
    adapter_ready: bool,
    respawn_allowed: bool,
) -> bool {
    !sink_running && sink_needed && adapter_ready && respawn_allowed
}

#[cfg(test)]
mod tests {
    use super::sink_recovery_allowed;

    #[test]
    fn sink_respawn_requires_adapter_ready() {
        assert!(sink_recovery_allowed(false, true, true, true));
        assert!(
            !sink_recovery_allowed(false, true, false, true),
            "never respawn the sink while the adapter is not READY"
        );
        assert!(!sink_recovery_allowed(true, true, true, true));
        assert!(!sink_recovery_allowed(false, false, true, true));
        assert!(!sink_recovery_allowed(false, true, true, false));
    }
}
