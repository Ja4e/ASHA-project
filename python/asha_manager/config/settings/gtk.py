from ..defaults import DEFAULTS
from ._common import DeviceNameSettings, _ResolvedSettings, _check_display_text
from dataclasses import dataclass, field, fields
from types import MappingProxyType


def _check_format_template(key, value, allowed):
    """Display template whose only str.format fields are *allowed*."""
    import string
    _check_display_text(key, value)
    try:
        names = {name for _text, name, _spec, _conv in string.Formatter().parse(value) if name is not None}
    except ValueError as exc:
        raise ValueError(f'{key} has unbalanced braces (write {{{{ and }}}} for literal braces)') from exc
    if not names <= set(allowed):
        raise ValueError(f'{key} may only use the fields ' + ', '.join('{%s}' % name for name in allowed))
    try:
        value.format(**{name: ('0xE0' if name == 'volume' else 1) for name in allowed})
    except (ValueError, TypeError, KeyError, IndexError) as exc:
        raise ValueError(f'{key} is not a valid format template: {exc}') from exc
    return value


@dataclass(frozen=True, slots=True)
class GtkSettings:
    widget_create_timeout: float
    widget_poll_interval: float
    restart_close_timeout: float
    thread_join_timeout: float
    keep_on_reconnect: bool
    application_id: str
    window_title: str
    window_width: int
    window_height: int
    margin: int
    latency_min: int
    latency_max: int
    latency_step: int
    # Vertical/horizontal box spacing (GTK.LAYOUT_SPACING).
    layout_spacing: int = DEFAULTS['GTK']['LAYOUT_SPACING']
    # Max input length of the GATT hex-volume entry
    # (GTK.GATT_VOLUME_ENTRY_MAX_LEN).
    gatt_volume_entry_max_len: int = DEFAULTS['GTK']['GATT_VOLUME_ENTRY_MAX_LEN']
    # Event-wait slice while polling for window creation
    # (GTK.WINDOW_READY_POLL_SLICE).
    window_ready_poll_slice: float = DEFAULTS['GTK']['WINDOW_READY_POLL_SLICE']
    gatt_row_max_width: int = DEFAULTS['GTK']['GATT_ROW_MAX_WIDTH']
    gatt_only_title: str = DEFAULTS['GTK']['GATT_ONLY_TITLE']

    ui_poll_interval: float = DEFAULTS['GTK']['UI_POLL_INTERVAL']
    # Visible window text (display only; no behavior depends on it).
    restart_button_label: str = DEFAULTS['GTK']['RESTART_BUTTON_LABEL']
    devices_none_text: str = DEFAULTS['GTK']['DEVICES_NONE_TEXT']
    devices_prefix: str = DEFAULTS['GTK']['DEVICES_PREFIX']
    apply_button_label: str = DEFAULTS['GTK']['APPLY_BUTTON_LABEL']
    reset_button_label: str = DEFAULTS['GTK']['RESET_BUTTON_LABEL']
    reset_button_tooltip: str = DEFAULTS['GTK']['RESET_BUTTON_TOOLTIP']
    latency_heading: str = DEFAULTS['GTK']['LATENCY_HEADING']
    gatt_volume_heading: str = DEFAULTS['GTK']['GATT_VOLUME_HEADING']
    gatt_trigger_label: str = DEFAULTS['GTK']['GATT_TRIGGER_LABEL']
    gatt_invalid_placeholder: str = DEFAULTS['GTK']['GATT_INVALID_PLACEHOLDER']
    gatt_volume_tooltip: str = DEFAULTS['GTK']['GATT_VOLUME_TOOLTIP']
    gatt_mixed_placeholder: str = DEFAULTS['GTK']['GATT_MIXED_PLACEHOLDER']
    gatt_unreadable_placeholder: str = DEFAULTS['GTK']['GATT_UNREADABLE_PLACEHOLDER']
    gatt_applied_tooltip_header: str = DEFAULTS['GTK']['GATT_APPLIED_TOOLTIP_HEADER']
    # Manual-GATT readiness/status text produced by the window itself.
    gatt_unavailable_text: str = DEFAULTS['GTK']['GATT_UNAVAILABLE_TEXT']
    gatt_entry_invalid_text: str = DEFAULTS['GTK']['GATT_ENTRY_INVALID_TEXT']
    gatt_empty_entry_status: str = DEFAULTS['GTK']['GATT_EMPTY_ENTRY_STATUS']
    gatt_invalid_entry_status: str = DEFAULTS['GTK']['GATT_INVALID_ENTRY_STATUS']
    gatt_queued_template: str = DEFAULTS['GTK']['GATT_QUEUED_TEMPLATE']
    TEXT_FIELDS = ('restart_button_label', 'devices_none_text', 'devices_prefix', 'apply_button_label', 'reset_button_label', 'reset_button_tooltip', 'latency_heading', 'gatt_volume_heading', 'gatt_trigger_label', 'gatt_invalid_placeholder', 'gatt_volume_tooltip', 'gatt_mixed_placeholder', 'gatt_unreadable_placeholder', 'gatt_applied_tooltip_header',
                   'gatt_unavailable_text', 'gatt_entry_invalid_text', 'gatt_empty_entry_status',
                   'gatt_invalid_entry_status')
    TIMING_FIELDS = frozenset({'widget_create_timeout', 'widget_poll_interval',
        'restart_close_timeout', 'thread_join_timeout', 'window_ready_poll_slice', 'ui_poll_interval'})
    POSITIVE_TIMINGS = frozenset({'widget_poll_interval', 'window_ready_poll_slice', 'ui_poll_interval'})

    LAYOUT_DOMAINS = MappingProxyType({
        'window_width': (-1, 2**31-1), 'window_height': (-1, 2**31-1),
        'margin': (0, 2**31-1), 'latency_min': (0, 500), 'latency_max': (0, 500),
        'latency_step': (1, 2**31-1), 'layout_spacing': (0, 100),
        'gatt_volume_entry_max_len': (1, 128),
    })
    APPLICATION_ID_PATTERN = r'[A-Za-z_-][A-Za-z0-9_-]*(?:\.[A-Za-z_-][A-Za-z0-9_-]*)+'

    def __post_init__(self):
        import math
        import threading
        for name in self.TIMING_FIELDS:
            value = getattr(self, name)
            if (isinstance(value, bool) or not isinstance(value, (int, float))
                    or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value)):
                raise ValueError(f'GTK.{name.upper()} requires finite nonnegative platform-sized seconds')
            if name in self.POSITIVE_TIMINGS and value == 0:
                raise ValueError(f'GTK.{name.upper()} must be positive')
        if type(self.keep_on_reconnect) is not bool:
            raise ValueError('GTK.KEEP_ON_RECONNECT requires boolean')

        if type(self.gatt_row_max_width) is not int or self.gatt_row_max_width <= 0:
            raise ValueError('GTK.GATT_ROW_MAX_WIDTH must be a positive integer')
        for name, (low, high) in self.LAYOUT_DOMAINS.items():
            value = getattr(self, name)
            if type(value) is not int or not low <= value <= high:
                raise ValueError(f'GTK.{name.upper()} requires integer {low}..{high}')
        if self.latency_min > self.latency_max:
            raise ValueError('GTK.LATENCY_MIN must not exceed GTK.LATENCY_MAX')
        # GLib application IDs use the D-Bus well-known bus-name grammar
        # (g_application_id_is_valid): >= 2 dot-separated elements of
        # [A-Za-z0-9_-], no element starting with a digit, at most 255 chars.
        import re
        if (not isinstance(self.application_id, str) or len(self.application_id) > 255
                or re.fullmatch(self.APPLICATION_ID_PATTERN, self.application_id) is None):
            raise ValueError('GTK_APP.APPLICATION_ID must be a valid GLib application ID '
                             f'(reverse-DNS, e.g. com.asha.manager), not {self.application_id!r}')
        if not isinstance(self.window_title, str) or '\0' in self.window_title:
            raise ValueError('GTK.WINDOW_TITLE requires NUL-free text')
        try:
            self.window_title.encode('utf-8')
        except UnicodeEncodeError as exc:
            raise ValueError('GTK.WINDOW_TITLE requires valid UTF-8 text') from exc
        for name in self.TEXT_FIELDS:
            _check_display_text('GTK.' + name.upper(), getattr(self, name))
        _check_format_template('GTK.GATT_QUEUED_TEMPLATE', self.gatt_queued_template, ('volume',))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{item.name: getattr(settings, item.name, item.default) for item in fields(cls)})

    @classmethod
    def from_config(cls, config):
        values = {}
        for item in fields(cls):
            section = 'GTK_APP' if item.name == 'application_id' else 'GTK'
            key = item.name.upper()
            default = DEFAULTS[section][key]
            fallback = None if (item.name in cls.LAYOUT_DOMAINS or item.name in cls.TIMING_FIELDS
                                or item.name in ('window_title', 'keep_on_reconnect', 'application_id')) else default
            values[item.name] = config.get(section + '.' + key, type(default), fallback)
        return cls(**values)


