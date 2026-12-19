// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Manager-event and sink-output handling for [`super::Application`].

use super::*;

use crate::app::device_lifecycle::{AshaIdentity, Side};

impl Application {
    /// Record a GATT-verified ASHA identity in the ONE lifecycle
    /// registry + known-aids store, and commit it to the resolver (a
    /// probable advert claim must never override a freshly verified
    /// full identity). Called from the DeviceReady event path and the
    /// first-run setup verification path (idempotent).
    pub(super) fn record_verified_identity(&self, identity: &AshaIdentity) {
        self.device_lifecycle
            .lock_recover()
            .set_identity(identity.clone());
        if let Some(store) = self.known_aids.as_ref() {
            if store.remember(identity) {
                tracing::debug!(
                    "known-aids: remembered {} side of pair {:x} (last seen {})",
                    identity.side.name(),
                    identity.hi_sync_id,
                    identity.mac
                );
            }
        }
        self.known_aids_resolver.commit_verified(
            identity.hi_sync_id,
            identity.side,
            &identity.mac,
            self.observation_hub.generation(),
        );
    }

    /// Stage C: an advert for an unknown MAC matching exactly one
    /// GATT-verified known aid claims the likely rotated address (a
    /// probable mapping; verification still happens at DeviceReady)
    /// and wakes any recovery worker tracked under the known address.
    fn handle_known_aid_advert(&self, mac: &str, advert: asha_bluetooth::asha_advert::AshaAdvert) {
        let side = if advert.right {
            Side::Right
        } else {
            Side::Left
        };
        match self
            .known_aids_resolver
            .resolve_advert(advert.hi_sync_prefix, side)
        {
            crate::app::known_aids_resolver::AdvertResolution::Matched { aid } => {
                let rotated = !aid.last_mac.eq_ignore_ascii_case(mac);
                if rotated {
                    if self
                        .known_aids_resolver
                        .is_historical_address(aid.hi_sync_id, aid.side, mac)
                    {
                        tracing::warn!(
                            "[KNOWN-AIDS] {mac} advertises {} of pair {:x} at a superseded \
                             historical address; ignored (verified current address {})",
                            side.name(),
                            aid.hi_sync_id,
                            aid.last_mac
                        );
                        return;
                    }
                    tracing::info!(
                        "[KNOWN-AIDS] {mac} advertises {} of pair {:x}: \
                         the known aid {} (a rotated address)",
                        side.name(),
                        aid.hi_sync_id,
                        aid.last_mac
                    );
                    let generation = self.observation_hub.bump_generation();
                    self.known_aids_resolver
                        .claim(aid.hi_sync_id, aid.side, mac, generation);
                    if let Some(engine) = self.secondary_reconnect.lock_recover().as_ref() {
                        if engine.tracked(&aid.last_mac) {
                            engine.poke(&aid.last_mac);
                        }
                    }
                }
            }
            crate::app::known_aids_resolver::AdvertResolution::Ambiguous { candidates } => {
                tracing::warn!(
                    "[KNOWN-AIDS] {mac}'s advert matches {candidates} known \
                     aids: identity not assumed (ambiguous)"
                );
            }
            _ => {}
        }
    }

