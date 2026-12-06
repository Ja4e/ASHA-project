"""Compatibility alias maps and the DEFAULTS-backed option catalog.

Split out of ``settings.py`` so that the argparse table (``cli.py``), the
schema builder and the config-file diagnostics can read the registered-
option catalog without importing the settings dataclasses. Decorating those
dataclasses costs ~0.4s of process time; nothing in this module needs them.

``settings.py`` re-exports every name defined here, so existing
``from .settings import CLI_ALIASES`` call sites are unaffected.
"""
from dataclasses import dataclass
from functools import lru_cache
from types import MappingProxyType

from .defaults import DEFAULTS


# Explicitly approved compatibility names. Canonical wins
# within each source tier; this is not a namespace-wide alias rule.
CONFIG_COMPATIBILITY_KEYS = MappingProxyType({
    'BT.ADAPTER_PATH': 'DBUS.ADAPTER_PATH',
    'BT.AD_MANAGER_IFACE': 'DBUS.AD_MANAGER_IFACE',
    'BT.AD_PATH_BASE': 'DBUS.AD_PATH_BASE',
    'BTP.SELECT_TIMEOUT': 'BTP.GATT_SELECT_TIMEOUT',
    'PROCESS.SCAN_WAIT_TIMEOUT': 'APP.SCANNER_PROC_WAIT_TIMEOUT',
    'PROCESS.FORCE_KILL_TIMEOUT': 'ASHA.POST_SIGKILL_WAIT_TIMEOUT',
})


def configuration_source_keys(key):
    canonical = CONFIG_COMPATIBILITY_KEYS.get(key, key)
    aliases = tuple(alias for alias, target in CONFIG_COMPATIBILITY_KEYS.items()
                    if target == canonical)
    return (canonical,) + aliases


configuration_source_keys = lru_cache(maxsize=None)(configuration_source_keys)