@dataclass(frozen=True, slots=True)
class NoDeviceStartupSettings:
    """Startup-only guard; never interprets an empty discovery result as terminal."""
    gtk_enabled: bool = DEFAULTS['GTK']['ENABLED']
    exit_code: int = DEFAULTS['APP']['EXIT_CODE_NO_DEVICES']
    names: DeviceNameSettings = field(default_factory=DeviceNameSettings)

    def __post_init__(self):
        if type(self.gtk_enabled) is not bool:
            raise ValueError('GTK.ENABLED requires boolean')
        if type(self.exit_code) is not int or not 0 <= self.exit_code <= 255:
            raise ValueError('APP.EXIT_CODE_NO_DEVICES requires integer exit status 0..255')
        if not isinstance(self.names, DeviceNameSettings):
            raise ValueError('No-device startup requires captured DeviceNameSettings')

    @property
    def should_exit(self):
        return not self.gtk_enabled and not self.names.primary_devices and not self.names.secondary_devices

    @classmethod
    def from_config(cls, config):
        return cls(config.get('GTK.ENABLED', bool, None),
                   config.get('APP.EXIT_CODE_NO_DEVICES', int, None),
                   DeviceNameSettings.from_config(config))


@dataclass(frozen=True, slots=True)
class ManualGattTextSettings:
    """Visible manual-GATT readiness/status text (GTK.GATT_* texts),
    captured once by ManualGattController. Display only: readiness and outcomes
    are decided by the controller, never by these strings."""
    ready_text: str = DEFAULTS['GTK']['GATT_READY_TEXT']
    busy_text: str = DEFAULTS['GTK']['GATT_BUSY_TEXT']
    settings_error_prefix: str = DEFAULTS['GTK']['GATT_SETTINGS_ERROR_PREFIX']
    disabled_text: str = DEFAULTS['GTK']['GATT_DISABLED_TEXT']
    no_devices_text: str = DEFAULTS['GTK']['GATT_NO_DEVICES_TEXT']
    invalid_volume_status: str = DEFAULTS['GTK']['GATT_INVALID_VOLUME_STATUS']
    disabled_status: str = DEFAULTS['GTK']['GATT_DISABLED_STATUS']
    no_devices_status: str = DEFAULTS['GTK']['GATT_NO_DEVICES_STATUS']
    busy_status: str = DEFAULTS['GTK']['GATT_BUSY_STATUS']
    superseded_status: str = DEFAULTS['GTK']['GATT_SUPERSEDED_STATUS']
    disconnected_status: str = DEFAULTS['GTK']['GATT_DISCONNECTED_STATUS']
    unconfirmed_stop_status: str = DEFAULTS['GTK']['GATT_UNCONFIRMED_STOP_STATUS']
    completed_template: str = DEFAULTS['GTK']['GATT_COMPLETED_TEMPLATE']
    bookkeeping_error_prefix: str = DEFAULTS['GTK']['GATT_BOOKKEEPING_ERROR_PREFIX']
    not_attempted_prefix: str = DEFAULTS['GTK']['GATT_NOT_ATTEMPTED_PREFIX']
    unconfirmed_prefix: str = DEFAULTS['GTK']['GATT_UNCONFIRMED_PREFIX']

    CONFIG_KEYS = MappingProxyType({name: 'GTK.GATT_' + name.upper() for name in (
        'ready_text',
        'busy_text',
        'settings_error_prefix',
        'disabled_text',
        'no_devices_text',
        'invalid_volume_status',
        'disabled_status',
        'no_devices_status',
        'busy_status',
        'superseded_status',
        'disconnected_status',
        'unconfirmed_stop_status',
        'completed_template',
        'bookkeeping_error_prefix',
        'not_attempted_prefix',
        'unconfirmed_prefix',
    )})
    TEMPLATE_FIELDS = MappingProxyType({'completed_template': ('volume', 'written')})

    def __post_init__(self):
        for name, key in self.CONFIG_KEYS.items():
            if name in self.TEMPLATE_FIELDS:
                _check_format_template(key, getattr(self, name), self.TEMPLATE_FIELDS[name])
            else:
                _check_display_text(key, getattr(self, name))

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, cls.__dataclass_fields__[name].default)
                      for name, key in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{name: getattr(source, name) for name in cls.CONFIG_KEYS if hasattr(source, name)})


