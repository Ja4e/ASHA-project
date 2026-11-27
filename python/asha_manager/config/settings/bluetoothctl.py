from ..defaults import DEFAULTS
from ._common import ConnectorDelaySettings, DBUS_REPLY_TIMEOUT_MAX, PersistentTimingRecipe, _BLUETOOTH_UUID, _freeze_lists, _seconds_in
from dataclasses import dataclass, field, fields
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class AutomaticVolumeDefaults:
    """Session-captured automatic defaults; manual configuration is independent.

    The configured GATT.VOLUME_VALUE / VOLUME_SEC_VALUE are
    validated as one hex byte 00..FF (two hex digits, either case, optional
    0x/0X), the grammar the environment override already used. They are
    checked even when the override replaces them, so a bad file value does not
    depend on whether the override variable happens to be set.
    """
    environment_name: str
    override: str | None
    primary: str
    secondary: str

    VOLUME_PATTERN = r'(?:0[xX])?[0-9a-fA-F]{2}'

    @classmethod
    def check_volume(cls, key, value):
        """Shared automatic volume rule (owner, GATT policy, reconnect, manager)."""
        import re
        if not isinstance(value, str) or re.fullmatch(cls.VOLUME_PATTERN, value) is None:
            raise ValueError(f'{key} must be one hex byte 00..FF (two hex digits, optional 0x), e.g. 0xff')
        return value

    @staticmethod
    def validate_name(name):
        if (not isinstance(name, str) or not name or name != name.strip()
                or any(c in name for c in ('\0', '='))):
            raise ValueError('ENV.GATT_VOLUME_OVERRIDE_KEY requires a nonempty environment name without NUL, = or surrounding whitespace')

    def __post_init__(self):
        import re
        self.validate_name(self.environment_name)
        self.check_volume('GATT.VOLUME_VALUE', self.primary)
        self.check_volume('GATT.VOLUME_SEC_VALUE', self.secondary)
        if self.override is not None and (not isinstance(self.override, str)
                or re.fullmatch(self.VOLUME_PATTERN, self.override) is None):
            raise ValueError('ENV.GATT_VOLUME_OVERRIDE_KEY selected value requires exactly one hexadecimal byte')
        if self.override is not None:
            object.__setattr__(self, 'override', self.override.lower().removeprefix('0x'))
            object.__setattr__(self, 'primary', self.override)
            object.__setattr__(self, 'secondary', self.override)

    @classmethod
    def from_config(cls, config):
        name = config.get('ENV.GATT_VOLUME_OVERRIDE_KEY', str, None)
        cls.validate_name(name)
        return cls(name, config.get_environment(name),
                   config.get('GATT.VOLUME_VALUE', str, None),
                   config.get('GATT.VOLUME_SEC_VALUE', str, None))


@dataclass(frozen=True, slots=True)
class ConnectionOutcomeSettings:
    """Literal CLI outcome markers; empty markers still disable their match."""
    bt_connect_marker: str = DEFAULTS['BTP']['CONNECT_MARKER']
    bt_already_connected_marker: str = DEFAULTS['BTP']['ALREADY_CONNECTED_MARKER']
    bt_in_progress_marker: str = DEFAULTS['BTP']['IN_PROGRESS_MARKER']
    CONFIG_KEYS = MappingProxyType({
        'bt_connect_marker': 'BTP.CONNECT_MARKER',
        'bt_already_connected_marker': 'BTP.ALREADY_CONNECTED_MARKER',
        'bt_in_progress_marker': 'BTP.IN_PROGRESS_MARKER',
    })

    @staticmethod
    def check_marker(key, value):
        """Shared marker text rule (also used by BluetoothctlConnectProfile)."""
        if not isinstance(value, str) or '\0' in value:
            raise ValueError(f'{key} requires a NUL-free string')
        try:
            value.encode('utf-8')
        except UnicodeEncodeError as exc:
            raise ValueError(f'{key} requires valid UTF-8 text') from exc
        return value

    def __post_init__(self):
        for name, key in self.CONFIG_KEYS.items():
            self.check_marker(key, getattr(self, name))
        pending = self.bt_in_progress_marker
        for success in (self.bt_connect_marker, self.bt_already_connected_marker):
            if pending and success and (pending in success or success in pending):
                raise ValueError('BTP.IN_PROGRESS_MARKER must not overlap CONNECT_MARKER/ALREADY_CONNECTED_MARKER')
        # Two success spellings may coincide: they select the same branch.

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class SecondaryReconnectSettings:
    """Secondary reconnect carrier built once in bootstrap (frozen).

    SecondaryReconnectionManager captures every field into validated profiles
    at construction. ``bt_cmd`` is stored as a tuple. The former ``enabled``
    field had no reader (BluetoothManager owns RECONN.SECONDARY_ENABLED) and
    was removed.
    """
    mode: str
    initial_delay: float
    max_delay: float
    max_attempts: int
    backoff_multiplier: float
    retry_attempts: int
    apply_gatt_on_reconnect: bool
    partial_restart_clear_devices: bool
    partial_restart_clear_processed: bool
    volume_sec_value: str
    volume_sec_id: str
    pool_max_workers: int
    enable_async_loop: bool
    use_dbus: bool
    bt_cmd: list[str]
    retry_delay: float
    bt_connect_marker: str
    bt_already_connected_marker: str
    bt_verify_cmd: str
    bt_connected_marker: str
    total_timeout: float
    async_timeout_buffer: float
    # Defaulted so existing keyword constructions (tests, any minimal
    # wiring) keep working unchanged; see BluetoothConnectorSettings for
    # the full rationale.
    bt_in_progress_marker: str = DEFAULTS['BTP']['IN_PROGRESS_MARKER']
    # bluetoothctl connect verb (BTP.CONNECT_CMD).
    bt_connect_cmd: str = DEFAULTS['BTP']['CONNECT_CMD']
    bt_connected_not_marker: str = DEFAULTS['BT']['CONNECTED_NOT_MARKER']
    device_not_available_marker: str = DEFAULTS['BTP']['DEVICE_NOT_AVAILABLE_MARKER']

    filter_dfu: bool = DEFAULTS['APP']['FILTER_DFU']
    dfu_pattern: str = DEFAULTS['REGEX']['DFU_PATTERN']

    def __post_init__(self):
        if isinstance(self.bt_cmd, list):
            object.__setattr__(self, 'bt_cmd', tuple(self.bt_cmd))


