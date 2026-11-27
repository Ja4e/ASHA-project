import json
import os
import sys

from ..audio import AudioCombinerManager, PacketLossAdjuster
from ..bluetooth import HAS_DBUS, BluetoothCache, BluetoothctlBackend, BluetoothctlPool, BluetoothManager, DBusBackend
from ..bluetooth.delay import ConnectionDelayManager
from ..bluetooth import dbus_property as _dbus_property_module
from ..bluetooth.reconnect import SecondaryReconnectionManager
from ..core import snapshot as _snapshot_module
from ..config import CONFIG_SCHEMA, DEFAULTS, ConfigLoader, ConfigResolver, ConfigValidator
from ..config.migration import ConfigMigration
from ..hardware.profiles import ProfileError, resolve_hardware_profile
from ..config.settings import (
    HardwareProfileSettings,
    AudioSessionSettings,
    SessionModeSettings,
    config_error_exit_code,
    AshaLaunchCommandSettings,
    resolve_sink_volume,
    ThreadRoleSettings,
    AdvertisementSettings,
    NoDeviceStartupSettings,
    AutomaticVolumeDefaults,
    ThreadSettings,
    ManualPairingSettings,
    StartupSettings,
    DBusDiagnosticSettings,
    AshaMonitorSettings,
    AshaControlSettings,
    ForwardingHoldSettings,
    RetryPolicySettings,
    DeviceRemovalSettings,
    AudioSettings,
    BluetoothCacheSettings,
    BluezProtocolSettings,
    DBusLifecycleSettings,
    DBusPathCacheSettings,
    HelperTextSettings,
    BluetoothConnectorSettings,
    BluetoothManagerSettings,
    BluetoothctlPoolSettings,
    CmdSettings,
    ConnectionDelaySettings,
    ConnectionMonitorSettings,
    GattManagerSettings,
    GtkSettings,
    HealthMonitorSettings,
    LockLocationSettings,
    LockSettings,
    PacketLossSettings,
    ProcessSettings,
    ScannerSettings,
    SecondaryReconnectSettings,
)
from ..core.async_loop import AsyncEventLoopManager
from ..core.event_bus import EventBus
from ..core.health import HealthMonitor
from ..core.lock import ProcessLockManager, prepare_lock_directory
from ..core.state import RuntimeState
from ..logger import LazyLogger, setup_logging
from ..process import AshaProcessManager
from ..process.device_manager import DeviceManager
from ..core.container import ServiceContainer
from ..core.contexts import AudioContext, BluetoothContext

# GATT.VOLUME_ID registered default (single source of truth:
# DEFAULTS["GATT"]); GATT.VOLUME_SEC_ID falls back to its own entry.
_GATT_DEFAULT_ID = DEFAULTS["GATT"]["VOLUME_ID"]


def _gatt_get(config, nested_key, flat_key, type_hint, default, env_key, cli_key=None):
    """Resolve a GATT setting with the user-schema nested key taking
    precedence over the legacy flat key, while env/CLI overrides keep the
    canonical ALL-CAPS names for BOTH spellings.

    Precedence: canonical namespaced ENV (or explicit custom env_key) ->
    CLI (cli_key) -> config-file nested key
    (e.g. GATT.Volume.Value) -> config-file legacy flat key (e.g.
    GATT.VOLUME_VALUE) -> DEFAULTS/flat default.

    The file-tier nested resolution itself is performed by
    ConfigResolver.get_raw (config/loader.py) through the catalog's
    FILE_ALIASES mapping: asked for the flat key, it consults the nested
    alias FIRST within the config-file priority tier only, so ENV/CLI
    always override both spellings.  This helper therefore does not (and
    must not) duplicate that resolution -- it pins the documented contract
    instead: ``nested_key`` must be exactly the catalog alias of
    ``flat_key``, so a future call site can never pass a nested key that
    the resolver would silently ignore (the 2026-10 audit flagged this
    parameter as unwired; in fact the loader wires it, and this guard
    keeps the two from drifting apart).
    """
    from ..config.catalog import FILE_ALIASES
    if FILE_ALIASES.get(flat_key) != nested_key:
        raise ValueError(
            '_gatt_get(%r, %r): the nested key must be the catalog '
            'FILE_ALIASES alias of the flat key (%r), or the resolver would '
            'silently ignore it' % (nested_key, flat_key,
                                    FILE_ALIASES.get(flat_key)))
    # Historical callers supply the canonical ASHA_* spelling. Let the loader
    # apply ENV.PREFIX to that spelling; genuinely custom names remain absolute.
    canonical_default = DEFAULTS['ENV']['PREFIX'] + flat_key.replace('.', '_')
    return config.get(flat_key, type_hint, default, cli_key=cli_key,
                      env_key=None if env_key == canonical_default else env_key)



class NullAudioCombiner:
    """Null-object stand-in when audio combiner is disabled.

    Module-level (not defined inside Bootstrap._create_audio) so tests can
    import the real class instead of re-declaring a copy that can drift.
    """
    supports_live_latencies = False

    def is_running(self):
        return False

    def health(self):
        return {
            "monitor_running": False,
            "stopping": False,
            "combined_sink_loaded": False,
        }

    def start(self, *_a, **_k):
        pass

    def stop(self, *_a, **_k):
        pass

    def set_latencies(self, *_a, **_k):
        return False  # no active audio consumer; not a live application

    def get_latencies(self):
        return (0, 0)

    def force_reapply_latencies(self):
        pass

    def begin_shutdown(self):
        pass


