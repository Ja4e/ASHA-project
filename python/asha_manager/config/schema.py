CONFIG_SCHEMA: dict[str, dict] = {
    "BTP.CIRCUIT_THRESHOLD": {"type": int, "min": 1},
    "BTP.CIRCUIT_COOLDOWN": {"type": float, "min": 0, "allow_random": False},
    "CONTROLLER.OFF_ON_EXIT": {"type": bool},
    "CONTROLLER.RESTART_ENABLED": {"type": bool},
    "CONTROLLER.UNBLOCK_ON_FAILURE": {"type": bool},
    "CONTROLLER.UNBLOCK_ON_LATE_CANCEL": {"type": bool},
    "CONTROLLER.FAILURE_THRESHOLD": {"type": int, "min": 1, "max": 100000, "allow_random": False},
    "CONTROLLER.MAX_RESTARTS": {"type": int, "min": 0, "max": 100000, "allow_random": False},
    "CONTROLLER.COMMAND_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0, "allow_random": False},
    "CONTROLLER.STATE_TIMEOUT": {"type": float, "min": 0.1, "max": 120.0, "allow_random": False},
    "CONTROLLER.POLL_INTERVAL": {"type": float, "min": 0.01, "max": 2.0, "allow_random": False},
    "CONTROLLER.GDBUS_COMMAND": {"type": list},
    "CONTROLLER.BUSCTL_COMMAND": {"type": list},
    "GTK.GATT_ROW_MAX_WIDTH": {"type": int, "min": 1},
    "GTK.GATT_ONLY_TITLE": {"type": str},
    "GTK.GATT.ALLOW": {"type": bool},
    "GTK.GATT.RESOLUTION_STRATEGY": {"type": str, "choices": ["connection_scoped_cache", "fresh_per_write"]},
    "GTK.GATT.VOLUME_ID": {"type": str},
    "GTK.GATT.VOLUME_SEC_ID": {"type": str},
    "GTK.GATT.VOLUME_VALUE": {"type": str},
    "GTK.GATT.TRIGGER_MODE": {"type": str, "choices": ["fixed", "increment"]},
    "GTK.GATT.TRIGGER_DURATION": {"type": float, "min": 0, "max": 60},
    "GTK.GATT.FREQUENCY_INT": {"type": int, "min": 1, "max": 100},
    "GTK.GATT.READ_TIMEOUT": {"type": float, "min": 0.1, "max": 60},
    "GTK.GATT.WRITE_TIMEOUT": {"type": float, "min": 0.1, "max": 60},
    "DBUS.AGENT": {"type": bool},
    "DBUS.AGENT_PROCEED_ON_FAILURE": {"type": bool, "choices": [False]},
    "DBUS.POWER_CONTROL": {"type": bool},
    "DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL": {"type": bool},
    "APP.AUDIO_START_POOL_SIZE": {"type": int, "min": 1, "max": 32},
    "APP.CONNECT_ATTEMPT_TIMEOUT": {"type": float, "min": 0.1, "max": 300.0},
    "APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD": {"type": int, "min": 1, "max": 100},
    "APP.CONNECT_FAILURE_HISTORY_MAX": {"type": int, "min": 10, "max": 100000},
    "APP.CONNECT_PROC_KILL_WAIT": {"type": float, "min": 0.0, "max": 30.0},
    "APP.CONNECT_RAW_SNIPPET_CHARS": {"type": int, "min": 20, "max": 10000},
    "APP.CONNECT_WORKER_POOL_SIZE": {"type": int, "min": 1, "max": 64},
    "APP.MAX_CONCURRENT_CONNECT_ATTEMPTS": {"type": int, "min": 1, "max": 32},
    "APP.MAX_DEVICES": {"type": int, "min": 1, "max": 16},
    "APP.MAIN_LOOP_TICK": {"type": float, "min": 0.01, "max": 30.0},
    "APP.POST_CONNECT_POOL_SIZE": {"type": int, "min": 1, "max": 64},
    "APP.PRE_CONNECT_DELAY": {"type": float, "min": 0.0, "max": 60.0},
    "APP.PRE_CONNECT_POLL_INTERVAL": {"type": float, "min": 0.001, "max": 1.0},
    "APP.RETRY_DELAY": {"type": float, "min": 0.0, "max": 300.0},
    "APP.SECONDARY_MAX_CONNECTIONS": {"type": int, "min": 0, "max": 16, "cli_key": "secondary_max_connections"},
    "APP.SECONDARY_SINGLE_DEVICE_MAX": {"type": int, "min": 0, "max": 16},
    "APP.DBUS_PROBE_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0},
    "APP.EXIT_CODE_FORCED_SHUTDOWN": {"type": int, "min": 0, "max": 255},
    "APP.EXIT_CODE_STARTUP_FAILED": {"type": int, "min": 0, "max": 255},
    # Bounds set with the other AshaReaderSettings keys below (> 0 .. TIMEOUT_MAX);
    # the former 0.01..5.0 here was always overwritten.
    "ASHA.DRAIN_SELECT_CAP": {"type": float},
    "ASHA_BUILD.BUILD_LOCK_PERMS": {"type": int, "min": 0, "max": 0o777},
    "AUDIO.JOIN_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0},
    "AUDIO.LAT1": {"type": int, "min": 0, "max": 500, "cli_key": "lat1"},
    "AUDIO.LAT2": {"type": int, "min": 0, "max": 500, "cli_key": "lat2"},
    "AUDIO.MONITOR_INTERVAL": {"type": float, "min": 0.1, "max": 60.0},
    "AUDIO.SINK_POLL_INTERVAL": {"type": float, "min": 0.01, "max": 10.0},
    "AUDIO.SINK_TTL": {"type": float, "min": 0.1, "max": 60.0},
    "AUDIO.SINK_WAIT_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0},
    "BTP.GATT_METHOD": {"type": str, "choices": ["echo", "returncode"]},
    "BTP.MAX_WORKERS": {"type": int, "min": 1, "max": 32},
    "BTP.SERVICES_RESOLVED_TIMEOUT": {"type": str},
    "BTP.SERVICES_RESOLVED_UUID_HINT": {"type": str},
    # bluetoothctl command verbs (BTP.CONNECT_CMD / INFO_CMD / PAIR_CMD /
    # TRUST_CMD / DISCOVERABLE_OFF_CMD / PAIRABLE_OFF_CMD /
    # GATT_SELECT_ATTR_CMD / GATT_WRITE_CMD / ECHO_CMD / EXIT_CMD).
    "BTP.CONNECT_CMD": {"type": str},
    "BTP.INFO_CMD": {"type": str},
    "BTP.PAIR_CMD": {"type": str},
    "BTP.TRUST_CMD": {"type": str},
    "BTP.DISCOVERABLE_OFF_CMD": {"type": str},
    "BTP.PAIRABLE_OFF_CMD": {"type": str},
    "BTP.GATT_SELECT_ATTR_CMD": {"type": str},
    "BTP.GATT_WRITE_CMD": {"type": str},
    "BTP.ECHO_CMD": {"type": str},
    "BTP.EXIT_CMD": {"type": str},
    "CMD.CACHE_MAX_SIZE": {"type": int, "min": 1, "max": 100000},
    "CMD.DEFAULT_TIMEOUT": {"type": float, "min": 0.1, "max": 300.0, "cli_key": "cmd_default_timeout"},
    "DBUS.STARTUP_TIMEOUT": {"type": float, "min": 0.1, "max": 120.0},
    "DBUS.STARTUP_POLL_INTERVAL": {"type": float, "min": 0.01, "max": 2.0},
    "DBUS.CONNECT_TIMEOUT": {"type": float, "min": 0.1, "max": 300.0},
    "DBUS.CACHE_MAX_SIZE": {"type": int, "min": 1, "max": 100000},
    "DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS": {"type": int, "min": 1, "max": 10},
    "DBUS.INTERFACE_WAIT_POLL_INTERVAL": {"type": float, "min": 0.001, "max": 1.0},
    "DBUS.INTERFACE_WAIT_TIMEOUT": {"type": float, "min": 0.1, "max": 300.0},
    "DBUS.MAINLOOP_START_DELAY": {"type": float, "min": 0.0, "max": 5.0},
    "DBUS.PATH_MISS_LOG_INTERVAL": {"type": float, "min": 0.0, "max": 3600.0},
    "DBUS.PATH_NEG_TTL": {"type": float, "min": 0.0, "max": 300.0},
    "DBUS.PROP_READ_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0},
    "DBUS.PROP_SNIPPET_CHARS": {"type": int, "min": 20, "max": 10000},
    "DBUS.PROP_SWEEP_RETRY_SECS": {"type": float, "min": 0.0, "max": 300.0},
    # BlueZ / D-Bus protocol interface names.
    "DBUS.DEVICE_IFACE": {"type": str},
    "DBUS.ADAPTER_IFACE": {"type": str},
    "DBUS.GATT_SERVICE_IFACE": {"type": str},
    "DBUS.GATT_CHAR_IFACE": {"type": str},
    "DBUS.OBJECT_MANAGER_IFACE": {"type": str},
    "DBUS.PROPERTIES_IFACE": {"type": str},
    "DBUS.UUID_BASE_FMT": {"type": str},
    "DBUS.SHORT_UUID_PATTERN": {"type": str},
    "GATT.BATCH_PER_CALL_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0},
    "GATT.BATCH_TIMEOUT": {"type": float, "min": 0.1, "max": 600.0},
    "GATT.BLUETOOTHCTL_TIMEOUT": {"type": float, "min": 0.1, "max": 120.0},
    "GATT.FAIL_LOG_EXCERPT_CHARS": {"type": int, "min": 20, "max": 10000},
    "GATT.MAX_CONCURRENT": {"type": int, "min": 1, "max": 32},
    "GATT.SCRIPT_TEMPLATE": {"type": str},
    "GTK.GATT_VOLUME_ENTRY_MAX_LEN": {"type": int, "min": 1, "max": 128},
    "GTK.LATENCY_MAX": {"type": int, "min": 0, "max": 500},
    "GTK.LATENCY_MIN": {"type": int, "min": 0, "max": 500},
    "GTK.LAYOUT_SPACING": {"type": int, "min": 0, "max": 100},
    "GTK.WINDOW_READY_POLL_SLICE": {"type": float, "min": 0.005, "max": 1.0},
    "LOCK.FLUSH_THREAD_JOIN_TIMEOUT": {"type": float, "min": 0.1, "max": 60.0},
    "LOG.CMD_ERROR_PREVIEW_CHARS": {"type": int, "min": 20, "max": 10000},
    "PL.COOLDOWN": {"type": float, "min": 0.0, "max": 300.0, "cli_key": "pl_cooldown"},
    "PL.SUSTAINED_LOSS_SECONDS": {"type": float, "min": 0.0, "max": 86400.0, "cli_key": "pl_sustained_loss_seconds"},
    "PL.MAX_LATENCY": {"type": int, "min": 0, "max": 500},
    "PL.STEP": {"type": int, "min": 1, "max": 500},
    "PL.THRESHOLD": {"type": int, "min": 1, "max": 100},
    # Input-validation regexes (REGEX.GATT_UUID_* / GATT_VALUE).
    "REGEX.GATT_UUID_SHORT_PATTERN": {"type": str},
    "REGEX.GATT_UUID_LONG_PATTERN": {"type": str},
    "REGEX.GATT_VALUE_PATTERN": {"type": str},
    "PP.DRAIN_TIMEOUT": {"type": float, "min": 0.01, "max": 10.0, "cli_key": "pp_drain_timeout"},
    "PP.READ_TIMEOUT": {"type": float, "min": 0.01, "max": 10.0, "cli_key": "pp_read_timeout"},
    "PP.SELECT_TIMEOUT": {"type": float, "min": 0.01, "max": 10.0, "cli_key": "pp_select_timeout"},
    "PP.SEND_SLEEP": {"type": float, "min": 0.0, "max": 10.0, "cli_key": "pp_send_sleep"},
    "PP.TERMINATE_WAIT": {"type": float, "min": 0.0, "max": 30.0, "cli_key": "pp_terminate_wait"},
    "SCAN.POLL_INTERVAL": {"type": float, "min": 0.1, "max": 300.0},
}

