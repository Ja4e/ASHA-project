# Settings classification (all 699 registry keys)

- already consumed by the Rust before: **284**
- newly wired in: **45**
- removed from the Rust config surface (documented reasons): **337**
- still on the port list (not reached this phase): **17**

The registry keys themselves were NOT pruned yet — every removal below is a
documented decision, ready to apply to registry.json / config.example.json in a
follow-up phase (the loader already tolerates unknown keys, so nothing breaks
either way).

## Newly wired in 

| key |
|---|
| APP.AUDIO_START_MIN_PRIMARY |
| APP.AUDIO_START_MIN_SECONDARY |
| APP.CLEAN_STATE |
| APP.CONNECT_MAX_RETRIES |
| APP.DBUS_PROBE_TIMEOUT |
| APP.DISABLE_ADVERTISEMENT |
| APP.EXIT_CODE_FORCED_SHUTDOWN |
| APP.EXIT_CODE_LOCK_FAILED |
| APP.EXIT_CODE_STARTUP_FAILED |
| APP.EXIT_CODE_SUCCESS |
| APP.RESET_ON_FAILURE |
| APP.SECONDARY_SINGLE_DEVICE_MAX |
| APP.SECONDARY_SINGLE_DEVICE_MODE |
| ASHA.FORCE_KILL_SIGNAL |
| ASHA.KILL_POLL_INTERVAL |
| ASHA.KILL_SETTLE_DELAY |
| ASHA.SHUTDOWN_GRACE_TIMEOUT |
| ASHA.SHUTDOWN_SIGNAL |
| ASHA.STARTUP_DELAY |
| ASHA.VOLUME_BYTE_BASE |
| ASHA_CONTROL.STOP_FLAG_REARM |
| AUDIO.RESET_LATENCY_ON_RECONNECT |
| BT.AD_INCLUDES |
| BT.AD_LEGACY_ADVERTISING |
| BT.AD_LOCAL_NAME |
| BT.AD_TYPE |
| BT.PAIR_BEFORE_CONNECT |
| DBUS.ADAPTER_PROPERTY_TIMEOUT |
| DBUS.AGENT_CAPABILITY |
| DBUS.AGENT_WIRE_TIMEOUT |
| DBUS.DISCOVERY_TIMEOUT |
| DBUS.POWER_OFF_TIMEOUT |
| GATT.PER_DEVICE_VOLUME |
| MANUAL_PAIR.INITIAL_DELAY |
| PARSER.PAUSED_MARKER |
| PARSER.RING_MARKER |
| PARSER.STATE_MARKER |
| PARSER.STREAMING_MARKER |
| RECONN.PARTIAL_RESTART_CLEAR_DEVICES |
| RECONN.PARTIAL_RESTART_CLEAR_PROCESSED |
| RETRY.VOLUME_DELAY_S |
| RETRY.VOLUME_ENABLED |
| RETRY.VOLUME_MAX_RETRIES |
| RETRY.VOLUME_ON_UNCERTAIN |
| RETRY.VOLUME_UNLIMITED |

## Removed, with reasons