@dataclass(frozen=True, slots=True)
class ReconnectAttemptSettings:
    """Values the secondary reconnect previously copied raw.

    Each uses the rule of the key's existing owner: BT.USE_DBUS (startup),
    APP.RETRY_DELAY (connector delays), GATT.VOLUME_SEC_ID (automatic GATT
    policy) and BTP.CONNECT_CMD (bluetoothctl command profile). A blank
    connect verb is refused instead of silently becoming "connect".
    ``volume_sec_value`` uses the automatic volume rule.
    """
    use_dbus: bool
    retry_delay: float
    volume_sec_id: str
    volume_sec_value: str
    connect_cmd: str = DEFAULTS['BTP']['CONNECT_CMD']

    def __post_init__(self):
        if type(self.use_dbus) is not bool:
            raise ValueError('BT.USE_DBUS requires boolean')
        object.__setattr__(self, 'retry_delay', ConnectorDelaySettings.check('retry_delay', self.retry_delay))
        GattManagerSettings.check_volume_sec_id(self.volume_sec_id)
        AutomaticVolumeDefaults.check_volume('GATT.VOLUME_SEC_VALUE', self.volume_sec_value)
        BluetoothctlCommandProfile.check_command('BTP.CONNECT_CMD', self.connect_cmd)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        # Minimal carriers without the (defaulted) verb keep the registered one.
        return cls(use_dbus=settings.use_dbus, retry_delay=settings.retry_delay,
                   volume_sec_id=settings.volume_sec_id, volume_sec_value=settings.volume_sec_value,
                   connect_cmd=getattr(settings, 'bt_connect_cmd', DEFAULTS['BTP']['CONNECT_CMD']))


@dataclass(frozen=True, slots=True)
class ConnectorAttemptSettings:
    """Values the connector previously copied raw or re-read per use.

    Same rules and messages as the keys' existing owners (see
    ReconnectAttemptSettings). RECONN.SECONDARY_ENABLED and GATT.VOLUME_SEC_ID
    gate the post-connect secondary GATT write and used to be read from the
    carrier on every connection. A blank connect verb is refused instead of
    silently becoming "connect".
    """
    use_dbus: bool
    reconnect_secondary_enabled: bool
    gatt_volume_sec_id: str
    connect_cmd: str = DEFAULTS['BTP']['CONNECT_CMD']

    def __post_init__(self):
        if type(self.use_dbus) is not bool:
            raise ValueError('BT.USE_DBUS requires boolean')
        if type(self.reconnect_secondary_enabled) is not bool:
            raise ValueError('RECONN.SECONDARY_ENABLED requires boolean')
        GattManagerSettings.check_volume_sec_id(self.gatt_volume_sec_id)
        BluetoothctlCommandProfile.check_command('BTP.CONNECT_CMD', self.connect_cmd)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(use_dbus=settings.use_dbus,
                   reconnect_secondary_enabled=settings.reconnect_secondary_enabled,
                   gatt_volume_sec_id=settings.gatt_volume_sec_id,
                   connect_cmd=getattr(settings, 'bt_connect_cmd', DEFAULTS['BTP']['CONNECT_CMD']))