# Legacy CLI destinations, shared by the parser AND resolver. Consumers no
# longer need to know whether a setting has a short historical option name.
CLI_ALIASES = {
    'APP.CONFIG_PATH': 'config_file',
    'APP.ALLOW_MAC_REPLACEMENT': 'allow_mac_replacement',
    'APP.ASYNC_LOOP_JOIN_TIMEOUT': 'async_loop_join_timeout',
    'APP.CLEAN_STATE': 'clean_state',
    'APP.CONNECT_FAILURE_COOLDOWN': 'connect_failure_cooldown',
    'APP.DISABLE_ADVERTISEMENT': 'disable_advertisement',
    'APP.DISCONNECT_ON_EXIT': 'disconnect',
    'APP.ENABLE_BLUETOOTH': 'enable_bluetooth',
    'APP.LOUDNESS': 'loudness',
    'APP.MANUAL_PAIRING': 'manual_pairing',
    'APP.PAIR_MODE': 'pair',
    'APP.PRIMARY_DEVICES': 'primary_devices',
    'APP.PRIMARY_ONLY': 'primary_only',
    'APP.RECONNECT': 'reconnect',
    'APP.REMOVE_ON_TIMEOUT': 'remove_on_timeout',
    'APP.RESET_ON_FAILURE': 'reset_on_failure',
    'APP.SECONDARY_DEVICES': 'secondary_devices',
    'APP.SECONDARY_MAX_CONNECTIONS': 'secondary_max_connections',
    'APP.SECONDARY_ONLY': 'secondary_only',
    'APP.VERIFY_COMMIT': 'verify_commit',
    'ASHA.AUTO_BUILD': 'auto_build',
    'ASHA.AUTO_SETCAP': 'auto_setcap',
    'ASHA.PERSIST_ON_EXIT': 'asha_persist_on_exit',
    'ASHA.POST_SIGKILL_WAIT_TIMEOUT': 'asha_post_kill_wait',
    'ASHA.SHUTDOWN_GRACE_TIMEOUT': 'asha_shutdown_grace',
    'ASHA.SHUTDOWN_SIGNAL': 'asha_shutdown_signal',
    'ASHA.TERMINATE_WAIT_TIMEOUT': 'asha_terminate_wait',
    'ASHA.WRAPPER_CMD': 'wrapper_cmd',
    'AUDIO.CHAN1': 'chan1',
    'AUDIO.CHAN2': 'chan2',
    'AUDIO.CHANNEL_MAP_LEFT': 'channel_map_left',
    'AUDIO.CHANNEL_MAP_RIGHT': 'channel_map_right',
    'AUDIO.COMB': 'comb',
    'AUDIO.DESC1': 'desc1',
    'AUDIO.DESC2': 'desc2',
    'AUDIO.DESC3': 'desc3',
    'AUDIO.ENABLED': 'audio_combiner',
    'AUDIO.JOIN_TIMEOUT': 'join_timeout',
    'AUDIO.LAT1': 'lat1',
    'AUDIO.LAT2': 'lat2',
    'AUDIO.LOOPBACK_VOLUME': 'loopback_volume',
    'AUDIO.MODULE_COMBINE_SINK': 'module_combine_sink',
    'AUDIO.MODULE_LOOPBACK': 'module_loopback',
    'AUDIO.MODULE_NULL_SINK': 'module_null_sink',
    'AUDIO.MONITOR_INTERVAL': 'monitor_interval',
    'AUDIO.PACTL_CMD': 'pactl_cmd',
    'AUDIO.RESET_LATENCY_ON_RECONNECT': 'reset_latency_on_reconnect',
    'AUDIO.SAVE_ON_APPLY': 'save_on_apply',
    'AUDIO.SINK1': 'sink1',
    'AUDIO.SINK2': 'sink2',
    'AUDIO.SINK_POLL_INTERVAL': 'sink_poll_interval',
    'AUDIO.SINK_TTL': 'sink_ttl',
    'AUDIO.SINK_WAIT_TIMEOUT': 'sink_wait_timeout',
    'AUDIO.TARGET1': 'target1',
    'AUDIO.TARGET2': 'target2',
    'BT.AD_THREAD_JOIN_TIMEOUT': 'bt_ad_join_timeout',
    'BT.USE_DBUS': 'use_dbus',
    'BTP.ALREADY_CONNECTED_MARKER': 'btp_already_connected_marker',
    'BTP.BLUETOOTHCTL_CMD': 'btp_bluetoothctl_cmd',
    'BTP.CIRCUIT_COOLDOWN': 'btpool_circuit_cooldown',
    'BTP.CONNECT_MARKER': 'btp_connect_marker',
    'BTP.ECHO_TIMEOUT': 'btp_echo_timeout',
    'BTP.GATT_METHOD': 'btp_gatt_method',
    'BTP.GATT_SELECT_TIMEOUT': 'btp_gatt_select_timeout',
    'BTP.GATT_TIMEOUT': 'btp_gatt_timeout',
    'BTP.GATT_WRITE_TIMEOUT': 'btp_gatt_write_timeout',
    'BTP.MAX_WORKERS': 'btp_max_workers',
    'BTP.SELECT_TIMEOUT': 'btp_select_timeout',
    'BTP.WRITE_DELAY': 'btp_write_delay',
    'BTP.WRITE_SUCCESS_MARKER': 'btp_write_success_marker',
    'CLEANUP.PROC_NAME': 'cleanup_proc_name',
    'CLEANUP.SIGNAL': 'cleanup_signal',
    'CMD.CACHE_MAX_SIZE': 'cmd_cache_max_size',
    'CMD.DEFAULT_TIMEOUT': 'cmd_default_timeout',
    'CMD.DEFAULT_TTL': 'cmd_default_ttl',
    'DBUS.PAIR_TIMEOUT': 'dbus_pair_timeout',
    'DBUS.WORKER_JOIN_TIMEOUT': 'dbus_worker_join_timeout',
    'DELAY.CONNECTION_SECONDS': 'connection_delay',
    'DELAY.ONLY_AFTER_BOTH': 'delay_only_after_both',
    'ENV.DELAY_SECONDS_KEY': 'delay_seconds_key',
    'GTK.ENABLED': 'gtk_ui',
    'GTK.KEEP_ON_RECONNECT': 'keep_gtk_on_reconnect',
    'GTK.RESTART_CLOSE_TIMEOUT': 'gtk_restart_timeout',
    'GTK.THREAD_JOIN_TIMEOUT': 'gtk_join_timeout',
    'GTK.WIDGET_CREATE_TIMEOUT': 'gtk_widget_timeout',
    'GTK.WIDGET_POLL_INTERVAL': 'gtk_poll_interval',
    'LOCK.DIR': 'lock_dir',
    'LOCK.FILE': 'lock_file',
    'LOCK.FLUSH_DELAY': 'lock_flush_delay',
    'LOCK.PERMS': 'lock_perms',
    'LOCK.PID_REUSE_THRESHOLD': 'lock_pid_threshold',
    'LOCK.STATE_FILE': 'lock_state_file',
    'LOCK.VERSION': 'lock_version',
    'LOG.COLOR_ASHA': 'color_asha',
    'LOG.COLOR_AUDIO': 'color_audio',
    'LOG.COLOR_CONFIG': 'color_config',
    'LOG.COLOR_CONN_ERROR': 'color_conn_error',
    'LOG.COLOR_CONN_INFO': 'color_conn_info',
    'LOG.COLOR_CONN_SUCCESS': 'color_conn_success',
    'LOG.COLOR_CONN_WARNING': 'color_conn_warning',
    'LOG.COLOR_DEBUG': 'color_debug',
    'LOG.COLOR_DELAY': 'color_delay',
    'LOG.COLOR_DEV_DEVICE': 'color_dev_device',
    'LOG.COLOR_DEV_PRIMARY': 'color_dev_primary',
    'LOG.COLOR_DEV_SECONDARY': 'color_dev_secondary',
    'LOG.COLOR_ERR': 'color_err',
    'LOG.COLOR_GATT': 'color_gatt',
    'LOG.COLOR_GTK': 'color_gtk',
    'LOG.COLOR_INFO': 'color_info',
    'LOG.COLOR_PKTLOSS': 'color_pktloss',
    'LOG.COLOR_RECONN': 'color_reconn',
    'LOG.COLOR_WARN': 'color_warn',
    'PARSER.CONNECTED_FALSE_MARKER': 'parser_connected_false_marker',
    'PARSER.DECODE_ERRORS': 'parser_decode_errors',
    'PARSER.LINE_DELIM': 'parser_line_delim',
    'PARSER.PAUSED_MARKER': 'parser_paused_marker',
    'PARSER.READY_MARKER': 'parser_ready_marker',
    'PARSER.REMOVE_MARKER': 'parser_remove_marker',
    'PARSER.RING_MARKER': 'parser_ring_marker',
    'PARSER.STATE_MARKER': 'parser_state_marker',
    'PARSER.STREAMING_MARKER': 'parser_streaming_marker',
    'PERSIST.LATENCIES_ENABLED': 'persist_latencies',
    'PERSIST.VOLUMES_ENABLED': 'persist_volumes',
    'PL.AFFECT_SINK': 'pl_affect_sink',
    'PL.COOLDOWN': 'pl_cooldown',
    'PL.DRIFT_LIMIT': 'pl_drift_limit',
    'PL.ENABLED': 'packetloss_adjust',
    'PL.HISTORY_SIZE': 'pl_history_size',
    'PL.MAX_LATENCY': 'pl_max_latency',
    'PL.RECONNECT_LOSS_COUNT': 'pl_reconnect_loss_count',
    'PL.SUSTAINED_LOSS_SECONDS': 'pl_sustained_loss_seconds',
    'PL.RECONNECT_ON_LOSS': 'pl_reconnect_on_loss',
    'PL.RECONNECT_WHEN_MAXED_OUT': 'pl_reconnect_when_maxed_out',
    'PL.RESET_ON_RECONNECT': 'pl_reset_on_reconnect',
    'PL.SPIKE_COUNT': 'pl_spike_count',
    'PL.SPIKE_THRESHOLD': 'pl_spike_threshold',
    'PL.STEP': 'pl_step',
    'PL.THRESHOLD': 'pl_threshold',
    'PP.BUF_SIZE': 'pp_buf_size',
    'PP.CLOSE_FDS': 'pp_close_fds',
    'PP.DRAIN_MAX_LINES': 'pp_drain_max_lines',
    'PP.DRAIN_TIMEOUT': 'pp_drain_timeout',
    'PP.MAX_LINES': 'pp_max_lines',
    'PP.READ_TIMEOUT': 'pp_read_timeout',
    'PP.SELECT_TIMEOUT': 'pp_select_timeout',
    'PP.SEND_SLEEP': 'pp_send_sleep',
    'PP.TERMINATE_WAIT': 'pp_terminate_wait',
    'RECONN.SECONDARY_ENABLED': 'secondary_reconnect',
    'REGEX.CHG_PATTERN': 're_chg_pattern',
    'REGEX.CRIT_PATTERN': 're_crit_pattern',
    'REGEX.DEVICE_PATTERN': 're_device_pattern',
    'REGEX.MAC_PATTERN': 're_mac_pattern',
    'REGEX.NEW_PATTERN': 're_new_pattern',
    'REGEX.READY_PATTERN': 're_ready_pattern',
    'REGEX.REMOVE_PATTERN': 're_remove_pattern',
    'REGEX.RING_PATTERN': 're_ring_pattern',
}


