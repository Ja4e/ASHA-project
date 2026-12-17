// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sink spawn, GUI process control, timeout and restart lifecycle.

use super::*;

impl Application {
    /// One per-call backend instance (: every combiner path
    /// Constructs through the routing wiring's factory — the legacy
    /// Backend's `SubprocessRunner` is stateless, so this is
    /// Wire-identical to the legacy shared runner).
    pub(super) fn make_backend(&self) -> Box<dyn RoutingBackend> {
        (self.routing.make_backend)()
    }

    /// The cloneable factory for the dual paths (per-side threads).
    pub(super) fn backend_factory(
        &self,
    ) -> impl Fn() -> Box<dyn RoutingBackend> + Send + Sync + Clone {
        let make = Arc::clone(&self.routing.make_backend);
        move || make()
    }

    /// The event-source factory for combiner starts (/):
    /// The native backend's registry events, or the `pactl subscribe`
    /// Subscriber when it is alive (None = the polling fallback).
    pub(super) fn event_factory(&self) -> Option<Box<dyn EventSourceFactory>> {
        if self.routing.native_events {
            Some(Box::new(BackendEvents {
                make_backend: Arc::clone(&self.routing.make_backend),
            }))
        } else {
            self.pulse_sub
                .as_ref()
                .filter(|s| s.alive())
                .map(|s| Box::new(SubscriberEvents(s.clone())) as Box<dyn EventSourceFactory>)
        }
    }

    pub(super) fn spawn_sink(self: &Arc<Self>) {
        //: a fresh sink process generation gets its own free
        // First PAUSED (the restart-on-transition rule).
        *self.sink_stream_transitions.lock_recover() = Default::default();
        let weak = Arc::downgrade(self);
        let weak2 = Arc::downgrade(self);
        let weak3 = Arc::downgrade(self);
        // The recovery poll's gate: `ProcessControl::respawn_allowed`,
        // re-checked INSIDE the start critical section (AshaProcess
        // Manager::start_gated) - a GUI Kill All that arms the
        // suspension between the poll's check and the spawn aborts
        // the respawn instead of resurrecting the killed session.
        // The startup spawn and the Restart worker pass an always-true
        // gate (the Restart clears the suspension before spawning).
        let gate = || self.process_control.respawn_allowed();
        // Stage D: with ASHA.RUST_SINK_PRESERVE the spawn is an
        // ENSURE-RUNNING operation: a live Rust sink is reused (no
        // stop-then-spawn, no PipeWire node destruction). Without it
        // (the default), start_gated's replacement semantics are
        // exactly as before.
        let preserve = self
            .config
            .resolver
            .get(
                "ASHA.RUST_SINK_PRESERVE",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false);
        let events = SpawnEvents {
            on_line: Arc::new(move |line: &SinkLine| {
                if let Some(app) = weak.upgrade() {
                    app.handle_sink_line(line);
                }
            }),
            on_death: Arc::new(move || {
                if let Some(app) = weak2.upgrade() {
                    app.handle_sink_death();
                }
            }),
            on_timeout: Arc::new(move || {
                if let Some(app) = weak3.upgrade() {
                    app.handle_sink_timeout();
                }
            }),
        };
        let spawned = if preserve {
            // Ensure-running: reuse the live Rust sink (the PipeWire
            // node survives), respawn only when dead/absent.
            self.sink.ensure_running(&gate, events)
        } else {
            self.sink.start_gated(&gate, events)
        };
        if let Some(s) = spawned {
            self.logger
                .info(&format!("[SINK-LIFECYCLE] session pid={}", s.pid));
        }
    }

