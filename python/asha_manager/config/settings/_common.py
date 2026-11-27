import codecs
from ..defaults import DEFAULTS
from dataclasses import dataclass, fields
from functools import lru_cache
from types import MappingProxyType


# D-Bus name grammar shared by the advertisement and BlueZ protocol profiles.
_DBUS_INTERFACE_NAME = r'[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+'


_DBUS_BUS_NAME = (r'(?:[A-Za-z_-][A-Za-z0-9_-]*(?:\.[A-Za-z_-][A-Za-z0-9_-]*)+'
                  r'|:[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+)')


def _check_dbus_interface_name(key, value):
    import re
    if not isinstance(value, str) or len(value) > 255 or re.fullmatch(_DBUS_INTERFACE_NAME, value) is None:
        raise ValueError(f'{key} must be a valid D-Bus interface name')


def _check_dbus_bus_name(key, value):
    import re
    if not isinstance(value, str) or len(value) > 255 or re.fullmatch(_DBUS_BUS_NAME, value) is None:
        raise ValueError(f'{key} must be a valid D-Bus bus name')


# D-Bus object-path grammar (the advertisement profile uses the same rule).
_DBUS_OBJECT_PATH = r'/(?:[A-Za-z0-9_]+(?:/[A-Za-z0-9_]+)*)?'


def _check_dbus_object_path(key, value, allow_root=True):
    import re
    if (not isinstance(value, str) or re.fullmatch(_DBUS_OBJECT_PATH, value) is None
            or (value == '/' and not allow_root)):
        raise ValueError(f'{key} must be a valid D-Bus object path' + ('' if allow_root else ' other than /'))


def _check_argv(key, value, allow_empty=False):
    """Helper-command argv: a list of NUL-free strings with a nonblank executable."""
    if (not isinstance(value, (list, tuple)) or (not value and not allow_empty)
            or any(not isinstance(arg, str) or '\0' in arg for arg in value)
            or (value and not value[0].strip())):
        raise ValueError(f'{key} requires a list of NUL-free argv strings with a nonblank executable'
                         + (' (or an empty list)' if allow_empty else ''))
    return tuple(value)


def _check_path(key, value):
    if not isinstance(value, str) or not value or '\0' in value:
        raise ValueError(f'{key} requires a nonempty path without NUL')
    return value


def _check_display_text(key, value):
    if not isinstance(value, str) or '\0' in value:
        raise ValueError(f'{key} requires NUL-free text')
    try:
        value.encode('utf-8')
    except UnicodeEncodeError as exc:
        raise ValueError(f'{key} requires valid UTF-8 text') from exc
    return value


def _check_text_list(key, value):
    """List of nonempty NUL-free strings; an empty list never matches."""
    if (not isinstance(value, (list, tuple))
            or any(not isinstance(item, str) or not item or '\0' in item for item in value)):
        raise ValueError(f'{key} requires a list of nonempty NUL-free strings')
    return tuple(value)


def _check_text_codec(key, value, ascii_compatible=False):
    """Python text codec for a JSON file; returns the canonical name."""
    if not isinstance(value, str) or not value:
        raise ValueError(f'{key} requires a Python text codec name')
    try:
        info = codecs.lookup(value)
    except LookupError as exc:
        raise ValueError(f'{key} names no Python codec: {value!r}') from exc
    # Cache the expensive round-trip validation per codec name: the same
    # APP.CONFIG_ENCODING value is validated 3-4x per startup (bootstrap,
    # session_config, persistence preflight) with identical results.
    canonical = _cached_codec_roundtrip(info.name, ascii_compatible)
    if canonical is None:
        raise ValueError(f'{key} must be a text codec, not {value!r}')
    return canonical


@lru_cache(maxsize=32)
def _cached_codec_roundtrip(canonical_name: str, ascii_compatible: bool):
    """Validated codec name or None. Pure function of codec + flag."""
    try:
        info = codecs.lookup(canonical_name)
    except LookupError:
        return None
    if not getattr(info, '_is_text_encoding', True):
        return None
    sample = '{"a": [1, "b"]}'
    try:
        encoded = sample.encode(info.name)
        if encoded.decode(info.name) != sample:
            return None
    except (LookupError, TypeError, ValueError, UnicodeError):
        return None
    if ascii_compatible and encoded != sample.encode('ascii'):
        return None
    return info.name