    pub(super) fn handle_event(self: &Arc<Self>, event: &ManagerEvent) {
        let adapter_not_ready = !self.coordinator.adapter_ready();
        let adapter_induced_removal =
            adapter_not_ready && matches!(event, ManagerEvent::DeviceRemoved { .. });
        // Read the full ASHA identity ONCE for DeviceReady (the manager
        // worker thread is the sanctioned context for GATT calls): it
        // gates setup verification, the lifecycle record and known-aids.
        let verified_identity = match event {
            ManagerEvent::DeviceReady { mac, .. } => {
                let manager = self.manager.lock_recover().clone();
                let identity = manager
                    .as_ref()
                    .and_then(|m| crate::app::device_lifecycle::read_asha_identity(m, mac));
                // The microphone-row support signal (v2): the
                // external-volume characteristic's presence on the
                // device's GATT surface, observed on the SAME
                // sanctioned thread. An aid without it hides the GUI's
                // microphone row instead of showing a dead slider.
                let mic_supported = manager.as_ref().is_some_and(|m| {
                    m.device(mac)
                        .map(|device| {
                            device
                                .characteristics
                                .iter()
                                .any(|c| c.uuid == asha_bluetooth::bluez::ASHA_EXTERNAL_VOLUME_UUID)
                        })
                        .unwrap_or(false)
                });
                self.device_lifecycle
                    .lock_recover()
                    .set_mic_supported(mac, mic_supported);
                identity
            }
            _ => None,
        };
        // First-run candidate store observes the same event stream
        // (event-driven, no second discovery worker).
        let setup_changed = if adapter_induced_removal {
            false
        } else {
            self.setup_on_manager_event_with_identity(event, verified_identity.as_ref())
        };
        // Known-aid rotation recognition runs BEFORE the coordinator so
        // the coordinator can classify the rotated transport address
        // via the verified (hi_sync_id, side) identity.
        if let ManagerEvent::DeviceAdded {
            mac,
            advert: Some(advert),
            ..
        } = event
        {
            self.handle_known_aid_advert(mac, *advert);
        }
        // P1.2/P1.3 — every device-lifecycle transition can move the
        // transport set (a connect exposes transports; a disconnect
        // suspends them; a removal takes them away): one bounded
        // re-discovery per event, on the watcher's own snapshot call.
        if matches!(
            event,
            ManagerEvent::DeviceReady { .. }
                | ManagerEvent::DeviceDisconnected { .. }
                | ManagerEvent::DeviceAdded { .. }
                | ManagerEvent::DeviceRemoved { .. }
        ) {
            let watcher = self.media_transport.lock_recover().clone();
            if let Some(watcher) = watcher {
                self.refresh_transport_capabilities(&watcher);
            }
        }
        for decision in self.coordinator.on_event(event) {
            self.apply_coordinator_decision(decision);
        }
        // Device events reach the bus AFTER the coordinator has applied
        // Them, so every subscriber (the GUI's device list and GATT
        // Readiness) reads the already-updated authoritative state.
        // /the per-device lifecycle record (event-
        // Driven; generation-guarded inside the entry), and the ASHA
        // Side/hi_sync identity, read once at `DeviceReady` through
        // The manager's GATT client — ON THIS WORKER THREAD (manager
        // Calls are sanctioned here, never on the dispatch thread).
        if !adapter_induced_removal {
            self.device_lifecycle.lock_recover().on_manager_event(event);
        }
        if let ManagerEvent::DeviceReady { mac, .. } = event {
            if let Some(identity) = verified_identity.clone() {
                self.logger.info(&format!(
                    "[DEVICE] {mac} is the {} side of pair {:x}{}",
                    identity.side.name(),
                    identity.hi_sync_id,
                    if identity.binaural { " (binaural)" } else { "" }
                ));
                // R1: a GATT-VERIFIED identity (the
                // ReadOnlyProperties read just succeeded) is a
                // known aid — persisted keyed by (hi_sync_id,
                // side) so the aid is recognized after a restart
                // even when its address rotated in between. An
                // advertisement alone never reaches this point.
                self.record_verified_identity(&identity);
                // Stage B shadow verification (RECONN.
                // RECOVERY_VERIFICATION, default shadow): the
                // DeviceReady evidence is recorded on the
                // timeline; the full R12 facts (CoC, streaming
                // state) assemble when the sink reports them.
                // SHADOW: recorded, never enforced.
                self.observation_hub.timeline().record(
                    asha_bluetooth::recovery_timeline::TimelineEvent::RecoveryVerification,
                    mac,
                    Some(&format!(
                        "{:x}/{}",
                        identity.hi_sync_id,
                        identity.side.name()
                    )),
                    self.observation_hub.generation(),
                    None,
                    None,
                    asha_bluetooth::recovery_timeline::TimelineSource::App,
                    "shadow: DeviceReady identity verified via GATT",
                );
                // Stage B: connection parameters at DeviceReady
                // (log-only). The kernel's New Connection
                // Parameter event (mgmt) is the observed source;
                // the hub records it when the observer runs.
                // The hardware-volume bridge's reconnect path: a
                // (re)connected device re-applies its requested
                // volume byte under the NEW connection generation
                // (a no-op when the bridge is not running).
                #[cfg(feature = "pipewire")]
                self.hw_volume_on_reconnect(mac);
                #[cfg(feature = "pipewire")]
                self.hw_volume_ensure();
                // The per-output volume strategy feed: a
                // GATT-verified ASHA identity means the output's
                // hardware volume is USABLE (the ASHA byte scale).
                // The sink the device's audio routes into is the
                // ASHA sink surface (the direct topology's
                // `asha_<hisync>` node); the combined topology's
                // branches target it, so the note keys on it.
                self.note_output_capability_asha(identity.hi_sync_id);
            }
            // A rotated transport address first verified at
            // DeviceReady (no prior advert classification): let the
            // coordinator adopt it by its verified identity (the
            // persisted canonical MAC selection is matched through
            // the known-aid identity's transport-address history).
            if verified_identity.is_some() {
                let alias = self
                    .manager
                    .lock_recover()
                    .as_ref()
                    .and_then(|m| m.device(mac))
                    .map(|d| d.alias)
                    .unwrap_or_default();
                if self
                    .coordinator
                    .adopt_verified_device(mac, &alias, false)
                    .is_some()
                {
                    // A newly adopted rotated address still goes through
                    // the coordinator's normal readiness dispatch path
                    // (connect/adopt the configured role).
                    let decisions = self.coordinator.on_event(&ManagerEvent::DeviceReady {
                        mac: mac.clone(),
                        path: String::new(),
                    });
                    for decision in decisions {
                        self.apply_coordinator_decision(decision);
                    }
                }
            }
        }
        if let ManagerEvent::DeviceAdded {
            mac,
            connected,
            rssi,
            ..
        } = event
        {
            // Stage A presence wake-up: a tracked-but-disconnected
            // device seen again (RSSI != 0) pokes its reconnect
            // worker — an aid returning from a drawer/charger wakes
            // the sleeping backoff at once. The worker's own per-MAC
            // rate limit absorbs the RSSI property-update storm (a
            // DeviceAdded fires per property change); RSSI 0 means
            // "not observed" and is not presence. Only tracked
            // devices (an active or dormant recovery) are poked —
            // this never CREATES a worker.
            //
            // Discovery-lifecycle honesty: BlueZ only emits these
            // updates while a discovery session is RUNNING. The
            // manager owns discovery (its discovery-session machine
            // stays up while devices are tracked); when no session
            // runs, no presence events exist and this path is
            // inert — dormancy then simply persists until an
            // explicit start() (the previous behavior).
            if !connected && *rssi != 0 {
                if let Some(engine) = self.secondary_reconnect.lock_recover().as_ref() {
                    if engine.tracked(mac) {
                        let verdict = engine.poke(mac);
                        tracing::debug!(
                            "[RECONN] presence {mac} (rssi {rssi}): poke -> {verdict:?}"
                        );
                    }
                }
            }
            self.event_bus
                .publish(&asha_core::events::Event::DeviceTelemetry { mac: mac.clone() });
        }
        self.publish_device_event(event);
        if setup_changed {
            self.event_bus
                .publish(&asha_core::events::Event::DeviceTelemetry { mac: String::new() });
        }
        //: device-set changes poke the connection-health
        // Monitor so its pacing re-evaluates at once — a registration
        // While it idles wakes the loop instead of sleeping out the
        // Idle window. The sampling semantics are otherwise
        // Unchanged (MONITOR.ENABLED still gates whether it runs).
        if matches!(
            event,
            ManagerEvent::DeviceAdded { .. } | ManagerEvent::DeviceRemoved { .. }
        ) {
            if let Some(monitor) = self.connection_health.lock_recover().as_ref() {
                monitor.poke();
            }
        }
    }