@dataclass(frozen=True, slots=True)
class BluetoothctlPoolPolicy:
    """Retained idle-process capacity and GATT admission breaker, not concurrency."""
    max_workers: int = DEFAULTS['BTP']['MAX_WORKERS']
    circuit_threshold: int = DEFAULTS['BTP']['CIRCUIT_THRESHOLD']
    circuit_cooldown: float = DEFAULTS['BTP']['CIRCUIT_COOLDOWN']
    CONFIG_KEYS = MappingProxyType({
        'max_workers': 'BTP.MAX_WORKERS',
        'circuit_threshold': 'BTP.CIRCUIT_THRESHOLD',
        'circuit_cooldown': 'BTP.CIRCUIT_COOLDOWN',
    })

    def __post_init__(self):
        import math
        import sys
        for name, maximum in (('max_workers', 32), ('circuit_threshold', sys.maxsize)):
            value = getattr(self, name)
            if type(value) is not int or not 1 <= value <= maximum:
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires integer 1..{maximum}')
        value = self.circuit_cooldown
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not math.isfinite(value) or value < 0):
            raise ValueError('BTP.CIRCUIT_COOLDOWN requires finite nonnegative seconds')
        object.__setattr__(self, 'circuit_cooldown', float(value))

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, float if name == 'circuit_cooldown' else int, None)
                      for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class BluetoothctlWriteProtocolSettings:
    """How the bluetoothctl pool confirms a GATT write, captured once.

    'echo' waits for WRITE_SUCCESS_MARKER in the write output and then for an
    echoed MARKER_PREFIX<n> liveness marker; 'returncode' trusts the one-shot
    script's exit status. A nonempty SERVICES_RESOLVED_UUID_HINT names the
    service UUID whose listing counts as resolved services; empty disables it.
    """
    gatt_method: str = DEFAULTS['BTP']['GATT_METHOD']
    write_success_marker: str = DEFAULTS['BTP']['WRITE_SUCCESS_MARKER']
    marker_prefix: str = DEFAULTS['BTP']['MARKER_PREFIX']
    services_resolved_uuid_hint: str = DEFAULTS['BTP']['SERVICES_RESOLVED_UUID_HINT']
    CONFIG_KEYS = MappingProxyType({
        'gatt_method': 'BTP.GATT_METHOD',
        'write_success_marker': 'BTP.WRITE_SUCCESS_MARKER',
        'marker_prefix': 'BTP.MARKER_PREFIX',
        'services_resolved_uuid_hint': 'BTP.SERVICES_RESOLVED_UUID_HINT',
    })
    # Accepted hint forms (also what bluez_state.normalize_service_uuid accepts).
    UUID_HINT = (r'(?:0x)?[0-9a-f]{4}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}')

    def __post_init__(self):
        import re
        if self.gatt_method not in ('echo', 'returncode'):
            raise ValueError(f"BTP.GATT_METHOD must be 'echo' or 'returncode', not {self.gatt_method!r}")
        for name in ('write_success_marker', 'marker_prefix'):
            value = getattr(self, name)
            # Both are matched inside one output line: blank or multi-line text never matches.
            if not isinstance(value, str) or not value.strip() or any(c in value for c in '\0\r\n'):
                raise ValueError(f'{self.CONFIG_KEYS[name]} requires nonblank single-line text without NUL')
        hint = self.services_resolved_uuid_hint
        if not isinstance(hint, str):
            raise ValueError('BTP.SERVICES_RESOLVED_UUID_HINT requires a string')
        if hint.strip() and re.fullmatch(self.UUID_HINT, hint.strip().lower()) is None:
            raise ValueError('BTP.SERVICES_RESOLVED_UUID_HINT must be empty, a 16-bit UUID (optionally 0x) '
                             f'or a canonical 128-bit UUID, not {hint!r}')

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class BluetoothctlCommandProfile:
    """Pool CLI grammar/commands; only the established empty MAC grammar falls back."""
    connect_cmd: str = DEFAULTS['BTP']['CONNECT_CMD']
    info_cmd: str = DEFAULTS['BTP']['INFO_CMD']
    show_cmd: str = DEFAULTS['BTP']['SHOW_CMD']
    pair_cmd: str = DEFAULTS['BTP']['PAIR_CMD']
    trust_cmd: str = DEFAULTS['BTP']['TRUST_CMD']
    discoverable_off_cmd: str = DEFAULTS['BTP']['DISCOVERABLE_OFF_CMD']
    pairable_off_cmd: str = DEFAULTS['BTP']['PAIRABLE_OFF_CMD']
    gatt_select_attr_cmd: str = DEFAULTS['BTP']['GATT_SELECT_ATTR_CMD']
    gatt_write_cmd: str = DEFAULTS['BTP']['GATT_WRITE_CMD']
    echo_cmd: str = DEFAULTS['BTP']['ECHO_CMD']
    exit_cmd: str = DEFAULTS['BTP']['EXIT_CMD']
    gatt_script_template: str = DEFAULTS['GATT']['SCRIPT_TEMPLATE']
    re_mac_pattern: str = DEFAULTS['REGEX']['MAC_PATTERN']
    re_gatt_uuid_short_pattern: str = DEFAULTS['REGEX']['GATT_UUID_SHORT_PATTERN']
    re_gatt_uuid_long_pattern: str = DEFAULTS['REGEX']['GATT_UUID_LONG_PATTERN']
    re_gatt_value_pattern: str = DEFAULTS['REGEX']['GATT_VALUE_PATTERN']
    regexes: object = field(init=False, repr=False, compare=False)
    returncode_template: str = field(init=False, repr=False)
    CONFIG_KEYS = MappingProxyType({
        'connect_cmd': 'BTP.CONNECT_CMD',
        'info_cmd': 'BTP.INFO_CMD',
        'show_cmd': 'BTP.SHOW_CMD',
        'pair_cmd': 'BTP.PAIR_CMD',
        'trust_cmd': 'BTP.TRUST_CMD',
        'discoverable_off_cmd': 'BTP.DISCOVERABLE_OFF_CMD',
        'pairable_off_cmd': 'BTP.PAIRABLE_OFF_CMD',
        'gatt_select_attr_cmd': 'BTP.GATT_SELECT_ATTR_CMD',
        'gatt_write_cmd': 'BTP.GATT_WRITE_CMD',
        'echo_cmd': 'BTP.ECHO_CMD',
        'exit_cmd': 'BTP.EXIT_CMD',
        'gatt_script_template': 'GATT.SCRIPT_TEMPLATE',
        're_mac_pattern': 'REGEX.MAC_PATTERN',
        're_gatt_uuid_short_pattern': 'REGEX.GATT_UUID_SHORT_PATTERN',
        're_gatt_uuid_long_pattern': 'REGEX.GATT_UUID_LONG_PATTERN',
        're_gatt_value_pattern': 'REGEX.GATT_VALUE_PATTERN',
    })

    def __post_init__(self):
        # Shared MAC grammar has an established explicit-empty compatibility rule.
        if self.re_mac_pattern == '':
            object.__setattr__(self, 're_mac_pattern', DEFAULTS['REGEX']['MAC_PATTERN'])
        import re
        compiled = {}
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            self.check_text(key, value)
            if name.startswith('re_'):
                try:
                    compiled[name] = re.compile(value)
                except re.error as exc:
                    raise ValueError(f'{key} requires a compiling regex') from exc
            elif name != 'gatt_script_template' and any(c in value for c in ('\r', '\n')):
                raise ValueError(f'{key} must be one command line')
        template = self.check_script_template(self.gatt_script_template)
        object.__setattr__(self, 'regexes', MappingProxyType(compiled))
        effective = template
        if template == DEFAULTS['GATT']['SCRIPT_TEMPLATE']:
            # Selected precedence: replace only the canonical final line.
            # EXIT_CMD is literal command text, not another formatting template.
            lines = template.splitlines(keepends=True)
            tail = lines[-1]
            ending = tail[len(tail.rstrip('\r\n')):]
            effective = ''.join(lines[:-1]) + self.exit_cmd.replace('%', '%%') + ending
        object.__setattr__(self, 'returncode_template', effective)

    @classmethod
    def check_script_template(cls, template):
        """Shared GATT.SCRIPT_TEMPLATE rule (also used by GattManagerSettings)."""
        cls.check_text('GATT.SCRIPT_TEMPLATE', template)
        # Exactly three positional string substitutions, allowing literal %%.
        i, slots = 0, 0
        while i < len(template):
            if template[i] != '%':
                i += 1
                continue
            if i + 1 >= len(template) or template[i + 1] not in ('s', '%'):
                raise ValueError('GATT.SCRIPT_TEMPLATE supports only %s and %%')
            if template[i + 1] == 's':
                slots += 1
            i += 2
        if slots != 3:
            raise ValueError('GATT.SCRIPT_TEMPLATE requires three %s slots: mac, uuid, value')
        return template

    @staticmethod
    def check_text(key, value):
        if not isinstance(value, str) or not value.strip() or '\0' in value:
            raise ValueError(f'{key} requires nonblank text without NUL')
        try:
            value.encode('utf-8')
        except UnicodeError as exc:
            raise ValueError(f'{key} requires UTF-8 encodable text') from exc
        return value

    @classmethod
    def check_command(cls, key, value):
        """Shared command-verb rule (e.g. BTP.CONNECT_CMD for the secondary reconnect)."""
        cls.check_text(key, value)
        if any(c in value for c in ('\r', '\n')):
            raise ValueError(f'{key} must be one command line')
        return value

    def render_script(self, mac, uuid, value):
        return self.returncode_template % (mac, uuid, value)

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls) if f.init})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class BluetoothctlTransactionTiming:
    """Sample once per pool lifetime; blank readiness cap alone means inherit."""
    gatt_timeout: float
    gatt_select_timeout: float
    gatt_write_timeout: float
    echo_timeout: float
    write_delay: float
    services_resolved_timeout: float | None
    CONFIG_KEYS = MappingProxyType({
        'gatt_timeout': 'BTP.GATT_TIMEOUT',
        'gatt_select_timeout': 'BTP.GATT_SELECT_TIMEOUT',
        'gatt_write_timeout': 'BTP.GATT_WRITE_TIMEOUT',
        'echo_timeout': 'BTP.ECHO_TIMEOUT',
        'write_delay': 'BTP.WRITE_DELAY',
        'services_resolved_timeout': 'BTP.SERVICES_RESOLVED_TIMEOUT',
    })

    @classmethod
    def validate_value(cls, name, value):
        import math
        import threading
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value)):
            raise ValueError(f'{cls.CONFIG_KEYS[name]} requires finite nonnegative platform-sized seconds')

    def __post_init__(self):
        for name in self.CONFIG_KEYS:
            value = getattr(self, name)
            if name == 'services_resolved_timeout' and value is None:
                continue
            self.validate_value(name, value)
            object.__setattr__(self, name, float(value))

    @classmethod
    def _resolve(cls, raw_values, sample):
        from ..loader import ConfigValue
        values = {}
        for name in cls.CONFIG_KEYS:
            raw = raw_values[name]
            if name == 'services_resolved_timeout':
                if not isinstance(raw, str):
                    raise ValueError('BTP.SERVICES_RESOLVED_TIMEOUT requires a string; blank inherits')
                if not raw.strip():
                    values[name] = None
                    continue
            recipe = PersistentTimingRecipe.capture(ConfigValue(raw))
            for candidate in recipe.candidates():
                cls.validate_value(name, candidate)
            values[name] = recipe.sample() if sample else recipe.candidates()[0]
        return cls(**values)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls._resolve({name: getattr(settings, name, DEFAULTS['BTP'][name.upper()])
                             for name in cls.CONFIG_KEYS}, sample=True)

    @classmethod
    def from_config(cls, config, *, sample=True):
        return cls._resolve({name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()}, sample)


