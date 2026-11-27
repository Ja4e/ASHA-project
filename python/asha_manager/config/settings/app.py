from ..defaults import DEFAULTS
from ._common import PersistentTimingRecipe, _check_text_codec, _freeze_lists
from dataclasses import dataclass, field, fields
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class LatencyPersistenceSettings:
    """One coherent JSON persistence policy for an owner or direct operation."""
    enabled: bool = DEFAULTS['PERSIST']['LATENCIES_ENABLED']
    config_path: str = DEFAULTS['APP']['CONFIG_PATH']
    tmp_suffix: str = DEFAULTS['APP']['CONFIG_TMP_SUFFIX']
    config_lock: bool = DEFAULTS['PERSIST']['CONFIG_LOCK']
    json_indent: int = DEFAULTS['APP']['JSON_INDENT']
    cooldown: float = DEFAULTS['APP']['SAVE_CONFIG_COOLDOWN']
    # JSON config codec (APP.CONFIG_ENCODING).
    config_encoding: str = DEFAULTS['APP']['CONFIG_ENCODING']
    CONFIG_KEYS = MappingProxyType({
        'enabled': ('PERSIST.LATENCIES_ENABLED', bool, 'persist_latencies'),
        'config_path': ('APP.CONFIG_PATH', str, None),
        'tmp_suffix': ('APP.CONFIG_TMP_SUFFIX', str, None),
        'config_lock': ('PERSIST.CONFIG_LOCK', bool, None),
        'json_indent': ('APP.JSON_INDENT', int, None),
        'cooldown': ('APP.SAVE_CONFIG_COOLDOWN', float, None),
        'config_encoding': ('APP.CONFIG_ENCODING', str, None),
    })

    def __post_init__(self):
        import os
        import math
        import threading
        for name in ('enabled', 'config_lock'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires boolean')
        if not isinstance(self.config_path, str) or not self.config_path or '\0' in self.config_path:
            raise ValueError('APP.CONFIG_PATH requires nonempty NUL-free path')
        if (not isinstance(self.tmp_suffix, str) or not self.tmp_suffix
                or any(c in self.tmp_suffix for c in ('/', '\\', '\0'))):
            raise ValueError('APP.CONFIG_TMP_SUFFIX requires nonempty filename suffix without separators/NUL')
        if type(self.json_indent) is not int:
            raise ValueError('APP.JSON_INDENT requires integer')
        if (isinstance(self.cooldown, bool) or not isinstance(self.cooldown, (int, float))
                or not 0 <= self.cooldown <= threading.TIMEOUT_MAX or not math.isfinite(self.cooldown)):
            raise ValueError('APP.SAVE_CONFIG_COOLDOWN requires finite nonnegative platform-sized seconds')
        object.__setattr__(self, 'config_path', os.path.expanduser(self.config_path))
        object.__setattr__(self, 'config_encoding', _check_text_codec('APP.CONFIG_ENCODING', self.config_encoding))

    @classmethod
    def from_config(cls, config):
        if isinstance(config, cls):
            return config
        return cls(**{name: config.get(key, hint, None, cli_key=cli)
                      for name, (key, hint, cli) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class HardwareProfileSettings:
    """Hardware-profile switch and profile file location (read before any profile applies)."""
    enabled: bool = DEFAULTS['HARDWARE_PROFILES']['ENABLED']
    config_path: str = DEFAULTS['HARDWARE_PROFILES']['CONFIG_PATH']
    cache_enabled: bool = DEFAULTS['HARDWARE_PROFILES']['CACHE_ENABLED']
    cache_path: str = DEFAULTS['HARDWARE_PROFILES']['CACHE_PATH']
    CONFIG_KEYS = MappingProxyType({
        'enabled': ('HARDWARE_PROFILES.ENABLED', bool, None),
        'config_path': ('HARDWARE_PROFILES.CONFIG_PATH', str, None),
        'cache_enabled': ('HARDWARE_PROFILES.CACHE_ENABLED', bool, None),
        'cache_path': ('HARDWARE_PROFILES.CACHE_PATH', str, None),
    })

    def __post_init__(self):
        if type(self.enabled) is not bool:
            raise ValueError('HARDWARE_PROFILES.ENABLED requires boolean')
        if not isinstance(self.config_path, str) or '\0' in self.config_path:
            raise ValueError('HARDWARE_PROFILES.CONFIG_PATH requires a NUL-free path string (empty selects the default)')
        if type(self.cache_enabled) is not bool:
            raise ValueError('HARDWARE_PROFILES.CACHE_ENABLED requires boolean')
        if not isinstance(self.cache_path, str) or '\0' in self.cache_path:
            raise ValueError('HARDWARE_PROFILES.CACHE_PATH requires a NUL-free path string (empty selects the default)')

    @classmethod
    def from_config(cls, config):
        if isinstance(config, cls):
            return config
        return cls(**{name: config.get(key, hint, None, cli_key=cli)
                      for name, (key, hint, cli) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class AshaReaderSettings:
    """Captured read sizes and existing reader/lifecycle wait budgets."""
    reader_join_timeout: float = DEFAULTS['APP']['READER_THREAD_JOIN_TIMEOUT']
    select_timeout: float = DEFAULTS['APP']['ASHA_MONITOR_SELECT_TIMEOUT']
    read_buf_size: int = DEFAULTS['APP']['ASHA_MONITOR_READ_BUF_SIZE']
    lifecycle_join_timeout: float = DEFAULTS['APP']['ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT']
    drain_timeout: float = DEFAULTS['ASHA']['READER_DRAIN_TIMEOUT']
    drain_select_cap: float = DEFAULTS['ASHA']['DRAIN_SELECT_CAP']
    CONFIG_KEYS = MappingProxyType({
        'reader_join_timeout': ('APP.READER_THREAD_JOIN_TIMEOUT', float),
        'select_timeout': ('APP.ASHA_MONITOR_SELECT_TIMEOUT', float),
        'read_buf_size': ('APP.ASHA_MONITOR_READ_BUF_SIZE', int),
        'lifecycle_join_timeout': ('APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT', float),
        'drain_timeout': ('ASHA.READER_DRAIN_TIMEOUT', float),
        'drain_select_cap': ('ASHA.DRAIN_SELECT_CAP', float),
    })

    def __post_init__(self):
        import threading
        import sys
        import math
        for field_name, (key, hint) in self.CONFIG_KEYS.items():
            value = getattr(self, field_name)
            if hint is int:
                if type(value) is not int or not 1 <= value <= sys.maxsize:
                    raise ValueError(f'{key} requires integer 1..sys.maxsize')
                continue
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value)):
                raise ValueError(f'{key} requires finite nonnegative platform-sized seconds')
            if field_name in ('select_timeout', 'drain_select_cap') and value == 0:
                raise ValueError(f'{key} must be positive')
            object.__setattr__(self, field_name, float(value))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        values = {field: getattr(settings, field, cls.__dataclass_fields__[field].default)
                  for field in cls.CONFIG_KEYS}
        # Preserve the former direct-construction float conversion of drain fields,
        # while refusing booleans rather than treating True as one second.
        for field_name in ('drain_timeout', 'drain_select_cap'):
            if not isinstance(values[field_name], bool):
                try:
                    values[field_name] = float(values[field_name])
                except (ValueError, TypeError, OverflowError) as exc:
                    raise ValueError(f'{cls.CONFIG_KEYS[field_name][0]} requires finite seconds') from exc
        return cls(**values)

    @classmethod
    def from_config(cls, config):
        return cls(**{field: config.get(key, hint, None)
                      for field, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class DeviceCapacitySettings:
    """Existing reservation caps and remembered-volume read policy."""
    max_devices: int = DEFAULTS['APP']['MAX_DEVICES']
    secondary_max_connections: int = DEFAULTS['APP']['SECONDARY_MAX_CONNECTIONS']
    secondary_single_device_mode: bool = DEFAULTS['APP']['SECONDARY_SINGLE_DEVICE_MODE']
    secondary_single_device_max: int = DEFAULTS['APP']['SECONDARY_SINGLE_DEVICE_MAX']
    per_device_volume: bool = DEFAULTS['GATT']['PER_DEVICE_VOLUME']
    CONFIG_KEYS = MappingProxyType({
        'max_devices': ('APP.MAX_DEVICES', int),
        'secondary_max_connections': ('APP.SECONDARY_MAX_CONNECTIONS', int),
        'secondary_single_device_mode': ('APP.SECONDARY_SINGLE_DEVICE_MODE', bool),
        'secondary_single_device_max': ('APP.SECONDARY_SINGLE_DEVICE_MAX', int),
        'per_device_volume': ('GATT.PER_DEVICE_VOLUME', bool),
    })

    def __post_init__(self):
        for field_name, (key, hint) in self.CONFIG_KEYS.items():
            value = getattr(self, field_name)
            if hint is bool and type(value) is not bool:
                raise ValueError(f'{key} requires boolean')
            low = 1 if field_name == 'max_devices' else 0
            if hint is int and (type(value) is not int or not low <= value <= 16):
                raise ValueError(f'{key} requires integer {low}..16')

    @classmethod
    def from_config(cls, config):
        return cls(**{field: config.get(key, hint, None)
                      for field, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ApplicationRuntimeSettings:
    """Established application event, loop, exit and watchdog policy."""
    reconnect_enabled: bool = DEFAULTS['APP']['RECONNECT']
    reconn_secondary_enabled: bool = DEFAULTS['RECONN']['SECONDARY_ENABLED']
    gtk_enabled: bool = DEFAULTS['GTK']['ENABLED']
    main_loop_tick: float = DEFAULTS['APP']['MAIN_LOOP_TICK']
    exit_code_lock_failed: int = DEFAULTS['APP']['EXIT_CODE_LOCK_FAILED']
    exit_code_success: int = DEFAULTS['APP']['EXIT_CODE_SUCCESS']
    exit_code_startup_failed: int = DEFAULTS['APP']['EXIT_CODE_STARTUP_FAILED']
    exit_code_forced_shutdown: int = DEFAULTS['APP']['EXIT_CODE_FORCED_SHUTDOWN']
    shutdown_watchdog_timeout: float = DEFAULTS['APP']['SHUTDOWN_WATCHDOG_TIMEOUT']
    CONFIG_KEYS = MappingProxyType({
        'reconnect_enabled': ('APP.RECONNECT', bool),
        'reconn_secondary_enabled': ('RECONN.SECONDARY_ENABLED', bool),
        'gtk_enabled': ('GTK.ENABLED', bool),
        'main_loop_tick': ('APP.MAIN_LOOP_TICK', float),
        'exit_code_lock_failed': ('APP.EXIT_CODE_LOCK_FAILED', int),
        'exit_code_success': ('APP.EXIT_CODE_SUCCESS', int),
        'exit_code_startup_failed': ('APP.EXIT_CODE_STARTUP_FAILED', int),
        'exit_code_forced_shutdown': ('APP.EXIT_CODE_FORCED_SHUTDOWN', int),
        'shutdown_watchdog_timeout': ('APP.SHUTDOWN_WATCHDOG_TIMEOUT', float),
    })

    def __post_init__(self):
        import math
        import threading
        for field_name, (key, hint) in self.CONFIG_KEYS.items():
            value = getattr(self, field_name)
            if hint is bool and type(value) is not bool:
                raise ValueError(f'{key} requires boolean')
            if hint is int and (type(value) is not int or not 0 <= value <= 255):
                raise ValueError(f'{key} requires integer exit status 0..255')
            if hint is float:
                try:
                    finite = isinstance(value, (int, float)) and math.isfinite(value)
                except OverflowError:
                    finite = False
                if (isinstance(value, bool) or not finite or value > threading.TIMEOUT_MAX):
                    raise ValueError(f'{key} requires finite platform-sized seconds')
                if field_name == 'main_loop_tick' and not .01 <= value <= 30:
                    raise ValueError(f'{key} requires seconds .01..30')
                # Historical watchdog <= 0 disables it; preserve negative values.
                object.__setattr__(self, field_name, float(value))

    @classmethod
    def from_config(cls, config):
        return cls(**{field: config.get(key, hint, None)
                      for field, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ThreadSettings:
    """Daemon choice for explicit application workers, not executors or watchdog."""
    use_daemon_threads: bool = DEFAULTS['APP']['USE_DAEMON_THREADS']
    CONFIG_KEYS = MappingProxyType({
        'use_daemon_threads': ('APP.USE_DAEMON_THREADS', bool),
    })

    def __post_init__(self):
        if type(self.use_daemon_threads) is not bool:
            raise ValueError('APP.USE_DAEMON_THREADS requires boolean')

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.USE_DAEMON_THREADS', bool, None))

    @classmethod
    def capture(cls, source=None):
        if source is None:
            return cls()
        if isinstance(source, cls):
            return source
        return cls(source.use_daemon_threads)


class _WeakSettings:
    # Python 3.10-compatible weak references for owner-scoped runtime caches.
    __slots__ = ('__weakref__',)


@dataclass(frozen=True, slots=True)
class AshaReadinessWatchdogSettings:
    """Event-armed reader progress window; nonpositive retains immediate expiry."""
    timeout_qs: float = DEFAULTS['APP']['TIMEOUT_QS']

    def __post_init__(self):
        import math
        value = self.timeout_qs
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not math.isfinite(value)):
            raise ValueError('APP.TIMEOUT_QS requires finite numeric seconds')
        object.__setattr__(self, 'timeout_qs', float(value))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'timeout_qs', cls.__dataclass_fields__['timeout_qs'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.TIMEOUT_QS', float, None))


@dataclass(frozen=True, slots=True)
class AshaRestartSuppressionSettings:
    """Existing unexpected-death publication gate, not a cleanup bypass."""
    suppress_restart_during_partial: bool = DEFAULTS['APP']['SUPPRESS_RESTART_DURING_PARTIAL_RESTART']

    def __post_init__(self):
        if type(self.suppress_restart_during_partial) is not bool:
            raise ValueError('APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART requires boolean')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'suppress_restart_during_partial',
                           cls.__dataclass_fields__['suppress_restart_during_partial'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART', bool, None))


@dataclass(frozen=True, slots=True)
class ConnectionDispatchSettings:
    """Use the supplied shared loop for supported paths; not service ownership."""
    enable_async_loop: bool = DEFAULTS['APP']['ENABLE_ASYNC_LOOP']

    def __post_init__(self):
        if type(self.enable_async_loop) is not bool:
            raise ValueError('APP.ENABLE_ASYNC_LOOP requires boolean')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'enable_async_loop',
                           cls.__dataclass_fields__['enable_async_loop'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.ENABLE_ASYNC_LOOP', bool, None))


@dataclass(frozen=True, slots=True)
class ConnectorPreparationSettings:
    """Connector preparation gates; unknown housekeeping modes still skip."""
    allow_mac_replacement: bool = DEFAULTS['APP']['ALLOW_MAC_REPLACEMENT']
    pair_trust_all: bool = DEFAULTS['APP']['PAIR_TRUST_ALL']
    disable_discoverable_mode: str = DEFAULTS['BT']['DISABLE_DISCOVERABLE_MODE']
    pair_trust_macs: tuple[str, ...] = tuple(DEFAULTS['APP']['PAIR_TRUST_MACS'])
    CONFIG_KEYS = MappingProxyType({
        'allow_mac_replacement': ('APP.ALLOW_MAC_REPLACEMENT', bool),
        'pair_trust_all': ('APP.PAIR_TRUST_ALL', bool),
        'disable_discoverable_mode': ('BT.DISABLE_DISCOVERABLE_MODE', str),
        'pair_trust_macs': ('APP.PAIR_TRUST_MACS', list),
    })

    def __post_init__(self):
        if type(self.allow_mac_replacement) is not bool:
            raise ValueError('APP.ALLOW_MAC_REPLACEMENT requires boolean')
        if type(self.pair_trust_all) is not bool:
            raise ValueError('APP.PAIR_TRUST_ALL requires boolean')
        if not isinstance(self.disable_discoverable_mode, str):
            raise ValueError('BT.DISABLE_DISCOVERABLE_MODE requires string')
        import re
        macs, mac_pattern = self.pair_trust_macs, DEFAULTS['REGEX']['MAC_PATTERN']
        if not isinstance(macs, (list, tuple)) or any(
                not isinstance(m, str) or not re.fullmatch(mac_pattern, m) for m in macs):
            raise ValueError('APP.PAIR_TRUST_MACS requires a list of MAC addresses XX:XX:XX:XX:XX:XX')
        object.__setattr__(self, 'pair_trust_macs', tuple(m.upper() for m in macs))

    def pair_trust_allowed(self, mac: str) -> bool:
        """PAIR_TRUST_ALL applies to `mac` (empty allowlist = every device)."""
        return self.pair_trust_all and (not self.pair_trust_macs or mac.upper() in self.pair_trust_macs)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ConnectionFailureRemovalSettings:
    """Existing eligible failure cleanup gate; false preserves device objects."""
    remove_on_timeout: bool = DEFAULTS['APP']['REMOVE_ON_TIMEOUT']

    def __post_init__(self):
        if type(self.remove_on_timeout) is not bool:
            raise ValueError('APP.REMOVE_ON_TIMEOUT requires boolean')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'remove_on_timeout',
                           cls.__dataclass_fields__['remove_on_timeout'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.REMOVE_ON_TIMEOUT', bool, None, cli_key='remove_on_timeout'))


@dataclass(frozen=True, slots=True)
class ConnectionRetrySettings:
    """Iteration count only; nonpositive retains the existing empty-loop behavior."""
    connect_max_retries: int = DEFAULTS['APP']['CONNECT_MAX_RETRIES']

    def __post_init__(self):
        import sys
        if (type(self.connect_max_retries) is not int
                or not -sys.maxsize - 1 <= self.connect_max_retries <= sys.maxsize):
            raise ValueError('APP.CONNECT_MAX_RETRIES requires a platform-sized integer')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'connect_max_retries',
                           cls.__dataclass_fields__['connect_max_retries'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.CONNECT_MAX_RETRIES', int, None))


@dataclass(frozen=True, slots=True)
class ConnectionAttemptBudgetSettings:
    """Sampled connector attempt budget and async wait margin, not global timeout."""
    connect_attempt_timeout: float
    async_timeout_buffer: float = DEFAULTS['APP']['CONNECT_ASYNC_TIMEOUT_BUFFER']
    CONFIG_KEYS = MappingProxyType({
        'connect_attempt_timeout': 'APP.CONNECT_ATTEMPT_TIMEOUT',
        'async_timeout_buffer': 'APP.CONNECT_ASYNC_TIMEOUT_BUFFER',
    })

    def __post_init__(self):
        import math
        import threading
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not math.isfinite(value) or not 0 <= value <= threading.TIMEOUT_MAX):
                raise ValueError(f'{key} requires finite nonnegative platform-sized seconds')
            object.__setattr__(self, name, float(value))
        if self.connect_attempt_timeout <= 0:
            raise ValueError('APP.CONNECT_ATTEMPT_TIMEOUT must be positive')
        if self.connect_attempt_timeout + self.async_timeout_buffer > threading.TIMEOUT_MAX:
            raise ValueError('APP.CONNECT_ATTEMPT_TIMEOUT + APP.CONNECT_ASYNC_TIMEOUT_BUFFER exceeds platform wait maximum')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(settings.connect_attempt_timeout,
                   getattr(settings, 'async_timeout_buffer', cls.__dataclass_fields__['async_timeout_buffer'].default))

    @classmethod
    def from_config(cls, config, *, sample=True):
        recipe = PersistentTimingRecipe.capture(config.get_cv('APP.CONNECT_ATTEMPT_TIMEOUT'))
        margin = config.get('APP.CONNECT_ASYNC_TIMEOUT_BUFFER', float, None)
        # Validate every choice/endpoint and the combined wait before sampling.
        for candidate in recipe.candidates():
            cls(candidate, margin)
        return cls(recipe.sample() if sample else recipe.candidates()[0], margin)


@dataclass(frozen=True, slots=True)
class ConnectionTimingSettings:
    """Existing connector-local waits; not a whole-operation deadline."""
    connect_proc_kill_wait: float = DEFAULTS['APP']['CONNECT_PROC_KILL_WAIT']
    pre_connect_poll_interval: float = DEFAULTS['APP']['PRE_CONNECT_POLL_INTERVAL']
    dbus_probe_timeout: float = DEFAULTS['APP']['DBUS_PROBE_TIMEOUT']
    LIMITS = MappingProxyType({
        'connect_proc_kill_wait': (0.0, 30.0),
        'pre_connect_poll_interval': (0.001, 1.0),
        'dbus_probe_timeout': (0.1, 60.0),
    })

    def __post_init__(self):
        import math
        for name, (minimum, maximum) in self.LIMITS.items():
            value = getattr(self, name)
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not math.isfinite(value) or not minimum <= value <= maximum):
                raise ValueError(f'APP.{name.upper()} requires finite seconds {minimum}..{maximum}')
            object.__setattr__(self, name, float(value))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.LIMITS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get('APP.' + name.upper(), float, None)
                      for name in cls.LIMITS})


@dataclass(frozen=True, slots=True)
class ConnectionTraceSettings:
    """Activity-age retention; not a connection deadline or capacity bound."""
    trace_stale_after: float = DEFAULTS['APP']['TRACE_STALE_AFTER']

    def __post_init__(self):
        import math
        value = self.trace_stale_after
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not math.isfinite(value) or value <= 0):
            raise ValueError('APP.TRACE_STALE_AFTER requires finite positive seconds')
        object.__setattr__(self, 'trace_stale_after', float(value))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'trace_stale_after',
                           cls.__dataclass_fields__['trace_stale_after'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.TRACE_STALE_AFTER', float, None))


@dataclass(frozen=True, slots=True)
class ConnectionDiagnosticSettings:
    """Diagnostic character limit, independent of protocol outcome classification."""
    connect_raw_snippet_chars: int = DEFAULTS['APP']['CONNECT_RAW_SNIPPET_CHARS']

    def __post_init__(self):
        value = self.connect_raw_snippet_chars
        if type(value) is not int or not 20 <= value <= 10000:
            raise ValueError('APP.CONNECT_RAW_SNIPPET_CHARS requires integer 20..10000')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'connect_raw_snippet_chars',
                           cls.__dataclass_fields__['connect_raw_snippet_chars'].default))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.CONNECT_RAW_SNIPPET_CHARS', int, None))


@dataclass(frozen=True, slots=True)
class ConnectionCooldownSettings:
    """Local failure bookkeeping; no change to connection outcome classification."""
    connect_failure_cooldown: float = DEFAULTS['APP']['CONNECT_FAILURE_COOLDOWN']
    connect_failure_cooldown_threshold: int = DEFAULTS['APP']['CONNECT_FAILURE_COOLDOWN_THRESHOLD']
    connect_failure_history_max: int = DEFAULTS['APP']['CONNECT_FAILURE_HISTORY_MAX']
    CONFIG_KEYS = MappingProxyType({
        'connect_failure_cooldown': ('APP.CONNECT_FAILURE_COOLDOWN', float),
        'connect_failure_cooldown_threshold': ('APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD', int),
        'connect_failure_history_max': ('APP.CONNECT_FAILURE_HISTORY_MAX', int),
    })

    def __post_init__(self):
        import math
        import threading
        value = self.connect_failure_cooldown
        if isinstance(value, bool):
            raise ValueError('APP.CONNECT_FAILURE_COOLDOWN requires seconds, not boolean')
        try:
            value = float(value)
        except (ValueError, TypeError, OverflowError) as exc:
            raise ValueError('APP.CONNECT_FAILURE_COOLDOWN requires finite seconds') from exc
        if not math.isfinite(value) or value > threading.TIMEOUT_MAX:
            raise ValueError('APP.CONNECT_FAILURE_COOLDOWN requires finite platform-sized seconds')
        object.__setattr__(self, 'connect_failure_cooldown', max(0.0, value))
        for name, maximum in (('connect_failure_cooldown_threshold', 100), ('connect_failure_history_max', 100000)):
            value = getattr(self, name)
            if type(value) is not int or not 1 <= value <= maximum:
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires integer 1..{maximum}')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        # Intentional historical direct-construction default, not registered 30s.
        values = {name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                  for name in cls.CONFIG_KEYS}
        values['connect_failure_cooldown'] = getattr(settings, 'connect_failure_cooldown', 0.0)
        return cls(**values)

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None,
                      cli_key='connect_failure_cooldown' if name == 'connect_failure_cooldown' else None)
                      for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ConnectionWorkerSettings:
    """Foreground semaphore and independent secondary executor capacity."""
    max_concurrent_connect_attempts: int = DEFAULTS['APP']['MAX_CONCURRENT_CONNECT_ATTEMPTS']
    semaphore_timeout: float = DEFAULTS['APP']['CONNECT_SEMAPHORE_TIMEOUT']
    pool_max_workers: int = DEFAULTS['APP']['RECONNECT_POOL_MAX_WORKERS']
    audio_start_pool_size: int = DEFAULTS['APP']['AUDIO_START_POOL_SIZE']
    post_connect_pool_size: int = DEFAULTS['APP']['POST_CONNECT_POOL_SIZE']
    audio_start_min_primary: int = DEFAULTS['APP']['AUDIO_START_MIN_PRIMARY']
    audio_start_min_secondary: int = DEFAULTS['APP']['AUDIO_START_MIN_SECONDARY']
    CONFIG_KEYS = MappingProxyType({
        'audio_start_pool_size': ('APP.AUDIO_START_POOL_SIZE', int),
        'post_connect_pool_size': ('APP.POST_CONNECT_POOL_SIZE', int),
        'audio_start_min_primary': ('APP.AUDIO_START_MIN_PRIMARY', int),
        'audio_start_min_secondary': ('APP.AUDIO_START_MIN_SECONDARY', int),
        'max_concurrent_connect_attempts': ('APP.MAX_CONCURRENT_CONNECT_ATTEMPTS', int),
        'semaphore_timeout': ('APP.CONNECT_SEMAPHORE_TIMEOUT', float),
        'pool_max_workers': ('APP.RECONNECT_POOL_MAX_WORKERS', int),
    })

    def __post_init__(self):
        import math
        import sys
        import threading
        for name, maximum in (('max_concurrent_connect_attempts', 32), ('pool_max_workers', sys.maxsize),
                              ('audio_start_pool_size', 32), ('post_connect_pool_size', 64)):
            value = getattr(self, name)
            if type(value) is not int or not 1 <= value <= maximum:
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires integer 1..{maximum}')
        for name in ('audio_start_min_primary', 'audio_start_min_secondary'):
            value = getattr(self, name)
            if type(value) is not int or not 0 <= value <= sys.maxsize:
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires integer 0..sys.maxsize')
        value = self.semaphore_timeout
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value)):
            raise ValueError('APP.CONNECT_SEMAPHORE_TIMEOUT requires finite nonnegative platform-sized seconds')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class HealthMonitorSettings:
    interval: float = DEFAULTS['APP']['HEALTH_CHECK_INTERVAL']
    join_timeout: float = DEFAULTS['APP']['HEALTH_JOIN_TIMEOUT']

    @classmethod
    def from_config(cls, config):
        return cls(interval=config.get('APP.HEALTH_CHECK_INTERVAL', float, None),
                   join_timeout=config.get('APP.HEALTH_JOIN_TIMEOUT', float, None))

    @classmethod
    def capture(cls, source):
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    def __post_init__(self):
        import math
        import threading
        for name in ('interval', 'join_timeout'):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not -threading.TIMEOUT_MAX <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
                raise ValueError(f'Health monitor {name} requires finite platform-sized seconds')
        # Historical interval <= 0 disables the service; do not turn it into
        # an immediate busy loop. A zero join allowance is nonblocking.
        if self.join_timeout < 0:
            raise ValueError('APP.HEALTH_JOIN_TIMEOUT must be nonnegative')


@dataclass(frozen=True, slots=True)
class BluetoothConnectorSettings:
    """Connector carrier built once in bootstrap (frozen).

    BluetoothConnector captures every field into validated profiles at
    construction. ``bt_cmd`` is stored as a tuple. The former
    ``bt_disconnect_cmd``/``bt_remove_cmd`` fields had no reader
    (BluetoothctlBackend owns BT.DISCONNECT_CMD/REMOVE_CMD) and were removed.
    """
    allow_mac_replacement: bool
    max_concurrent_connect_attempts: int
    connect_max_retries: int
    retry_delay: float
    connect_attempt_timeout: float
    use_dbus: bool
    enable_async_loop: bool
    bt_cmd: list[str]
    remove_on_timeout: bool
    pair_trust_all: bool
    disable_discoverable_mode: str
    pre_connect_delay: float
    reconnect_secondary_enabled: bool
    gatt_volume_sec_id: str
    bt_connect_marker: str
    bt_already_connected_marker: str
    bt_verify_cmd: str
    bt_connected_marker: str
    semaphore_timeout: float
    async_timeout_buffer: float
    # Defaulted (rather than a required field) so existing keyword
    # constructions of this dataclass -- production bootstrap.py, which
    # now passes it explicitly, and any test/minimal wiring that does not
    # -- both keep working.  See connector._attempt() for how it is used:
    # a `connect` response containing this marker means BlueZ already has
    # a Connect() call outstanding for this mac (ours or a prior one this
    # process issued and gave up waiting on), so the correct reaction is
    # to poll for the outcome, not to issue another `connect`.
    bt_in_progress_marker: str = DEFAULTS['BTP']['IN_PROGRESS_MARKER']
    # Captured with the positive and missing markers before resource creation.
    bt_connected_not_marker: str = DEFAULTS['BT']['CONNECTED_NOT_MARKER']
    # Per-mac connect-failure cooldown in seconds (2026-09-21 follow-up
    # to the slot-starvation incident: stale-RPA objects were re-dispatched
    # instantly after every failed connect, monopolising the device slots;
    # after a definitive failed attempt a mac now backs off for this
    # long -- scanner dispatch gate + connector pre-spawn gate, both after
    # the BlueZ adopt probe so a manual connection is still adopted).
    # 0.0 disables the mechanism; the dataclass default is 0.0 so tests
    # and minimal wiring keep the historical behavior -- production
    # bootstrap wires APP.CONNECT_FAILURE_COOLDOWN (DEFAULTS: 30.0).
    connect_failure_cooldown: float = 0.0  # Legacy direct-construction API; bootstrap injects configured policy.
    # Consecutive definitive failures that trigger the cooldown
    # (APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD).
    connect_failure_cooldown_threshold: int = DEFAULTS['APP']['CONNECT_FAILURE_COOLDOWN_THRESHOLD']
    # Bounded size of the per-mac failure-history map
    # (APP.CONNECT_FAILURE_HISTORY_MAX).
    connect_failure_history_max: int = DEFAULTS['APP']['CONNECT_FAILURE_HISTORY_MAX']
    # Grace wait between terminate and kill of a live `bluetoothctl
    # connect` client (APP.CONNECT_PROC_KILL_WAIT).
    connect_proc_kill_wait: float = DEFAULTS['APP']['CONNECT_PROC_KILL_WAIT']
    # Interruptible pre-connect delay poll step
    # (APP.PRE_CONNECT_POLL_INTERVAL).
    pre_connect_poll_interval: float = DEFAULTS['APP']['PRE_CONNECT_POLL_INTERVAL']
    # Bounded timeout for the authoritative D-Bus Connected probe
    # (APP.DBUS_PROBE_TIMEOUT).
    dbus_probe_timeout: float = DEFAULTS['APP']['DBUS_PROBE_TIMEOUT']
    # Fallback post-connect executor size when BluetoothManager does not
    # supply one (APP.POST_CONNECT_POOL_SIZE).
    post_connect_pool_size: int = DEFAULTS['APP']['POST_CONNECT_POOL_SIZE']
    # Raw output excerpt length in connect-retry log lines
    # (APP.CONNECT_RAW_SNIPPET_CHARS).
    connect_raw_snippet_chars: int = DEFAULTS['APP']['CONNECT_RAW_SNIPPET_CHARS']
    # bluetoothctl wording when the addressed Device1 object does not
    # exist -- terminal connect classification
    # (BTP.DEVICE_NOT_AVAILABLE_MARKER).
    device_not_available_marker: str = DEFAULTS['BTP']['DEVICE_NOT_AVAILABLE_MARKER']
    # bluetoothctl connect verb (BTP.CONNECT_CMD).
    bt_connect_cmd: str = DEFAULTS['BTP']['CONNECT_CMD']
    # Optional MAC allowlist for the pair_trust_all preparation
    # (APP.PAIR_TRUST_MACS); validated by ConnectorPreparationSettings.
    pair_trust_macs: tuple[str, ...] = tuple(DEFAULTS['APP']['PAIR_TRUST_MACS'])

    def __post_init__(self):
        if isinstance(self.bt_cmd, list):
            object.__setattr__(self, 'bt_cmd', tuple(self.bt_cmd))
        if isinstance(self.pair_trust_macs, list):
            object.__setattr__(self, 'pair_trust_macs', tuple(self.pair_trust_macs))


@dataclass(frozen=True, slots=True)
class DfuFilterSettings:
    filter_dfu: bool = DEFAULTS['APP']['FILTER_DFU']
    dfu_pattern: str = DEFAULTS['REGEX']['DFU_PATTERN']
    dfu_regex: object = field(init=False, repr=False)
    CONFIG_KEYS = MappingProxyType({'filter_dfu': 'APP.FILTER_DFU', 'dfu_pattern': 'REGEX.DFU_PATTERN'})

    def __post_init__(self):
        import re
        if type(self.filter_dfu) is not bool:
            raise ValueError('APP.FILTER_DFU requires boolean')
        if not isinstance(self.dfu_pattern, str) or not self.dfu_pattern:
            raise ValueError('REGEX.DFU_PATTERN requires nonempty regex text')
        try:
            compiled = re.compile(self.dfu_pattern)
        except re.error as exc:
            raise ValueError('REGEX.DFU_PATTERN requires valid Python regex') from exc
        object.__setattr__(self, 'dfu_regex', compiled)

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.FILTER_DFU', bool, None), config.get('REGEX.DFU_PATTERN', str, None))

    @classmethod
    def capture(cls, source=None):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls) if f.init})

    def rejects(self, name):
        return self.filter_dfu and self.dfu_regex.search(name) is not None


@dataclass(frozen=True, slots=True)
class BluetoothManagerSettings:
    """BluetoothManager carrier built once in bootstrap (frozen).

    BluetoothManager captures every field into validated profiles at
    construction. Lists, including nested command lists, are stored as tuples.
    The former adapter_path/ad_manager_iface/ad_thread_join_timeout copies
    duplicated (and, at shutdown, overrode) the validated AdvertisementSettings
    values, and were removed.
    """
    re_new_pattern: str
    re_chg_pattern: str
    re_mac_pattern: str
    re_device_pattern: str
    primary_devices: list[str]
    secondary_devices: list[str]
    volume_value: str
    volume_sec_value: str
    blacklist: list[str]
    use_dbus: bool
    init_commands: list[str]
    pair_init_commands: list[str]
    normal_agent_cmd: list[str]
    pairable_on_cmd: list[str]
    init_poll_interval: float
    powered_on_marker: str
    init_powered_timeout: float
    bluetoothctl_cmd: list[str]
    agent_off_cmd: list[str]
    power_off_cmd: list[str]
    pairable_off_cmd: list[str]
    reconn_secondary_enabled: bool
    reset_latency_on_reconnect: bool
    lat1_default: int
    lat2_default: int
    # Dedicated audio-start executor worker count
    # (APP.AUDIO_START_POOL_SIZE).
    audio_start_pool_size: int = DEFAULTS['APP']['AUDIO_START_POOL_SIZE']
    # Post-connect tail executor worker count
    # (APP.POST_CONNECT_POOL_SIZE).
    post_connect_pool_size: int = DEFAULTS['APP']['POST_CONNECT_POOL_SIZE']
    # Device-count thresholds that gate the combiner auto-start
    # (APP.AUDIO_START_MIN_PRIMARY / _MIN_SECONDARY).
    audio_start_min_primary: int = DEFAULTS['APP']['AUDIO_START_MIN_PRIMARY']
    audio_start_min_secondary: int = DEFAULTS['APP']['AUDIO_START_MIN_SECONDARY']
    # bluetoothctl subcommand that dumps controller state
    # (BT.SHOW_CMD).
    show_cmd: str = DEFAULTS['BT']['SHOW_CMD']
    trace_stale_after: float = DEFAULTS['APP']['TRACE_STALE_AFTER']
    filter_dfu: bool = DEFAULTS['APP']['FILTER_DFU']
    dfu_pattern: str = DEFAULTS['REGEX']['DFU_PATTERN']

    def __post_init__(self):
        for name in self.__dataclass_fields__:
            value = getattr(self, name)
            if isinstance(value, list):
                object.__setattr__(self, name, _freeze_lists(value))


@dataclass(frozen=True, slots=True)
class SessionModeSettings:
    """APP session-mode switches resolved once at bootstrap.

    Previously bootstrap resolved APP.LOUDNESS three times and the role flags
    twice (before and after BluetoothManager construction), and a value that
    failed boolean conversion silently became the registered default.
    """
    clean_state: bool
    pair_mode: bool
    disable_advertisement: bool
    reset_on_failure: bool
    loudness: bool
    primary_only: bool
    secondary_only: bool
    disconnect_on_exit: bool
    enable_bluetooth: bool
    manual_pairing: bool

    CONFIG_KEYS = MappingProxyType({
        'clean_state': 'APP.CLEAN_STATE',
        'pair_mode': 'APP.PAIR_MODE',
        'disable_advertisement': 'APP.DISABLE_ADVERTISEMENT',
        'reset_on_failure': 'APP.RESET_ON_FAILURE',
        'loudness': 'APP.LOUDNESS',
        'primary_only': 'APP.PRIMARY_ONLY',
        'secondary_only': 'APP.SECONDARY_ONLY',
        'disconnect_on_exit': 'APP.DISCONNECT_ON_EXIT',
        'enable_bluetooth': 'APP.ENABLE_BLUETOOTH',
        'manual_pairing': 'APP.MANUAL_PAIRING',
    })

    def __post_init__(self):
        for name, key in self.CONFIG_KEYS.items():
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{key} requires boolean')

    @property
    def mode_override(self):
        """Role restriction. When both role flags are true SECONDARY_ONLY wins,
        the documented precedence of the former setter order; it is now
        decided once instead of being overwritten after construction."""
        if self.secondary_only:
            return 'secondary_only'
        if self.primary_only:
            return 'primary_only'
        return None

    @classmethod
    def from_config(cls, config):
        # None fallback: a failed boolean conversion is rejected, not defaulted.
        return cls(**{name: config.get(key, bool, None) for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class AsyncLoopSettings:
    join_timeout: float = DEFAULTS['APP']['ASYNC_LOOP_JOIN_TIMEOUT']
    executor_join_timeout: float = DEFAULTS['APP']['ASYNC_EXECUTOR_JOIN_TIMEOUT']
    task_cancel_drain_timeout: float = DEFAULTS['APP']['ASYNC_TASK_CANCEL_DRAIN_TIMEOUT']

    def __post_init__(self):
        import math
        import threading
        value = self.join_timeout
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
            raise ValueError('APP.ASYNC_LOOP_JOIN_TIMEOUT requires finite nonnegative platform-sized seconds')
        value = self.executor_join_timeout
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
            raise ValueError('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT requires finite nonnegative platform-sized seconds')
        value = self.task_cancel_drain_timeout
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
            raise ValueError('APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT requires finite nonnegative platform-sized seconds')

    @classmethod
    def from_config(cls, config):
        return cls(config.get('APP.ASYNC_LOOP_JOIN_TIMEOUT', float, None),
                   config.get('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', float, None),
                   config.get('APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT', float, None))