@dataclass(frozen=True, slots=True)
class ManualGattSettings(_ResolvedSettings):
    SECTION = 'GTK.GATT'
    resolution_strategy: str
    allow: bool
    volume_id: str
    volume_sec_id: str
    volume_value: str
    trigger_mode: str
    trigger_duration: float
    frequency_int: int
    write_timeout: float
    read_timeout: float

    RESOLUTION_STRATEGIES = ('connection_scoped_cache', 'fresh_per_write')
    TRIGGER_MODES = ('fixed', 'increment')
    # Manual writes accept a four-hex-digit short UUID (native D-Bus) or a
    # canonical 128-bit UUID; one ASHA volume byte, optional 0x.
    UUID_PATTERN = r'(?:[0-9a-fA-F]{4}|[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})'
    VOLUME_PATTERN = r'(?:0[xX])?[0-9a-fA-F]{2}'
    # Seconds domains shared with the schema; the programmatic readback's
    # direct-use guard reuses them instead of repeating the numbers.
    SECONDS_BOUNDS = (('trigger_duration', 0.0, 60.0), ('write_timeout', 0.1, 60.0),
                      ('read_timeout', 0.1, 60.0))

    @classmethod
    def valid_seconds(cls, name, value) -> bool:
        import math
        low, high = {field: (lo, hi) for field, lo, hi in cls.SECONDS_BOUNDS}[name]
        return (not isinstance(value, bool) and isinstance(value, (int, float))
                and math.isfinite(value) and low <= value <= high)

    def __post_init__(self):
        """One validated snapshot for every manual owner (controller, native
        backend strategy/cache, programmatic readback); previously the
        controller checked a subset and an invalid VOLUME_VALUE only failed
        at the first empty request."""
        import re
        if self.resolution_strategy not in self.RESOLUTION_STRATEGIES:
            raise ValueError('GTK.GATT.RESOLUTION_STRATEGY must be one of '
                             + ', '.join(self.RESOLUTION_STRATEGIES))
        if type(self.allow) is not bool:
            raise ValueError('GTK.GATT.ALLOW requires boolean')
        for name in ('volume_id', 'volume_sec_id'):
            value = getattr(self, name)
            if not isinstance(value, str) or re.fullmatch(self.UUID_PATTERN, value) is None:
                raise ValueError(f'GTK.GATT.{name.upper()} must be a four-hex-digit or canonical 128-bit UUID')
        if not isinstance(self.volume_value, str) or re.fullmatch(self.VOLUME_PATTERN, self.volume_value.strip()) is None:
            raise ValueError('GTK.GATT.VOLUME_VALUE must be one hex byte, e.g. 0xE0')
        if self.trigger_mode not in self.TRIGGER_MODES:
            raise ValueError('GTK.GATT.TRIGGER_MODE must be fixed or increment')
        for name, low, high in self.SECONDS_BOUNDS:
            if not self.valid_seconds(name, getattr(self, name)):
                raise ValueError(f'GTK.GATT.{name.upper()} requires finite seconds {low}..{high}')
        if type(self.frequency_int) is not int or not 1 <= self.frequency_int <= 100:
            raise ValueError('GTK.GATT.FREQUENCY_INT requires an integer 1..100')

    @classmethod
    def from_config(cls, config):
        # Registered-default fallback is kept for minimal config stubs used to
        # build native proxies; the schema preflight rejects failed conversions.
        defaults = DEFAULTS['GTK']['GATT']
        return cls(**{name.lower(): config.get('GTK.GATT.' + name, type(value), value)
                      for name, value in defaults.items()})

    def __getitem__(self, key):
        # Compatibility for existing request snapshots/tests; typed fields
        # are the storage, not a second free-form settings dictionary.
        return getattr(self, key.lower())
