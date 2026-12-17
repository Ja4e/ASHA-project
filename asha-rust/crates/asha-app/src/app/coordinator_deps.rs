// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `CoordinatorDeps` implementation for the application's runtime adapters.
//!
//! Kept separate from `app.rs` so the coordinator boundary (connect, sink,
//! combiner, volume, retry and reconnect operations) can be reviewed and
//! evolved independently from application bootstrap and the main loop.

use super::*;

fn device_already_connected(
    manager: &Arc<Mutex<Option<Arc<BluetoothManager>>>>,
    mac: &str,
) -> bool {
    let manager = manager.lock_recover().clone();
    manager
        .as_ref()
        .is_some_and(|m| m.is_device_connected_probe(mac) == Some(true))
}

impl CoordinatorDeps for AppDeps {
    fn connect(&self, mac: &str) -> bool {
        // APP.MANUAL_PAIRING / --manual-pairing: the shared bounded
        // workflow owns the connect dispatch (one Pair/Connect
        // submission per MAC per session, actual-connected check,
        // sticky fail-closed unknown state). It takes precedence over
        // the pair-before-connect gate and the ordinary connect retry
        // loop exactly like the Python wiring.
        if let Some(workflow) = &self.manual_pairing {
            if device_already_connected(&self.manager, mac) {
                return true;
            }
            let cancelled =
                || SIG_SHUTDOWN.load(Ordering::SeqCst) || self.runtime.shutdown_event.is_set();
            if !workflow.wait_initial_delay(&cancelled) {
                return false;
            }
            let proxy = crate::app::manual_pairing::AppManualPairProxy {
                manager: Arc::clone(&self.manager),
                pair_trust: self.pair_trust.clone(),
            };
            return workflow.run(mac, &proxy, &cancelled);
        }
        // Connector.py `_pre_connect_settle`: settle the configured delay
        // Before the attempt, interruptibly (a shutdown ends it at
        // Once).: the wait blocks on the runtime's shutdown
        // EVENT (a Mutex+Condvar) — a set wakes it immediately; the
        // Legacy 50 ms sleep slices (APP.PRE_CONNECT_POLL_INTERVAL)
        // Woke the CPU ~20x/s per settle to poll two flags.
        let (delay, _poll) = self.pre_connect_delay;
        if delay > 0.0 {
            self.logger.debug(&format!(
                "APP.PRE_CONNECT_DELAY: settling {delay:.2}s before connecting {mac}"
            ));
            let deadline = std::time::Instant::now() + Duration::from_secs_f64(delay);
            while std::time::Instant::now() < deadline {
                if SIG_SHUTDOWN.load(Ordering::SeqCst) {
                    return false;
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if self.runtime.shutdown_event.wait_timeout(left) {
                    return false;
                }
            }
        }
        // BT.PAIR_BEFORE_CONNECT (default False, wiring.py's
        // PairBeforeConnectSettings): pair the device BEFORE the
        // Connect attempt (best-effort — a failed pair does not block
        // The connect; the post-connect pair/trust step stays).
        if self.pair_before_connect {
            // The manager handle is CLONED out so the `manager` mutex is
            // not held across the (blocking) pair call: holding it stalled
            // the GUI, Kill/Restart and shutdown for the whole call.
            let manager = self.manager.lock_recover().clone();
            let _ = manager.as_ref().map(|m| m.pair_device(mac));
        }
        // APP.CONNECT_MAX_RETRIES (connector.py): one initial attempt
        // plus at most N additional within this dispatch (the default 2
        // matches the Python); a shutdown or an established connection
        // ends the loop early. What happens BEFORE each retry depends on
        // WHY the previous attempt failed (`connect_failure::retry_wait`):
        //  * adapter not ready -> wait (event-driven) for the adapter to
        //    be powered; the retry is not spent (bounded below);
        //  * an earlier Connect still in flight -> a short wait, the
        //    retry is not spent (bounded below);
        //  * the host aborted its own attempt -> retry sooner;
        //  * a repeated refusal -> back off (x1.5, capped at x4) instead
        //    of hammering at one fixed delay.
        let interrupted =
            || SIG_SHUTDOWN.load(Ordering::SeqCst) || self.runtime.shutdown_event.is_set();
        let settle = |seconds: f64| -> bool {
            // true = shutdown arrived during the wait
            if seconds <= 0.0 {
                return false;
            }
            let deadline = std::time::Instant::now() + Duration::from_secs_f64(seconds);
            while std::time::Instant::now() < deadline {
                if SIG_SHUTDOWN.load(Ordering::SeqCst) {
                    return true;
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if self.runtime.shutdown_event.wait_timeout(left) {
                    return true;
                }
            }
            false
        };
        use asha_bluetooth::connect_failure::{ConnectRetryPlanner, NextStep};
        // One bounded planner per dispatch: free waits for an adapter that
        // is off and for an in-flight Connect, per-kind pauses otherwise.
        const ADAPTER_WAIT_SLICE_S: f64 = 30.0;
        let mut planner = ConnectRetryPlanner::with_policy(
            self.connect_max_retries,
            delay,
            self.connect_retry_policy,
        );
        let mut pause: Option<f64> = None;
        loop {
            if let Some(seconds) = pause.take() {
                if settle(seconds) {
                    return false;
                }
            }
            // Handle cloned per attempt; the lock is released at once.
            let manager = self.manager.lock_recover().clone();
            let failure = match manager.as_ref().map(|m| m.connect_device_classified(mac)) {
                Some(Ok(())) => return true,
                Some(Err(failure)) => Some(failure),
                None => None, // no manager: nothing to connect with
            };
            // Connector.py:1794-1810: a terminal NOT-AVAILABLE verdict
            // ENDS the attempt loop — every further retry is a
            // guaranteed failure (the classification stays set for the
            // guarded decision point, where REMOVAL.ON_CONNECT_FAILURE
            // consumes it).
            if manager
                .as_ref()
                .is_some_and(|m| m.is_terminal_not_available(mac))
            {
                self.logger.info(&format!(
                    "APP.CONNECT_MAX_RETRIES: {mac} is terminally not available; \
                     ending the connect dispatch (REMOVAL.ON_CONNECT_FAILURE applies)"
                ));
                break;
            }
            if interrupted() {
                return false;
            }
            let kind = failure.as_ref().map(|f| f.kind);
            match planner.on_failure(kind) {
                NextStep::WaitForAdapter => {
                    self.logger.info(&format!(
                        "APP.CONNECT_MAX_RETRIES: the adapter is not ready; waiting for it to \
                         power on before connecting {mac} (this attempt is not counted)"
                    ));
                    let started = std::time::Instant::now();
                    let powered = manager.as_ref().is_some_and(|m| {
                        m.wait_adapter_powered(ADAPTER_WAIT_SLICE_S, &interrupted)
                    });
                    planner.adapter_waited(started.elapsed().as_secs_f64());
                    if interrupted() {
                        return false;
                    }
                    // Powered: retry at once. Still off: wait again.
                    let _ = powered; // powered or not: the next loop iteration retries (still off: it waits again)
                    pause = None;
                }
                NextStep::RetryAfter(seconds) => {
                    self.logger.debug(&format!(
                        "APP.CONNECT_MAX_RETRIES: retrying {mac} (attempt {} of {}) after \
                         {seconds:.2}s ({})",
                        planner.attempts_spent() + 1,
                        self.connect_max_retries + 1,
                        kind.map_or("no manager".to_owned(), |k| format!("{k:?}"))
                    ));
                    pause = Some(seconds);
                }
                NextStep::GiveUp => break,
            }
        }
        false
    }
    fn take_terminal_not_available(&self, mac: &str) -> bool {
        // Connector.py:418-420: consume the terminal classification
        // At the failure decision point.
        self.manager
            .lock_recover()
            .as_ref()
            .is_some_and(|m| m.take_terminal_not_available(mac))
    }
    fn remove_on_timeout_if_enabled(&self, mac: &str) {
        // Connector.py:406-407: a DIRECT backend removal — never the
        // Policy register.
        if self.remove_on_timeout {
            if let Some(m) = self.manager.lock_recover().as_ref() {
                let _ = m.remove_device(mac);
            }
        }
    }
    fn set_trusted(&self, mac: &str) -> bool {
        use crate::pair_trust::TrustDecision;
        match self.pair_trust.decision(mac) {
            TrustDecision::Allow => {}
            TrustDecision::SkipDisabled => {
                self.logger.debug(&format!(
                    "Not pairing/trusting {mac}: APP.PAIR_TRUST_ALL=false"
                ));
                return true;
            }
            TrustDecision::SkipNotListed => {
                self.logger.info(&format!(
                    "Not pairing/trusting {mac}: not listed in APP.PAIR_TRUST_MACS"
                ));
                return true;
            }
        }
        self.manager
            .lock_recover()
            .as_ref()
            .and_then(|m| m.set_device_trusted(mac, true).ok())
            .is_some()
    }
    fn write_volume(&self, mac: &str, uuid: &str, byte: u8) -> bool {
        // RETRY.VOLUME_* (the engine's third policy): the same
        // Counting contract as the ASHA-CONTROL start/stop writes —
        // The initial attempt is not a retry, additional attempts are
        // Gated by the policy, and an UNCERTAIN outcome stops the
        // Sequence unless ON_UNCERTAIN=retry. Disabled (the default)
        // Keeps the single write.
        let policy = self.volume_retry.to_policy();
        let stale = || SIG_SHUTDOWN.load(Ordering::SeqCst) || self.runtime.shutdown_event.is_set();
        let perform = |_attempt: u32| {
            let result = self
                .manager
                .lock_recover()
                .as_ref()
                .map(|m| m.write_characteristic(mac, uuid, &[byte], false, None));
            match result {
                Some(WriteResult::Confirmed) => (
                    asha_bluetooth::retry::AttemptOutcome::Confirmed,
                    String::new(),
                ),
                Some(WriteResult::Uncertain(m)) => {
                    (asha_bluetooth::retry::AttemptOutcome::Uncertain, m)
                }
                Some(WriteResult::Failed(m)) | Some(WriteResult::NotAvailable(m)) => {
                    (asha_bluetooth::retry::AttemptOutcome::Failed, m)
                }
                None => (
                    asha_bluetooth::retry::AttemptOutcome::Failed,
                    "no manager".to_string(),
                ),
            }
        };
        let cancel = asha_bluetooth::retry::Cancel::new();
        let result = asha_bluetooth::retry::execute_with_retries(
            perform, &policy, &stale, &cancel, "volume",
        );
        let ok = result.final_outcome == asha_bluetooth::outcome::FINAL_CONFIRMED;
        if !ok {
            crate::logging::Logger::new("VOLUME").warn(&format!(
                "volume write to {mac} ({uuid}, byte {byte:#04x}) not confirmed after \
                 {} attempt(s): {}",
                result.attempts_used, result.final_outcome
            ));
        }
        if ok {
            // The choke point (the stdin sync plus its
            // Launch-side twin, the post-connect re-assert and the
            // Persisted ASHA.SINK_VOLUME): the manager just changed
            // The aid's Volume characteristic, so THIS value — never
            // The stale startup value — carries into every later
            // (re)start, reconnect and manager restart.
            self.volume.applied(byte);
        }
        ok
    }
    fn start_sink(&self, _mac: &str) -> bool {
        true // the application's recovery poll owns the actual spawn
    }
    fn stop_sink(&self) -> bool {
        // Stage D: ASHA.RUST_SINK_PRESERVE (default OFF — the
        // existing behavior) keeps the RUST sink process alive across
        // a primary disconnect: its PipeWire node survives, the
        // recovery path re-attaches via ensure_running. The C++
        // sink's behavior is untouched (the setting only ever
        // applied to a running RUST sink session).
        if self.sink_preserve && self.sink.is_running() && self.sink.rust_sink_running() {
            tracing::info!(
                "[SINK] primary disconnect with ASHA.RUST_SINK_PRESERVE: \
                 the Rust sink process stays alive (ensure_running re-attaches on recovery)"
            );
            return true;
        }
        self.sink.stop();
        true
    }
    fn combiner_running(&self) -> bool {
        self.combiner_enabled && self.combiner.lock_recover().is_running()
    }

    // -------------------------------------------------- hardware-volume bridge

    fn combiner_start(&self) -> bool {
        if !self.combiner_enabled {
            return false;
        }
        // The Python submits the audio-start sequence to its dedicated
        // Audio-start executor (manager.py's audio_start_submitter):
        // The pactl sequence NEVER blocks the event dispatch thread —
        // Each pactl call is individually bounded, but a hung server
        // Makes the whole SEQUENCE long, and the Python's event flow
        // Continues while it runs. Same shape here: the sequence runs
        // On a dedicated thread; the state machine's `starting` flag
        // (is_running) makes a concurrent submission a no-op, exactly
        // Like the Python's already-starting guard (combiner.py's
        // Start -> AlreadyRunning is "routine, expected").
        if self.combiner.lock_recover().is_running() {
            return false;
        }
        let combiner = Arc::clone(&self.combiner);
        let output_volume = Arc::clone(&self.output_volume);
        let system_volume_for_start = Arc::clone(&self.system_volume);
        let bus_for_start = Arc::clone(&self.event_bus);
        let volume_target_registry = Arc::clone(&self.target_registry);
        let make = Arc::clone(&self.routing.make_backend);
        let make_for_events = Arc::clone(&make);
        let backend_factory = move || make();
        let logger = self.logger;
        let wait = self.sink_wait_timeout;
        let poll = self.sink_poll_interval;
        let pulse_sub = self.pulse_sub.clone();
        let native_events = self.routing.native_events;
        let target_registry = Arc::clone(&self.target_registry);
        let device_lifecycle = Arc::clone(&self.device_lifecycle);
        let start_concurrent = self.start_concurrent;
        let min_sides = self.start_min_sides;
        match std::thread::Builder::new()
            .name("asha-audio-start".into())
            .spawn(move || {
                let mut comb = combiner.lock_recover();
                //: resolve the routing targets first (a
                // Refresh failure keeps the configured names).
                {
                    let mut backend = backend_factory();
                    let mut registry = target_registry.lock_recover();
                    for note in registry.refresh(backend.as_mut()) {
                        logger.info(&format!("[ROUTING] {note}"));
                    }
                    registry.apply(&mut comb);
                }
                let events: Option<Box<dyn EventSourceFactory>> = if native_events {
                    Some(Box::new(BackendEvents {
                        make_backend: make_for_events,
                    }))
                } else {
                    pulse_sub.as_ref().filter(|s| s.alive()).map(|s| {
                        Box::new(SubscriberEvents(s.clone())) as Box<dyn EventSourceFactory>
                    })
                };
                let outcome = if start_concurrent {
                    //: the concurrent dual-device start on
                    // This dedicated thread (the state machine's
                    // `starting` guard makes a concurrent submission a
                    // No-op, exactly like the Python's).
                    let report = comb.start_dual(
                        backend_factory,
                        wait,
                        poll,
                        events.as_deref(),
                        &sleep_secs as &(dyn Fn(f64) + Sync),
                        min_sides,
                    );
                    device_lifecycle.lock_recover().on_routing_report(&report);
                    if !matches!(report.outcome, asha_audio::combiner::StartOutcome::Running) {
                        logger.warn(&format!(
                            "Audio combiner dual start: {:?} (side1={:?}, side2={:?})",
                            report.outcome, report.side1.outcome, report.side2.outcome
                        ));
                    }
                    // The routing topology (re)materialized: refresh
                    // the volume controller's targets and re-apply the
                    // last logical percent (the branches start with
                    // the gates closed; the barrier owns the opening).
                    if matches!(report.outcome, asha_audio::combiner::StartOutcome::Running) {
                        // The VOLUME SURFACE is the application's OWN
                        // combined sink — NEVER the loopback targets
                        // (the user's output devices: their volume is
                        // the desktop's, the application does not
                        // write it; a >100% slider value must never
                        // land on a physical device).
                        let comb_surface = comb.comb.name.clone();
                        let targets = {
                            let reg = volume_target_registry.lock_recover();
                            vec![
                                reg.target1.effective_name().to_owned(),
                                reg.target2.effective_name().to_owned(),
                            ]
                        };
                        output_volume.set_targets(vec![comb_surface]);
                        let status = output_volume.apply(output_volume.status().percent);
                        logger.info(&format!(
                            "[OUTPUT-VOLUME] re-applied after routing start: {}% via {:?}",
                            status.percent, status.mechanism
                        ));
                        // The system volume authority's targets follow the
                        // same refresh (its epoch bumps; stale
                        // observations are dropped) and one
                        // observation lands immediately so the GUI's
                        // read-only slider never shows a stale zero.
                        system_volume_for_start.set_targets(targets);
                        if output_volume.mode() == crate::app::combined_output::VolumeMode::System {
                            if let Some(snapshot) = system_volume_for_start.observe_and_mirror() {
                                output_volume.note_system_observation(&snapshot);
                                logger.info(&format!(
                                    "[system-VOLUME] observed after routing start: {}",
                                    match snapshot.cubic_percent {
                                        Some(p) => format!("{p}% (pulse cubic scale)"),
                                        None => {
                                            use crate::app::combined_output::{
                                                DefaultSinkOutcome, ObservationOutcome,
                                            };
                                            match &snapshot.default_sink_outcome {
                                                DefaultSinkOutcome::Failed(e) => {
                                                    format!("default-sink lookup failed: {e}")
                                                }
                                                DefaultSinkOutcome::Absent => {
                                                    "no default sink exists".to_owned()
                                                }
                                                DefaultSinkOutcome::Discovered(_) => match snapshot
                                                    .observation_outcome
                                                {
                                                    ObservationOutcome::Unavailable => {
                                                        "the default sink carries no volume surface"
                                                            .to_owned()
                                                    }
                                                    ObservationOutcome::Failed(_) => {
                                                        "the observation failed".to_owned()
                                                    }
                                                    _ => "no observation".to_owned(),
                                                },
                                            }
                                        }
                                    }
                                ));
                            }
                            // The route probe's outcome is USER-VISIBLE
                            // (the audit's finding: the failure text
                            // must not live in the logs alone). The
                            // event carries the epoch; an absent sink
                            // never publishes a notice.
                            publish_route_probe_notice(&bus_for_start, &system_volume_for_start);
                        }
                    }
                    report.outcome
                } else {
                    // The sequential legacy path.
                    let mut backend = backend_factory();
                    match events {
                        Some(factory) => {
                            let source = factory.source();
                            comb.start_with_events(
                                backend.as_mut(),
                                wait,
                                poll,
                                source.as_ref(),
                                sleep_secs,
                            )
                        }
                        None => comb.start(backend.as_mut(), wait, poll, sleep_secs),
                    }
                };
                if !matches!(outcome, asha_audio::combiner::StartOutcome::Running) {
                    logger.warn(&format!("Audio combiner start outcome: {outcome:?}"));
                }
            }) {
            // [T3 closing] The dual-start worker: the return value IS
            // the spawn verdict (false = the caller did not even
            // launch) — kept, but now the failure is also observable
            // in the log instead of only as a silent false.
            Ok(_handle) => true,
            Err(e) => {
                tracing::error!("[WORKER-SPAWN-FAIL] asha-audio-start: {e}");
                false
            }
        }
    }
    fn combiner_stop(&self) -> bool {
        let mut comb = self.combiner.lock_recover();
        if self.start_concurrent {
            //: the concurrent per-side teardown.
            let make = Arc::clone(&self.routing.make_backend);
            comb.stop_dual(move || make());
        } else {
            comb.stop((self.routing.make_backend)().as_mut());
        }
        // The topology went away: observe the drop (the device event
        // that drove the stop refreshes the GUI; the publish only
        // makes the status immediate).
        if observe_topology_state(&self.sharing_topology, &comb, None) {
            self.event_bus
                .publish(&asha_core::events::Event::DeviceTelemetry { mac: String::new() });
        }
        true
    }
    fn request_restart(&self, reason: &str) {
        self.logger.warn(&format!("Restart requested: {reason}"));
        self.runtime.request_restart();
    }
    fn request_shutdown(&self, reason: &str) {
        self.logger.error(&format!("Shutdown requested: {reason}"));
        self.runtime.shutdown_event.set();
    }
    fn start_secondary_reconnect(&self, mac: &str, name: &str) -> bool {
        // Manager.py:889-894: dispatch the reconnect worker (backoff,
        // Cancellation and generation guards live in the engine).
        match self.secondary_reconnect.lock_recover().as_ref() {
            Some(engine) => engine.start(mac, name),
            None => false,
        }
    }
    fn log(&self, level: u8, message: &str) {
        logging::log(level, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use asha_mock_bluez::{ov, MockBus};

    #[test]
    fn already_connected_device_does_not_dispatch_pair_or_connect() {
        let bus = MockBus::start();
        bus.add_manager_interfaces();
        let device = bus.add_device("AA:BB:CC:DD:EE:FF", "Test Hearing Device", false);
        let _chars = bus.add_asha_characteristics(&device);
        bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
        bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));
        let manager = BluetoothManager::start(ManagerSettings {
            bus_address: Some(bus.address.clone()),
            scan_reconcile_interval_s: 0.05,
            ..ManagerSettings::default()
        })
        .expect("manager start");
        let shared: Arc<Mutex<Option<Arc<BluetoothManager>>>> = Arc::new(Mutex::new(Some(manager)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !device_already_connected(&shared, "AA:BB:CC:DD:EE:FF") {
            assert!(
                std::time::Instant::now() < deadline,
                "connected probe never confirmed the device"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            bus.calls()
                .iter()
                .filter(|(_, m)| m == "Connect" || m == "Pair")
                .count(),
            0,
            "an already-connected DeviceReady must not consume the manual-pair attempt"
        );

        bus.set_property(&device, "org.bluez.Device1", "Connected", ov(false));
        assert!(
            !device_already_connected(&shared, "AA:BB:CC:DD:EE:FF"),
            "a disconnected device still takes the normal connect path"
        );
        let manager = { shared.lock_recover().clone() };
        if let Some(manager) = manager {
            manager.shutdown();
        }
    }
}
