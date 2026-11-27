from ..catalog import CLI_ALIASES
from ..defaults import DEFAULTS
from ._common import PersistentTimingRecipe, _ResolvedSettings
from dataclasses import dataclass, field, fields
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class AudioTimingSettings:
    """Already-sampled combiner timing/cache policy; no live latency fields."""
    monitor_interval: float
    sink_wait_timeout: float
    sink_poll_interval: float
    sink_ttl: float
    join_timeout: float
    zombie_cleanup_interval: float
    default_sink_ttl: int
    CONFIG_KEYS = MappingProxyType({name: 'AUDIO.' + name.upper() for name in (
        'monitor_interval', 'sink_wait_timeout', 'sink_poll_interval', 'sink_ttl',
        'join_timeout', 'zombie_cleanup_interval', 'default_sink_ttl')})

    def __post_init__(self):
        import math
        import threading
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value)):
                raise ValueError(f'{key} requires finite nonnegative platform-sized seconds')
            if name in ('monitor_interval', 'sink_poll_interval') and value == 0:
                raise ValueError(f'{key} must be positive')
            if name == 'default_sink_ttl' and type(value) is not int:
                raise ValueError(f'{key} requires integer seconds')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name) for name in cls.CONFIG_KEYS})


@dataclass(frozen=True, slots=True)
class PacketLossSettings:
    enabled: bool = DEFAULTS['PL']['ENABLED']
    threshold: int = DEFAULTS['PL']['THRESHOLD']
    step: int = DEFAULTS['PL']['STEP']
    max_latency: int = DEFAULTS['PL']['MAX_LATENCY']
    reset_on_reconnect: bool = DEFAULTS['PL']['RESET_ON_RECONNECT']
    affect_sink: str = DEFAULTS['PL']['AFFECT_SINK']
    cooldown: float = DEFAULTS['PL']['COOLDOWN']
    history_size: int = DEFAULTS['PL']['HISTORY_SIZE']
    detection_mode: str = DEFAULTS['PL']['DETECTION_MODE']
    drift_limit: float = DEFAULTS['PL']['DRIFT_LIMIT']
    spike_threshold: float = DEFAULTS['PL']['SPIKE_THRESHOLD']
    spike_count: int = DEFAULTS['PL']['SPIKE_COUNT']
    reconnect_on_loss: bool = DEFAULTS['PL']['RECONNECT_ON_LOSS']
    reconnect_loss_count: int = DEFAULTS['PL']['RECONNECT_LOSS_COUNT']
    sustained_loss_seconds: float = DEFAULTS['PL']['SUSTAINED_LOSS_SECONDS']
    reconnect_when_maxed_out: bool = DEFAULTS['PL']['RECONNECT_WHEN_MAXED_OUT']
    reset_on_manual_adjust: bool = DEFAULTS['PL']['RESET_ON_MANUAL_ADJUST']

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    @classmethod
    def from_config(cls, config):
        values = {}
        for f in fields(cls):
            key = 'PL.' + f.name.upper()
            values[f.name] = config.get_cv(key) if f.name == 'cooldown' else config.get(key, f.type, None)
        return cls(**values)

    def __post_init__(self):
        import math
        import sys
        from ..loader import ConfigValue
        for name in ('enabled', 'reset_on_reconnect', 'reconnect_on_loss',
                     'reconnect_when_maxed_out', 'reset_on_manual_adjust'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'PL.{name.upper()} requires boolean')
        for name, low, high in (('threshold', 1, 100), ('step', 1, 500),
                                ('max_latency', 0, 500), ('history_size', 0, sys.maxsize),
                                ('spike_count', 0, 3), ('reconnect_loss_count', 1, sys.maxsize)):
            value = getattr(self, name)
            if type(value) is not int or not low <= value <= high:
                raise ValueError(f'PL.{name.upper()} requires integer in {low}..{high}')
        if self.affect_sink not in ('asha', 'bt', 'both'):
            raise ValueError('PL.AFFECT_SINK requires asha, bt or both')
        if self.detection_mode not in ('simple', 'drift_spike'):
            raise ValueError('PL.DETECTION_MODE requires simple or drift_spike')
        if self.detection_mode == 'drift_spike' and self.history_size < 2:
            raise ValueError('PL.HISTORY_SIZE must be >= 2 for drift_spike detection')
        for name in ('drift_limit', 'spike_threshold'):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, (float, int)) or value < 0:
                raise ValueError(f'PL.{name.upper()} requires finite nonnegative counter delta')
            try:
                finite = math.isfinite(value)
            except OverflowError:
                finite = False
            if not finite:
                raise ValueError(f'PL.{name.upper()} requires finite counter delta')
        seconds = self.sustained_loss_seconds
        if (isinstance(seconds, bool) or not isinstance(seconds, (float, int))
                or not math.isfinite(seconds) or not 0 <= seconds <= 86400):
            raise ValueError('PL.SUSTAINED_LOSS_SECONDS requires finite seconds in 0..86400')
        object.__setattr__(self, 'sustained_loss_seconds', float(seconds))
        cv = self.cooldown if isinstance(self.cooldown, ConfigValue) else ConfigValue(self.cooldown)
        if cv.rand_choices is not None:
            values = cv.rand_choices
            if not values:
                raise ValueError('PL.COOLDOWN requires nonempty random choices')
        elif cv.mode == 'random':
            values = (cv.rand_min, cv.rand_max)
            if cv.rand_min > cv.rand_max:
                raise ValueError('PL.COOLDOWN minimum exceeds maximum')
        else:
            values = (cv.static_val,)
        if any(isinstance(v, bool) or not isinstance(v, (int, float)) or not 0 <= v <= 300 for v in values):
            raise ValueError('PL.COOLDOWN requires finite seconds in 0..300 for every choice/endpoint')
        object.__setattr__(self, 'cooldown', float(cv.get()))


