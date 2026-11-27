from ..catalog import CLI_ALIASES
from ..defaults import DEFAULTS
from ._common import OperationRetryPolicy, _ResolvedSettings, _check_dbus_bus_name, _check_dbus_interface_name, _check_dbus_object_path, _check_path, _seconds_in
from dataclasses import dataclass, field, fields
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class ConnectionDelaySettings:
    env_delay_key: str = DEFAULTS['ENV']['DELAY_SECONDS_KEY']
    connection_seconds: float = DEFAULTS['DELAY']['CONNECTION_SECONDS']
    enabled: bool = DEFAULTS['DELAY']['CONNECTION_ENABLED']
    only_after_both: bool = DEFAULTS['DELAY']['ONLY_AFTER_BOTH']
    apply_to: str = DEFAULTS['DELAY']['APPLY_TO']
    reset_after_disconnect: bool = DEFAULTS['DELAY']['RESET_AFTER_DISCONNECT']

    @staticmethod
    def _validate_env_key(key):
        if not isinstance(key, str) or not key or '\0' in key or '=' in key:
            raise ValueError('ENV.DELAY_SECONDS_KEY requires a nonempty environment name without NUL or =')

    def __post_init__(self):
        import math
        self._validate_env_key(self.env_delay_key)
        seconds = self.connection_seconds
        if isinstance(seconds, bool) or not isinstance(seconds, (int, float)) or seconds < 0:
            raise ValueError('DELAY.CONNECTION_SECONDS requires finite nonnegative seconds')
        try:
            finite = math.isfinite(seconds)
        except OverflowError:
            finite = False
        if not finite:
            raise ValueError('DELAY.CONNECTION_SECONDS requires finite nonnegative seconds')
        if self.apply_to not in ('all', 'primary', 'secondary'):
            raise ValueError('DELAY.APPLY_TO requires all, primary or secondary')
        for name in ('enabled', 'only_after_both', 'reset_after_disconnect'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'Connection delay {name} requires boolean')

    @classmethod
    def capture(cls, source):
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    @classmethod
    def from_config(cls, config):
        import os
        env_key = config.get("ENV.DELAY_SECONDS_KEY", str, None)
        cls._validate_env_key(env_key)
        seconds = config.get("DELAY.CONNECTION_SECONDS", float,
                             None, env_key=env_key)
        enabled = config.get("DELAY.CONNECTION_ENABLED", bool,
                             None)
        # Preserve the legacy seconds-only ENV/CLI enable shorthand, but an
        # explicitly configured enable switch is authoritative (including false).
        base = getattr(config, '_resolver', config)
        cli = base._loader._cli
        if config.get_raw("DELAY.CONNECTION_ENABLED") is None:
            from ..keymap import canonical_name
            canonical = canonical_name('DELAY.CONNECTION_SECONDS')
            canonical_env = (base._loader._namespace.canonical_name(canonical)
                             if env_key == DEFAULTS['ENV']['DELAY_SECONDS_KEY'] else None)
            if (env_key in os.environ or (canonical_env is not None and canonical_env in os.environ)
                    or any(cli.get(k) is not None for k in
                           (CLI_ALIASES['DELAY.CONNECTION_SECONDS'], 'delay_connection_seconds',
                            canonical.lower().replace('.', '_')))):
                enabled = seconds is not None and seconds > 0
        return cls(env_key, seconds, enabled,
                   config.get("DELAY.ONLY_AFTER_BOTH", bool, None),
                   config.get("DELAY.APPLY_TO", str, None),
                   config.get("DELAY.RESET_AFTER_DISCONNECT", bool, None))


