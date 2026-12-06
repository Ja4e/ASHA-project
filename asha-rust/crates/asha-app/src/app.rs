// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The application — the port of `app/application.py` + `app/wiring.py`
//! For the production headless runtime, with every subsystem wired
//! NATIVELY (no FFI, no Python).
//!
//! Ownership (one authoritative owner per subsystem):
//!
//! * configuration: `asha-config` (registry/loader/resolver/validator)
//! * logging: `crate::logging`
//! * lock: `asha-core` `ProcessLockManager`
//! * runtime state: `asha-core` `RuntimeState`
//! * event bus: `asha-core` `EventBus`
//! * bluetooth: `asha-bluetooth` `BluetoothManager` (transport + the
//!   single recovery coordinator — readiness generations,
//!   acknowledged starts, stale-callback protection; NOT duplicated)
//! * connection policy: `crate::coordinator`
//! * audio combiner: `asha-audio` `Combiner` + `SubprocessRunner`
//! * packet loss: `asha-audio` `PacketLossAdjuster`
//! * hardware profiles: `asha-hardware` (resolved during bootstrap)
//! * sink process: `crate::sink`
//! * latency persistence: `crate::persistence`
//!
//! Lifecycle (the Python contract): lock acquire (exit 2 on
//! Contention) → latency restoration from the lock state / config
//! File → bluetooth start (the readiness barrier) → the sink spawn →
//! Main loop (restart handling, sink recovery, combiner monitor,
//! Shutdown-event wait, tick `APP.MAIN_LOOP_TICK` = 0.5 s) → shutdown
//! (latency persistence, begin_shutdown, subsystem teardown in
//! Order, lock release, forced-exit watchdog).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::device_lifecycle::DeviceLifecycleRegistry;
use crate::app::routing_wiring::{BackendEvents, RoutingWiring, SubscriberEvents, TargetPair};
use asha_audio::combiner::{Combiner, PactlProtocol, Topology};
use asha_audio::packet_loss::{PacketLossAdjuster, PacketLossSettings};
use asha_audio::pulse_subscribe::{EventSourceFactory, PulseEventKind, PulseEventSource};
use asha_audio::routing::RoutingBackend;
use asha_bluetooth::gatt::WriteResult;
use asha_bluetooth::manager::{BluetoothManager, ManagerEvent, ManagerSettings};
use asha_core::event_bus::EventBus;
use asha_core::lock::{AcquireFailure, LockConfig, ProcessLockManager};
use asha_core::state::RuntimeState;

use crate::config::{load_config, lock_paths, BootstrapConfig, ConfigError};
use crate::coordinator::{manager_settings, Coordinator, CoordinatorDeps, Decision, Policy};
use crate::logging::{self, Logger};
use crate::persistence::{
    load_latencies_from_config, save_latencies_to_config, LatencyConfigSaver,
    LatencyPersistenceSettings, LATENCY_MAX, LATENCY_MIN,
};
use crate::sink::{AshaProcessManager, SinkLine, SpawnEvents};

pub mod combined_output;

/// The route-probe verdict (finding 3): the THREE outcomes of a
/// node-route lookup, never conflated. The bool is the pw-mediated
/// surface verdict; the `Err` string is returned too so the CALLER
/// decides the log level (the expected node-removal race is debug,
/// a backend failure is warn) — the classification itself stays a
/// pure, directly testable function.
#[cfg(feature = "pipewire")]
pub fn route_probe_verdict(
    route: Option<Result<Option<asha_audio::pw_pod::ParsedVolumes>, asha_audio::pw::PwCallError>>,
) -> bool {
    match route {
        None => false, // no backend handle (the startup wiring race)
        Some(Ok(maybe)) => maybe.is_some_and(|r| r.hardware && r.volume_step.is_some()),
        Some(Err(_)) => false, // unknown state: P0.3 unverifiable (logged by the caller)
    }
}

/// The PipeWire-mediated dispatch path's shared slot: the routed
/// dispatcher + its per-sink hardware scale table (the capability
/// feed registers a probed route's bounds; the publish closure
/// translates the engine's raw through them — the single scale
/// authority). A type alias for readability at the two sites that
/// share the slot (the App field and the wiring's shared Arc).
#[cfg(feature = "pipewire")]
pub type PwDispatchSlot = Arc<
    Mutex<
        Option<(
            Arc<crate::app::hw_dispatch::PipewireNodeVolumeDispatcher>,
            Arc<Mutex<std::collections::BTreeMap<String, (i32, i32)>>>,
        )>,
    >,
>;
pub mod connect_cooldown;
pub mod connection_delay;
pub mod connection_health;
pub mod device_lifecycle;
pub mod forwarding;
pub mod hw_dispatch;
/// The GNOME-to-ASHA hardware volume bridge host (AUDIO.OUTPUT_
/// VOLUME_MODE=hardware). The HOST and its GATT write path compile
/// everywhere (the per-output hardware dispatcher uses them); only
/// the PipeWire-transport bridge itself is feature-gated.
pub mod hw_volume_bridge;
pub mod known_aids;
pub mod known_aids_resolver;
pub mod manual_pairing;
pub mod observation_hub;
pub mod process_control;
pub mod removal_policy;
pub mod routing_wiring;
pub mod sharing_topology;
pub mod signal_watcher;
pub mod stream_control;
pub mod volume_sync;

#[cfg(feature = "gui")]
mod gui;
// The model feed is pure logic over the lifecycle registry (asha-gui
// without gtk): compiled and tested HEADLESS — the gui feature only
// gates the widget layer.
pub mod gui_original;

// APP.EXIT_CODE_* (ApplicationRuntimeSettings, defaults 0/1/2/1):
// The process exit statuses. The consts are the fallback; run
// Resolves the configured values into EXIT_CODES before any exit
// Path runs.
pub const EXIT_STARTUP_FAILED: i32 = 1;
pub const EXIT_LOCK_FAILED: i32 = 2;
pub const EXIT_FORCED_SHUTDOWN: i32 = 1;

/// The resolved APP.EXIT_CODE_* values (OnceLock: set once by run,
/// Read by every exit path).
pub static EXIT_CODES: std::sync::OnceLock<(i32, i32, i32, i32)> = std::sync::OnceLock::new();

/// The configured exit code for a successful run
/// (APP.EXIT_CODE_SUCCESS, default 0).
pub fn exit_code_success() -> i32 {
    EXIT_CODES.get().map(|c| c.0).unwrap_or(0)
}

/// APP.EXIT_CODE_STARTUP_FAILED (default 1).
pub fn exit_code_startup_failed() -> i32 {
    EXIT_CODES.get().map(|c| c.1).unwrap_or(EXIT_STARTUP_FAILED)
}

/// APP.EXIT_CODE_LOCK_FAILED (default 2).
pub fn exit_code_lock_failed() -> i32 {
    EXIT_CODES.get().map(|c| c.2).unwrap_or(EXIT_LOCK_FAILED)
}

/// APP.EXIT_CODE_FORCED_SHUTDOWN (default 1).
pub fn exit_code_forced_shutdown() -> i32 {
    EXIT_CODES
        .get()
        .map(|c| c.3)
        .unwrap_or(EXIT_FORCED_SHUTDOWN)
}

/// The async-signal-safe shutdown signal (set only from the handler;
/// Observed by the main loop alongside the runtime event).
pub(crate) static SIG_SHUTDOWN: AtomicBool = AtomicBool::new(false);
/// SIGUSR1: a second instance asks this one to reopen its GUI.
static SIG_GUI_REOPEN: AtomicBool = AtomicBool::new(false);