@dataclass(frozen=True, slots=True)
class AudioSettings:
    """Audio combiner carrier built once in bootstrap (frozen).

    AudioCombinerManager captures validated profiles from it (timing, pactl
    protocol, topology, latencies/save switch, pactl executable) and shares
    them with its sinks. List values are stored as tuples; validation stays
    with the profiles.
    """
    lat1: int
    lat2: int
    sink1: str
    sink2: str
    target1: str
    target2: str
    desc1: str
    desc2: str
    desc3: str
    comb: str
    chan1: str
    chan2: str
    pactl_cmd: str
    monitor_interval: float
    sink_wait_timeout: float
    sink_poll_interval: float
    sink_ttl: float
    join_timeout: float
    loopback_volume: str
    module_null_sink: str
    module_loopback: str
    module_combine_sink: str
    channel_map_left: str
    channel_map_right: str
    zombie_cleanup_interval: float
    default_sink_ttl: int
    pactl_load_module: list[str]
    pactl_unload_module: list[str]
    pactl_list_short_sinks: list[str]
    pactl_list_short_modules: list[str]
    pactl_get_default_sink: list[str]
    pactl_set_default_sink: list[str]
    pactl_get_sink_volume: list[str]
    pactl_set_sink_volume: list[str]
    pactl_sink_param_source: str
    pactl_sink_param_sink: str
    pactl_sink_param_latency_msec: str
    pactl_sink_param_volume: str
    pactl_sink_param_channel_map: str
    pactl_sink_param_sink_name: str
    pactl_sink_param_slaves: str
    pactl_sink_param_description: str
    pactl_sink_param_source_monitor_suffix: str
    pactl_sink_param_volume_suffix: str
    volume_percent: str  # regex pattern for parsing volume output
    save_on_apply: bool

    def __post_init__(self):
        for name in self.__dataclass_fields__:
            value = getattr(self, name)
            if isinstance(value, list):
                object.__setattr__(self, name, tuple(value))