@dataclass(frozen=True, slots=True)
class ReconnectOperationSettings:
    """Existing reconnect completion, reset gates and CLI wait budgets."""
    apply_gatt_on_reconnect: bool = DEFAULTS['RECONN']['APPLY_GATT_ON_RECONNECT']
    partial_restart_clear_devices: bool = DEFAULTS['RECONN']['PARTIAL_RESTART_CLEAR_DEVICES']
    partial_restart_clear_processed: bool = DEFAULTS['RECONN']['PARTIAL_RESTART_CLEAR_PROCESSED']
    total_timeout: float = DEFAULTS['RECONN']['TOTAL_TIMEOUT']
    async_timeout_buffer: float = DEFAULTS['RECONN']['ASYNC_TIMEOUT_BUFFER']
    CONFIG_KEYS = MappingProxyType({name: 'RECONN.' + name.upper() for name in (
        'apply_gatt_on_reconnect', 'partial_restart_clear_devices',
        'partial_restart_clear_processed', 'total_timeout', 'async_timeout_buffer')})

    def __post_init__(self):
        import math
        import threading
        for name in ('apply_gatt_on_reconnect', 'partial_restart_clear_devices', 'partial_restart_clear_processed'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires boolean')
        for name in ('total_timeout', 'async_timeout_buffer'):
            value = getattr(self, name)
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value)):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires finite nonnegative platform-sized seconds')
        if self.total_timeout <= 0:
            raise ValueError('RECONN.TOTAL_TIMEOUT must be positive')
        if self.total_timeout + self.async_timeout_buffer > threading.TIMEOUT_MAX:
            raise ValueError('RECONN.TOTAL_TIMEOUT + RECONN.ASYNC_TIMEOUT_BUFFER exceeds platform wait maximum')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, type(cls.__dataclass_fields__[name].default), None)
                      for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ReconnectBackoffSettings:
    mode: str = DEFAULTS['RECONN']['SECONDARY_MODE']
    initial_delay: float = DEFAULTS['RECONN']['SECONDARY_INITIAL_DELAY']
    max_delay: float = DEFAULTS['RECONN']['SECONDARY_MAX_DELAY']
    max_attempts: int = DEFAULTS['RECONN']['SECONDARY_MAX_ATTEMPTS']
    backoff_multiplier: float = DEFAULTS['RECONN']['SECONDARY_BACKOFF_MULTIPLIER']
    retry_attempts: int = DEFAULTS['RECONN']['SECONDARY_RETRY_ATTEMPTS']

    CONFIG_KEYS = MappingProxyType({
        'mode': 'RECONN.SECONDARY_MODE', 'initial_delay': 'RECONN.SECONDARY_INITIAL_DELAY',
        'max_delay': 'RECONN.SECONDARY_MAX_DELAY', 'max_attempts': 'RECONN.SECONDARY_MAX_ATTEMPTS',
        'backoff_multiplier': 'RECONN.SECONDARY_BACKOFF_MULTIPLIER',
        'retry_attempts': 'RECONN.SECONDARY_RETRY_ATTEMPTS',
    })

    def __post_init__(self):
        import math
        import sys
        import threading
        if not isinstance(self.mode, str):
            raise ValueError('RECONN.SECONDARY_MODE requires text')
        for name in ('max_attempts', 'retry_attempts'):
            value = getattr(self, name)
            if type(value) is not int or not 0 <= value <= sys.maxsize:
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires a nonnegative platform-sized integer')
        for name in ('initial_delay', 'max_delay', 'backoff_multiplier'):
            value = getattr(self, name)
            maximum = sys.float_info.max if name == 'backoff_multiplier' else threading.TIMEOUT_MAX
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= maximum or not math.isfinite(value):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires finite nonnegative value <= {maximum}')
            object.__setattr__(self, name, float(value))

    @classmethod
    def from_config(cls, config):
        return cls(**{f.name: config.get(cls.CONFIG_KEYS[f.name], type(f.default), None) for f in fields(cls)})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    def next_delay(self, previous, attempts):
        """Next wait after a failed cycle; attempts is the positive failed-cycle count."""
        if self.mode == 'constant':
            return self.initial_delay
        if self.mode == 'incremental':
            return min(previous * self.backoff_multiplier, self.max_delay)
        # Every other mode historically selected the exponential-from-initial
        # branch. Keep it rather than introducing an incompatible new enum.
        if self.initial_delay == 0 or self.max_delay == 0 or self.backoff_multiplier == 0:
            return 0.0
        try:
            value = self.initial_delay * (self.backoff_multiplier ** attempts)
        except OverflowError:
            # Avoid overflowing the intermediate power even when multiplication
            # by a tiny initial delay would still yield a value below the cap.
            import math
            exponent = math.log(self.initial_delay) + attempts * math.log(self.backoff_multiplier)
            if exponent >= math.log(self.max_delay):
                return self.max_delay
            value = math.exp(exponent)
        return min(value, self.max_delay)


