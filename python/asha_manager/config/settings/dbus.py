from ..defaults import DEFAULTS
from ._common import DBUS_REPLY_TIMEOUT_MAX, _DBUS_INTERFACE_NAME, _DBUS_OBJECT_PATH, _ResolvedSettings, _check_argv, _check_dbus_bus_name, _check_dbus_interface_name, _check_dbus_object_path, _check_display_text, _check_text_list
from dataclasses import dataclass, field, fields
from types import MappingProxyType


_CANONICAL_UUID = r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'


def _check_dbus_error_name(key, value):
    import re
    if not isinstance(value, str) or len(value) > 255 or re.fullmatch(_DBUS_INTERFACE_NAME, value) is None:
        raise ValueError(f'{key} must be a valid D-Bus error name, not {value!r}')
    return value


def _check_dbus_error_list(key, value):
    items = _check_text_list(key, value)
    for item in items:
        _check_dbus_error_name(key, item)
    return items


@dataclass(frozen=True, slots=True)
class AgentRegistrationSettings:
    """Agent1 export and RegisterAgent arguments, captured by the
    native backend at construction, validated before any bus use."""
    agent_manager_path: str = DEFAULTS['DBUS']['AGENT_MANAGER_PATH']
    agent_path: str = DEFAULTS['DBUS']['AGENT_PATH']
    agent_capability: str = DEFAULTS['DBUS']['AGENT_CAPABILITY']
    agent_iface: str = DEFAULTS['DBUS']['AGENT_IFACE']
    # Error name of the agent's canceled authorization replies.
    agent_cancel_error: str = DEFAULTS['DBUS']['AGENT_CANCEL_ERROR']

    CONFIG_KEYS = MappingProxyType({
        'agent_manager_path': 'DBUS.AGENT_MANAGER_PATH',
        'agent_path': 'DBUS.AGENT_PATH',
        'agent_capability': 'DBUS.AGENT_CAPABILITY',
        'agent_iface': 'DBUS.AGENT_IFACE',
        'agent_cancel_error': 'DBUS.AGENT_CANCEL_ERROR',
    })
    # BlueZ agent API (doc/org.bluez.AgentManager.rst) IO capabilities.
    CAPABILITIES = ('DisplayOnly', 'DisplayYesNo', 'KeyboardOnly', 'NoInputNoOutput', 'KeyboardDisplay')

    def __post_init__(self):
        _check_dbus_object_path('DBUS.AGENT_MANAGER_PATH', self.agent_manager_path)
        _check_dbus_object_path('DBUS.AGENT_PATH', self.agent_path, allow_root=False)
        if self.agent_capability not in self.CAPABILITIES:
            raise ValueError('DBUS.AGENT_CAPABILITY must be one of ' + ', '.join(self.CAPABILITIES))
        _check_dbus_interface_name('DBUS.AGENT_IFACE', self.agent_iface)
        # dbus-python exports Introspectable/Properties on the same object.
        if self.agent_iface.startswith('org.freedesktop.DBus.'):
            raise ValueError('DBUS.AGENT_IFACE must not be an org.freedesktop.DBus.* standard interface')
        _check_dbus_error_name('DBUS.AGENT_CANCEL_ERROR', self.agent_cancel_error)

    @classmethod
    def from_config(cls, config):
        # A string hint never fails conversion; non-strings are rejected above.
        return cls(**{name: config.get(key, str, cls.__dataclass_fields__[name].default)
                      for name, key in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{name: getattr(source, name) for name in cls.CONFIG_KEYS if hasattr(source, name)})


@dataclass(frozen=True, slots=True)
class DBusErrorPolicySettings:
    """Native-backend D-Bus error classification, captured once by
    the proxy and the BlueZ interface. Lists never match when empty."""
    manual_pair_retryable_errors: tuple = tuple(DEFAULTS['DBUS']['MANUAL_PAIR_RETRYABLE_ERRORS'])
    manual_pair_abort_error: str = DEFAULTS['DBUS']['MANUAL_PAIR_ABORT_ERROR']
    manual_pair_abort_detail: str = DEFAULTS['DBUS']['MANUAL_PAIR_ABORT_DETAIL']
    manual_pair_rejected_errors: tuple = tuple(DEFAULTS['DBUS']['MANUAL_PAIR_REJECTED_ERRORS'])
    connect_unknown_outcome_errors: tuple = tuple(DEFAULTS['DBUS']['CONNECT_UNKNOWN_OUTCOME_ERRORS'])
    discovery_in_progress_errors: tuple = tuple(DEFAULTS['DBUS']['DISCOVERY_IN_PROGRESS_ERRORS'])
    missing_object_error_markers: tuple = tuple(DEFAULTS['DBUS']['MISSING_OBJECT_ERROR_MARKERS'])
    stale_object_error_markers: tuple = tuple(DEFAULTS['DBUS']['STALE_OBJECT_ERROR_MARKERS'])
    gatt_read_unsupported_error_suffixes: tuple = tuple(DEFAULTS['DBUS']['GATT_READ_UNSUPPORTED_ERROR_SUFFIXES'])
    gatt_read_timeout_error_suffixes: tuple = tuple(DEFAULTS['DBUS']['GATT_READ_TIMEOUT_ERROR_SUFFIXES'])
    pair_timeout_error_markers: tuple = tuple(DEFAULTS['DBUS']['PAIR_TIMEOUT_ERROR_MARKERS'])

    CONFIG_KEYS = MappingProxyType({name: 'DBUS.' + name.upper() for name in (
        'manual_pair_retryable_errors', 'manual_pair_abort_error', 'manual_pair_abort_detail',
        'manual_pair_rejected_errors', 'connect_unknown_outcome_errors', 'discovery_in_progress_errors',
        'missing_object_error_markers', 'stale_object_error_markers', 'gatt_read_unsupported_error_suffixes',
        'gatt_read_timeout_error_suffixes', 'pair_timeout_error_markers')})
    ERROR_NAME_LISTS = ('manual_pair_retryable_errors', 'manual_pair_rejected_errors',
                        'connect_unknown_outcome_errors', 'discovery_in_progress_errors')

    def __post_init__(self):
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if name in self.ERROR_NAME_LISTS:
                object.__setattr__(self, name, _check_dbus_error_list(key, value))
            elif name == 'manual_pair_abort_error':
                if value != '':
                    _check_dbus_error_name(key, value)
            elif name == 'manual_pair_abort_detail':
                _check_display_text(key, value)
            else:
                object.__setattr__(self, name, _check_text_list(key, value))
        overlap = set(self.manual_pair_retryable_errors) & set(self.manual_pair_rejected_errors)
        if overlap:
            raise ValueError('DBUS.MANUAL_PAIR_RETRYABLE_ERRORS and DBUS.MANUAL_PAIR_REJECTED_ERRORS '
                             'must be disjoint: ' + ', '.join(sorted(overlap)))

    def manual_pair_outcome(self, name, message):
        """'retryable', 'rejected' or None (unresolved) for a manual Pair/Connect error."""
        if (self.manual_pair_abort_error and self.manual_pair_abort_detail
                and name == self.manual_pair_abort_error and self.manual_pair_abort_detail in message):
            return 'retryable'
        if name in self.manual_pair_retryable_errors:
            return 'retryable'
        if name in self.manual_pair_rejected_errors:
            return 'rejected'
        return None

    @staticmethod
    def _contains(markers, name, message):
        return any(marker in name or marker in message for marker in markers)

    def is_missing_object(self, name, message):
        return self._contains(self.missing_object_error_markers, name, message)

    def is_stale_object(self, name, message):
        return self.is_missing_object(name, message) or self._contains(
            self.stale_object_error_markers, name, message)

    def is_pair_timeout(self, name, message):
        return self._contains(self.pair_timeout_error_markers, name, message)

    @classmethod
    def from_config(cls, config):
        values = {}
        for name, key in cls.CONFIG_KEYS.items():
            default = cls.__dataclass_fields__[name].default
            hint = str if isinstance(default, str) else list
            values[name] = config.get(key, hint, default if hint is str else list(default))
        return cls(**values)

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{name: getattr(source, name) for name in cls.CONFIG_KEYS if hasattr(source, name)})