    pub(super) fn apply_coordinator_decision(&self, decision: Decision) {
        if let Decision::Disconnected { mac, .. } = &decision {
            self.observation_hub.timeline().record(
                asha_bluetooth::recovery_timeline::TimelineEvent::DeviceLost,
                mac,
                None,
                self.observation_hub.generation(),
                None,
                None,
                asha_bluetooth::recovery_timeline::TimelineSource::Coordinator,
                "coordinator reported the device disconnected",
            );
        }
        self.log_decision(&decision);
        match decision {
            Decision::RestartRequested { .. } => self.runtime.request_restart(),
            Decision::ShutdownRequested { .. } => {
                self.runtime.shutdown_event.set();
            }
            _ => {}
        }
    }

    pub(super) fn publish_device_event(&self, event: &ManagerEvent) {
        use asha_core::events::Event;
        let lookup = |mac: &str| {
            self.coordinator
                .devices()
                .into_iter()
                .find(|d| d.mac == mac)
        };
        match event {
            ManagerEvent::DeviceReady { mac, .. } => {
                if lookup(mac).is_some_and(|d| d.connected) {
                    self.event_bus
                        .publish(&Event::DeviceConnected { mac: mac.clone() });
                }
            }
            ManagerEvent::DeviceDisconnected { mac } => {
                let (device_name, dtype) = lookup(mac)
                    .map(|d| {
                        (
                            d.name,
                            match d.kind {
                                crate::coordinator::DeviceKind::Primary => "primary",
                                crate::coordinator::DeviceKind::Secondary => "secondary",
                            }
                            .to_owned(),
                        )
                    })
                    .unwrap_or_default();
                self.event_bus.publish(&Event::DeviceDisconnected {
                    mac: mac.clone(),
                    device_name,
                    dtype,
                });
            }
            ManagerEvent::Reconnected { mac } => {
                self.event_bus
                    .publish(&Event::DeviceReconnected { mac: mac.clone() });
            }
            _ => {}
        }
    }