@dataclass(frozen=True, slots=True)
class ConfigOption:
    key: str
    default: object

    @property
    def cli_dest(self):
        return CLI_ALIASES.get(self.key, self.key.lower().replace('.', '_'))

    @property
    def cli_flag(self):
        return '--' + self.key.lower().replace('.', '-').replace('_', '-')

    @property
    def env_name(self):
        return DEFAULTS['ENV']['PREFIX'] + self.key.replace('.', '_')

    # Canonical hierarchical spellings (keymap.py is the only interpreter of the name table).
    @property
    def canonical_key(self):
        from .keymap import canonical_name
        return canonical_name(self.key)

    @property
    def canonical_cli_dest(self):
        return self.canonical_key.lower().replace('.', '_')

    @property
    def canonical_cli_flag(self):
        return '--' + self.canonical_key.lower().replace('.', '-').replace('_', '-')

    @property
    def canonical_env_name(self):
        if self.key == 'ENV.PREFIX':
            return 'ASHA_ENV_PREFIX'   # fixed bootstrap anchor: the only spelling of this one
        return DEFAULTS['ENV']['PREFIX'] + self.canonical_key.replace('.', '_')


def configuration_options():
    """Single DEFAULTS-backed catalog, including opaque dictionary settings."""
    return iter(_cached_configuration_options())