@dataclass(frozen=True, slots=True)
class BluezProtocolSettings:
    """BlueZ object-model names for the native backend, controller recovery and
    the CLI property reader: D-Bus ABI, validated before any bus or command use.

    Short-UUID expansion must produce the lowercase canonical 128-bit form that
    BlueZ reports, for every representative input the pattern accepts.
    """
    service_name: str = DEFAULTS['DBUS']['SERVICE_NAME']
    device_iface: str = DEFAULTS['DBUS']['DEVICE_IFACE']
    adapter_iface: str = DEFAULTS['DBUS']['ADAPTER_IFACE']
    gatt_service_iface: str = DEFAULTS['DBUS']['GATT_SERVICE_IFACE']
    gatt_char_iface: str = DEFAULTS['DBUS']['GATT_CHAR_IFACE']
    object_manager_iface: str = DEFAULTS['DBUS']['OBJECT_MANAGER_IFACE']
    properties_iface: str = DEFAULTS['DBUS']['PROPERTIES_IFACE']
    agent_manager_iface: str = DEFAULTS['DBUS']['AGENT_MANAGER_IFACE']
    uuid_base_fmt: str = DEFAULTS['DBUS']['UUID_BASE_FMT']
    short_uuid_pattern: str = DEFAULTS['DBUS']['SHORT_UUID_PATTERN']
    short_uuid_regex: object = field(init=False, repr=False, compare=False)

    CONFIG_KEYS = MappingProxyType({
        'service_name': 'DBUS.SERVICE_NAME',
        'device_iface': 'DBUS.DEVICE_IFACE',
        'adapter_iface': 'DBUS.ADAPTER_IFACE',
        'gatt_service_iface': 'DBUS.GATT_SERVICE_IFACE',
        'gatt_char_iface': 'DBUS.GATT_CHAR_IFACE',
        'object_manager_iface': 'DBUS.OBJECT_MANAGER_IFACE',
        'properties_iface': 'DBUS.PROPERTIES_IFACE',
        'agent_manager_iface': 'DBUS.AGENT_MANAGER_IFACE',
        'uuid_base_fmt': 'DBUS.UUID_BASE_FMT',
        'short_uuid_pattern': 'DBUS.SHORT_UUID_PATTERN',
    })
    # Interface names the consumers dispatch on; they must be distinct.
    INTERFACES = ('device_iface', 'adapter_iface', 'gatt_service_iface', 'gatt_char_iface',
                  'object_manager_iface', 'properties_iface', 'agent_manager_iface')
    # Representative lowercase inputs: 1-8 hex digits, second 4- and 8-digit
    # values (an expansion must depend on its input), a 0x form and a full UUID.
    UUID_PROBES = ('a', 'ab', 'abc', 'abcd', 'abcde', 'abcdef', 'abcdef1', 'abcdef12', '1234',
                   '12345678', '0xabcd', 'abcdef12-3456-7890-abcd-ef1234567890')

    def __post_init__(self):
        import re
        _check_dbus_bus_name('DBUS.SERVICE_NAME', self.service_name)
        owners = {}
        for name in self.INTERFACES:
            value = getattr(self, name)
            _check_dbus_interface_name(self.CONFIG_KEYS[name], value)
            if value in owners:
                raise ValueError(f'{self.CONFIG_KEYS[owners[value]]} and {self.CONFIG_KEYS[name]} '
                                 'must name different interfaces')
            owners[value] = name
        base = self.uuid_base_fmt
        try:
            base % 'abcd'
        except (TypeError, ValueError):
            raise ValueError('DBUS.UUID_BASE_FMT must be a %-format string with one %s slot') from None
        if not isinstance(self.short_uuid_pattern, str):
            raise ValueError('DBUS.SHORT_UUID_PATTERN must be a regular expression string')
        try:
            regex = re.compile(self.short_uuid_pattern)
        except re.error as exc:
            raise ValueError(f'DBUS.SHORT_UUID_PATTERN must be a valid regular expression: {exc}') from None
        # Every input the pattern accepts is expanded; the result must keep the
        # input and be the form BlueZ reports, or lookups can never match.
        for probe in self.UUID_PROBES:
            if regex.match(probe) is None:
                continue
            result = base % probe
            if probe not in result or re.fullmatch(_CANONICAL_UUID, result) is None:
                raise ValueError(f'DBUS.UUID_BASE_FMT expands {probe!r} (accepted by DBUS.SHORT_UUID_PATTERN) '
                                 f'to {result!r}, not a lowercase canonical 128-bit UUID containing it')
        object.__setattr__(self, 'short_uuid_regex', regex)

    @classmethod
    def from_config(cls, config):
        # A string hint never fails conversion (non-strings come back unchanged
        # and are rejected here), so the registered default is only a seam for
        # carriers that return the fallback; it masks no configured value.
        return cls(**{name: config.get(key, str, cls.__dataclass_fields__[name].default)
                      for name, key in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{name: getattr(source, name) for name in cls.CONFIG_KEYS if hasattr(source, name)})


@dataclass(frozen=True, slots=True)
class BluetoothObjectSettings:
    """Validated adapter/advertisement identities, including compatibility names."""
    adapter_path: str = DEFAULTS['DBUS']['ADAPTER_PATH']
    ad_manager_iface: str = DEFAULTS['DBUS']['AD_MANAGER_IFACE']
    ad_path_base: str = DEFAULTS['DBUS']['AD_PATH_BASE']
    CONFIG_KEYS = MappingProxyType({
        'adapter_path': 'DBUS.ADAPTER_PATH',
        'ad_manager_iface': 'DBUS.AD_MANAGER_IFACE',
        'ad_path_base': 'DBUS.AD_PATH_BASE',
    })

    def __post_init__(self):
        # Reuse the established protocol validation, not a second ABI grammar.
        AdvertisementSettings(**{name: getattr(self, name) for name in self.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, cls.__dataclass_fields__[name].default)
                      for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class AdvertisementSettings:
    """Validated export/cleanup profile; signatures remain the D-Bus ABI."""
    ad_path_base: str = DEFAULTS['DBUS']['AD_PATH_BASE']
    ad_iface: str = DEFAULTS['DBUS']['AD_IFACE']
    ad_type: str = DEFAULTS['BT']['AD_TYPE']
    volume_id: str = DEFAULTS['GATT']['VOLUME_ID']
    ad_local_name: str = DEFAULTS['BT']['AD_LOCAL_NAME']
    ad_includes: tuple[str, ...] = tuple(DEFAULTS['BT']['AD_INCLUDES'])
    interface_wait_timeout: float = DEFAULTS['BT']['AD_INTERFACE_WAIT_TIMEOUT']
    properties_iface: str = DEFAULTS['DBUS']['PROPERTIES_IFACE']
    legacy_advertising: bool = DEFAULTS['BT']['AD_LEGACY_ADVERTISING']
    service_name: str = DEFAULTS['DBUS']['SERVICE_NAME']
    adapter_path: str = DEFAULTS['DBUS']['ADAPTER_PATH']
    ad_manager_iface: str = DEFAULTS['DBUS']['AD_MANAGER_IFACE']
    unregister_timeout: float = DEFAULTS['DBUS']['ADVERTISEMENT_TIMEOUT']
    stop_join_timeout: float = DEFAULTS['BT']['AD_THREAD_JOIN_TIMEOUT']

    CONFIG_KEYS = {
        'ad_path_base': 'DBUS.AD_PATH_BASE', 'ad_iface': 'DBUS.AD_IFACE',
        'ad_type': 'BT.AD_TYPE', 'volume_id': 'GATT.VOLUME_ID',
        'ad_local_name': 'BT.AD_LOCAL_NAME', 'ad_includes': 'BT.AD_INCLUDES',
        'interface_wait_timeout': 'BT.AD_INTERFACE_WAIT_TIMEOUT',
        'properties_iface': 'DBUS.PROPERTIES_IFACE',
        'legacy_advertising': 'BT.AD_LEGACY_ADVERTISING',
        'service_name': 'DBUS.SERVICE_NAME', 'adapter_path': 'DBUS.ADAPTER_PATH',
        'ad_manager_iface': 'DBUS.AD_MANAGER_IFACE',
        'unregister_timeout': 'DBUS.ADVERTISEMENT_TIMEOUT',
        'stop_join_timeout': 'BT.AD_THREAD_JOIN_TIMEOUT',
    }

    def __post_init__(self):
        import math
        import re
        for field_name in ('ad_iface', 'properties_iface', 'ad_manager_iface'):
            _check_dbus_interface_name(self.CONFIG_KEYS[field_name], getattr(self, field_name))
        if self.ad_iface == self.properties_iface:
            raise ValueError('DBUS.AD_IFACE and DBUS.PROPERTIES_IFACE must be distinct export interfaces')
        for field_name in ('ad_path_base', 'adapter_path'):
            value = getattr(self, field_name)
            # The base is concatenated with a nonnegative integer index.
            path = value + '0' if field_name == 'ad_path_base' and isinstance(value, str) else value
            if not isinstance(path, str) or re.fullmatch(_DBUS_OBJECT_PATH, path) is None:
                raise ValueError(f'{self.CONFIG_KEYS[field_name]} must yield a valid D-Bus object path')
        _check_dbus_bus_name('DBUS.SERVICE_NAME', self.service_name)
        if self.ad_type not in ('peripheral', 'broadcast'):
            raise ValueError('BT.AD_TYPE must be peripheral or broadcast')
        if not isinstance(self.ad_local_name, str) or '\0' in self.ad_local_name:
            raise ValueError('BT.AD_LOCAL_NAME must be a D-Bus string without NUL')
        try:
            self.ad_local_name.encode('utf-8')
        except UnicodeError as exc:
            raise ValueError('BT.AD_LOCAL_NAME must be valid UTF-8 text') from exc
        if (not isinstance(self.volume_id, str) or
            re.fullmatch(r'(?:[0-9A-Fa-f]{4}|[0-9A-Fa-f]{8}|[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12})', self.volume_id) is None):
            raise ValueError('GATT.VOLUME_ID must be a 16/32-bit or canonical 128-bit Bluetooth UUID')
        if (not isinstance(self.ad_includes, (list, tuple)) or
            any(not isinstance(v, str) or not v or '\0' in v for v in self.ad_includes)):
            raise ValueError('BT.AD_INCLUDES must contain nonempty D-Bus strings without NUL')
        try:
            for value in self.ad_includes:
                value.encode('utf-8')
        except UnicodeError as exc:
            raise ValueError('BT.AD_INCLUDES must contain valid UTF-8 text') from exc
        if 'local-name' in self.ad_includes:
            raise ValueError('BT.AD_INCLUDES local-name conflicts with the exported BT.AD_LOCAL_NAME property')
        object.__setattr__(self, 'ad_includes', tuple(self.ad_includes))
        if type(self.legacy_advertising) is not bool:
            raise ValueError('BT.AD_LEGACY_ADVERTISING must be boolean')
        for field_name in ('interface_wait_timeout', 'unregister_timeout', 'stop_join_timeout'):
            value = getattr(self, field_name)
            minimum = 0 if field_name == 'stop_join_timeout' else .001
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value < minimum:
                raise ValueError(f'{self.CONFIG_KEYS[field_name]} must be finite seconds >= {minimum}')

    @classmethod
    def from_config(cls, config):
        values = {}
        for field_name, key in cls.CONFIG_KEYS.items():
            section, name = key.split('.')
            default = DEFAULTS[section][name]
            values[field_name] = config.get(key, type(default), default)
        return cls(**values)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        # Retain useful namespace-based direct construction without retaining
        # mutable collections or allowing validation after an export side effect.
        return cls(**{f.name: getattr(settings, f.name, f.default) for f in fields(cls)})


@dataclass(frozen=True, slots=True)
class DBusOperationSettings(_ResolvedSettings):
    """Native D-Bus operation budgets, captured once by the proxy facade and
    the worker-side interface.

    Caller waits (queue.get/join/sleep) stay within threading.TIMEOUT_MAX,
    reply deadlines handed to dbus-python within 0.001..INT_MAX ms, and each
    dedicated caller budget covers its reply deadline.
    """
    SECTION = 'DBUS'
    connect_proxy_margin: float = DEFAULTS['DBUS']['CONNECT_PROXY_MARGIN']
    startup_proxy_margin: float = DEFAULTS['DBUS']['STARTUP_PROXY_MARGIN']
    agent_proxy_timeout: float = DEFAULTS['DBUS']['AGENT_PROXY_TIMEOUT']
    agent_wire_timeout: float = DEFAULTS['DBUS']['AGENT_WIRE_TIMEOUT']
    manual_pair_proxy_timeout: float = DEFAULTS['DBUS']['MANUAL_PAIR_PROXY_TIMEOUT']
    manual_pair_wire_timeout: float = DEFAULTS['DBUS']['MANUAL_PAIR_WIRE_TIMEOUT']
    adapter_property_timeout: float = DEFAULTS['DBUS']['ADAPTER_PROPERTY_TIMEOUT']
    discovery_timeout: float = DEFAULTS['DBUS']['DISCOVERY_TIMEOUT']
    power_off_timeout: float = DEFAULTS['DBUS']['POWER_OFF_TIMEOUT']
    advertisement_timeout: float = DEFAULTS['DBUS']['ADVERTISEMENT_TIMEOUT']
    async_wire_timeout_cap: float = DEFAULTS['DBUS']['ASYNC_WIRE_TIMEOUT_CAP']
    async_wire_budget_fraction: float = DEFAULTS['DBUS']['ASYNC_WIRE_BUDGET_FRACTION']
    call_timeout: float = DEFAULTS['DBUS']['CALL_TIMEOUT']
    connect_timeout: float = DEFAULTS['DBUS']['CONNECT_TIMEOUT']
    pair_timeout: float = DEFAULTS['DBUS']['PAIR_TIMEOUT']
    worker_join_timeout: float = DEFAULTS['DBUS']['WORKER_JOIN_TIMEOUT']
    mainloop_start_delay: float = DEFAULTS['DBUS']['MAINLOOP_START_DELAY']
    interface_wait_timeout: float = DEFAULTS['DBUS']['INTERFACE_WAIT_TIMEOUT']
    interface_wait_poll_interval: float = DEFAULTS['DBUS']['INTERFACE_WAIT_POLL_INTERVAL']
    pair_proxy_margin: float = DEFAULTS['DBUS']['PAIR_PROXY_MARGIN']

    # Waits in this process: queue.get(), Thread.join() and time.sleep().
    CALLER_WAITS = ('call_timeout', 'agent_proxy_timeout', 'manual_pair_proxy_timeout',
                    'interface_wait_timeout', 'interface_wait_poll_interval')
    NONNEGATIVE = ('worker_join_timeout', 'mainloop_start_delay', 'connect_proxy_margin',
                   'startup_proxy_margin', 'pair_proxy_margin')
    # Reply deadlines passed to dbus-python as timeout=.
    REPLY_DEADLINES = ('connect_timeout', 'pair_timeout', 'agent_wire_timeout',
                       'manual_pair_wire_timeout', 'adapter_property_timeout', 'discovery_timeout',
                       'power_off_timeout', 'advertisement_timeout', 'async_wire_timeout_cap')

    def __post_init__(self):
        import math
        import threading

        def finite(name):
            value = getattr(self, name)
            try:
                ok = (not isinstance(value, bool) and isinstance(value, (int, float))
                      and math.isfinite(value))
            except OverflowError:
                ok = False
            if not ok:
                raise ValueError(f'DBUS.{name.upper()} requires a finite number, not {value!r}')
            return value

        for name in self.CALLER_WAITS:
            if not 0 < finite(name) <= threading.TIMEOUT_MAX:
                raise ValueError(f'DBUS.{name.upper()} requires seconds > 0 up to threading.TIMEOUT_MAX')
        for name in self.NONNEGATIVE:
            if not 0 <= finite(name) <= threading.TIMEOUT_MAX:
                raise ValueError(f'DBUS.{name.upper()} requires seconds >= 0 up to threading.TIMEOUT_MAX')
        for name in self.REPLY_DEADLINES:
            if not 0.001 <= finite(name) <= DBUS_REPLY_TIMEOUT_MAX:
                raise ValueError(f'DBUS.{name.upper()} requires a D-Bus reply timeout of 0.001..'
                                 f'{DBUS_REPLY_TIMEOUT_MAX} seconds')
        if not 0 < finite('async_wire_budget_fraction') <= 1:
            raise ValueError('DBUS.ASYNC_WIRE_BUDGET_FRACTION requires a fraction > 0 and <= 1')
        if self.call_timeout * self.async_wire_budget_fraction < 0.001:
            raise ValueError('DBUS.CALL_TIMEOUT x DBUS.ASYNC_WIRE_BUDGET_FRACTION must leave a reply '
                             'timeout of at least 0.001 seconds')
        # A dedicated caller budget must outlast its reply deadline, so the caller
        # never abandons a reply that can still arrive.
        for proxy, wire in (('agent_proxy_timeout', 'agent_wire_timeout'),
                            ('manual_pair_proxy_timeout', 'manual_pair_wire_timeout')):
            if getattr(self, proxy) < getattr(self, wire):
                raise ValueError(f'DBUS.{proxy.upper()} must be at least DBUS.{wire.upper()}')
        if self.connect_timeout + self.connect_proxy_margin > threading.TIMEOUT_MAX:
            raise ValueError('DBUS.CONNECT_TIMEOUT + DBUS.CONNECT_PROXY_MARGIN must stay within '
                             'threading.TIMEOUT_MAX')
        if self.pair_timeout + self.pair_proxy_margin > threading.TIMEOUT_MAX:
            raise ValueError('DBUS.PAIR_TIMEOUT + DBUS.PAIR_PROXY_MARGIN must stay within '
                             'threading.TIMEOUT_MAX')

    def default_reply_deadline(self):
        """Reply deadline of an ordinary native call without its own budget:
        CALL_TIMEOUT x ASYNC_WIRE_BUDGET_FRACTION, capped by
        ASYNC_WIRE_TIMEOUT_CAP.  Never above CALL_TIMEOUT, so a proxy caller
        waiting CALL_TIMEOUT sees the timeout error instead of abandoning it.
        Also bounds the native Device1 property reads (Connected, Paired,
        Bonded, the manual-pair GetAll, get_device_property)."""
        return min(self.async_wire_timeout_cap, self.call_timeout * self.async_wire_budget_fraction)

    def pair_caller_wait(self, deadline):
        """Automatic Pair caller wait: long enough to observe the Pair deadline."""
        return max(self.call_timeout, deadline + self.pair_proxy_margin)

    def check_startup_budget(self, startup_timeout):
        """The proxy waits startup_timeout + STARTUP_PROXY_MARGIN for Agent1 startup."""
        import threading
        if startup_timeout + self.startup_proxy_margin > threading.TIMEOUT_MAX:
            raise ValueError('DBUS.STARTUP_TIMEOUT + DBUS.STARTUP_PROXY_MARGIN must stay within '
                             'threading.TIMEOUT_MAX')


@dataclass(frozen=True, slots=True)
class DBusDiagnosticSettings(_ResolvedSettings):
    SECTION = 'DBUS'
    address_parse_window: int = DEFAULTS['DBUS']['ADDRESS_PARSE_WINDOW']
    path_log_device_limit: int = DEFAULTS['DBUS']['PATH_LOG_DEVICE_LIMIT']

    def __post_init__(self):
        import sys
        # The Address value (a 17-character MAC) must fit inside the window.
        for name, minimum in (('address_parse_window', 17), ('path_log_device_limit', 0)):
            value = getattr(self, name)
            if type(value) is not int or not minimum <= value <= sys.maxsize:
                raise ValueError(f'DBUS.{name.upper()} requires an integer {minimum}..sys.maxsize, not {value!r}')

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{name: getattr(source, name) for name in cls.__dataclass_fields__ if hasattr(source, name)})


@dataclass(frozen=True, slots=True)
class DBusPathCacheSettings(_ResolvedSettings):
    """Object-path caches and CLI property-reader policy, captured once by the
    native backend and by bluetooth.dbus_property (whole-snapshot updates)."""
    SECTION = 'DBUS'
    path_miss_log_interval: float = DEFAULTS['DBUS']['PATH_MISS_LOG_INTERVAL']
    cache_max_size: int = DEFAULTS['DBUS']['CACHE_MAX_SIZE']
    path_neg_ttl: float = DEFAULTS['DBUS']['PATH_NEG_TTL']
    prop_sweep_retry_secs: float = DEFAULTS['DBUS']['PROP_SWEEP_RETRY_SECS']
    prop_read_timeout: float = DEFAULTS['DBUS']['PROP_READ_TIMEOUT']
    prop_snippet_chars: int = DEFAULTS['DBUS']['PROP_SNIPPET_CHARS']
    sysfs_adapter_dir: str = DEFAULTS['DBUS']['SYSFS_ADAPTER_DIR']
    default_adapter: str = DEFAULTS['DBUS']['DEFAULT_ADAPTER']
    connect_path_resolve_attempts: int = DEFAULTS['DBUS']['CONNECT_PATH_RESOLVE_ATTEMPTS']
    # CLI property-reader tools and the device object-path layout.
    device_path_fmt: str = DEFAULTS['DBUS']['DEVICE_PATH_FMT']
    prop_tool_order: tuple[str, ...] = tuple(DEFAULTS['DBUS']['PROP_TOOL_ORDER'])
    prop_busctl_command: tuple[str, ...] = tuple(DEFAULTS['DBUS']['PROP_BUSCTL_COMMAND'])
    prop_dbus_send_command: tuple[str, ...] = tuple(DEFAULTS['DBUS']['PROP_DBUS_SEND_COMMAND'])
    prop_gdbus_command: tuple[str, ...] = tuple(DEFAULTS['DBUS']['PROP_GDBUS_COMMAND'])
    # Derived from device_path_fmt: quoted device paths in GetManagedObjects
    # output (group 1 = path) and the adapter element of a device path.
    device_path_regex: object = field(init=False, repr=False, compare=False)
    adapter_regex: object = field(init=False, repr=False, compare=False)

    # Tool kinds: each fixes the command syntax and the output parser.
    TOOL_KINDS = ('busctl', 'dbus-send', 'gdbus')
    TOOL_COMMAND_FIELDS = MappingProxyType({
        'busctl': 'prop_busctl_command', 'dbus-send': 'prop_dbus_send_command', 'gdbus': 'prop_gdbus_command'})

    def tool_argv(self, kind):
        """argv prefix configured for one reader tool kind."""
        return getattr(self, self.TOOL_COMMAND_FIELDS[kind])

    def __post_init__(self):
        import math
        import re
        import sys
        import threading
        order = self.prop_tool_order
        if (not isinstance(order, (list, tuple)) or any(kind not in self.TOOL_KINDS for kind in order)
                or len(set(order)) != len(order)):
            raise ValueError('DBUS.PROP_TOOL_ORDER requires distinct names from busctl, dbus-send, gdbus')
        object.__setattr__(self, 'prop_tool_order', tuple(order))
        for kind, name in self.TOOL_COMMAND_FIELDS.items():
            object.__setattr__(self, name, _check_argv('DBUS.' + name.upper(), getattr(self, name)))
        fmt = self.device_path_fmt
        message = ('DBUS.DEVICE_PATH_FMT requires exactly two %s slots (adapter, address), no other % '
                   'directive, and a valid D-Bus object path when rendered')
        if not isinstance(fmt, str) or fmt.count('%s') != 2 or fmt.count('%') != 2:
            raise ValueError(message)
        try:
            _check_dbus_object_path('DBUS.DEVICE_PATH_FMT', fmt % ('hci0', 'AA_BB_CC_DD_EE_FF'), allow_root=False)
        except ValueError:
            raise ValueError(message) from None
        head, middle, tail = fmt.split('%s')
        element = '[A-Za-z0-9_]+'
        object.__setattr__(self, 'device_path_regex', re.compile(
            r'["\'](' + re.escape(head) + element + re.escape(middle) + element + re.escape(tail) + r')["\']'))
        object.__setattr__(self, 'adapter_regex', re.compile(re.escape(head) + '(' + element + ')' + re.escape(middle)))
        attempts = self.connect_path_resolve_attempts
        if type(attempts) is not int or not 1 <= attempts <= 10:
            raise ValueError(f'DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS requires an integer 1..10, not {attempts!r}')

        def finite(name):
            value = getattr(self, name)
            try:
                ok = (not isinstance(value, bool) and isinstance(value, (int, float))
                      and math.isfinite(value))
            except OverflowError:
                ok = False
            if not ok:
                raise ValueError(f'DBUS.{name.upper()} requires a finite number, not {value!r}')
            return value

        for name in ('path_miss_log_interval', 'path_neg_ttl', 'prop_sweep_retry_secs'):
            if finite(name) < 0:
                raise ValueError(f'DBUS.{name.upper()} requires seconds >= 0')
        # subprocess.run() waits at most this long for each reader command.
        if not 0 < finite('prop_read_timeout') <= threading.TIMEOUT_MAX:
            raise ValueError('DBUS.PROP_READ_TIMEOUT requires seconds > 0 up to threading.TIMEOUT_MAX')
        for name, minimum in (('cache_max_size', 1), ('prop_snippet_chars', 0)):
            value = getattr(self, name)
            if type(value) is not int or not minimum <= value <= sys.maxsize:
                raise ValueError(f'DBUS.{name.upper()} requires an integer {minimum}..sys.maxsize, not {value!r}')
        if (not isinstance(self.sysfs_adapter_dir, str) or not self.sysfs_adapter_dir
                or '\0' in self.sysfs_adapter_dir):
            raise ValueError('DBUS.SYSFS_ADAPTER_DIR requires a nonempty path without NUL')
        # The name becomes an element of /org/bluez/<adapter>/dev_<address>.
        if (not isinstance(self.default_adapter, str)
                or re.fullmatch(r'[A-Za-z0-9_]+', self.default_adapter) is None):
            raise ValueError('DBUS.DEFAULT_ADAPTER must be a D-Bus object-path element ([A-Za-z0-9_]+)')

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{item.name: getattr(source, item.name) for item in fields(cls)
                      if item.init and hasattr(source, item.name)})