@dataclass(frozen=True, slots=True)
class BluetoothctlHousekeepingSettings:
    """Literal observed-state markers and existing housekeeping phase budgets."""
    paired_marker: str = DEFAULTS['BTP']['PAIRED_MARKER']
    bonded_marker: str = DEFAULTS['BTP']['BONDED_MARKER']
    trusted_marker: str = DEFAULTS['BTP']['TRUSTED_MARKER']
    discoverable_off_marker: str = DEFAULTS['BTP']['DISCOVERABLE_OFF_MARKER']
    pairable_off_marker: str = DEFAULTS['BTP']['PAIRABLE_OFF_MARKER']
    kill_wait_timeout: float = DEFAULTS['BTP']['KILL_WAIT_TIMEOUT']
    hk_settle: float = DEFAULTS['BTP']['HK_SETTLE']
    services_resolved_poll_interval: float = DEFAULTS['BTP']['SERVICES_RESOLVED_POLL_INTERVAL']
    TIMING_DOMAINS = MappingProxyType({
        'kill_wait_timeout': (.1, 60.), 'hk_settle': (0., 10.),
        'services_resolved_poll_interval': (.01, 10.),
    })
    CONFIG_KEYS = MappingProxyType({
        'paired_marker': 'BTP.PAIRED_MARKER',
        'bonded_marker': 'BTP.BONDED_MARKER',
        'trusted_marker': 'BTP.TRUSTED_MARKER',
        'discoverable_off_marker': 'BTP.DISCOVERABLE_OFF_MARKER',
        'pairable_off_marker': 'BTP.PAIRABLE_OFF_MARKER',
        'kill_wait_timeout': 'BTP.KILL_WAIT_TIMEOUT',
        'hk_settle': 'BTP.HK_SETTLE',
        'services_resolved_poll_interval': 'BTP.SERVICES_RESOLVED_POLL_INTERVAL',
    })

    def __post_init__(self):
        import math
        for name, key in self.CONFIG_KEYS.items():
            value = getattr(self, name)
            if name in self.TIMING_DOMAINS:
                low, high = self.TIMING_DOMAINS[name]
                if (isinstance(value, bool) or not isinstance(value, (int, float))
                        or not low <= value <= high or not math.isfinite(value)):
                    raise ValueError(f'{key} requires finite seconds in {low}..{high}')
                object.__setattr__(self, name, float(value))
            else:
                if not isinstance(value, str) or not value.strip() or '\0' in value:
                    raise ValueError(f'{key} requires nonblank marker text without NUL')
                try:
                    value.encode('utf-8')
                except UnicodeError as exc:
                    raise ValueError(f'{key} requires UTF-8 encodable marker text') from exc

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, float if name in cls.TIMING_DOMAINS else str, None)
                      for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class BluetoothctlPoolSettings:
    """BluetoothctlPool carrier built once in bootstrap (frozen).

    BluetoothctlPool captures every field at construction into validated
    profiles: transaction timing, housekeeping, command profile, pool policy,
    write protocol and BluetoothctlConnectProfile (argv and connect markers).
    The argv list is stored as a tuple. The former select_timeout field was a
    dead duplicate: BTP.SELECT_TIMEOUT is a compatibility name that the loader
    resolves into BTP.GATT_SELECT_TIMEOUT (gatt_select_timeout).
    """
    max_workers: int
    gatt_timeout: str
    write_delay: str
    connect_marker: str
    already_connected_marker: str
    gatt_select_timeout: str
    gatt_write_timeout: str
    write_success_marker: str
    bluetoothctl_cmd: list[str]
    echo_timeout: str
    marker_prefix: str
    gatt_method: str
    circuit_threshold: int
    circuit_cooldown: float
    # Defaulted so existing keyword constructions (tests, minimal
    # wiring) keep working unchanged -- same rationale as
    # ConnectionOutcomeSettings.bt_in_progress_marker.
    # SERVICES_RESOLVED_TIMEOUT: empty -> cap the wait with GATT_TIMEOUT
    # (legacy); otherwise a seconds value (supports "random:a,b").
    # SERVICES_RESOLVED_UUID_HINT: service UUID whose presence in the
    # Device1 UUID list proves GATT discovery finished (ASHA default);
    # empty disables the uuid-present proxy.
    services_resolved_timeout: str = DEFAULTS['BTP']['SERVICES_RESOLVED_TIMEOUT']
    services_resolved_uuid_hint: str = DEFAULTS['BTP']['SERVICES_RESOLVED_UUID_HINT']
    # Wait after killing a timed-out returncode-mode bluetoothctl client
    # (BTP.KILL_WAIT_TIMEOUT).
    kill_wait_timeout: float = DEFAULTS['BTP']['KILL_WAIT_TIMEOUT']
    # Output-quiescence window that ends housekeeping reads early
    # (BTP.HK_SETTLE).
    hk_settle: float = DEFAULTS['BTP']['HK_SETTLE']
    # Device/controller state markers used by connect-prep housekeeping.
    paired_marker: str = DEFAULTS['BTP']['PAIRED_MARKER']
    bonded_marker: str = DEFAULTS['BTP']['BONDED_MARKER']
    trusted_marker: str = DEFAULTS['BTP']['TRUSTED_MARKER']
    discoverable_off_marker: str = DEFAULTS['BTP']['DISCOVERABLE_OFF_MARKER']
    pairable_off_marker: str = DEFAULTS['BTP']['PAIRABLE_OFF_MARKER']
    # Sleep between `info` polls in the ServicesResolved wait
    # (BTP.SERVICES_RESOLVED_POLL_INTERVAL).
    services_resolved_poll_interval: float = DEFAULTS['BTP']['SERVICES_RESOLVED_POLL_INTERVAL']
    # -------------------------------------------------------------
    # bluetoothctl command verbs + validation regexes (BTP.*_CMD and
    # REGEX.*).  Defaulted so existing keyword constructions keep
    # working; the pool reads them defensively via getattr so
    # SimpleNamespace test settings without the fields also work.
    # -------------------------------------------------------------
    connect_cmd: str = DEFAULTS['BTP']['CONNECT_CMD']
    info_cmd: str = DEFAULTS['BTP']['INFO_CMD']
    show_cmd: str = DEFAULTS['BTP']['SHOW_CMD']
    pair_cmd: str = DEFAULTS['BTP']['PAIR_CMD']
    trust_cmd: str = DEFAULTS['BTP']['TRUST_CMD']
    discoverable_off_cmd: str = DEFAULTS['BTP']['DISCOVERABLE_OFF_CMD']
    pairable_off_cmd: str = DEFAULTS['BTP']['PAIRABLE_OFF_CMD']
    gatt_select_attr_cmd: str = DEFAULTS['BTP']['GATT_SELECT_ATTR_CMD']
    gatt_write_cmd: str = DEFAULTS['BTP']['GATT_WRITE_CMD']
    echo_cmd: str = DEFAULTS['BTP']['ECHO_CMD']
    exit_cmd: str = DEFAULTS['BTP']['EXIT_CMD']
    # One-shot script template for returncode-mode writes
    # (GATT.SCRIPT_TEMPLATE; three %s: mac, uuid, value).
    gatt_script_template: str = DEFAULTS['GATT']['SCRIPT_TEMPLATE']
    # Input-validation regex strings (REGEX.MAC_PATTERN /
    # GATT_UUID_SHORT_PATTERN / GATT_UUID_LONG_PATTERN /
    # GATT_VALUE_PATTERN).
    re_mac_pattern: str = DEFAULTS['REGEX']['MAC_PATTERN']
    re_gatt_uuid_short_pattern: str = DEFAULTS['REGEX']['GATT_UUID_SHORT_PATTERN']
    re_gatt_uuid_long_pattern: str = (
        DEFAULTS['REGEX']['GATT_UUID_LONG_PATTERN']
    )
    re_gatt_value_pattern: str = DEFAULTS['REGEX']['GATT_VALUE_PATTERN']

    def __post_init__(self):
        # Wrong-type values pass through to the owning profiles unchanged.
        object.__setattr__(self, 'bluetoothctl_cmd', _freeze_lists(self.bluetoothctl_cmd))