@lru_cache(maxsize=1)
def _cached_configuration_options():
    """Cached catalog tuple: DEFAULTS is import-time static, so the registered-
    option traversal (called 3x per startup: cli, schema, change_handler) is built once."""
    options = []
    for section, entries in DEFAULTS.items():
        if not isinstance(entries, dict):
            options.append(ConfigOption(section, entries))
            continue
        for name, value in entries.items():
            key = section + '.' + name
            if key == 'GTK.GATT':
                for child, default in value.items():
                    options.append(ConfigOption(key + '.' + child, default))
            else:
                options.append(ConfigOption(key, value))
    return tuple(options)

# Historical file spellings use the same ENV/CLI keys. Nested file spelling
# wins over the flat spelling only within the config-file priority tier.
FILE_ALIASES = {
    'GATT.ALLOW': 'GATT.Allow',
    'GATT.TRIGGER_MODE': 'GATT.Trigger.Modes',
    'GATT.TRIGGER_DURATION': 'GATT.Trigger.Duration_s',
    'GATT.FREQUENCY_INT': 'GATT.Frequency_int',
    'GATT.VOLUME_ID': 'GATT.Volume.ID',
    'GATT.VOLUME_VALUE': 'GATT.Volume.Value',
    'GATT.VOLUME_SEC_ID': 'GATT.Volume_Sec.ID',
    'GATT.VOLUME_SEC_VALUE': 'GATT.Volume_Sec.Value',
}