@dataclass(frozen=True, slots=True)
class DeviceRemovalSettings:
    """Independent BlueZ device-removal policies, captured once per session.

    Every policy defaults to False (preserving existing behavior) and is
    evaluated independently: enabling one never enables another. The runtime
    executor is bluetooth/removal_policy.py; the BlueZ call is the existing
    backend remove path (Adapter1.RemoveDevice / bluetoothctl remove), not a
    parallel D-Bus implementation.
    """
    on_exit: bool = DEFAULTS['REMOVAL']['ON_EXIT']
    on_asha_failure: bool = DEFAULTS['REMOVAL']['ON_ASHA_FAILURE']
    on_connect_failure: bool = DEFAULTS['REMOVAL']['ON_CONNECT_FAILURE']
    on_retry_exhausted: bool = DEFAULTS['REMOVAL']['ON_RETRY_EXHAUSTED']
    on_unexpected_disconnect: bool = DEFAULTS['REMOVAL']['ON_UNEXPECTED_DISCONNECT']

    CONFIG_KEYS = MappingProxyType({
        'on_exit': ('REMOVAL.ON_EXIT', bool),
        'on_asha_failure': ('REMOVAL.ON_ASHA_FAILURE', bool),
        'on_connect_failure': ('REMOVAL.ON_CONNECT_FAILURE', bool),
        'on_retry_exhausted': ('REMOVAL.ON_RETRY_EXHAUSTED', bool),
        'on_unexpected_disconnect': ('REMOVAL.ON_UNEXPECTED_DISCONNECT', bool),
    })

    def __post_init__(self):
        for name, (key, _hint) in self.CONFIG_KEYS.items():
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{key} requires boolean')

    @classmethod
    def from_config(cls, config):
        # A failed conversion is rejected, not replaced by the registered default.
        return cls(**{name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})


@dataclass(frozen=True, slots=True)
class RetryPolicySettings:
    """The three independent retry policies, captured once per session.

    VOLUME governs the automatic volume-trigger poke; START and STOP govern the
    ASHA AudioControlPoint commands. The policies are independent by
    construction: each is a separate OperationRetryPolicy built from its own
    RETRY.* keys, and changing one key can never alter another policy's
    runtime behaviour.
    """
    volume: OperationRetryPolicy = None
    start: OperationRetryPolicy = None
    stop: OperationRetryPolicy = None

    _FIELDS = MappingProxyType({
        'VOLUME': 'volume',
        'START': 'start',
        'STOP': 'stop',
    })

    def __post_init__(self):
        for op, field_name in self._FIELDS.items():
            policy = getattr(self, field_name)
            if policy is None:
                object.__setattr__(self, field_name, OperationRetryPolicy(
                    enabled=DEFAULTS['RETRY'][f'{op}_ENABLED'],
                    max_retries=DEFAULTS['RETRY'][f'{op}_MAX_RETRIES'],
                    unlimited=DEFAULTS['RETRY'][f'{op}_UNLIMITED'],
                    delay_s=DEFAULTS['RETRY'][f'{op}_DELAY_S'],
                    on_uncertain=DEFAULTS['RETRY'][f'{op}_ON_UNCERTAIN'],
                ))
            elif not isinstance(policy, OperationRetryPolicy):
                raise ValueError(f'RETRY.{op}_* requires an OperationRetryPolicy')

    def policy_for(self, operation: str) -> OperationRetryPolicy:
        """Policy for 'volume', 'start' or 'stop'; never creates a second registry."""
        field_name = self._FIELDS.get(str(operation).upper())
        if field_name is None:
            raise ValueError(f'no retry policy for operation {operation!r}')
        return getattr(self, field_name)

    @classmethod
    def from_config(cls, config):
        built = {}
        for op, field_name in cls._FIELDS.items():
            try:
                built[field_name] = OperationRetryPolicy(
                    enabled=config.get(f'RETRY.{op}_ENABLED', bool, None),
                    max_retries=config.get(f'RETRY.{op}_MAX_RETRIES', int, None),
                    unlimited=config.get(f'RETRY.{op}_UNLIMITED', bool, None),
                    delay_s=config.get(f'RETRY.{op}_DELAY_S', float, None),
                    on_uncertain=config.get(f'RETRY.{op}_ON_UNCERTAIN', str, None),
                )
            except ValueError as exc:
                raise ValueError(f'RETRY.{op}_* invalid: {exc}') from exc
        return cls(**built)

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name) for f in fields(cls)})