    pub(super) fn handle_sink_line(self: &Arc<Self>, line: &SinkLine) {
        if let SinkLine::RingOccupancy { line } = line {
            let ring_regex = self.ring_regex.get_or_init(|| {
                crate::ring::compile_ring_regex(&self.config.resolver, |m| self.logger.warn(m))
            });
            if let Some(stats) = crate::ring::parse_ring_line(ring_regex, line) {
                // The EVENT-DRIVEN streaming RSSI feed (v2): the
                // sink's per-second line carries what each EAR
                // reported (`Rssi: <l>, <r>`, parsed into
                // stats.rssi_l/r). Route the observation into the
                // per-device telemetry by the resolved ASHA side and
                // publish DeviceTelemetry — the GUI's existing
                // subscription refreshes the Rssi labels IN PLACE.
                // Absent tail (None) or the sink's `0, 0` "no side
                // reported" marker publishes nothing new (0 stores
                // as None — never a fabricated value).
                if stats.rssi_l.is_some() || stats.rssi_r.is_some() {
                    let mut feeds: Vec<String> = Vec::new();
                    {
                        let mut lifecycle = self.device_lifecycle.lock_recover();
                        for (side, mac) in lifecycle.macs_by_side() {
                            let rssi = match side {
                                Side::Left => stats.rssi_l,
                                Side::Right => stats.rssi_r,
                            };
                            if let Some(rssi) = rssi {
                                lifecycle.observe_stream_rssi(&mac, rssi);
                                feeds.push(mac);
                            }
                        }
                    }
                    for mac in feeds {
                        self.event_bus
                            .publish(&asha_core::events::Event::DeviceTelemetry { mac });
                    }
                }
                let (lat1, lat2) = self.runtime.get_latencies();
                let pl = self.packet_loss.lock_recover();
                if pl.feed(&stats) {
                    let (n1, n2) = pl.compute_new(lat1, lat2);
                    if (n1, n2) != (lat1, lat2) {
                        self.runtime.set_latencies(n1, n2);
                        if self.combiner_runtime_enabled() {
                            if let Err(reject) = self.combiner.lock_recover().set_latencies(
                                n1,
                                n2,
                                self.make_backend().as_mut(),
                            ) {
                                self.logger
                                    .warn(&format!("Latency adjustment rejected: {reject:?}"));
                            }
                        }
                        self.logger
                            .info(&format!("Packet loss: latencies adjusted to {n1}/{n2}"));
                        let _ =
                            self.saver
                                .lock_recover()
                                .save(&Logger::new("AUDIO"), n1, n2, false);
                    }
                    if pl.should_reconnect_on_loss() {
                        self.runtime.request_restart();
                    }
                }
            }
            return;
        }
        if let SinkLine::StreamState { state } = line {
            if state.as_str() == "STREAMING" {
                if let Some(mac) = self
                    .coordinator
                    .devices()
                    .into_iter()
                    .find(|d| d.kind == crate::coordinator::DeviceKind::Primary && d.connected)
                    .map(|d| d.mac)
                {
                    self.observation_hub.timeline().record(
                        asha_bluetooth::recovery_timeline::TimelineEvent::StreamResumed,
                        &mac,
                        None,
                        self.observation_hub.generation(),
                        None,
                        None,
                        asha_bluetooth::recovery_timeline::TimelineSource::Sink,
                        "sink stream state STREAMING",
                    );
                }
            }
            // (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION):
            // A genuine PAUSED -> STREAMING report of this sink
            // Process may schedule a restart of the sink PROCESS
            // Through the existing AshaMonitor restart path — the
            // Bluetooth connection and the hearing aids are never
            // Touched. The resume right after the FIRST PAUSED
            // Report of a process generation never triggers (every
            // Replacement process gets its own free first).
            {
                let restart_on_transition = self
                    .config
                    .resolver
                    .get(
                        "ASHA.RESTART_SINK_ON_STREAMING_TRANSITION",
                        asha_config::TypeHint::Bool,
                        None,
                        None,
                        None,
                    )
                    .as_bool()
                    .unwrap_or(false);
                let min_pause_s = self
                    .config
                    .resolver
                    .get(
                        "ASHA.RESTART_SINK_MIN_PAUSE_SECONDS",
                        asha_config::TypeHint::Float,
                        None,
                        None,
                        None,
                    )
                    .as_f64()
                    .unwrap_or(30.0)
                    .max(0.0);
                // Always observe, so the pause clock stays right even
                // While the feature is off.
                let verdict = self.sink_stream_transitions.lock_recover().observe(
                    state,
                    std::time::Instant::now(),
                    min_pause_s,
                );
                if restart_on_transition {
                    use crate::sink_restart::Verdict;
                    match verdict {
                        Verdict::Restart => {
                            if SIG_SHUTDOWN.load(Ordering::SeqCst) {
                                self.logger.debug(
                                    "[SINK-RESTART] new=STREAMING suppressed: application \
                                     shutdown has begun",
                                );
                            } else if self.runtime.restart_requested() {
                                self.logger.debug(
                                    "[SINK-RESTART] new=STREAMING ignored: restart already \
                                     in progress",
                                );
                            } else if !self.sink.is_running() {
                                self.logger.debug(
                                    "[SINK-RESTART] new=STREAMING suppressed: ASHA \
                                     subprocess not running",
                                );
                            } else {
                                self.logger.info(
                                    "[ASHA] genuine PAUSED -> STREAMING transition; \
                                     ASHA.RESTART_SINK_ON_STREAMING_TRANSITION: scheduling \
                                     a sink process restart (the Bluetooth connection is \
                                     untouched)",
                                );
                                self.sink.kill_current_session();
                                self.event_bus
                                    .publish(&asha_core::events::Event::AshaRestart);
                            }
                        }
                        Verdict::TooShort { paused_for_s } => self.logger.debug(&format!(
                            "[SINK-RESTART] new=STREAMING ignored: pause lasted {paused_for_s:.1}s \
                             (< ASHA.RESTART_SINK_MIN_PAUSE_SECONDS {min_pause_s:.1}s)"
                        )),
                        Verdict::NoPauseStamp => self.logger.debug(
                            "[SINK-RESTART] new=STREAMING ignored: no PAUSED timestamp \
                             (transition without a recorded pause start)",
                        ),
                        Verdict::StartupResume => self.logger.debug(
                            "[SINK-RESTART] new=STREAMING ignored: startup resume after \
                             the first PAUSED of this sink process",
                        ),
                        Verdict::NotATransition => {}
                    }
                }
            }
            let engine = self.stream_control.lock_recover().clone();
            if let Some(engine) = engine {
                engine.on_stream_state(state);
            }
            return;
        }
        for decision in self.coordinator.on_sink_line(line) {
            self.log_decision(&decision);
            if let Decision::ShutdownRequested { .. } = decision {
                self.runtime.shutdown_event.set();
            }
        }
    }