    /// The GUI's "Kill All Processes": stop the managed ASHA sink
    /// session — the graceful `ASHA.SHUTDOWN_SIGNAL` (SIGINT) → grace
    /// → SIGTERM → SIGKILL chain with the full reader reap — and KEEP
    /// it down: the suspension flag holds the supervisor's recovery
    /// respawn off until [`Self::gui_restart_processes`] clears it.
    /// The application (this process, the GUI included) stays up.
    /// Runs on a WORKER thread (the GUI closure owns it); the
    /// graceful chain can wait seconds for the sink to exit.
    pub fn gui_kill_all_processes(self: &Arc<Self>) {
        let first = self.process_control.suspend();
        self.logger.info(if first {
            "[GUI] Kill All Processes: stopping the ASHA sink session (the automatic \
             respawn is suspended until Restart)"
        } else {
            "[GUI] Kill All Processes: the respawn is already suspended (the session was \
             already killed); ensuring the session is down"
        });
        // The graceful chain (stop) — not kill_current_session's
        // terminate-only path — because a user-initiated stop gives
        // the sink's PipeWire loop the chance to tear down cleanly.
        // stop_exclusive (not stop): the stop runs under the same
        // start lock the recovery poll's respawn uses, so a respawn
        // that was already in flight when the suspension armed cannot
        // land after this and resurrect what the user just killed.
        self.sink.stop_exclusive();
        self.logger.info(
            "[GUI] Kill All Processes: the ASHA sink session is down (Restart brings a \
             fresh one)",
        );
    }

    /// The GUI's "Restart": clear the suspension and start a FRESH
    /// sink session. The spawn path replaces any live session first
    /// (the old process is terminated and reaped, then the settle
    /// delay, then the new process) — so the button works from any
    /// state: suspended, live, or dead.
    pub fn gui_restart_processes(self: &Arc<Self>) {
        self.process_control.resume();
        self.logger
            .info("[GUI] Restart: respawning the ASHA sink session (a live session is replaced)");
        self.spawn_sink();
    }

    /// The reconnect-RSSI scale's write-back: persist
    /// `BT.RSSI_PAIRED` to the live config (the same volume/latency
    /// persistence path). The value is clamped to the scale's range
    /// (-127..=0; 0 disables the RSSI auto-connect). Runs on the
    /// slider's worker thread — the save takes the config file lock.
    pub fn gui_set_reconnect_rssi(self: &Arc<Self>, rssi: i64) {
        let rssi = rssi.clamp(-127, 0);
        let settings =
            crate::persistence::VolumePersistenceSettings::from_resolver(&self.config.resolver);
        self.logger
            .info(&format!("[GUI] Reconnect RSSI threshold set to {rssi}"));
        match crate::persistence::save_reconnect_rssi_to_config(&settings, &self.logger, rssi) {
            Ok(true) => {}
            Ok(false) => {
                self.logger
                    .info("[GUI] Reconnect RSSI not persisted (persistence disabled)");
            }
            Err(e) => {
                self.logger
                    .error(&format!("[GUI] Reconnect RSSI save failed: {e}"));
            }
        }
    }

