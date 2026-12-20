// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Subsystem wiring methods for [`super::Application`].
//!
//! Stream control, secondary reconnection, connection health and removal
//! policy wiring live together here, separate from bootstrap and the main
//! application loop.

use super::*;

impl Application {
    /// Wire the forwarding gate + the stream-control engine. The
    /// Engine's GATT writes and its connected-device view go through
    /// The ONE manager and the coordinator's authoritative state — no
    /// Second Bluetooth or audio manager is created.
    pub(super) fn wire_stream_control(self: &Arc<Self>) {
        use crate::app::stream_control::{
            AshaWriter, ConnectedDevices, StreamControlEngine, StreamControlSettings,
            WriteResult as EngineWrite,
        };
        let gate_settings =
            crate::app::forwarding::ForwardingHoldSettings::from_resolver(&self.config.resolver);
        let control_settings = StreamControlSettings::from_resolver(&self.config.resolver);
        if !gate_settings.enabled && !control_settings.enabled {
            return;
        }
        let gate = if gate_settings.enabled {
            Some(Arc::new(crate::app::forwarding::ForwardingGate::new(
                gate_settings,
                Logger::new("FORWARDING-HOLD"),
            )))
        } else {
            None
        };

        // The write adapter: the manager's own AudioControlPoint
        // Write path, mapped onto the engine's outcome vocabulary.
        struct AppWriter {
            app: std::sync::Weak<Application>,
            control_uuid: String,
            other_state: String,
        }
        impl AshaWriter for AppWriter {
            fn write_asha(&self, mac: &str, payload: &[u8], timeout: f64) -> EngineWrite {
                let Some(app) = self.app.upgrade() else {
                    return EngineWrite::Failed("application gone".into());
                };
                let Some(manager) = app.manager() else {
                    return EngineWrite::Failed("no Bluetooth manager".into());
                };
                match manager.write_characteristic(
                    mac,
                    &self.control_uuid,
                    payload,
                    false,
                    Some(timeout),
                ) {
                    asha_bluetooth::gatt::WriteResult::Confirmed => EngineWrite::Confirmed,
                    asha_bluetooth::gatt::WriteResult::Uncertain(m) => EngineWrite::Uncertain(m),
                    asha_bluetooth::gatt::WriteResult::Failed(m) => EngineWrite::Failed(m),
                    asha_bluetooth::gatt::WriteResult::NotAvailable(m) => EngineWrite::Failed(m),
                }
            }
            fn other_state_for(&self, mac: &str) -> u8 {
                // `_other_state`: 'connected' → 1, 'not_connected' → 0,
                // 'auto' → 1 when at least one OTHER device is currently
                // Connected (case-insensitive MAC compare, like the
                // Python manager's list_connected view).
                let Some(app) = self.app.upgrade() else {
                    return 0;
                };
                let others = app
                    .coordinator
                    .connected_devices()
                    .iter()
                    .filter(|(m, _)| m.to_lowercase() != mac.to_lowercase())
                    .count();
                crate::app::stream_control::derive_other_state(&self.other_state, others)
            }
        }
        struct AppDevices {
            app: std::sync::Weak<Application>,
        }
        impl ConnectedDevices for AppDevices {
            fn list_connected(&self) -> Vec<(String, String)> {
                self.app
                    .upgrade()
                    .map(|app| app.coordinator.connected_devices())
                    .unwrap_or_default()
            }
            fn is_connected(&self, mac: &str) -> bool {
                self.app
                    .upgrade()
                    .is_some_and(|app| app.coordinator.is_device_connected(mac))
            }
        }
        let control_uuid = self
            .config
            .resolver
            .get(
                "ASHA_CONTROL.CONTROL_ID",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("f0d4de7e-4a88-476c-9d9f-1937b0996cc0")
            .to_string();
        let writer = Arc::new(AppWriter {
            app: Arc::downgrade(self),
            control_uuid,
            other_state: control_settings.other_state.clone(),
        });
        let devices = Arc::new(AppDevices {
            app: Arc::downgrade(self),
        });
        let engine = StreamControlEngine::new(
            control_settings,
            &self.config.resolver,
            gate.clone(),
            writer,
            devices,
            Logger::new("ASHA-CONTROL"),
        );
        engine.set_routing_barrier(Some(Arc::clone(&self.dual_barrier)));
        *self.stream_control.lock_recover() = Some(engine);
        *self.gate.lock_recover() = gate;
    }

    /// Wire the secondary reconnection engine (`manager.py:889-894`,
    ///): the coordinator dispatches lost secondaries
    /// (RECONN.SECONDARY_ENABLED); the workers reconnect through the
    /// ONE bluetooth manager and share its pair-before-connect gate.
    pub(super) fn wire_secondary_reconnect(self: &Arc<Self>) {
        use asha_bluetooth::reconnect::{
            ReconnectBackoff, ReconnectTransport, SecondaryReconnectionManager,
        };
        use asha_core::events::Event;
        let r = &self.config.resolver;
        let getf = |k: &str, d: f64| {
            r.get(k, asha_config::TypeHint::Float, None, None, None)
                .as_f64()
                .unwrap_or(d)
        };
        let geti = |k: &str, d: i64| {
            r.get(k, asha_config::TypeHint::Int, None, None, None)
                .as_i64()
                .unwrap_or(d)
        };
        let backoff = ReconnectBackoff {
            mode: r
                .get(
                    "RECONN.SECONDARY_MODE",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("incremental")
                .to_string(),
            initial_delay_s: getf("RECONN.SECONDARY_INITIAL_DELAY", 5.0),
            max_delay_s: getf("RECONN.SECONDARY_MAX_DELAY", 60.0),
            max_attempts: geti("RECONN.SECONDARY_MAX_ATTEMPTS", 10).max(0) as u32,
            backoff_multiplier: getf("RECONN.SECONDARY_BACKOFF_MULTIPLIER", 1.5),
            retry_attempts: geti("RECONN.SECONDARY_RETRY_ATTEMPTS", 2).max(0) as u32,
            retry_delay_s: getf("APP.RETRY_DELAY", 1.0),
            // RECONN.IMMEDIATE_FIRST (default true): the worker's
            // first attempt runs the moment the disconnect lands —
            // the 0x48-class reconnect the field runs need.
            immediate_first: r
                .get(
                    "RECONN.IMMEDIATE_FIRST",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
            // r17: the free-lane bounds (the r16 constants are the
            // registered defaults; `<= 0` sentinels = unbounded).
            adapter_off_budget_s: getf("RECONN.ADAPTER_OFF_BUDGET_S", 600.0),
            in_progress_free_retries: geti("RECONN.IN_PROGRESS_FREE_RETRIES", 3).clamp(0, 1000)
                as u32,
            wait_safety_slice_s: getf("RECONN.WAIT_SAFETY_SLICE_S", 30.0),
        };
        struct AppReconnectTransport {
            app: std::sync::Weak<Application>,
        }
        impl AppReconnectTransport {
            fn record_connect_failure(app: &Application, mac: &str, text: &str) {
                // The full D-Bus error text (the Display of a
                // MethodError carries name + message), preserved
                // verbatim alongside the classification; the
                // classifier matches on both markers and plain text.
                let (name, msg) = (text, text);
                let evidence = app.observation_hub.evidence_for(mac);
                let failure = asha_bluetooth::auth_failure_classifier::classify_with_evidence(
                    name,
                    msg,
                    mac,
                    app.observation_hub.generation(),
                    &evidence,
                );
                tracing::info!(
                    "[RECONN] connect to {mac} refused: {name}: {msg} \
                     (classified {:?}; evidence {} piece(s))",
                    failure,
                    evidence.len()
                );
                // Stage E: the bond-recovery actor decides on the
                // classified failure (default ON; None only under
                // RECONN.BOND_RECOVERY_ENABLED=false). When it is
                // disabled and the failure smells like a lost key
                // (an AuthenticationTimeout that repeats on every
                // reconnect of a BONDED device is a hearing aid that
                // forgot this host — a battery change, a reset, a
                // cleared pairing table), say so in the log instead
                // of failing silently: the auto-authorize agent
                // cannot repair a broken bond, it only approves NEW
                // Just Works pairings.
                let recovery_disabled = app.bond_recovery.lock_recover().is_none()
                    && matches!(
                        failure.failure_class(),
                        asha_bluetooth::pairing_diagnostics::FailureClass::AuthFailure
                            | asha_bluetooth::pairing_diagnostics::FailureClass::MissingKey
                            | asha_bluetooth::pairing_diagnostics::FailureClass::Unknown
                    );
                if recovery_disabled {
                    tracing::warn!(
                        "[RECONN] {mac}: authentication failures keep this bond; if the \
                         device was reset or re-batteried (it will NEVER reconnect until the \
                         stale bond is removed), enable RECONN.BOND_RECOVERY_ENABLED to \
                         auto-repair from confirmed missing-key evidence, or remove the \
                         device in the GUI and pair again"
                    );
                }
                if let Some(policy) = app.bond_recovery.lock_recover().as_ref() {
                    let action = policy.on_connect_failure(
                        mac,
                        name,
                        msg,
                        app.observation_hub.generation(),
                        &evidence,
                    );
                    tracing::info!(
                        "[BOND-RECOVERY] {mac}: {action:?} (fail-closed: only \
                         confirmed missing-key evidence may ever remove a bond)"
                    );
                }
            }
        }
        impl ReconnectTransport for AppReconnectTransport {
            fn try_connect(&self, mac: &str) -> bool {
                matches!(
                    self.try_connect_outcome(mac),
                    asha_bluetooth::reconnect::ConnectAttempt::Connected
                )
            }
            fn try_connect_outcome(&self, mac: &str) -> asha_bluetooth::reconnect::ConnectAttempt {
                use asha_bluetooth::reconnect::ConnectAttempt;
                let Some(app) = self.app.upgrade() else {
                    return ConnectAttempt::Failed(
                        asha_bluetooth::connect_failure::ConnectFailureKind::Refused,
                    );
                };
                let Some(manager) = app.manager() else {
                    return ConnectAttempt::Failed(
                        asha_bluetooth::connect_failure::ConnectFailureKind::Refused,
                    );
                };
                match manager.connect_device_classified(mac) {
                    Ok(()) => ConnectAttempt::Connected,
                    Err(failure) => {
                        Self::record_connect_failure(&app, mac, &failure.detail);
                        ConnectAttempt::Failed(failure.kind)
                    }
                }
            }
            fn try_connect_outcome_cancellable(
                &self,
                mac: &str,
                stop: &dyn Fn() -> bool,
            ) -> asha_bluetooth::reconnect::ConnectAttempt {
                use asha_bluetooth::reconnect::ConnectAttempt;
                let Some(app) = self.app.upgrade() else {
                    return ConnectAttempt::Failed(
                        asha_bluetooth::connect_failure::ConnectFailureKind::Refused,
                    );
                };
                let Some(manager) = app.manager() else {
                    return ConnectAttempt::Failed(
                        asha_bluetooth::connect_failure::ConnectFailureKind::Refused,
                    );
                };
                match manager.connect_device_classified_cancellable(mac, stop) {
                    Ok(()) => ConnectAttempt::Connected,
                    Err(failure) => {
                        Self::record_connect_failure(&app, mac, &failure.detail);
                        ConnectAttempt::Failed(failure.kind)
                    }
                }
            }
            fn wait_adapter_powered(&self, timeout_s: f64, stop: &dyn Fn() -> bool) -> bool {
                self.app
                    .upgrade()
                    .and_then(|app| app.manager())
                    .is_some_and(|m| m.wait_adapter_powered(timeout_s, stop))
            }
            fn adapter_power(&self) -> Option<Arc<asha_bluetooth::adapter_power::AdapterPower>> {
                self.app
                    .upgrade()
                    .and_then(|app| app.manager())
                    .map(|m| m.adapter_power())
            }
            fn device_present(&self, mac: &str) -> bool {
                // While the adapter is not READY, a missing device
                // object may be adapter-induced (BlueZ tears devices
                // down on power-off): keep suspended workers and their
                // retry history instead of ending them.
                let Some(app) = self.app.upgrade() else {
                    return false;
                };
                let Some(manager) = app.manager() else {
                    return false;
                };
                if !manager.adapter_ready() {
                    return true;
                }
                manager
                    .devices()
                    .iter()
                    .any(|d| d.mac.eq_ignore_ascii_case(mac))
            }
            fn find_current_address(&self, mac: &str) -> (String, bool) {
                // Stage C: the known-aid fallback — a tracked MAC that
                // rotated maps to the aid's last-seen (GATT-verified)
                // address; an unknown MAC keeps the stored-address
                // behavior. The manager's own R5 re-find (scan
                // observation, advert) ran first and stays
                // authoritative when it finds the device.
                let Some(app) = self.app.upgrade() else {
                    return (mac.to_owned(), false);
                };
                app.known_aids_resolver.find_current_address(mac)
            }
        }
        let Some(manager) = self.manager() else {
            return;
        };
        let engine = SecondaryReconnectionManager::new(
            Arc::new(AppReconnectTransport {
                app: Arc::downgrade(self),
            }),
            Arc::clone(manager.pair_gate()),
            backoff,
        );
        // Stage A: the presence-driven knobs
        // (RECONN.PRESENCE_POKE_MIN_INTERVAL default 3 s —
        // RECONN.PERSISTENT_RECOVERY default true). Registered in the
        // registry by Stage F; resolver defaults keep behavior when
        // absent.
        let poke_interval = getf("RECONN.PRESENCE_POKE_MIN_INTERVAL", 3.0);
        let persistent = r
            .get(
                "RECONN.PERSISTENT_RECOVERY",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(true);
        engine.configure_presence(poke_interval, persistent);
        let timeline_weak = Arc::downgrade(self);
        engine.set_timeline_callback(move |event, mac, attempt, delay_s, source, note| {
            if let Some(app) = timeline_weak.upgrade() {
                app.observation_hub.timeline().record(
                    event,
                    mac,
                    None,
                    app.observation_hub.generation(),
                    attempt,
                    delay_s,
                    source,
                    note,
                );
            }
        });
        let weak = Arc::downgrade(self);
        engine.set_reconnected_callback(move |mac| {
            if let Some(app) = weak.upgrade() {
                // Stage B shadow verification: the worker reported
                // success; the FULL session evidence (identity, side,
                // fresh GATT, characteristics, CoC) is assembled when
                // DeviceReady arrives — the timeline links the two.
                // Shadow mode: the verdict is RECORDED, never enforced.
                app.observation_hub.timeline().record(
                    asha_bluetooth::recovery_timeline::TimelineEvent::DeviceReady,
                    mac,
                    None,
                    app.observation_hub.generation(),
                    None,
                    None,
                    asha_bluetooth::recovery_timeline::TimelineSource::App,
                    "reconnect worker success (shadow verification follows at DeviceReady)",
                );
                app.event_bus.publish(&Event::DeviceReconnected {
                    mac: mac.to_string(),
                });
            }
        });
        // Stage E: the bond-recovery actor. Default ON (the
        // AuthenticationTimeout user report: a hearing aid that lost
        // its key — battery change, reset, cleared pairing table —
        // fails EVERY reconnect with br-connection-authentication-
        // failed / AuthenticationTimeout until the stale bond is
        // removed and the device re-paired; the auto-authorize agent
        // CANNOT fix a broken bond, it only approves NEW Just Works
        // pairings). The actor still acts ONLY on the MissingKey
        // class — evidence-backed markers ("PIN or Key Missing")
        // verified against the mgmt observer — so a mere timeout or
        // an auth refusal without proof never deletes a bond
        // (fail-closed posture unchanged).
        if r.get(
            "RECONN.BOND_RECOVERY_ENABLED",
            asha_config::TypeHint::Bool,
            None,
            None,
            None,
        )
        .as_bool()
        .unwrap_or(true)
        {
            struct ManagerBondBackend {
                app: std::sync::Weak<Application>,
            }
            impl asha_bluetooth::bond_recovery::BondRecoveryBackend for ManagerBondBackend {
                fn remove_bond(&self, mac: &str) -> bool {
                    // The sanctioned path: the ONE manager's
                    // remove_device (Disconnect + Adapter1.RemoveDevice
                    // → mgmt Unpair) — never a storage write.
                    self.app
                        .upgrade()
                        .and_then(|app| app.manager())
                        .is_some_and(|m| m.remove_device(mac).is_ok())
                }
                fn pair_device(&self, mac: &str) -> bool {
                    self.app
                        .upgrade()
                        .and_then(|app| app.manager())
                        .is_some_and(|m| m.pair_device(mac))
                }
            }
            let policy = Arc::new(asha_bluetooth::bond_recovery::BondRecoveryPolicy::new(
                Arc::new(ManagerBondBackend {
                    app: Arc::downgrade(self),
                }),
            ));
            tracing::info!(
                "[BOND-RECOVERY] actor enabled: confirmed missing-key failures \
                 remove the stale bond and re-pair (RECONN.BOND_RECOVERY_ENABLED, default true)"
            );
            self.logger
                .debug("[WIRING] bond recovery: ENABLED (default) — fail-closed evidence required");
            *self.bond_recovery.lock_recover() = Some(policy);
        } else {
            self.logger.debug(
                "[WIRING] bond recovery: disabled via RECONN.BOND_RECOVERY_ENABLED=false — bonds are never removed automatically",
            );
        }
        self.logger
            .debug("[WIRING] Secondary reconnect: RUST engine (asha-bluetooth, native)");
        *self.secondary_reconnect.lock_recover() = Some(engine);
    }

    /// Wire the connection-health monitor (; the Python
    /// `bluetooth/connection_monitor.py` port, `wiring.py:911-915`):
    /// The MONITOR.*-paced poll that re-verifies the coordinator's
    /// Connected view over the manager's D-Bus `Device1.Connected`
    /// Probe (the manager's `verify_connected_detail`) and reports a
    /// Confirmed loss through the SAME `ManagerEvent::DeviceDisconnected`
    /// Channel the BlueZ monitor's events flow through — the
    /// Coordinator's idempotent `on_disconnected` owns teardown,
    /// Reconnect scheduling and bus publication, so the monitor never
    /// Becomes a second recovery coordinator.
    pub(super) fn wire_connection_health(self: &Arc<Self>) {
        use crate::app::connection_health::{
            ConnectedView, ConnectionHealthMonitor, ConnectionMonitorSettings, HealthProbe,
            LossReport, ProbeOutcome,
        };
        use asha_bluetooth::manager::ManagerEvent;

        // MONITOR.ENABLED (default false): the master switch. While
        // It resolves false the subsystem is absent — no settings
        // Construction, no probe/view/report bridges, no worker
        // Thread, no timers, no periodic probes and no
        // Health-originated DeviceDisconnected events. The BlueZ
        // Signal path (its own DeviceDisconnected source) and the
        // Reconnection/recovery machinery never see this monitor.
        if !crate::app::connection_health::monitor_enabled(&self.config.resolver) {
            self.logger.info(
                "[WIRING] connection-health monitor disabled (MONITOR.ENABLED resolves false)",
            );
            return;
        }
        let settings = ConnectionMonitorSettings::from_resolver(&self.config.resolver);
        let Some(manager) = self.manager() else {
            self.logger
                .warn("[WIRING] connection-health monitor not started: no Bluetooth manager");
            return;
        };

        // The probe bridge: the manager's GATT client's authoritative
        // Device1.Connected probe (`device_connected_probe`, the
        // APP.DBUS_PROBE_TIMEOUT-bounded read). Some(true) confirms;
        // Anything else (false, object gone, unreadable) is
        // NotConfirmed — the primary Python D-Bus backend's
        // Is_connected answers False for every failed read.
        struct ManagerProbe {
            gatt: Arc<asha_bluetooth::gatt::GattClient>,
        }
        impl HealthProbe for ManagerProbe {
            fn probe(&self, mac: &str) -> ProbeOutcome {
                match self.gatt.device_connected_probe(mac) {
                    Some(true) => ProbeOutcome::Connected,
                    _ => ProbeOutcome::NotConfirmed,
                }
            }
        }

        // The connected view: the coordinator's authoritative state
        // (connected entries + the registered-device pacing counts).
        struct CoordinatorView {
            coordinator: Arc<Coordinator>,
        }
        impl ConnectedView for CoordinatorView {
            fn connected(&self) -> Vec<(String, String)> {
                self.coordinator
                    .devices()
                    .into_iter()
                    .filter(|d| d.connected)
                    .map(|d| (d.mac, d.name))
                    .collect()
            }
            fn any_registered(&self) -> bool {
                self.coordinator.primary_count() + self.coordinator.secondary_count() > 0
            }
        }

        // The loss reporter: the App's own event path (handle_event ->
        // Coordinator.on_event -> publish_device_event), exactly as
        // For a BlueZ-reported disconnect. Weak: the app owns the
        // Monitor (Arc<Application> would cycle).
        struct AppLossReport {
            app: std::sync::Weak<Application>,
        }
        impl LossReport for AppLossReport {
            fn report_loss(&self, mac: &str, name: &str) {
                if let Some(app) = self.app.upgrade() {
                    app.logger.info(&format!(
                        "[HEALTH] reporting {name} loss through the disconnect path"
                    ));
                    app.handle_event(&ManagerEvent::DeviceDisconnected {
                        mac: mac.to_string(),
                    });
                }
            }
        }

        let monitor = ConnectionHealthMonitor::new(
            settings,
            Arc::new(ManagerProbe {
                gatt: manager.gatt_handle(),
            }),
            Arc::new(CoordinatorView {
                coordinator: Arc::clone(&self.coordinator),
            }),
            Arc::new(AppLossReport {
                app: Arc::downgrade(self),
            }),
            self.logger,
        );
        if monitor.start() {
            *self.connection_health.lock_recover() = Some(monitor);
        }
    }

    /// Wire the BlueZ device-removal policies (REMOVAL.*,
    /// Removal_policy.py,.2): the backend resolves the
    /// Live manager lazily (the canonical remove path — Disconnect +
    /// Device1.Remove through the ONE manager).
    pub(super) fn wire_removal_policy(self: &Arc<Self>) {
        struct ManagerRemovalBackend {
            app: std::sync::Weak<Application>,
        }
        impl crate::app::removal_policy::RemovalBackend for ManagerRemovalBackend {
            fn remove(&self, mac: &str) -> bool {
                self.app
                    .upgrade()
                    .and_then(|app| app.manager())
                    .is_some_and(|m| m.remove_device(mac).is_ok())
            }
        }
        let _ = self
            .coordinator
            .removal
            .set(crate::app::removal_policy::RemovalPolicy::new(
                crate::app::removal_policy::RemovalSettings::from_resolver(&self.config.resolver),
                Arc::new(ManagerRemovalBackend {
                    app: Arc::downgrade(self),
                }),
                Logger::new("REMOVAL"),
            ));
        self.logger
            .debug("[WIRING] Removal policy: RUST engine (asha-app, native)");
    }
}