@dataclass(frozen=True, slots=True)
class BluetoothctlConnectProfile:
    """Pool values not owned by the other pool profiles.

    Previously BluetoothctlPool copied the connect markers raw and checked the
    argv inline. The rules and messages are the keys' existing owners':
    ConnectionVerificationSettings.check_argv for BTP.BLUETOOTHCTL_CMD and
    ConnectionOutcomeSettings.check_marker for the two success markers. The
    connector-only in-progress overlap rule is not applied: the pool does not
    use BTP.IN_PROGRESS_MARKER.
    """
    bluetoothctl_cmd: tuple
    connect_marker: str
    already_connected_marker: str

    def __post_init__(self):
        object.__setattr__(self, 'bluetoothctl_cmd', ConnectionVerificationSettings.check_argv(self.bluetoothctl_cmd))
        ConnectionOutcomeSettings.check_marker('BTP.CONNECT_MARKER', self.connect_marker)
        ConnectionOutcomeSettings.check_marker('BTP.ALREADY_CONNECTED_MARKER', self.already_connected_marker)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name) for name in cls.__dataclass_fields__})


@dataclass(frozen=True, slots=True)
class BluetoothCacheSettings:
    """Known-device enumeration cache policy, captured once by BluetoothCache.

    Only the bluetoothctl backend queries the cache; the D-Bus backend
    enumerates objects itself. A failed enumeration (timeout, launch failure or
    nonzero exit) is kept apart from a successful, possibly empty, device list.
    """
    ttl: float
    negative_ttl: float
    bluetoothctl_cmd: list[str]
    fetch_wait_timeout: float = DEFAULTS['BT_CACHE']['FETCH_WAIT_TIMEOUT']
    devices_command: str = DEFAULTS['BT_CACHE']['DEVICES_COMMAND']
    device_pattern: str = DEFAULTS['REGEX']['DEVICE_PATTERN']

    CONFIG_KEYS = MappingProxyType({
        'ttl': ('BT_CACHE.TTL', float),
        'negative_ttl': ('BT_CACHE.NEGATIVE_TTL', float),
        'fetch_wait_timeout': ('BT_CACHE.FETCH_WAIT_TIMEOUT', float),
        'devices_command': ('BT_CACHE.DEVICES_COMMAND', str),
        'bluetoothctl_cmd': ('BTP.BLUETOOTHCTL_CMD', list),
        'device_pattern': ('REGEX.DEVICE_PATTERN', str),
    })

    @classmethod
    def from_config(cls, config):
        # Failed conversions arrive as None and are rejected, never replaced by defaults.
        return cls(**{name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()})

    @classmethod
    def capture(cls, source):
        if isinstance(source, cls):
            return source
        return cls(**{f.name: getattr(source, f.name) for f in fields(cls) if hasattr(source, f.name)})

    def __post_init__(self):
        import math
        import threading

        def seconds(value):
            try:
                return (not isinstance(value, bool) and isinstance(value, (int, float))
                        and math.isfinite(value))
            except OverflowError:
                return False

        # The BT_CACHE fields are checked first: preflight reports the argv and
        # grammar through their own policies.
        for name in ('ttl', 'negative_ttl'):
            value = getattr(self, name)
            if not seconds(value) or value < 0:
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires finite nonnegative seconds, not {value!r}')
        value = self.fetch_wait_timeout
        if not seconds(value) or not 0 < value <= threading.TIMEOUT_MAX:
            raise ValueError('BT_CACHE.FETCH_WAIT_TIMEOUT requires finite positive seconds up to '
                             f'threading.TIMEOUT_MAX, not {value!r}')
        command = self.devices_command
        if not isinstance(command, str) or not command.strip() or '\0' in command:
            raise ValueError(f'BT_CACHE.DEVICES_COMMAND requires a nonblank command without NUL, not {command!r}')
        try:
            command.encode('utf-8')
        except UnicodeError:
            raise ValueError(f'BT_CACHE.DEVICES_COMMAND requires UTF-8 text, not {command!r}') from None
        argv = self.bluetoothctl_cmd
        if (not isinstance(argv, (list, tuple)) or not argv or not argv[0]
                or any(not isinstance(arg, str) or '\0' in arg for arg in argv)):
            raise ValueError('BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL')
        # A caller retaining the input list must not mutate a running command.
        object.__setattr__(self, 'bluetoothctl_cmd', tuple(argv))
        if not isinstance(self.device_pattern, str):
            raise ValueError('REGEX.DEVICE_PATTERN requires a regular expression string')