@dataclass(frozen=True, slots=True)
class ScannerSettings:
    dbus_poll_interval: float
    scan_command: str
    restart_delay: float
    processed_ttl: float
    connect_worker_pool_size: int
    use_dbus: bool
    bluetoothctl_cmd: list[str]
    max_processed_size: int
    join_timeout: float
    select_timeout: float
    read_buf_size: int
    proc_wait_timeout: float
    # Interval of the always-on known-device enumeration poll.  Optional
    # so existing constructions (tests, minimal wiring) keep working; when
    # unset the scanner falls back to dbus_poll_interval.
    poll_interval: float = None
    scan_wrapper_cmd: list = None


    poll_devices_enabled: bool = DEFAULTS['APP']['POLL_DEVICES_ENABLED']
    priority_primary: bool = DEFAULTS['APP']['PRIORITY_PRIMARY']
    encoding: str = DEFAULTS['SCAN']['ENCODING']
    decode_errors: str = DEFAULTS['SCAN']['DECODE_ERRORS']
    line_delim: str = DEFAULTS['SCAN']['LINE_DELIM']
    max_line_chars: int = DEFAULTS['SCAN']['MAX_LINE_CHARS']
    decoder_factory: object = field(init=False, repr=False)
    scan_request: bytes = field(init=False, repr=False)

    CONFIG_KEYS = MappingProxyType({
        'dbus_poll_interval': 'SCAN.DBUS_POLL_INTERVAL', 'scan_command': 'SCAN.COMMAND',
        'restart_delay': 'SCAN.RESTART_DELAY', 'processed_ttl': 'APP.PROCESSED_TTL',
        'connect_worker_pool_size': 'APP.CONNECT_WORKER_POOL_SIZE', 'use_dbus': 'BT.USE_DBUS',
        'bluetoothctl_cmd': 'BTP.BLUETOOTHCTL_CMD', 'max_processed_size': 'APP.SCANNER_MAX_PROCESSED_SIZE',
        'join_timeout': 'APP.SCAN_THREAD_JOIN_TIMEOUT', 'select_timeout': 'APP.SCANNER_SELECT_TIMEOUT',
        'read_buf_size': 'APP.SCANNER_READ_BUF_SIZE', 'proc_wait_timeout': 'APP.SCANNER_PROC_WAIT_TIMEOUT',
        'poll_interval': 'SCAN.POLL_INTERVAL', 'scan_wrapper_cmd': 'SCAN.WRAPPER_CMD',
        'poll_devices_enabled': 'APP.POLL_DEVICES_ENABLED',
        'priority_primary': 'APP.PRIORITY_PRIMARY',
        'encoding': 'SCAN.ENCODING', 'decode_errors': 'SCAN.DECODE_ERRORS',
        'line_delim': 'SCAN.LINE_DELIM', 'max_line_chars': 'SCAN.MAX_LINE_CHARS',
    })

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name) for f in fields(cls)
                      if f.init and hasattr(source, f.name)})

    @classmethod
    def from_config(cls, config, use_dbus=None):
        values = {}
        for f in fields(cls):
            if not f.init:
                continue
            hint = list if f.name in ('bluetoothctl_cmd', 'scan_wrapper_cmd') else f.type
            values[f.name] = config.get(cls.CONFIG_KEYS[f.name], hint, None)
        for name in ('poll_interval', 'scan_wrapper_cmd'):
            if values[name] is None:
                raise ValueError(f'{cls.CONFIG_KEYS[name]} failed configuration coercion')
        if use_dbus is not None:
            values['use_dbus'] = use_dbus  # composition root's resolved backend capability
        return cls(**values)

    def __post_init__(self):
        # Validation phases run in this fixed order (first failure wins).
        self._validate_flags_and_numbers()
        self._validate_poll_interval()
        self._validate_commands()
        self._validate_codec()

    def _validate_flags_and_numbers(self):
        import math
        import sys
        import threading
        if type(self.priority_primary) is not bool:
            raise ValueError('APP.PRIORITY_PRIMARY requires boolean')
        if type(self.poll_devices_enabled) is not bool:
            raise ValueError('APP.POLL_DEVICES_ENABLED requires boolean')
        if type(self.use_dbus) is not bool:
            raise ValueError('BT.USE_DBUS requires boolean')
        for name, low, high in (('connect_worker_pool_size', 1, 64),
                                ('max_processed_size', 0, sys.maxsize), ('read_buf_size', 1, sys.maxsize),
                                ('max_line_chars', 0, sys.maxsize)):
            value = getattr(self, name)
            if type(value) is not int or not low <= value <= high:
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires integer in {low}..{high}')
        for name in ('dbus_poll_interval', 'restart_delay', 'processed_ttl', 'join_timeout',
                     'select_timeout', 'proc_wait_timeout'):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires finite nonnegative platform-sized seconds')
            if name in ('dbus_poll_interval', 'select_timeout') and value == 0:
                raise ValueError(f'{self.CONFIG_KEYS[name]} must be positive')

    def _validate_poll_interval(self):
        import math
        import threading
        poll = self.poll_interval
        # Historical direct API fallback: absent or numeric zero selects the
        # legacy cadence. Application SCAN.POLL_INTERVAL retains its schema domain.
        if poll is None or (type(poll) in (int, float) and poll == 0):
            poll = self.dbus_poll_interval
        if isinstance(poll, bool) or not isinstance(poll, (int, float)) or not 0 < poll <= threading.TIMEOUT_MAX or not math.isfinite(poll):
            raise ValueError('SCAN.POLL_INTERVAL requires finite positive platform-sized seconds')
        object.__setattr__(self, 'poll_interval', poll)

    def _validate_commands(self):
        for name in ('bluetoothctl_cmd', 'scan_wrapper_cmd'):
            value = getattr(self, name)
            if name == 'scan_wrapper_cmd' and value is None:
                value = ()  # historical minimal-wiring default: no wrapper
            if not isinstance(value, (list, tuple)) or any(not isinstance(v, str) or '\0' in v for v in value):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires argv strings without NUL')
            if (name == 'bluetoothctl_cmd' and not value) or (value and not value[0]):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires nonempty executable when present')
            object.__setattr__(self, name, tuple(value))
        if not isinstance(self.scan_command, str) or not self.scan_command.strip() or any(c in self.scan_command for c in '\0\r\n'):
            raise ValueError('SCAN.COMMAND requires a nonempty single command line without NUL/CR/LF')
        try:
            request = self.scan_command.encode('utf-8')
        except UnicodeError as exc:
            raise ValueError('SCAN.COMMAND requires UTF-8 text') from exc

        if self.scan_command.split() not in (['scan', 'on'], ['scan', 'off'], ['scan', 'le'], ['scan', 'bredr']):
            raise ValueError('SCAN.COMMAND supports scan on/off/le/bredr, not arbitrary repeatable commands')
        object.__setattr__(self, 'scan_request', request + b'\n')

    def _validate_codec(self):
        import codecs
        try:
            codec = codecs.lookup(self.encoding)
        except (LookupError, TypeError) as exc:
            raise ValueError('SCAN.ENCODING requires a supported text codec') from exc
        if codec.name not in ('utf-8', 'ascii', 'iso8859-1'):
            raise ValueError('SCAN.ENCODING supports utf-8, ascii or iso8859-1')
        if self.decode_errors not in ('ignore', 'replace', 'strict', 'backslashreplace', 'surrogateescape', 'surrogatepass'):
            raise ValueError('SCAN.DECODE_ERRORS requires a supported standard decoding handler')
        if not isinstance(self.line_delim, str) or not self.line_delim:
            raise ValueError('SCAN.LINE_DELIM requires nonempty text')
        try:
            self.line_delim.encode(codec.name)
        except UnicodeError as exc:
            raise ValueError('SCAN.LINE_DELIM must be encodable in SCAN.ENCODING') from exc
        object.__setattr__(self, 'encoding', codec.name)
        object.__setattr__(self, 'decoder_factory', codec.incrementaldecoder)