# Operational budgets, not extra retries or sleeps. Existing timing defaults
# are unchanged; reject non-finite values before starting any workers.
for _key in (
    'STARTUP.COMMAND_TIMEOUT', 'STARTUP.PROPERTY_CALL_TIMEOUT',
    'DBUS.AGENT_PROXY_TIMEOUT', 'DBUS.AGENT_WIRE_TIMEOUT',
    'DBUS.MANUAL_PAIR_PROXY_TIMEOUT', 'DBUS.MANUAL_PAIR_WIRE_TIMEOUT',
    'DBUS.ADAPTER_PROPERTY_TIMEOUT', 'DBUS.DISCOVERY_TIMEOUT',
    'DBUS.POWER_OFF_TIMEOUT', 'DBUS.ADVERTISEMENT_TIMEOUT',
    'DBUS.ASYNC_WIRE_TIMEOUT_CAP', 'BT_CACHE.FETCH_WAIT_TIMEOUT',
    'BT.AD_INTERFACE_WAIT_TIMEOUT', 'MANUAL_PAIR.LOCK_POLL_INTERVAL',
    'APP.TRACE_STALE_AFTER',
):
    CONFIG_SCHEMA[_key] = {'type': float, 'min': 0.001, 'allow_random': False}
for _key in ('DBUS.CONNECT_PROXY_MARGIN', 'DBUS.STARTUP_PROXY_MARGIN',
             'MANUAL_PAIR.INITIAL_DELAY'):
    CONFIG_SCHEMA[_key] = {'type': float, 'min': 0.0, 'allow_random': False}