@dataclass(frozen=True, slots=True)
class GattManagerSettings:
    """Automatic GATT volume policy, captured once per session.

    Shared by GattManager (manual trigger / reconnect batch through
    GATTOperationBatcher) and AshaMonitor (state-change one-shot bluetoothctl
    script). Both are built once by bootstrap; a backend (ASHA) restart does
    not rebuild them, so every field is a session-restart setting.
    """
    allow: bool
    trigger_mode: str
    trigger_duration: float
    frequency_int: int
    batch_per_call_timeout: str
    batch_timeout: float
    max_concurrent: int
    volume_id: str
    volume_value: str
    volume_sec_id: str
    volume_sec_value: str
    batch_per_call_timeout_resolved: float
    # Bounded timeout for the one-shot bluetoothctl script subprocess
    # (state-change trigger pokes) (GATT.BLUETOOTHCTL_TIMEOUT).
    bluetoothctl_timeout: float = DEFAULTS['GATT']['BLUETOOTHCTL_TIMEOUT']
    # bluetoothctl argv for the script subprocess (BTP.BLUETOOTHCTL_CMD).
    bluetoothctl_cmd: list = None
    # Output markers that classify a poke as FAILED even when bluetoothctl
    # exits 0 (GATT.FAIL_MARKERS). Stored lowercased (output is lowercased
    # before matching); None selects the registered list; empty = no checks.
    fail_markers: list = None
    # Failure-log excerpt length in chars (GATT.FAIL_LOG_EXCERPT_CHARS).
    fail_log_excerpt_chars: int = DEFAULTS['GATT']['FAIL_LOG_EXCERPT_CHARS']
    # One-shot bluetoothctl script fed over stdin for a state-change poke
    # (GATT.SCRIPT_TEMPLATE; exactly three %s placeholders filled with
    # mac, characteristic uuid, value).
    script_template: str = DEFAULTS['GATT']['SCRIPT_TEMPLATE']

    # Automatic policy keys owned (validated) by this profile. VOLUME_ID,
    # VOLUME_[SEC_]VALUE, SCRIPT_TEMPLATE and BTP.BLUETOOTHCTL_CMD have their
    # own owning profiles; the carried copies apply those owners' rules
    # (volume values, argv and template), except
    # VOLUME_ID, which is carried.
    CONFIG_KEYS = MappingProxyType({
        'allow': ('GATT.ALLOW', bool),
        'trigger_mode': ('GATT.TRIGGER_MODE', str),
        'trigger_duration': ('GATT.TRIGGER_DURATION', float),
        'frequency_int': ('GATT.FREQUENCY_INT', int),
        'max_concurrent': ('GATT.MAX_CONCURRENT', int),
        'batch_timeout': ('GATT.BATCH_TIMEOUT', float),
        'batch_per_call_timeout': ('GATT.BATCH_PER_CALL_TIMEOUT', str),
        'volume_sec_id': ('GATT.VOLUME_SEC_ID', str),
        'bluetoothctl_timeout': ('GATT.BLUETOOTHCTL_TIMEOUT', float),
        'fail_markers': ('GATT.FAIL_MARKERS', list),
        'fail_log_excerpt_chars': ('GATT.FAIL_LOG_EXCERPT_CHARS', int),
    })

    def __post_init__(self):
        import threading
        if type(self.allow) is not bool:
            raise ValueError('GATT.ALLOW requires boolean')
        # Historical contract: 'increment' scales the wait, any other mode is
        # constant. Blank text was read as 'increment' by the state-change
        # sequence but as constant by the batch path, so it is refused.
        if (not isinstance(self.trigger_mode, str) or not self.trigger_mode.strip()
                or any(c in self.trigger_mode for c in '\0\r\n')):
            raise ValueError('GATT.TRIGGER_MODE requires nonblank single-line text without NUL')
        if type(self.frequency_int) is not int or self.frequency_int < 0:
            raise ValueError('GATT.FREQUENCY_INT requires an integer >= 0')
        duration = _seconds_in('GATT.TRIGGER_DURATION', self.trigger_duration, 0.0,
                               threading.TIMEOUT_MAX, low_inclusive=True)
        object.__setattr__(self, 'trigger_duration', duration)
        if (self.trigger_mode == 'increment' and self.frequency_int
                and duration * self.frequency_int > threading.TIMEOUT_MAX):
            raise ValueError('GATT.TRIGGER_DURATION * GATT.FREQUENCY_INT must stay within '
                             'threading.TIMEOUT_MAX in increment mode')
        if type(self.max_concurrent) is not int or not 1 <= self.max_concurrent <= 32:
            raise ValueError('GATT.MAX_CONCURRENT requires an integer 1..32')
        object.__setattr__(self, 'batch_timeout', _seconds_in(
            'GATT.BATCH_TIMEOUT', self.batch_timeout, 0.0, threading.TIMEOUT_MAX, low_inclusive=False))
        # Handed to backend writes as the reply deadline.
        object.__setattr__(self, 'batch_per_call_timeout_resolved', _seconds_in(
            'GATT.BATCH_PER_CALL_TIMEOUT', self.batch_per_call_timeout_resolved, 0.0,
            DBUS_REPLY_TIMEOUT_MAX, low_inclusive=False))
        object.__setattr__(self, 'bluetoothctl_timeout', _seconds_in(
            'GATT.BLUETOOTHCTL_TIMEOUT', self.bluetoothctl_timeout, 0.0, threading.TIMEOUT_MAX,
            low_inclusive=False))
        self.check_volume_sec_id(self.volume_sec_id)
        AutomaticVolumeDefaults.check_volume('GATT.VOLUME_VALUE', self.volume_value)
        AutomaticVolumeDefaults.check_volume('GATT.VOLUME_SEC_VALUE', self.volume_sec_value)
        markers = self.fail_markers
        if markers is None:
            markers = DEFAULTS['GATT']['FAIL_MARKERS']
        if (not isinstance(markers, (list, tuple))
                or any(not isinstance(m, str) or not m.strip() or '\0' in m for m in markers)):
            # A blank marker is a substring of every output: every poke would fail.
            raise ValueError('GATT.FAIL_MARKERS requires a list of nonblank strings without NUL')
        object.__setattr__(self, 'fail_markers', tuple(m.lower() for m in markers))
        if (type(self.fail_log_excerpt_chars) is not int
                or not 20 <= self.fail_log_excerpt_chars <= 10000):
            raise ValueError('GATT.FAIL_LOG_EXCERPT_CHARS requires an integer 20..10000')
        # The carried argv and script template follow their
        # owners' rules, so AshaMonitor's registered-default fallback only
        # applies to minimal wiring (None), never to an empty configured value.
        if self.bluetoothctl_cmd is not None:
            object.__setattr__(self, 'bluetoothctl_cmd', ConnectionVerificationSettings.check_argv(self.bluetoothctl_cmd))
        BluetoothctlCommandProfile.check_script_template(self.script_template)

    @staticmethod
    def check_volume_sec_id(value):
        """Shared GATT.VOLUME_SEC_ID rule (also used by the secondary reconnect)."""
        import re
        if not isinstance(value, str) or re.fullmatch(_BLUETOOTH_UUID, value) is None:
            raise ValueError('GATT.VOLUME_SEC_ID must be a 16/32-bit or canonical 128-bit Bluetooth UUID')
        return value

    @classmethod
    def from_config(cls, config, **carried):
        """Owned keys resolve with no default substitution; ``carried``
        supplies the separately owned fields (volume id/values, template,
        bluetoothctl argv) and the once-per-session resolved per-call budget."""
        values = {name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()}
        if 'batch_per_call_timeout_resolved' not in carried:
            from ..loader import ConfigValue
            raw = values['batch_per_call_timeout']
            try:
                carried['batch_per_call_timeout_resolved'] = None if raw is None else ConfigValue(raw).get()
            except (TypeError, ValueError):
                carried['batch_per_call_timeout_resolved'] = None
        return cls(**values, **carried)