@dataclass(frozen=True, slots=True)
class ManualPairingSettings(_ResolvedSettings):
    """--manual-pairing workflow timing, captured once by ManualPairingWorkflow.

    INITIAL_DELAY replaces APP.PRE_CONNECT_DELAY before the single Pair request
    (the connector's interruptible settle wait); LOCK_POLL_INTERVAL bounds each
    interruptible lock.acquire() while another request holds the workflow lock.
    """
    SECTION = 'MANUAL_PAIR'
    initial_delay: float = DEFAULTS['MANUAL_PAIR']['INITIAL_DELAY']
    lock_poll_interval: float = DEFAULTS['MANUAL_PAIR']['LOCK_POLL_INTERVAL']

    def __post_init__(self):
        import threading
        object.__setattr__(self, 'initial_delay', _seconds_in(
            'MANUAL_PAIR.INITIAL_DELAY', self.initial_delay, 0.0, threading.TIMEOUT_MAX, low_inclusive=True))
        # lock.acquire(timeout=...) raises OverflowError above TIMEOUT_MAX.
        object.__setattr__(self, 'lock_poll_interval', _seconds_in(
            'MANUAL_PAIR.LOCK_POLL_INTERVAL', self.lock_poll_interval, 0.0, threading.TIMEOUT_MAX,
            low_inclusive=False))

    @classmethod
    def from_config(cls, config):
        # A failed conversion is rejected, not replaced by the registered default.
        return cls(**{item.name: config.get('MANUAL_PAIR.' + item.name.upper(), float, None)
                      for item in fields(cls)})


