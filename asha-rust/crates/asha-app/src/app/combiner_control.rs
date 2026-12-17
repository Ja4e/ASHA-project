// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Combiner start/stop and sharing-topology orchestration.

use super::*;

impl Application {
    pub(super) fn try_start_combiner(&self) {
        let mut comb = self.combiner.lock_recover();
        let mut backend = self.make_backend();
        //: resolve the routing targets before starting (a
        // Refresh failure keeps the configured names — the legacy
        // Contract).
        {
            let mut registry = self.target_registry.lock_recover();
            for note in registry.refresh(backend.as_mut()) {
                self.logger.info(&format!("[ROUTING] {note}"));
            }
            registry.apply(&mut comb);
        }
        // The CONFIGURED sharing count arms the topology this start
        // materializes (the recovery transition owns the change; the
        // previous topology was stopped by the established lifecycle
        // before this point, never by the GUI callback).
        comb.sharing_count = self.sharing_topology.lock_recover().configured();
        // A single-output topology materializes side 1's branch only
        // (the sequential start path carries that; the concurrent
        // dual start is the two-side path).
        let single_output = comb.sharing_count == 1;
        let events = self.event_factory();
        let outcome = if self.start_concurrent && !single_output {
            //: the CONCURRENT dual-device start — one side
            // Thread each, per-side backends, per-side outcomes; the
            // Event-source factory hands every side its own events.
            let report = comb.start_dual(
                self.backend_factory(),
                self.sink_wait_timeout,
                self.sink_poll_interval,
                events.as_deref(),
                &sleep_secs as &(dyn Fn(f64) + Sync),
                self.start_min_sides,
            );
            self.device_lifecycle
                .lock_recover()
                .on_routing_report(&report);
            if !matches!(report.outcome, asha_audio::combiner::StartOutcome::Running) {
                self.logger.warn(&format!(
                    "Audio combiner dual start: {:?} (side1={:?}, side2={:?})",
                    report.outcome, report.side1.outcome, report.side2.outcome
                ));
            }
            report.outcome
        } else {
            // The sequential legacy path (AUDIO.START_CONCURRENT
            // = false), event-driven when the subscription is live.
            match events {
                Some(factory) => {
                    let source = factory.source();
                    comb.start_with_events(
                        backend.as_mut(),
                        self.sink_wait_timeout,
                        self.sink_poll_interval,
                        source.as_ref(),
                        sleep_secs,
                    )
                }
                None => comb.start(
                    backend.as_mut(),
                    self.sink_wait_timeout,
                    self.sink_poll_interval,
                    sleep_secs,
                ),
            }
        };
        match outcome {
            asha_audio::combiner::StartOutcome::Running => {
                self.logger.info("Audio combiner started")
            }
            asha_audio::combiner::StartOutcome::AlreadyRunning => {}
            other => self
                .logger
                .warn(&format!("Audio combiner start outcome: {other:?}")),
        }
        // The ACTIVE count is OBSERVED from what the backend just
        // materialized (never the configured value); a failed start
        // keeps the previous truthful active count and reports the
        // outcome as the topology error while a change is pending.
        let failed = !matches!(
            outcome,
            asha_audio::combiner::StartOutcome::Running
                | asha_audio::combiner::StartOutcome::AlreadyRunning
        );
        self.observe_sharing_topology(
            &comb,
            failed.then(|| format!("audio combiner start outcome: {outcome:?}")),
        );
        // Seed the branches with the CONFIGURED channel selections
        // (AUDIO.CHAN1/CHAN2 — the persisted values a restart loads):
        // the same live pathway the GUI uses, on a worker; ASHA
        // streaming is untouched (the mode applies at the next
        // buffer).
        if matches!(outcome, asha_audio::combiner::StartOutcome::Running) {
            self.seed_channel_selections();
        }
        // The hardware-volume bridge follows the topology through the
        // run loop's per-tick ensure: the watched surface name changes
        // with the topology (combined <-> direct), and the ensure
        // restarts the watch when the name moves — no explicit hook
        // needed here (and this context holds no Arc to dispatch one).
    }