@dataclass(frozen=True, slots=True)
class ConnectorDelaySettings:
    """Already sampled local delays; manual pairing retains its own override."""
    pre_connect_delay: float
    retry_delay: float
    LIMITS = MappingProxyType({'pre_connect_delay': 60.0, 'retry_delay': 300.0})

    def __post_init__(self):
        for name in self.LIMITS:
            object.__setattr__(self, name, self.check(name, getattr(self, name)))

    @classmethod
    def check(cls, name, value):
        """Shared APP.<NAME> delay rule (also used by the secondary reconnect)."""
        import math
        maximum = cls.LIMITS[name]
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not math.isfinite(value) or not 0 <= value <= maximum):
            raise ValueError(f'APP.{name.upper()} requires finite nonnegative seconds <= {maximum}')
        return float(value)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name) for name in cls.LIMITS})

    @classmethod
    def from_config(cls, config, *, sample=True):
        recipes = {name: PersistentTimingRecipe.capture(config.get_cv('APP.' + name.upper()))
                   for name in cls.LIMITS}
        # Validate all endpoints/choices before any sampling.
        baseline = {name: recipe.candidates()[0] for name, recipe in recipes.items()}
        for name, recipe in recipes.items():
            for candidate in recipe.candidates():
                cls(**dict(baseline, **{name: candidate}))
        return cls(**{name: recipe.sample() if sample else baseline[name]
                      for name, recipe in recipes.items()})


_BLUETOOTH_UUID = r'(?:[0-9A-Fa-f]{4}|[0-9A-Fa-f]{8}|[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12})'


# The canonical ASHA AudioControlPoint/AudioStatus assignments (official ASHA
# GATT service). Registered defaults; AshaControlSettings validates any override
# against the established Bluetooth UUID grammar.
ASHA_CONTROL_DEFAULT_CONTROL_ID = 'f0d4de7e-4a88-476c-9d9f-1937b0996cc0'


ASHA_CONTROL_DEFAULT_AUDIO_STATUS_ID = '38663f1a-e711-4cac-b641-326b56404837'


# Start/Stop opcodes of the ASHA AudioControlPoint. The registered settings
# ASHA_CONTROL.OPCODE_START / OPCODE_STOP default to these exact protocol
# values (see defaults.py); the settings are the single source of truth at
# runtime.
ASHA_CONTROL_OPCODE_START = 0x01


ASHA_CONTROL_OPCODE_STOP = 0x02


@dataclass(frozen=True, slots=True)
class OperationRetryPolicy:
    """One independent retry policy (volume poke, ASHA Start, ASHA Stop).

    Counting is explicit: the initial attempt is never a retry;
    max_retries = N allows at most N additional attempts;
    unlimited = true removes the numeric cap while the operation stays valid.
    enabled = false means the initial attempt only, regardless of the other
    fields. on_uncertain = 'retry' is the explicit opt-in that authorizes
    repeating a write whose remote outcome is unknown; 'never' (the default)
    does not.
    """
    enabled: bool
    max_retries: int
    unlimited: bool
    delay_s: float
    on_uncertain: str

    ON_UNCERTAIN_MODES = ('never', 'retry')

    def __post_init__(self):
        if type(self.enabled) is not bool:
            raise ValueError('retry ENABLED requires boolean')
        if type(self.max_retries) is not int or not 0 <= self.max_retries <= 100000:
            raise ValueError('retry MAX_RETRIES requires an integer 0..100000')
        if type(self.unlimited) is not bool:
            raise ValueError('retry UNLIMITED requires boolean')
        object.__setattr__(self, 'delay_s', _seconds_in(
            'retry DELAY_S', self.delay_s, 0.0, 60.0, low_inclusive=True))
        if self.on_uncertain not in self.ON_UNCERTAIN_MODES:
            raise ValueError('retry ON_UNCERTAIN must be one of '
                             + ', '.join(self.ON_UNCERTAIN_MODES))

    def additional_attempts(self) -> int | None:
        """Maximum additional attempts: None means unlimited. 0 when disabled."""
        if not self.enabled:
            return 0
        return None if self.unlimited else self.max_retries


@dataclass(frozen=True, slots=True)
class DeviceNameSettings:
    """Copied name-substring inputs; matching/role rules remain in their consumers."""
    primary_devices: tuple[str, ...] = tuple(DEFAULTS['APP']['PRIMARY_DEVICES'])
    secondary_devices: tuple[str, ...] = tuple(DEFAULTS['APP']['SECONDARY_DEVICES'])
    blacklist: tuple[str, ...] = tuple(DEFAULTS['BLACKLIST'])

    CONFIG_KEYS = MappingProxyType({
        'primary_devices': 'APP.PRIMARY_DEVICES',
        'secondary_devices': 'APP.SECONDARY_DEVICES', 'blacklist': 'BLACKLIST',
    })

    def __post_init__(self):
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if not isinstance(value, (list, tuple)) or any(not isinstance(v, str) for v in value):
                raise ValueError(f'{key} requires a list/tuple of name-substring strings')
            # Empty strings/order/duplicates are deliberately not normalized:
            # scanner skips empty filters; connector's legacy substring tests do not.
            object.__setattr__(self, name, tuple(value))

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, list, None) for name, key in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})