pub struct Application {
    pub config: BootstrapConfig,
    logger: Logger,
    lock: Arc<ProcessLockManager>,
    runtime: Arc<RuntimeState>,
    event_bus: Arc<EventBus>,
    /// None until run starts it (AFTER the lock — the Python order:
    /// Lock, then initialize_bluetooth).
    manager: Mutex<Option<Arc<BluetoothManager>>>,
    manager_settings: ManagerSettings,
    manager_slot: Arc<Mutex<Option<Arc<BluetoothManager>>>>,
    coordinator: Arc<Coordinator>,
    /// The forwarding-gate coordinator (FORWARDING_HOLD.ENABLED): the
    /// Application's single client of the sink control socket.
    pub gate: Mutex<Option<Arc<crate::app::forwarding::ForwardingGate>>>,
    /// The BlueZ media-transport watcher (P1.2): Classic A2DP / LE
    /// Audio transport discovery and volume operations, on the
    /// manager's connection. None until the manager starts.
    media_transport: Mutex<Option<Arc<asha_bluetooth::media_transport::MediaTransportWatcher>>>,
    /// The shared TRANSPORT DISPATCH REGISTRY (P1.1/P1.2): the
    /// operations (read/write/ownership) and the sink→MAC table the
    /// routed dispatcher resolves through, LIVE at dispatch time.
    /// The watcher installs/refreshes them on every discovery pass;
    /// the dispatcher's closures read this very slot.
    transport_dispatch: Arc<Mutex<crate::app::hw_dispatch::TransportDispatchRegistry>>,
    /// The routed dispatcher's lane manager (P0.2): the per-output
    /// serialized write queues. The device-lifecycle hooks drain an
    /// output's lane on generation changes and departures (a queued
    /// write from the old generation must never reach the device).
    hardware_serializer: Arc<Mutex<Option<Arc<crate::app::hw_dispatch::OutputWriteSerializer>>>>,
    /// P3 — the PipeWire-mediated dispatch path + its per-sink
    /// hardware scale table (the capability feed registers a probed
    /// route's bounds; the publish closure translates the engine's
    /// raw through them — the single scale authority).
    #[cfg(feature = "pipewire")]
    pw_dispatcher: PwDispatchSlot,
    /// The ASHA stream-control engine (wired after the manager starts;
    /// The single recovery coordinator for stream transitions).
    pub stream_control: Mutex<Option<Arc<crate::app::stream_control::StreamControlEngine>>>,
    /// (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION): the sink's
    /// Last reported stream state, whether any PAUSED was seen this
    /// Sink process generation, and whether the LAST PAUSED was the
    /// Generation's first (its resume never triggers the restart;
    /// Every replacement process gets its own free first). Reset in
    /// Spawn_sink.
    sink_stream_transitions: Mutex<crate::sink_restart::SinkTransitionTracker>,
    /// The secondary reconnection engine (wired after the manager
    /// Starts; `manager.py:889-894` dispatches lost secondaries here).
    pub secondary_reconnect:
        Arc<Mutex<Option<Arc<asha_bluetooth::reconnect::SecondaryReconnectionManager>>>>,
    /// The connection-health monitor (; the Python
    /// `bluetooth/connection_monitor.py` port): the MONITOR.*-paced
    /// Belt-and-braces poll that confirms the connected view over the
    /// D-Bus verify path and reports a confirmed loss through the SAME
    /// `ManagerEvent::DeviceDisconnected` channel the BlueZ monitor
    /// Uses. Wired after the manager starts; stopped early in the
    /// Shutdown sequence.
    pub connection_health:
        Mutex<Option<Arc<crate::app::connection_health::ConnectionHealthMonitor>>>,
    combiner: Arc<Mutex<Combiner>>,
    ///: the session's routing-backend wiring (the one-time
    /// Selection with its fallback policy, the per-call backend
    /// Factory every combiner path goes through).
    routing: Arc<RoutingWiring>,
    /// The strict dual-output barrier (AUDIO.DUAL_BARRIER): the
    /// routing-side branch gates' owner, driven by the stream-control
    /// engine's jobs.
    dual_barrier: Arc<crate::app::combined_output::CombinedOutputBarrier>,
    /// The combined physical-output volume controller
    /// (AUDIO.OUTPUT_VOLUME_*): the GUI slider's backend.
    output_volume: Arc<crate::app::combined_output::OutputVolumeController>,
    /// The hardware-volume bridge (AUDIO.OUTPUT_VOLUME_MODE=hardware
    /// with the native backend): GNOME's sink-volume requests become
    /// ASHA GATT writes; the confirmed volume is published back with
    /// the unity software-volume guard. None in every other mode.
    #[cfg(feature = "pipewire")]
    hw_volume: Mutex<
        Option<
            Arc<
                crate::app::hw_volume_bridge::HardwareVolumeBridge<
                    crate::app::hw_volume_bridge::AppHwVolumeHost,
                >,
            >,
        >,
    >,
    /// The system-mode volume authority (see the App field).
    system_volume: Arc<crate::app::combined_output::SystemVolumeAuthority>,
    ///: the routing targets' identity registry
    /// (`AUDIO.TARGET1_MODE` / `AUDIO.TARGET2_MODE`).
    target_registry: Arc<Mutex<TargetPair>>,
    /// The monitor pass's LIVE sink list (the GUI dropdowns' source —
    /// read by the model feed, never built on the GTK thread).
    sinks_cache: Arc<Mutex<Vec<asha_audio::routing::SinkInfo>>>,
    /// The target-save result line (the Save button's feedback).
    /// GUI-only surface (the original window's model feed reads it);
    /// a headless build never reads it, so only that config allows
    /// the unused warning.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    target_save_status: Arc<Mutex<Option<String>>>,
    /// /the per-device lifecycle records (one entry per
    /// Hearing aid MAC + one per routing target) and the ASHA side
    /// Identities read at `DeviceReady`.
    device_lifecycle: Arc<Mutex<DeviceLifecycleRegistry>>,
    /// The persisted known-aids store (R1): verified identities keyed
    /// by (hi_sync_id, side), written at `DeviceReady`, loaded at
    /// startup. None only in tests that never reach a `DeviceReady`.
    known_aids: Option<Arc<crate::app::known_aids::KnownAidsStore>>,
    /// Stage C: the known-aids reader bridge (advert resolution,
    /// rotation-tolerant candidate lookup, identity claims).
    known_aids_resolver: Arc<crate::app::known_aids_resolver::KnownAidResolver>,
    /// Stage E: the controlled bond-recovery actor — DESTRUCTIVE, so
    /// it is built ONLY when RECONN.BOND_RECOVERY_ENABLED is
    /// explicitly set (default: the field stays None and nothing can
    /// ever remove a bond). Fail-closed evidence validation, once per
    /// (device, generation, signature), serialized per device by the
    /// manager's own remove/pair paths.
    bond_recovery: Mutex<Option<Arc<asha_bluetooth::bond_recovery::BondRecoveryPolicy>>>,
    /// Stage B: the observation hub — mgmt observer (read-only),
    /// address observations, failure evidence, shadow recovery
    /// verification, the recovery timeline. One per process; never
    /// in the sink.
    observation_hub: Arc<crate::app::observation_hub::ObservationHub>,
    packet_loss: Arc<Mutex<PacketLossAdjuster>>,
    sink: Arc<AshaProcessManager>,
    /// The GUI's process-control state (the Kill All / Restart
    /// buttons): a GUI kill suspends the supervisor's automatic sink
    /// respawn — without it the recovery poll would undo the kill
    /// within one main-loop tick — until the Restart button clears
    /// it. Headless builds hold the unsuspended ground state.
    process_control: process_control::ProcessControl,
    /// The one volume choke point : every confirmed volume
    /// Write — the coordinator's post-connect write and the GUI's
    /// Manual write — syncs the running sink, arms the next spawn's
    /// --volume, primes the post-connect re-assert and persists
    /// ASHA.SINK_VOLUME through this. (Headless builds hold it only
    /// To keep the session state alive; the GUI writer reads it.)
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    volume_sync: Arc<volume_sync::VolumeSync>,
    /// The hardware-volume bridge's host deps (see the App field
    /// `hw_volume`). Kept on the App so the bridge start path can
    /// clone the Arc without re-reading the config.
    #[cfg(feature = "pipewire")]
    hw_volume_host: Arc<crate::app::hw_volume_bridge::AppHwVolumeHost>,
    saver: Arc<Mutex<LatencyConfigSaver>>,
    main_loop_tick: f64,
    shutdown_watchdog_timeout: f64,
    /// AUDIO.ROUTING_RECONCILE_INTERVAL (; the legacy
    /// AUDIO.MONITOR_INTERVAL spelling stays a file-compat alias):
    /// The SLOW periodic routing-reconciliation net — sink/module
    /// Events trigger the immediate verification now, only the
    /// Missed-event safety net runs at this cadence.
    monitor_interval: Duration,
    /// AUDIO.ZOMBIE_RECONCILE_INTERVAL : the foreign-module
    /// (zombie) reconciliation cadence — state that cannot be
    /// Observed through server events.
    zombie_interval: Duration,
    ///: the long-lived `pactl subscribe` subscription
    /// (None when AUDIO.ENABLED is off). Stopped in shutdown.
    pulse_sub: Option<Arc<asha_audio::pulse_subscribe::PulseSubscriber>>,
    /// Follow-up: the signalfd watcher converting SIGINT/
    /// SIGTERM/SIGHUP into the shutdown event (None when the legacy
    /// Handler fallback is installed). Stopped after the completed
    /// Shutdown sequence.
    signal_watcher: Mutex<Option<Arc<crate::app::signal_watcher::SignalWatcher>>>,
    combiner_enabled: bool,
    /// The combiner's RUNTIME enabled state — what the GUI's Enabled
    /// toggle flips (the config field above is only the STARTUP
    /// intent). Off: the forwarding gates hold and the topology stops
    /// (the established stop lifecycle, on a worker); on: the
    /// established start lifecycle runs and the release follows the
    /// readiness checks. The GUI feed reports THIS value, so the
    /// toggle never snaps back to the startup configuration.
    combiner_runtime: Arc<std::sync::atomic::AtomicBool>,
    /// The sharing-topology RUNTIME state: the CONFIGURED sharing
    /// count vs the ACTIVE one (the branches the backend actually
    /// materialized) plus the pending/error reporting the GUI shows.
    /// The single source of truth for `AUDIO.SHARING_COUNT`'s
    /// configured value after startup.
    sharing_topology: Arc<Mutex<crate::app::sharing_topology::SharingTopologyState>>,
    /// The channel-selection RUNTIME state: the LIVE (backend
    /// confirmed) and SAVED (config file) `AUDIO.CHAN1`/`CHAN2`
    /// modes plus the retryable save error.
    channel_selection: Arc<Mutex<crate::app::sharing_topology::ChannelSelectionState>>,
    /// AUDIO.START_CONCURRENT (, default true): the
    /// Concurrent dual-device start/stop/monitor paths.
    start_concurrent: bool,
    /// AUDIO.START_MIN_SIDES (, default 1): how many routing
    /// Sides the combined start requires.
    start_min_sides: usize,
    /// APP.DEVICE_LIFECYCLE_LOG (, default false): log the
    /// Device lifecycle summary whenever it changes.
    device_lifecycle_log: bool,
    sink_wait_timeout: f64,
    /// The last audio-server-rebuild START (debounce bookkeeping for
    /// [`Self::on_audio_server_restarted`]): a subscriber that dies
    /// over and over (pactl present, no server reachable) must not
    /// re-trigger a full topology rebuild — each holding the combiner
    /// mutex for a whole sink-wait — more than once per settle window.
    last_server_rebuild: std::sync::Mutex<Option<Instant>>,
    sink_poll_interval: f64,
    /// `REGEX.RING_PATTERN`, compiled on first use.
    ring_regex: std::sync::OnceLock<regex::Regex>,
    #[cfg(feature = "gui")]
    gui: Mutex<Option<gui::GuiRuntime>>,
}

pub enum RunOutcome {
    Success,
    LockFailed,
    /// The startup failure detail (logged before the exit code).
    #[allow(dead_code)]
    StartupFailed(String),
}

pub enum BootstrapFailure {
    Config(i32, String),
    /// Kept for wiring failures surfaced before run (the manager
    /// Start itself moved to run, after the lock).
    #[allow(dead_code)]
    Startup(String),
}