@dataclass(frozen=True, slots=True)
class ControllerSettings(_ResolvedSettings):
    SECTION = 'CONTROLLER'
    off_on_exit: bool = DEFAULTS['CONTROLLER']['OFF_ON_EXIT']
    restart_enabled: bool = DEFAULTS['CONTROLLER']['RESTART_ENABLED']
    unblock_on_failure: bool = DEFAULTS['CONTROLLER']['UNBLOCK_ON_FAILURE']
    unblock_on_late_cancel: bool = DEFAULTS['CONTROLLER']['UNBLOCK_ON_LATE_CANCEL']
    failure_threshold: int = DEFAULTS['CONTROLLER']['FAILURE_THRESHOLD']
    max_restarts: int = DEFAULTS['CONTROLLER']['MAX_RESTARTS']
    command_timeout: float = DEFAULTS['CONTROLLER']['COMMAND_TIMEOUT']
    state_timeout: float = DEFAULTS['CONTROLLER']['STATE_TIMEOUT']
    poll_interval: float = DEFAULTS['CONTROLLER']['POLL_INTERVAL']
    gdbus_command: tuple[str, ...] | None = None
    busctl_command: tuple[str, ...] | None = None
    rfkill_device: str = DEFAULTS['CONTROLLER']['RFKILL_DEVICE']
    # Optional GNOME rfkill integration names.
    gnome_rfkill_service: str = DEFAULTS['CONTROLLER']['GNOME_RFKILL_SERVICE']
    gnome_rfkill_path: str = DEFAULTS['CONTROLLER']['GNOME_RFKILL_PATH']
    gnome_rfkill_iface: str = DEFAULTS['CONTROLLER']['GNOME_RFKILL_IFACE']
    gnome_airplane_property: str = DEFAULTS['CONTROLLER']['GNOME_AIRPLANE_PROPERTY']
    gnome_properties_iface: str = DEFAULTS['CONTROLLER']['GNOME_PROPERTIES_IFACE']


    def __post_init__(self):
        import math
        for name in ('off_on_exit', 'restart_enabled', 'unblock_on_failure', 'unblock_on_late_cancel'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'CONTROLLER.{name.upper()} requires boolean')
        for name, minimum in (('failure_threshold', 1), ('max_restarts', 0)):
            value = getattr(self, name)
            if type(value) is not int or not minimum <= value <= 100000:
                raise ValueError(f'CONTROLLER.{name.upper()} requires integer {minimum}..100000')
        for name, maximum in (('command_timeout', 60), ('state_timeout', 120), ('poll_interval', 2)):
            value = getattr(self, name)
            # Direct transports historically support sub-schema-minimum test budgets.
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not 0 < value <= maximum or not math.isfinite(value)):
                raise ValueError(f'CONTROLLER.{name.upper()} requires finite positive seconds <= {maximum}')
        for name in ('gdbus_command', 'busctl_command'):
            value = getattr(self, name)
            if value is None:
                value = DEFAULTS['CONTROLLER'][name.upper()]
            if (not isinstance(value, (list, tuple)) or not value
                    or not isinstance(value[0], str) or not value[0].strip()
                    or any(not isinstance(arg, str) or '\0' in arg for arg in value)):
                raise ValueError(f'CONTROLLER.{name.upper()} requires nonempty string argv without NUL')
            object.__setattr__(self, name, tuple(value))
        _check_path('CONTROLLER.RFKILL_DEVICE', self.rfkill_device)
        import re
        _check_dbus_bus_name('CONTROLLER.GNOME_RFKILL_SERVICE', self.gnome_rfkill_service)
        if self.gnome_rfkill_service.startswith(':'):
            raise ValueError('CONTROLLER.GNOME_RFKILL_SERVICE must be a well-known name, not a unique name')
        _check_dbus_object_path('CONTROLLER.GNOME_RFKILL_PATH', self.gnome_rfkill_path)
        _check_dbus_interface_name('CONTROLLER.GNOME_RFKILL_IFACE', self.gnome_rfkill_iface)
        _check_dbus_interface_name('CONTROLLER.GNOME_PROPERTIES_IFACE', self.gnome_properties_iface)
        if (not isinstance(self.gnome_airplane_property, str) or len(self.gnome_airplane_property) > 255
                or re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', self.gnome_airplane_property) is None):
            raise ValueError('CONTROLLER.GNOME_AIRPLANE_PROPERTY must be a valid D-Bus member name')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{item.name: getattr(settings, item.name, item.default)
                      for item in fields(cls)})

    @classmethod
    def from_config(cls, config):
        values = {}
        for item in fields(cls):
            key = 'CONTROLLER.' + item.name.upper()
            value = config.get(key, type(DEFAULTS['CONTROLLER'][item.name.upper()]), None)
            if value is None:
                raise ValueError(f'{key} cannot be converted to its registered type')
            values[item.name] = value
        return cls(**values)