CONFIG_SCHEMA['DBUS.ASYNC_WIRE_BUDGET_FRACTION'] = {'type': float, 'min': 0.01, 'max': 1.0, 'allow_random': False}


CONFIG_SCHEMA['DBUS.ADDRESS_PARSE_WINDOW'] = {'type': int, 'min': 17}
CONFIG_SCHEMA['DBUS.PATH_LOG_DEVICE_LIMIT'] = {'type': int, 'min': 0}
CONFIG_SCHEMA['APP.AUDIO_START_MIN_PRIMARY'] = {'type': int, 'min': 0}
CONFIG_SCHEMA['APP.AUDIO_START_MIN_SECONDARY'] = {'type': int, 'min': 0}

# Baseline type validation for every catalog entry; specific safety bounds
# above take precedence. catalog.py is the shared catalog, not a second set
# of literal defaults in the CLI/schema.
from .catalog import configuration_options
for _option in configuration_options():
    CONFIG_SCHEMA.setdefault(_option.key, {'type': type(_option.default)})

# Only these consumers parse ConfigValue. Inspect endpoints/choices, not a
# random sample, so validation cannot intermittently accept an invalid range.
_WRAPPER_KEYS = {
    'APP.CONNECT_ATTEMPT_TIMEOUT', 'APP.PRE_CONNECT_DELAY', 'APP.RETRY_DELAY',
    'AUDIO.JOIN_TIMEOUT', 'AUDIO.MONITOR_INTERVAL', 'AUDIO.SINK_POLL_INTERVAL',
    'AUDIO.SINK_TTL', 'AUDIO.SINK_WAIT_TIMEOUT', 'CMD.DEFAULT_TIMEOUT',
    'GATT.BATCH_PER_CALL_TIMEOUT', 'PL.COOLDOWN', 'PP.DRAIN_TIMEOUT',
    'PP.READ_TIMEOUT', 'PP.SELECT_TIMEOUT', 'PP.SEND_SLEEP', 'PP.TERMINATE_WAIT',
    'LOCK.FLUSH_DELAY', 'BTP.GATT_TIMEOUT', 'BTP.GATT_SELECT_TIMEOUT', 'BTP.SELECT_TIMEOUT',
    'BTP.GATT_WRITE_TIMEOUT', 'BTP.ECHO_TIMEOUT', 'BTP.WRITE_DELAY',
    'BTP.SERVICES_RESOLVED_TIMEOUT',
}
# Retain the registered wrapper forms of reserved/internal knobs; do not
# manufacture consumers or reject their existing defaults.
_RESERVED_WRAPPERS = {'APP.MAX_TIMEOUT'}
for _key in _WRAPPER_KEYS | _RESERVED_WRAPPERS:
    CONFIG_SCHEMA[_key].update(allow_random=True, numeric_value=True)
    CONFIG_SCHEMA[_key].setdefault('min', 0.0)
CONFIG_SCHEMA['BTP.SERVICES_RESOLVED_TIMEOUT']['allow_empty'] = True
for _key in CONFIG_SCHEMA:
    if _key.startswith('REGEX.') or _key == 'DBUS.SHORT_UUID_PATTERN':
        CONFIG_SCHEMA[_key]['regex'] = True
CONFIG_SCHEMA['PL.AFFECT_SINK']['choices'] = ['asha', 'bt', 'both']
CONFIG_SCHEMA['PL.DETECTION_MODE']['choices'] = ['simple', 'drift_spike']
CONFIG_SCHEMA['DELAY.APPLY_TO']['choices'] = ['all', 'primary', 'secondary']
CONFIG_SCHEMA['DBUS.PAIR_UNKNOWN_STATE_POLICY']['choices'] = ['fail_closed', 'fail_open']
for _key in ('APP.SAVE_CONFIG_COOLDOWN', 'DELAY.CONNECTION_SECONDS'):
    CONFIG_SCHEMA[_key].update(type=float, min=0, allow_random=False)