def _freeze_lists(value):
    """Lists (including nested argv lists) become tuples; other values pass through."""
    if isinstance(value, list):
        return tuple(_freeze_lists(item) for item in value)
    return value


def config_error_exit_code(config=None):
    """APP.EXIT_CODE_CONFIG_ERROR from whatever tier is already resolvable.

    Before the file tier is loaded only CLI/ENV are available; when the value
    itself is missing, unconvertible or outside 1..255 the registered default
    is used, so a configuration error can never exit with status 0.
    """
    default = DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    if config is None:
        return default
    try:
        value = config.get('APP.EXIT_CODE_CONFIG_ERROR', int, None)
    except Exception:
        return default
    if type(value) is not int or not 1 <= value <= 255:
        return default
    return value


class _ResolvedSettings:
    @classmethod
    def from_config(cls, config):
        values = {}
        for item in fields(cls):
            if not item.init:
                continue  # derived from the configured fields in __post_init__
            default = DEFAULTS[cls.SECTION][item.name.upper()]
            values[item.name] = config.get(cls.SECTION + '.' + item.name.upper(),
                                           type(default), default)
        return cls(**values)


# dbus-python refuses a reply timeout above INT_MAX milliseconds ("Timeout too
# long") and truncates to whole milliseconds (dbus_bindings/conn-methods.c).
DBUS_REPLY_TIMEOUT_MAX = 2147483647 / 1000


def _seconds_in(key, value, low, high, *, low_inclusive):
    import math
    if (isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value)
            or not (low <= value if low_inclusive else low < value) or value > high):
        bound = '>=' if low_inclusive else '>'
        raise ValueError(f'{key} requires finite seconds {bound} {low} and <= {high}')
    return float(value)


def _platform_signal(key, value):
    """Resolve one configured signal name to (canonical name, signal.Signals member).

    Shared rule for every signal-name profile: case-insensitive members of this
    platform's signal.Signals, aliases such as SIGIOT allowed. Unknown, empty,
    numeric or non-string names and non-signal module attributes (SIG_DFL, NSIG,
    SIG_BLOCK, ITIMER_REAL) are rejected rather than falling back or resolving to
    signal 0.
    """
    import signal
    canonical = value.upper() if isinstance(value, str) else None
    if canonical not in signal.Signals.__members__:
        raise ValueError(f'{key} requires a signal name of this platform '
                         '(signal.Signals member such as SIGTERM)')
    return canonical, signal.Signals[canonical]


@dataclass(frozen=True, slots=True)
class PersistentTimingRecipe:
    """Immutable ConfigValue state; reuse its sampler without retaining a resolver."""
    mode: str
    static_val: object
    rand_min: object
    rand_max: object
    rand_choices: tuple | None
    _int_mode: bool

    def __post_init__(self):
        if self.mode not in ('static', 'random') or type(self._int_mode) is not bool:
            raise ValueError('Invalid persistent timing recipe mode')
        if self.mode == 'static':
            for name in ('rand_min', 'rand_max', 'rand_choices'):
                object.__setattr__(self, name, None)
            object.__setattr__(self, '_int_mode', False)
        else:
            object.__setattr__(self, 'static_val', None)
        if self.rand_choices is not None:
            object.__setattr__(self, 'rand_choices', tuple(self.rand_choices))
            object.__setattr__(self, 'rand_min', None)
            object.__setattr__(self, 'rand_max', None)
            object.__setattr__(self, '_int_mode', False)
            if not self.rand_choices:
                raise ValueError('Empty persistent timing choices')
        if self.mode == 'random' and self.rand_choices is None:
            import math
            if any(isinstance(v, bool) or not isinstance(v, (int, float)) or not math.isfinite(v)
                   for v in (self.rand_min, self.rand_max)):
                raise ValueError('Persistent timing range requires finite numeric endpoints')
            if self.rand_min > self.rand_max:
                raise ValueError('Invalid persistent timing range')
            if self._int_mode and (int(self.rand_min) != self.rand_min or int(self.rand_max) != self.rand_max):
                raise ValueError('Integer timing range must have integer endpoints')

    @classmethod
    def capture(cls, value):
        return cls(**{f.name: getattr(value, f.name) for f in fields(cls)})

    def candidates(self):
        if self.mode == 'static':
            return (self.static_val,)
        if self.rand_choices is not None:
            return self.rand_choices
        return (self.rand_min, self.rand_max)

    def sample(self):
        from ..loader import ConfigValue
        # Fresh local value object; no mutable recipe/config reference escapes.
        cv = ConfigValue.__new__(ConfigValue)
        for f in fields(self):
            setattr(cv, f.name, getattr(self, f.name))
        return float(cv.get())
