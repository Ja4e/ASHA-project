from ..defaults import DEFAULTS
from ._common import DBUS_REPLY_TIMEOUT_MAX, _ResolvedSettings, _check_argv, _check_path, _check_text_list, _seconds_in
from .app import _WeakSettings
from collections.abc import Mapping
from dataclasses import dataclass, field, fields
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class LogSetupSettings:
    """Logging initialization policy; never reconfigures existing handlers live."""
    debug: bool = DEFAULTS['APP']['DEBUG']
    format: str = DEFAULTS['LOG']['FORMAT']
    date_format: str = DEFAULTS['LOG']['DATE_FORMAT']
    CONFIG_KEYS = MappingProxyType({
        'debug': ('APP.DEBUG', bool),
        'format': ('LOG.FORMAT', str),
        'date_format': ('LOG.DATE_FORMAT', str),
    })

    def __post_init__(self):
        import logging
        if type(self.debug) is not bool:
            raise ValueError('APP.DEBUG requires boolean')
        for name in ('format', 'date_format'):
            if not isinstance(getattr(self, name), str):
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires string')
        # LazyLogger supplies standard LogRecord attributes only (its extra
        # context is appended to message), so unknown record fields are unsafe.
        try:
            formatter = logging.Formatter(self.format, datefmt=self.date_format)
            record = logging.LogRecord('validation', logging.INFO, __file__, 1,
                                       'message', (), None)
            formatter.format(record)
        except (ValueError, TypeError, KeyError, OverflowError) as exc:
            raise ValueError(f'LOG.FORMAT / LOG.DATE_FORMAT cannot format a standard log record: {exc}') from exc

    @classmethod
    def from_config(cls, config):
        if isinstance(config, cls):
            return config
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class LogColorSettings:
    """Immutable symbolic colors; unsupported names retain the no-color fallback."""
    CONFIG_KEYS = MappingProxyType({
        **{role: 'LOG.COLOR_' + role for role in (
            'INFO', 'WARN', 'ERR', 'DEBUG', 'CONFIG', 'ASHA', 'GATT', 'AUDIO',
            'RECONN', 'DELAY', 'GTK', 'PKTLOSS')},
        **{role: 'LOG.' + role for role in (
            'COLOR_CONN_SUCCESS', 'COLOR_CONN_ERROR', 'COLOR_CONN_WARNING', 'COLOR_CONN_INFO',
            'COLOR_DEV_PRIMARY', 'COLOR_DEV_SECONDARY', 'COLOR_DEV_DEVICE')},
    })
    colors: Mapping[str, str] = field(default_factory=lambda: {
        role: DEFAULTS['LOG'][key.split('.')[1]] for role, key in LogColorSettings.CONFIG_KEYS.items()})

    def __post_init__(self):
        if not isinstance(self.colors, Mapping):
            raise ValueError('Log colors require a mapping')
        copied = dict(self.colors)
        for role, value in copied.items():
            if role not in self.CONFIG_KEYS or not isinstance(value, str):
                raise ValueError(f'{self.CONFIG_KEYS.get(role, "LOG colors")} requires a string for a known role')
        object.__setattr__(self, 'colors', MappingProxyType(copied))

    @classmethod
    def from_config(cls, config):
        if isinstance(config, cls):
            return config
        return cls({role: config.get(key, str, None, cli_key=key.split('.')[1].lower())
                    for role, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class LockHandoffSettings:
    """Environment names of the inherited-lock handoff consumed by acquire().

    acquire() removes both names from os.environ and considers the handoff only
    when both were set. The path value is not compared: the descriptor must refer
    to this instance's own lock path (same st_dev/st_ino) and must hold, or be able
    to take, the exclusive flock. Nothing in this application sets these names;
    only an external launcher can produce the handoff.
    """
    env_lock_fd_key: str = DEFAULTS['ENV']['LOCK_FD_KEY']
    env_lock_path_key: str = DEFAULTS['ENV']['LOCK_PATH_KEY']
    CONFIG_KEYS = MappingProxyType({
        'env_lock_fd_key': ('ENV.LOCK_FD_KEY', str),
        'env_lock_path_key': ('ENV.LOCK_PATH_KEY', str)})

    def __post_init__(self):
        for name, (key, _hint) in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            # An empty name used to become the canonical name silently.
            if not isinstance(value, str) or not value or '\0' in value or '=' in value:
                raise ValueError(f'{key} requires a nonempty environment name without NUL or =')
        if self.env_lock_fd_key == self.env_lock_path_key:
            raise ValueError('ENV.LOCK_FD_KEY and ENV.LOCK_PATH_KEY must name different environment '
                             'variables: acquire() removes both and needs both present')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ThreadRoleSettings:
    """Immutable diagnostic labels, not thread ownership or scheduling policy."""
    role_map: Mapping[str, str] = field(default_factory=lambda: dict(DEFAULTS['SNAP']['THREAD_ROLE_MAP']))
    gatt_seq_prefix: str = DEFAULTS['SNAP']['GATT_SEQ_PREFIX']
    gatt_seq_role: str = DEFAULTS['SNAP']['GATT_SEQ_ROLE']
    pool_executor_prefix: str = DEFAULTS['SNAP']['POOL_EXECUTOR_PREFIX']
    pool_executor_role: str = DEFAULTS['SNAP']['POOL_EXECUTOR_ROLE']
    empty_name_role: str = DEFAULTS['SNAP']['EMPTY_NAME_ROLE']
    unclassified_role: str = DEFAULTS['SNAP']['UNCLASSIFIED_ROLE']
    CONFIG_KEYS = MappingProxyType({
        'role_map': ('SNAP.THREAD_ROLE_MAP', dict),
        'gatt_seq_prefix': ('SNAP.GATT_SEQ_PREFIX', str),
        'gatt_seq_role': ('SNAP.GATT_SEQ_ROLE', str),
        'pool_executor_prefix': ('SNAP.POOL_EXECUTOR_PREFIX', str),
        'pool_executor_role': ('SNAP.POOL_EXECUTOR_ROLE', str),
        'empty_name_role': ('SNAP.EMPTY_NAME_ROLE', str),
        'unclassified_role': ('SNAP.UNCLASSIFIED_ROLE', str),
    })

    def __post_init__(self):
        if not isinstance(self.role_map, Mapping):
            raise ValueError('SNAP.THREAD_ROLE_MAP requires a mapping')
        # Preserve the existing direct classifier's string conversion of map data.
        object.__setattr__(self, 'role_map', MappingProxyType({
            str(key): str(value) for key, value in self.role_map.items()}))
        for name, (key, hint) in self.CONFIG_KEYS.items():
            if hint is dict:
                continue
            value = getattr(self, name)
            if not isinstance(value, str):
                raise ValueError(f'{key} requires string')
            # Preserve historical empty-string fallback, captured only once.
            if not value:
                object.__setattr__(self, name, DEFAULTS['SNAP'][key.split('.')[1]])

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class DeviceListEnvironmentSettings:
    """Absolute compatibility names captured by the configuration loader."""
    primary_name: str = DEFAULTS['ENV']['PRI_O_KEY']
    secondary_name: str = DEFAULTS['ENV']['SEC_O_KEY']
    CONFIG_KEYS = MappingProxyType({'primary_name': 'ENV.PRI_O_KEY',
                                   'secondary_name': 'ENV.SEC_O_KEY'})
    DEVICE_KEYS = MappingProxyType({'APP.PRIMARY_DEVICES': 'primary_name',
                                   'APP.SECONDARY_DEVICES': 'secondary_name'})

    def __post_init__(self):
        for field_name, key in self.CONFIG_KEYS.items():
            value = getattr(self, field_name)
            if (not isinstance(value, str) or not value or value != value.strip()
                    or '\0' in value or '=' in value):
                raise ValueError(f'{key} requires a nonempty environment name without NUL, = or surrounding whitespace')

    @classmethod
    def from_loader(cls, loader):
        values = {}
        for field_name, key in cls.CONFIG_KEYS.items():
            raw = loader.get_raw(key)
            values[field_name] = cls.__dataclass_fields__[field_name].default if raw is None else raw
        return cls(**values)

    @classmethod
    def from_config(cls, config):
        return cls(**{field: config.get(key, str, None) for field, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class HelperTextSettings:
    """Codec for one-shot helper-command output (CMD.ENCODING / CMD.DECODE_ERRORS).

    ``popen_kwargs()`` is empty for the historical locale/strict pair, so the
    default subprocess calls are unchanged; otherwise it adds encoding/errors.
    """
    encoding: str = DEFAULTS['CMD']['ENCODING']
    decode_errors: str = DEFAULTS['CMD']['DECODE_ERRORS']

    CONFIG_KEYS = MappingProxyType({'encoding': 'CMD.ENCODING', 'decode_errors': 'CMD.DECODE_ERRORS'})
    ERROR_HANDLERS = ('strict', 'ignore', 'replace', 'backslashreplace', 'surrogateescape')

    def __post_init__(self):
        import codecs
        if not isinstance(self.encoding, str):
            raise ValueError('CMD.ENCODING requires a codec name or empty text')
        if self.encoding:
            try:
                info = codecs.lookup(self.encoding)
            except LookupError as exc:
                raise ValueError(f'CMD.ENCODING names no Python codec: {self.encoding!r}') from exc
            try:
                'a'.encode(info.name) and b'a'.decode(info.name)
            except (LookupError, TypeError, ValueError) as exc:
                raise ValueError(f'CMD.ENCODING must be a text codec, not {self.encoding!r}') from exc
            if not getattr(info, '_is_text_encoding', True):
                raise ValueError(f'CMD.ENCODING must be a text codec, not {self.encoding!r}')
            object.__setattr__(self, 'encoding', info.name)
        if self.decode_errors not in self.ERROR_HANDLERS:
            raise ValueError('CMD.DECODE_ERRORS must be one of ' + ', '.join(self.ERROR_HANDLERS))

    def popen_kwargs(self):
        kwargs = {}
        if self.encoding:
            kwargs['encoding'] = self.encoding
        if self.decode_errors != 'strict':
            kwargs['errors'] = self.decode_errors
        return kwargs

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, cls.__dataclass_fields__[name].default)
                      for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True, eq=False)
class CmdSettings(_WeakSettings):
    """Immutable policy; runtime cache entries are not configuration fields."""
    default_ttl: float = DEFAULTS['CMD']['DEFAULT_TTL']
    default_timeout: float = DEFAULTS['CMD']['DEFAULT_TIMEOUT']
    merge_stderr: bool = DEFAULTS['CMD']['MERGE_STDERR']
    cache_max_size: int = DEFAULTS['CMD']['CACHE_MAX_SIZE']
    error_preview_chars: int = DEFAULTS['LOG']['CMD_ERROR_PREVIEW_CHARS']

    def __post_init__(self):
        import math
        from ..loader import ConfigValue
        raw = self.default_timeout
        cv = raw if isinstance(raw, ConfigValue) else ConfigValue(raw)
        if cv.rand_choices is not None:
            values = cv.rand_choices
            if not values:
                raise ValueError('CMD.DEFAULT_TIMEOUT requires nonempty random choices')
        elif cv.mode == 'random':
            values = (cv.rand_min, cv.rand_max)
            if cv.rand_min > cv.rand_max:
                raise ValueError('CMD.DEFAULT_TIMEOUT random minimum exceeds maximum')
        else:
            values = (cv.static_val,)
        for value in values:
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not .1 <= value <= 300):
                raise ValueError('CMD.DEFAULT_TIMEOUT requires finite seconds in 0.1..300')
        object.__setattr__(self, 'default_timeout', float(cv.get()))
        if (isinstance(self.default_ttl, bool) or not isinstance(self.default_ttl, (int, float))
                or not math.isfinite(self.default_ttl) or self.default_ttl < 0):
            raise ValueError('CMD.DEFAULT_TTL requires finite nonnegative seconds')
        if type(self.merge_stderr) is not bool:
            raise ValueError('CMD.MERGE_STDERR must be boolean')
        for name, minimum, maximum in (('cache_max_size', 1, 100000), ('error_preview_chars', 20, 10000)):
            value = getattr(self, name)
            if type(value) is not int or not minimum <= value <= maximum:
                raise ValueError(f'{name} requires an integer in {minimum}..{maximum}')

    @classmethod
    def from_config(cls, config):
        return cls(
            default_ttl=config.get('CMD.DEFAULT_TTL', float, None, cli_key='cmd_default_ttl'),
            default_timeout=config.get_cv('CMD.DEFAULT_TIMEOUT', cli_key='cmd_default_timeout'),
            merge_stderr=config.get('CMD.MERGE_STDERR', bool, None),
            cache_max_size=config.get('CMD.CACHE_MAX_SIZE', int, None, cli_key='cmd_cache_max_size'),
            error_preview_chars=config.get('LOG.CMD_ERROR_PREVIEW_CHARS', int, None))


@dataclass(frozen=True, slots=True)
class DiscoveryRegexSettings:
    """Immutable, compiled scanner grammar and connector address admission pattern."""
    re_new_pattern: str = DEFAULTS['REGEX']['NEW_PATTERN']
    re_chg_pattern: str = DEFAULTS['REGEX']['CHG_PATTERN']
    re_device_pattern: str = DEFAULTS['REGEX']['DEVICE_PATTERN']
    re_mac_pattern: str = DEFAULTS['REGEX']['MAC_PATTERN']
    new_regex: object = field(init=False, repr=False)
    chg_regex: object = field(init=False, repr=False)
    device_regex: object = field(init=False, repr=False)
    mac_regex: object = field(init=False, repr=False)

    CONFIG_KEYS = MappingProxyType({
        're_new_pattern': 'REGEX.NEW_PATTERN', 're_chg_pattern': 'REGEX.CHG_PATTERN',
        're_device_pattern': 'REGEX.DEVICE_PATTERN', 're_mac_pattern': 'REGEX.MAC_PATTERN',
    })

    def __post_init__(self):
        import re
        for name, key in self.CONFIG_KEYS.items():
            pattern = getattr(self, name)
            if not isinstance(pattern, str):
                raise ValueError(f'{key} requires regex text')
            if not pattern and name != 're_device_pattern':
                # Established empty-value fallback; DEVICE's application schema
                # already rejects empty input (its direct legacy API may fall back).
                pattern = self.__dataclass_fields__[name].default
                object.__setattr__(self, name, pattern)
            try:
                compiled = re.compile(pattern)
            except re.error as exc:
                raise ValueError(f'{key} requires a valid Python regex') from exc
            role = name[3:-8]
            if role != 'mac' and compiled.groups < 3:
                raise ValueError(f'{key} requires at least three capture groups: address 1, name 3')
            object.__setattr__(self, role + '_regex', compiled)

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source, logger=None):
        if isinstance(source, cls):
            return source
        # Preserve characterized direct-construction syntax fallback/exit behavior.
        # Application preflight rejects invalid syntax before any component resources.
        from ..regex_safety import _safe_compile
        values = {}
        for name, key in cls.CONFIG_KEYS.items():
            default = cls.__dataclass_fields__[name].default
            raw = getattr(source, name, default)
            from_cli = name in ('re_new_pattern', 're_chg_pattern') and raw is not None and raw != default
            values[name] = _safe_compile(raw, default, key.split('.')[1],
                logger=logger, from_cli=from_cli).pattern
        return cls(**values)