def _cli_argv(key, value, *, allow_empty):
    """One argv sequence copied to a tuple; a string is not an argv sequence."""
    if not isinstance(value, (list, tuple)):
        raise ValueError(f'{key} requires a list of strings (argv), not {type(value).__name__}')
    if not value:
        if allow_empty:
            return ()
        raise ValueError(f'{key} requires a nonempty argv')
    if any(not isinstance(arg, str) or '\0' in arg for arg in value):
        raise ValueError(f'{key} requires string arguments without NUL')
    if not value[0].strip():
        raise ValueError(f'{key} requires a nonblank program name as its first argument')
    return tuple(value)


def _cli_line(key, value):
    if not isinstance(value, str) or not value.strip() or any(c in value for c in '\0\r\n'):
        raise ValueError(f'{key} requires nonblank single-line text without NUL')
    return value


@dataclass(frozen=True, slots=True)
class BluetoothCliAdapterSettings:
    """bluetoothctl-backend adapter initialization and exit commands, captured once.

    BluetoothManager copies these when it is constructed (once per session).
    initialize_bluetooth() runs the matrices and optional commands, then polls
    BTP.BLUETOOTHCTL_CMD + SHOW_CMD until POWERED_ON_MARKER appears or the
    INIT_POWERED_TIMEOUT deadline passes. stop() runs the exit commands on a
    full (not partial) shutdown. An empty optional command is skipped.
    """
    init_commands: tuple = tuple(tuple(cmd) for cmd in DEFAULTS['BT']['INIT_COMMANDS'])
    pair_init_commands: tuple = tuple(tuple(cmd) for cmd in DEFAULTS['BT']['PAIR_INIT_COMMANDS'])
    normal_agent_cmd: tuple = tuple(DEFAULTS['BT']['NORMAL_AGENT_CMD'])
    pairable_on_cmd: tuple = tuple(DEFAULTS['BT']['PAIRABLE_ON_CMD'])
    init_poll_interval: float = DEFAULTS['BT']['INIT_POLL_INTERVAL']
    powered_on_marker: str = DEFAULTS['BT']['POWERED_ON_MARKER']
    init_powered_timeout: float = DEFAULTS['BT']['INIT_POWERED_TIMEOUT']
    show_cmd: str = DEFAULTS['BT']['SHOW_CMD']
    agent_off_cmd: tuple = tuple(DEFAULTS['BT']['AGENT_OFF_CMD'])
    power_off_cmd: tuple = tuple(DEFAULTS['BT']['POWER_OFF_CMD'])
    pairable_off_cmd: tuple = tuple(DEFAULTS['BT']['PAIRABLE_OFF_CMD'])
    CONFIG_KEYS = MappingProxyType({
        'init_commands': ('BT.INIT_COMMANDS', list),
        'pair_init_commands': ('BT.PAIR_INIT_COMMANDS', list),
        'normal_agent_cmd': ('BT.NORMAL_AGENT_CMD', list),
        'pairable_on_cmd': ('BT.PAIRABLE_ON_CMD', list),
        'init_poll_interval': ('BT.INIT_POLL_INTERVAL', float),
        'powered_on_marker': ('BT.POWERED_ON_MARKER', str),
        'init_powered_timeout': ('BT.INIT_POWERED_TIMEOUT', float),
        'show_cmd': ('BT.SHOW_CMD', str),
        'agent_off_cmd': ('BT.AGENT_OFF_CMD', list),
        'power_off_cmd': ('BT.POWER_OFF_CMD', list),
        'pairable_off_cmd': ('BT.PAIRABLE_OFF_CMD', list),
    })
    MATRICES = ('init_commands', 'pair_init_commands')
    OPTIONAL_COMMANDS = ('normal_agent_cmd', 'pairable_on_cmd', 'agent_off_cmd',
                         'power_off_cmd', 'pairable_off_cmd')

    def __post_init__(self):
        import math
        import threading
        for name in self.MATRICES:
            key, value = self.CONFIG_KEYS[name][0], getattr(self, name)
            if not isinstance(value, (list, tuple)):
                raise ValueError(f'{key} requires a list of argv lists, not {type(value).__name__}')
            # An empty matrix runs no command; each entry is one complete argv.
            object.__setattr__(self, name, tuple(_cli_argv(f'{key}[{index}]', cmd, allow_empty=False)
                                                 for index, cmd in enumerate(value)))
        for name in self.OPTIONAL_COMMANDS:
            object.__setattr__(self, name, _cli_argv(self.CONFIG_KEYS[name][0], getattr(self, name),
                                                     allow_empty=True))
        for name, positive in (('init_poll_interval', True), ('init_powered_timeout', False)):
            key, value = self.CONFIG_KEYS[name][0], getattr(self, name)
            if (isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value)
                    or not (0 < value if positive else 0 <= value) or value > threading.TIMEOUT_MAX):
                raise ValueError(f'{key} requires finite {"positive" if positive else "nonnegative"} '
                                 'seconds <= threading.TIMEOUT_MAX')
            object.__setattr__(self, name, float(value))
        for name in ('powered_on_marker', 'show_cmd'):
            _cli_line(self.CONFIG_KEYS[name][0], getattr(self, name))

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
class BluetoothctlDeviceCommandSettings:
    """Per-device bluetoothctl verbs of BluetoothctlBackend, captured once.

    Each verb is one argv element placed between BTP.BLUETOOTHCTL_CMD and the
    MAC: disconnect keeps the bond, remove deletes device and bond state.
    """
    disconnect_cmd: str = DEFAULTS['BT']['DISCONNECT_CMD']
    remove_cmd: str = DEFAULTS['BT']['REMOVE_CMD']
    CONFIG_KEYS = MappingProxyType({
        'disconnect_cmd': 'BT.DISCONNECT_CMD',
        'remove_cmd': 'BT.REMOVE_CMD',
    })

    def __post_init__(self):
        # Each verb is one argv element matched to one bluetoothctl command line.
        for name, key in self.CONFIG_KEYS.items():
            _cli_line(key, getattr(self, name))

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, str, None) for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class BluetoothManagerCoreSettings:
    """Values BluetoothManager previously copied raw.

    Rules and messages follow the keys' existing owners: BT.USE_DBUS,
    RECONN.SECONDARY_ENABLED, and BTP.BLUETOOTHCTL_CMD (the connection
    verification argv rule, used here for the controller show command), plus
    the automatic volume rule for both volume values.
    """
    use_dbus: bool
    reconn_secondary_enabled: bool
    bluetoothctl_cmd: tuple
    volume_value: str
    volume_sec_value: str

    def __post_init__(self):
        if type(self.use_dbus) is not bool:
            raise ValueError('BT.USE_DBUS requires boolean')
        if type(self.reconn_secondary_enabled) is not bool:
            raise ValueError('RECONN.SECONDARY_ENABLED requires boolean')
        object.__setattr__(self, 'bluetoothctl_cmd', ConnectionVerificationSettings.check_argv(self.bluetoothctl_cmd))
        AutomaticVolumeDefaults.check_volume('GATT.VOLUME_VALUE', self.volume_value)
        AutomaticVolumeDefaults.check_volume('GATT.VOLUME_SEC_VALUE', self.volume_sec_value)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name) for name in cls.__dataclass_fields__})