@dataclass(frozen=True, slots=True)
class PactlProtocolSettings:
    """pactl subcommands, module names, module-argument names and the volume
    parser used by the audio combiner.

    Captured once by AudioCombinerManager and shared by its sinks; previously
    every pactl call read the mutable AudioSettings carrier and nothing was
    validated beyond "is a string/list".
    """
    load_module: tuple
    unload_module: tuple
    list_short_sinks: tuple
    list_short_modules: tuple
    get_default_sink: tuple
    set_default_sink: tuple
    get_sink_volume: tuple
    set_sink_volume: tuple
    module_null_sink: str
    module_loopback: str
    module_combine_sink: str
    param_source: str
    param_sink: str
    param_latency_msec: str
    param_volume: str
    param_channel_map: str
    param_sink_name: str
    param_slaves: str
    param_description: str
    source_monitor_suffix: str
    volume_suffix: str
    volume_percent: object  # compiled pattern; group 1 is the volume value

    # field -> (key, AudioSettings attribute)
    CONFIG_KEYS = MappingProxyType({
        'load_module': ('AUDIO.PACTL_LOAD_MODULE', 'pactl_load_module'),
        'unload_module': ('AUDIO.PACTL_UNLOAD_MODULE', 'pactl_unload_module'),
        'list_short_sinks': ('AUDIO.PACTL_LIST_SHORT_SINKS', 'pactl_list_short_sinks'),
        'list_short_modules': ('AUDIO.PACTL_LIST_SHORT_MODULES', 'pactl_list_short_modules'),
        'get_default_sink': ('AUDIO.PACTL_GET_DEFAULT_SINK', 'pactl_get_default_sink'),
        'set_default_sink': ('AUDIO.PACTL_SET_DEFAULT_SINK', 'pactl_set_default_sink'),
        'get_sink_volume': ('AUDIO.PACTL_GET_SINK_VOLUME', 'pactl_get_sink_volume'),
        'set_sink_volume': ('AUDIO.PACTL_SET_SINK_VOLUME', 'pactl_set_sink_volume'),
        'module_null_sink': ('AUDIO.MODULE_NULL_SINK', 'module_null_sink'),
        'module_loopback': ('AUDIO.MODULE_LOOPBACK', 'module_loopback'),
        'module_combine_sink': ('AUDIO.MODULE_COMBINE_SINK', 'module_combine_sink'),
        'param_source': ('AUDIO.PACTL_SINK_PARAM_SOURCE', 'pactl_sink_param_source'),
        'param_sink': ('AUDIO.PACTL_SINK_PARAM_SINK', 'pactl_sink_param_sink'),
        'param_latency_msec': ('AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC', 'pactl_sink_param_latency_msec'),
        'param_volume': ('AUDIO.PACTL_SINK_PARAM_VOLUME', 'pactl_sink_param_volume'),
        'param_channel_map': ('AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP', 'pactl_sink_param_channel_map'),
        'param_sink_name': ('AUDIO.PACTL_SINK_PARAM_SINK_NAME', 'pactl_sink_param_sink_name'),
        'param_slaves': ('AUDIO.PACTL_SINK_PARAM_SLAVES', 'pactl_sink_param_slaves'),
        'param_description': ('AUDIO.PACTL_SINK_PARAM_DESCRIPTION', 'pactl_sink_param_description'),
        'source_monitor_suffix': ('AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX',
                                  'pactl_sink_param_source_monitor_suffix'),
        'volume_suffix': ('AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX', 'pactl_sink_param_volume_suffix'),
        'volume_percent': ('REGEX.VOLUME_PERCENT', 'volume_percent'),
    })
    # pactl joins module arguments with spaces and splits them on '=', so a
    # name must be one token without '='; module names likewise one token.
    TOKEN = r'[A-Za-z0-9_.\-]+'

    def __post_init__(self):
        import re
        for name, (key, _attr) in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if name == 'volume_percent':
                if isinstance(value, str):
                    try:
                        value = re.compile(value)
                    except re.error as exc:
                        raise ValueError(f'{key} is not a valid regular expression: {exc}') from None
                if not isinstance(value, re.Pattern) or value.groups < 1:
                    raise ValueError(f'{key} requires a regular expression with capture group 1 (the volume)')
                object.__setattr__(self, name, value)
            elif name in ('module_null_sink', 'module_loopback', 'module_combine_sink') or name.startswith('param_'):
                if not isinstance(value, str) or re.fullmatch(self.TOKEN, value) is None:
                    raise ValueError(f'{key} requires one token of letters, digits, "_", "." or "-"')
            elif name == 'source_monitor_suffix':
                # Empty would make the loopback read the null sink itself, not its monitor.
                if not isinstance(value, str) or re.fullmatch(self.TOKEN, value) is None:
                    raise ValueError(f'{key} requires a nonempty suffix of letters, digits, "_", "." or "-"')
            elif name == 'volume_suffix':
                # Empty is allowed (the captured value is then passed as-is).
                if not isinstance(value, str) or re.fullmatch(r'[A-Za-z0-9%.\-]{0,8}', value) is None:
                    raise ValueError(f'{key} requires at most 8 characters of letters, digits, "%", "." or "-"')
            else:
                if (not isinstance(value, (list, tuple)) or not value
                        or any(not isinstance(a, str) or not a.strip() or '\0' in a for a in value)):
                    raise ValueError(f'{key} requires a nonempty list of nonblank pactl arguments without NUL')
                object.__setattr__(self, name, tuple(value))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, attr) for name, (_key, attr) in cls.CONFIG_KEYS.items()})

    @classmethod
    def from_config(cls, config):
        values = {}
        for name, (key, _attr) in cls.CONFIG_KEYS.items():
            section, option = key.split('.')
            default = DEFAULTS[section][option]
            # None fallback: a failed conversion is rejected, not defaulted.
            values[name] = config.get(key, type(default), None)
        return cls(**values)