    /// `_on_session_timeout` (asha_monitor.py:1772-1789, /// S2-C): TIMEOUT_QS expired after a ready event — kill the stuck
    /// Session (it may still be alive; killing prevents an orphaned
    /// Child holding the PipeWire sink while a replacement starts) and
    /// Publish the restart; with APP.RECONNECT also AshaCritical.
    /// ASHA.TIMEOUT_TEARDOWN (default true): the Python tears the
    /// Session's devices down with it — the replacement session
    /// Rediscovers them, which the session kill + restart cycle here
    /// Achieves.
    pub(super) fn handle_sink_timeout(&self) {
        self.logger
            .warn("ASHA Timeout_qs exceeded - triggering reconnect");
        self.sink.kill_current_session();
        // ON_ASHA_FAILURE (removal_policy.py): the session's devices
        // Are removed before the restart request runs (default off).
        if let Some(removal) = self.coordinator.removal.get() {
            removal.remove_for_asha_failure(&self.coordinator.connected_macs());
        }
        self.event_bus
            .publish(&asha_core::events::Event::AshaRestart);
        let reconnect = self
            .config
            .resolver
            .get(
                "APP.RECONNECT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false);
        if reconnect {
            self.event_bus
                .publish(&asha_core::events::Event::AshaCritical {
                    reason: "timeout".into(),
                });
        }
    }

    /// The partial restart (the Python `_partial_restart`): the
    /// Bluetooth manager stops and starts (its recovery protocol
    /// Preserves the readiness architecture), the device registry
    /// Clears, the combiner stops, the event callback re-registers.
    pub(super) fn partial_restart(self: &Arc<Self>) -> Result<(), String> {
        self.logger.info("Performing partial restart");
        self.event_bus
            .publish(&asha_core::events::Event::AshaRestart);
        #[cfg(feature = "gui")]
        if let Some(controller) = self.gui_controller() {
            // Cancel unsent manual writes and drain the current one
            // BEFORE the backend is torn down.
            controller.pause();
        }
        // RECONN.PARTIAL_RESTART_CLEAR_DEVICES / _CLEAR_PROCESSED
        // (both default True, application.py:341): the restart
        // Rollback scope, gated per table.
        {
            let getb = |key: &str, default: bool| {
                self.config
                    .resolver
                    .get(key, asha_config::TypeHint::Bool, None, None, None)
                    .as_bool()
                    .unwrap_or(default)
            };
            self.coordinator.clear_selective(
                getb("RECONN.PARTIAL_RESTART_CLEAR_DEVICES", true),
                getb("RECONN.PARTIAL_RESTART_CLEAR_PROCESSED", true),
            );
        }
        // AUDIO.RESET_LATENCY_ON_RECONNECT (default False): the
        // Restart discards the runtime latencies and reloads the
        // Config values (the Python's reset-on-every-reconnect).
        if self
            .config
            .resolver
            .get(
                "AUDIO.RESET_LATENCY_ON_RECONNECT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false)
        {
            let settings = LatencyPersistenceSettings::from_resolver(&self.config.resolver);
            let (l1, l2) = load_latencies_from_config(&settings, &self.logger);
            if let (Some(l1), Some(l2)) = (l1, l2) {
                self.runtime.set_latencies(l1, l2);
                self.logger
                    .info("AUDIO.RESET_LATENCY_ON_RECONNECT: latencies reloaded from config");
            }
        }
        if self.combiner.lock_recover().is_running() {
            let mut comb = self.combiner.lock_recover();
            comb.stop(self.make_backend().as_mut());
            self.observe_sharing_topology(&comb, None);
            // The combined surface died with the topology: the bridge
            // moves back to the direct surface at the next ensure
            // (also called by the run-loop tick).
            #[cfg(feature = "pipewire")]
            self.hw_volume_ensure();
        }
        if let Some(m) = self.manager() {
            m.shutdown();
        }
        let new_manager = BluetoothManager::start(self.manager_settings.clone())
            .map_err(|e| format!("manager restart failed: {e}"))?;
        self.sync_manager_device_filters(&new_manager);
        let adapter_snapshot = new_manager.adapter_power_snapshot();
        for decision in self
            .coordinator
            .on_adapter_power_changed(adapter_snapshot.state, adapter_snapshot.generation)
        {
            self.apply_coordinator_decision(decision);
        }
        let (tx, rx) = std::sync::mpsc::channel::<ManagerEvent>();
        let weak = Arc::downgrade(self);
        new_manager.set_event_callback(move |event: &ManagerEvent| {
            let _ = tx.send(event.clone());
        });
        match std::thread::Builder::new()
            .name("asha-event-worker".to_string())
            .spawn(move || {
                for event in rx {
                    if let Some(app) = weak.upgrade() {
                        app.handle_event(&event);
                    }
                }
            }) {
            Ok(_handle) => {}
            // [T3 closing] The restarted dispatch worker is the
            // manager's ONLY event path — a failed respawn means a
            // deaf manager from here on. Loud, never a silent .ok().
            Err(e) => {
                tracing::error!(
                    "[WORKER-SPAWN-FAIL] asha-event-worker(restart): {e} —                      event dispatch is dead until a manager restart"
                );
            }
        }
        *self.manager.lock_recover() = Some(Arc::clone(&new_manager));
        *self.manager_slot.lock_recover() = Some(new_manager);
        #[cfg(feature = "gui")]
        if let Some(controller) = self.gui_controller() {
            controller.start();
        }
        self.logger.info("Partial restart completed");
        Ok(())
    }
}
