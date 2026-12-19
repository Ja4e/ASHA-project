// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Application bootstrap: configuration, lock path resolution, subsystem
//! construction and the initial wiring of an [`Application`].

use super::*;

impl Application {
    pub fn bootstrap(
        cli: &std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<Arc<Self>, BootstrapFailure> {
        let config = match load_config(cli) {
            Ok(c) => c,
            Err(ConfigError(msg)) => {
                // The no-device startup check carries its own exit
                // Code; everything else is the config-error code.
                if let Some(rest) = msg.strip_prefix("__exit__:") {
                    let (code, message) = rest.split_once(':').unwrap_or(("0", rest));
                    return Err(BootstrapFailure::Config(
                        code.parse().unwrap_or(0),
                        message.to_string(),
                    ));
                }
                let code = crate::config::config_exit_code(cli);
                return Err(BootstrapFailure::Config(code, msg));
            }
        };

        // Logging (after configuration, before anything else).
        let (debug, log_file, colors, redaction) = logging::settings_from(&config.resolver);
        logging::init(debug, log_file.as_deref(), colors);
        // The translation catalog (the log funnel AND the CLI strings
        // resolve through it). Loaded from APP.LANGUAGE / the locale
        // environment — after the config (an explicit APP.LANGUAGE
        // wins over the desktop locale) and before any line logs.
        let lang = crate::config::resolve_app_language(&config.resolver);
        asha_i18n::install(lang.as_deref());
        // LOG.ZBUS_DEBUG (default false): zbus's per-message DEBUG
        // Chatter stays silenced even under APP.DEBUG unless opened.
        logging::set_zbus_debug(get_bool_via(&config.resolver, "LOG.ZBUS_DEBUG", false));
        // LOG.REDACT_SENSITIVE (, default false): device
        // Identities in log lines become stable pseudonym tokens.
        // Configured BEFORE anything can log a device: names are
        // Registered at the BlueZ property-read source, and a fresh
        // Per-run salt is generated here and forwarded to the sink
        // Child on every launch (sink.rs) so both processes emit
        // Identical tokens.
        let redaction_salt = if redaction.enabled {
            asha_core::redaction::generate_salt()
        } else {
            0
        };
        asha_core::redaction::configure(redaction.enabled, redaction_salt, &redaction.extra);
        let logger = Logger::new("ASHA");
        // First-run / empty-device startup diagnostics (checked path,
        // whether a default was generated, next action, GTK setup hint).
        if let Some(lines) = crate::config::first_run_diagnostics(&config) {
            for line in lines {
                logger.info(&format!("[FIRST-RUN] {line}"));
            }
        }
        if let Some(profile) = &config.hardware_profile {
            for (level, text) in &profile.messages {
                if level == "warning" {
                    logger.warn(text);
                } else {
                    logger.info(text);
                }
            }
        }
        logger.info("[WIRING] Application runtime: RUST (asha-manager; native crates, no Python)");
        // The full wiring table (extracted to log_wiring_table, T8).
        log_wiring_table(&logger);

        // GUI: with the `gui` feature the GTK4 window runs natively
        // (started in run, after the Bluetooth startup barrier). A
        // Headless build (`--no-default-features`) says so explicitly
        // Instead of silently ignoring --gtk-ui.
        #[cfg(not(feature = "gui"))]
        {
            let gtk_enabled = config
                .resolver
                .get("GTK.ENABLED", asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(false);
            if gtk_enabled {
                logger.warn(
                    "[WIRING] GTK.ENABLED: this build has no GUI (built without the `gui` \
                     feature); running headless",
                );
            }
        }

        // Runtime state + event bus + lock.
        let runtime = Arc::new(RuntimeState::new());
        let event_bus = Arc::new(EventBus::new());
        // The Python wiring order: prepare the lock directory, then
        // Construct the manager.
        crate::config::prepare_lock_dir(&config.resolver);
        let (lock_path, state_path) = lock_paths(&config.resolver);
        let lock = Arc::new(ProcessLockManager::new(
            lock_path,
            state_path,
            lock_config_from(&config.resolver),
        ));

        // Bluetooth manager (native). D-Bus is the production
        // Transport (BT.USE_DBUS); the bluetoothctl text backend was
        // The Python escape hatch and is not a Rust runtime mode.
        let use_dbus = config
            .resolver
            .get("BT.USE_DBUS", asha_config::TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(false);
        if !use_dbus {
            logger.warn(
                "[WIRING] BT.USE_DBUS is off: the bluetoothctl text backend is not a Rust \
                 runtime mode; using the D-Bus manager",
            );
        }
        let manager_settings = manager_settings(&config.resolver, true);
        let configured_devices_initial = setup::ConfiguredDevices::from_lists(
            config.configured_primary.clone(),
            config.configured_secondary.clone(),
        );
        let setup_initial = setup::SetupState {
            open: !configured_devices_initial.has_any(),
            discovery_requested: manager_settings.autostart_discovery,
            ..setup::SetupState::default()
        };
        let pair_trust = crate::pair_trust::PairTrustPolicy::from_resolver(&config.resolver);
        let manual_pairing_enabled = config
            .resolver
            .get(
                "APP.MANUAL_PAIRING",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false);
        let manual_pairing = Arc::new(crate::app::manual_pairing::ManualPairingWorkflow::new(
            crate::app::manual_pairing::ManualPairingSettings::from_resolver(&config.resolver),
            Logger::new("MANUAL-PAIR"),
        ));
        if manual_pairing_enabled {
            logger.info(
                "[WIRING] Manual pairing workflow: ENABLED (one bounded Pair/Connect attempt per MAC)",
            );
        }
        let manager_slot: Arc<Mutex<Option<Arc<BluetoothManager>>>> = Arc::new(Mutex::new(None));
        // Shared with AppDeps: filled by wire_secondary_reconnect
        // Once the manager (and its pair gate) exists.
        let secondary_reconnect: Arc<
            Mutex<Option<Arc<asha_bluetooth::reconnect::SecondaryReconnectionManager>>>,
        > = Arc::new(Mutex::new(None));

        // Audio combiner (native) + packet loss (native).
        let combiner_enabled = config
            .resolver
            .get(
                "AUDIO.ENABLED",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(true);
        // AUDIO.PACTL_CMD : the pactl binary — previously
        // Hardcoded "pactl" (the registered key was never read).
        let pactl_cmd = config
            .resolver
            .get(
                "AUDIO.PACTL_CMD",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| "pactl".to_owned());
        //: the ONE-TIME routing-backend selection
        // (AUDIO.BACKEND / AUDIO.NATIVE_FALLBACK_POLICY), logged with
        // Its reason; a refused selection disables audio routing for
        // The whole session — never retried in a loop.
        let routing = RoutingWiring::select(
            &config.resolver,
            pactl_cmd.clone(),
            PactlProtocol::default(),
            &logger,
        );
        // The combined-output barrier + the physical-output volume
        // controller: both drive the session's ONE backend (the
        // wiring's factory). The barrier defaults to strict for native
        // sessions; the volume controller probes and applies.
        let dual_barrier = crate::app::combined_output::CombinedOutputBarrier::from_resolver(
            &config.resolver,
            Arc::clone(&routing.make_backend),
            Logger::new("DUAL-BARRIER"),
        );
        let system_volume = crate::app::combined_output::SystemVolumeAuthority::new(
            Arc::clone(&routing.make_backend),
            logger,
        );
        // The shared transport dispatch registry (P1.2): created
        // once, handed to the routed dispatcher's closures below and
        // REUSED as the Application field (the watcher refreshes it).
        let transport_dispatch_shared: Arc<
            Mutex<crate::app::hw_dispatch::TransportDispatchRegistry>,
        > = Arc::new(Mutex::new(
            crate::app::hw_dispatch::TransportDispatchRegistry::default(),
        ));
        // The shared serializer slot (P0.2): the routed dispatcher's
        // lane manager, stored so the device-lifecycle hooks can
        // invalidate an output's queued writes on generation changes
        // and departures. None until the dispatcher is installed.
        let hardware_serializer_shared: Arc<
            Mutex<Option<Arc<crate::app::hw_dispatch::OutputWriteSerializer>>>,
        > = Arc::new(Mutex::new(None));
        // P3 — the shared PipeWire-mediated path slot: the
        // dispatcher + its per-sink scale table, stored so the
        // capability feed can register a probed route's hardware
        // bounds. None until the dispatcher is installed (and on
        // non-pipewire builds entirely absent).
        #[cfg(feature = "pipewire")]
        let pw_dispatcher_shared: PwDispatchSlot = Arc::new(Mutex::new(None));
        let output_volume = crate::app::combined_output::OutputVolumeController::from_resolver(
            &config.resolver,
            Arc::clone(&routing.make_backend),
            Logger::new("OUTPUT-VOLUME"),
        );
        let combiner_enabled = combiner_enabled && !routing.disabled;
        //: the routing targets' identity registry.
        let target_registry = Arc::new(Mutex::new(TargetPair::from_resolver(
            &config.resolver,
            &logger,
        )));
        //: the per-device lifecycle registry.
        let device_lifecycle = Arc::new(Mutex::new(DeviceLifecycleRegistry::default()));
        // R1: the persisted known-aids store (verified identities,
        // keyed by (hi_sync_id, side)). Loaded beside the config; a
        // malformed or missing file degrades to "no known aids"
        // (logged, never fatal).
        let known_aids = {
            let path = crate::app::known_aids::store_path_from_config(&config.resolver);
            match crate::app::known_aids::KnownAidsStore::open(&path) {
                Ok(store) => Some(Arc::new(store)),
                Err(e) => {
                    logger.warn(&format!(
                        "known-aids store at {} could not be opened ({e}); \
                         known-aid recognition is disabled for this run",
                        path.display()
                    ));
                    None
                }
            }
        };
        let known_aids_resolver = Arc::new(crate::app::known_aids_resolver::KnownAidResolver::new(
            known_aids.clone(),
        ));
        let get_bool = |key: &str, default: bool| {
            config
                .resolver
                .get(key, asha_config::TypeHint::Bool, None, None, None)
                .as_bool()
                .unwrap_or(default)
        };
        let start_concurrent = get_bool("AUDIO.START_CONCURRENT", true);
        let start_min_sides = (config
            .resolver
            .get(
                "AUDIO.START_MIN_SIDES",
                asha_config::TypeHint::Int,
                None,
                None,
                None,
            )
            .as_i64()
            .unwrap_or(1))
        .clamp(1, 2) as usize;
        let device_lifecycle_log = get_bool("APP.DEVICE_LIFECYCLE_LOG", false);
        //: the long-lived `pactl subscribe` subscription —
        // ONE process for the whole session; the reader thread
        // Respawns it with a bounded backoff when the audio server
        // Goes away (the ServerRestarted marker drives the app's
        // Bookkeeping reset and topology rebuild).: only
        // The LEGACY backend needs it — the native backend's registry
        // Listener is the event source.
        let pulse_sub = if combiner_enabled && !routing.native_events {
            // r17 (AUDIO.PULSE_BACKOFF_CAP_S, r16: 8 s): the respawn
            // backoff cap; 0 = unbounded doubling.
            let backoff_cap_s = config
                .resolver
                .get(
                    "AUDIO.PULSE_BACKOFF_CAP_S",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(8.0)
                .max(0.0);
            Some(
                asha_audio::pulse_subscribe::PulseSubscriber::start_with_backoff_cap(
                    &pactl_cmd,
                    std::time::Duration::from_secs_f64(backoff_cap_s),
                ),
            )
        } else {
            None
        };
        let packet_loss = Arc::new(Mutex::new(PacketLossAdjuster::new(packet_loss_settings(
            &config.resolver,
        ))));
        if combiner_enabled {
            logger.debug(
                "[WIRING] Audio combiner: RUST lifecycle state machine (asha-audio, native)",
            );
            logger.debug("[WIRING] Packet-loss policy: RUST engine (asha-audio, native)");
        }

        // The sink process manager.
        let sink = Arc::new(AshaProcessManager::new(
            &config.resolver,
            Logger::new("SINK"),
        ));

        // The coordinator over the manager's events.
        let sink_wait_timeout = resolver_f64(&config.resolver, "AUDIO.SINK_WAIT_TIMEOUT", 15.0);
        let sink_poll_interval = resolver_f64(&config.resolver, "AUDIO.SINK_POLL_INTERVAL", 0.5);
        let policy = Policy::from_resolver(&config.resolver);
        Logger::new("ASHA").info(&format!(
            "Post-connect volume policy: loudness={} (GATT.VOLUME_VALUE={}, SEC={})",
            policy.loudness, policy.volume_value, policy.volume_sec_value
        ));
        // APP.REMOVE_ON_TIMEOUT (connector.py:406-407, default off):
        // The direct backend removal at the failure decision point.
        let remove_on_timeout = config
            .resolver
            .get(
                "APP.REMOVE_ON_TIMEOUT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false);
        // The volume state: seeded from the configured startup
        // Volume (ASHA.SINK_VOLUME under ASHA.STARTUP_VOLUME_ENABLED);
        // Every later confirmed write (GUI manual or post-connect)
        // Replaces it everywhere — sink spawn, stdin sync, post-connect
        // Re-assert, persisted config. Built before the coordinator
        // Because the coordinator's deps route write_volume through it.
        let volume_sync = volume_sync::VolumeSync::new(
            Arc::clone(&sink),
            crate::persistence::VolumePersistenceSettings::from_resolver(&config.resolver),
            Logger::new("VOLUME"),
        );

        let combiner = build_combiner(&config.resolver, routing.routing_mode);
        // The hardware-volume bridge host deps (AUDIO.OUTPUT_VOLUME_
        // MODE=hardware): the shared surfaces the bridge writes
        // through. Built here (before the App struct) because the
        // bridge start gate needs the RESOLVED mode and the native
        // handle, and the App fields below own the Arcs.
        // The host's deps are all manager-channel types (no
        // PipeWire): it is built UNCONDITIONALLY — the per-output
        // hardware dispatcher (P0.1) uses its GATT write path in
        // every configuration; only the PipeWire-watching bridge
        // (hw_volume_ensure) is feature-gated.
        let hw_volume_host = Arc::new(crate::app::hw_volume_bridge::AppHwVolumeHost {
            manager: Arc::clone(&manager_slot),
            volume: Arc::clone(&volume_sync),
            lifecycle: Arc::clone(&device_lifecycle),
            retry: volume_retry_settings(&config.resolver),
            volume_uuid: config
                .resolver
                .get(
                    "GATT.VOLUME_ID",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("00e4ca9e-ab14-41e4-8823-f9e70c7e91df")
                .to_owned(),
            volume_sec_uuid: config
                .resolver
                .get(
                    "GATT.VOLUME_SEC_ID",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("00e4ca9e-ab14-41e4-8823-f9e70c7e91df")
                .to_owned(),
        });
        // P0.1 — THE REAL HARDWARE DISPATCH (Task 8: the wiring
        // body moved to install_hw_dispatch_wiring; same inputs).
        Self::install_hw_dispatch_wiring(
            &device_lifecycle,
            &transport_dispatch_shared,
            &hardware_serializer_shared,
            &hw_volume_host,
            #[cfg(feature = "pipewire")]
            &pw_dispatcher_shared,
            #[cfg(feature = "pipewire")]
            &routing,
            &output_volume,
        );
        // The sharing-topology and channel-selection runtime state:
        // the resolver values are the STARTUP truth; afterwards the
        // GUI's write channels own the configured value (the sharing
        // count) and the live/saved pair (the channels). Built before
        // the coordinator because its deps observe through them.
        let sharing_topology = Arc::new(Mutex::new(
            crate::app::sharing_topology::SharingTopologyState::from_configured(
                config
                    .resolver
                    .get(
                        "AUDIO.SHARING_COUNT",
                        asha_config::TypeHint::Int,
                        None,
                        None,
                        None,
                    )
                    .as_i64()
                    .unwrap_or(2)
                    .clamp(1, 2) as u32,
            ),
        ));
        let chan_mode = |key: &str| {
            config
                .resolver
                .get(key, asha_config::TypeHint::Str, None, None, None)
                .as_str()
                .and_then(asha_core::channel::ChannelMode::parse)
                .unwrap_or(asha_core::channel::ChannelMode::Both)
        };
        let channel_selection = Arc::new(Mutex::new(
            crate::app::sharing_topology::ChannelSelectionState::new(
                chan_mode("AUDIO.CHAN1"),
                chan_mode("AUDIO.CHAN2"),
            ),
        ));
        // Stage D: computed once (the deps struct carries the policy).
        let sink_preserve = config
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
        let mut coordinator = Coordinator::new(
            policy,
            Arc::new(AppDeps {
                sharing_topology: Arc::clone(&sharing_topology),
                event_bus: Arc::clone(&event_bus),
                manager: Arc::clone(&manager_slot),
                sink: Arc::clone(&sink),
                volume: Arc::clone(&volume_sync),
                combiner: Arc::clone(&combiner),
                routing: Arc::clone(&routing),
                output_volume: Arc::clone(&output_volume),
                system_volume: Arc::clone(&system_volume),
                target_registry: Arc::clone(&target_registry),
                device_lifecycle: Arc::clone(&device_lifecycle),
                sink_preserve,
                start_concurrent,
                start_min_sides,
                combiner_enabled,
                pulse_sub: pulse_sub.clone(),
                runtime: Arc::clone(&runtime),
                logger,
                sink_wait_timeout,
                sink_poll_interval,
                secondary_reconnect: Arc::clone(&secondary_reconnect),
                remove_on_timeout,
                pair_trust: pair_trust.clone(),
                pre_connect_delay: {
                    // APP.PRE_CONNECT_DELAY (default random:1.5,2.5): sampled ONCE
                    // Per run like the Python loader's resolved float.
                    let get = |key: &str, default: f64| {
                        config
                            .resolver
                            .get(key, asha_config::TypeHint::Float, None, None, None)
                            .as_f64()
                            .unwrap_or(default)
                    };
                    (
                        get("APP.PRE_CONNECT_DELAY", 0.0).clamp(0.0, 60.0),
                        get("APP.PRE_CONNECT_POLL_INTERVAL", 0.05).clamp(0.005, 5.0),
                    )
                },
                volume_retry: volume_retry_settings(&config.resolver),
                connect_max_retries: config
                    .resolver
                    .get(
                        "APP.CONNECT_MAX_RETRIES",
                        asha_config::TypeHint::Int,
                        None,
                        None,
                        None,
                    )
                    .as_i64()
                    .unwrap_or(2)
                    .clamp(0, 10) as u32,
                connect_retry_policy: {
                    let getf = |key: &str, default: f64| {
                        config
                            .resolver
                            .get(key, asha_config::TypeHint::Float, None, None, None)
                            .as_f64()
                            .unwrap_or(default)
                    };
                    let geti = |key: &str, default: i64| {
                        config
                            .resolver
                            .get(key, asha_config::TypeHint::Int, None, None, None)
                            .as_i64()
                            .unwrap_or(default)
                    };
                    asha_bluetooth::connect_failure::RetryPolicy {
                        adapter_wait_budget_s: getf("APP.CONNECT_ADAPTER_WAIT_BUDGET_S", 120.0),
                        in_progress_free_retries: geti("APP.CONNECT_IN_PROGRESS_FREE_RETRIES", 3)
                            .clamp(0, 1000)
                            as u32,
                        refused_backoff_multiplier: getf(
                            "APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER",
                            1.5,
                        ),
                        refused_backoff_cap_x: getf("APP.CONNECT_REFUSED_BACKOFF_CAP_X", 4.0),
                    }
                },
                pair_before_connect: config
                    .resolver
                    .get(
                        "BT.PAIR_BEFORE_CONNECT",
                        asha_config::TypeHint::Bool,
                        None,
                        None,
                        None,
                    )
                    .as_bool()
                    .unwrap_or(false),
                manual_pairing: manual_pairing_enabled.then(|| Arc::clone(&manual_pairing)),
            }),
            Logger::new("COORD"),
        );
        coordinator.set_configured_devices(
            config.configured_primary.clone(),
            config.configured_secondary.clone(),
        );
        // The per-mac connect-failure cooldown (APP.CONNECT_FAILURE_*):
        // The dispatch gate that prevents rediscovery retry storms.
        coordinator.cooldown = Some(Arc::new(
            crate::app::connect_cooldown::ConnectCooldown::new(
                crate::app::connect_cooldown::ConnectCooldownSettings::from_resolver(
                    &config.resolver,
                ),
                Logger::new("CONNECT-COOLDOWN"),
            ),
        ));
        // The connection-delay pacing gate (DELAY.*, delay.py): only
        // Wired when enabled (the registered default is disabled — the
        // Coordinator then never defers).
        let delay_settings =
            crate::app::connection_delay::ConnectionDelaySettings::from_resolver(&config.resolver);
        if delay_settings.enabled {
            coordinator.connection_delay =
                Some(crate::app::connection_delay::ConnectionDelayManager::new(
                    delay_settings,
                    Logger::new("DELAY"),
                ));
        }
        //: the controller recovery (CONTROLLER.*) — built only
        // When a policy needs it (RESTART_ENABLED or OFF_ON_EXIT). The
        // Failure counter feeds from the coordinator's connect-attempt
        // Decision point; the exit policy runs in shutdown.
        let controller_settings =
            asha_bluetooth::controller::ControllerSettings::from_resolver(&config.resolver);
        if controller_settings.restart_enabled || controller_settings.off_on_exit {
            let backend = asha_bluetooth::controller::system_backend(
                &controller_settings,
                std::path::Path::new(asha_bluetooth::rfkill::DEFAULT_RFKILL_SYSFS_DIR),
            );
            let _ = coordinator.controller.set(std::sync::Arc::new(
                asha_bluetooth::controller::ControllerRecovery::new(
                    controller_settings,
                    Box::new(backend),
                ),
            ));
        }
        coordinator.set_known_aids_resolver(Arc::clone(&known_aids_resolver));
        let coordinator = Arc::new(coordinator);
        // The volume state attaches to the coordinator now
        // That it exists (the sink-side seed happened at its
        // Construction, before the coordinator's deps were built).
        volume_sync.attach(Arc::clone(&coordinator));

        let lat_settings = LatencyPersistenceSettings::from_resolver(&config.resolver);
        let saver = Arc::new(Mutex::new(LatencyConfigSaver::new(lat_settings.clone())));

        // Seed the runtime latencies from the resolved configuration
        // (AUDIO.LAT1/LAT2); lock-state restoration happens in run.
        let (lat1, lat2) = audio_latencies(&config.resolver);
        runtime.set_latencies(lat1, lat2);
        if combiner_enabled {
            if let Err(reject) =
                combiner
                    .lock_recover()
                    .set_latencies(lat1, lat2, (routing.make_backend)().as_mut())
            {
                logger.warn(&format!("Latency seeding rejected: {reject:?}"));
            }
        }

        let main_loop_tick = resolver_f64(&config.resolver, "APP.MAIN_LOOP_TICK", 0.5).max(0.01);
        let shutdown_watchdog_timeout =
            resolver_f64(&config.resolver, "APP.SHUTDOWN_WATCHDOG_TIMEOUT", 30.0);
        // AUDIO.ROUTING_RECONCILE_INTERVAL (, default 30 s):
        // The slow routing-reconciliation net — sink/module events
        // Trigger the immediate verification now. The legacy
        // AUDIO.MONITOR_INTERVAL spelling stays a file-compat alias
        // (a legacy value larger than the new default still wins).
        let monitor_interval = Duration::from_secs_f64(
            resolver_f64(&config.resolver, "AUDIO.ROUTING_RECONCILE_INTERVAL", 30.0)
                .max(resolver_f64(
                    &config.resolver,
                    "AUDIO.MONITOR_INTERVAL",
                    0.0,
                ))
                .max(0.01),
        );
        // AUDIO.ZOMBIE_RECONCILE_INTERVAL : the
        // Foreign-module reconciliation cadence.
        let zombie_interval = Duration::from_secs_f64(
            resolver_f64(&config.resolver, "AUDIO.ZOMBIE_RECONCILE_INTERVAL", 30.0).max(0.01),
        );
        // [T2] The recovery-timeline diagnose mirror path, computed
        // BEFORE `config` moves into the App structure: the bounded
        // history snapshot the separate --diagnose process reads.
        let recovery_history_path =
            crate::config::lock_dir(&config.resolver).join("asha_recovery_history.json");

        Ok(Arc::new(Self {
            config,
            logger,
            lock,
            runtime,
            event_bus,
            manager: Mutex::new(None),
            manager_settings,
            manager_slot,
            coordinator,
            gate: Mutex::new(None),
            stream_control: Mutex::new(None),
            sink_stream_transitions: Mutex::new(Default::default()),
            secondary_reconnect,
            connection_health: Mutex::new(None),
            combiner,
            routing,
            dual_barrier,
            output_volume,
            system_volume,
            target_registry,
            sinks_cache: Arc::new(Mutex::new(Vec::new())),
            target_save_status: Arc::new(Mutex::new(None)),
            device_lifecycle,
            known_aids_resolver,
            bond_recovery: Mutex::new(None),
            known_aids,
            observation_hub: {
                // [T2] The on-disk diagnose mirror for the recovery
                // timeline: the state directory's bounded history
                // snapshot, written atomically after every timeline
                // event so the SEPARATE --diagnose process can report
                // recent recovery attempts (attempt numbers, delays,
                // outcomes, failure notes) without any new IPC
                // surface. Best-effort inside record(): a diagnostic
                // write failure must never break recovery.
                let hub = Arc::new(crate::app::observation_hub::ObservationHub::new());
                // One process-wide monotonic anchor for every timeline
                // timestamp (also the fallback before this call).
                hub.timeline()
                    .anchor(asha_bluetooth::recovery_timeline::process_anchor());
                hub.timeline().set_dump_path(recovery_history_path);
                hub
            },
            packet_loss,
            sink,
            process_control: process_control::ProcessControl::new(),
            volume_sync,
            #[cfg(feature = "pipewire")]
            hw_volume_host,
            media_transport: Mutex::new(None),
            transport_dispatch: Arc::clone(&transport_dispatch_shared),
            hardware_serializer: Arc::clone(&hardware_serializer_shared),
            #[cfg(feature = "pipewire")]
            pw_dispatcher: Arc::clone(&pw_dispatcher_shared),
            #[cfg(feature = "pipewire")]
            hw_volume: Mutex::new(None),
            saver,
            main_loop_tick,
            shutdown_watchdog_timeout,
            monitor_interval,
            zombie_interval,
            pulse_sub,
            signal_watcher: Mutex::new(None),
            combiner_enabled,
            combiner_runtime: Arc::new(std::sync::atomic::AtomicBool::new(combiner_enabled)),
            sharing_topology,
            channel_selection,
            start_concurrent,
            start_min_sides,
            device_lifecycle_log,
            sink_wait_timeout,
            last_server_rebuild: std::sync::Mutex::new(None),
            sink_poll_interval,
            ring_regex: std::sync::OnceLock::new(),
            setup: Arc::new(Mutex::new(setup_initial)),
            configured_devices: Arc::new(Mutex::new(configured_devices_initial)),
            manual_pairing,
            pair_trust,
            setup_workers: Mutex::new(Vec::new()),
            setup_discovery_worker: Mutex::new(None),
            setup_discovery_action_lock: Mutex::new(()),
            #[cfg(feature = "gui")]
            gui: Mutex::new(None),
        }))
    }
}