for _key in ('BT.INIT_COMMANDS', 'BT.PAIR_INIT_COMMANDS'):
    CONFIG_SCHEMA[_key]['command_matrix'] = True

CONFIG_SCHEMA['BTP.SERVICES_RESOLVED_TIMEOUT']['requires_string'] = True

CONFIG_SCHEMA['PL.HISTORY_SIZE'].update(type=int, min=0)

# Consumer-specific domains from the forensic review (not blanket restrictions).
CONFIG_SCHEMA['REGEX.DEVICE_PATTERN']['min_groups'] = 3
CONFIG_SCHEMA['REGEX.NEW_PATTERN']['min_groups'] = 3
CONFIG_SCHEMA['REGEX.CHG_PATTERN'].update(min_groups=3, empty_uses_default=True)
CONFIG_SCHEMA['REGEX.NEW_PATTERN']['empty_uses_default'] = True  # scanner reads groups 1 and 3
# os.read's count is a platform Py_ssize_t, not an arbitrary-size integer.
import sys
CONFIG_SCHEMA['ASHA.READ_BUF_SIZE'].update(type=int, min=1, max=sys.maxsize)
CONFIG_SCHEMA['GTK.LATENCY_STEP'].update(type=int, min=1)
for _key in ('ENV.TRUTHY_VALUES', 'ENV.FALSY_VALUES'):
    CONFIG_SCHEMA[_key]['trace_tokens'] = True


for _key in ('ASHA_BUILD.CLONE_TIMEOUT', 'ASHA_BUILD.REVISION_TIMEOUT',
             'ASHA_BUILD.CONFIGURE_TIMEOUT', 'ASHA_BUILD.BUILD_TIMEOUT',
             'LOCK.CLEANUP_COMMAND_TIMEOUT', 'ASHA_BUILD.LOCK_TIMEOUT',
             'ASHA_BUILD.LOCK_POLL_INTERVAL'):
    CONFIG_SCHEMA[_key] = {'type': float, 'min': .001, 'allow_random': False}
for _key in ('ASHA_BUILD.GIT_CMD', 'ASHA_BUILD.GIT_REV_PARSE_CMD',
             'ASHA_BUILD.CMAKE_CMD', 'ASHA_BUILD.MAKE_CMD', 'AUDIO.PACTL_UNLOAD_MODULE'):
    CONFIG_SCHEMA[_key]['nonempty_command'] = True

CONFIG_SCHEMA['AUDIO.PACTL_CMD']['nonempty_executable'] = True
for _key in ('ASHA.CMAKE_ARGS', 'ASHA.MAKE_ARGS'):
    CONFIG_SCHEMA[_key]['argv'] = True

CONFIG_SCHEMA['ENV.PREFIX'].update(type=str, allow_random=False, environment_prefix=True)

CONFIG_SCHEMA['BT.AD_TYPE']['choices'] = ['peripheral', 'broadcast']
CONFIG_SCHEMA['BT.AD_THREAD_JOIN_TIMEOUT'].update(type=float, min=0, allow_random=False)


# Text/framing validation is shared with the actual persistent transport profile.
from .settings import PersistentProcessSettings
for _name, (_minimum, _maximum) in PersistentProcessSettings.TIMING_DOMAINS.items():
    CONFIG_SCHEMA['PP.' + _name.upper()].update(type=float, min=_minimum, max=_maximum,
        allow_random=_name in PersistentProcessSettings.WRAPPERS)
for _name, _minimum in (('BUF_SIZE', -1), ('READ_BUF_SIZE', 1), ('MAX_LINES', 0), ('DRAIN_MAX_LINES', 0)):
    CONFIG_SCHEMA['PP.' + _name].update(type=int, min=_minimum, max=sys.maxsize)
CONFIG_SCHEMA['PP.DECODE_ERRORS']['choices'] = ['replace', 'ignore', 'strict']
for _key in ('PP.RESPONSE_DELIMITER', 'PP.COMMAND_TERMINATOR'):
    CONFIG_SCHEMA[_key]['choices'] = ['\n', '\r\n']

CONFIG_SCHEMA['CMD.DEFAULT_TTL'].update(min=0.0, allow_random=False)

CONFIG_SCHEMA['APP.PARSER_MAX_BUF_SIZE'].update(min=1, max=sys.maxsize)
for _key in ('REGEX.RING_PATTERN', 'REGEX.REMOVE_PATTERN'):
    CONFIG_SCHEMA[_key].update(min_groups=1, empty_uses_default=True)
CONFIG_SCHEMA['PARSER.DECODE_ERRORS']['choices'] = ['ignore', 'replace', 'strict', 'backslashreplace', 'surrogateescape', 'surrogatepass']
# Accepted service-status exit codes are integers 0..255.
CONFIG_SCHEMA['STARTUP.SERVICE_STARTABLE_EXIT_CODES']['int_items'] = (0, 255)
# The raw DEBUG mirror never uses 'strict' (AshaParserSettings).
CONFIG_SCHEMA['PARSER.RAW_MIRROR_DECODE_ERRORS']['choices'] = ['ignore', 'replace', 'backslashreplace', 'surrogateescape']

import threading

