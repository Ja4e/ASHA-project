"""Determines whether a configuration change can be applied live
or requires backend restart.
"""
from typing import Callable

from ..core.events import BackendRestartRequired, ConfigChanged
from ..core.state import RuntimeState


class ConfigChangeHandler:
    """Handles runtime configuration changes and determines applicability."""

    LIVE_KEYS = frozenset({'AUDIO.LAT1', 'AUDIO.LAT2'})
    # These values are captured by both controller and backend at construction.
    CONSTRUCTION_PREFIXES = ('GTK.GATT.', 'STARTUP.', 'BT_CACHE.', 'ASHA_BUILD.', 'PP.', 'PARSER.', 'MONITOR.', 'PL.', 'DELAY.', 'SCAN.')
    CONSTRUCTION_KEYS = frozenset({
        "BTP.CONNECT_MARKER", "BTP.ALREADY_CONNECTED_MARKER", "BTP.IN_PROGRESS_MARKER",
        "AUDIO.MONITOR_INTERVAL", "AUDIO.SINK_WAIT_TIMEOUT", "AUDIO.SINK_POLL_INTERVAL",
        "AUDIO.SINK_TTL", "AUDIO.JOIN_TIMEOUT", "AUDIO.ZOMBIE_CLEANUP_INTERVAL", "AUDIO.DEFAULT_SINK_TTL",
        "APP.READER_THREAD_JOIN_TIMEOUT", "APP.ASHA_MONITOR_SELECT_TIMEOUT", "APP.ASHA_MONITOR_READ_BUF_SIZE", "APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT", "ASHA.READER_DRAIN_TIMEOUT", "ASHA.DRAIN_SELECT_CAP",
        "APP.MAX_DEVICES", "APP.SECONDARY_MAX_CONNECTIONS", "APP.SECONDARY_SINGLE_DEVICE_MODE", "APP.SECONDARY_SINGLE_DEVICE_MAX", "GATT.PER_DEVICE_VOLUME",
        "RECONN.SECONDARY_ENABLED",
        "APP.EXIT_CODE_NO_DEVICES", "GTK.ENABLED",
        "PROCESS.FORCE_KILL_TIMEOUT",
        "PROCESS.SCAN_WAIT_TIMEOUT",
        "BTP.SELECT_TIMEOUT",
        "ENV.PRI_O_KEY", "ENV.SEC_O_KEY",
        "BT.ADAPTER_PATH", "BT.AD_MANAGER_IFACE", "BT.AD_PATH_BASE",
        "ENV.GATT_VOLUME_OVERRIDE_KEY", "GATT.VOLUME_VALUE", "GATT.VOLUME_SEC_VALUE",
        'BTP.GATT_TIMEOUT', 'BTP.GATT_SELECT_TIMEOUT', 'BTP.GATT_WRITE_TIMEOUT', 'BTP.ECHO_TIMEOUT', 'BTP.WRITE_DELAY', 'BTP.SERVICES_RESOLVED_TIMEOUT',
        'BTP.PAIRED_MARKER', 'BTP.BONDED_MARKER', 'BTP.TRUSTED_MARKER', 'BTP.DISCOVERABLE_OFF_MARKER', 'BTP.PAIRABLE_OFF_MARKER', 'BTP.KILL_WAIT_TIMEOUT', 'BTP.HK_SETTLE', 'BTP.SERVICES_RESOLVED_POLL_INTERVAL', 'BTP.SHOW_CMD',
        "BTP.EXIT_CMD",
        'BTP.CONNECT_CMD', 'BTP.INFO_CMD', 'BTP.PAIR_CMD', 'BTP.TRUST_CMD', 'BTP.DISCOVERABLE_OFF_CMD', 'BTP.PAIRABLE_OFF_CMD', 'BTP.GATT_SELECT_ATTR_CMD', 'BTP.GATT_WRITE_CMD', 'BTP.ECHO_CMD', 'GATT.SCRIPT_TEMPLATE', 'REGEX.MAC_PATTERN', 'REGEX.GATT_UUID_SHORT_PATTERN', 'REGEX.GATT_UUID_LONG_PATTERN', 'REGEX.GATT_VALUE_PATTERN',
        "ASHA.KILL_SETTLE_DELAY",
        "ASHA.CRITICAL_RESTART", "ASHA.RESTART_ON_CRITICAL", "ASHA.TIMEOUT_TEARDOWN",
        "ASHA.RESTART_SINK_ON_STREAMING_TRANSITION",
        "ASHA.RESTART_SINK_MIN_PAUSE_SECONDS",
        "ASHA.STARTUP_DELAY", "ASHA.STARTUP_READY_MARKER", "ASHA.STARTUP_READY_TIMEOUT", "ASHA.SELECT_TIMEOUT", "ASHA.READ_BUF_SIZE",
        "ASHA.ARGS", "ASHA.EXTRA_ARGS", "ASHA.WRAPPER_CMD", "ASHA.USE_PTY", "ASHA.CLOSE_FDS",
        "ASHA.SINK_VOLUME", "ASHA.STARTUP_VOLUME_ENABLED", "ASHA.STARTUP_VOLUME_VALUE",
        "ASHA.TERMINATE_SIGNAL", "ASHA.FORCE_KILL_SIGNAL", "ASHA.SHUTDOWN_SIGNAL", "ASHA.SHUTDOWN_GRACE_TIMEOUT",
        "CLEANUP.SIGNAL", "CLEANUP.PROC_NAME", "LOCK.PID_REUSE_THRESHOLD",
        "ASHA.AUTO_BUILD", "APP.CLONE_DIR", "APP.REPO_URL", "APP.EXPECTED_COMMIT", "APP.VERIFY_COMMIT",
        "ASHA_BUILD.SOURCE_DIR", "ASHA_BUILD.SOURCE_COMMIT_FILE", "ASHA_BUILD.INTERNAL_DIR", "ASHA.SINK_SOURCE",
        "ASHA.AUTO_SETCAP", "ASHA.SETCAP_CMD",
        "APP.PRIORITY_PRIMARY", "BT.DISABLE_DISCOVERABLE_MODE",
        "BTP.MAX_WORKERS", "BTP.CIRCUIT_THRESHOLD", "BTP.CIRCUIT_COOLDOWN",
        'GTK.GATT_ROW_MAX_WIDTH', 'GTK.GATT_ONLY_TITLE', 'ASHA.USE_PROCESS_GROUP',
        'ENV.PREFIX', 'BT.USE_DBUS', 'ENV.DELAY_SECONDS_KEY', 'APP.HEALTH_CHECK_INTERVAL', 'APP.HEALTH_JOIN_TIMEOUT', 'APP.ASYNC_LOOP_JOIN_TIMEOUT', 'APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', 'APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT',
        'APP.POLL_DEVICES_ENABLED', 'APP.PROCESSED_TTL', 'APP.CONNECT_WORKER_POOL_SIZE', 'APP.SCANNER_MAX_PROCESSED_SIZE',
        'APP.SCAN_THREAD_JOIN_TIMEOUT', 'APP.SCANNER_SELECT_TIMEOUT',
        'APP.SCANNER_READ_BUF_SIZE', 'APP.SCANNER_PROC_WAIT_TIMEOUT',
        'ASHA.KILL_EXISTING_DEADLINE', 'ASHA.KILL_POLL_INTERVAL',
        'ASHA.KILL_RETRY_COUNT', 'ASHA.TERMINATE_WAIT_TIMEOUT',
        'ASHA.POST_SIGKILL_WAIT_TIMEOUT',
        'APP.PARSER_MAX_BUF_SIZE', 'REGEX.RING_PATTERN', 'REGEX.REMOVE_PATTERN',
        'REGEX.CRIT_PATTERN', 'REGEX.READY_PATTERN',
        'BTP.BLUETOOTHCTL_CMD', 'BT.VERIFY_CONNECTED_CMD', 'BT.CONNECTED_MARKER',
        'BT.CONNECTED_NOT_MARKER', 'BTP.DEVICE_NOT_AVAILABLE_MARKER',
        'DBUS.AD_IFACE', 'DBUS.AD_PATH_BASE', 'DBUS.AD_MANAGER_IFACE',
        'BT.AD_TYPE', 'BT.AD_LOCAL_NAME', 'BT.AD_INCLUDES', 'BT.AD_LEGACY_ADVERTISING',
        'BT.AD_INTERFACE_WAIT_TIMEOUT', 'BT.AD_THREAD_JOIN_TIMEOUT',
        'DBUS.ADVERTISEMENT_TIMEOUT', 'GATT.VOLUME_ID',
        'LOCK.CLEANUP_COMMAND_TIMEOUT', 'AUDIO.PACTL_CMD', 'AUDIO.PACTL_UNLOAD_MODULE',
        'ASHA.CMAKE_ARGS', 'ASHA.MAKE_ARGS',
        'DBUS.STARTUP_TIMEOUT', 'DBUS.STARTUP_POLL_INTERVAL',
        'DBUS.SERVICE_NAME', 'DBUS.ADAPTER_PATH', 'DBUS.ADAPTER_IFACE',
        'DBUS.PROPERTIES_IFACE', 'REGEX.DEVICE_PATTERN',
        'REGEX.NEW_PATTERN', 'REGEX.CHG_PATTERN',
        'APP.PRIMARY_DEVICES', 'APP.SECONDARY_DEVICES', 'BLACKLIST',
        'APP.FILTER_DFU', 'REGEX.DFU_PATTERN', 'APP.USE_DAEMON_THREADS',
        'RECONN.SECONDARY_MODE', 'RECONN.SECONDARY_INITIAL_DELAY', 'RECONN.SECONDARY_MAX_DELAY',
        'RECONN.SECONDARY_MAX_ATTEMPTS', 'RECONN.SECONDARY_BACKOFF_MULTIPLIER',
        'RECONN.SECONDARY_RETRY_ATTEMPTS',
        'DBUS.AGENT', 'DBUS.AGENT_PROCEED_ON_FAILURE', 'DBUS.POWER_CONTROL',
        'LOCK.DIR', 'LOCK.FILE', 'LOCK.STATE_FILE', 'LOCK.DIR_PERMS', 'LOCK.PERMS',
        'LOCK.FALLBACK_PERMS', 'ENV.LOCK_FD_KEY', 'ENV.LOCK_PATH_KEY',
        'DBUS.DEVICE_IFACE', 'DBUS.GATT_SERVICE_IFACE', 'DBUS.GATT_CHAR_IFACE',
        'DBUS.OBJECT_MANAGER_IFACE', 'DBUS.UUID_BASE_FMT', 'DBUS.SHORT_UUID_PATTERN',
        'DBUS.CALL_TIMEOUT', 'DBUS.CONNECT_TIMEOUT', 'DBUS.PAIR_TIMEOUT', 'DBUS.WORKER_JOIN_TIMEOUT',
        'DBUS.MAINLOOP_START_DELAY', 'DBUS.INTERFACE_WAIT_TIMEOUT', 'DBUS.INTERFACE_WAIT_POLL_INTERVAL',
        'DBUS.CONNECT_PROXY_MARGIN', 'DBUS.STARTUP_PROXY_MARGIN', 'DBUS.AGENT_PROXY_TIMEOUT',
        'DBUS.AGENT_WIRE_TIMEOUT', 'DBUS.MANUAL_PAIR_PROXY_TIMEOUT', 'DBUS.MANUAL_PAIR_WIRE_TIMEOUT',
        'DBUS.ADAPTER_PROPERTY_TIMEOUT', 'DBUS.DISCOVERY_TIMEOUT', 'DBUS.POWER_OFF_TIMEOUT',
        'DBUS.ASYNC_WIRE_TIMEOUT_CAP', 'DBUS.ASYNC_WIRE_BUDGET_FRACTION',
        'DBUS.AGENT_MANAGER_IFACE', 'ASHA.PERSIST_ON_EXIT',
        'DBUS.PATH_MISS_LOG_INTERVAL', 'DBUS.CACHE_MAX_SIZE', 'DBUS.PATH_NEG_TTL',
        'DBUS.PROP_SWEEP_RETRY_SECS', 'DBUS.PROP_READ_TIMEOUT', 'DBUS.PROP_SNIPPET_CHARS',
        'DBUS.SYSFS_ADAPTER_DIR', 'DBUS.DEFAULT_ADAPTER', 'DBUS.ADDRESS_PARSE_WINDOW',
        'DBUS.PATH_LOG_DEVICE_LIMIT',
        'DBUS.TRACE', 'ENV.DBUS_TRACE_KEY', 'ENV.TRUTHY_VALUES', 'ENV.FALSY_VALUES',
        'DBUS.PAIR_PROXY_MARGIN', 'DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS',
        'BTP.GATT_METHOD', 'BTP.WRITE_SUCCESS_MARKER', 'BTP.MARKER_PREFIX', 'BTP.SERVICES_RESOLVED_UUID_HINT',
        'BT.INIT_COMMANDS', 'BT.PAIR_INIT_COMMANDS', 'BT.NORMAL_AGENT_CMD', 'BT.PAIRABLE_ON_CMD',
        'BT.INIT_POLL_INTERVAL', 'BT.POWERED_ON_MARKER', 'BT.INIT_POWERED_TIMEOUT', 'BT.SHOW_CMD',
        'BT.AGENT_OFF_CMD', 'BT.POWER_OFF_CMD', 'BT.PAIRABLE_OFF_CMD',
        'BT.DISCONNECT_CMD', 'BT.REMOVE_CMD',
        'GATT.ALLOW', 'GATT.TRIGGER_MODE', 'GATT.TRIGGER_DURATION', 'GATT.FREQUENCY_INT',
        'GATT.MAX_CONCURRENT', 'GATT.BATCH_TIMEOUT', 'GATT.BATCH_PER_CALL_TIMEOUT',
        'GATT.VOLUME_SEC_ID', 'GATT.BLUETOOTHCTL_TIMEOUT', 'GATT.FAIL_MARKERS',
        'GATT.FAIL_LOG_EXCERPT_CHARS',
        'APP.CLEAN_STATE', 'APP.PAIR_MODE', 'APP.DISABLE_ADVERTISEMENT', 'APP.RESET_ON_FAILURE',
        'APP.LOUDNESS', 'APP.PRIMARY_ONLY', 'APP.SECONDARY_ONLY', 'APP.DISCONNECT_ON_EXIT',
        'APP.ENABLE_BLUETOOTH', 'APP.MANUAL_PAIRING', 'APP.EXIT_CODE_CONFIG_ERROR',
        # PactlProtocolSettings (captured once by the combiner).
        'AUDIO.PACTL_LOAD_MODULE', 'AUDIO.PACTL_LIST_SHORT_SINKS', 'AUDIO.PACTL_LIST_SHORT_MODULES',
        'AUDIO.PACTL_GET_DEFAULT_SINK', 'AUDIO.PACTL_SET_DEFAULT_SINK', 'AUDIO.PACTL_GET_SINK_VOLUME',
        'AUDIO.PACTL_SET_SINK_VOLUME', 'AUDIO.MODULE_NULL_SINK', 'AUDIO.MODULE_LOOPBACK',
        'AUDIO.MODULE_COMBINE_SINK', 'AUDIO.PACTL_SINK_PARAM_SOURCE', 'AUDIO.PACTL_SINK_PARAM_SINK',
        'AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC', 'AUDIO.PACTL_SINK_PARAM_VOLUME',
        'AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP', 'AUDIO.PACTL_SINK_PARAM_SINK_NAME',
        'AUDIO.PACTL_SINK_PARAM_SLAVES', 'AUDIO.PACTL_SINK_PARAM_DESCRIPTION',
        'AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX', 'AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX',
        'REGEX.VOLUME_PERCENT',
        # AudioTopologySettings (captured once by the combiner).
        'AUDIO.SINK1', 'AUDIO.SINK2', 'AUDIO.COMB', 'AUDIO.TARGET1', 'AUDIO.TARGET2',
        'AUDIO.DESC1', 'AUDIO.DESC2', 'AUDIO.DESC3', 'AUDIO.CHAN1', 'AUDIO.CHAN2',
        'AUDIO.LOOPBACK_VOLUME', 'AUDIO.CHANNEL_MAP_LEFT', 'AUDIO.CHANNEL_MAP_RIGHT',
        # AudioSessionSettings switches (LAT1/LAT2 stay live).
        'AUDIO.ENABLED', 'AUDIO.SAVE_ON_APPLY', 'AUDIO.RESET_LATENCY_ON_RECONNECT',
        # Helper commands, paths, Agent1 arguments, reader tools, helper
        # codec and window text; each captured once.
        'STARTUP.RFKILL_SYSFS_DIR', 'STARTUP.SERVICE_STATUS_CMD', 'STARTUP.SERVICE_START_CMD',
        'STARTUP.RFKILL_UNBLOCK_CMD', 'CONTROLLER.RFKILL_DEVICE',
        'DBUS.AGENT_MANAGER_PATH', 'DBUS.AGENT_PATH', 'DBUS.AGENT_CAPABILITY', 'DBUS.AGENT_IFACE',
        'DBUS.DEVICE_PATH_FMT', 'DBUS.PROP_TOOL_ORDER', 'DBUS.PROP_BUSCTL_COMMAND',
        'DBUS.PROP_DBUS_SEND_COMMAND', 'DBUS.PROP_GDBUS_COMMAND',
        'CMD.ENCODING', 'CMD.DECODE_ERRORS',
        'GTK.RESTART_BUTTON_LABEL', 'GTK.DEVICES_NONE_TEXT', 'GTK.DEVICES_PREFIX',
        'GTK.APPLY_BUTTON_LABEL', 'GTK.RESET_BUTTON_LABEL', 'GTK.RESET_BUTTON_TOOLTIP',
        'GTK.LATENCY_HEADING', 'GTK.GATT_VOLUME_HEADING', 'GTK.GATT_TRIGGER_LABEL',
        'GTK.GATT_INVALID_PLACEHOLDER', 'GTK.GATT_VOLUME_TOOLTIP', 'GTK.GATT_MIXED_PLACEHOLDER',
        'GTK.GATT_UNREADABLE_PLACEHOLDER', 'GTK.GATT_APPLIED_TOOLTIP_HEADER',
        # Remaining literal texts, D-Bus error classification,
        # GNOME rfkill names, helper vocabulary, lock guard and JSON codecs.
        'GTK.GATT_READY_TEXT', 'GTK.GATT_BUSY_TEXT', 'GTK.GATT_SETTINGS_ERROR_PREFIX',
        'GTK.GATT_DISABLED_TEXT', 'GTK.GATT_NO_DEVICES_TEXT', 'GTK.GATT_UNAVAILABLE_TEXT',
        'GTK.GATT_ENTRY_INVALID_TEXT', 'GTK.GATT_EMPTY_ENTRY_STATUS', 'GTK.GATT_INVALID_ENTRY_STATUS',
        'GTK.GATT_QUEUED_TEMPLATE', 'GTK.GATT_INVALID_VOLUME_STATUS', 'GTK.GATT_DISABLED_STATUS',
        'GTK.GATT_NO_DEVICES_STATUS', 'GTK.GATT_BUSY_STATUS', 'GTK.GATT_SUPERSEDED_STATUS',
        'GTK.GATT_DISCONNECTED_STATUS', 'GTK.GATT_UNCONFIRMED_STOP_STATUS', 'GTK.GATT_COMPLETED_TEMPLATE',
        'GTK.GATT_BOOKKEEPING_ERROR_PREFIX', 'GTK.GATT_NOT_ATTEMPTED_PREFIX', 'GTK.GATT_UNCONFIRMED_PREFIX',
        'DBUS.MANUAL_PAIR_RETRYABLE_ERRORS', 'DBUS.MANUAL_PAIR_ABORT_ERROR', 'DBUS.MANUAL_PAIR_ABORT_DETAIL',
        'DBUS.MANUAL_PAIR_REJECTED_ERRORS', 'DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS', 'DBUS.DISCOVERY_IN_PROGRESS_ERRORS',
        'DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL', 'DBUS.PAIR_UNKNOWN_STATE_POLICY',
        'DBUS.MISSING_OBJECT_ERROR_MARKERS',
        'DBUS.STALE_OBJECT_ERROR_MARKERS', 'DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES', 'DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES',
        'DBUS.PAIR_TIMEOUT_ERROR_MARKERS', 'DBUS.AGENT_CANCEL_ERROR', 'CONTROLLER.GNOME_RFKILL_SERVICE',
        'CONTROLLER.GNOME_RFKILL_PATH', 'CONTROLLER.GNOME_RFKILL_IFACE', 'CONTROLLER.GNOME_AIRPLANE_PROPERTY',
        'CONTROLLER.GNOME_PROPERTIES_IFACE', 'STARTUP.HELPER_LOCALE', 'STARTUP.PERMISSION_ERROR_MARKERS',
        'STARTUP.SERVICE_ACTIVE_STATES', 'STARTUP.SERVICE_TRANSITION_STATES', 'STARTUP.SERVICE_STARTABLE_STATES',
        'STARTUP.SERVICE_STARTABLE_EXIT_CODES', 'LOCK.OWNER_CMDLINE_MARKERS', 'LOCK.OWNER_CMDLINE_SUFFIXES',
        'LOCK.STATE_ENCODING', 'APP.CONFIG_ENCODING', 'PARSER.RAW_MIRROR_DECODE_ERRORS',
    })

    BACKEND_RESTART_KEYS = frozenset({
        "ASHA.STARTUP_DELAY", "ASHA.STARTUP_READY_MARKER",
        "ASHA.STARTUP_READY_TIMEOUT", "ASHA.TERMINATE_GRACE",
        "ASHA.TERMINATE_POLL", "ASHA.SELECT_TIMEOUT",
        "ASHA.READ_BUF_SIZE", "ASHA.ARGS", "ASHA.EXTRA_ARGS",
        "ASHA.TERMINATE_SIGNAL", "ASHA.FORCE_KILL_SIGNAL",
        "ASHA.KILL_SETTLE_DELAY", "ASHA.CRITICAL_RESTART",
        "ASHA.RESTART_ON_CRITICAL", "ASHA.TIMEOUT_TEARDOWN",
        "ASHA.AUTO_BUILD", "ASHA.AUTO_SETCAP", "ASHA.CMAKE_ARGS",
        "ASHA.MAKE_ARGS", "ASHA.SETCAP_CMD", "ASHA.WRAPPER_CMD",
        "ASHA.USE_PTY", "ASHA.USE_PROCESS_GROUP", "ASHA.CLOSE_FDS",
        "ASHA.KILL_EXISTING_DEADLINE", "ASHA.KILL_POLL_INTERVAL",
        "ASHA.KILL_RETRY_COUNT",
        "ASHA_BUILD.EXECUTABLE_NAME", "ASHA_BUILD.BUILD_SUBDIR",
        "APP.CLONE_DIR", "APP.REPO_URL", "APP.EXPECTED_COMMIT",
        "APP.VERIFY_COMMIT",
        "CLEANUP.SIGNAL", "CLEANUP.PROC_NAME",
    })

    BT_BACKEND_RESTART_KEYS = frozenset({
        "BT.USE_DBUS", "BT.INIT_COMMANDS", "BT.PAIR_INIT_COMMANDS",
        "BT.NORMAL_AGENT_CMD", "BT.PAIRABLE_ON_CMD",
        "BT.INIT_POLL_INTERVAL", "BT.POWERED_ON_MARKER",
        "BT.INIT_POWERED_TIMEOUT", "BT.DISABLE_DISCOVERABLE_MODE",
        "BT.AGENT_OFF_CMD", "BT.POWER_OFF_CMD", "BT.PAIRABLE_OFF_CMD",
        "BT.REMOVE_CMD", "BT.DISCONNECT_CMD",
        "BT.VERIFY_CONNECTED_CMD", "BT.CONNECTED_MARKER",
        "BT.CONNECTED_NOT_MARKER",
        "BTP.MAX_WORKERS", "BTP.GATT_TIMEOUT", "BTP.SELECT_TIMEOUT",
        "BTP.WRITE_DELAY", "BTP.CONNECT_MARKER",
        "BTP.ALREADY_CONNECTED_MARKER", "BTP.GATT_SELECT_TIMEOUT",
        "BTP.GATT_WRITE_TIMEOUT", "BTP.WRITE_SUCCESS_MARKER",
        "BTP.BLUETOOTHCTL_CMD", "BTP.ECHO_TIMEOUT",
        "BTP.MARKER_PREFIX", "BTP.GATT_METHOD", "BTP.CIRCUIT_THRESHOLD",
        "GATT.ALLOW", "GATT.TRIGGER_MODE", "GATT.TRIGGER_DURATION",
        "GATT.FREQUENCY_INT", "GATT.BATCH_PER_CALL_TIMEOUT",
        "GATT.BATCH_TIMEOUT", "GATT.MAX_CONCURRENT",
        "GATT.VOLUME_ID", "GATT.VOLUME_VALUE",
        "GATT.VOLUME_SEC_ID", "GATT.VOLUME_SEC_VALUE",
        "GATT.PER_DEVICE_VOLUME",
        "SCAN.DBUS_POLL_INTERVAL", "SCAN.COMMAND", "SCAN.RESTART_DELAY",
        "SCAN.ON_CMD",
        "MONITOR.ACTIVE_SLEEP", "MONITOR.IDLE_SLEEP",
        "MONITOR.CHECK_TTL", "MONITOR.JOIN_TIMEOUT",
        "DBUS.SERVICE_NAME", "DBUS.ADAPTER_PATH",
        "DBUS.AD_MANAGER_IFACE", "DBUS.AD_PATH_BASE",
        "DBUS.AD_IFACE", "DBUS.CALL_TIMEOUT",
        "BT.ADAPTER_PATH", "BT.AD_MANAGER_IFACE", "BT.AD_TYPE",
        "BT.AD_LOCAL_NAME", "BT.AD_INCLUDES", "BT.AD_PATH_BASE",
    })

    # Namespace membership is not evidence of a live consumer.
    LIVE_PREFIXES = ()
    BACKEND_PREFIXES = ("ASHA.", "ASHA_BUILD.", "CLEANUP.",
                        "PP.", "PROCESS.")
    BT_BACKEND_PREFIXES = ("BT.", "BTP.", "GATT.", "SCAN.",
                           "MONITOR.", "DBUS.")

    def __init__(self, event_bus, logger,
                 runtime: RuntimeState,
                 audio_combiner=None, asha_monitor=None):
        self.event_bus = event_bus
        self.logger = logger
        self.runtime = runtime
        self.audio_combiner = audio_combiner
        self.asha_monitor = asha_monitor
        self._live_appliers: dict[str, Callable] = {}
        self._registered_keys = self._cached_registered_keys()

    @staticmethod
    def _cached_registered_keys():
        # Class-level cache of the registered-key catalog, used for the
        # fallback membership check in classify().
        cached = getattr(ConfigChangeHandler, "_registered_keys_cache", None)
        if cached is None:
            from .catalog import configuration_options
            cached = frozenset(option.key for option in configuration_options())
            ConfigChangeHandler._registered_keys_cache = cached
        return cached

    def register_live_applier(self, key: str, applier: Callable):
        """Register ``applier(value)`` to apply ``key`` without a restart.

        Result contract (_apply_live): a return value of exactly ``False``
        means "not applied"; anything else -- including ``None`` -- counts
        as applied.  An exception is logged and counts as not applied.
        AUDIO.LAT1/AUDIO.LAT2 are handled before the appliers, so an
        applier registered for them is never called.
        """
        from .keymap import registered_id
        self._live_appliers[registered_id(key)] = applier

    def classify(self, key: str) -> str:
        from .keymap import change_class, registered_id
        key = registered_id(key)   # either spelling of a setting is classified identically
        # Registered settings carry a PINNED class recorded from their behavior before the canonical
        # hierarchy existed (hierarchy.PINNED_CHANGE_CLASS); it is deliberately not derived from the
        # canonical prefix. A runtime-registered live applier still overrides it, as before.
        pinned = change_class(key)
        if pinned is not None and key not in getattr(self, '_live_appliers', ()):
            return pinned
        if key in self.CONSTRUCTION_KEYS or key.startswith(self.CONSTRUCTION_PREFIXES):
            return "session_restart"
        if key in self.LIVE_KEYS or key in self._live_appliers:
            return "live"
        if (key in self.BACKEND_RESTART_KEYS or
                key in self.BT_BACKEND_RESTART_KEYS):
            return "backend_restart"
        for prefix in self.LIVE_PREFIXES:
            if key.startswith(prefix):
                return "live"
        for prefix in self.BACKEND_PREFIXES:
            if key.startswith(prefix):
                return "backend_restart"
        for prefix in self.BT_BACKEND_PREFIXES:
            if key.startswith(prefix):
                return "backend_restart"
        if key.startswith("AUDIO.") and key not in ("AUDIO.LAT1",
                                                      "AUDIO.LAT2"):
            return "backend_restart"
        if key.startswith("APP."):
            return "session_restart"
        # Registered non-live settings otherwise require a fresh session.
        if key in self._registered_keys:
            return "session_restart"
        return "backend_restart"

    def handle_change(self, key: str, old_value, new_value,
                      source: str = "unknown"):
        classification = self.classify(key)
        if classification == "live":
            try:
                applied = self._apply_live(key, new_value)
            except Exception as exc:
                applied = False
                if self.logger:
                    self.logger.error("Live applier for %s failed: %s", key, exc, exc_info=True)
            self.event_bus.publish(ConfigChanged(
                key=key, old_value=old_value, new_value=new_value,
                source=source, applied_live=applied,
                restart_backend=False))
            if self.logger:
                self.logger.config(
                    "Config %s " + ("changed live" if applied else "not applied live; restart required") + ": %s -> %s",
                    key, old_value, new_value)
            return applied
        if classification == "backend_restart":
            self.event_bus.publish(ConfigChanged(
                key=key, old_value=old_value, new_value=new_value,
                source=source, applied_live=False,
                restart_backend=True))
            self.event_bus.publish(BackendRestartRequired(
                reason=f"{key} requires backend restart"))
            if self.logger:
                self.logger.config(
                    "Config %s backend restart requested (application not confirmed; cached settings may require session restart): %s -> %s",
                    key, old_value, new_value)
            return True
        self.event_bus.publish(ConfigChanged(
            key=key, old_value=old_value, new_value=new_value,
            source=source, applied_live=False, restart_backend=False))
        if self.logger:
            self.logger.config(
                "Config %s not applied live; session restart required: %s -> %s",
                key, old_value, new_value)
        return False

    def _apply_latency_pair(self, lat1, lat2):
        audio = self.audio_combiner
        if audio is None or getattr(audio, 'supports_live_latencies', None) is False:
            return False
        # A latency consumer must own authoritative publication and recovery.
        # Unmarked setters have no such contract; never prepublish for them.
        if getattr(audio, 'manages_runtime_latencies', None) is not True:
            return False
        return audio.set_latencies(lat1, lat2, source="manual") is not False

    def handle_latency_pair(self, lat1, lat2, source="gtk"):
        """Apply the two latency controls together, not two partial edits.

        True means the latency consumer accepted the complete pair. It is not
        confirmation that optional persistence succeeded or of physical output.
        """
        previous = self.runtime.get_latencies()
        try:
            applied = self._apply_latency_pair(lat1, lat2)
        except Exception as exc:
            applied = False
            if self.logger:
                self.logger.error("Latency pair application failed: %s", exc, exc_info=True)
        for key, old, new in zip(('AUDIO.LAT1', 'AUDIO.LAT2'), previous, (lat1, lat2)):
            self.event_bus.publish(ConfigChanged(
                key=key, old_value=old, new_value=new, source=source,
                applied_live=applied, restart_backend=False))
        if self.logger:
            self.logger.config("Latency pair %s: %s -> %s",
                               "applied live" if applied else "not applied",
                               previous, (lat1, lat2))
        return applied

    def _apply_live(self, key: str, value) -> bool:
        from .keymap import registered_id
        key = registered_id(key)
        if key in ("AUDIO.LAT1", "AUDIO.LAT2"):
            lat1, lat2 = self.runtime.get_latencies()
            return self._apply_latency_pair(value if key == 'AUDIO.LAT1' else lat1,
                                            value if key == 'AUDIO.LAT2' else lat2)
        if key in self._live_appliers:
            try:
                return self._live_appliers[key](value) is not False
            except Exception as e:
                if self.logger:
                    self.logger.error(
                        "Live applier for %s failed: %s", key, e, exc_info=True)
                return False
        return False