    /// The RUNTIME enabled state (the GUI's toggle); the startup
    /// configuration seeds it.
    pub(super) fn combiner_runtime_enabled(&self) -> bool {
        self.combiner_runtime
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The GUI's Enabled toggle OFF path (after the forwarding gates
    /// hold): stop the combining topology through the ESTABLISHED
    /// stop lifecycle — never from the GTK thread. Only a running
    /// topology stops; the observation records the active count's
    /// drop and refreshes the GUI. GUI-only (the toggle is the only
    /// caller); a headless build never flips it.
    #[cfg(feature = "gui")]
    pub(super) fn stop_combiner_for_disable(&self) {
        let mut comb = self.combiner.lock_recover();
        if !comb.is_running() {
            return;
        }
        let mut backend = self.make_backend();
        comb.stop(backend.as_mut());
        self.logger
            .info("Audio combiner stopped (disabled from the GUI)");
        self.observe_sharing_topology(&comb, None);
    }

    /// Observe the sharing topology's ACTIVE count from the
    /// combiner's materialized branches and refresh the GUI. Runs
    /// after every combiner start, monitor pass and stop — the
    /// single source of the active value.
    pub(super) fn observe_sharing_topology(
        &self,
        comb: &asha_audio::combiner::Combiner,
        error: Option<String>,
    ) {
        if observe_topology_state(&self.sharing_topology, comb, error) {
            self.event_bus
                .publish(&asha_core::events::Event::DeviceTelemetry { mac: String::new() });
        }
    }

    /// Apply the CONFIGURED channel selections (AUDIO.CHAN1/CHAN2) to
    /// the freshly started routing branches: the live
    /// `set_branch_channel` pathway on a short-lived worker — never
    /// the GTK thread, never a real-time callback, and no ASHA
    /// restart (the branch applies the mode at its next buffer).
    pub(super) fn seed_channel_selections(&self) {
        let (chan1, chan2) = {
            let state = self.channel_selection.lock_recover();
            (state.live(true), state.live(false))
        };
        let make_backend = Arc::clone(&self.routing.make_backend);
        // The branch identity: the side's null-sink name (AUDIO.SINK1
        // / AUDIO.SINK2 — the same names the GUI's channel writes
        // use).
        let sink_name = |key: &str, default: &str| {
            self.config
                .resolver
                .get(key, asha_config::TypeHint::Str, None, None, None)
                .as_str()
                .unwrap_or(default)
                .to_owned()
        };
        let sink1 = sink_name("AUDIO.SINK1", "asha_null");
        let sink2 = sink_name("AUDIO.SINK2", "bt_null");
        let logger = self.logger;
        match std::thread::Builder::new()
            .name("asha-channel-seed".to_owned())
            .spawn(move || {
                let mut backend = (make_backend)();
                for (source, mode) in [(sink1, chan1), (sink2, chan2)] {
                    if mode == asha_core::channel::ChannelMode::Both {
                        continue; // the branch's own default — nothing to seed
                    }
                    match backend.set_branch_channel(&source, mode) {
                        Ok(()) => logger.info(&format!(
                            "[COMBINER] {source} channel selection seeded from config: {}",
                            mode.as_str()
                        )),
                        Err(e) => logger.warn(&format!(
                            "[COMBINER] {source} channel seeding ({}) not applied live ({e}); \
                             it takes effect at the next routing start",
                            mode.as_str()
                        )),
                    }
                }
            }) {
            Ok(_handle) => {}
            // [T6] A failed spawn is an observable dead worker, never a silent drop.
            Err(e) => tracing::error!("[WORKER-SPAWN-FAIL] asha-channel-seed: {e}"),
        }
    }
}