@dataclass(frozen=True, slots=True)
class StartupSettings(_ResolvedSettings):
    SECTION = 'STARTUP'
    command_timeout: float = DEFAULTS['STARTUP']['COMMAND_TIMEOUT']
    property_call_timeout: float = DEFAULTS['STARTUP']['PROPERTY_CALL_TIMEOUT']
    startup_timeout: float = DEFAULTS['DBUS']['STARTUP_TIMEOUT']
    startup_poll_interval: float = DEFAULTS['DBUS']['STARTUP_POLL_INTERVAL']
    service_name: str = DEFAULTS['DBUS']['SERVICE_NAME']
    adapter_path: str = DEFAULTS['DBUS']['ADAPTER_PATH']
    adapter_iface: str = DEFAULTS['DBUS']['ADAPTER_IFACE']
    properties_iface: str = DEFAULTS['DBUS']['PROPERTIES_IFACE']
    # The --enable-bluetooth OS helpers (the sudo prefix stays fixed).
    rfkill_sysfs_dir: str = DEFAULTS['STARTUP']['RFKILL_SYSFS_DIR']
    service_status_cmd: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['SERVICE_STATUS_CMD'])
    service_start_cmd: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['SERVICE_START_CMD'])
    rfkill_unblock_cmd: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['RFKILL_UNBLOCK_CMD'])
    # Helper locale, permission-error markers and the
    # SERVICE_STATUS_CMD state vocabulary (systemctl is-active by default).
    helper_locale: str = DEFAULTS['STARTUP']['HELPER_LOCALE']
    permission_error_markers: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['PERMISSION_ERROR_MARKERS'])
    service_active_states: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['SERVICE_ACTIVE_STATES'])
    service_transition_states: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['SERVICE_TRANSITION_STATES'])
    service_startable_states: tuple[str, ...] = tuple(DEFAULTS['STARTUP']['SERVICE_STARTABLE_STATES'])
    service_startable_exit_codes: tuple[int, ...] = tuple(DEFAULTS['STARTUP']['SERVICE_STARTABLE_EXIT_CODES'])
    STARTUP_FIELDS = ('command_timeout', 'property_call_timeout', 'rfkill_sysfs_dir',
                      'service_status_cmd', 'service_start_cmd', 'rfkill_unblock_cmd',
                      'helper_locale', 'permission_error_markers', 'service_active_states',
                      'service_transition_states', 'service_startable_states',
                      'service_startable_exit_codes')
    STATE_FIELDS = ('service_active_states', 'service_transition_states', 'service_startable_states')

    def __post_init__(self):
        import threading
        # subprocess.run(timeout=...) for each fixed rfkill/systemctl helper.
        object.__setattr__(self, 'command_timeout', _seconds_in(
            'STARTUP.COMMAND_TIMEOUT', self.command_timeout, 0.0, threading.TIMEOUT_MAX, low_inclusive=False))
        # GetAll/Set(Powered) reply deadlines; dbus-python's INT_MAX-millisecond limit.
        object.__setattr__(self, 'property_call_timeout', _seconds_in(
            'STARTUP.PROPERTY_CALL_TIMEOUT', self.property_call_timeout, 0.0, DBUS_REPLY_TIMEOUT_MAX,
            low_inclusive=False))
        _check_path('STARTUP.RFKILL_SYSFS_DIR', self.rfkill_sysfs_dir)
        status = _check_argv('STARTUP.SERVICE_STATUS_CMD', self.service_status_cmd, allow_empty=True)
        # The start command is only run after a status report; an empty status
        # command disables both, so the start command is not required then.
        start = _check_argv('STARTUP.SERVICE_START_CMD', self.service_start_cmd, allow_empty=not status)
        unblock = _check_argv('STARTUP.RFKILL_UNBLOCK_CMD', self.rfkill_unblock_cmd)
        object.__setattr__(self, 'service_status_cmd', status)
        object.__setattr__(self, 'service_start_cmd', start)
        object.__setattr__(self, 'rfkill_unblock_cmd', unblock)
        if not isinstance(self.helper_locale, str) or '\0' in self.helper_locale or '=' in self.helper_locale:
            raise ValueError('STARTUP.HELPER_LOCALE requires NUL-free text without = (empty inherits the locale)')
        # Matched case-insensitively against the helper's stderr.
        object.__setattr__(self, 'permission_error_markers', tuple(
            marker.casefold() for marker in
            _check_text_list('STARTUP.PERMISSION_ERROR_MARKERS', self.permission_error_markers)))
        seen = {}
        for name in self.STATE_FIELDS:
            key = 'STARTUP.' + name.upper()
            states = _check_text_list(key, getattr(self, name))
            for state in states:
                if state != state.strip():
                    raise ValueError(f'{key} entries must not have surrounding whitespace (stdout is stripped)')
                if state in seen and seen[state] != key:
                    raise ValueError(f'{key} and {seen[state]} must be disjoint: {state!r}')
                seen[state] = key
            object.__setattr__(self, name, states)
        codes = self.service_startable_exit_codes
        if (not isinstance(codes, (list, tuple))
                or any(type(code) is not int or not 0 <= code <= 255 for code in codes)):
            raise ValueError('STARTUP.SERVICE_STARTABLE_EXIT_CODES requires a list of integers 0..255')
        object.__setattr__(self, 'service_startable_exit_codes', tuple(codes))

    def helper_env(self, environ):
        """Environment for the unprivileged helpers (STARTUP.HELPER_LOCALE)."""
        return {**environ, 'LC_ALL': self.helper_locale} if self.helper_locale else dict(environ)

    @classmethod
    def from_config(cls, config):
        values = {}
        for item in fields(cls):
            section = 'STARTUP' if item.name in cls.STARTUP_FIELDS else 'DBUS'
            name = item.name.upper()
            default = DEFAULTS[section][name]
            # Registered-default fallback is kept: D-Bus proxies are built from
            # minimal config stubs, and the schema preflight already rejects a
            # failed STARTUP.* conversion before any startup action.
            values[item.name] = config.get(section + '.' + name, type(default), default)
        return cls(**values)


