// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authoritative Bluetooth runtime construction for `BluetoothManager::start`.

use super::*;

impl BluetoothManager {
    /// Build and start the authoritative Bluetooth runtime on one
    /// Connection. Registrations that fail are logged and skipped
    /// (the manager stays up, matching the Python manager's
    /// Resilience); a total connection failure is an error.
    pub fn start(settings: ManagerSettings) -> zbus::Result<Arc<Self>> {
        tracing::debug!("[BT-STARTUP] Initializing Bluetooth manager");
        let (tx, rx) = std::sync::mpsc::channel::<ManagerMsg>();

        // One connection, owned by one runtime kept alive by the
        // Manager for its whole life. No other component builds its
        // Own connection.
        // A multi-thread runtime (one worker): the connection's
        // Executor tasks must keep running between blocking calls —
        // A current-thread runtime would park after block_on returns
        // And starve the socket reader.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| zbus::Error::Failure(format!("manager runtime: {e}")))?;
        let async_conn = {
            tracing::info!(
                "[BT-STARTUP] Connecting to {} D-Bus",
                if settings.bus_address.is_some() {
                    "the configured"
                } else if settings.system_bus {
                    "the system"
                } else {
                    "the session"
                }
            );
            let builder = match settings.bus_address.as_deref() {
                Some(addr) => zbus::connection::Builder::address(addr)?,
                None if settings.system_bus => zbus::connection::Builder::system()?,
                None => zbus::connection::Builder::session()?,
            };
            // Serving at least one interface at build time makes zbus
            // Start the object-server dispatch task AND wait until it
            // Has subscribed to incoming method calls, before the
            // Socket reader runs. Without it the task starts lazily on
            // The first `object_server.at(..)`, and a call BlueZ
            // Makes straight after a registration (Agent1 probes,
            // GetManagedObjects on the GATT application) can be
            // Broadcast before the task subscribes and is then lost —
            // The registering call never returns. A standard
            // ObjectManager at our own root is the harmless anchor.
            let builder = builder.serve_at(OBJECT_SERVER_ANCHOR_PATH, zbus::fdo::ObjectManager)?;
            let built = runtime.block_on(builder.build())?;
            tracing::info!("[BT-STARTUP] D-Bus connection established");
            built
        };
        let blocking = zbus::blocking::Connection::from(async_conn.clone());

        let resolver = Resolver::new(blocking.clone(), async_conn.clone(), settings.dbus.clone());
        // r15 / PHASE78 §13: ONE device-state latch shared by the
        // GATT client's ServicesResolved wait and the monitor's
        // Connected re-check — the monitor's live signal loop is the
        // only producer, so both waiters wake from the same events.
        let device_watch = Arc::new(crate::gatt::DeviceWatch::new());
        let gatt = GattClient::with_device_watch(
            blocking.clone(),
            async_conn.clone(),
            Arc::clone(&resolver),
            settings.dbus.clone(),
            Arc::clone(&device_watch),
        );
        let pair_gate = PairBeforeConnectGate::new(
            settings.pair_gate.clone(),
            &settings.dbus,
            blocking.clone(),
            Arc::clone(&resolver),
        );
        let discovery = DiscoverySession::new(
            Arc::new(AdapterDiscovery::with_settings(
                blocking.clone(),
                settings.dbus.clone(),
            )),
            settings.in_progress_markers.clone(),
        );
        let monitor = Monitor::with_device_watch(
            blocking.clone(),
            async_conn.clone(),
            Arc::clone(&resolver),
            settings.dbus.clone(),
            settings.monitor.clone(),
            Arc::clone(&pair_gate),
            device_watch,
        );
        let reconnect = SecondaryReconnectionManager::new(
            Arc::new(ManagerReconnectTransport {
                monitor: Arc::clone(&monitor),
            }),
            Arc::clone(&pair_gate),
            settings.backoff.clone(),
        );

        // The monitor's events feed the manager's event thread.
        {
            let tx = tx.clone();
            monitor.set_event_callback(move |e| {
                let _ = tx.send(ManagerMsg::Monitor(e));
            });
        }

        // The registrations (built BEFORE the manager struct so the
        // Struct is created fully initialized; each failure is logged
        // And skipped).
        let mut agent = None;
        if settings.agent.enabled {
            tracing::info!(
                "[DBUS-AGENT] Agent registration started (path={}, capability={})",
                settings.agent.path,
                settings.agent.capability
            );
            // The pairing policy : with auto-authorize on
            // (the default) the agent APPROVES the Just Works
            // Confirmation for devices the monitor tracks — a
            // Headless manager canceling its own aid's pairing is
            // What wedged the 0x48-era links — and refuses everyone
            // Else. With it off, no policy is installed: the
            // Original's every-request-cancels posture.
            let policy: Option<Arc<dyn crate::agent::AgentPolicy>> =
                if settings.agent.auto_authorize {
                    let monitor = Arc::clone(&monitor);
                    Some(Arc::new(
                        crate::agent::TrackedDeviceAuthorizationPolicy::new(Arc::new(
                            move |device: &str| monitor.knows_device(device),
                        )),
                    ))
                } else {
                    None
                };
            let (agent_obj, _released) = Agent::new(policy);
            match AgentRegistration::register_with_timeout(crate::agent::AgentSetup {
                conn: blocking.clone(),
                async_conn: async_conn.clone(),
                agent: agent_obj,
                path: settings.agent.path,
                capability: settings.agent.capability,
                request_default: settings.agent.request_default,
                wire_timeout_s: settings.dbus.agent_wire_timeout_s,
                settings: settings.dbus.clone(),
            }) {
                Ok(reg) => {
                    tracing::debug!("[DBUS-AGENT] Agent registration successful");
                    agent = Some(reg)
                }
                Err(e) => tracing::warn!(
                    "[DBUS-AGENT] Agent registration failed (operation=RegisterAgent, error={e}); \
                     pairing will fall back to the BlueZ default agent"
                ),
            }
        }
        let mut advertisement = None;
        if let Some(profile) = settings.advertisement.clone() {
            match AdvertisementRegistration::register_with_settings(
                blocking.clone(),
                async_conn.clone(),
                profile,
                0,
                settings.dbus.clone(),
            ) {
                Ok(reg) => advertisement = Some(reg),
                Err(e) => tracing::warn!("[MANAGER] advertisement registration failed: {e}"),
            }
        }
        let mut gatt_profile = None;
        if settings.gatt_profile {
            match GattProfileRegistration::register_with_settings(
                blocking.clone(),
                async_conn.clone(),
                settings.dbus.clone(),
            ) {
                Ok(reg) => gatt_profile = Some(reg),
                Err(e) => tracing::warn!("[MANAGER] GattProfile registration failed: {e}"),
            }
        }
        let mut adv_monitor = None;
        if settings.advertisement_monitor.enabled {
            let monitor_obj = AdvertisementMonitor::new(
                settings.advertisement_monitor.rssi_low,
                settings.advertisement_monitor.rssi_high,
                Vec::new(),
            );
            {
                let tx = tx.clone();
                monitor_obj.set_notification_callback(move |n| {
                    // The advertisement monitor's found/lost
                    // Notifications are forwarded; Release/Activate are
                    // Internal lifecycle markers.
                    match n {
                        MonitorNotification::DeviceFound { path } => {
                            let _ =
                                tx.send(ManagerMsg::AdvMonitor(MonitorNotification::DeviceFound {
                                    path,
                                }));
                        }
                        MonitorNotification::DeviceLost { path } => {
                            let _ =
                                tx.send(ManagerMsg::AdvMonitor(MonitorNotification::DeviceLost {
                                    path,
                                }));
                        }
                        _ => {}
                    }
                });
            }
            match AdvertisementMonitorRegistration::register(
                blocking.clone(),
                async_conn.clone(),
                monitor_obj,
                ADVERTISEMENT_MONITOR_PATH,
                settings.advertisement_monitor.rssi_low,
                settings.advertisement_monitor.rssi_high,
                settings.dbus.clone(),
            ) {
                Ok(reg) => adv_monitor = Some(reg),
                Err(e) => {
                    // Stock bluetoothd ships AdvertisementMonitorManager1
                    // Only with --experimental; without it the call
                    // Answers UnknownMethod — a benign environment
                    // Condition (the monitor is an optimization the
                    // Sink can live without), not a manager fault.
                    match crate::adv_monitor::classify_registration_failure(&e) {
                        crate::adv_monitor::RegistrationFailure::InterfaceUnavailable => {
                            tracing::info!(
                                "[MANAGER] advertisement monitor not available on this BlueZ \
                                 (the AdvertisementMonitorManager1 API needs bluetoothd \
                                 --experimental); continuing without it — RSSI found/lost \
                                 gating is off, discovery and connections are unaffected"
                            )
                        }
                        crate::adv_monitor::RegistrationFailure::Other => {
                            tracing::warn!(
                                "[MANAGER] advertisement monitor registration failed: {e}"
                            )
                        }
                    }
                }
            }
        }

        let manager = Arc::new(Self {
            settings: settings.clone(),
            runtime,
            resolver,
            gatt,
            monitor,
            pair_gate,
            discovery,
            reconnect,
            agent,
            advertisement,
            gatt_profile,
            adv_monitor,
            running: AtomicBool::new(true),
            terminal_not_available: Mutex::new(std::collections::HashSet::new()),
            shutdown_done: AtomicBool::new(false),
            wanted_discovery: AtomicBool::new(settings.autostart_discovery),
            tx: tx.clone(),
            workers: Mutex::new(Vec::new()),
            events: Mutex::new(None),
            scan_wake: Arc::new((std::sync::Mutex::new(0u64), std::sync::Condvar::new())),
            last_adapter_event: Mutex::new(None),
        });

        // Reconnect completions -> the consumer. The worker-side
        // Generation guard already ran, so a completion published here
        // Is the current generation's. A WEAK reference: a strong one
        // Would form a cycle (manager -> reconnect -> closure ->
        // Manager) and leak the whole manager graph on free.
        {
            let emitter = Arc::downgrade(&manager);
            manager.reconnect.set_reconnected_callback(move |mac| {
                if let Some(m) = emitter.upgrade() {
                    m.emit(&ManagerEvent::Reconnected {
                        mac: mac.to_owned(),
                    });
                }
            });
        }

        // The event thread: reacts to monitor events with D-Bus work
        // (re-registration) and forwards everything to the consumer.
        // Runs OUTSIDE the async runtime.
        {
            let manager2 = Arc::clone(&manager);
            match std::thread::Builder::new()
                .name("asha-manager-events".into())
                .spawn(move || manager2.event_loop(rx))
            {
                Ok(handle) => manager.workers.lock_recover().push(handle),
                Err(e) => {
                    manager.shutdown();
                    return Err(zbus::Error::Failure(format!(
                        "could not spawn manager event thread: {e}"
                    )));
                }
            }
        }

        // The scanner poll thread (`SCAN.POLL_INTERVAL`).
        {
            let manager2 = Arc::clone(&manager);
            match std::thread::Builder::new()
                .name("asha-manager-poll".into())
                .spawn(move || manager2.poll_loop())
            {
                Ok(handle) => manager.workers.lock_recover().push(handle),
                Err(e) => {
                    manager.shutdown();
                    return Err(zbus::Error::Failure(format!(
                        "could not spawn manager poll thread: {e}"
                    )));
                }
            }
        }

        // Start the monitor LAST: its events flow into the running
        // Manager, and its initial enumeration publishes the current
        // Device set.
        manager.monitor.start()?;
        if let Some(err) = manager.monitor.last_enumeration_error() {
            // A BLIND monitor looks exactly like "no devices nearby"
            // Otherwise — this is the loud startup diagnostic for the
            // Daemon-layout mismatch class of failures.
            tracing::warn!(
                "[BT-STARTUP] BlueZ service present but ObjectManager enumeration FAILED \
                 (tried \"/\" and \"/org/bluez\"): {err}; the manager currently sees NO \
                 devices — it will retry on the next InterfacesAdded/PropertiesChanged \
                 signal, but if nothing appears, check where bluetoothd serves its \
                 ObjectManager"
            );
        } else {
            tracing::debug!("[BT-STARTUP] BlueZ service available (ObjectManager enumerated)");
        }

        // The Python `enable_bluetooth` preflight: BEFORE discovery
        // Starts, drive the adapter to Powered=true/PowerState=on.
        //: the wait is EVENT-driven — Adapter1
        // PropertiesChanged signals (plus name-owner and adapter
        // Add/remove events) wake the bounded wait; a slow safety
        // Re-read guards against a missed signal. The deadline is
        // `DBUS.STARTUP_TIMEOUT`; at most one Set is still issued. A
        // Failure is fatal exactly like the Python startup error —
        // Discovery and connection dispatch have NOT been started in
        // That case.
        if manager.settings.adapter_power.enabled {
            manager
                .monitor
                .ensure_adapter_powered(manager.settings.adapter_power.timeout_s)
                .map_err(|e| {
                    tracing::error!("[BT-STARTUP] Adapter power preflight failed: {e}");
                    e
                })?;
        }

        // Initial discovery acquisition (if wanted). request (not
        // Plain ensure) — it also sets the session's `wanted`, which
        // The poller's ensure ticks then honor; a ready adapter is
        // Owned before start returns.
        if manager.wanted_discovery.load(Ordering::Relaxed) {
            tracing::info!("[BT-DISCOVERY] Discovery initialization (autostart)");
            let _ = manager.discovery.request();
        }
        tracing::info!(
            "[MANAGER] started (discovery wanted: {})",
            manager.wanted_discovery.load(Ordering::Relaxed)
        );
        Ok(manager)
    }
}