class Bootstrap:
    @staticmethod
    def create(args) -> ServiceContainer:
        services = ServiceContainer()

        # 1. Config
        config = Bootstrap._load_config(args)

        automatic_volume_defaults = AutomaticVolumeDefaults.from_config(config)
        # APP session-mode switches, resolved once.
        session_modes = SessionModeSettings.from_config(config)
        thread_settings = ThreadSettings.from_config(config)
        Bootstrap._prepare_process_prerequisites(config, session_modes)

        # 2. Logger (must be before SessionConfig which accepts logger=)
        setup_logging(config)
        logger = LazyLogger("ASHA", config)
        services.register("logger", logger)
        if config.hardware_profile is not None:
            config.hardware_profile.log_to(logger)

        from ..config.session_config import SessionConfig
        session_config = SessionConfig(config, logger=logger)
        services.register("config", session_config)

        # 3. Runtime & Event bus
        audio_session, runtime, event_bus, config_saver = Bootstrap._create_runtime_and_event_bus(
            services, config, logger)

        # ---- shared CmdSettings (eliminates hot-path config.get() calls) ----
        cmd_settings = CmdSettings.from_config(config)

        # 4. Lock manager
        lock_manager = Bootstrap._create_lock_manager(services, config, logger, audio_session, thread_settings)

        gtk_enabled = config.get("GTK.ENABLED", bool, DEFAULTS["GTK"]["ENABLED"])

        # 5. Bluetooth pool & backend
        bluetooth_pool, use_dbus, backend = Bootstrap._create_bluetooth_backend(
            services, config, logger, gtk_enabled, cmd_settings, thread_settings, session_modes)

        # 6. Device manager
        device_manager = DeviceManager(config, logger, lock_manager, runtime)
        services.register("device_manager", device_manager)

        # 7. Audio combiner
        audio, audio_enabled = Bootstrap._create_audio(
            services, config, logger, runtime, event_bus, audio_session=audio_session,
            lock_manager=lock_manager, config_saver=config_saver, cmd_settings=cmd_settings,
            thread_settings=thread_settings)

        # 8. Packet loss
        packet_loss = Bootstrap._create_packet_loss(services, config, logger, runtime, event_bus)

        # ---- async event loop ----
        async_manager = AsyncEventLoopManager(
            logger,
            join_timeout=config.get("APP.ASYNC_LOOP_JOIN_TIMEOUT", float, None, cli_key="async_loop_join_timeout"),
            executor_join_timeout=config.get("APP.ASYNC_EXECUTOR_JOIN_TIMEOUT", float, None, cli_key="async_executor_join_timeout"),
            thread_settings=thread_settings,
        )
        services.register("async_manager", async_manager)

        # 9. Connection delay
        delay_settings = ConnectionDelaySettings.from_config(config)
        connection_delay = ConnectionDelayManager(delay_settings, logger)
        services.register("connection_delay", connection_delay)

        # 10. ASHA process
        asha_process = Bootstrap._create_asha_process(services, config, logger)

        # 11. Secondary reconnection
        reconnect = Bootstrap._create_secondary_reconnect(
            services, config, logger, runtime, event_bus, backend=backend, device_manager=device_manager,
            async_manager=async_manager, cmd_settings=cmd_settings, session_modes=session_modes,
            automatic_volume_defaults=automatic_volume_defaults, use_dbus=use_dbus)

        # 12. Bluetooth manager settings
        bluetooth = Bootstrap._create_bluetooth_manager(
            services, config, logger, runtime, event_bus, session_config, backend=backend,
            device_manager=device_manager, audio=audio, packet_loss=packet_loss, asha_process=asha_process,
            connection_delay=connection_delay, reconnect=reconnect, async_manager=async_manager,
            session_modes=session_modes, use_dbus=use_dbus, automatic_volume_defaults=automatic_volume_defaults,
            audio_session=audio_session, cmd_settings=cmd_settings, thread_settings=thread_settings)

        # 13. Health monitor
        health_settings = HealthMonitorSettings(
            interval=config.get("APP.HEALTH_CHECK_INTERVAL", float, None),
            join_timeout=config.get("APP.HEALTH_JOIN_TIMEOUT", float, None),
        )
        health = HealthMonitor(health_settings, logger, runtime, lock_manager, device_manager, audio, bluetooth_pool, thread_settings=thread_settings)
        services.register("health", health)

        # 13b. Config change handler
        change_handler = Bootstrap._create_change_handler(services, event_bus, logger, runtime, audio)

        # 14. GTK manager (optional, independent lifecycle)
        if gtk_enabled:
            Bootstrap._create_gtk_manager(
                services, config, logger, runtime, event_bus, session_config, device_manager=device_manager,
                audio=audio, audio_enabled=audio_enabled, audio_session=audio_session, change_handler=change_handler,
                config_saver=config_saver, bluetooth=bluetooth, backend=backend, use_dbus=use_dbus,
                thread_settings=thread_settings)

        return services

    @staticmethod
    def _load_config(args) -> ConfigResolver:
        """Resolve, read, migrate and validate the configuration (stage 1).

        Every failure prints to stderr and exits with the config-error exit code. With
        no configured device names and GTK disabled it exits before any Bluetooth
        startup. Nothing is registered and no process-wide state is changed."""
        file_data = {}
        try:
            path_resolver = ConfigResolver(ConfigLoader(vars(args)), DEFAULTS)
        except (ValueError, TypeError) as exc:
            print(f"Config error: {exc}", file=sys.stderr)
            sys.exit(config_error_exit_code())
        config_path = os.path.expanduser(path_resolver.get(
            'APP.CONFIG_PATH', str, DEFAULTS['APP']['CONFIG_PATH']))
        explicit_path = path_resolver.get_raw('APP.CONFIG_PATH') is not None
        if config_path and (explicit_path or os.path.isfile(config_path)):
            try:
                # APP.CONFIG_ENCODING: like the path, resolved from ENV/CLI before
                # the file; an invalid name is the same config error. Without a
                # file the latency-persistence preflight reports it.
                from ..config.settings import _check_text_codec
                config_encoding = _check_text_codec('APP.CONFIG_ENCODING', path_resolver.get(
                    'APP.CONFIG_ENCODING', str, DEFAULTS['APP']['CONFIG_ENCODING']))
                with open(config_path, encoding=config_encoding) as f:
                    file_data = json.load(f)
            except Exception as e:
                print(f"Config error: {e}", file=sys.stderr)
                sys.exit(config_error_exit_code(path_resolver))
        try:
            file_data = ConfigMigration.migrate_if_needed(file_data)
        except (ValueError, TypeError) as exc:
            print(f"Config error: {exc}", file=sys.stderr)
            sys.exit(config_error_exit_code(path_resolver))
        file_errors, config_warnings = ConfigValidator.file_diagnostics(file_data)
        for warning in config_warnings:
            print(f"Config warning: {warning}", file=sys.stderr)
        try:
            loader = ConfigLoader(vars(args), file_data=file_data)
        except (ValueError, TypeError) as exc:
            print(f"Config error: {exc}", file=sys.stderr)
            sys.exit(config_error_exit_code(path_resolver))
        for warning in loader.spelling_conflicts():
            print(f"Config warning: {warning}", file=sys.stderr)
        config = ConfigResolver(loader, DEFAULTS)

        # Hardware profiles (optional): decided from ENV/CLI/JSON only, applied as the tier
        # between the user's JSON and the registry defaults before any consumer reads a setting.
        try:
            hardware_settings = HardwareProfileSettings.from_config(config)
            resolution = None
            if hardware_settings.enabled:
                from ..config.settings import _check_text_codec
                profile_encoding = _check_text_codec('APP.CONFIG_ENCODING', path_resolver.get(
                    'APP.CONFIG_ENCODING', str, DEFAULTS['APP']['CONFIG_ENCODING']))
                resolution = resolve_hardware_profile(hardware_settings, config_path, profile_encoding)
        except (ProfileError, ValueError, TypeError) as exc:
            for line in (exc.errors if isinstance(exc, ProfileError) else [str(exc)]):
                print(f"Config error: {line}", file=sys.stderr)
            sys.exit(config_error_exit_code(path_resolver))
        if resolution is not None:
            for level, text in resolution.messages:
                if level == 'warning':
                    print(f"Config warning: {text}", file=sys.stderr)
            loader.hardware_profile = resolution
            if resolution.settings:
                loader = ConfigLoader(vars(args), file_data=file_data, profile_data=resolution.settings)
                loader.hardware_profile = resolution
                config = ConfigResolver(loader, DEFAULTS)

        errors = ConfigValidator.validate(config, CONFIG_SCHEMA,
                                           _precomputed_diagnostics=(file_errors, config_warnings))
        if errors:
            for e in errors:
                print(f"Config error: {e}", file=sys.stderr)
            if resolution is not None and resolution.selected:
                print(f"Config note: hardware profile '{resolution.selected}' ({resolution.path}) supplies settings "
                      "below your own configuration; an error above may come from one of them.", file=sys.stderr)
            sys.exit(config_error_exit_code(config))

        no_device_startup = NoDeviceStartupSettings.from_config(config)
        if no_device_startup.should_exit:
            print('No configured primary or secondary device names and GTK is disabled; exiting before Bluetooth startup.', file=sys.stderr)
            sys.exit(no_device_startup.exit_code)
        return config

    @staticmethod
    def _prepare_process_prerequisites(config: ConfigResolver, session_modes: SessionModeSettings) -> None:
        """Publish process-wide policies and run the optional OS Bluetooth preparation.

        In order: helper-command codec, APP.ENABLE_BLUETOOTH OS work (exits on
        BluetoothStartupError), the dbus_property observer and the thread-role policy.
        Runs before logging is set up."""
        # Helper-command output codec (CMD.ENCODING / CMD.DECODE_ERRORS),
        # published before the first helper command (APP.ENABLE_BLUETOOTH below).
        from ..process import helper_text
        helper_text.configure(HelperTextSettings.from_config(config))

        # Agent-enabled startup allows OS-only prerequisites here; all BlueZ
        # readiness/power work waits for registration in initialize_bluetooth.
        # With the agent off, preserve the existing explicit-enable path.
        if session_modes.enable_bluetooth:
            from ..bluetooth.startup import enable_bluetooth, prepare_bluetooth_os, BluetoothStartupError
            try:
                if DBusLifecycleSettings.from_config(config).agent:
                    prepare_bluetooth_os(settings=StartupSettings.from_config(config))
                else:
                    enable_bluetooth(config)
            except BluetoothStartupError as exc:
                print(f"Bluetooth startup failed: {exc}", file=sys.stderr)
                sys.exit(config_error_exit_code(config))

        # Wire the module-level CLI property observer (bluetooth.dbus_property)
        # with its DBUS.* tunables.  Everything else receives settings objects;
        # this module is a singleton of module-level caches, so a one-time
        # configure() call is the cleanest injection point.
        _dbus_property_module.configure(
            diagnostics=DBusDiagnosticSettings.from_config(config),
            paths=DBusPathCacheSettings.from_config(config),
            protocol=BluezProtocolSettings.from_config(config),
            mac_pattern=config.get("REGEX.MAC_PATTERN", str, DEFAULTS["REGEX"]["MAC_PATTERN"]),
        )

        # Publish one validated diagnostic classification policy.
        _snapshot_module.configure_thread_roles(settings=ThreadRoleSettings.from_config(config))

    @staticmethod
    def _create_runtime_and_event_bus(services: ServiceContainer, config: ConfigResolver,
                                      logger: LazyLogger):
        """Audio-session snapshot, runtime state, event bus and latency saver (stage 3).

        Seeds the runtime latencies from the snapshot and registers audio_session,
        runtime and event_bus in that order. Returns (audio_session, runtime,
        event_bus, config_saver)."""
        # One audio-session snapshot: AUDIO.ENABLED, the
        # configured LAT1/LAT2, SAVE_ON_APPLY and RESET_LATENCY_ON_RECONNECT.
        # Every startup/reset consumer below reads it instead of the resolver.
        audio_session = AudioSessionSettings.from_config(config)
        services.register("audio_session", audio_session)
        runtime = RuntimeState()
        runtime.set_latencies(audio_session.lat1, audio_session.lat2)
        event_bus = EventBus(logger)
        services.register("runtime", runtime)
        from ..config.config_save import LatencyConfigSaver
        config_saver = LatencyConfigSaver(config, logger, runtime)
        services.register("event_bus", event_bus)
        return audio_session, runtime, event_bus, config_saver

    @staticmethod
    def _create_lock_manager(services: ServiceContainer, config: ConfigResolver, logger: LazyLogger,
                             audio_session: AudioSessionSettings,
                             thread_settings: ThreadSettings) -> ProcessLockManager:
        """Lock directory, lock settings and the process lock manager (stage 4).

        The directory is prepared before the manager is constructed; registers "lock"."""
        # One validated location snapshot drives the directory effect and both
        # paths; the directory defaults live only in DEFAULTS.
        lock_location = LockLocationSettings.from_config(config)
        prepare_lock_directory(lock_location)
        lock_settings = LockSettings(
            version=config.get("LOCK.VERSION", str, None, cli_key="lock_version"),
            perms=config.get("LOCK.PERMS", str, None, cli_key="lock_perms"),
            fallback_perms=config.get("LOCK.FALLBACK_PERMS", int, None),
            mark_restart_flag=config.get("LOCK.MARK_RESTART_FLAG", bool, None),
            remove_on_exit=config.get("LOCK.REMOVE_ON_EXIT", bool, None),
            flush_delay=config.get("LOCK.FLUSH_DELAY", str, None, cli_key="lock_flush_delay"),
            dir_perms=config.get("LOCK.DIR_PERMS", int, None),
            pactl_cmd=config.get("AUDIO.PACTL_CMD", str, DEFAULTS['AUDIO']['PACTL_CMD']),
            pactl_unload_module=config.get("AUDIO.PACTL_UNLOAD_MODULE", list, DEFAULTS['AUDIO']['PACTL_UNLOAD_MODULE']),
            cleanup_signal=config.get("CLEANUP.SIGNAL", str, None, cli_key="cleanup_signal"),
            persist_volumes_enabled=config.get("PERSIST.VOLUMES_ENABLED", bool, None, cli_key="persist_volumes"),
            persist_latencies_enabled=config.get("PERSIST.LATENCIES_ENABLED", bool, None, cli_key="persist_latencies"),
            lat1_default=audio_session.lat1,
            lat2_default=audio_session.lat2,
            pid_reuse_threshold=config.get("LOCK.PID_REUSE_THRESHOLD", float, None, cli_key="lock_pid_threshold"),
            flush_thread_join_timeout=config.get("LOCK.FLUSH_THREAD_JOIN_TIMEOUT", float, None),
            state_tmp_suffix=config.get("LOCK.STATE_TMP_SUFFIX", str, None),
            gui_reopen_signal=config.get("LOCK.GUI_REOPEN_SIGNAL", str, None),
            env_lock_fd_key=config.get("ENV.LOCK_FD_KEY", str, None),
            env_lock_path_key=config.get("ENV.LOCK_PATH_KEY", str, None),
            cleanup_command_timeout=config.get("LOCK.CLEANUP_COMMAND_TIMEOUT", float, DEFAULTS["LOCK"]["CLEANUP_COMMAND_TIMEOUT"]),
            owner_cmdline_markers=config.get("LOCK.OWNER_CMDLINE_MARKERS", list, None),
            owner_cmdline_suffixes=config.get("LOCK.OWNER_CMDLINE_SUFFIXES", list, None),
            state_encoding=config.get("LOCK.STATE_ENCODING", str, None),
        )
        lock_manager = ProcessLockManager(lock_location.lock_path, lock_location.state_path, lock_settings, logger,
                                          thread_settings=thread_settings)
        services.register("lock", lock_manager)
        return lock_manager

    @staticmethod
    def _create_bluetooth_backend(services: ServiceContainer, config: ConfigResolver,
                                  logger: LazyLogger, gtk_enabled: bool, cmd_settings: CmdSettings,
                                  thread_settings: ThreadSettings, session_modes: SessionModeSettings):
        """bluetoothctl pool, backend (D-Bus or bluetoothctl), device cache and manual pairing (stage 5).

        A requested but unavailable D-Bus backend logs an error and falls back to
        bluetoothctl; APP.MANUAL_PAIRING (--manual-pairing) without D-Bus raises RuntimeError. Registers
        bluetooth_pool, backend and bluetooth_cache. Returns (bluetooth_pool, use_dbus,
        backend)."""
        pool_settings = BluetoothctlPoolSettings(
            max_workers=config.get("BTP.MAX_WORKERS", int, DEFAULTS['BTP']['MAX_WORKERS'], cli_key="btp_max_workers"),
            gatt_timeout=config.get("BTP.GATT_TIMEOUT", str, DEFAULTS['BTP']['GATT_TIMEOUT'], cli_key="btp_gatt_timeout"),
            write_delay=config.get("BTP.WRITE_DELAY", str, DEFAULTS['BTP']['WRITE_DELAY'], cli_key="btp_write_delay"),
            connect_marker=config.get("BTP.CONNECT_MARKER", str, DEFAULTS['BTP']['CONNECT_MARKER'], cli_key="btp_connect_marker"),
            already_connected_marker=config.get(
                "BTP.ALREADY_CONNECTED_MARKER", str, DEFAULTS['BTP']['ALREADY_CONNECTED_MARKER'], cli_key="btp_already_connected_marker"
            ),
            gatt_select_timeout=config.get(
                "BTP.GATT_SELECT_TIMEOUT", str, DEFAULTS['BTP']['GATT_SELECT_TIMEOUT'], cli_key="btp_gatt_select_timeout"
            ),
            gatt_write_timeout=config.get(
                "BTP.GATT_WRITE_TIMEOUT", str, DEFAULTS['BTP']['GATT_WRITE_TIMEOUT'], cli_key="btp_gatt_write_timeout"
            ),
            write_success_marker=config.get(
                "BTP.WRITE_SUCCESS_MARKER", str, None, cli_key="btp_write_success_marker"
            ),
            bluetoothctl_cmd=config.get("BTP.BLUETOOTHCTL_CMD", list, DEFAULTS['BTP']['BLUETOOTHCTL_CMD'], cli_key="btp_bluetoothctl_cmd"),
            echo_timeout=config.get("BTP.ECHO_TIMEOUT", str, DEFAULTS['BTP']['ECHO_TIMEOUT'], cli_key="btp_echo_timeout"),
            marker_prefix=config.get("BTP.MARKER_PREFIX", str, None),
            gatt_method=config.get("BTP.GATT_METHOD", str, None, cli_key="btp_gatt_method"),
            circuit_threshold=config.get("BTP.CIRCUIT_THRESHOLD", int, DEFAULTS['BTP']['CIRCUIT_THRESHOLD']),
            circuit_cooldown=config.get("BTP.CIRCUIT_COOLDOWN", float, DEFAULTS['BTP']['CIRCUIT_COOLDOWN'], cli_key="btpool_circuit_cooldown"),
            services_resolved_timeout=config.get(
                "BTP.SERVICES_RESOLVED_TIMEOUT", str, DEFAULTS['BTP']['SERVICES_RESOLVED_TIMEOUT']),
            services_resolved_uuid_hint=config.get("BTP.SERVICES_RESOLVED_UUID_HINT", str, None),
            kill_wait_timeout=config.get("BTP.KILL_WAIT_TIMEOUT", float, None),
            hk_settle=config.get("BTP.HK_SETTLE", float, None),
            paired_marker=config.get("BTP.PAIRED_MARKER", str, None),
            bonded_marker=config.get("BTP.BONDED_MARKER", str, None),
            trusted_marker=config.get("BTP.TRUSTED_MARKER", str, None),
            discoverable_off_marker=config.get("BTP.DISCOVERABLE_OFF_MARKER", str, None),
            pairable_off_marker=config.get("BTP.PAIRABLE_OFF_MARKER", str, None),
            services_resolved_poll_interval=config.get(
                "BTP.SERVICES_RESOLVED_POLL_INTERVAL", float, None),
            # bluetoothctl command verbs + one-shot script template +
            # input-validation regexes (BTP.*_CMD, GATT.SCRIPT_TEMPLATE, REGEX.*).
            connect_cmd=config.get("BTP.CONNECT_CMD", str, DEFAULTS["BTP"]["CONNECT_CMD"]),
            info_cmd=config.get("BTP.INFO_CMD", str, DEFAULTS["BTP"]["INFO_CMD"]),
            show_cmd=config.get("BTP.SHOW_CMD", str, None),
            pair_cmd=config.get("BTP.PAIR_CMD", str, DEFAULTS["BTP"]["PAIR_CMD"]),
            trust_cmd=config.get("BTP.TRUST_CMD", str, DEFAULTS["BTP"]["TRUST_CMD"]),
            discoverable_off_cmd=config.get("BTP.DISCOVERABLE_OFF_CMD", str, DEFAULTS["BTP"]["DISCOVERABLE_OFF_CMD"]),
            pairable_off_cmd=config.get("BTP.PAIRABLE_OFF_CMD", str, DEFAULTS["BTP"]["PAIRABLE_OFF_CMD"]),
            gatt_select_attr_cmd=config.get("BTP.GATT_SELECT_ATTR_CMD", str, DEFAULTS["BTP"]["GATT_SELECT_ATTR_CMD"]),
            gatt_write_cmd=config.get("BTP.GATT_WRITE_CMD", str, DEFAULTS["BTP"]["GATT_WRITE_CMD"]),
            echo_cmd=config.get("BTP.ECHO_CMD", str, DEFAULTS["BTP"]["ECHO_CMD"]),
            exit_cmd=config.get("BTP.EXIT_CMD", str, DEFAULTS["BTP"]["EXIT_CMD"]),
            gatt_script_template=config.get("GATT.SCRIPT_TEMPLATE", str, DEFAULTS["GATT"]["SCRIPT_TEMPLATE"]),
            re_mac_pattern=config.get("REGEX.MAC_PATTERN", str, DEFAULTS["REGEX"]["MAC_PATTERN"]),
            re_gatt_uuid_short_pattern=config.get("REGEX.GATT_UUID_SHORT_PATTERN", str, DEFAULTS["REGEX"]["GATT_UUID_SHORT_PATTERN"]),
            re_gatt_uuid_long_pattern=config.get("REGEX.GATT_UUID_LONG_PATTERN", str, DEFAULTS["REGEX"]["GATT_UUID_LONG_PATTERN"]),
            re_gatt_value_pattern=config.get("REGEX.GATT_VALUE_PATTERN", str, DEFAULTS["REGEX"]["GATT_VALUE_PATTERN"]),
        )
        bluetooth_pool = BluetoothctlPool(pool_settings, config, logger)

        use_dbus = config.get("BT.USE_DBUS", bool, DEFAULTS['BT']['USE_DBUS'], cli_key="use_dbus")

        if use_dbus and not HAS_DBUS:
            logger.error(
                "BT.USE_DBUS is set but python-dbus/gi are not installed; "
                "falling back to bluetoothctl text-parsing backend."
            )
            use_dbus = False

        cache_settings = BluetoothCacheSettings.from_config(config)
        bluetooth_cache = BluetoothCache(cache_settings, logger, dbus_backend=None, cmd_settings=cmd_settings)

        if use_dbus:
            backend = DBusBackend(bluetooth_pool, config, logger, external_context=gtk_enabled,
                                  thread_settings=thread_settings)
        else:
            backend = BluetoothctlBackend(bluetooth_pool, bluetooth_cache, config, logger, cmd_settings=cmd_settings)

        if session_modes.manual_pairing:
            if not use_dbus:
                raise RuntimeError("--manual-pairing requires an available --use-dbus backend")
            from ..bluetooth.manual_pairing import ManualPairingWorkflow
            backend.manual_pairing = ManualPairingWorkflow(backend._proxy, logger, ManualPairingSettings.from_config(config))

        if use_dbus and isinstance(backend, DBusBackend):
            bluetooth_cache.dbus_backend = backend

        services.register("bluetooth_pool", bluetooth_pool)
        services.register("backend", backend)
        services.register("bluetooth_cache", bluetooth_cache)
        return bluetooth_pool, use_dbus, backend

    @staticmethod
    def _create_audio(services: ServiceContainer, config: ConfigResolver, logger: LazyLogger,
                      runtime: RuntimeState, event_bus: EventBus, *, audio_session: AudioSessionSettings,
                      lock_manager: ProcessLockManager, config_saver, cmd_settings: CmdSettings,
                      thread_settings: ThreadSettings):
        """Audio settings and combiner, or the null combiner when audio is disabled (stage 7).

        Registers "audio". Returns (audio, audio_enabled)."""
        audio_context = AudioContext(logger=logger, runtime=runtime, event_bus=event_bus)

        audio_settings = AudioSettings(
            lat1=audio_session.lat1,
            lat2=audio_session.lat2,
            sink1=config.get("AUDIO.SINK1", str, DEFAULTS['AUDIO']['SINK1'], cli_key="sink1"),
            sink2=config.get("AUDIO.SINK2", str, DEFAULTS['AUDIO']['SINK2'], cli_key="sink2"),
            target1=config.get("AUDIO.TARGET1", str, DEFAULTS['AUDIO']['TARGET1'], cli_key="target1"),
            target2=config.get("AUDIO.TARGET2", str, DEFAULTS['AUDIO']['TARGET2'], cli_key="target2"),
            desc1=config.get("AUDIO.DESC1", str, DEFAULTS['AUDIO']['DESC1'], cli_key="desc1"),
            desc2=config.get("AUDIO.DESC2", str, DEFAULTS['AUDIO']['DESC2'], cli_key="desc2"),
            desc3=config.get("AUDIO.DESC3", str, DEFAULTS['AUDIO']['DESC3'], cli_key="desc3"),
            comb=config.get("AUDIO.COMB", str, DEFAULTS['AUDIO']['COMB'], cli_key="comb"),
            chan1=config.get("AUDIO.CHAN1", str, DEFAULTS['AUDIO']['CHAN1'], cli_key="chan1"),
            chan2=config.get("AUDIO.CHAN2", str, DEFAULTS['AUDIO']['CHAN2'], cli_key="chan2"),
            pactl_cmd=config.get("AUDIO.PACTL_CMD", str, DEFAULTS['AUDIO']['PACTL_CMD'], cli_key="pactl_cmd"),
            monitor_interval=config.get_cv("AUDIO.MONITOR_INTERVAL", cli_key="monitor_interval").get(),
            sink_wait_timeout=config.get_cv("AUDIO.SINK_WAIT_TIMEOUT", cli_key="sink_wait_timeout").get(),
            sink_poll_interval=config.get_cv("AUDIO.SINK_POLL_INTERVAL", cli_key="sink_poll_interval").get(),
            sink_ttl=config.get_cv("AUDIO.SINK_TTL", cli_key="sink_ttl").get(),
            join_timeout=config.get_cv("AUDIO.JOIN_TIMEOUT", cli_key="join_timeout").get(),
            save_on_apply=audio_session.save_on_apply,
            loopback_volume=config.get("AUDIO.LOOPBACK_VOLUME", str, DEFAULTS['AUDIO']['LOOPBACK_VOLUME'], cli_key="loopback_volume"),
            module_null_sink=config.get("AUDIO.MODULE_NULL_SINK", str, DEFAULTS['AUDIO']['MODULE_NULL_SINK'], cli_key="module_null_sink"),
            module_loopback=config.get("AUDIO.MODULE_LOOPBACK", str, DEFAULTS['AUDIO']['MODULE_LOOPBACK'], cli_key="module_loopback"),
            module_combine_sink=config.get(
                "AUDIO.MODULE_COMBINE_SINK", str, DEFAULTS['AUDIO']['MODULE_COMBINE_SINK'], cli_key="module_combine_sink"
            ),
            channel_map_left=config.get(
                "AUDIO.CHANNEL_MAP_LEFT", str, DEFAULTS['AUDIO']['CHANNEL_MAP_LEFT'], cli_key="channel_map_left"
            ),
            channel_map_right=config.get(
                "AUDIO.CHANNEL_MAP_RIGHT", str, DEFAULTS['AUDIO']['CHANNEL_MAP_RIGHT'], cli_key="channel_map_right"
            ),
            zombie_cleanup_interval=config.get("AUDIO.ZOMBIE_CLEANUP_INTERVAL", float, None),
            volume_percent=config.get("REGEX.VOLUME_PERCENT", str, DEFAULTS['REGEX']['VOLUME_PERCENT']),
            default_sink_ttl=config.get("AUDIO.DEFAULT_SINK_TTL", int, None),
            pactl_load_module=config.get("AUDIO.PACTL_LOAD_MODULE", list, DEFAULTS['AUDIO']['PACTL_LOAD_MODULE']),
            pactl_unload_module=config.get("AUDIO.PACTL_UNLOAD_MODULE", list, DEFAULTS['AUDIO']['PACTL_UNLOAD_MODULE']),
            pactl_list_short_sinks=config.get("AUDIO.PACTL_LIST_SHORT_SINKS", list, DEFAULTS['AUDIO']['PACTL_LIST_SHORT_SINKS']),
            pactl_list_short_modules=config.get("AUDIO.PACTL_LIST_SHORT_MODULES", list, DEFAULTS['AUDIO']['PACTL_LIST_SHORT_MODULES']),
            pactl_get_default_sink=config.get("AUDIO.PACTL_GET_DEFAULT_SINK", list, DEFAULTS['AUDIO']['PACTL_GET_DEFAULT_SINK']),
            pactl_set_default_sink=config.get("AUDIO.PACTL_SET_DEFAULT_SINK", list, DEFAULTS['AUDIO']['PACTL_SET_DEFAULT_SINK']),
            pactl_get_sink_volume=config.get("AUDIO.PACTL_GET_SINK_VOLUME", list, DEFAULTS['AUDIO']['PACTL_GET_SINK_VOLUME']),
            pactl_set_sink_volume=config.get("AUDIO.PACTL_SET_SINK_VOLUME", list, DEFAULTS['AUDIO']['PACTL_SET_SINK_VOLUME']),
            pactl_sink_param_source=config.get("AUDIO.PACTL_SINK_PARAM_SOURCE", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_SOURCE']),
            pactl_sink_param_sink=config.get("AUDIO.PACTL_SINK_PARAM_SINK", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_SINK']),
            pactl_sink_param_latency_msec=config.get("AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_LATENCY_MSEC']),
            pactl_sink_param_volume=config.get("AUDIO.PACTL_SINK_PARAM_VOLUME", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_VOLUME']),
            pactl_sink_param_channel_map=config.get("AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_CHANNEL_MAP']),
            pactl_sink_param_sink_name=config.get("AUDIO.PACTL_SINK_PARAM_SINK_NAME", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_SINK_NAME']),
            pactl_sink_param_slaves=config.get("AUDIO.PACTL_SINK_PARAM_SLAVES", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_SLAVES']),
            pactl_sink_param_description=config.get("AUDIO.PACTL_SINK_PARAM_DESCRIPTION", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_DESCRIPTION']),
            pactl_sink_param_source_monitor_suffix=config.get(
                "AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX']
            ),
            pactl_sink_param_volume_suffix=config.get("AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX", str, DEFAULTS['AUDIO']['PACTL_SINK_PARAM_VOLUME_SUFFIX']),
        )

        audio_enabled = audio_session.enabled
        if audio_enabled:
            audio = AudioCombinerManager(
                audio_context,
                audio_settings,
                lock_manager,
                save_callback=config_saver,
                cmd_settings=cmd_settings,
                thread_settings=thread_settings,
            )
        else:
            audio = NullAudioCombiner()
        services.register("audio", audio)
        return audio, audio_enabled

    @staticmethod
    def _create_packet_loss(services: ServiceContainer, config: ConfigResolver, logger: LazyLogger,
                            runtime: RuntimeState, event_bus: EventBus) -> PacketLossAdjuster:
        """Packet-loss settings and adjuster (stage 8); registers "packet_loss"."""
        packet_loss_settings = PacketLossSettings(
            enabled=config.get("PL.ENABLED", bool, None, cli_key="packetloss_adjust"),
            threshold=config.get("PL.THRESHOLD", int, None, cli_key="pl_threshold"),
            step=config.get("PL.STEP", int, None, cli_key="pl_step"),
            max_latency=config.get("PL.MAX_LATENCY", int, None, cli_key="pl_max_latency"),
            reset_on_reconnect=config.get("PL.RESET_ON_RECONNECT", bool, None, cli_key="pl_reset_on_reconnect"),
            affect_sink=config.get("PL.AFFECT_SINK", str, None, cli_key="pl_affect_sink"),
            cooldown=config.get_cv("PL.COOLDOWN", cli_key="pl_cooldown"),
            history_size=config.get("PL.HISTORY_SIZE", int, None, cli_key="pl_history_size"),
            detection_mode=config.get("PL.DETECTION_MODE", str, None),
            drift_limit=config.get("PL.DRIFT_LIMIT", float, None, cli_key="pl_drift_limit"),
            spike_threshold=config.get("PL.SPIKE_THRESHOLD", float, None, cli_key="pl_spike_threshold"),
            spike_count=config.get("PL.SPIKE_COUNT", int, None, cli_key="pl_spike_count"),
            reconnect_on_loss=config.get("PL.RECONNECT_ON_LOSS", bool, None, cli_key="pl_reconnect_on_loss"),
            reconnect_loss_count=config.get("PL.RECONNECT_LOSS_COUNT", int, None, cli_key="pl_reconnect_loss_count"),
            sustained_loss_seconds=config.get(
                "PL.SUSTAINED_LOSS_SECONDS", float, None, cli_key="pl_sustained_loss_seconds"),
            reconnect_when_maxed_out=config.get(
                "PL.RECONNECT_WHEN_MAXED_OUT", bool, None, cli_key="pl_reconnect_when_maxed_out"
            ),
            reset_on_manual_adjust=config.get("PL.RESET_ON_MANUAL_ADJUST", bool, None),
        )

        packet_loss = PacketLossAdjuster(packet_loss_settings, logger, runtime, event_bus)
        services.register("packet_loss", packet_loss)
        return packet_loss

    @staticmethod
    def _create_asha_process(services: ServiceContainer, config: ConfigResolver,
                             logger: LazyLogger) -> AshaProcessManager:
        """ASHA process settings and manager (stage 10); registers "process"."""
        # Last GUI-requested volume (RequestedVolumeState): constructed from
        # the process settings below so both release points share ONE holder
        # -- the manager's ManualGattTrigger subscriber records the request,
        # the sink launcher below and the monitor's poke path (via
        # BluetoothManager) read it.  The decode honors the registered
        # ASHA.VOLUME_BYTE_* settings (defaults = the field-given
        # hex_to_volume rule exactly).
        from ..core.requested_volume import RequestedVolumeState
        process_settings = ProcessSettings(
            startup_delay=config.get("ASHA.STARTUP_DELAY", float, None),
            startup_ready_marker=config.get("ASHA.STARTUP_READY_MARKER", str, None),
            startup_ready_timeout=config.get("ASHA.STARTUP_READY_TIMEOUT", float, None),
            terminate_grace=config.get("ASHA.TERMINATE_GRACE", float, DEFAULTS['ASHA']['TERMINATE_GRACE']),
            terminate_poll=config.get("ASHA.TERMINATE_POLL", float, DEFAULTS['ASHA']['TERMINATE_POLL']),
            select_timeout=config.get("ASHA.SELECT_TIMEOUT", float, None),
            read_buf_size=config.get("ASHA.READ_BUF_SIZE", int, None),
            parser_encoding=config.get("PARSER.ENCODING", str, None),
            parser_decode_errors=config.get("PARSER.DECODE_ERRORS", str, None),
            args=config.get("ASHA.ARGS", list, None),
            extra_args=config.get("ASHA.EXTRA_ARGS", list, None),
            sink_volume=resolve_sink_volume(config),
            startup_volume_enabled=config.get("ASHA.STARTUP_VOLUME_ENABLED", bool, None),
            volume_byte_base=config.get("ASHA.VOLUME_BYTE_BASE", int, None),
            volume_byte_sign_boundary=config.get("ASHA.VOLUME_BYTE_SIGN_BOUNDARY", int, None),
            volume_byte_modulus=config.get("ASHA.VOLUME_BYTE_MODULUS", int, None),
            volume_byte_format=config.get("ASHA.VOLUME_BYTE_FORMAT", str, None),
            terminate_signal=config.get("ASHA.TERMINATE_SIGNAL", str, None),
            force_kill_signal=config.get("ASHA.FORCE_KILL_SIGNAL", str, None),
            kill_settle_delay=config.get("ASHA.KILL_SETTLE_DELAY", float, None),
            critical_restart=config.get("ASHA.CRITICAL_RESTART", bool, None),
            restart_on_critical=config.get("ASHA.RESTART_ON_CRITICAL", bool, None),
            timeout_teardown=config.get("ASHA.TIMEOUT_TEARDOWN", bool, None),
            restart_sink_on_streaming_transition=config.get(
                "ASHA.RESTART_SINK_ON_STREAMING_TRANSITION", bool, None),
            restart_sink_min_pause_seconds=config.get(
                "ASHA.RESTART_SINK_MIN_PAUSE_SECONDS", float, None),
            auto_build=config.get("ASHA.AUTO_BUILD", bool, None, cli_key="auto_build"),
            auto_setcap=config.get("ASHA.AUTO_SETCAP", bool, None, cli_key="auto_setcap"),
            cmake_args=config.get("ASHA.CMAKE_ARGS", list, None),
            make_args=config.get("ASHA.MAKE_ARGS", list, None),
            setcap_cmd=config.get("ASHA.SETCAP_CMD", list, None),
            wrapper_cmd=config.get("ASHA.WRAPPER_CMD", list, AshaLaunchCommandSettings.COERCION_FAILED, cli_key="wrapper_cmd"),
            use_pty=config.get("ASHA.USE_PTY", bool, None),
            use_process_group=config.get("ASHA.USE_PROCESS_GROUP", bool, DEFAULTS['ASHA']['USE_PROCESS_GROUP']),
            close_fds=config.get("ASHA.CLOSE_FDS", bool, None),
            cleanup_signal=config.get("CLEANUP.SIGNAL", str, None, cli_key="cleanup_signal"),
            proc_name=config.get("CLEANUP.PROC_NAME", str, None, cli_key="cleanup_proc_name"),
            clone_dir=config.get("APP.CLONE_DIR", str, None),
            build_subdir=config.get("ASHA_BUILD.BUILD_SUBDIR", str, None),
            executable_name=config.get("ASHA_BUILD.EXECUTABLE_NAME", str, None),
            repo_url=config.get("APP.REPO_URL", str, None),
            expected_commit=config.get("APP.EXPECTED_COMMIT", str, None),
            verify_commit=config.get("APP.VERIFY_COMMIT", bool, None, cli_key="verify_commit"),
            kill_existing_deadline=config.get("ASHA.KILL_EXISTING_DEADLINE", float, None),
            kill_poll_interval=config.get("ASHA.KILL_POLL_INTERVAL", float, None),
            kill_retry_count=config.get("ASHA.KILL_RETRY_COUNT", int, None),
            terminate_wait_timeout=config.get("ASHA.TERMINATE_WAIT_TIMEOUT", float, None, cli_key="asha_terminate_wait"),
            post_sigkill_wait_timeout=config.get("ASHA.POST_SIGKILL_WAIT_TIMEOUT", float, None, cli_key="asha_post_kill_wait"),
            persist_on_exit=config.get("ASHA.PERSIST_ON_EXIT", bool, None, cli_key="asha_persist_on_exit"),
            shutdown_signal=config.get("ASHA.SHUTDOWN_SIGNAL", str, None, cli_key="asha_shutdown_signal"),
            shutdown_grace_timeout=config.get("ASHA.SHUTDOWN_GRACE_TIMEOUT", float, None, cli_key="asha_shutdown_grace"),
            setcap_timeout=config.get("APP.SETCAP_TIMEOUT", float, None),
            git_cmd=config.get("ASHA_BUILD.GIT_CMD", list, None),
            git_rev_parse_cmd=config.get("ASHA_BUILD.GIT_REV_PARSE_CMD", list, None),
            cmake_cmd=config.get("ASHA_BUILD.CMAKE_CMD", list, None),
            make_cmd=config.get("ASHA_BUILD.MAKE_CMD", list, None),
            build_lock_file=config.get("ASHA_BUILD.BUILD_LOCK_FILE", str, None),
            build_lock_perms=config.get("ASHA_BUILD.BUILD_LOCK_PERMS", int, None),
            source_dir=config.get("ASHA_BUILD.SOURCE_DIR", str, None),
            source_commit_file=config.get("ASHA_BUILD.SOURCE_COMMIT_FILE", str, None),
            sink_source=config.get("ASHA.SINK_SOURCE", str, None),
            internal_dir=config.get("ASHA_BUILD.INTERNAL_DIR", str, None),
            clone_timeout=config.get("ASHA_BUILD.CLONE_TIMEOUT", float, None),
            revision_timeout=config.get("ASHA_BUILD.REVISION_TIMEOUT", float, None),
            configure_timeout=config.get("ASHA_BUILD.CONFIGURE_TIMEOUT", float, None),
            build_timeout=config.get("ASHA_BUILD.BUILD_TIMEOUT", float, None),
            lock_timeout=config.get("ASHA_BUILD.LOCK_TIMEOUT", float, None),
            lock_poll_interval=config.get("ASHA_BUILD.LOCK_POLL_INTERVAL", float, None),
        )
        requested_volume = RequestedVolumeState(
            base=process_settings.volume_byte_base,
            sign_boundary=process_settings.volume_byte_sign_boundary,
            modulus=process_settings.volume_byte_modulus,
            byte_format=process_settings.volume_byte_format)
        services.register("requested_volume", requested_volume)
        asha_process = AshaProcessManager(process_settings, logger,
                                          requested_volume=requested_volume)
        services.register("process", asha_process)
        return asha_process

    @staticmethod
    def _create_secondary_reconnect(services: ServiceContainer, config: ConfigResolver, logger: LazyLogger,
                                    runtime: RuntimeState, event_bus: EventBus, *, backend,
                                    device_manager: DeviceManager, async_manager: AsyncEventLoopManager,
                                    cmd_settings: CmdSettings, session_modes: SessionModeSettings,
                                    automatic_volume_defaults: AutomaticVolumeDefaults,
                                    use_dbus: bool) -> SecondaryReconnectionManager:
        """Secondary reconnection settings and manager (stage 11).

        Wires the device manager and the loudness mode; registers "reconnect"."""
        reconnect_settings = SecondaryReconnectSettings(
            filter_dfu=config.get('APP.FILTER_DFU', bool, None),
            dfu_pattern=config.get('REGEX.DFU_PATTERN', str, None),
            mode=config.get("RECONN.SECONDARY_MODE", str, DEFAULTS['RECONN']['SECONDARY_MODE']),
            initial_delay=config.get("RECONN.SECONDARY_INITIAL_DELAY", float, DEFAULTS['RECONN']['SECONDARY_INITIAL_DELAY']),
            max_delay=config.get("RECONN.SECONDARY_MAX_DELAY", float, DEFAULTS['RECONN']['SECONDARY_MAX_DELAY']),
            max_attempts=config.get("RECONN.SECONDARY_MAX_ATTEMPTS", int, DEFAULTS['RECONN']['SECONDARY_MAX_ATTEMPTS']),
            backoff_multiplier=config.get("RECONN.SECONDARY_BACKOFF_MULTIPLIER", float, DEFAULTS['RECONN']['SECONDARY_BACKOFF_MULTIPLIER']),
            retry_attempts=config.get("RECONN.SECONDARY_RETRY_ATTEMPTS", int, DEFAULTS['RECONN']['SECONDARY_RETRY_ATTEMPTS']),
            apply_gatt_on_reconnect=config.get("RECONN.APPLY_GATT_ON_RECONNECT", bool, None),
            partial_restart_clear_devices=config.get("RECONN.PARTIAL_RESTART_CLEAR_DEVICES", bool, None),
            partial_restart_clear_processed=config.get("RECONN.PARTIAL_RESTART_CLEAR_PROCESSED", bool, None),
            volume_sec_value=automatic_volume_defaults.secondary,
            volume_sec_id=_gatt_get(
                config, "GATT.Volume_Sec.ID", "GATT.VOLUME_SEC_ID", str, DEFAULTS["GATT"]["VOLUME_SEC_ID"],
                "ASHA_GATT_VOLUME_SEC_ID", "gatt_volume_sec_id"),
            pool_max_workers=config.get("APP.RECONNECT_POOL_MAX_WORKERS", int, None),
            enable_async_loop=config.get("APP.ENABLE_ASYNC_LOOP", bool, None),
            use_dbus=use_dbus,
            bt_cmd=config.get("BTP.BLUETOOTHCTL_CMD", list, DEFAULTS['BTP']['BLUETOOTHCTL_CMD']),
            retry_delay=config.get_cv("APP.RETRY_DELAY").get(),
            bt_connect_marker=config.get("BTP.CONNECT_MARKER", str, None),
            bt_already_connected_marker=config.get("BTP.ALREADY_CONNECTED_MARKER", str, None),
            bt_verify_cmd=config.get("BT.VERIFY_CONNECTED_CMD", str, DEFAULTS['BT']['VERIFY_CONNECTED_CMD']),
            bt_connected_marker=config.get("BT.CONNECTED_MARKER", str, DEFAULTS['BT']['CONNECTED_MARKER']),
            bt_connected_not_marker=config.get("BT.CONNECTED_NOT_MARKER", str),
            device_not_available_marker=config.get("BTP.DEVICE_NOT_AVAILABLE_MARKER", str),
            total_timeout=config.get("RECONN.TOTAL_TIMEOUT", float, None),
            async_timeout_buffer=config.get("RECONN.ASYNC_TIMEOUT_BUFFER", float, None),
            bt_in_progress_marker=config.get("BTP.IN_PROGRESS_MARKER", str, None),
            bt_connect_cmd=config.get("BTP.CONNECT_CMD", str, DEFAULTS["BTP"]["CONNECT_CMD"]),
        )
        # BT.PAIR_BEFORE_CONNECT gate: one shared instance for every normal
        # connection path (discovery-driven connector attempts, explicit
        # requests and these secondary reconnection workers), so Pair calls
        # for one device can never overlap across components. Disabled (the
        # registered default) it passes through with no Bluetooth traffic.
        from ..bluetooth.pair_gate import PairBeforeConnectGate
        from ..config.settings import PairBeforeConnectSettings
        pair_gate = PairBeforeConnectGate(
            PairBeforeConnectSettings.from_config(config), backend, logger)
        services.register("pair_gate", pair_gate)
        reconnect = SecondaryReconnectionManager(
            reconnect_settings,
            logger,
            runtime,
            event_bus,
            backend,
            async_manager=async_manager,
            cmd_settings=cmd_settings,
            pair_gate=pair_gate,
        )
        reconnect.set_device_manager(device_manager)
        reconnect.set_loudness(session_modes.loudness)
        services.register("reconnect", reconnect)
        return reconnect

    @staticmethod
    def _bluetooth_manager_settings(config: ConfigResolver, use_dbus: bool,
                                    automatic_volume_defaults: AutomaticVolumeDefaults,
                                    audio_session: AudioSessionSettings):
        """Settings carriers for BluetoothManager and its components (stage 12).

        Built in this order: connection monitor, automatic GATT, scanner, ASHA monitor,
        connector, manager and advertisement settings; returned in the same order."""
        monitor_settings = ConnectionMonitorSettings(
            loss_confirmation_checks=config.get("MONITOR.LOSS_CONFIRMATION_CHECKS", int, None),
            active_sleep=config.get("MONITOR.ACTIVE_SLEEP", float, None),
            idle_sleep=config.get("MONITOR.IDLE_SLEEP", float, None),
            check_ttl=config.get("MONITOR.CHECK_TTL", float, None),
            join_timeout=config.get("MONITOR.JOIN_TIMEOUT", float, None),
        )
        batch_per_call_timeout_float = config.get_cv("GATT.BATCH_PER_CALL_TIMEOUT").get()
        # Owned automatic-GATT keys resolve without default substitution and
        # are validated by the frozen profile (preflight reports them first).
        gatt_settings = GattManagerSettings.from_config(
            config,
            volume_id=_gatt_get(config, "GATT.Volume.ID", "GATT.VOLUME_ID", str, _GATT_DEFAULT_ID,
                                "ASHA_GATT_VOLUME_ID", "gatt_volume_id"),
            volume_value=automatic_volume_defaults.primary,
            volume_sec_value=automatic_volume_defaults.secondary,
            batch_per_call_timeout_resolved=batch_per_call_timeout_float,
            bluetoothctl_cmd=config.get("BTP.BLUETOOTHCTL_CMD", list, DEFAULTS['BTP']['BLUETOOTHCTL_CMD']),
            script_template=config.get("GATT.SCRIPT_TEMPLATE", str, DEFAULTS["GATT"]["SCRIPT_TEMPLATE"]),
        )
        scanner_settings = ScannerSettings.from_config(config, use_dbus=use_dbus)
        asha_monitor_settings = AshaMonitorSettings(
            critical_restart=config.get("ASHA.CRITICAL_RESTART", bool, None),
            restart_on_critical=config.get("ASHA.RESTART_ON_CRITICAL", bool, None),
            timeout_teardown=config.get("ASHA.TIMEOUT_TEARDOWN", bool, None),
            timeout_qs=config.get("APP.TIMEOUT_QS", float, None),
            suppress_restart_during_partial=config.get("APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART", bool, None),
            parser_encoding=config.get("PARSER.ENCODING", str),
            parser_raw_mirror_decode_errors=config.get("PARSER.RAW_MIRROR_DECODE_ERRORS", str, None),
            parser_line_delim=config.get("PARSER.LINE_DELIM", str, DEFAULTS['PARSER']['LINE_DELIM'], cli_key="parser_line_delim"),
            parser_decode_errors=config.get("PARSER.DECODE_ERRORS", str, DEFAULTS['PARSER']['DECODE_ERRORS'], cli_key="parser_decode_errors"),
            parser_remove_marker=config.get("PARSER.REMOVE_MARKER", str, DEFAULTS['PARSER']['REMOVE_MARKER'], cli_key="parser_remove_marker"),
            parser_ring_marker=config.get("PARSER.RING_MARKER", str, DEFAULTS['PARSER']['RING_MARKER'], cli_key="parser_ring_marker"),
            parser_ready_marker=config.get("PARSER.READY_MARKER", str, DEFAULTS['PARSER']['READY_MARKER'], cli_key="parser_ready_marker"),
            parser_state_marker=config.get("PARSER.STATE_MARKER", str, DEFAULTS['PARSER']['STATE_MARKER'], cli_key="parser_state_marker"),
            parser_paused_marker=config.get("PARSER.PAUSED_MARKER", str, DEFAULTS['PARSER']['PAUSED_MARKER'], cli_key="parser_paused_marker"),
            parser_streaming_marker=config.get("PARSER.STREAMING_MARKER", str, DEFAULTS['PARSER']['STREAMING_MARKER'], cli_key="parser_streaming_marker"),
            parser_connected_false_marker=config.get(
                "PARSER.CONNECTED_FALSE_MARKER", str, DEFAULTS["PARSER"]["CONNECTED_FALSE_MARKER"],
                cli_key="parser_connected_false_marker"),
            parser_state_new_prefix=config.get("PARSER.STATE_NEW_PREFIX", str, DEFAULTS['PARSER']['STATE_NEW_PREFIX']),
            re_ring_pattern=config.get("REGEX.RING_PATTERN", str, cli_key="re_ring_pattern"),
            re_remove_pattern=config.get("REGEX.REMOVE_PATTERN", str, cli_key="re_remove_pattern"),
            re_crit_pattern=config.get("REGEX.CRIT_PATTERN", str, cli_key="re_crit_pattern"),
            re_ready_pattern=config.get("REGEX.READY_PATTERN", str, cli_key="re_ready_pattern"),
            parser_max_buf_size=config.get("APP.PARSER_MAX_BUF_SIZE", int, None),
            reader_join_timeout=config.get("APP.READER_THREAD_JOIN_TIMEOUT", float, None),
            select_timeout=config.get("APP.ASHA_MONITOR_SELECT_TIMEOUT", float, None),
            read_buf_size=config.get("APP.ASHA_MONITOR_READ_BUF_SIZE", int, None),
            lifecycle_join_timeout=config.get("APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT", float, None),
            drain_timeout=config.get("ASHA.READER_DRAIN_TIMEOUT", float, None),
            drain_select_cap=config.get("ASHA.DRAIN_SELECT_CAP", float, None),
            restart_sink_on_streaming_transition=config.get(
                "ASHA.RESTART_SINK_ON_STREAMING_TRANSITION", bool, None),
            restart_sink_min_pause_seconds=config.get(
                "ASHA.RESTART_SINK_MIN_PAUSE_SECONDS", float, None),
        )

        connector_settings = BluetoothConnectorSettings(
            device_not_available_marker=config.get("BTP.DEVICE_NOT_AVAILABLE_MARKER", str, DEFAULTS["BTP"]["DEVICE_NOT_AVAILABLE_MARKER"]),
            allow_mac_replacement=config.get("APP.ALLOW_MAC_REPLACEMENT", bool, None, cli_key="allow_mac_replacement"),
            max_concurrent_connect_attempts=config.get("APP.MAX_CONCURRENT_CONNECT_ATTEMPTS", int, None),
            connect_max_retries=config.get("APP.CONNECT_MAX_RETRIES", int, None),
            retry_delay=config.get_cv("APP.RETRY_DELAY").get(),
            connect_attempt_timeout=config.get_cv("APP.CONNECT_ATTEMPT_TIMEOUT").get(),
            use_dbus=use_dbus,
            enable_async_loop=config.get("APP.ENABLE_ASYNC_LOOP", bool, None),
            bt_cmd=config.get("BTP.BLUETOOTHCTL_CMD", list, DEFAULTS['BTP']['BLUETOOTHCTL_CMD']),
            remove_on_timeout=config.get("APP.REMOVE_ON_TIMEOUT", bool, None, cli_key="remove_on_timeout"),
            pair_trust_all=config.get("APP.PAIR_TRUST_ALL", bool, None),
            pair_trust_macs=config.get("APP.PAIR_TRUST_MACS", list, None),
            disable_discoverable_mode=config.get("BT.DISABLE_DISCOVERABLE_MODE", str, None),
            pre_connect_delay=config.get_cv("APP.PRE_CONNECT_DELAY").get(),
            reconnect_secondary_enabled=config.get("RECONN.SECONDARY_ENABLED", bool, DEFAULTS['RECONN']['SECONDARY_ENABLED'], cli_key="secondary_reconnect"),
            gatt_volume_sec_id=_gatt_get(config, "GATT.Volume_Sec.ID", "GATT.VOLUME_SEC_ID", str,
                                         DEFAULTS["GATT"]["VOLUME_SEC_ID"],
                                         "ASHA_GATT_VOLUME_SEC_ID", "gatt_volume_sec_id"),
            bt_connect_marker=config.get("BTP.CONNECT_MARKER", str, None),
            bt_already_connected_marker=config.get("BTP.ALREADY_CONNECTED_MARKER", str, None),
            bt_verify_cmd=config.get("BT.VERIFY_CONNECTED_CMD", str, DEFAULTS['BT']['VERIFY_CONNECTED_CMD']),
            bt_connected_marker=config.get("BT.CONNECTED_MARKER", str, DEFAULTS['BT']['CONNECTED_MARKER']),
            bt_connected_not_marker=config.get("BT.CONNECTED_NOT_MARKER", str),
            # Carrier-only copies: the connector never reads them. BluetoothctlBackend
            # consumes BT.DISCONNECT_CMD/REMOVE_CMD through BluetoothctlDeviceCommandSettings.
            semaphore_timeout=config.get("APP.CONNECT_SEMAPHORE_TIMEOUT", float, None),
            async_timeout_buffer=config.get("APP.CONNECT_ASYNC_TIMEOUT_BUFFER", float, None),
            bt_in_progress_marker=config.get("BTP.IN_PROGRESS_MARKER", str, None),
            # Connect-failure cooldown: after
            # APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD consecutive definitive
            # failed connect attempts (default 1) a mac stops winning
            # dispatches for this many seconds
            # (kills the stale-RPA instant-re-dispatch slot-starvation loop;
            # see BluetoothConnector._record_connect_failure).  0 disables.
            connect_failure_cooldown=config.get(
                "APP.CONNECT_FAILURE_COOLDOWN", float, None,
                cli_key="connect_failure_cooldown"),
            connect_failure_cooldown_threshold=config.get(
                "APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD", int, None),
            connect_failure_history_max=config.get(
                "APP.CONNECT_FAILURE_HISTORY_MAX", int, None),
            connect_proc_kill_wait=config.get("APP.CONNECT_PROC_KILL_WAIT", float, None),
            pre_connect_poll_interval=config.get("APP.PRE_CONNECT_POLL_INTERVAL", float, None),
            dbus_probe_timeout=config.get("APP.DBUS_PROBE_TIMEOUT", float, None),
            post_connect_pool_size=config.get("APP.POST_CONNECT_POOL_SIZE", int, None),
            connect_raw_snippet_chars=config.get("APP.CONNECT_RAW_SNIPPET_CHARS", int, None),
            bt_connect_cmd=config.get("BTP.CONNECT_CMD", str, DEFAULTS["BTP"]["CONNECT_CMD"]),
        )

        bt_manager_settings = BluetoothManagerSettings(
            filter_dfu=config.get('APP.FILTER_DFU', bool, None),
            dfu_pattern=config.get('REGEX.DFU_PATTERN', str, None),
            trace_stale_after=config.get("APP.TRACE_STALE_AFTER", float, None),
            re_new_pattern=config.get("REGEX.NEW_PATTERN", str, cli_key="re_new_pattern"),
            re_chg_pattern=config.get("REGEX.CHG_PATTERN", str, cli_key="re_chg_pattern"),
            re_mac_pattern=config.get("REGEX.MAC_PATTERN", str, cli_key="re_mac_pattern"),
            re_device_pattern=config.get("REGEX.DEVICE_PATTERN", str, cli_key="re_device_pattern"),
            primary_devices=config.get("APP.PRIMARY_DEVICES", list, cli_key="primary_devices"),
            secondary_devices=config.get("APP.SECONDARY_DEVICES", list, cli_key="secondary_devices"),
            volume_value=automatic_volume_defaults.primary,
            volume_sec_value=automatic_volume_defaults.secondary,
            blacklist=config.get("BLACKLIST", list, DEFAULTS['BLACKLIST']),
            use_dbus=use_dbus,
            init_commands=config.get("BT.INIT_COMMANDS", list, None),
            pair_init_commands=config.get("BT.PAIR_INIT_COMMANDS", list, None),
            normal_agent_cmd=config.get("BT.NORMAL_AGENT_CMD", list, None),
            pairable_on_cmd=config.get("BT.PAIRABLE_ON_CMD", list, None),
            init_poll_interval=config.get("BT.INIT_POLL_INTERVAL", float, None),
            powered_on_marker=config.get("BT.POWERED_ON_MARKER", str, None),
            init_powered_timeout=config.get("BT.INIT_POWERED_TIMEOUT", float, None),
            bluetoothctl_cmd=config.get("BTP.BLUETOOTHCTL_CMD", list, DEFAULTS['BTP']['BLUETOOTHCTL_CMD']),
            agent_off_cmd=config.get("BT.AGENT_OFF_CMD", list, None),
            power_off_cmd=config.get("BT.POWER_OFF_CMD", list, None),
            pairable_off_cmd=config.get("BT.PAIRABLE_OFF_CMD", list, None),
            reconn_secondary_enabled=config.get("RECONN.SECONDARY_ENABLED", bool, DEFAULTS['RECONN']['SECONDARY_ENABLED']),
            reset_latency_on_reconnect=audio_session.reset_latency_on_reconnect,
            lat1_default=audio_session.lat1,
            lat2_default=audio_session.lat2,
            audio_start_pool_size=config.get("APP.AUDIO_START_POOL_SIZE", int, None),
            post_connect_pool_size=config.get("APP.POST_CONNECT_POOL_SIZE", int, None),
            audio_start_min_primary=config.get("APP.AUDIO_START_MIN_PRIMARY", int, None),
            audio_start_min_secondary=config.get("APP.AUDIO_START_MIN_SECONDARY", int, None),
            show_cmd=config.get("BT.SHOW_CMD", str, None),
        )

        ad_settings = AdvertisementSettings.from_config(config)
        # ASHA stream-control payload/gating profile and the three
        # independent retry policies; both frozen once here and validated by
        # their profiles (preflight reports failures before any worker runs).
        asha_control_settings = AshaControlSettings.from_config(config)
        retry_settings = RetryPolicySettings.from_config(config)
        # REMOVAL.* policies: independent, all default-disabled, validated by
        # their profile (preflight reports failures before any worker runs).
        removal_settings = DeviceRemovalSettings.from_config(config)
        # FORWARDING_HOLD coordination profile: validated on its own, then
        # cross-checked against the ASHA_CONTROL snapshot (ENGAGE='all-stops'
        # would deadlock the gate without a Start dispatch to release it).
        forwarding_hold_settings = ForwardingHoldSettings.from_config(config)
        forwarding_hold_settings.validate_against(asha_control_settings)
        return (monitor_settings, gatt_settings, scanner_settings, asha_monitor_settings, connector_settings,
                bt_manager_settings, ad_settings, asha_control_settings, retry_settings, removal_settings,
                forwarding_hold_settings)

    @staticmethod
    def _create_bluetooth_manager(services: ServiceContainer, config: ConfigResolver, logger: LazyLogger,
                                  runtime: RuntimeState, event_bus: EventBus, session_config, *, backend,
                                  device_manager: DeviceManager, audio, packet_loss: PacketLossAdjuster,
                                  asha_process: AshaProcessManager, connection_delay: ConnectionDelayManager,
                                  reconnect: SecondaryReconnectionManager,
                                  async_manager: AsyncEventLoopManager, session_modes: SessionModeSettings,
                                  use_dbus: bool, automatic_volume_defaults: AutomaticVolumeDefaults,
                                  audio_session: AudioSessionSettings, cmd_settings: CmdSettings,
                                  thread_settings: ThreadSettings) -> BluetoothManager:
        """BluetoothManager and its bootstrap-attached collaborators (stage 12).

        Settings first, then the context with the session-mode override (set before
        construction), the manager, manual GATT, the D-Bus lifecycle, controller
        recovery and the session-mode setters; registers "bluetooth".

        The long parameter list is deliberate (as in _create_gtk_manager and
        _create_secondary_reconnect): each parameter is one distinct collaborator
        or captured settings snapshot, passed on to a constructor here. The stage
        helpers need different subsets of the shared context and snapshots, so a
        bundle object would give each helper values it does not use and hide
        which ones it actually depends on."""
        (monitor_settings, gatt_settings, scanner_settings, asha_monitor_settings, connector_settings,
         bt_manager_settings, ad_settings, asha_control_settings, retry_settings,
         removal_settings, forwarding_hold_settings) = Bootstrap._bluetooth_manager_settings(
            config, use_dbus, automatic_volume_defaults, audio_session)
        from ..bluetooth.removal_policy import DeviceRemovalPolicy
        # One policy executor shared by the manager (unexpected-disconnect),
        # the connector (connection-failure/retry-exhaustion), the
        # application (exit, ASHA session failure) and the connector's
        # intentionally-removed dispatch gate.
        removal_policy = DeviceRemovalPolicy(removal_settings, backend, device_manager, logger)
        # The forwarding-gate coordinator: constructed only when
        # FORWARDING_HOLD.ENABLED is true (otherwise None keeps the engine's
        # gate paths inert, exactly the historical behavior).  Its lifecycle
        # is owned by the stream-control engine (begin_shutdown/shutdown).
        forwarding_gate = None
        if forwarding_hold_settings.enabled:
            from ..process.forwarding_gate import ForwardingGateCoordinator
            forwarding_gate = ForwardingGateCoordinator(
                forwarding_hold_settings, logger, thread_settings=thread_settings)
            logger.info(
                "[FORWARDING-HOLD] coordination enabled (socket=%s, engage=%s, "
                "on_hold_failure=%s)",
                forwarding_gate.socket_path or '<default>',
                forwarding_hold_settings.engage,
                forwarding_hold_settings.on_hold_failure)

        bt_context = BluetoothContext(config=config, logger=logger, runtime=runtime, event_bus=event_bus)
        # Mode_override must be set BEFORE BluetoothManager construction so it
        # flows through to both BluetoothConnector and AshaMonitor.
        # One decision (SECONDARY_ONLY wins when both are set, the documented
        # precedence).
        bt_context.mode_override = session_modes.mode_override
        bluetooth = BluetoothManager(
            bt_context,
            backend,
            device_manager,
            audio,
            packet_loss,
            asha_process,
            connection_delay,
            reconnect,
            settings=bt_manager_settings,
            ad_settings=ad_settings,
            disconnect_on_exit=session_modes.disconnect_on_exit,
            reconnect=config.get("APP.RECONNECT", bool, DEFAULTS['APP']['RECONNECT'], cli_key="reconnect"),
            monitor_settings=monitor_settings,
            gatt_settings=gatt_settings,
            scanner_settings=scanner_settings,
            asha_monitor_settings=asha_monitor_settings,
            async_manager=async_manager,
            connector_settings=connector_settings,
            cmd_settings=cmd_settings,
            thread_settings=thread_settings,
            session_modes=session_modes,
            asha_control_settings=asha_control_settings,
            retry_settings=retry_settings,
            removal_policy=removal_policy,
            forwarding_gate=forwarding_gate,
            pair_gate=services.get("pair_gate") if services.has("pair_gate") else None,
            requested_volume=(services.get("requested_volume")
                              if services.has("requested_volume") else None),
        )
        from ..bluetooth.manual_gatt import ManualGattController
        bluetooth.manual_gatt = ManualGattController(
            session_config, backend, device_manager, event_bus, logger)
        from ..bluetooth.lifecycle import BluetoothDBusLifecycle
        enable_power = session_modes.enable_bluetooth
        bluetooth.dbus_lifecycle = BluetoothDBusLifecycle(config, backend, logger, enable_power=enable_power)
        from ..bluetooth.controller import ControllerRecovery, select_controller_transport
        from ..config.settings import ControllerSettings
        controller_settings = ControllerSettings.from_config(config)
        bluetooth.controller_recovery = ControllerRecovery(
            controller_settings,
            select_controller_transport(config, controller_settings, logger=logger),
            device_manager, runtime.shutdown_event, logger,
            pause=bluetooth.pause_controller_discovery,
            resume=bluetooth.resume_controller_discovery)
        bluetooth.connector.controller_recovery = bluetooth.controller_recovery
        bluetooth.set_loudness(session_modes.loudness)
        bluetooth.set_clean_state(session_modes.clean_state)
        bluetooth.set_disable_advertisement(session_modes.disable_advertisement)
        # mode_override already decided above; the setters only ever narrow.
        bluetooth.set_primary_only(session_modes.mode_override == "primary_only")
        bluetooth.set_secondary_only(session_modes.mode_override == "secondary_only")
        bluetooth.set_pair_mode(session_modes.pair_mode)
        bluetooth.set_reset_on_failure(session_modes.reset_on_failure)
        services.register("bluetooth", bluetooth)
        return bluetooth

    @staticmethod
    def _create_change_handler(services: ServiceContainer, event_bus: EventBus, logger: LazyLogger,
                               runtime: RuntimeState, audio):
        """Config change handler with the live AUDIO.LAT1/LAT2 appliers (stage 13b).

        Registers "change_handler"."""
        from ..config.change_handler import ConfigChangeHandler
        change_handler = ConfigChangeHandler(
            event_bus, logger, runtime,
            audio_combiner=audio, asha_monitor=None)
        change_handler.register_live_applier(
            "AUDIO.LAT1",
            lambda v: audio.set_latencies(v, runtime.get_latencies()[1], source="manual"))
        change_handler.register_live_applier(
            "AUDIO.LAT2",
            lambda v: audio.set_latencies(runtime.get_latencies()[0], v, source="manual"))
        services.register("change_handler", change_handler)
        return change_handler

    @staticmethod
    def _create_gtk_manager(services: ServiceContainer, config: ConfigResolver, logger: LazyLogger,
                            runtime: RuntimeState, event_bus: EventBus, session_config, *,
                            device_manager: DeviceManager, audio, audio_enabled: bool,
                            audio_session: AudioSessionSettings, change_handler, config_saver,
                            bluetooth: BluetoothManager, backend, use_dbus: bool,
                            thread_settings: ThreadSettings) -> None:
        """GTK UI manager and its D-Bus context ownership (stage 14; called only with GTK enabled).

        Registers "gtk_manager"."""
        bluetooth.gatt_readback = None  # Entry is initialized from resolved configuration.
        from ..gui.gtk_manager import GtkUIManager
        gtk_settings = GtkSettings.from_config(config)
        gtk_manager = GtkUIManager(
            session_config,
            logger,
            runtime,
            device_manager,
            event_bus,
            audio,
            change_handler=change_handler,
            save_callback=config_saver.flush,
            settings=gtk_settings,
            show_latency_controls=audio_enabled,
            latency_defaults=(audio_session.lat1, audio_session.lat2),
            readback=bluetooth.gatt_readback,
            gatt_readiness=bluetooth.manual_gatt.readiness,
            thread_settings=thread_settings,
        )
        gtk_manager.coordinates_dbus = bool(use_dbus or bluetooth.dbus_lifecycle.enabled)
        if gtk_manager.coordinates_dbus:
            bluetooth.dbus_lifecycle.context_owner = gtk_manager
            if use_dbus:
                backend._proxy.context_owner = gtk_manager
        services.register("gtk_manager", gtk_manager)


def _save_config(session_config, logger, runtime):
    from ..config.config_save import save_latencies_to_config

    lat1, lat2 = runtime.get_latencies()
    save_latencies_to_config(session_config, logger, lat1, lat2)