impl Application {
    /// Stage 1+2: configuration bootstrap and native wiring. Returns
    /// The application inside an `Arc` (the event and sink callbacks
    /// Hold `Weak` references — no reference cycles).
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
        // The full wiring table — one line per subsystem of the Python
        // Manager's architecture, so a startup log always shows the
        // Complete parity map (the Python runs these same subsystems
        // From its core/ + manager modules; here each names the crate
        // That implements it natively).
        logger.info("[WIRING] Configuration engine: RUST registry (asha-config; canonical/legacy keys, validation, profiles)");
        logger.info("[WIRING] Process lock: RUST lock manager (asha-app; PID lock file + dirty-flag release)");
        logger.info("[WIRING] Event bus: RUST channels + shared async loop (asha-app; serial manager-event worker)");
        logger.info("[WIRING] Bluetooth scanner: RUST monitor (asha-bluetooth; Added-time name-match dispatch, both ObjectManager layouts)");
        logger.info("[WIRING] Bluetooth discovery: RUST session machine (asha-bluetooth; owned StartDiscovery/StopDiscovery)");
        logger.info("[WIRING] GATT client: RUST engine (asha-bluetooth; D-Bus backend, volume pokes on streaming)");
        logger.info("[WIRING] Pair gate: RUST policy (asha-bluetooth; fail-open/fail-closed on unknown pairing state)");
        logger.info("[WIRING] ASHA sink lifecycle: RUST state machine (asha-app sink; PTY spawn + reader + persist/restart)");
        logger.info("[WIRING] ASHA sink process: RUST native asha-sink-app (asha-sink + asha-sink-app; G.722, threaded buffer)");
        logger.info("[WIRING] Stream control: RUST ASHA-CONTROL engine (asha-app; streaming-transition volume sequence)");
        logger.info("[WIRING] Connection health: RUST monitor (asha-app; MONITOR.* TTL/loss-confirmation poll over the D-Bus verify path, reports through the disconnect channel)");
        logger.info("[WIRING] Latency persistence: RUST store (asha-app; lat1/lat2 restore)");
        logger.info("[WIRING] Manual GATT (GTK): RUST request queue (asha-app + asha-gui; queued volume writes)");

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
            Some(asha_audio::pulse_subscribe::PulseSubscriber::start(
                &pactl_cmd,
            ))
        } else {
            None
        };
        let packet_loss = Arc::new(Mutex::new(PacketLossAdjuster::new(packet_loss_settings(
            &config.resolver,
        ))));
        if combiner_enabled {
            logger
                .info("[WIRING] Audio combiner: RUST lifecycle state machine (asha-audio, native)");
            logger.info("[WIRING] Packet-loss policy: RUST engine (asha-audio, native)");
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
        // P0.1 — THE REAL HARDWARE DISPATCH: install the routed
        // dispatcher (ASHA GATT + BlueZ MediaTransport) into the
        // output-volume controller. Every per-output hardware action
        // the strategy engine computes now reaches its physical
        // device; the completions report back through the
        // controller's channel with the strict operation-identity
        // match (P0.2). The sink→MAC resolution is LIVE at dispatch
        // time (a note/forget at runtime moves with the topology,
        // never a stale capture).
        {
            use crate::app::hw_dispatch::{
                AshaOutputDispatcher, MediaTransportOutputDispatcher, OutputWriteSerializer,
                RoutedDispatcher,
            };
            let lifecycle_for_sink = Arc::clone(&device_lifecycle);
            // ASHA: the sink `asha_<hisync>` is spelled by every
            // GATT-verified identity of that pair (identity_macs +
            // identity(mac) are the registry's public surface).
            let asha_macs_of: crate::app::hw_dispatch::SinkMacResolver = Arc::new(move |sink| {
                let reg = lifecycle_for_sink.lock().unwrap();
                reg.identity_macs()
                    .into_iter()
                    .filter(|mac| {
                        reg.identity(mac)
                            .map(|id| format!("asha_{:x}", id.hi_sync_id) == sink)
                            .unwrap_or(false)
                    })
                    .collect()
            });
            // Classic/LE: the media-transport watcher (P1.2) owns the
            // sink→MAC table; the dispatcher resolves through the
            // SHARED registry (Application.transport_dispatch) — LIVE
            // at dispatch time, so the watcher's refreshes move the
            // dispatch without any re-wiring. Until a transport sink
            // is registered the transport arm resolves EMPTY — the
            // dispatch fails honestly (the write is never
            // fabricated).
            let registry_for_macs = Arc::clone(&transport_dispatch_shared);
            let transport_macs_of: crate::app::hw_dispatch::SinkMacResolver =
                Arc::new(move |sink| registry_for_macs.lock().unwrap().macs_of(sink));
            let host_for_gatt = Arc::clone(&hw_volume_host);
            use crate::app::hw_volume_bridge::BridgeHostDeps as _;
            // The ASHA GATT write: the SAME retrying-writer contract
            // the hardware-volume bridge uses (the host's gatt_write —
            // RETRY.VOLUME_*, the manager's single connection).
            let asha_write: crate::app::hw_dispatch::GattVolumeWrite =
                Arc::new(move |mac, byte| host_for_gatt.gatt_write(mac, byte));
            // P0.1 — THE COMPLETION CONTRACT: the serializer reports
            // the EXACT ORIGINAL (HardwareOpId, HardwareWriteResult)
            // pair; the controller's on_hardware_completion runs the
            // engine's strict identity gate. No sink-name lookup, no
            // current-pending reconstruction — an old completion can
            // never confirm a newer request.
            let controller_for_completion = Arc::clone(&output_volume);
            let completion: crate::app::hw_dispatch::DispatchCompletion =
                Arc::new(move |op, result| {
                    controller_for_completion.on_hardware_completion(op, result);
                });
            let controller_for_progress = Arc::clone(&output_volume);
            let on_progress: crate::app::hw_dispatch::LaneProgress =
                Arc::new(move |sink, queued, busy| {
                    controller_for_progress.on_lane_progress(sink, queued, busy);
                });
            let logger_for_dispatch = Logger::new("OUTPUT-VOLUME");
            // P0.2 — THE PER-OUTPUT SERIALIZED LANES: every sink's
            // hardware writes execute in REQUEST order on the sink's
            // OWN lane; different sinks run concurrently. ASHA pairs
            // share one lane (one logical output surface).
            let serializer = Arc::new(OutputWriteSerializer::new(
                Arc::clone(&completion),
                on_progress,
                logger_for_dispatch,
            ));
            // The MediaTransport path's operations: the watcher (P1.2)
            // installs them when it starts; until then every call
            // answers Err (the honest no-watcher answer).
            let ops_for_read = Arc::clone(&transport_dispatch_shared);
            let ops_for_write = Arc::clone(&transport_dispatch_shared);
            let ops_for_own = Arc::clone(&transport_dispatch_shared);
            let t_read: crate::app::hw_dispatch::TransportRead =
                Arc::new(move |mac| match ops_for_read.lock().unwrap().operations() {
                    Some((read, _, _)) => read(mac),
                    None => Err(crate::app::hw_dispatch::TransportError::NoWatcher),
                });
            let t_write: crate::app::hw_dispatch::TransportWrite =
                Arc::new(
                    move |mac, raw| match ops_for_write.lock().unwrap().operations() {
                        Some((_, write, _)) => write(mac, raw),
                        None => Err(crate::app::hw_dispatch::TransportError::NoWatcher),
                    },
                );
            let t_own: crate::app::hw_dispatch::TransportOwnership =
                Arc::new(move |mac| match ops_for_own.lock().unwrap().operations() {
                    Some((_, _, own)) => own(mac),
                    None => Err(crate::app::hw_dispatch::TransportError::NoWatcher),
                });
            // P3 — the PipeWire-mediated publish surface: the raw the
            // engine quantized is translated by THE SAME scale the
            // wiring registered (the single authority) and published
            // on the output's node Props — PipeWire, the transport
            // acquirer, executes the hardware write. The per-sink
            // scale table is fed by the capability path below (each
            // PW-mediated output registers its route's bounds).
            #[cfg(feature = "pipewire")]
            let pw_scales: std::sync::Arc<
                std::sync::Mutex<std::collections::BTreeMap<String, (i32, i32)>>,
            > = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
            #[cfg(feature = "pipewire")]
            let pw_publish: crate::app::hw_dispatch::PwPublish = {
                let transport = routing.native_handle.clone();
                let scales = std::sync::Arc::clone(&pw_scales);
                std::sync::Arc::new(move |sink: &str, raw: i32| {
                    use crate::app::hw_dispatch::PwPublishError;
                    let transport = transport.as_ref().ok_or(PwPublishError::NoBackend)?;
                    let (min, max) =
                        scales.lock().unwrap().get(sink).copied().ok_or_else(|| {
                            PwPublishError::NoScale {
                                sink: sink.to_owned(),
                            }
                        })?;
                    // A degenerate or non-finite scale is INVALID: it
                    // must never be answered with full volume (the
                    // old `max <= min => 1.0` silently requested the
                    // AVRCP maximum on every degenerate range). The
                    // write is refused instead — the controller keeps
                    // the previous valid volume state, the hardware
                    // is untouched, and the diagnostic names the
                    // offending bounds.
                    let linear =
                        raw_to_linear(sink, raw, min, max).map_err(PwPublishError::InvalidScale)?;
                    // ONE channel vector on the node's Props: the
                    // HARDWARE-flagged channelVolumes publication with
                    // the unity softVolumes guard — the verified
                    // write surface the native backend exposes.
                    transport
                        .set_node_hardware_volume(sink, &[linear], false)
                        .map_err(crate::app::hw_dispatch::PwPublishError::from)
                })
            };
            let routed = Arc::new(RoutedDispatcher::new(
                Arc::new(AshaOutputDispatcher::new(
                    asha_macs_of,
                    asha_write,
                    Arc::clone(&serializer),
                    logger_for_dispatch,
                )),
                Arc::new(MediaTransportOutputDispatcher::new(
                    transport_macs_of,
                    t_read,
                    t_write,
                    t_own,
                    (0, 255), // the widest transport scale; the watcher's write clamps per-transport
                    Arc::clone(&serializer),
                    logger_for_dispatch,
                )),
                {
                    #[cfg(feature = "pipewire")]
                    {
                        Some(Arc::new(
                            crate::app::hw_dispatch::PipewireNodeVolumeDispatcher::new(
                                pw_publish,
                                Arc::clone(&serializer),
                                logger_for_dispatch,
                            ),
                        ))
                    }
                    #[cfg(not(feature = "pipewire"))]
                    {
                        None
                    }
                },
                serializer,
            ));
            #[cfg(feature = "pipewire")]
            {
                if let Some(pw_disp) = routed.pw_dispatcher() {
                    *pw_dispatcher_shared.lock().unwrap() =
                        Some((pw_disp, std::sync::Arc::clone(&pw_scales)));
                }
            }
            // The serializer the wiring's invalidation hooks use
            // (generation changes / departures drain the lanes).
            *hardware_serializer_shared.lock().unwrap() = Some(routed.serializer());
            output_volume.install_hardware_dispatcher(
                routed,
                Box::new(
                    |_op: &asha_audio::output_strategy::HardwareOpId,
                     _result: &asha_audio::output_strategy::HardwareWriteResult| {
                        // The routed dispatcher reports through its OWN
                        // completion channel (the Arc above); this boxed
                        // callback is the controller's formal channel —
                        // the no-op twin so the installation completes
                        // without a reference cycle.
                    },
                ),
            );
        }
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
                pair_trust: crate::pair_trust::PairTrustPolicy::from_resolver(&config.resolver),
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
            }),
            Logger::new("COORD"),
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
            if let Err(reject) = combiner.lock().unwrap().set_latencies(
                lat1,
                lat2,
                (routing.make_backend)().as_mut(),
            ) {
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
            known_aids_resolver: Arc::new(crate::app::known_aids_resolver::KnownAidResolver::new(
                known_aids.clone(),
            )),
            bond_recovery: Mutex::new(None),
            known_aids,
            observation_hub: Arc::new(crate::app::observation_hub::ObservationHub::new()),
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
            #[cfg(feature = "gui")]
            gui: Mutex::new(None),
        }))
    }

    /// The live manager (None before run starts it).
    pub fn manager(&self) -> Option<Arc<BluetoothManager>> {
        self.manager.lock().unwrap().clone()
    }

    /// Initialize_bluetooth: start the manager (the readiness barrier
    /// Blocks until the monitor is live) and register the coordinator
    /// Callback. Called from run after the lock, and again by the
    /// Partial restart.
    fn start_manager(self: &Arc<Self>) -> Result<Arc<BluetoothManager>, String> {
        // The tracing bridge FIRST: the Bluetooth crates emit their
        // Entire diagnostic lifecycle (startup, adapter power, agent
        // Registration, discovery, device classification, connection
        // Dispatch) through `tracing`, and without a subscriber every
        // One of those events is silently discarded. Installing before
        // The manager starts means no startup event is lost;
        // Idempotent, so the partial-restart path cannot duplicate it.
        crate::logging::install_tracing_bridge();
        // The Python `prepare_bluetooth_os` rfkill half (startup.py):
        // Report the Bluetooth rfkill rows; a hard block is fatal
        // (exactly like the Python startup error), a soft block is
        // Reported (the unblock action needs privileges this build
        // Does not attempt — the Python used elevated helpers).
        if self.manager_settings.adapter_power.enabled {
            let rows = asha_bluetooth::rfkill::rfkill_rows_default();
            for row in &rows {
                self.logger.info(&format!(
                    "[BT-STARTUP] rfkill {} soft={} hard={}",
                    row.name, row.soft, row.hard
                ));
            }
            if let Some(summary) = asha_bluetooth::rfkill::blocked_summary(&rows) {
                let hard = rows.iter().any(|r| r.hard);
                if hard {
                    return Err(format!(
                        "Bluetooth startup failed: rfkill hardware block ({summary}); clear \
                         the hardware switch first. Discovery/Connect have NOT been started."
                    ));
                }
                self.logger.warn(&format!(
                    "[BT-STARTUP] rfkill soft block present ({summary}); the adapter power \
                     preflight cannot lift it from this process (the unblock action needs \
                     privileges); continuing and relying on the bounded power wait"
                ));
            }
        }
        let manager = BluetoothManager::start(self.manager_settings.clone())
            .map_err(|e| format!("Bluetooth manager startup failed: {e}"))?;
        self.logger
            .info("[WIRING] Bluetooth transport: RUST manager (asha-bluetooth, native D-Bus)");
        // The manager's callback runs on its D-Bus dispatch thread;
        // Application work (connects, GATT writes) must NEVER run
        // There — a manager call from the dispatch context deadlocks
        // On the monitor's lock. Events flow through a channel to one
        // Dedicated worker: serial (ordering preserved), off-thread.
        let (tx, rx) = std::sync::mpsc::channel::<ManagerEvent>();
        let weak = Arc::downgrade(self);
        manager.set_event_callback(move |event: &ManagerEvent| {
            let _ = tx.send(event.clone());
        });
        // P1.2 — THE MEDIA-TRANSPORT WATCHER: Classic A2DP / LE Audio
        // transport discovery on the manager's own connection. The
        // initial discovery pass feeds the per-output capability
        // layer (the AVRCP/VCS backends' notes); every later
        // device-lifecycle event refreshes it (the transport set
        // changes with connections).
        {
            let watcher = Arc::new(asha_bluetooth::media_transport::MediaTransportWatcher::new(
                manager.resolver_handle(),
                self.manager_settings.dbus.clone(),
            ));
            *self.media_transport.lock().unwrap() = Some(Arc::clone(&watcher));
            // Install the transport operations into the SHARED
            // dispatch registry (P1.1/P1.2): the routed dispatcher's
            // read/write/ownership closures come alive — they resolve
            // through this very slot at dispatch time, so a later
            // watcher replacement would simply reinstall here.
            {
                let w = Arc::clone(&watcher);
                let read: crate::app::hw_dispatch::TransportRead =
                    Arc::new(move |mac| w.read_volume(mac).map_err(Into::into));
                let w = Arc::clone(&watcher);
                let write: crate::app::hw_dispatch::TransportWrite =
                    Arc::new(move |mac, raw| w.write_volume(mac, raw).map_err(Into::into));
                let w = Arc::clone(&watcher);
                let own: crate::app::hw_dispatch::TransportOwnership =
                    Arc::new(move |mac| w.ownership(mac).map_err(Into::into));
                self.transport_dispatch
                    .lock()
                    .unwrap()
                    .install_operations((read, write, own));
            }
            self.refresh_transport_capabilities(&watcher);
        }
        std::thread::Builder::new()
            .name("asha-event-worker".to_string())
            .spawn(move || {
                for event in rx {
                    if let Some(app) = weak.upgrade() {
                        app.handle_event(&event);
                    }
                }
            })
            .map_err(|e| format!("event worker spawn failed: {e}"))?;
        *self.manager.lock().unwrap() = Some(Arc::clone(&manager));
        *self.manager_slot.lock().unwrap() = Some(manager.clone());
        Ok(manager)
    }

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
                if let Err(reject) = self.combiner.lock().unwrap().set_latencies(
                    l1,
                    l2,
                    self.make_backend().as_mut(),
                ) {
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
            && !self.combiner.lock().unwrap().is_running()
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
    fn combiner_running(&self) -> bool {
        self.combiner_enabled && self.combiner.lock().unwrap().is_running()
    }

    /// Whether the hardware-volume bridge may run RIGHT NOW: the mode
    /// is `hardware` and the native backend was selected. The SURFACE
    /// differs by topology (see [`Self::hw_volume_surface`]): the
    /// direct topology watches the application's own `asha_(hisync)`
    /// node; the combined topology watches the COMBINED sink — the
    /// node GNOME's slider actually drives. The combiner is NOT an
    /// exclusion anymore: one request on the combined surface fans
    /// out to BOTH aids' GATT volumes through the same dispatch, and
    /// the unity guard keeps the loopback software gain untouched.
    #[cfg(feature = "pipewire")]
    fn hw_volume_allowed(&self) -> bool {
        self.output_volume.mode() == crate::app::combined_output::VolumeMode::Hardware
            && self.routing.native_events
    }

    /// The sink surface the bridge watches: the combiner's combined
    /// sink when the combined topology runs (the slider's node), else
    /// the direct topology's `asha_(hisync)` node. A topology
    /// transition changes the watched NAME — the bridge is restarted
    /// so the watch follows the live node.
    #[cfg(feature = "pipewire")]
    fn hw_volume_surface(&self) -> Option<String> {
        if self.combiner_running() {
            Some(self.combiner.lock().unwrap().comb.name.clone())
        } else {
            self.device_lifecycle
                .lock()
                .unwrap()
                .any_identity()
                .map(|identity| format!("asha_{:x}", identity.hi_sync_id))
        }
    }

    /// Start (or restart) the hardware-volume bridge on the current
    /// sink surface. No-op when the gate (see [`Self::hw_volume_allowed`])
    /// refuses; the refusal is logged ONCE per transition, not per tick.
    #[cfg(feature = "pipewire")]
    fn hw_volume_ensure(self: &Arc<Self>) {
        if !self.hw_volume_allowed() {
            // Tear down an existing bridge only when the MODE or the
            // BACKEND withdrew (never for a topology change): the
            // watch, the publications and the GATT dispatch intent
            // stop; the LAST confirmed volume stays applied in the
            // aids and the software path resumes untouched.
            let mut slot = self.hw_volume.lock().unwrap();
            if slot.take().is_some() {
                self.device_lifecycle.lock().unwrap().hw_volume = None;
                self.logger.warn(
                    "[VOL-BRIDGE] hardware volume bridge stopped (the mode is no longer \
                     hardware, or the native backend was lost); the software volume path \
                     resumes unchanged",
                );
            }
            return;
        }
        let surface = match self.hw_volume_surface() {
            Some(surface) => surface,
            None => return, // no sink node yet; retried at the next hook
        };
        let mut slot = self.hw_volume.lock().unwrap();
        // A topology transition (direct <-> combined) changes the
        // watched node: restart the bridge so the watch follows it.
        if let Some(bridge) = slot.as_ref() {
            if bridge.surface() != surface {
                self.logger.info(&format!(
                    "[VOL-BRIDGE] sink surface moved to {surface}; restarting the watch"
                ));
                slot.take();
                self.device_lifecycle.lock().unwrap().hw_volume = None;
            }
        }
        if slot.is_some() {
            return; // already watching the right surface
        }
        // The bridge's device set: the lifecycle registry's
        // GATT-verified identities (mac -> last applied byte from the
        // volume state). The set is TOPOLOGY-INDEPENDENT: both aids
        // are dispatched in either topology.
        let Some(transport) = self.routing.native_handle.as_ref() else {
            // No native transport (legacy backend selected at runtime):
            // the software path continues — the documented fallback.
            return;
        };
        let devices: Vec<(String, i8)> = {
            let lifecycle = self.device_lifecycle.lock().unwrap();
            let last = self.coordinator.last_volume();
            lifecycle
                .identity_macs()
                .into_iter()
                .map(|mac| {
                    // The persisted/last applied byte (ASHA.SINK_
                    // VOLUME through VolumeSync), -1 (0xff) when none.
                    let byte = last.unwrap_or(0xff) as i8;
                    (mac, byte)
                })
                .collect()
        };
        if devices.is_empty() {
            return; // nothing connected yet; retried at the next hook
        }
        match crate::app::hw_volume_bridge::HardwareVolumeBridge::start(
            transport.clone(),
            &surface,
            &devices,
            Arc::clone(&self.hw_volume_host),
            Logger::new("VOL-BRIDGE"),
        ) {
            Ok(bridge) => {
                *slot = Some(Arc::clone(&bridge));
                // The lifecycle registry's participant set follows the
                // bridge: a DeviceRemoved event removes the device from
                // the volume group too.
                self.device_lifecycle.lock().unwrap().hw_volume = Some(Arc::clone(&bridge));
                let topology = if self.combiner_running() {
                    "combined"
                } else {
                    "direct"
                };
                self.logger.info(&format!(
                    "[VOL-BRIDGE] hardware volume bridge active on {surface} ({topology} \
                     topology, {} device(s)); GNOME's sink-volume slider now drives the ASHA \
                     GATT volume on BOTH aids with software gain pinned at unity",
                    devices.len()
                ));
            }
            Err(e) => {
                // A not-yet-exported node (the combiner or the sink is
                // still attaching) is the normal early-life case: the
                // next hook retries. If the node NEVER appears the
                // bridge stays down and the software path continues —
                // the documented fallback.
                self.logger.debug(&format!(
                    "[VOL-BRIDGE] bridge start on {surface} deferred: {e}"
                ));
            }
        }
    }

    /// Feed one sink Change broadcast to the bridge (the run loop's
    /// event drain): only the watched surface's events matter.
    #[cfg(feature = "pipewire")]
    fn hw_volume_on_event(self: &Arc<Self>, name: &str) {
        let bridge = self.hw_volume.lock().unwrap().clone();
        if let Some(bridge) = bridge {
            if bridge.surface() == name {
                bridge.on_sink_event();
            }
        }
    }

    /// Feed the per-output strategy layer with an ASHA output's
    /// capability: the GATT-verified identity implies the ASHA byte
    /// scale and a USABLE hardware volume. Keyed by the ASHA sink
    /// surface the branches route into.
    fn note_output_capability_asha(&self, hi_sync_id: u64) {
        use crate::app::combined_output::OutputCapabilityNote;
        let sink = format!("asha_{:x}", hi_sync_id);
        self.output_volume.note_output(
            &sink,
            OutputCapabilityNote {
                category: asha_audio::output_strategy::OutputCategory::Asha,
                usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
                scale: Some((-128, 0, 1)), // the ASHA signed byte
            },
        );
    }

    /// Feed the per-output strategy layer with a NON-ASHA Bluetooth
    /// audio output (Classic A2DP or LE Audio): the sink is the
    /// PipeWire device node BlueZ+PipeWire expose (the target the
    /// routing resolves); the hardware-volume usability comes from
    /// the capability registry's discovery (MediaTransport Volume
    /// property present + acquired, or absent -> software).
    pub fn note_output_capability_bluetooth(
        &self,
        sink: &str,
        category: asha_audio::output_strategy::OutputCategory,
        usability: asha_audio::output_strategy::HardwareVolumeUsability,
        scale: Option<(i32, i32, i32)>,
    ) {
        use crate::app::combined_output::OutputCapabilityNote;
        self.output_volume.note_output(
            sink,
            OutputCapabilityNote {
                category,
                usability,
                scale,
            },
        );
    }

    /// An output left the topology: its capability note and strategy
    /// state go with it (the survivors are untouched).
    pub fn forget_output_capability(&self, sink: &str) {
        self.output_volume.forget_output(sink);
    }

    /// P1.2 — ONE transport-discovery pass: enumerate every BlueZ
    /// MediaTransport1 object (the DETERMINISTIC active-playback
    /// selection per device), classify it (the source-verified UUID
    /// family table: Classic A2DP / BAP unicast / BAP broadcast) and
    /// feed the per-output capability layer.
    ///
    /// P1.4 — the capability note distinguishes PROPERTY presence
    /// from CONTROL availability: a Classic transport with a Volume
    /// property is `PropertyPresent` + `OwnedBySystem` (PipeWire
    /// holds the acquire — the honest P0.3 verdict: software serves
    /// the output, the hardware write is never attempted, never
    /// fabricated); a transport without the property is
    /// `PropertyAbsent` (Unsupported).
    ///
    /// P1.5 — DEPARTURES FIRST: a device whose transports all
    /// vanished loses its capability note, its strategy state, its
    /// generation note, its dispatch mapping AND its serializer lane
    /// (queued writes resolve cancelled; the survivors are
    /// untouched). A discovery FAILURE keeps the previous table (a
    /// transient D-Bus hiccup never clears state).
    fn refresh_transport_capabilities(
        self: &Arc<Self>,
        watcher: &Arc<asha_bluetooth::media_transport::MediaTransportWatcher>,
    ) {
        use asha_audio::output_strategy::{
            ControlAvailability, HardwareVolumeUsability, OutputCategory,
        };
        use asha_bluetooth::media_transport::TransportCategory;
        match watcher.discover_all() {
            Ok(table) => {
                // P1.5 — DEPARTURES FIRST: a MAC whose active-playback
                // transport vanished from the fresh table loses its
                // capability note, its strategy state, its generation
                // note and its dispatch mapping (a late hardware
                // completion for it finds nothing to match). The
                // survivors are untouched.
                let survivors: Vec<String> = table.keys().cloned().collect();
                {
                    let mut registry = self.transport_dispatch.lock().unwrap();
                    for (sink, mac) in registry.snapshot_sinks() {
                        if !survivors.contains(&mac) {
                            registry.forget_sink(&sink);
                            drop(registry);
                            // The output's lane is drained: queued
                            // writes resolve CANCELLED (P0.2 #7).
                            if let Some(serializer) =
                                self.hardware_serializer.lock().unwrap().clone()
                            {
                                serializer.shutdown_lane(&sink);
                            }
                            self.forget_output_capability(&sink);
                            self.logger.info(&format!(
                                "[OUTPUT-VOLUME] transport sink {sink} departed (device {mac} \
                                 gone): capability, strategy state, dispatch mapping and write \
                                 lane dropped"
                            ));
                            registry = self.transport_dispatch.lock().unwrap();
                        }
                    }
                }
                for (mac, info) in &table {
                    let category = match info.category {
                        TransportCategory::ClassicA2dp => OutputCategory::ClassicAudio,
                        TransportCategory::LeAudioUnicast | TransportCategory::LeAudioBroadcast => {
                            OutputCategory::LeAudio
                        }
                        TransportCategory::Unknown => OutputCategory::Unknown,
                    };
                    // P1.3 — THE VERIFIED PIPEWIRE IDENTITY: resolve
                    // the MAC to its ACTUAL playback sink node through
                    // the graph's authoritative device identity
                    // (`device.api = bluez5` + `api.bluez5.address` +
                    // the node's `device.id` edge). The old
                    // `bluez_output.MAC` name-convention guess could
                    // never match WirePlumber's real
                    // `bluez_output.<addr>.<id>` naming — a missing or
                    // AMBIGUOUS resolution is an explicit capability
                    // failure (the output keeps the software strategy
                    // and is reported unverifiable, never a guessed
                    // write target).
                    let resolved = {
                        let mut backend = self.make_backend();
                        backend.resolve_bluez_sink(mac)
                    };
                    #[cfg(feature = "pipewire")]
                    let resolved_node = match &resolved {
                        Ok(Some(names)) if names.len() == 1 => Some(names[0].clone()),
                        _ => None,
                    };
                    let sink = match resolved {
                        Ok(Some(names)) if names.len() == 1 => names[0].clone(),
                        Ok(Some(names)) => {
                            // AMBIGUOUS: more than one playback node
                            // claims this device — an explicit failure,
                            // never an arbitrary pick.
                            self.logger.warn(&format!(
                                "[OUTPUT-VOLUME] {mac} resolves to {} PipeWire playback nodes \
                                 ({}) — ambiguous; the output stays unverifiable and the \
                                 software strategy serves it",
                                names.len(),
                                names.join(", ")
                            ));
                            transport_sink_name(mac)
                        }
                        Ok(None) => {
                            // No verified node: the capability note is
                            // recorded under the transport identity but
                            // marked unverifiable (software serves it).
                            transport_sink_name(mac)
                        }
                        Err(e) => {
                            self.logger.debug(&format!(
                                "[OUTPUT-VOLUME] {mac} PipeWire identity resolution failed: {e}"
                            ));
                            transport_sink_name(mac)
                        }
                    };
                    // P3 — THE PIPEWIRE-MEDIATED DETECTION: probe the
                    // output's PipeWire node ROUTE for the transport
                    // hardware-volume surface (PipeWire 1.4.2 exposes
                    // channelVolumes with the HARDWARE flag + the
                    // read-only volumeStep exactly when the
                    // transport's Volume property is ACTIVE under its
                    // ownership — the source-verified path). When the
                    // surface is there, PipeWire EXECUTES hardware
                    // writes for node-volume requests: the output is
                    // ControlSupported through the pw-node path, and
                    // the route's bounds feed the single scale
                    // authority. When it is not (BAP under BlueZ
                    // 5.79 — no transport Volume property at all; a
                    // hw-volume-quirked device; a suspended route),
                    // the P0.3 verdict stands: OwnedBySystem /
                    // PropertyAbsent, software serves the output.
                    // The route probe runs ONLY on the pipewire
                    // build (the native backend's surface); the
                    // legacy build keeps the P0.3 verdicts.
                    #[cfg(feature = "pipewire")]
                    let pw_mediated = resolved_node.as_ref().is_some_and(|node| {
                        let route = self.routing.native_handle.as_ref().map(|backend| {
                            // Three DISTINCT outcomes, never conflated:
                            // Ok(Some) = the route exists (its flags
                            // decide), Ok(None) = no route surface
                            // (the honest P0.3 absence), Err = the
                            // LOOKUP FAILED (the state is unknown).
                            // The old `.ok().flatten()` folded Err
                            // into absence — a dead backend or a
                            // vanished node was indistinguishable
                            // from a probed, route-less output.
                            backend.read_node_route(node)
                        });
                        match route {
                            // No backend handle at all (the legacy
                            // wiring): the same unknown-state bucket,
                            // quietly (the startup race, not an error).
                            None => false,
                            Some(Ok(maybe)) => {
                                maybe.is_some_and(|r| r.hardware && r.volume_step.is_some())
                            }
                            Some(Err(e)) => {
                                // UNKNOWN STATE: the probe failed. The
                                // architecture's explicit failure
                                // semantics (the same verdict an
                                // ambiguous identity resolution gets:
                                // P1.5/P0.3 — unverifiable, software
                                // serves the output) apply, but the
                                // failure is OBSERVABLE and diagnosable
                                // (node + error), never a silent fold
                                // into "no route".
                                //
                                // The node-removal race (the device
                                // left between resolution and probe)
                                // answers the typed NodeGone variant —
                                // expected churn on every disconnect;
                                // logged at DEBUG. Everything else
                                // (timeout, lost connection) is a real
                                // backend problem: WARN.
                                if matches!(e, asha_audio::pw::PwCallError::NodeGone { .. }) {
                                    self.logger.debug(&format!(
                                        "[OUTPUT-VOLUME] route probe raced the node removal \
                                         ({node}): {e}"
                                    ));
                                } else {
                                    self.logger.warn(&format!(
                                        "[OUTPUT-VOLUME] route probe FAILED for node {node}: \
                                         {e} — the output stays unverifiable and the software \
                                         strategy serves it"
                                    ));
                                }
                                false
                            }
                        }
                    });
                    #[cfg(not(feature = "pipewire"))]
                    let pw_mediated = false;
                    let availability = match (info.has_volume, pw_mediated) {
                        // The transport OWNER exposes an active
                        // hardware-volume surface on the node's route:
                        // application control is SUPPORTED through the
                        // documented node-volume interface.
                        (_, true) => ControlAvailability::ControlSupported,
                        (true, false) => ControlAvailability::OwnedBySystem,
                        (false, false) => ControlAvailability::PropertyAbsent,
                    };
                    let usability = match availability {
                        ControlAvailability::PropertyAbsent => HardwareVolumeUsability::Unsupported,
                        ControlAvailability::ControlSupported => HardwareVolumeUsability::Usable,
                        _ => HardwareVolumeUsability::Unknown,
                    };
                    let scale = if info.has_volume || pw_mediated {
                        Some(info.category.scale_bounds().into_scale())
                    } else {
                        None
                    };
                    // The pw-node scale registration: the publish
                    // surface translates the engine's raw through
                    // THESE bounds (the single authority — the same
                    // bounds the capability note registered).
                    #[cfg(feature = "pipewire")]
                    if pw_mediated {
                        if let Some((_, scales)) = self.pw_dispatcher.lock().unwrap().as_ref() {
                            scales
                                .lock()
                                .unwrap()
                                .insert(sink.clone(), info.category.scale_bounds());
                        }
                    }
                    // The dispatch registry's LIVE sink→MAC mapping
                    // (P1.1: the routed dispatcher resolves through
                    // it at dispatch time).
                    self.transport_dispatch
                        .lock()
                        .unwrap()
                        .note_sink(&sink, mac);
                    self.note_output_capability_bluetooth(&sink, category, usability, scale);
                    if pw_mediated {
                        // P3: the protocol override (pw-node) + the
                        // ControlSupported availability, set together.
                        #[cfg(feature = "pipewire")]
                        self.output_volume.note_pw_mediated(&sink);
                        #[cfg(not(feature = "pipewire"))]
                        {
                            let _ = &sink;
                        }
                    } else {
                        self.output_volume
                            .note_control_availability(&sink, availability);
                    }
                    let generation = self
                        .device_lifecycle
                        .lock()
                        .unwrap()
                        .connection_generation(mac);
                    self.output_volume.note_output_generation(&sink, generation);
                    self.logger.info(&format!(
                        "[OUTPUT-VOLUME] transport {mac} ({}): category {:?}, direction {:?}, \
                         volume property {}, control {} — the software strategy serves it",
                        info.path,
                        info.category,
                        info.direction,
                        if info.has_volume { "present" } else { "absent" },
                        match availability {
                            ControlAvailability::OwnedBySystem => {
                                "owned by the system audio stack"
                            }
                            ControlAvailability::PropertyAbsent => "absent",
                            _ => "unknown",
                        },
                    ));
                }
            }
            Err(e) => {
                // A discovery failure keeps the previous table (a
                // transient D-Bus hiccup never clears state); the
                // next lifecycle event retries.
                self.logger
                    .debug(&format!("[OUTPUT-VOLUME] transport discovery failed: {e}"));
            }
        }
    }

    /// A device (re)connected: the bridge registers it when it is a
    /// new participant, then re-applies its requested byte under the
    /// new connection generation.
    #[cfg(feature = "pipewire")]
    fn hw_volume_on_reconnect(self: &Arc<Self>, mac: &str) {
        let bridge = self.hw_volume.lock().unwrap().clone();
        if let Some(bridge) = bridge {
            let last = self.coordinator.last_volume();
            bridge.on_device_reconnected(mac, last);
        }
    }

    /// A device disconnected for good (removed from the lifecycle
    /// registry's identity set): it leaves the bridge's volume group
    /// — its in-flight operation is dropped (a late completion finds
    /// no state and is stale by construction) and the survivors'
    /// state is untouched.
    #[cfg(feature = "pipewire")]
    #[allow(dead_code)]
    fn hw_volume_on_device_gone(self: &Arc<Self>, mac: &str) {
        let bridge = self.hw_volume.lock().unwrap().clone();
        if let Some(bridge) = bridge {
            bridge.on_device_gone(mac);
        }
    }
    fn main_loop(self: &Arc<Self>, tick: Duration) -> Result<(), String> {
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
            // down until the Restart button).
            if !self.sink.is_running()
                && self.coordinator.sink_needed()
                && self.process_control.respawn_allowed()
            {
                self.logger
                    .warn("ASHA sink died; restarting (recovery poll)");
                self.spawn_sink();
            }
            // APP.DEVICE_LIFECYCLE_LOG : the per-device
            // Lifecycle summary, logged only when it CHANGED.
            if self.device_lifecycle_log {
                if let Some(summary) = self.device_lifecycle.lock().unwrap().summary_if_changed() {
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
                let running = self.combiner.lock().unwrap().is_running();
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
                            self.target_registry.lock().unwrap().on_sink_removed(name);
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
                    let _ = std::thread::Builder::new()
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
                        });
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

    ///: the audio server restarted under us (the `pactl
    /// Subscribe` process died and respawned). The server-side
    /// Modules are all gone: reset the combiner's bookkeeping (no
    /// Unloads — there is nothing to unload on a fresh server) and
    /// Rebuild the topology when the connect preconditions hold.
    fn on_audio_server_restarted(&self) {
        // Debounce: a `pactl subscribe` that dies instantly (pactl on
        // PATH, no server reachable — the CI-like condition) reports a
        // "restart" per respawn; without a settle window each one fires
        // a full topology rebuild, and each rebuild holds the combiner
        // mutex for a whole sink-wait span — starving the main loop
        // (and everything serialized behind that mutex, disconnect
        // handling included). One rebuild per AUDIO.SERVER_REBUILD_
        // SETTLE window is the honest cadence: a REAL restart burst
        // still lands the first rebuild immediately.
        const REBUILD_SETTLE: Duration = Duration::from_secs(15);
        {
            let mut last = self
                .last_server_rebuild
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(at) = *last {
                if at.elapsed() < REBUILD_SETTLE {
                    self.logger.warn(
                        "Audio server restart burst: rebuild already ran within the settle \
                         window; skipping (the topology rebuild is debounced)",
                    );
                    return;
                }
            }
            *last = Some(Instant::now());
        }
        self.logger.warn(
            "Audio server restarted: resetting the pactl module bookkeeping and rebuilding the topology",
        );
        // The combined-output barrier's epochs and gate state died
        // with the connection; the volume probe cache is stale too
        // (the reconstruction re-materializes and re-applies).
        self.dual_barrier.on_routing_restarted();
        self.output_volume.on_routing_restarted();
        //: every resolved runtime id is stale.
        self.target_registry.lock().unwrap().on_server_restarted();
        {
            let mut comb = self.combiner.lock().unwrap();
            comb.reset_server_state();
        }
        // The hardware-volume bridge's watched flag and publications
        // died with the connection: re-watch + re-publish happens on
        // the bridge itself (the next tick's ensure re-creates the
        // bridge entirely when the node was re-exported under a new
        // global id — the watch is keyed by NAME, so re-binding is the
        // honest path).
        #[cfg(feature = "pipewire")]
        {
            let bridge = self.hw_volume.lock().unwrap().clone();
            if let Some(bridge) = bridge {
                bridge.on_server_restarted();
            }
        }
        if self.combiner_runtime_enabled() {
            self.try_start_combiner();
        }
    }

    ///: the foreign-module (zombie) reconciliation —
    /// Modules leaked by a dead manager cannot be observed through
    /// Server events; the slow interval pass reaps them.
    fn zombie_pass(&self) {
        if !self.combiner_runtime_enabled() {
            return;
        }
        let mut comb = self.combiner.lock().unwrap();
        let mut backend = self.make_backend();
        if !backend.supports_module_reconcile() {
            // The native backend has no pactl module semantics: the
            // Zombie pass is a documented no-op instead of an error.
            return;
        }
        let reaped = comb.reconcile_foreign_modules(backend.as_mut());
        if reaped > 0 {
            self.logger.info(&format!(
                "Zombie module reconciliation reaped {reaped} foreign module(s)"
            ));
        }
    }

    fn monitor_pass(&self) {
        let mut comb = self.combiner.lock().unwrap();
        let mut backend = self.make_backend();
        //: refresh the target identities from the same
        // Snapshot and apply the effective names (an unresolved target
        // Keeps its configured name — the legacy exact-match
        // Contract).
        {
            let mut registry = self.target_registry.lock().unwrap();
            for note in registry.refresh(backend.as_mut()) {
                self.logger.info(&format!("[ROUTING] {note}"));
            }
            registry.apply(&mut comb);
        }
        let sinks = backend.list_sinks().unwrap_or_default();
        // The GUI dropdowns' source: the full list (names +
        // descriptions), cached for the model feed.
        *self.sinks_cache.lock().unwrap() = sinks.clone();
        let visible: std::collections::BTreeSet<String> =
            sinks.iter().map(|s| s.name.clone()).collect();
        let decision = comb.monitor_decide(&visible);
        if self.start_concurrent {
            //: the per-side reconcile, concurrently.
            let make = self.backend_factory();
            comb.monitor_apply_dual(&decision, make);
        } else {
            comb.monitor_apply(&decision, backend.as_mut());
        }
        // The reconcile (recovery completion, a routing failure's
        // repair, a branch loss) changes the materialized topology:
        // observe the ACTIVE count again.
        self.observe_sharing_topology(&comb, None);
    }

    /// One per-call backend instance (: every combiner path
    /// Constructs through the routing wiring's factory — the legacy
    /// Backend's `SubprocessRunner` is stateless, so this is
    /// Wire-identical to the legacy shared runner).
    fn make_backend(&self) -> Box<dyn RoutingBackend> {
        (self.routing.make_backend)()
    }

    /// The cloneable factory for the dual paths (per-side threads).
    fn backend_factory(&self) -> impl Fn() -> Box<dyn RoutingBackend> + Send + Sync + Clone {
        let make = Arc::clone(&self.routing.make_backend);
        move || make()
    }

    /// The event-source factory for combiner starts (/):
    /// The native backend's registry events, or the `pactl subscribe`
    /// Subscriber when it is alive (None = the polling fallback).
    fn event_factory(&self) -> Option<Box<dyn EventSourceFactory>> {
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

    fn spawn_sink(self: &Arc<Self>) {
        //: a fresh sink process generation gets its own free
        // First PAUSED (the restart-on-transition rule).
        *self.sink_stream_transitions.lock().unwrap() = Default::default();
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
    fn handle_sink_timeout(&self) {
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
    fn partial_restart(self: &Arc<Self>) -> Result<(), String> {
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
        if self.combiner.lock().unwrap().is_running() {
            let mut comb = self.combiner.lock().unwrap();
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
        let (tx, rx) = std::sync::mpsc::channel::<ManagerEvent>();
        let weak = Arc::downgrade(self);
        new_manager.set_event_callback(move |event: &ManagerEvent| {
            let _ = tx.send(event.clone());
        });
        std::thread::Builder::new()
            .name("asha-event-worker".to_string())
            .spawn(move || {
                for event in rx {
                    if let Some(app) = weak.upgrade() {
                        app.handle_event(&event);
                    }
                }
            })
            .ok();
        *self.manager.lock().unwrap() = Some(Arc::clone(&new_manager));
        *self.manager_slot.lock().unwrap() = Some(new_manager);
        #[cfg(feature = "gui")]
        if let Some(controller) = self.gui_controller() {
            controller.start();
        }
        self.logger.info("Partial restart completed");
        Ok(())
    }

    fn try_start_combiner(&self) {
        let mut comb = self.combiner.lock().unwrap();
        let mut backend = self.make_backend();
        //: resolve the routing targets before starting (a
        // Refresh failure keeps the configured names — the legacy
        // Contract).
        {
            let mut registry = self.target_registry.lock().unwrap();
            for note in registry.refresh(backend.as_mut()) {
                self.logger.info(&format!("[ROUTING] {note}"));
            }
            registry.apply(&mut comb);
        }
        // The CONFIGURED sharing count arms the topology this start
        // materializes (the recovery transition owns the change; the
        // previous topology was stopped by the established lifecycle
        // before this point, never by the GUI callback).
        comb.sharing_count = self.sharing_topology.lock().unwrap().configured();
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
                .lock()
                .unwrap()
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
    fn combiner_runtime_enabled(&self) -> bool {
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
    fn stop_combiner_for_disable(&self) {
        let mut comb = self.combiner.lock().unwrap();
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
    fn observe_sharing_topology(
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
    fn seed_channel_selections(&self) {
        let (chan1, chan2) = {
            let state = self.channel_selection.lock().unwrap();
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
        let _ = std::thread::Builder::new()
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
            });
    }

    fn handle_event(self: &Arc<Self>, event: &ManagerEvent) {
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
            let watcher = self.media_transport.lock().unwrap().clone();
            if let Some(watcher) = watcher {
                self.refresh_transport_capabilities(&watcher);
            }
        }
        for decision in self.coordinator.on_event(event) {
            self.log_decision(&decision);
            match decision {
                Decision::RestartRequested { .. } => self.runtime.request_restart(),
                Decision::ShutdownRequested { .. } => {
                    self.runtime.shutdown_event.set();
                }
                _ => {}
            }
        }
        // Device events reach the bus AFTER the coordinator has applied
        // Them, so every subscriber (the GUI's device list and GATT
        // Readiness) reads the already-updated authoritative state.
        // /the per-device lifecycle record (event-
        // Driven; generation-guarded inside the entry), and the ASHA
        // Side/hi_sync identity, read once at `DeviceReady` through
        // The manager's GATT client — ON THIS WORKER THREAD (manager
        // Calls are sanctioned here, never on the dispatch thread).
        self.device_lifecycle
            .lock()
            .unwrap()
            .on_manager_event(event);
        if let ManagerEvent::DeviceReady { mac, .. } = event {
            if let Some(manager) = self.manager.lock().unwrap().as_ref() {
                if let Some(identity) =
                    crate::app::device_lifecycle::read_asha_identity(manager, mac)
                {
                    self.logger.info(&format!(
                        "[DEVICE] {mac} is the {} side of pair {:x}{}",
                        identity.side.name(),
                        identity.hi_sync_id,
                        if identity.binaural { " (binaural)" } else { "" }
                    ));
                    self.device_lifecycle
                        .lock()
                        .unwrap()
                        .set_identity(identity.clone());
                    // R1: a GATT-VERIFIED identity (the
                    // ReadOnlyProperties read just succeeded) is a
                    // known aid — persisted keyed by (hi_sync_id,
                    // side) so the aid is recognized after a restart
                    // even when its address rotated in between. An
                    // advertisement alone never reaches this point.
                    if let Some(store) = self.known_aids.as_ref() {
                        if store.remember(&identity) {
                            tracing::debug!(
                                "known-aids: remembered {} side of pair {:x} (last seen {mac})",
                                identity.side.name(),
                                identity.hi_sync_id
                            );
                        }
                    }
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
            }
        }
        // The GUI's device-info refresh trigger for the QUIETER BlueZ
        // Property changes (RSSI/battery/alias): DeviceConnected,
        // DeviceDisconnected and DeviceReconnected are published by
        // publish_device_event below; this covers the updates that
        // carry no lifecycle transition.
        if let ManagerEvent::DeviceAdded {
            mac,
            connected,
            rssi,
            advert,
            ..
        } = event
        {
            // Stage C: an UNKNOWN MAC whose ASHA advertisement matches
            // a known aid is the aid under a rotated address. Resolve
            // it (ambiguity rejected — two aids sharing a prefix+side
            // never match) and poke the recovery tracked for the
            // aid's known address. The claim maps the rotated MAC to
            // the aid's identity for the transport's
            // find_current_address fallback. A probable (advert)
            // match never rewrites the STORE: verification stays at
            // DeviceReady's GATT read.
            if let Some(advert) = advert {
                use crate::app::device_lifecycle::Side;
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
                            tracing::info!(
                                "[KNOWN-AIDS] {mac} advertises {} of pair {:x}: \
                                 the known aid {} (a rotated address)",
                                side.name(),
                                aid.hi_sync_id,
                                aid.last_mac
                            );
                            self.known_aids_resolver.claim(
                                aid.hi_sync_id,
                                aid.side,
                                mac,
                                self.observation_hub.generation(),
                            );
                            // Wake the recovery tracked under the
                            // aid's KNOWN address (the worker keyed
                            // by the identity the store holds).
                            if let Some(engine) = self.secondary_reconnect.lock().unwrap().as_ref()
                            {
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
                if let Some(engine) = self.secondary_reconnect.lock().unwrap().as_ref() {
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
        //: device-set changes poke the connection-health
        // Monitor so its pacing re-evaluates at once — a registration
        // While it idles wakes the loop instead of sleeping out the
        // Idle window. The sampling semantics are otherwise
        // Unchanged (MONITOR.ENABLED still gates whether it runs).
        if matches!(
            event,
            ManagerEvent::DeviceAdded { .. } | ManagerEvent::DeviceRemoved { .. }
        ) {
            if let Some(monitor) = self.connection_health.lock().unwrap().as_ref() {
                monitor.poke();
            }
        }
    }

    fn publish_device_event(&self, event: &ManagerEvent) {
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

    /// Wire the forwarding gate + the stream-control engine. The
    /// Engine's GATT writes and its connected-device view go through
    /// The ONE manager and the coordinator's authoritative state — no
    /// Second Bluetooth or audio manager is created.
    fn wire_stream_control(self: &Arc<Self>) {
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
        *self.stream_control.lock().unwrap() = Some(engine);
        *self.gate.lock().unwrap() = gate;
    }

    /// Wire the secondary reconnection engine (`manager.py:889-894`,
    ///): the coordinator dispatches lost secondaries
    /// (RECONN.SECONDARY_ENABLED); the workers reconnect through the
    /// ONE bluetooth manager and share its pair-before-connect gate.
    fn wire_secondary_reconnect(self: &Arc<Self>) {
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
        };
        struct AppReconnectTransport {
            app: std::sync::Weak<Application>,
        }
        impl ReconnectTransport for AppReconnectTransport {
            fn try_connect(&self, mac: &str) -> bool {
                // Connect then verify: connect_device succeeds only on
                // A confirmed Connect (the manager's own path). A
                // failure is CLASSIFIED (Stage B 3.5) with the mgmt
                // evidence the hub holds — log-only: the original
                // error is preserved verbatim, and nothing
                // destructive ever follows from a classification.
                let app = self.app.upgrade();
                let Some(app) = app else { return false };
                let outcome = app.manager().map(|m| m.connect_device(mac));
                match outcome {
                    Some(Ok(())) => true,
                    Some(Err(e)) => {
                        // The full D-Bus error text (the Display of a
                        // MethodError carries name + message),
                        // preserved verbatim alongside the
                        // classification; the classifier matches on
                        // both markers and plain text.
                        let text = e.to_string();
                        let (name, msg) = (text.as_str(), text.as_str());
                        let evidence = app.observation_hub.evidence_for(mac);
                        let failure =
                            asha_bluetooth::auth_failure_classifier::classify_with_evidence(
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
                        // Stage E: the opt-in actor decides on the
                        // classified failure. Without the explicit
                        // opt-in this is None and NOTHING happens —
                        // the log line above is the entire effect.
                        if let Some(policy) = app.bond_recovery.lock().unwrap().as_ref() {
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
                        false
                    }
                    None => false,
                }
            }
            fn device_present(&self, mac: &str) -> bool {
                // A device removed from the manager's map stops the
                // Worker (the Python deviceManager check).
                self.app
                    .upgrade()
                    .and_then(|app| app.manager())
                    .is_some_and(|m| m.devices().iter().any(|d| d.mac.eq_ignore_ascii_case(mac)))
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
        // Stage E: the bond-recovery actor exists ONLY under an
        // explicit opt-in. Default OFF: no actor is built, and the
        // refusal path below can never remove a bond.
        if r.get(
            "RECONN.BOND_RECOVERY_ENABLED",
            asha_config::TypeHint::Bool,
            None,
            None,
            None,
        )
        .as_bool()
        .unwrap_or(false)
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
            self.logger
                .info("[WIRING] bond recovery: ENABLED (opt-in) — fail-closed evidence required");
            *self.bond_recovery.lock().unwrap() = Some(policy);
        } else {
            self.logger.info(
                "[WIRING] bond recovery: disabled (the default) — bonds are never removed automatically",
            );
        }
        self.logger
            .info("[WIRING] Secondary reconnect: RUST engine (asha-bluetooth, native)");
        *self.secondary_reconnect.lock().unwrap() = Some(engine);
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
    fn wire_connection_health(self: &Arc<Self>) {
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
            *self.connection_health.lock().unwrap() = Some(monitor);
        }
    }

    /// Wire the BlueZ device-removal policies (REMOVAL.*,
    /// Removal_policy.py,.2): the backend resolves the
    /// Live manager lazily (the canonical remove path — Disconnect +
    /// Device1.Remove through the ONE manager).
    fn wire_removal_policy(self: &Arc<Self>) {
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
            .info("[WIRING] Removal policy: RUST engine (asha-app, native)");
    }

    fn handle_sink_line(self: &Arc<Self>, line: &SinkLine) {
        if let SinkLine::RingOccupancy { line } = line {
            let ring_regex = self.ring_regex.get_or_init(|| {
                crate::ring::compile_ring_regex(&self.config.resolver, |m| self.logger.warn(m))
            });
            if let Some(stats) = crate::ring::parse_ring_line(ring_regex, line) {
                let (lat1, lat2) = self.runtime.get_latencies();
                let pl = self.packet_loss.lock().unwrap();
                if pl.feed(&stats) {
                    let (n1, n2) = pl.compute_new(lat1, lat2);
                    if (n1, n2) != (lat1, lat2) {
                        self.runtime.set_latencies(n1, n2);
                        if self.combiner_runtime_enabled() {
                            if let Err(reject) = self.combiner.lock().unwrap().set_latencies(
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
                                .lock()
                                .unwrap()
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
                let verdict = self.sink_stream_transitions.lock().unwrap().observe(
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
            let engine = self.stream_control.lock().unwrap().clone();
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

    fn handle_sink_death(self: &Arc<Self>) {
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

    fn log_decision(&self, decision: &Decision) {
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
        // The connection-health monitor stops FIRST: its synthesized
        // Disconnects belong to the running session and must never
        // Race the teardown below (the join is bounded by
        // MONITOR.JOIN_TIMEOUT).
        if let Some(monitor) = self.connection_health.lock().unwrap().take() {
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
            let mut comb = self.combiner.lock().unwrap();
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
        if let Some(engine) = self.stream_control.lock().unwrap().take() {
            engine.shutdown();
        }
        if let Some(engine) = self.secondary_reconnect.lock().unwrap().take() {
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
        if let Some(w) = self.signal_watcher.lock().unwrap().take() {
            w.stop();
        }

        // The forced-exit watchdog: a stuck worker still holding the
        // Process `watchdog_timeout` seconds after the completed
        // Sequence forces the exit.
        if self.shutdown_watchdog_timeout > 0.0 {
            let timeout = self.shutdown_watchdog_timeout;
            std::thread::Builder::new()
                .name("shutdown-watchdog".to_string())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs_f64(timeout));
                    eprintln!(
                        "Process did not exit within {timeout}s of shutdown \
                         (likely a worker thread blocked) - forcing exit."
                    );
                    std::process::exit(exit_code_forced_shutdown());
                })
                .ok();
        }
    }

    fn install_signal_handlers(&self) {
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
                    *self.signal_watcher.lock().unwrap() = Some(w);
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
    fn install_legacy_termination_handlers(&self) {
        self.logger.warn(
            "[WIRING] Signal watcher unavailable: legacy libc::signal handlers              (tick-latency response)",
        );
        let _ = crate::app::signal_watcher::unblock_shutdown_signals();
        unsafe {
            let handler = handle_sig as extern "C" fn(i32);
            libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
            libc::signal(libc::SIGHUP, handler as *const () as libc::sighandler_t);
        }
    }
}

extern "C" fn handle_sig(_sig: i32) {
    SIG_SHUTDOWN.store(true, Ordering::SeqCst);
}

extern "C" fn handle_sigusr1(_sig: i32) {
    SIG_GUI_REOPEN.store(true, Ordering::SeqCst);
}

fn resolver_f64(resolver: &asha_config::ConfigResolver, key: &str, default: f64) -> f64 {
    resolver
        .get(key, asha_config::TypeHint::Float, None, None, None)
        .as_f64()
        .unwrap_or(default)
}

struct AppDeps {
    sharing_topology: Arc<Mutex<crate::app::sharing_topology::SharingTopologyState>>,
    event_bus: Arc<EventBus>,
    output_volume: Arc<crate::app::combined_output::OutputVolumeController>,
    /// The system-mode volume authority (see the App field).
    system_volume: Arc<crate::app::combined_output::SystemVolumeAuthority>,
    manager: Arc<Mutex<Option<Arc<BluetoothManager>>>>,
    sink: Arc<AshaProcessManager>,
    /// The volume choke point: write_volume routes every
    /// Confirmed post-connect write through it.
    volume: Arc<volume_sync::VolumeSync>,
    combiner: Arc<Mutex<Combiner>>,
    ///: the routing-backend wiring (the factory the
    /// Combiner paths construct their backends through).
    routing: Arc<RoutingWiring>,
    ///: the routing targets' identity registry.
    target_registry: Arc<Mutex<TargetPair>>,
    /// /the per-device lifecycle registry (fed by the
    /// Dual-start reports).
    device_lifecycle: Arc<Mutex<DeviceLifecycleRegistry>>,
    /// Stage D: ASHA.RUST_SINK_PRESERVE (computed once at wiring —
    /// the coordinator reads policies, not the registry).
    sink_preserve: bool,
    ///: the concurrent dual paths + required sides.
    start_concurrent: bool,
    start_min_sides: usize,
    combiner_enabled: bool,
    ///: the long-lived `pactl subscribe` subscription the
    /// Event-driven combiner start rides.
    pulse_sub: Option<Arc<asha_audio::pulse_subscribe::PulseSubscriber>>,
    runtime: Arc<RuntimeState>,
    logger: Logger,
    sink_wait_timeout: f64,
    sink_poll_interval: f64,
    secondary_reconnect:
        Arc<Mutex<Option<Arc<asha_bluetooth::reconnect::SecondaryReconnectionManager>>>>,
    /// APP.REMOVE_ON_TIMEOUT (connector.py:406-407): a direct backend
    /// Removal at the failure decision point (default off).
    remove_on_timeout: bool,
    /// APP.PAIR_TRUST_ALL / APP.PAIR_TRUST_MACS: who the post-connect
    /// Trust step may touch.
    pair_trust: crate::pair_trust::PairTrustPolicy,
    /// (APP.PRE_CONNECT_DELAY, APP.PRE_CONNECT_POLL_INTERVAL) seconds:
    /// The connector's interruptible settle sleep before each attempt.
    pre_connect_delay: (f64, f64),
    /// RETRY.VOLUME_* (retry_policy.py, the third engine policy): the
    /// Volume poke's retry budget — same counting contract as the
    /// ASHA-CONTROL start/stop policies.
    volume_retry: asha_bluetooth::settings::OperationRetrySettings,
    /// APP.CONNECT_MAX_RETRIES (connector.py): additional connect
    /// Attempts after the first failure within one dispatch.
    connect_max_retries: u32,
    /// BT.PAIR_BEFORE_CONNECT (default False): pair before connecting.
    pair_before_connect: bool,
}

/// The shared observation: the ACTIVE count from the combiner's
/// materialized branches, the error bookkeeping, and whether the
/// state changed enough to warrant a GUI refresh.
fn observe_topology_state(
    state: &Mutex<crate::app::sharing_topology::SharingTopologyState>,
    comb: &asha_audio::combiner::Combiner,
    error: Option<String>,
) -> bool {
    let active = comb.active_shared_outputs();
    let mut state = state.lock().unwrap();
    state.observe_active(active);
    let had_error = error.is_some();
    if let Some(message) = error {
        state.set_error(message);
    }
    state.pending() || had_error
}

/// Surface the route probe's diagnostic state on the event bus, once
/// per distinct outcome: a NEW failure publishes
/// [`Event::RouteProbeDegraded`] with the user-readable notice and
/// the observation epoch; a REPEAT of the same failure does not
/// re-publish (the anti-spam guard — the notice stays visible through
/// the GUI's model, the log already carries the repeat); a probe that
/// became healthy again publishes the empty-message event so the GUI
/// clears the notice. Called right after every
/// [`crate::app::combined_output::SystemVolumeAuthority::
/// observe_and_mirror`] pass, on the observation's own worker thread
/// (never the GUI thread, never the run loop).
fn publish_route_probe_notice(
    bus: &asha_core::EventBus,
    authority: &crate::app::combined_output::SystemVolumeAuthority,
) {
    let epoch = authority.epoch();
    match authority.probe_diagnostic() {
        Some(d) if !d.published => {
            authority.mark_probe_diagnostic_published();
            bus.publish(&asha_core::events::Event::RouteProbeDegraded {
                message: d.message,
                epoch,
            });
        }
        _ => {}
    }
}

impl CoordinatorDeps for AppDeps {
    fn connect(&self, mac: &str) -> bool {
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
            let _ = self
                .manager
                .lock()
                .unwrap()
                .as_ref()
                .map(|m| m.pair_device(mac));
        }
        // APP.CONNECT_MAX_RETRIES (connector.py): one initial attempt
        // Plus at most N additional within this dispatch (the default
        // 2 matches the Python); a shutdown or an established
        // Connection ends the loop early. Each retry re-runs the
        // Settle sleep (the Python's attempts are full attempts).
        for attempt in 0..=self.connect_max_retries {
            if attempt > 0 {
                self.logger.debug(&format!(
                    "APP.CONNECT_MAX_RETRIES: retrying {mac} (attempt {} of {})",
                    attempt + 1,
                    self.connect_max_retries + 1
                ));
                if delay > 0.0 {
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
            }
            if self
                .manager
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|m| m.connect_device(mac).ok())
                .is_some()
            {
                return true;
            }
            // Connector.py:1794-1810: a terminal NOT-AVAILABLE verdict
            // ENDS the attempt loop — every further retry is a
            // Guaranteed failure (the classification stays set for the
            // Guarded decision point, where REMOVAL.ON_CONNECT_FAILURE
            // Consumes it).
            if self
                .manager
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|m| m.is_terminal_not_available(mac))
            {
                self.logger.info(&format!(
                    "APP.CONNECT_MAX_RETRIES: {mac} is terminally not available; \
                     ending the connect dispatch (REMOVAL.ON_CONNECT_FAILURE applies)"
                ));
                break;
            }
            if SIG_SHUTDOWN.load(Ordering::SeqCst) || self.runtime.shutdown_event.is_set() {
                return false;
            }
        }
        false
    }
    fn take_terminal_not_available(&self, mac: &str) -> bool {
        // Connector.py:418-420: consume the terminal classification
        // At the failure decision point.
        self.manager
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|m| m.take_terminal_not_available(mac))
    }
    fn remove_on_timeout_if_enabled(&self, mac: &str) {
        // Connector.py:406-407: a DIRECT backend removal — never the
        // Policy register.
        if self.remove_on_timeout {
            if let Some(m) = self.manager.lock().unwrap().as_ref() {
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
            .lock()
            .unwrap()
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
                .lock()
                .unwrap()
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
        self.combiner_enabled && self.combiner.lock().unwrap().is_running()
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
        if self.combiner.lock().unwrap().is_running() {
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
        std::thread::Builder::new()
            .name("asha-audio-start".into())
            .spawn(move || {
                let mut comb = combiner.lock().unwrap();
                //: resolve the routing targets first (a
                // Refresh failure keeps the configured names).
                {
                    let mut backend = backend_factory();
                    let mut registry = target_registry.lock().unwrap();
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
                    device_lifecycle.lock().unwrap().on_routing_report(&report);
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
                            let reg = volume_target_registry.lock().unwrap();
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
            })
            .is_ok()
    }
    fn combiner_stop(&self) -> bool {
        let mut comb = self.combiner.lock().unwrap();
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
        match self.secondary_reconnect.lock().unwrap().as_ref() {
            Some(engine) => engine.start(mac, name),
            None => false,
        }
    }
    fn log(&self, level: u8, message: &str) {
        logging::log(level, message);
    }
}

/// The combiner starts' sleep (shared by the sequential and dual
/// Paths; `Sync` because the dual side threads share it).
fn sleep_secs(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

fn build_combiner(
    resolver: &asha_config::ConfigResolver,
    routing_mode: asha_audio::routing::RoutingMode,
) -> Arc<Mutex<Combiner>> {
    let get_str = |key: &str, default: &str| {
        resolver
            .get(key, asha_config::TypeHint::Str, None, None, None)
            .as_str()
            .unwrap_or(default)
            .to_string()
    };
    let (lat1, lat2) = audio_latencies(resolver);
    let mut topology = Topology {
        sink1: get_str("AUDIO.SINK1", "asha_null"),
        sink2: get_str("AUDIO.SINK2", "bt_null"),
        target1: get_str("AUDIO.TARGET1", "asha_sink"),
        target2: get_str("AUDIO.TARGET2", "bt_sink"),
        desc1: get_str("AUDIO.DESC1", "ASHA Null"),
        desc2: get_str("AUDIO.DESC2", "BT Null"),
        desc3: get_str("AUDIO.DESC3", "Combined"),
        comb: get_str("AUDIO.COMB", "combined_asha"),
        chan1: get_str("AUDIO.CHAN1", "both"),
        chan2: get_str("AUDIO.CHAN2", "both"),
        channel_map_left: get_str("AUDIO.CHANNEL_MAP_LEFT", "front-left"),
        channel_map_right: get_str("AUDIO.CHANNEL_MAP_RIGHT", "front-right"),
        loopback_volume: get_str("AUDIO.LOOPBACK_VOLUME", ""),
        take_default: resolver
            .get(
                "AUDIO.COMBINER_TAKE_DEFAULT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(true),
    };
    //: apply the audio routing mode to the per-side channel
    // Selection (Legacy keeps the configured chan1/chan2 values).
    topology.with_routing_mode(routing_mode);
    Arc::new(Mutex::new(Combiner::new(
        topology,
        PactlProtocol::default(),
        lat1,
        lat2,
    )))
}

fn audio_latencies(resolver: &asha_config::ConfigResolver) -> (i64, i64) {
    let lat1 = resolver
        .get("AUDIO.LAT1", asha_config::TypeHint::Int, None, None, None)
        .as_i64()
        .unwrap_or(34);
    let lat2 = resolver
        .get("AUDIO.LAT2", asha_config::TypeHint::Int, None, None, None)
        .as_i64()
        .unwrap_or(0);
    (
        lat1.clamp(LATENCY_MIN, LATENCY_MAX),
        lat2.clamp(LATENCY_MIN, LATENCY_MAX),
    )
}

fn packet_loss_settings(resolver: &asha_config::ConfigResolver) -> PacketLossSettings {
    let get_bool = |key: &str, default: bool| {
        resolver
            .get(key, asha_config::TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(default)
    };
    let get_int = |key: &str, default: i64| {
        resolver
            .get(key, asha_config::TypeHint::Int, None, None, None)
            .as_i64()
            .unwrap_or(default)
    };
    PacketLossSettings {
        enabled: get_bool("PL.ENABLED", false),
        threshold: get_int("PL.THRESHOLD", 3).max(0) as u32,
        step: get_int("PL.STEP", 5),
        max_latency: get_int("PL.MAX_LATENCY", 200),
        reset_on_reconnect: get_bool("PL.RESET_ON_RECONNECT", true),
        affect_sink: match get_str_lc(resolver, "PL.AFFECT_SINK", "asha").as_str() {
            "bt" => asha_audio::packet_loss::AffectSink::Bt,
            "both" => asha_audio::packet_loss::AffectSink::Both,
            _ => asha_audio::packet_loss::AffectSink::Asha,
        },
        cooldown: resolver_f64(resolver, "PL.COOLDOWN", 2.0),
        history_size: get_int("PL.HISTORY_SIZE", 50).max(1) as usize,
        detection_mode: if get_str_lc(resolver, "PL.DETECTION_MODE", "drift_spike") == "simple" {
            asha_audio::packet_loss::DetectionMode::Simple
        } else {
            asha_audio::packet_loss::DetectionMode::DriftSpike
        },
        drift_limit: resolver_f64(resolver, "PL.DRIFT_LIMIT", 6.0),
        spike_threshold: resolver_f64(resolver, "PL.SPIKE_THRESHOLD", 20.0),
        spike_count: get_int("PL.SPIKE_COUNT", 2).max(0) as u32,
        reconnect_on_loss: get_bool("PL.RECONNECT_ON_LOSS", false),
        reconnect_loss_count: get_int("PL.RECONNECT_LOSS_COUNT", 3).max(0) as u32,
        sustained_loss_seconds: resolver_f64(resolver, "PL.SUSTAINED_LOSS_SECONDS", 5.0),
        reconnect_when_maxed_out: get_bool("PL.RECONNECT_WHEN_MAXED_OUT", false),
        reset_on_manual_adjust: get_bool("PL.RESET_ON_MANUAL_ADJUST", true),
    }
}

/// RETRY.VOLUME_* — the GATT volume write retry policy (defaults:
/// disabled, max 0, delay 1 s, uncertain never), read like the
/// start/stop twins. ONE constructor shared by the coordinator's
/// `write_volume` deps AND the hardware-volume bridge host — the two
/// volume write paths must never diverge on retry behavior.
fn volume_retry_settings(
    resolver: &asha_config::ConfigResolver,
) -> asha_bluetooth::settings::OperationRetrySettings {
    let getb = |key: &str, default: bool| {
        resolver
            .get(key, asha_config::TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(default)
    };
    let geti = |key: &str, default: i64| {
        resolver
            .get(key, asha_config::TypeHint::Int, None, None, None)
            .as_i64()
            .unwrap_or(default)
    };
    asha_bluetooth::settings::OperationRetrySettings {
        enabled: getb("RETRY.VOLUME_ENABLED", false),
        max_retries: Some(geti("RETRY.VOLUME_MAX_RETRIES", 0).max(0) as u32),
        unlimited: getb("RETRY.VOLUME_UNLIMITED", false),
        // The volume retry pacing goes through the DELAYS.OFF master
        // like every other deliberate wait (RETRY.VOLUME_DELAY_S is on
        // the forced list).
        delay_s: crate::delays::seconds(resolver, "RETRY.VOLUME_DELAY_S", 1.0),
        on_uncertain: match resolver
            .get(
                "RETRY.VOLUME_ON_UNCERTAIN",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
        {
            Some("retry") => "retry",
            _ => "never",
        },
    }
}

fn get_str_lc(resolver: &asha_config::ConfigResolver, key: &str, default: &str) -> String {
    resolver
        .get(key, asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .unwrap_or(default)
        .to_lowercase()
}

fn lock_config_from(resolver: &asha_config::ConfigResolver) -> LockConfig {
    let (lat1, lat2) = audio_latencies(resolver);
    let get_list = |key: &str| {
        resolver
            .get(key, asha_config::TypeHint::List, None, None, None)
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    LockConfig {
        flush_delay: resolver_f64(resolver, "LOCK.FLUSH_DELAY", 0.1),
        persist_latencies: get_bool_via(resolver, "PERSIST.LATENCIES_ENABLED", true),
        persist_volumes: get_bool_via(resolver, "PERSIST.VOLUMES_ENABLED", true),
        lat1_default: lat1,
        lat2_default: lat2,
        // ----: the LOCK.* family (previously the struct's
        // ---- hardcoded defaults; core/lock.py consumes each).
        version: get_str_via(resolver, "LOCK.VERSION", "3.0"),
        state_tmp_suffix: get_str_via(resolver, "LOCK.STATE_TMP_SUFFIX", ".tmp"),
        flush_thread_join_timeout: resolver_f64(resolver, "LOCK.FLUSH_THREAD_JOIN_TIMEOUT", 2.0)
            .max(0.0),
        state_encoding: get_str_via(resolver, "LOCK.STATE_ENCODING", "utf-8"),
        // LOCK.DIR_PERMS, the same value prepare_lock_dir applied to the
        // Directory: a start that has to recreate a vanished directory
        // Gives it the configured mode.
        dir_perms: crate::config::lock_dir_perms(resolver),
        // LOCK.PERMS is octal TEXT ("0o600") with the integer
        // LOCK.FALLBACK_PERMS on parse failure (lock.py:65).
        perms: resolver
            .get("LOCK.PERMS", asha_config::TypeHint::Str, None, None, None)
            .as_str()
            .and_then(|t| u32::from_str_radix(t.trim_start_matches("0o"), 8).ok())
            .unwrap_or_else(|| resolver_f64(resolver, "LOCK.FALLBACK_PERMS", 384.0) as u32),
        mark_restart_flag: get_bool_via(resolver, "LOCK.MARK_RESTART_FLAG", true),
        remove_on_exit: get_bool_via(resolver, "LOCK.REMOVE_ON_EXIT", true),
        gui_reopen_signal_name: get_str_via(resolver, "LOCK.GUI_REOPEN_SIGNAL", "SIGUSR1"),
        gui_reopen_signum: 10, // SIGUSR1 (the LOCK.GUI_REOPEN_SIGNAL name's number)
        env_lock_fd_key: get_str_via(resolver, "ENV.LOCK_FD_KEY", "_ASHA_LOCK_FD"),
        env_lock_path_key: get_str_via(resolver, "ENV.LOCK_PATH_KEY", "_ASHA_LOCK_PATH"),
        cleanup: asha_core::lock::CleanupSettings {
            // LOCK.CLEANUP_COMMAND_TIMEOUT (10.0). The pactl command
            // Identity itself is the struct's pinned default (no
            // Registry key carries it).
            cleanup_command_timeout: resolver_f64(resolver, "LOCK.CLEANUP_COMMAND_TIMEOUT", 10.0)
                .max(0.0),
            ..asha_core::lock::CleanupSettings::default()
        },
        // The stale-owner guards (core/lock.py:302-324): who gets
        // SIGTERM'd as a stale owner is a SAFETY decision and must be
        // Configurable.
        stale_owner: asha_core::lock::StaleOwnerSettings {
            pid_reuse_threshold: resolver_f64(resolver, "LOCK.PID_REUSE_THRESHOLD", 1.0).max(0.0),
            owner_cmdline_markers: {
                let m = get_list("LOCK.OWNER_CMDLINE_MARKERS");
                if m.is_empty() {
                    vec!["asha_manager".to_string()]
                } else {
                    m
                }
            },
            owner_cmdline_suffixes: {
                let sfx = get_list("LOCK.OWNER_CMDLINE_SUFFIXES");
                if sfx.is_empty() {
                    vec!["__main__.py".to_string()]
                } else {
                    sfx
                }
            },
            cleanup_signum: 15,
            cleanup_signal_name: get_str_via(resolver, "CLEANUP.SIGNAL", "SIGTERM"),
        },
    }
}

fn get_str_via(resolver: &asha_config::ConfigResolver, key: &str, default: &str) -> String {
    resolver
        .get(key, asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .unwrap_or(default)
        .to_string()
}

fn get_bool_via(resolver: &asha_config::ConfigResolver, key: &str, default: bool) -> bool {
    resolver
        .get(key, asha_config::TypeHint::Bool, None, None, None)
        .as_bool()
        .unwrap_or(default)
}

/// The FALLBACK sink identity for one transport device (P1.3): the
/// verified identity is the graph-resolved node name
/// (`resolve_bluez_sink` — the device global's
/// `api.bluez5.address` + the node's `device.id` edge). This MAC-
/// derived fallback is used ONLY when the verified resolution is
/// missing or ambiguous: it keys the capability/dispatch bookkeeping
/// so a later refresh can replace it, and an output living on the
/// fallback is explicitly NOT a verified write target (the software
/// strategy serves it; no hardware write is dispatched). It is NOT
/// a guess about a node's existence — WirePlumber names real nodes
/// `bluez_output.<addr>.<device-id>`, which this prefix never
/// claimed to match.
pub fn transport_sink_name(mac: &str) -> String {
    format!("bluez_output.{}", mac.replace(':', "_"))
}

/// The scale-bounds tuple helper (the note's (min, max, step)).
trait ScaleBoundsExt {
    fn into_scale(self) -> (i32, i32, i32);
}
impl ScaleBoundsExt for (i32, i32) {
    fn into_scale(self) -> (i32, i32, i32) {
        (self.0, self.1, 1)
    }
}

/// Translate a device raw value onto the linear 0.0..=1.0 scale the
/// PipeWire node-volume publication carries, REFUSING invalid
/// scales (the pw-publish path's scale authority).
///
/// A degenerate range (`max <= min`) or a non-finite bound is a
/// configuration/probe error: it is answered with `Err` — the caller
/// refuses the hardware write (the previous valid volume state
/// stands; the device's own level governs) — NEVER with a
/// substitute volume. The old behavior returned `1.0` (the AVRCP
/// maximum) for every degenerate range, silently requesting full
/// volume.
///
/// The arithmetic is overflow-safe: the span and offsets are widened
/// to `f64` before the division, and the result is clamped into
/// 0.0..=1.0 (a raw outside the bounds maps onto the nearest end,
/// never to an out-of-range linear).
#[cfg(feature = "pipewire")]
pub fn raw_to_linear(sink: &str, raw: i32, min: i32, max: i32) -> Result<f32, String> {
    let invalid = |why: &str| {
        Err(format!(
            "invalid hardware volume scale for {sink}: min={min}, max={max} ({why}); \
             the hardware write is refused and the previous valid volume state stands"
        ))
    };
    if max <= min {
        return invalid(if max == min {
            "empty range (max == min)"
        } else {
            "inverted range (max < min)"
        });
    }
    // i32 -> f64 is exact (f64 holds every i32); the span is a
    // positive i64 difference computed without overflow.
    let span = (max as i64 - min as i64) as f64;
    let offset = (raw as i64 - min as i64) as f64;
    let linear = (offset / span).clamp(0.0, 1.0);
    // f64 -> f32 of a clamped [0,1] value is always finite.
    Ok(linear as f32)
}