@dataclass(frozen=True, slots=True)
class DBusLifecycleSettings(_ResolvedSettings):
    """Strict Agent1 barrier; unsupported fallback is rejected before transport."""
    SECTION = 'DBUS'
    agent: bool = DEFAULTS['DBUS']['AGENT']
    agent_proceed_on_failure: bool = DEFAULTS['DBUS']['AGENT_PROCEED_ON_FAILURE']
    power_control: bool = DEFAULTS['DBUS']['POWER_CONTROL']
    adapter_path: str = DEFAULTS['DBUS']['ADAPTER_PATH']

    def __post_init__(self):
        for name in ('agent', 'agent_proceed_on_failure', 'power_control'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'DBUS.{name.upper()} requires a boolean, not {getattr(self, name)!r}')
        if self.agent_proceed_on_failure:
            raise ValueError('DBUS.AGENT_PROCEED_ON_FAILURE=True is unsupported; '
                             'Agent1 registration must succeed when enabled')


@dataclass(frozen=True, slots=True)
class DBusDiscoverySettings(_ResolvedSettings):
    """Native discovery-session policy, captured once by BluezDBusInterface and
    handed to its DiscoverySession.

    DISCOVERY_VERIFY_STOPPED_SIGNAL: an Adapter1 Discovering=false signal is
    verified against the adapter's Discovering property on the next scanner poll
    instead of releasing the session outright.
    """
    SECTION = 'DBUS'
    discovery_verify_stopped_signal: bool = DEFAULTS['DBUS']['DISCOVERY_VERIFY_STOPPED_SIGNAL']

    def __post_init__(self):
        if type(self.discovery_verify_stopped_signal) is not bool:
            raise ValueError('DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL requires a boolean, not '
                             f'{self.discovery_verify_stopped_signal!r}')


@dataclass(frozen=True, slots=True)
class DBusPairStateSettings(_ResolvedSettings):
    """Automatic-pairing policy for an unknown pairing state, captured once by
    BluezDBusInterface.

    PAIR_UNKNOWN_STATE_POLICY decides pair_device() when a Device1 Paired or
    Bonded read fails or times out: FAIL_CLOSED issues no Pair (Paired=True
    still skips when only Bonded is unreadable); FAIL_OPEN issues Pair as if
    the device were unpaired.  Read values and a missing Bonded property are
    not an unknown state and are decided the same way under both.
    """
    SECTION = 'DBUS'
    FAIL_CLOSED = 'fail_closed'
    FAIL_OPEN = 'fail_open'
    pair_unknown_state_policy: str = DEFAULTS['DBUS']['PAIR_UNKNOWN_STATE_POLICY']

    def __post_init__(self):
        if self.pair_unknown_state_policy not in (self.FAIL_CLOSED, self.FAIL_OPEN):
            raise ValueError('DBUS.PAIR_UNKNOWN_STATE_POLICY requires fail_closed or fail_open, not '
                             f'{self.pair_unknown_state_policy!r}')
