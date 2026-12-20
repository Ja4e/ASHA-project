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
use asha_audio::combiner::{Combiner, PactlProtocol};
use asha_audio::packet_loss::PacketLossAdjuster;
use asha_audio::pulse_subscribe::{EventSourceFactory, PulseEventKind, PulseEventSource};
use asha_audio::routing::RoutingBackend;
use asha_bluetooth::gatt::WriteResult;
use asha_bluetooth::manager::{BluetoothManager, ManagerEvent, ManagerSettings};
use asha_core::event_bus::EventBus;
use asha_core::lock::{AcquireFailure, ProcessLockManager};
use asha_core::poison::PoisonPolicy;
use asha_core::state::RuntimeState;

use crate::config::{load_config, lock_paths, BootstrapConfig, ConfigError};
use crate::coordinator::{manager_settings, Coordinator, CoordinatorDeps, Decision, Policy};
use crate::logging::{self, Logger};
use crate::persistence::{
    load_latencies_from_config, save_latencies_to_config, LatencyConfigSaver,
    LatencyPersistenceSettings,
};
use crate::sink::{AshaProcessManager, SinkLine, SpawnEvents};
use config_helpers::{
    audio_latencies, build_combiner, get_bool_via, lock_config_from, packet_loss_settings,
    resolver_f64, volume_retry_settings,
};

pub mod combined_output;