@dataclass(frozen=True, slots=True)
class DBusTraceSettings:
    """[DBUS-TRACE] level gate, resolved once per D-Bus proxy.

    DBUS.TRACE (whose environment source is the variable named by
    ENV.DBUS_TRACE_KEY) is matched, stripped and case-insensitively, against the
    ENV token lists: truthy -> INFO, falsy -> suppressed, anything else -> DEBUG.
    The gate only chooses a log level; it never changes D-Bus behavior.
    """
    env_key: str = DEFAULTS['ENV']['DBUS_TRACE_KEY']
    truthy: tuple = tuple(DEFAULTS['ENV']['TRUTHY_VALUES'])
    falsy: tuple = tuple(DEFAULTS['ENV']['FALSY_VALUES'])
    value: str = DEFAULTS['DBUS']['TRACE']
    mode: str = field(init=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'env_key': 'ENV.DBUS_TRACE_KEY', 'truthy': 'ENV.TRUTHY_VALUES',
        'falsy': 'ENV.FALSY_VALUES', 'value': 'DBUS.TRACE',
    })

    def __post_init__(self):
        key = self.env_key
        if not isinstance(key, str) or not key or '\0' in key or '=' in key:
            raise ValueError('ENV.DBUS_TRACE_KEY requires a nonempty environment name without NUL or =')
        for name in ('truthy', 'falsy'):
            tokens = getattr(self, name)
            # Scalar tokens (strings, numbers, booleans, null) are supported and
            # compared as stripped lowercase text; nested values are not.
            if (not isinstance(tokens, (list, tuple)) or not tokens
                    or any(not isinstance(token, (str, int, float, bool, type(None))) for token in tokens)):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires a nonempty list of scalar tokens')
            normalized = tuple(str(token).strip().lower() for token in tokens)
            if not all(normalized):
                raise ValueError(f'{self.CONFIG_KEYS[name]} must not contain blank tokens')
            object.__setattr__(self, name, normalized)
        # A token in both lists counts as truthy: truthy is matched first.
        if not isinstance(self.value, str):
            raise ValueError('DBUS.TRACE requires a string')
        raw = self.value.strip().lower()
        object.__setattr__(self, 'mode', 'on' if raw in self.truthy else 'off' if raw in self.falsy else 'default')

    @classmethod
    def from_config(cls, config):
        # Registry fallbacks serve carriers that return the fallback; preflight
        # reports a failed list conversion before any proxy exists.
        defaults = {f.name: f.default for f in fields(cls) if f.init}
        env_key = config.get('ENV.DBUS_TRACE_KEY', str, defaults['env_key'])
        return cls(env_key=env_key,
                   truthy=config.get('ENV.TRUTHY_VALUES', list, list(defaults['truthy'])),
                   falsy=config.get('ENV.FALSY_VALUES', list, list(defaults['falsy'])),
                   # The trace value's environment source is the configured name.
                   value=config.get('DBUS.TRACE', str, defaults['value'],
                                    env_key=env_key if isinstance(env_key, str) and env_key else None))


@dataclass(frozen=True, slots=True)
class EnvironmentNamespaceSettings:
    """Loader-construction policy; the bootstrap key cannot rename itself.

    Explicit per-setting environment names are absolute, not namespace suffixes.
    The empty prefix deliberately selects unprefixed canonical setting names.
    """
    prefix: str = DEFAULTS['ENV']['PREFIX']
    BOOTSTRAP_KEY = DEFAULTS['ENV']['PREFIX'] + 'ENV_PREFIX'

    def __post_init__(self):
        if (not isinstance(self.prefix, str) or '\0' in self.prefix or '=' in self.prefix
                or self.prefix.startswith(('random:', 'static:'))):
            raise ValueError('ENV.PREFIX must be a literal string without NUL or =; '
                             'empty string is allowed')

    def canonical_name(self, key):
        from ..keymap import registered_id
        return self.BOOTSTRAP_KEY if registered_id(key) == 'ENV.PREFIX' else self.prefix + key.replace('.', '_')