# Distinct process-manager cleanup budgets; zero means an immediate/nonblocking phase.
for _key in ('ASHA.KILL_SETTLE_DELAY', 'ASHA.KILL_EXISTING_DEADLINE', 'ASHA.TERMINATE_WAIT_TIMEOUT',
             'ASHA.POST_SIGKILL_WAIT_TIMEOUT', 'ASHA.SHUTDOWN_GRACE_TIMEOUT'):
    CONFIG_SCHEMA[_key].update(min=0, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['ASHA.KILL_POLL_INTERVAL'].update(min=0, exclusive_min=True, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['ASHA.KILL_RETRY_COUNT'].update(min=0, max=sys.maxsize)
# Stale lock-owner creation-time tolerance: finite (validator) and nonnegative.
CONFIG_SCHEMA['LOCK.PID_REUSE_THRESHOLD'].update(min=0)

for _key in ('MONITOR.ACTIVE_SLEEP', 'MONITOR.IDLE_SLEEP'):
    CONFIG_SCHEMA[_key].update(min=0, exclusive_min=True, max=threading.TIMEOUT_MAX)
for _key in ('MONITOR.CHECK_TTL', 'MONITOR.JOIN_TIMEOUT'):
    CONFIG_SCHEMA[_key].update(min=0, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['MONITOR.LOSS_CONFIRMATION_CHECKS'].update(min=1, max=sys.maxsize)

CONFIG_SCHEMA['APP.HEALTH_CHECK_INTERVAL'].update(min=-threading.TIMEOUT_MAX, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['APP.HEALTH_JOIN_TIMEOUT'].update(min=0, max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['APP.ASYNC_LOOP_JOIN_TIMEOUT'].update(min=0, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['APP.ASYNC_EXECUTOR_JOIN_TIMEOUT'].update(min=0, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT'].update(min=0, max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['PL.HISTORY_SIZE'].update(min=0, max=sys.maxsize)
CONFIG_SCHEMA['PL.SPIKE_COUNT'].update(min=0, max=3)
CONFIG_SCHEMA['PL.RECONNECT_LOSS_COUNT'].update(min=1, max=sys.maxsize)
for _key in ('PL.DRIFT_LIMIT', 'PL.SPIKE_THRESHOLD'):
    CONFIG_SCHEMA[_key].update(type=float, min=0)

CONFIG_SCHEMA['DELAY.CONNECTION_SECONDS']['env_key_setting'] = 'ENV.DELAY_SECONDS_KEY'

for _key in ('SCAN.RESTART_DELAY', 'APP.PROCESSED_TTL', 'APP.SCAN_THREAD_JOIN_TIMEOUT',
             'APP.SCANNER_PROC_WAIT_TIMEOUT'):
    CONFIG_SCHEMA[_key].update(min=0, max=threading.TIMEOUT_MAX)
for _key in ('SCAN.DBUS_POLL_INTERVAL', 'APP.SCANNER_SELECT_TIMEOUT'):
    CONFIG_SCHEMA[_key].update(min=0, exclusive_min=True, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['APP.SCANNER_READ_BUF_SIZE'].update(min=1, max=sys.maxsize)
CONFIG_SCHEMA['APP.SCANNER_MAX_PROCESSED_SIZE'].update(min=0, max=sys.maxsize)

CONFIG_SCHEMA['SCAN.MAX_LINE_CHARS'].update(min=0, max=sys.maxsize)
CONFIG_SCHEMA['SCAN.DECODE_ERRORS']['choices'] = ['ignore', 'replace', 'strict', 'backslashreplace', 'surrogateescape', 'surrogatepass']

for _key in ('RECONN.SECONDARY_MAX_ATTEMPTS', 'RECONN.SECONDARY_RETRY_ATTEMPTS'):
    CONFIG_SCHEMA[_key].update(min=0, max=sys.maxsize)
for _key in ('RECONN.SECONDARY_INITIAL_DELAY', 'RECONN.SECONDARY_MAX_DELAY'):
    CONFIG_SCHEMA[_key].update(min=0, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['RECONN.SECONDARY_BACKOFF_MULTIPLIER'].update(min=0, max=sys.float_info.max)

# One domain definition shared by preflight and direct housekeeping snapshots.
from .settings import BluetoothctlHousekeepingSettings
for _name, (_low, _high) in BluetoothctlHousekeepingSettings.TIMING_DOMAINS.items():
    CONFIG_SCHEMA[BluetoothctlHousekeepingSettings.CONFIG_KEYS[_name]].update(
        type=float, min=_low, max=_high, allow_random=False)

from .settings import BluetoothctlTransactionTiming
for _key in BluetoothctlTransactionTiming.CONFIG_KEYS.values():
    CONFIG_SCHEMA[_key].update(min=0, max=threading.TIMEOUT_MAX)

# The compatibility spelling shares the exact effective-value domain.
CONFIG_SCHEMA['BTP.SELECT_TIMEOUT'] = dict(CONFIG_SCHEMA['BTP.GATT_SELECT_TIMEOUT'])

CONFIG_SCHEMA['PROCESS.SCAN_WAIT_TIMEOUT'] = dict(CONFIG_SCHEMA['APP.SCANNER_PROC_WAIT_TIMEOUT'])

CONFIG_SCHEMA['PROCESS.FORCE_KILL_TIMEOUT'] = dict(CONFIG_SCHEMA['ASHA.POST_SIGKILL_WAIT_TIMEOUT'])

CONFIG_SCHEMA['APP.EXIT_CODE_NO_DEVICES'].update(type=int, min=0, max=255)

# No separation operation is defined; explicit rejection was chosen over a no-op.
CONFIG_SCHEMA['APP.SEPARATE_BOOLEAN'].update(type=bool, choices=[False])

for _key in ('APP.EXIT_CODE_LOCK_FAILED', 'APP.EXIT_CODE_SUCCESS', 'APP.EXIT_CODE_STARTUP_FAILED', 'APP.EXIT_CODE_FORCED_SHUTDOWN'):
    CONFIG_SCHEMA[_key].update(type=int, min=0, max=255)
CONFIG_SCHEMA['APP.SHUTDOWN_WATCHDOG_TIMEOUT'].update(type=float, max=threading.TIMEOUT_MAX)

from .settings import AshaReaderSettings
for _field, (_key, _hint) in AshaReaderSettings.CONFIG_KEYS.items():
    CONFIG_SCHEMA[_key].update(type=_hint, min=1 if _hint is int else 0,
                              max=sys.maxsize if _hint is int else threading.TIMEOUT_MAX)
    if _field in ('select_timeout', 'drain_select_cap'):
        CONFIG_SCHEMA[_key]['exclusive_min'] = True

# Existing audio wrappers above validate every endpoint without sampling.
CONFIG_SCHEMA['AUDIO.ZOMBIE_CLEANUP_INTERVAL'].update(type=float, min=0, max=threading.TIMEOUT_MAX, allow_random=False)
CONFIG_SCHEMA['AUDIO.DEFAULT_SINK_TTL'].update(type=int, min=0, max=int(threading.TIMEOUT_MAX), allow_random=False)

CONFIG_SCHEMA['LOCK.FLUSH_DELAY'].update(max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['APP.SAVE_CONFIG_COOLDOWN'].update(max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['RECONN.TOTAL_TIMEOUT'].update(type=float, min=0, exclusive_min=True, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['RECONN.ASYNC_TIMEOUT_BUFFER'].update(type=float, min=0, max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['APP.RECONNECT_POOL_MAX_WORKERS'].update(type=int, min=1, max=sys.maxsize)
CONFIG_SCHEMA['APP.CONNECT_SEMAPHORE_TIMEOUT'].update(type=float, min=0, max=threading.TIMEOUT_MAX)

from .settings import GtkSettings
for _field, (_low, _high) in GtkSettings.LAYOUT_DOMAINS.items():
    CONFIG_SCHEMA['GTK.' + _field.upper()].update(type=int, min=_low, max=_high)

for _field in GtkSettings.TIMING_FIELDS:
    _rule = CONFIG_SCHEMA['GTK.' + _field.upper()]
    _rule.setdefault('min', 0)
    _rule.setdefault('max', threading.TIMEOUT_MAX)
    if _field in GtkSettings.POSITIVE_TIMINGS and _rule['min'] == 0:
        _rule['exclusive_min'] = True

for _key in ('APP.AUDIO_START_MIN_PRIMARY', 'APP.AUDIO_START_MIN_SECONDARY'):
    CONFIG_SCHEMA[_key].update(type=int, min=0, max=sys.maxsize)

CONFIG_SCHEMA['APP.CONNECT_FAILURE_COOLDOWN'].update(type=float, max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['APP.CONNECT_ASYNC_TIMEOUT_BUFFER'].update(type=float, min=0.0, max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['APP.CONNECT_MAX_RETRIES'].update(type=int, min=-sys.maxsize - 1, max=sys.maxsize)

CONFIG_SCHEMA['APP.SETCAP_TIMEOUT'].update(type=float, min=0.0, max=threading.TIMEOUT_MAX)

CONFIG_SCHEMA['APP.TIMEOUT_QS'].update(type=float)

for _key in ('ASHA.STARTUP_DELAY', 'ASHA.SELECT_TIMEOUT'):
    CONFIG_SCHEMA[_key].update(type=float, min=0.0, max=threading.TIMEOUT_MAX)

# Lock modes are permission bits; LockLocationSettings/LockFileModeSettings add
# the owner-bit requirements the lock code relies on.
for _key in ('LOCK.FALLBACK_PERMS', 'LOCK.DIR_PERMS'):
    CONFIG_SCHEMA[_key].update(type=int, min=0, max=0o777)

# Known-device cache lifetimes (0 disables reuse) and the single-flight wait,
# which Condition.wait bounds by threading.TIMEOUT_MAX.
for _key in ('BT_CACHE.TTL', 'BT_CACHE.NEGATIVE_TTL'):
    CONFIG_SCHEMA[_key].update(type=float, min=0.0, allow_random=False)
CONFIG_SCHEMA['BT_CACHE.FETCH_WAIT_TIMEOUT']['max'] = threading.TIMEOUT_MAX

# Native D-Bus budgets: waits in this process are bounded by threading.TIMEOUT_MAX;
# reply deadlines by dbus-python's INT_MAX-millisecond limit.
from .settings import DBUS_REPLY_TIMEOUT_MAX
CONFIG_SCHEMA['DBUS.CALL_TIMEOUT'].update(min=0.1, max=threading.TIMEOUT_MAX, allow_random=False)
CONFIG_SCHEMA['DBUS.PAIR_TIMEOUT'].update(min=0.001, max=DBUS_REPLY_TIMEOUT_MAX, allow_random=False)
CONFIG_SCHEMA['DBUS.WORKER_JOIN_TIMEOUT'].update(min=0.0, max=threading.TIMEOUT_MAX, allow_random=False)
for _key in ('DBUS.AGENT_WIRE_TIMEOUT', 'DBUS.MANUAL_PAIR_WIRE_TIMEOUT', 'DBUS.ADAPTER_PROPERTY_TIMEOUT',
             'DBUS.DISCOVERY_TIMEOUT', 'DBUS.POWER_OFF_TIMEOUT', 'DBUS.ADVERTISEMENT_TIMEOUT',
             'DBUS.ASYNC_WIRE_TIMEOUT_CAP'):
    CONFIG_SCHEMA[_key]['max'] = DBUS_REPLY_TIMEOUT_MAX
for _key in ('DBUS.AGENT_PROXY_TIMEOUT', 'DBUS.MANUAL_PAIR_PROXY_TIMEOUT',
             'DBUS.CONNECT_PROXY_MARGIN', 'DBUS.STARTUP_PROXY_MARGIN'):
    CONFIG_SCHEMA[_key]['max'] = threading.TIMEOUT_MAX
CONFIG_SCHEMA['DBUS.PAIR_PROXY_MARGIN'].update(min=0.0, max=threading.TIMEOUT_MAX, allow_random=False)

# bluetoothctl-backend adapter initialization (BluetoothCliAdapterSettings): the
# poll sleep must be positive (zero busy-loops, negative made time.sleep raise).
CONFIG_SCHEMA['BT.INIT_POLL_INTERVAL'].update(min=0.0, exclusive_min=True, max=threading.TIMEOUT_MAX)
CONFIG_SCHEMA['BT.INIT_POWERED_TIMEOUT'].update(min=0.0, max=threading.TIMEOUT_MAX)


# Upper bounds match the direct profiles. lock.acquire() and
# subprocess waits reject/overflow above threading.TIMEOUT_MAX; BlueZ
# property reply deadlines are limited to INT_MAX milliseconds.
for _key in ('STARTUP.COMMAND_TIMEOUT', 'MANUAL_PAIR.LOCK_POLL_INTERVAL', 'MANUAL_PAIR.INITIAL_DELAY'):
    CONFIG_SCHEMA[_key] = {**CONFIG_SCHEMA[_key], 'max': threading.TIMEOUT_MAX}
CONFIG_SCHEMA['STARTUP.PROPERTY_CALL_TIMEOUT'] = {
    **CONFIG_SCHEMA['STARTUP.PROPERTY_CALL_TIMEOUT'], 'max': DBUS_REPLY_TIMEOUT_MAX}


# Automatic GATT policy domains match GattManagerSettings.
CONFIG_SCHEMA['GATT.TRIGGER_DURATION'] = {**CONFIG_SCHEMA['GATT.TRIGGER_DURATION'], 'min': 0.0,
                                          'max': threading.TIMEOUT_MAX}
CONFIG_SCHEMA['GATT.FREQUENCY_INT'] = {**CONFIG_SCHEMA['GATT.FREQUENCY_INT'], 'min': 0}

# ASHA stream-control Start/Stop command profile (AshaControlSettings).
CONFIG_SCHEMA['ASHA_CONTROL.CODEC'].update(type=int, min=1, max=255, allow_random=False)
CONFIG_SCHEMA['ASHA_CONTROL.AUDIO_TYPE'].update(type=int, min=0, max=3, allow_random=False)
CONFIG_SCHEMA['ASHA_CONTROL.WRITE_TIMEOUT'].update(type=float, min=0.1, max=60.0, allow_random=False)
CONFIG_SCHEMA['ASHA_CONTROL.OTHER_STATE']['choices'] = ['auto', 'connected', 'not_connected']
# Stop-flag lifecycle: the stop desire/deferral re-arms per pause episode that
# enters the STOP_MIN_PAUSE_SECONDS window (default), or arms at most once per
# connection session (legacy rollback mode).
CONFIG_SCHEMA['ASHA_CONTROL.STOP_FLAG_REARM']['choices'] = [
    'per-pause-episode', 'once-per-session']
# Engine worker join bound: the same lifecycle class as DBUS.WORKER_JOIN_TIMEOUT
# (a wait bound, 0 does not wait); capped at 60 s like AUDIO.JOIN_TIMEOUT.
CONFIG_SCHEMA['ASHA_CONTROL.WORKER_JOIN_TIMEOUT'] = {
    'type': float, 'min': 0.0, 'max': 60.0, 'allow_random': False}
# Minimum-hold duration for the deferred Stop dispatch (a pause-duration
# threshold, 0 = dispatch immediately); capped at one hour.
CONFIG_SCHEMA['ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'] = {
    'type': float, 'min': 0.0, 'max': 3600.0, 'allow_random': False}
# AudioControlPoint command bytes (AshaControlSettings): one payload byte each,
# decoded/written verbatim; the registered defaults reproduce the official ASHA
# opcodes exactly. VOLUME_BASE decodes the registered VOLUME hex byte string and
# shares the int() base domain; a VOLUME the base cannot decode is rejected at
# the point of use before any resource is created.
CONFIG_SCHEMA['ASHA_CONTROL.OPCODE_START'] = {
    'type': int, 'min': 0, 'max': 255, 'allow_random': False}
CONFIG_SCHEMA['ASHA_CONTROL.OPCODE_STOP'] = {
    'type': int, 'min': 0, 'max': 255, 'allow_random': False}
CONFIG_SCHEMA['ASHA_CONTROL.VOLUME_BASE'] = {
    'type': int, 'min': 2, 'max': 36, 'allow_random': False}
# FORWARDING_HOLD integration profile (ForwardingHoldSettings): the sink
# control-socket coordination.  Cross-group coherence (ENGAGE='all-stops'
# requires ASHA_CONTROL.ENABLED and START_DISPATCH_ENABLED) is validated by
# the owner profile at wiring time, before any worker runs.
CONFIG_SCHEMA['FORWARDING_HOLD.REQUEST_TIMEOUT'] = {
    'type': float, 'min': 0.1, 'max': 60.0, 'allow_random': False}
CONFIG_SCHEMA['FORWARDING_HOLD.RECONNECT_COOLDOWN'] = {
    'type': float, 'min': 0.0, 'max': 3600.0, 'allow_random': False}
CONFIG_SCHEMA['FORWARDING_HOLD.WORKER_JOIN_TIMEOUT'] = {
    'type': float, 'min': 0.0, 'max': 60.0, 'allow_random': False}
CONFIG_SCHEMA['FORWARDING_HOLD.ON_HOLD_FAILURE']['choices'] = ['abort', 'proceed']
CONFIG_SCHEMA['FORWARDING_HOLD.ENGAGE']['choices'] = ['recovery', 'all-stops']
CONFIG_SCHEMA['FORWARDING_HOLD.RESTART_VIA']['choices'] = ['auto', 'native', 'gatt']
CONFIG_SCHEMA['FORWARDING_HOLD.READY_MODE']['choices'] = ['events', 'poll']
CONFIG_SCHEMA['FORWARDING_HOLD.READY_TIMEOUT'] = {
    'type': float, 'min': 0.5, 'max': 600.0, 'allow_random': False}
CONFIG_SCHEMA['FORWARDING_HOLD.READY_POLL_INTERVAL'] = {
    'type': float, 'min': 0.05, 'max': 10.0, 'allow_random': False}
CONFIG_SCHEMA['FORWARDING_HOLD.AUTO_RECOVER_DELAY'] = {
    'type': float, 'min': 0.0, 'max': 3600.0, 'allow_random': False}
CONFIG_SCHEMA['FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS'] = {
    'type': int, 'min': 1, 'max': 100, 'allow_random': False}
# ASHA.SINK_SOURCE selects the external clone or the bundled internal source.
CONFIG_SCHEMA['ASHA.SINK_SOURCE']['choices'] = ['external', 'internal']
# Requested-volume byte decode (RequestedVolumeState, fed from ProcessSettings):
# base shares the int() domain; the boundary/modulus pair parameterizes the
# signed-byte decode (defaults 128/256 = signed 8-bit two's complement, the
# exact inverse of the sink's unsigned_byte = signed_volume & 0xFF encoding);
# the format is the canonical byte spelling (validated by the owner profile).
CONFIG_SCHEMA['ASHA.VOLUME_BYTE_BASE'] = {
    'type': int, 'min': 2, 'max': 36, 'allow_random': False}
CONFIG_SCHEMA['ASHA.VOLUME_BYTE_SIGN_BOUNDARY'] = {
    'type': int, 'min': 0, 'max': 65536, 'allow_random': False}
CONFIG_SCHEMA['ASHA.VOLUME_BYTE_MODULUS'] = {
    'type': int, 'min': 2, 'max': 65536, 'allow_random': False}
CONFIG_SCHEMA['ASHA.VOLUME_BYTE_FORMAT'] = {'type': str}
# Minimum pause duration before a reported PAUSED -> STREAMING transition
# schedules the sink restart (0 = every qualifying transition triggers);
# capped at one hour.
CONFIG_SCHEMA['ASHA.RESTART_SINK_MIN_PAUSE_SECONDS'] = {
    'type': float, 'min': 0.0, 'max': 3600.0, 'allow_random': False}
# CONTROL_ID / AUDIO_STATUS_ID UUID grammar is validated by AshaControlSettings
# (the established owner-profile pattern; the schema carries the baseline type only).

# Sink launch volume (AshaLaunchCommandSettings): the documented sink CLI
# range is -128..0; the same bounds are enforced at the point of use. The
# value is one launch argument, never a random: expression.
CONFIG_SCHEMA['ASHA.SINK_VOLUME'].update(type=int, min=-128, max=0, allow_random=False)
# Startup volume switch and hexadecimal byte (AshaLaunchCommandSettings owns the hex grammar and the
# sink's -128..0 range; the schema carries the baseline types only).
CONFIG_SCHEMA['ASHA.STARTUP_VOLUME_ENABLED'] = {'type': bool}
CONFIG_SCHEMA['ASHA.STARTUP_VOLUME_VALUE'] = {'type': str}

# Independent retry policies (RetryPolicySettings). Delays are waits between
# attempts, never polling intervals; zero means retry immediately.
for _prefix in ('VOLUME', 'START', 'STOP'):
    CONFIG_SCHEMA[f'RETRY.{_prefix}_ENABLED'] = {'type': bool}
    CONFIG_SCHEMA[f'RETRY.{_prefix}_UNLIMITED'] = {'type': bool}
    CONFIG_SCHEMA[f'RETRY.{_prefix}_MAX_RETRIES'].update(type=int, min=0, max=100000, allow_random=False)
    CONFIG_SCHEMA[f'RETRY.{_prefix}_DELAY_S'].update(type=float, min=0.0, max=60.0, allow_random=False)
    CONFIG_SCHEMA[f'RETRY.{_prefix}_ON_UNCERTAIN']['choices'] = ['never', 'retry']

# BlueZ device-removal policies (DeviceRemovalSettings): five independent
# boolean classifications, each default-disabled; the profile enforces the
# type and the executor (bluetooth/removal_policy.py) the semantics.
for _removal_key in ('ON_EXIT', 'ON_ASHA_FAILURE', 'ON_CONNECT_FAILURE',
                     'ON_RETRY_EXHAUSTED', 'ON_UNEXPECTED_DISCONNECT'):
    CONFIG_SCHEMA[f'REMOVAL.{_removal_key}'] = {'type': bool}

# Pair-before-connect gate (PairBeforeConnectSettings): one boolean order
# switch; the pairing-state semantics stay with DBUS.PAIR_UNKNOWN_STATE_POLICY.
CONFIG_SCHEMA['BT.PAIR_BEFORE_CONNECT'] = {'type': bool}


# A configuration error must never exit with status 0; the
# exit helper falls back to the registered default for anything outside 1..255.
CONFIG_SCHEMA['APP.EXIT_CODE_CONFIG_ERROR'] = {**CONFIG_SCHEMA['APP.EXIT_CODE_CONFIG_ERROR'],
                                               'type': int, 'min': 1, 'max': 255}

# pactl subcommand lists must be nonempty argv (PactlProtocolSettings
# also checks module/argument-name grammar and the VOLUME_PERCENT capture group).
for _key in ('AUDIO.PACTL_LOAD_MODULE', 'AUDIO.PACTL_LIST_SHORT_SINKS', 'AUDIO.PACTL_LIST_SHORT_MODULES',
             'AUDIO.PACTL_GET_DEFAULT_SINK', 'AUDIO.PACTL_SET_DEFAULT_SINK',
             'AUDIO.PACTL_GET_SINK_VOLUME', 'AUDIO.PACTL_SET_SINK_VOLUME'):
    CONFIG_SCHEMA[_key] = {**CONFIG_SCHEMA[_key], 'nonempty_command': True}

# Routing choices (AudioTopologySettings checks names, descriptions,
# channel maps, the optional loopback volume and name distinctness).
for _key in ('AUDIO.CHAN1', 'AUDIO.CHAN2'):
    CONFIG_SCHEMA[_key] = {**CONFIG_SCHEMA[_key], 'choices': ['both', 'left', 'right']}