mod bootstrap;
mod combiner_control;
mod config_helpers;
mod coordinator_deps;
mod event_handlers;
mod hardware_wiring;
mod lifecycle;
mod process_lifecycle;
mod run_loop;
mod setup;
mod subsystem_wiring;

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
/// The startup wiring-parity table (extracted from `bootstrap`, T8):
/// the complete subsystem map of the Python manager's architecture.
/// Logging-only change (the INFO flood cleanup): normal startup now
/// prints ONE concise INFO line — the operational identity a user
/// scanning a log needs — and the full parity table moved to DEBUG,
/// where it is preserved verbatim (same 13 lines, same order) for
/// diagnostics. Pure logging — no state, no ordering constraints.
fn log_wiring_table(logger: &Logger) {
    logger.debug("[WIRING] Configuration engine: RUST registry (asha-config; canonical/legacy keys, validation, profiles)");
    logger.debug(
        "[WIRING] Process lock: RUST lock manager (asha-app; PID lock file + dirty-flag release)",
    );
    logger.debug("[WIRING] Event bus: RUST channels + shared async loop (asha-app; serial manager-event worker)");
    logger.debug("[WIRING] Bluetooth scanner: RUST monitor (asha-bluetooth; Added-time name-match dispatch, both ObjectManager layouts)");
    logger.debug("[WIRING] Bluetooth discovery: RUST session machine (asha-bluetooth; owned StartDiscovery/StopDiscovery)");
    logger.debug("[WIRING] GATT client: RUST engine (asha-bluetooth; D-Bus backend, volume pokes on streaming)");
    logger.debug("[WIRING] Pair gate: RUST policy (asha-bluetooth; fail-open/fail-closed on unknown pairing state)");
    logger.debug("[WIRING] ASHA sink lifecycle: RUST state machine (asha-app sink; PTY spawn + reader + persist/restart)");
    logger.debug("[WIRING] ASHA sink process: RUST native asha-sink-app (asha-sink + asha-sink-app; G.722, threaded buffer)");
    logger.debug("[WIRING] Stream control: RUST ASHA-CONTROL engine (asha-app; streaming-transition volume sequence)");
    logger.debug("[WIRING] Connection health: RUST monitor (asha-app; MONITOR.* TTL/loss-confirmation poll over the D-Bus verify path, reports through the disconnect channel)");
    logger.debug("[WIRING] Latency persistence: RUST store (asha-app; lat1/lat2 restore)");
    logger.debug("[WIRING] Manual GATT (GTK): RUST request queue (asha-app + asha-gui; queued volume writes)");
}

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
    /// it acts ONLY on evidence-backed MissingKey failures (a bond
    /// whose peer demonstrably lost the key cannot be repaired any
    /// other way; every other class keeps the bond). Default ON
    /// (RECONN.BOND_RECOVERY_ENABLED): without it a hearing aid that
    /// lost its key fails every reconnect with AuthenticationTimeout
    /// forever. Fail-closed evidence validation, once per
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
    /// First-run/setup candidate store + selection/confirmation state.
    setup: Arc<Mutex<setup::SetupState>>,
    /// Live configured device identity lists (names or MAC addresses).
    configured_devices: Arc<Mutex<setup::ConfiguredDevices>>,
    /// The single shared manual-pairing workflow (used by
    /// `--manual-pairing`/`APP.MANUAL_PAIRING` connection dispatch and
    /// by the first-run GUI setup confirmation; one-attempt-per-MAC
    /// state is shared across both).
    manual_pairing: Arc<manual_pairing::ManualPairingWorkflow>,
    /// APP.PAIR_TRUST_ALL / APP.PAIR_TRUST_MACS snapshot.
    pair_trust: crate::pair_trust::PairTrustPolicy,
    /// Owned setup worker JoinHandles (pair/save, diagnostics):
    /// shutdown cancels and joins them (no detached setup threads).
    setup_workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// The single serialized setup discovery action worker (FIFO
    /// queue; stale-generation guarded).
    setup_discovery_worker: Mutex<Option<setup::SetupDiscoveryWorker>>,
    /// Serializes setup discovery intent generation + enqueue so
    /// concurrent API callers cannot enqueue in a different order than
    /// the generations assigned to their actions.
    setup_discovery_action_lock: Mutex<()>,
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
    /// The live manager (None before run starts it).
    pub fn manager(&self) -> Option<Arc<BluetoothManager>> {
        self.manager.lock_recover().clone()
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
        self.sync_manager_device_filters(&manager);
        // Seed the coordinator's authoritative adapter state BEFORE any
        // replayed manager event runs (an adapter that is initially OFF
        // must suppress Connect/recovery immediately).
        let adapter_snapshot = manager.adapter_power_snapshot();
        for decision in self
            .coordinator
            .on_adapter_power_changed(adapter_snapshot.state, adapter_snapshot.generation)
        {
            self.apply_coordinator_decision(decision);
        }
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
            *self.media_transport.lock_recover() = Some(Arc::clone(&watcher));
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
                    .lock_recover()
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
        *self.manager.lock_recover() = Some(Arc::clone(&manager));
        *self.manager_slot.lock_recover() = Some(manager.clone());
        Ok(manager)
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
        self.target_registry.lock_recover().on_server_restarted();
        {
            let mut comb = self.combiner.lock_recover();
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
            let bridge = self.hw_volume.lock_recover().clone();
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
        let mut comb = self.combiner.lock_recover();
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
        let mut comb = self.combiner.lock_recover();
        let mut backend = self.make_backend();
        //: refresh the target identities from the same
        // Snapshot and apply the effective names (an unresolved target
        // Keeps its configured name — the legacy exact-match
        // Contract).
        {
            let mut registry = self.target_registry.lock_recover();
            for note in registry.refresh(backend.as_mut()) {
                self.logger.info(&format!("[ROUTING] {note}"));
            }
            registry.apply(&mut comb);
        }
        let sinks = backend.list_sinks().unwrap_or_default();
        // The GUI dropdowns' source: the full list (names +
        // descriptions), cached for the model feed.
        *self.sinks_cache.lock_recover() = sinks.clone();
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
}

extern "C" fn handle_sig(_sig: i32) {
    SIG_SHUTDOWN.store(true, Ordering::SeqCst);
}

extern "C" fn handle_sigusr1(_sig: i32) {
    SIG_GUI_REOPEN.store(true, Ordering::SeqCst);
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
    /// r17: the initial-connect retry bounds (the r16 constants as
    /// the registered defaults; sentinels `<= 0` = unbounded).
    connect_retry_policy: asha_bluetooth::connect_failure::RetryPolicy,
    /// BT.PAIR_BEFORE_CONNECT (default False): pair before connecting.
    pair_before_connect: bool,
    /// APP.MANUAL_PAIRING / --manual-pairing: the shared manual-pairing
    /// workflow owns the connect dispatch (one bounded Pair/Connect
    /// attempt per MAC per session; takes precedence over the pair
    /// gate exactly like the Python wiring).
    manual_pairing: Option<Arc<manual_pairing::ManualPairingWorkflow>>,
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
    let mut state = state.lock_recover();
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

/// The combiner starts' sleep (shared by the sequential and dual
/// Paths; `Sync` because the dual side threads share it).
fn sleep_secs(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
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