@dataclass(frozen=True, slots=True)
class PairBeforeConnectSettings:
    """BT.PAIR_BEFORE_CONNECT gate snapshot, captured once per session.

    enabled=false (the registered default) passes through with no Bluetooth
    traffic, preserving the existing connect-first behavior. The unknown
    pairing-state policy is the existing DBUS.PAIR_UNKNOWN_STATE_POLICY and
    is captured where it is enforced (the pool gate; the D-Bus backend reads
    it inside pair_device) -- deliberately not duplicated here.
    """
    enabled: bool = DEFAULTS['BT']['PAIR_BEFORE_CONNECT']

    CONFIG_KEYS = MappingProxyType({'enabled': ('BT.PAIR_BEFORE_CONNECT', bool)})

    def __post_init__(self):
        if type(self.enabled) is not bool:
            raise ValueError('BT.PAIR_BEFORE_CONNECT requires boolean')

    @classmethod
    def from_config(cls, config):
        # A failed conversion is rejected, not replaced by the registered default.
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ConnectionVerificationSettings:
    """Literal CLI info protocol, separate from native booleans and ASHA logs."""
    argv: tuple[str, ...] = tuple(DEFAULTS['BTP']['BLUETOOTHCTL_CMD'])
    verify_cmd: str = DEFAULTS['BT']['VERIFY_CONNECTED_CMD']
    connected_marker: str = DEFAULTS['BT']['CONNECTED_MARKER']
    disconnected_marker: str = DEFAULTS['BT']['CONNECTED_NOT_MARKER']
    missing_marker: str = DEFAULTS['BTP']['DEVICE_NOT_AVAILABLE_MARKER']

    CONFIG_FIELDS = MappingProxyType({
        'argv': ('BTP.BLUETOOTHCTL_CMD', list, 'bt_cmd'),
        'verify_cmd': ('BT.VERIFY_CONNECTED_CMD', str, 'bt_verify_cmd'),
        'connected_marker': ('BT.CONNECTED_MARKER', str, 'bt_connected_marker'),
        'disconnected_marker': ('BT.CONNECTED_NOT_MARKER', str, 'bt_connected_not_marker'),
        'missing_marker': ('BTP.DEVICE_NOT_AVAILABLE_MARKER', str, 'device_not_available_marker'),
    })

    def __post_init__(self):
        object.__setattr__(self, 'argv', self.check_argv(self.argv))
        for name in ('verify_cmd', 'connected_marker', 'disconnected_marker', 'missing_marker'):
            value = getattr(self, name)
            key = self.CONFIG_FIELDS[name][0]
            if not isinstance(value, str) or not value.strip() or '\0' in value:
                raise ValueError(f'{key} requires a nonempty, nonblank, NUL-free string')
            try:
                value.encode('utf-8')
            except UnicodeError as exc:
                raise ValueError(f'{key} requires valid UTF-8 text') from exc
        markers = (self.connected_marker, self.disconnected_marker, self.missing_marker)
        for i, first in enumerate(markers):
            for second in markers[i + 1:]:
                if first in second or second in first:
                    raise ValueError('Connection verification markers must not equal or contain one another')

    @staticmethod
    def check_argv(value):
        """Shared BTP.BLUETOOTHCTL_CMD rule (also used by BluetoothManager)."""
        if (not isinstance(value, (list, tuple)) or not value or not value[0]
                or any(not isinstance(arg, str) or '\0' in arg for arg in value)):
            raise ValueError('BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL')
        return tuple(value)

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint, _) in cls.CONFIG_FIELDS.items()})

    @classmethod
    def from_settings(cls, settings):
        # Legacy/minimal settings objects may omit the newly captured fields.
        # Defaults are resolved only here, before any worker/process creation.
        return cls(**{f.name: getattr(settings, cls.CONFIG_FIELDS[f.name][2], f.default)
                      for f in fields(cls)})

    def command(self, mac: str) -> list[str]:
        return [*self.argv, self.verify_cmd, mac]

    def classify(self, info: str | None) -> str:
        if not info:
            return 'unknown'
        if self.missing_marker in info:
            return 'missing'
        positive = self.connected_marker in info
        negative = self.disconnected_marker in info
        if positive and negative:
            return 'unknown'
        if negative:
            return 'disconnected'
        return 'connected' if positive else 'unknown'

    def is_connected(self, info: str | None) -> bool:
        return self.classify(info) == 'connected'