    pub(super) fn handle_sink_death(self: &Arc<Self>) {
        if self.runtime.restart_requested() || SIG_SHUTDOWN.load(Ordering::SeqCst) {
            return;
        }
        if self.coordinator.sink_needed() {
            // The main loop's recovery poll restarts it (bounded, the
            // Python AshaDied path with reconnect semantics).
            self.logger
                .warn("ASHA process died; recovery poll will restart it");
        } else {
            // The directive: a dead sink NEVER takes the
            // Manager down. No primary is connected right now — the
            // Sink was serving nothing — but the manager stays on the
            // Bus: when a primary reconnects, `sink_needed` flips
            // And the recovery poll spawns a fresh sink (whose setup
            // Then runs against the live link). Exiting here was the
            // Observed field failure: one refused pairing cascaded
            // Sink-exit -> manager-exit -> the whole service down
            // Until a human restarted it.
            self.logger.warn(
                "ASHA process died with no connected primary; staying up (the recovery \
                 poll restarts the sink when a primary connects)",
            );
        }
    }

    pub(super) fn log_decision(&self, decision: &Decision) {
        match decision {
            Decision::ConnectAttempted { mac, name } => {
                self.logger.info(&format!("Connecting {name} ({mac})"))
            }
            Decision::Connected { name, kind, .. } => {
                self.logger.info(&format!("{name} connected ({kind:?})"))
            }
            Decision::Disconnected { name, .. } => {
                self.logger.warn(&format!("{name} disconnected"))
            }
            Decision::CombinerStart => self.logger.info("Audio combiner started"),
            Decision::CombinerStop => self.logger.info("Audio combiner stopped"),
            Decision::SinkStop => self.logger.info("ASHA sink stopped"),
            Decision::NoOp { reason } => self.logger.debug(reason),
            _ => {}
        }
    }
}