| key | reason |
|---|---|
| APP.ALLOW_MAC_REPLACEMENT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.ASHA_MONITOR_READ_BUF_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.ASHA_MONITOR_SELECT_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.ASYNC_EXECUTOR_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.ASYNC_LOOP_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT | dead in the Python itself (defined, never read) — removed with it |
| APP.AUDIO_START_POOL_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CLONE_DIR | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONFIG_ENCODING | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONFIG_TMP_SUFFIX | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONNECT_ASYNC_TIMEOUT_BUFFER | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONNECT_PROC_KILL_WAIT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONNECT_RAW_SNIPPET_CHARS | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONNECT_SEMAPHORE_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.CONNECT_WORKER_POOL_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.DEFAULT_RETRY_INTERVAL | dead in the Python itself (defined, never read) — removed with it |
| APP.ENABLE_ASYNC_LOOP | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.EXPECTED_COMMIT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.HEALTH_CHECK_INTERVAL | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.HEALTH_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.JOIN_TIMEOUT | dead in the Python itself (defined, never read) — removed with it |
| APP.JSON_INDENT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.MANUAL_PAIRING | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.MAX_CONCURRENT_CONNECT_ATTEMPTS | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.MAX_TIMEOUT | dead in the Python itself (defined, never read) — removed with it |
| APP.PAIR_MODE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.PARSER_MAX_BUF_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.POST_CONNECT_POOL_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.PRIORITY_PRIMARY | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.PROCESSED_TTL | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.READER_THREAD_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.RECONNECT_POOL_MAX_WORKERS | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.REPO_URL | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SAVE_CONFIG_COOLDOWN | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SCANNER_MAX_PROCESSED_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SCANNER_PROC_WAIT_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SCANNER_READ_BUF_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SCANNER_SELECT_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SCAN_THREAD_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SEPARATE_BOOLEAN | dead in the Python itself (defined, never read) — removed with it |
| APP.SETCAP_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SHUTDOWN_JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.USE_DAEMON_THREADS | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| APP.VERIFY_COMMIT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.AUTO_BUILD | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.AUTO_SETCAP | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.CMAKE_ARGS | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.CRITICAL_RESTART | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.DRAIN_SELECT_CAP | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.MAKE_ARGS | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.READER_DRAIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.READ_BUF_SIZE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.RESTART_ON_CRITICAL | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.SELECT_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.SETCAP_CMD | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.SINK_SOURCE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.STARTUP_VOLUME_VALUE | dead in the Python itself (defined, never read) — removed with it |
| ASHA.TERMINATE_GRACE | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.TERMINATE_POLL | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.TERMINATE_WAIT_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.TIMEOUT_TEARDOWN | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA.USE_PROCESS_GROUP | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| ASHA_BUILD.BUILD_LOCK_FILE | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.BUILD_LOCK_PERMS | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.BUILD_SUBDIR | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.BUILD_TIMEOUT | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.CLONE_TIMEOUT | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.CMAKE_CMD | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.CONFIGURE_TIMEOUT | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.EXECUTABLE_NAME | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.GIT_CMD | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.GIT_REV_PARSE_CMD | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.INTERNAL_DIR | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.LOCK_POLL_INTERVAL | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.LOCK_TIMEOUT | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.MAKE_CMD | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.REVISION_TIMEOUT | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.SOURCE_COMMIT_FILE | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_BUILD.SOURCE_DIR | external C++ sink build orchestration — the sink is vendored and built with the manager |
| ASHA_CONTROL.AUDIO_STATUS_ID | Python-runtime infrastructure with no Rust equivalent |
| ASHA_CONTROL.WORKER_JOIN_TIMEOUT | Python-runtime infrastructure with no Rust equivalent |
| AUDIO.DEFAULT_SINK_TTL | PulseAudio topology/tuning — the Rust audio path is native PipeWire |
| AUDIO.JOIN_TIMEOUT | PulseAudio topology/tuning — the Rust audio path is native PipeWire |
| AUDIO.MODULE_COMBINE_SINK | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.MODULE_LOOPBACK | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.MODULE_NULL_SINK | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_CMD | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_GET_DEFAULT_SINK | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_GET_SINK_VOLUME | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_LIST_SHORT_MODULES | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_LIST_SHORT_SINKS | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_LOAD_MODULE | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SET_DEFAULT_SINK | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SET_SINK_VOLUME | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_DESCRIPTION | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_SINK | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_SINK_NAME | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_SLAVES | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_SOURCE | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_VOLUME | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.PACTL_UNLOAD_MODULE | PulseAudio/pactl topology commands — the Rust sink is a native PipeWire stream |
| AUDIO.SINK_TTL | PulseAudio topology/tuning — the Rust audio path is native PipeWire |
| AUDIO.ZOMBIE_CLEANUP_INTERVAL | PulseAudio topology/tuning — the Rust audio path is native PipeWire |
| BLACKLIST | Python-runtime infrastructure with no Rust equivalent |
| BT.ADAPTER_PATH | dead in the Python itself (defined, never read) — removed with it |
| BT.AD_INTERFACE_WAIT_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.AD_MANAGER_IFACE | dead in the Python itself (defined, never read) — removed with it |
| BT.AD_PATH_BASE | dead in the Python itself (defined, never read) — removed with it |
| BT.AD_THREAD_JOIN_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.AGENT_OFF_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.CONNECTED_MARKER | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.CONNECTED_NOT_MARKER | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.DISABLE_DISCOVERABLE_MODE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.DISCONNECT_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.INIT_COMMANDS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.INIT_POLL_INTERVAL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.INIT_POWERED_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.NORMAL_AGENT_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.PAIRABLE_OFF_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.PAIRABLE_ON_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.PAIR_INIT_COMMANDS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.POWERED_ON_MARKER | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.POWER_OFF_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.REMOVE_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.SHOW_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BT.VERIFY_CONNECTED_CMD | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| BTP.ALREADY_CONNECTED_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.BLUETOOTHCTL_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.BONDED_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.CIRCUIT_COOLDOWN | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.CIRCUIT_THRESHOLD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.CONNECT_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.CONNECT_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.DISCOVERABLE_OFF_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.DISCOVERABLE_OFF_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.ECHO_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.ECHO_TIMEOUT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.EXIT_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.GATT_METHOD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.GATT_SELECT_ATTR_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.GATT_SELECT_TIMEOUT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.GATT_TIMEOUT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.GATT_WRITE_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.GATT_WRITE_TIMEOUT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.HK_SETTLE | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.INFO_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.IN_PROGRESS_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.KILL_WAIT_TIMEOUT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.MARKER_PREFIX | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.MAX_WORKERS | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.PAIRABLE_OFF_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.PAIRABLE_OFF_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.PAIRED_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.PAIR_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.SELECT_TIMEOUT | dead in the Python itself (defined, never read) — removed with it |
| BTP.SERVICES_RESOLVED_POLL_INTERVAL | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.SERVICES_RESOLVED_TIMEOUT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.SERVICES_RESOLVED_UUID_HINT | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.SHOW_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.TRUSTED_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.TRUST_CMD | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.WRITE_DELAY | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BTP.WRITE_SUCCESS_MARKER | bluetoothctl interactive pool — the Rust talks to BlueZ over zbus; no subprocess pool exists |
| BT_CACHE.DEVICES_COMMAND | bluetoothctl known-device cache — the Rust tracks devices from BlueZ signals |
| BT_CACHE.FETCH_WAIT_TIMEOUT | bluetoothctl known-device cache — the Rust tracks devices from BlueZ signals |
| BT_CACHE.NEGATIVE_TTL | bluetoothctl known-device cache — the Rust tracks devices from BlueZ signals |
| BT_CACHE.TTL | bluetoothctl known-device cache — the Rust tracks devices from BlueZ signals |
| CLEANUP.PROC_NAME | stale PulseAudio module cleanup — the Rust creates no PulseAudio modules |
| CLEANUP.SIGNAL | stale PulseAudio module cleanup — the Rust creates no PulseAudio modules |
| CMD.CACHE_MAX_SIZE | cached helper-command policy — no helper subprocesses in the Rust |
| CMD.DECODE_ERRORS | cached helper-command policy — no helper subprocesses in the Rust |
| CMD.DEFAULT_TIMEOUT | cached helper-command policy — no helper subprocesses in the Rust |
| CMD.DEFAULT_TTL | cached helper-command policy — no helper subprocesses in the Rust |
| CMD.ENCODING | cached helper-command policy — no helper subprocesses in the Rust |
| CMD.MERGE_STDERR | cached helper-command policy — no helper subprocesses in the Rust |
| DBUS.ADAPTER_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.ADAPTER_PATH | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.ADDRESS_PARSE_WINDOW | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.ADVERTISEMENT_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AD_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AD_MANAGER_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AD_PATH_BASE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_CANCEL_ERROR | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_MANAGER_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_MANAGER_PATH | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_PATH | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_PROCEED_ON_FAILURE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.AGENT_PROXY_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.ASYNC_WIRE_BUDGET_FRACTION | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.ASYNC_WIRE_TIMEOUT_CAP | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.CACHE_MAX_SIZE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.CONNECT_PROXY_MARGIN | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.DEVICE_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.DEVICE_PATH_FMT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.DISCOVERY_IN_PROGRESS_ERRORS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.GATT_CHAR_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.GATT_SERVICE_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.INTERFACE_WAIT_POLL_INTERVAL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.INTERFACE_WAIT_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.MAINLOOP_START_DELAY | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.MANUAL_PAIR_ABORT_DETAIL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.MANUAL_PAIR_ABORT_ERROR | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.MANUAL_PAIR_REJECTED_ERRORS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.MANUAL_PAIR_RETRYABLE_ERRORS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.MANUAL_PAIR_WIRE_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.OBJECT_MANAGER_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PAIR_PROXY_MARGIN | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PAIR_TIMEOUT_ERROR_MARKERS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PATH_LOG_DEVICE_LIMIT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PATH_MISS_LOG_INTERVAL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PATH_NEG_TTL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.POWER_CONTROL | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROPERTIES_IFACE | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_BUSCTL_COMMAND | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_DBUS_SEND_COMMAND | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_GDBUS_COMMAND | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_READ_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_SNIPPET_CHARS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_SWEEP_RETRY_SECS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.PROP_TOOL_ORDER | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.SERVICE_NAME | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.SHORT_UUID_PATTERN | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.STALE_OBJECT_ERROR_MARKERS | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.STARTUP_PROXY_MARGIN | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.SYSFS_ADAPTER_DIR | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.UUID_BASE_FMT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| DBUS.WORKER_JOIN_TIMEOUT | BlueZ protocol spelling (ifaces/paths/markers/error-name lists) — compiled-in constants in the Rust |
| ENV.CLI_OVER_ENV | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.DBUS_TRACE_KEY | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.DELAY_SECONDS_KEY | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.FALSY_VALUES | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.GATT_VOLUME_OVERRIDE_KEY | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.LOCK_FD_KEY | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.LOCK_PATH_KEY | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.PREFIX | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| ENV.PRI_O_KEY | dead in the Python itself (defined, never read) — removed with it |
| ENV.SEC_O_KEY | dead in the Python itself (defined, never read) — removed with it |
| ENV.TRUTHY_VALUES | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| GATT.ALLOW | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.BATCH_PER_CALL_TIMEOUT | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.BATCH_TIMEOUT | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.BLUETOOTHCTL_TIMEOUT | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.FAIL_LOG_EXCERPT_CHARS | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.FAIL_MARKERS | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.FREQUENCY_INT | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.MAX_CONCURRENT | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.SCRIPT_TEMPLATE | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.TRIGGER_DURATION | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.TRIGGER_MODE | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| GATT.VOLUME_SEC_ID | the secondary volume UUID is a constant in the sink's own config surface; the manager never writes it separately |
| LOCK.CLEANUP_COMMAND_TIMEOUT | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.FALLBACK_PERMS | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.FLUSH_THREAD_JOIN_TIMEOUT | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.MARK_RESTART_FLAG | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.OWNER_CMDLINE_MARKERS | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.OWNER_CMDLINE_SUFFIXES | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.PERMS | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.PID_REUSE_THRESHOLD | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.REMOVE_ON_EXIT | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.STATE_ENCODING | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.STATE_TMP_SUFFIX | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOCK.VERSION | Python runtime plumbing (lock-state text formats, env-var names) — the Rust lock/env handling is native |
| LOG.CMD_ERROR_PREVIEW_CHARS | Python-runtime infrastructure with no Rust equivalent |
| LOG.DATE_FORMAT | Python-runtime infrastructure with no Rust equivalent |
| LOG.FORMAT | Python-runtime infrastructure with no Rust equivalent |
| MANUAL_PAIR.LOCK_POLL_INTERVAL | bluetoothctl-script GATT machinery — the Rust GATT path is native zbus writes |
| MONITOR.ACTIVE_SLEEP | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| MONITOR.IDLE_SLEEP | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| MONITOR.JOIN_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| PARSER.CONNECTED_FALSE_MARKER | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PARSER.DECODE_ERRORS | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PARSER.ENCODING | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PARSER.LINE_DELIM | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PARSER.RAW_MIRROR_DECODE_ERRORS | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PARSER.READY_MARKER | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PARSER.STATE_NEW_PREFIX | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| PP.BUF_SIZE | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.CLOSE_FDS | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.COMMAND_TERMINATOR | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.DECODE_ERRORS | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.DRAIN_MAX_LINES | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.DRAIN_TIMEOUT | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.ENCODING | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.MAX_LINES | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.PRE_SEND_DRAIN | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.READ_BUF_SIZE | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.READ_TIMEOUT | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.RESPONSE_DELIMITER | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.SELECT_TIMEOUT | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.SEND_SLEEP | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PP.TERMINATE_WAIT | persistent subprocess template tuning — no persistent subprocess in the Rust |
| PROCESS.FORCE_KILL_TIMEOUT | dead in the Python itself (defined, never read) — removed with it |
| PROCESS.REAP_MAX_ITER | dead in the Python itself (defined, never read) — removed with it |
| PROCESS.REAP_SLEEP | dead in the Python itself (defined, never read) — removed with it |
| PROCESS.SCAN_WAIT_TIMEOUT | dead in the Python itself (defined, never read) — removed with it |
| RECONN.ASYNC_TIMEOUT_BUFFER | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| RECONN.TOTAL_TIMEOUT | Python asyncio/thread/subprocess plumbing — the Rust runtime is native threads + zbus |
| REGEX.CHG_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.CRIT_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.DEVICE_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.GATT_UUID_LONG_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.GATT_UUID_SHORT_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.GATT_VALUE_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.MAC_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.NEW_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.REMOVE_PATTERN | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| REGEX.VOLUME_PERCENT | subprocess-output parsing — the Rust consumes BlueZ/sink events natively |
| SCAN.COMMAND | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.DBUS_POLL_INTERVAL | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.DECODE_ERRORS | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.ENCODING | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.LINE_DELIM | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.MAX_LINE_CHARS | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.ON_CMD | dead in the Python itself (defined, never read) — removed with it |
| SCAN.POLL_INTERVAL | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.RESTART_DELAY | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SCAN.WRAPPER_CMD | bluetoothctl scan subprocess tuning — the Rust discovery is a zbus ObjectManager stream |
| SNAP.EMPTY_NAME_ROLE | Python thread-role diagnostics — the Rust has no Python thread registry |
| SNAP.GATT_SEQ_PREFIX | Python thread-role diagnostics — the Rust has no Python thread registry |
| SNAP.GATT_SEQ_ROLE | Python thread-role diagnostics — the Rust has no Python thread registry |
| SNAP.POOL_EXECUTOR_PREFIX | Python thread-role diagnostics — the Rust has no Python thread registry |
| SNAP.POOL_EXECUTOR_ROLE | Python thread-role diagnostics — the Rust has no Python thread registry |
| SNAP.THREAD_ROLE_MAP | Python thread-role diagnostics — the Rust has no Python thread registry |
| SNAP.UNCLASSIFIED_ROLE | Python thread-role diagnostics — the Rust has no Python thread registry |

## Not reached (port list remainder)

| key |
|---|
| APP.CONNECT_ATTEMPT_TIMEOUT |
| APP.TRACE_STALE_AFTER |
| ASHA.KILL_EXISTING_DEADLINE |
| ASHA.KILL_RETRY_COUNT |
| ASHA.POST_SIGKILL_WAIT_TIMEOUT |
| ASHA.VOLUME_BYTE_FORMAT |
| ASHA.VOLUME_BYTE_MODULUS |
| ASHA.VOLUME_BYTE_SIGN_BOUNDARY |
| ASHA_CONTROL.REPORT_STATE_EVENTS |
| ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT |
| AUDIO.SAVE_ON_APPLY |
| DBUS.DEFAULT_ADAPTER |
| FORWARDING_HOLD.ENGAGE |
| MONITOR.CHECK_TTL |
| MONITOR.LOSS_CONFIRMATION_CHECKS |
| PARSER.REMOVE_MARKER |
| RECONN.APPLY_GATT_ON_RECONNECT |