@dataclass(frozen=True, slots=True)
class AudioTopologySettings:
    """Sink names, targets, descriptions, routing and loopback arguments of the
    audio combiner.

    pactl joins module arguments with spaces and the server splits them again
    (PulseAudio pa_modargs, PipeWire module_args_add_props), so every value that
    lands in an unquoted argument must be one whitespace-free token. Descriptions
    are sent quoted (sink_properties="<key>='<desc>'") and therefore may contain
    spaces but not quotes or backslashes.
    """
    sink1: str
    sink2: str
    comb: str
    target1: str
    target2: str
    desc1: str
    desc2: str
    desc3: str
    chan1: str
    chan2: str
    loopback_volume: str
    channel_map_left: str
    channel_map_right: str

    CONFIG_KEYS = MappingProxyType({
        'sink1': 'AUDIO.SINK1', 'sink2': 'AUDIO.SINK2', 'comb': 'AUDIO.COMB',
        'target1': 'AUDIO.TARGET1', 'target2': 'AUDIO.TARGET2',
        'desc1': 'AUDIO.DESC1', 'desc2': 'AUDIO.DESC2', 'desc3': 'AUDIO.DESC3',
        'chan1': 'AUDIO.CHAN1', 'chan2': 'AUDIO.CHAN2',
        'loopback_volume': 'AUDIO.LOOPBACK_VOLUME',
        'channel_map_left': 'AUDIO.CHANNEL_MAP_LEFT', 'channel_map_right': 'AUDIO.CHANNEL_MAP_RIGHT',
    })
    CHANNELS = ('both', 'left', 'right')
    # PulseAudio pa_namereg_is_valid_name character set (names we create).
    CREATED_NAME = r'[A-Za-z0-9_.\-]{1,128}'
    # Existing server sink: any whitespace/quote/backslash/control-free token.
    TARGET_NAME = r'[^\s\'"\\\x00-\x1f\x7f]{1,255}'
    DESCRIPTION = r'[^\'"\\\x00-\x1f\x7f]{1,128}'
    # Empty means "do not pass the volume argument" (the default).
    LOOPBACK_VOLUME = r'(?:[A-Za-z0-9.%+\-]{1,16})?'
    CHANNEL_MAP = r'[a-z0-9\-]+(?:,[a-z0-9\-]+){0,31}'

    def __post_init__(self):
        import re
        rules = {
            'sink1': (self.CREATED_NAME, 'a sink name of 1..128 letters, digits, "_", "." or "-"'),
            'sink2': (self.CREATED_NAME, 'a sink name of 1..128 letters, digits, "_", "." or "-"'),
            'comb': (self.CREATED_NAME, 'a sink name of 1..128 letters, digits, "_", "." or "-"'),
            'target1': (self.TARGET_NAME, 'an existing sink name without whitespace, quotes, backslash or control characters'),
            'target2': (self.TARGET_NAME, 'an existing sink name without whitespace, quotes, backslash or control characters'),
            'desc1': (self.DESCRIPTION, '1..128 characters without quotes, backslash or control characters'),
            'desc2': (self.DESCRIPTION, '1..128 characters without quotes, backslash or control characters'),
            'desc3': (self.DESCRIPTION, '1..128 characters without quotes, backslash or control characters'),
            'loopback_volume': (self.LOOPBACK_VOLUME, 'empty (argument omitted) or 1..16 of letters, digits, ".", "%", "+" or "-"'),
            'channel_map_left': (self.CHANNEL_MAP, '1..32 comma-separated channel positions of a-z, 0-9 and "-"'),
            'channel_map_right': (self.CHANNEL_MAP, '1..32 comma-separated channel positions of a-z, 0-9 and "-"'),
        }
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if name in ('chan1', 'chan2'):
                if not isinstance(value, str) or value not in self.CHANNELS:
                    raise ValueError(f'{key} requires one of both, left, right')
                continue
            pattern, text = rules[name]
            if not isinstance(value, str) or re.fullmatch(pattern, value) is None:
                raise ValueError(f'{key} requires {text}')
            if name.startswith('desc') and not value.strip():
                raise ValueError(f'{key} requires {text}')
        created = {'sink1': self.sink1, 'sink2': self.sink2, 'comb': self.comb}
        seen = {}
        for name, value in created.items():
            if value in seen:
                raise ValueError(f'{self.CONFIG_KEYS[name]} must differ from {self.CONFIG_KEYS[seen[value]]} '
                                 '(each created sink needs its own name)')
            seen[value] = name
        for name, value in created.items():
            if value in (self.target1, self.target2):
                raise ValueError(f'{self.CONFIG_KEYS[name]} must differ from AUDIO.TARGET1 and AUDIO.TARGET2 '
                                 '(a loopback into its own sink would feed back)')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name) for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        # None fallback (topology): a failed conversion is rejected, not defaulted.
        return cls(**{name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class AudioSessionSettings:
    """Audio switches and configured (startup/reset) latencies.

    Resolved once in bootstrap. lat1/lat2 are the configured latencies: they
    seed RuntimeState, the lock state, the combiner, the reconnect reset and the
    GTK Reset button. The *running* latency is separate and changes live through
    set_latencies (GTK Apply, packet-loss adjustment, reconnect reset); that
    path is what the 'live' classification of AUDIO.LAT1/LAT2 refers to.
    """
    enabled: bool
    lat1: int
    lat2: int
    save_on_apply: bool
    reset_latency_on_reconnect: bool

    CONFIG_KEYS = MappingProxyType({
        'enabled': ('AUDIO.ENABLED', bool),
        'lat1': ('AUDIO.LAT1', int),
        'lat2': ('AUDIO.LAT2', int),
        'save_on_apply': ('AUDIO.SAVE_ON_APPLY', bool),
        'reset_latency_on_reconnect': ('AUDIO.RESET_LATENCY_ON_RECONNECT', bool),
    })
    # Same bounds as the schema and the lock-state restoration.
    LATENCY_MIN = 0
    LATENCY_MAX = 500

    @classmethod
    def valid_latency(cls, value) -> bool:
        return type(value) is int and cls.LATENCY_MIN <= value <= cls.LATENCY_MAX

    @classmethod
    def check_latency(cls, key, value):
        if not cls.valid_latency(value):
            raise ValueError(f'{key} requires an integer {cls.LATENCY_MIN}..{cls.LATENCY_MAX}')
        return value

    def __post_init__(self):
        for name, (key, kind) in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if kind is bool:
                if type(value) is not bool:
                    raise ValueError(f'{key} requires boolean')
            else:
                self.check_latency(key, value)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name) for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        # None fallback (audio session): a failed conversion is rejected, not defaulted.
        return cls(**{name: config.get(key, kind, None) for name, (key, kind) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class AudioCleanupSettings:
    pactl_cmd: str = DEFAULTS['AUDIO']['PACTL_CMD']
    pactl_unload_module: tuple[str, ...] = tuple(DEFAULTS['AUDIO']['PACTL_UNLOAD_MODULE'])
    cleanup_command_timeout: float = DEFAULTS['LOCK']['CLEANUP_COMMAND_TIMEOUT']

    @staticmethod
    def check_pactl_cmd(value):
        # Shared with the audio combiner and its sinks.
        if not isinstance(value, str) or not value or '\0' in value:
            raise ValueError('AUDIO.PACTL_CMD must be a nonempty executable without NUL')
        return value

    def __post_init__(self):
        import math
        self.check_pactl_cmd(self.pactl_cmd)
        args = self.pactl_unload_module
        if not isinstance(args, (list, tuple)) or not args or not args[0] or any(not isinstance(v, str) or '\0' in v for v in args):
            raise ValueError('AUDIO.PACTL_UNLOAD_MODULE must be nonempty argv without NUL')
        object.__setattr__(self, 'pactl_unload_module', tuple(args))
        timeout = self.cleanup_command_timeout
        if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not math.isfinite(timeout) or timeout < .001:
            raise ValueError('LOCK.CLEANUP_COMMAND_TIMEOUT must be finite seconds >= 0.001')

    @classmethod
    def from_lock_settings(cls, settings):
        return cls(**{f.name: getattr(settings, f.name, f.default) for f in fields(cls)})


@dataclass(frozen=True, slots=True)
class PersistentTextSettings(_ResolvedSettings):
    """Supported text/framing profile; never silently rewrite an input command."""
    SECTION = 'PP'
    encoding: str = DEFAULTS['PP']['ENCODING']
    decode_errors: str = DEFAULTS['PP']['DECODE_ERRORS']
    response_delimiter: str = DEFAULTS['PP']['RESPONSE_DELIMITER']
    command_terminator: str = DEFAULTS['PP']['COMMAND_TERMINATOR']
    decoder_factory: object = field(init=False, repr=False, compare=False)

    def __post_init__(self):
        import codecs
        try:
            codec = codecs.lookup(self.encoding)
        except (LookupError, TypeError) as exc:
            raise ValueError('PP.ENCODING must name a supported text codec') from exc
        if codec.name not in ('utf-8', 'ascii', 'iso8859-1'):
            raise ValueError('PP.ENCODING supports utf-8, ascii or iso8859-1 only')
        object.__setattr__(self, 'encoding', codec.name)
        object.__setattr__(self, 'decoder_factory', codecs.getincrementaldecoder(codec.name))
        if self.decode_errors not in ('strict', 'replace', 'ignore'):
            raise ValueError('PP.DECODE_ERRORS must be strict, replace or ignore')
        for name in ('response_delimiter', 'command_terminator'):
            if getattr(self, name) not in ('\n', '\r\n'):
                raise ValueError(f'PP.{name.upper()} must be LF or CRLF')

    @classmethod
    def from_config(cls, config):
        return cls(**{f.name: config.get('PP.' + f.name.upper(), str,
                     DEFAULTS['PP'][f.name.upper()]) for f in fields(cls) if f.init})


@dataclass(frozen=True, slots=True)
class PersistentProcessSettings:
    buf_size: int
    close_fds: bool
    drain_timeout: float
    select_timeout: float
    read_timeout: float
    send_sleep: float
    terminate_wait: float
    max_lines: int
    drain_max_lines: int
    pre_send_drain: float
    read_buf_size: int
    text: PersistentTextSettings

    # Existing wrapper domains plus a finite, nonnegative pre-send drain.
    # Shared with preflight; this metadata must not be mutable through a profile.
    TIMING_DOMAINS = MappingProxyType({
        'drain_timeout': (.01, 10.), 'select_timeout': (.01, 10.),
        'read_timeout': (.01, 10.), 'send_sleep': (0., 10.),
        'terminate_wait': (0., 30.), 'pre_send_drain': (0., None),
    })
    WRAPPERS = frozenset(TIMING_DOMAINS) - {'pre_send_drain'}

    def __post_init__(self):
        import sys
        for name in self.TIMING_DOMAINS:
            self.validate_timing(name, getattr(self, name))
        for name, minimum in (('buf_size', -1), ('read_buf_size', 1), ('max_lines', 0), ('drain_max_lines', 0)):
            value = getattr(self, name)
            if type(value) is not int or not minimum <= value <= sys.maxsize:
                raise ValueError(f'PP.{name.upper()} must be an integer in {minimum}..{sys.maxsize}')
        if type(self.close_fds) is not bool:
            raise ValueError('PP.CLOSE_FDS must be boolean')
        if not isinstance(self.text, PersistentTextSettings):
            raise ValueError('Persistent process requires a validated text profile')

    @classmethod
    def validate_timing(cls, name, value):
        import math
        minimum, maximum = cls.TIMING_DOMAINS[name]
        if (isinstance(value, bool) or not isinstance(value, (float, int)) or
            not math.isfinite(value) or value < minimum or (maximum is not None and value > maximum)):
            raise ValueError(f'PP.{name.upper()} outside finite domain {minimum}..{maximum}')

    @classmethod
    def from_config(cls, config):
        return PersistentProcessTemplate.from_config(config).sample()


@dataclass(frozen=True, slots=True)
class PersistentProcessTemplate:
    """Pool-lifetime sources, with existing per-child timing sampling semantics."""
    scalars: tuple
    timings: tuple
    text: PersistentTextSettings

    def __post_init__(self):
        scalars = tuple((name, value) for name, value in self.scalars)
        timings = tuple((name, value) for name, value in self.timings)
        names = {f.name for f in fields(PersistentProcessSettings)} - {'text'}
        if (len(scalars) + len(timings) != len(names)
                or {name for name, _ in scalars} != names - PersistentProcessSettings.WRAPPERS
                or {name for name, _ in timings} != PersistentProcessSettings.WRAPPERS):
            raise ValueError('Persistent template must contain exactly the supported fields')
        representatives = dict(scalars)
        for name, recipe in timings:
            if not isinstance(recipe, PersistentTimingRecipe):
                raise ValueError('Persistent template requires immutable timing recipes')
            for candidate in recipe.candidates():
                PersistentProcessSettings.validate_timing(name, candidate)
            representatives[name] = recipe.candidates()[0]
        # Validate scalar/text fields without drawing random values.
        PersistentProcessSettings(**representatives, text=self.text)
        object.__setattr__(self, 'scalars', scalars)
        object.__setattr__(self, 'timings', timings)

    def sample(self):
        return PersistentProcessSettings(**dict(self.scalars),
            **{name: recipe.sample() for name, recipe in self.timings}, text=self.text)

    @classmethod
    def from_config(cls, config):
        scalars, timings = [], []
        for f in fields(PersistentProcessSettings):
            if f.name == 'text':
                continue
            key = 'PP.' + f.name.upper()
            if f.name in PersistentProcessSettings.WRAPPERS:
                timings.append((f.name, PersistentTimingRecipe.capture(
                    config.get_cv(key, cli_key=CLI_ALIASES.get(key)))))
            else:
                scalars.append((f.name, config.get(key, type(DEFAULTS['PP'][f.name.upper()]),
                    None, cli_key=CLI_ALIASES.get(key))))
        return cls(tuple(scalars), tuple(timings), PersistentTextSettings.from_config(config))
