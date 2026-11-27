import math
import re
from ..defaults import DEFAULTS
from ._common import _BLUETOOTH_UUID, _platform_signal, _seconds_in
from .bluetoothctl import AutomaticVolumeDefaults
from dataclasses import dataclass, field, fields
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class ProcessSettings:
    """ASHA process/build carrier built once in bootstrap (frozen).

    Consumers capture validated sub-profiles from it (launch, readiness,
    termination, cleanup timing, capability, source, build commands). List
    values are stored as tuples so the carrier cannot be changed through a
    shared list either. Field validation stays with the sub-profiles.
    """
    startup_delay: float
    startup_ready_marker: str
    startup_ready_timeout: float
    terminate_grace: float
    terminate_poll: float
    select_timeout: float
    read_buf_size: int
    args: list[str]
    extra_args: list[str]
    terminate_signal: str
    force_kill_signal: str
    kill_settle_delay: float
    critical_restart: bool
    restart_on_critical: bool
    timeout_teardown: bool
    auto_build: bool
    auto_setcap: bool
    cmake_args: list[str]
    make_args: list[str]
    setcap_cmd: list[str]
    wrapper_cmd: list[str]
    use_pty: bool
    use_process_group: bool
    close_fds: bool
    cleanup_signal: str
    proc_name: str
    clone_dir: str
    build_subdir: str
    executable_name: str
    repo_url: str
    expected_commit: str
    verify_commit: bool
    kill_existing_deadline: float
    kill_poll_interval: float
    kill_retry_count: int
    terminate_wait_timeout: float
    post_sigkill_wait_timeout: float
    # ASHA lifecycle mode on process-terminal application shutdown.
    # Defaulted (rather than required) so every existing keyword
    # construction -- production bootstrap.py and test/minimal wiring --
    # keeps working unchanged.  Semantics documented in
    # config/defaults.py ASHA.PERSIST_ON_EXIT; the short version:
    #   true  -> on application exit the ASHA subprocess intentionally
    #            survives; the Python reader still exits, joins, and all
    #            Python-owned fds are released (session marked detached).
    #   false -> on application exit the subprocess is shut down
    #            gracefully (SHUTDOWN_SIGNAL -> TERMINATE_SIGNAL ->
    #            FORCE_KILL_SIGNAL escalation), final output drained,
    #            reader joined, process reaped.
    persist_on_exit: bool = DEFAULTS['ASHA']['PERSIST_ON_EXIT']
    shutdown_signal: str = DEFAULTS['ASHA']['SHUTDOWN_SIGNAL']
    shutdown_grace_timeout: float = DEFAULTS['ASHA']['SHUTDOWN_GRACE_TIMEOUT']
    # Reader recovery/publication flag mirrored onto the process carrier so
    # both bootstrap carriers validate it (AshaRecoveryEventSettings.capture
    # reads either).  Defaulted so existing keyword constructions keep
    # working unchanged (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION).
    restart_sink_on_streaming_transition: bool = DEFAULTS['ASHA']['RESTART_SINK_ON_STREAMING_TRANSITION']
    # ASHA.RESTART_SINK_MIN_PAUSE_SECONDS: minimum pause duration before a
    # reported PAUSED -> STREAMING transition schedules the sink restart.
    # Mirrored onto the process carrier like the boolean above; defaulted so
    # existing keyword constructions keep working unchanged.
    restart_sink_min_pause_seconds: float = DEFAULTS['ASHA']['RESTART_SINK_MIN_PAUSE_SECONDS']
    # ASHA.SINK_VOLUME: the sink launch --volume argument (validated by the
    # AshaLaunchCommandSettings sub-profile, like every other launch field).
    sink_volume: int = DEFAULTS['ASHA']['SINK_VOLUME']
    # ASHA.STARTUP_VOLUME_ENABLED: whether the launch adds the configured --volume at all.
    startup_volume_enabled: bool = DEFAULTS['ASHA']['STARTUP_VOLUME_ENABLED']
    # ASHA.VOLUME_BYTE_*: the requested-volume byte decode parameters. The
    # holder (RequestedVolumeState, constructed by bootstrap from this
    # carrier) decodes the byte a user requests through the GTK GATT volume
    # entry into the sink --volume value with these; the defaults reproduce
    # the field-given hex_to_volume exactly (16/128/256/'0x%02X', the exact
    # inverse of the sink's unsigned_byte = signed_volume & 0xFF encoding).
    volume_byte_base: int = DEFAULTS['ASHA']['VOLUME_BYTE_BASE']
    volume_byte_sign_boundary: int = DEFAULTS['ASHA']['VOLUME_BYTE_SIGN_BOUNDARY']
    volume_byte_modulus: int = DEFAULTS['ASHA']['VOLUME_BYTE_MODULUS']
    volume_byte_format: str = DEFAULTS['ASHA']['VOLUME_BYTE_FORMAT']
    # Bounded timeout for the setcap subprocess (APP.SETCAP_TIMEOUT).
    setcap_timeout: float = DEFAULTS['APP']['SETCAP_TIMEOUT']
    # Build-tool command templates (ASHA_BUILD.*).
    git_cmd: list = None
    git_rev_parse_cmd: list = None
    cmake_cmd: list = None
    make_cmd: list = None
    # Build-lock file name and permissions (ASHA_BUILD.*).
    build_lock_file: str = DEFAULTS['ASHA_BUILD']['BUILD_LOCK_FILE']
    build_lock_perms: int = DEFAULTS['ASHA_BUILD']['BUILD_LOCK_PERMS']
    # Vendored-source seeding policy (ASHA_BUILD.SOURCE_DIR / SOURCE_COMMIT_FILE):
    # where the application's copy of the sink source lives and which manifest
    # inside it names its commit; consumed by the captured AshaSinkSourceSettings
    # profile like every other build field. Defaulted so existing keyword
    # constructions keep working unchanged.
    source_dir: str = DEFAULTS['ASHA_BUILD']['SOURCE_DIR']
    source_commit_file: str = DEFAULTS['ASHA_BUILD']['SOURCE_COMMIT_FILE']
    # Sink source selection (ASHA.SINK_SOURCE: 'external' | 'internal') and the
    # internal tree's directory (ASHA_BUILD.INTERNAL_DIR); see AshaSinkSourceSettings.
    sink_source: str = DEFAULTS['ASHA']['SINK_SOURCE']
    internal_dir: str = DEFAULTS['ASHA_BUILD']['INTERNAL_DIR']
    clone_timeout: float = DEFAULTS['ASHA_BUILD']['CLONE_TIMEOUT']
    revision_timeout: float = DEFAULTS['ASHA_BUILD']['REVISION_TIMEOUT']
    configure_timeout: float = DEFAULTS['ASHA_BUILD']['CONFIGURE_TIMEOUT']
    build_timeout: float = DEFAULTS['ASHA_BUILD']['BUILD_TIMEOUT']
    lock_timeout: float = DEFAULTS['ASHA_BUILD']['LOCK_TIMEOUT']
    lock_poll_interval: float = DEFAULTS['ASHA_BUILD']['LOCK_POLL_INTERVAL']
    # ASHA output codec (PARSER.ENCODING / PARSER.DECODE_ERRORS) for the
    # startup-readiness reader (it used a fixed utf-8/ignore).
    parser_encoding: str = DEFAULTS['PARSER']['ENCODING']
    parser_decode_errors: str = DEFAULTS['PARSER']['DECODE_ERRORS']

    # Canonical spelling of one requested volume byte: an optional 0x/0X
    # prefix plus exactly one zero-padded hex directive (the manual-GATT
    # grammar accepts the produced spelling back; the default '0x%02X' is
    # the historical form). Shared by the ProcessSettings validation.
    VOLUME_BYTE_FORMAT_PATTERN = r'(?:0[xX])?%0[2-9][xX]'

    def __post_init__(self):
        # Immutable collections: lists become tuples; other values (None
        # build commands, invalid types) are left for the sub-profiles to
        # interpret or reject with their own messages.
        for name in self.__dataclass_fields__:
            value = getattr(self, name)
            if isinstance(value, list):
                object.__setattr__(self, name, tuple(value))
        # ASHA.VOLUME_BYTE_* owner-profile validation (invalid before any
        # resource is created): integer domains, the boundary/modulus pair
        # must describe a decodable signed-byte rule, and the canonical
        # format must spell every byte value so the configured base can
        # decode it back (the default 16/'0x%02X' reproduces hex_to_volume
        # exactly). Booleans are ints in Python and are rejected explicitly.
        base = self.volume_byte_base
        if isinstance(base, bool) or not isinstance(base, int) \
                or not 2 <= base <= 36:
            raise ValueError('ASHA.VOLUME_BYTE_BASE requires an integer 2..36')
        modulus = self.volume_byte_modulus
        if isinstance(modulus, bool) or not isinstance(modulus, int) \
                or not 2 <= modulus <= 65536:
            raise ValueError('ASHA.VOLUME_BYTE_MODULUS requires an integer 2..65536')
        boundary = self.volume_byte_sign_boundary
        if isinstance(boundary, bool) or not isinstance(boundary, int) \
                or not 0 <= boundary <= modulus:
            raise ValueError(
                'ASHA.VOLUME_BYTE_SIGN_BOUNDARY requires an integer 0..VOLUME_BYTE_MODULUS')
        fmt = self.volume_byte_format
        import re as _re
        if not isinstance(fmt, str) \
                or _re.fullmatch(self.VOLUME_BYTE_FORMAT_PATTERN, fmt) is None:
            raise ValueError(
                'ASHA.VOLUME_BYTE_FORMAT requires one optional 0x/0X prefix '
                'plus one zero-padded hex directive (e.g. 0x%02X)')
        for byte in (0, 255):
            try:
                if int(fmt % byte, base) != byte:
                    raise ValueError(fmt % byte)
            except (TypeError, ValueError):
                raise ValueError(
                    'ASHA.VOLUME_BYTE_FORMAT must spell every byte so '
                    'ASHA.VOLUME_BYTE_BASE can decode it back') from None


@dataclass(frozen=True, slots=True)
class AshaRecoveryEventSettings:
    """Reader teardown/publication flags, not a new recovery algorithm."""
    critical_restart: bool = DEFAULTS['ASHA']['CRITICAL_RESTART']
    restart_on_critical: bool = DEFAULTS['ASHA']['RESTART_ON_CRITICAL']
    timeout_teardown: bool = DEFAULTS['ASHA']['TIMEOUT_TEARDOWN']
    restart_sink_on_streaming_transition: bool = DEFAULTS['ASHA']['RESTART_SINK_ON_STREAMING_TRANSITION']
    restart_sink_min_pause_seconds: float = DEFAULTS['ASHA']['RESTART_SINK_MIN_PAUSE_SECONDS']
    CONFIG_KEYS = MappingProxyType({name: 'ASHA.' + name.upper() for name in (
        'critical_restart', 'restart_on_critical', 'timeout_teardown',
        'restart_sink_on_streaming_transition',
        'restart_sink_min_pause_seconds')})

    def __post_init__(self):
        for name, key in self.CONFIG_KEYS.items():
            if name == 'restart_sink_min_pause_seconds':
                value = getattr(self, name)
                if isinstance(value, bool) or not isinstance(value, (int, float)):
                    raise ValueError(f'{key} requires a number of seconds')
                value = float(value)
                if not math.isfinite(value) or not 0.0 <= value <= 3600.0:
                    raise ValueError(f'{key} requires finite seconds '
                                     '>= 0.0 and <= 3600.0')
                object.__setattr__(self, name, value)
                continue
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{key} requires boolean')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    # Per-member type hints for from_config: the recovery profile started
    # as all-boolean, but the min-pause duration is a float seconds value.
    FIELD_HINTS = MappingProxyType({
        name: (float if name == 'restart_sink_min_pause_seconds' else bool)
        for name in ('critical_restart', 'restart_on_critical',
                     'timeout_teardown', 'restart_sink_on_streaming_transition',
                     'restart_sink_min_pause_seconds')})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, cls.FIELD_HINTS[name], None)
                      for name, key in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class ConnectionMonitorSettings:
    active_sleep: float = DEFAULTS['MONITOR']['ACTIVE_SLEEP']
    idle_sleep: float = DEFAULTS['MONITOR']['IDLE_SLEEP']
    check_ttl: float = DEFAULTS['MONITOR']['CHECK_TTL']
    join_timeout: float = DEFAULTS['MONITOR']['JOIN_TIMEOUT']
    loss_confirmation_checks: int = DEFAULTS['MONITOR']['LOSS_CONFIRMATION_CHECKS']

    @classmethod
    def from_config(cls, config):
        return cls(**{f.name: config.get('MONITOR.' + f.name.upper(), type(f.default), None)
                      for f in fields(cls)})

    @classmethod
    def capture(cls, source):
        return cls(**{f.name: getattr(source, f.name, f.default) for f in fields(cls)})

    def __post_init__(self):
        import math
        import sys
        import threading
        if type(self.loss_confirmation_checks) is not int or not 1 <= self.loss_confirmation_checks <= sys.maxsize:
            raise ValueError('MONITOR.LOSS_CONFIRMATION_CHECKS requires a positive platform-sized integer')
        for name in ('active_sleep', 'idle_sleep', 'check_ttl', 'join_timeout'):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
                raise ValueError(f'MONITOR.{name.upper()} requires finite seconds in 0..threading.TIMEOUT_MAX')
            if name.endswith('_sleep') and value == 0:
                raise ValueError(f'MONITOR.{name.upper()} must be positive to avoid busy polling')


@dataclass(frozen=True, slots=True)
class AshaControlSettings:
    """ASHA AudioControlPoint Start/Stop policy, captured once per session.

    The stream-control engine (bluetooth/asha_control.py) writes the official
    ASHA Start (0x01 + codec/audiotype/volume/otherstate, Write-with-response)
    and Stop (0x02) commands to ASHA_CONTROL.CONTROL_ID when the observed
    asha_pipewire_sink PipeWire stream state transitions. Retry behaviour lives
    in RetryPolicySettings (RETRY.START_*/RETRY.STOP_*); this profile owns the
    payload, gating and reporting only.
    """
    enabled: bool = DEFAULTS['ASHA_CONTROL']['ENABLED']
    start_dispatch_enabled: bool = DEFAULTS['ASHA_CONTROL']['START_DISPATCH_ENABLED']
    stop_dispatch_enabled: bool = DEFAULTS['ASHA_CONTROL']['STOP_DISPATCH_ENABLED']
    stop_min_pause_seconds: float = DEFAULTS['ASHA_CONTROL']['STOP_MIN_PAUSE_SECONDS']
    stop_flag_rearm: str = DEFAULTS['ASHA_CONTROL']['STOP_FLAG_REARM']
    restart_after_stop: bool = DEFAULTS['ASHA_CONTROL']['RESTART_AFTER_STOP']
    restart_on_streaming_to_paused: bool = DEFAULTS['ASHA_CONTROL']['RESTART_ON_STREAMING_TO_PAUSED']
    control_id: str = DEFAULTS['ASHA_CONTROL']['CONTROL_ID']
    audio_status_id: str = DEFAULTS['ASHA_CONTROL']['AUDIO_STATUS_ID']
    codec: int = DEFAULTS['ASHA_CONTROL']['CODEC']
    audio_type: int = DEFAULTS['ASHA_CONTROL']['AUDIO_TYPE']
    volume: str = DEFAULTS['ASHA_CONTROL']['VOLUME']
    other_state: str = DEFAULTS['ASHA_CONTROL']['OTHER_STATE']
    write_timeout: float = DEFAULTS['ASHA_CONTROL']['WRITE_TIMEOUT']
    retrigger_after_reconnect: bool = DEFAULTS['ASHA_CONTROL']['RETRIGGER_AFTER_RECONNECT']
    report_state_events: bool = DEFAULTS['ASHA_CONTROL']['REPORT_STATE_EVENTS']
    worker_join_timeout: float = DEFAULTS['ASHA_CONTROL']['WORKER_JOIN_TIMEOUT']
    # AudioControlPoint command bytes and the VOLUME decode base (validated
    # below; the defaults reproduce the official ASHA opcodes and the
    # manual-GATT hex grammar exactly).
    opcode_start: int = DEFAULTS['ASHA_CONTROL']['OPCODE_START']
    opcode_stop: int = DEFAULTS['ASHA_CONTROL']['OPCODE_STOP']
    volume_base: int = DEFAULTS['ASHA_CONTROL']['VOLUME_BASE']

    OTHER_STATE_MODES = ('auto', 'connected', 'not_connected')
    STOP_FLAG_REARM_MODES = ('per-pause-episode', 'once-per-session')

    CONFIG_KEYS = MappingProxyType({
        'enabled': ('ASHA_CONTROL.ENABLED', bool),
        'start_dispatch_enabled': ('ASHA_CONTROL.START_DISPATCH_ENABLED', bool),
        'stop_dispatch_enabled': ('ASHA_CONTROL.STOP_DISPATCH_ENABLED', bool),
        'stop_min_pause_seconds': ('ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS', float),
        'stop_flag_rearm': ('ASHA_CONTROL.STOP_FLAG_REARM', str),
        'restart_after_stop': ('ASHA_CONTROL.RESTART_AFTER_STOP', bool),
        'restart_on_streaming_to_paused': ('ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED', bool),
        'control_id': ('ASHA_CONTROL.CONTROL_ID', str),
        'audio_status_id': ('ASHA_CONTROL.AUDIO_STATUS_ID', str),
        'codec': ('ASHA_CONTROL.CODEC', int),
        'audio_type': ('ASHA_CONTROL.AUDIO_TYPE', int),
        'volume': ('ASHA_CONTROL.VOLUME', str),
        'other_state': ('ASHA_CONTROL.OTHER_STATE', str),
        'write_timeout': ('ASHA_CONTROL.WRITE_TIMEOUT', float),
        'retrigger_after_reconnect': ('ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT', bool),
        'report_state_events': ('ASHA_CONTROL.REPORT_STATE_EVENTS', bool),
        'worker_join_timeout': ('ASHA_CONTROL.WORKER_JOIN_TIMEOUT', float),
        'opcode_start': ('ASHA_CONTROL.OPCODE_START', int),
        'opcode_stop': ('ASHA_CONTROL.OPCODE_STOP', int),
        'volume_base': ('ASHA_CONTROL.VOLUME_BASE', int),
    })

    def __post_init__(self):
        if type(self.enabled) is not bool:
            raise ValueError('ASHA_CONTROL.ENABLED requires boolean')
        if type(self.start_dispatch_enabled) is not bool:
            raise ValueError('ASHA_CONTROL.START_DISPATCH_ENABLED requires boolean')
        if type(self.stop_dispatch_enabled) is not bool:
            raise ValueError('ASHA_CONTROL.STOP_DISPATCH_ENABLED requires boolean')
        # 0 is valid and means "dispatch immediately" (the historical
        # behavior); the upper bound is the schema's one-hour cap.
        object.__setattr__(self, 'stop_min_pause_seconds', _seconds_in(
            'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS', self.stop_min_pause_seconds,
            0.0, 3600.0, low_inclusive=True))
        if self.stop_flag_rearm not in self.STOP_FLAG_REARM_MODES:
            raise ValueError('ASHA_CONTROL.STOP_FLAG_REARM must be one of '
                             + ', '.join(self.STOP_FLAG_REARM_MODES))
        if type(self.restart_after_stop) is not bool:
            raise ValueError('ASHA_CONTROL.RESTART_AFTER_STOP requires boolean')
        if type(self.restart_on_streaming_to_paused) is not bool:
            raise ValueError('ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED requires boolean')
        _check_bluetooth_uuid('ASHA_CONTROL.CONTROL_ID', self.control_id)
        _check_bluetooth_uuid('ASHA_CONTROL.AUDIO_STATUS_ID', self.audio_status_id)
        if type(self.codec) is not int or not 1 <= self.codec <= 255:
            raise ValueError('ASHA_CONTROL.CODEC requires an integer 1..255')
        if type(self.audio_type) is not int or not 0 <= self.audio_type <= 3:
            raise ValueError('ASHA_CONTROL.AUDIO_TYPE requires an integer 0..3')
        AutomaticVolumeDefaults.check_volume('ASHA_CONTROL.VOLUME', self.volume)
        if self.other_state not in self.OTHER_STATE_MODES:
            raise ValueError('ASHA_CONTROL.OTHER_STATE must be one of '
                             + ', '.join(self.OTHER_STATE_MODES))
        object.__setattr__(self, 'write_timeout', _seconds_in(
            'ASHA_CONTROL.WRITE_TIMEOUT', self.write_timeout, 0.1, 60.0,
            low_inclusive=True))
        # 0 is valid and means "do not wait" (the DBUS.WORKER_JOIN_TIMEOUT class).
        object.__setattr__(self, 'worker_join_timeout', _seconds_in(
            'ASHA_CONTROL.WORKER_JOIN_TIMEOUT', self.worker_join_timeout,
            0.0, 60.0, low_inclusive=True))
        if type(self.retrigger_after_reconnect) is not bool:
            raise ValueError('ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT requires boolean')
        if type(self.report_state_events) is not bool:
            raise ValueError('ASHA_CONTROL.REPORT_STATE_EVENTS requires boolean')
        # One payload byte each, booleans rejected explicitly (bool is an int).
        for name, low in (('opcode_start', 0), ('opcode_stop', 0)):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, int) \
                    or not low <= value <= 255:
                raise ValueError(f'ASHA_CONTROL.{name.upper()} requires an integer 0..255')
        if isinstance(self.volume_base, bool) or not isinstance(self.volume_base, int) \
                or not 2 <= self.volume_base <= 36:
            raise ValueError('ASHA_CONTROL.VOLUME_BASE requires an integer 2..36')
        # Invalid before any resource: the registered VOLUME byte must decode
        # under the registered base (the default "0x00"/16 reproduces the
        # manual-GATT hex grammar exactly).
        try:
            int(self.volume, self.volume_base)
        except ValueError:
            raise ValueError(
                'ASHA_CONTROL.VOLUME must decode under ASHA_CONTROL.VOLUME_BASE') from None

    def start_payload(self, other_state: int) -> tuple[int, ...]:
        """The five protocol bytes of one Start command (Write with response)."""
        return (self.opcode_start, self.codec, self.audio_type,
                int(self.volume, self.volume_base), other_state)

    def stop_payload(self) -> tuple[int, ...]:
        """The single protocol byte of one Stop command (Write with response)."""
        return (self.opcode_stop,)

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
class ForwardingHoldSettings:
    """FORWARDING_HOLD integration policy: coordinating the asha_pipewire_sink
    forwarding gate with the ASHA stream-control engine.

    When enabled, the engine asks the sink (through the existing local control
    socket, the single one the sink owns) to hold audio forwarding before it
    writes an ASHA Stop command, keeps the gate held while the stream is
    stopped or recovering, and releases it only after an ASHA Start dispatch
    was acknowledged by every targeted device.  The media player and the
    PipeWire sink are never touched by this feature.

    RESTART_VIA selects how the stream is restarted and how readiness is
    confirmed: 'native' uses the sink's own STREAM/RESTART control commands (the
    sink's lifecycle performs ACP Stop then ACP Start and awaits the AudioStatus
    acknowledgement; readiness is STREAM reporting STREAMING with a stream
    generation newer than the one seen at the hold); 'gatt' keeps the engine's
    Start dispatch and can only treat an acknowledged Start write as readiness
    (the application has no AudioStatus subscription of its own); 'auto' picks
    'native' when the sink supports it.  An acknowledged write means the command
    was accepted, not that the hearing aid confirmed its stream state.
    """
    enabled: bool = DEFAULTS['FORWARDING_HOLD']['ENABLED']
    socket_path: str = DEFAULTS['FORWARDING_HOLD']['SOCKET_PATH']
    request_timeout: float = DEFAULTS['FORWARDING_HOLD']['REQUEST_TIMEOUT']
    on_hold_failure: str = DEFAULTS['FORWARDING_HOLD']['ON_HOLD_FAILURE']
    engage: str = DEFAULTS['FORWARDING_HOLD']['ENGAGE']
    release_on_shutdown: bool = DEFAULTS['FORWARDING_HOLD']['RELEASE_ON_SHUTDOWN']
    reconnect_cooldown: float = DEFAULTS['FORWARDING_HOLD']['RECONNECT_COOLDOWN']
    worker_join_timeout: float = DEFAULTS['FORWARDING_HOLD']['WORKER_JOIN_TIMEOUT']
    restart_via: str = DEFAULTS['FORWARDING_HOLD']['RESTART_VIA']
    ready_mode: str = DEFAULTS['FORWARDING_HOLD']['READY_MODE']
    ready_timeout: float = DEFAULTS['FORWARDING_HOLD']['READY_TIMEOUT']
    ready_poll_interval: float = DEFAULTS['FORWARDING_HOLD']['READY_POLL_INTERVAL']
    auto_recover: bool = DEFAULTS['FORWARDING_HOLD']['AUTO_RECOVER']
    auto_recover_delay: float = DEFAULTS['FORWARDING_HOLD']['AUTO_RECOVER_DELAY']
    auto_recover_max_attempts: int = DEFAULTS['FORWARDING_HOLD']['AUTO_RECOVER_MAX_ATTEMPTS']

    ON_HOLD_FAILURE_MODES = ('abort', 'proceed')
    ENGAGE_MODES = ('recovery', 'all-stops')
    RESTART_VIA_MODES = ('auto', 'native', 'gatt')
    READY_MODES = ('events', 'poll')

    CONFIG_KEYS = MappingProxyType({
        'enabled': ('FORWARDING_HOLD.ENABLED', bool),
        'socket_path': ('FORWARDING_HOLD.SOCKET_PATH', str),
        'request_timeout': ('FORWARDING_HOLD.REQUEST_TIMEOUT', float),
        'on_hold_failure': ('FORWARDING_HOLD.ON_HOLD_FAILURE', str),
        'engage': ('FORWARDING_HOLD.ENGAGE', str),
        'release_on_shutdown': ('FORWARDING_HOLD.RELEASE_ON_SHUTDOWN', bool),
        'reconnect_cooldown': ('FORWARDING_HOLD.RECONNECT_COOLDOWN', float),
        'worker_join_timeout': ('FORWARDING_HOLD.WORKER_JOIN_TIMEOUT', float),
        'restart_via': ('FORWARDING_HOLD.RESTART_VIA', str),
        'ready_mode': ('FORWARDING_HOLD.READY_MODE', str),
        'ready_timeout': ('FORWARDING_HOLD.READY_TIMEOUT', float),
        'ready_poll_interval': ('FORWARDING_HOLD.READY_POLL_INTERVAL', float),
        'auto_recover': ('FORWARDING_HOLD.AUTO_RECOVER', bool),
        'auto_recover_delay': ('FORWARDING_HOLD.AUTO_RECOVER_DELAY', float),
        'auto_recover_max_attempts': ('FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS', int),
    })

    def __post_init__(self):
        if type(self.enabled) is not bool:
            raise ValueError('FORWARDING_HOLD.ENABLED requires boolean')
        if type(self.auto_recover) is not bool:
            raise ValueError('FORWARDING_HOLD.AUTO_RECOVER requires boolean')
        if (type(self.auto_recover_max_attempts) is not int
                or not 1 <= self.auto_recover_max_attempts <= 100):
            raise ValueError('FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS requires an integer '
                             'between 1 and 100')
        object.__setattr__(self, 'ready_timeout', _seconds_in(
            'FORWARDING_HOLD.READY_TIMEOUT', self.ready_timeout, 0.5, 600.0,
            low_inclusive=True))
        object.__setattr__(self, 'ready_poll_interval', _seconds_in(
            'FORWARDING_HOLD.READY_POLL_INTERVAL', self.ready_poll_interval, 0.05, 10.0,
            low_inclusive=True))
        object.__setattr__(self, 'auto_recover_delay', _seconds_in(
            'FORWARDING_HOLD.AUTO_RECOVER_DELAY', self.auto_recover_delay, 0.0, 3600.0,
            low_inclusive=True))
        if self.restart_via not in self.RESTART_VIA_MODES:
            raise ValueError('FORWARDING_HOLD.RESTART_VIA must be one of '
                             + ', '.join(self.RESTART_VIA_MODES))
        if self.ready_mode not in self.READY_MODES:
            raise ValueError('FORWARDING_HOLD.READY_MODE must be one of '
                             + ', '.join(self.READY_MODES))
        if type(self.release_on_shutdown) is not bool:
            raise ValueError('FORWARDING_HOLD.RELEASE_ON_SHUTDOWN requires boolean')
        if not isinstance(self.socket_path, str):
            raise ValueError('FORWARDING_HOLD.SOCKET_PATH requires a string')
        object.__setattr__(self, 'request_timeout', _seconds_in(
            'FORWARDING_HOLD.REQUEST_TIMEOUT', self.request_timeout, 0.1, 60.0,
            low_inclusive=True))
        # 0 disables the cooldown entirely (an explicit operation-driven
        # reconnect attempt every time); the upper bound matches the schema's
        # one-hour cap for pacing values.
        object.__setattr__(self, 'reconnect_cooldown', _seconds_in(
            'FORWARDING_HOLD.RECONNECT_COOLDOWN', self.reconnect_cooldown,
            0.0, 3600.0, low_inclusive=True))
        # 0 is valid and means "do not wait" (the WORKER_JOIN_TIMEOUT class).
        object.__setattr__(self, 'worker_join_timeout', _seconds_in(
            'FORWARDING_HOLD.WORKER_JOIN_TIMEOUT', self.worker_join_timeout,
            0.0, 60.0, low_inclusive=True))
        if self.on_hold_failure not in self.ON_HOLD_FAILURE_MODES:
            raise ValueError('FORWARDING_HOLD.ON_HOLD_FAILURE must be one of '
                             + ', '.join(self.ON_HOLD_FAILURE_MODES))
        if self.engage not in self.ENGAGE_MODES:
            raise ValueError('FORWARDING_HOLD.ENGAGE must be one of '
                             + ', '.join(self.ENGAGE_MODES))

    def validate_against(self, asha_control: AshaControlSettings):
        """Cross-group coherence, checked once at wiring time (preflight
        reports failures before any worker runs; nothing falls back
        silently).

        ENGAGE='all-stops' arms the hold before EVERY stop dispatch,
        including the pause-driven one.  Its only release path is a
        successful Start dispatch (or the shutdown release), so arming it
        while Start dispatch is disabled would hold the gate on the first
        pause and never release it on resume: rejected instead.
        """
        if self.engage != 'all-stops':
            return
        if not asha_control.enabled:
            raise ValueError(
                'FORWARDING_HOLD.ENGAGE=all-stops requires ASHA_CONTROL.ENABLED '
                '(the engine that owns the coordinated stop/start dispatches is disabled)')
        if not asha_control.start_dispatch_enabled:
            raise ValueError(
                'FORWARDING_HOLD.ENGAGE=all-stops requires '
                'ASHA_CONTROL.START_DISPATCH_ENABLED: without a Start dispatch '
                'the gate would stay held after every resume')

    @classmethod
    def from_config(cls, config):
        # A failed conversion is rejected, not replaced by the registered default.
        return cls(**{name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()})


def _check_bluetooth_uuid(key, value):
    """Shared canonical/short Bluetooth UUID rule for the ASHA control profiles."""
    import re
    if not isinstance(value, str) or re.fullmatch(_BLUETOOTH_UUID, value) is None:
        raise ValueError(f'{key} must be a 16/32-bit or canonical 128-bit Bluetooth UUID')
    return value


@dataclass(frozen=True, slots=True)
class AshaMonitorSettings:
    """ASHA monitor carrier built once in bootstrap (frozen).

    AshaMonitor captures every field at construction into validated profiles
    (recovery events, readiness watchdog, restart suppression, reader timing,
    stream parser); nothing reads the carrier afterwards. All fields are
    scalars, so no collection normalisation is needed.
    """
    critical_restart: bool
    restart_on_critical: bool
    timeout_teardown: bool
    timeout_qs: float
    suppress_restart_during_partial: bool
    parser_line_delim: str
    parser_decode_errors: str
    parser_remove_marker: str
    parser_ring_marker: str
    parser_ready_marker: str
    parser_state_marker: str
    parser_paused_marker: str
    parser_streaming_marker: str
    re_ring_pattern: str
    re_remove_pattern: str
    re_crit_pattern: str
    re_ready_pattern: str
    parser_max_buf_size: int
    reader_join_timeout: float
    select_timeout: float
    read_buf_size: int
    lifecycle_join_timeout: float
    # Bounded time the reader may keep consuming the child's final
    # output after a graceful shutdown request before it must exit.
    # Defaulted for compatibility with existing constructions; the
    # monitor reads it defensively (getattr) so SimpleNamespace-based
    # test settings without the field keep working too.
    drain_timeout: float = DEFAULTS['ASHA']['READER_DRAIN_TIMEOUT']
    # Line marker that RE-ARMS the state-change GATT one-shot (spec:
    # "Connected: false").  Defaulted like drain_timeout so older
    # SimpleNamespace-based test settings keep constructing.
    parser_connected_false_marker: str = DEFAULTS['PARSER']['CONNECTED_FALSE_MARKER']
    # Sink output protocol token prefix for the NEW state value
    # ("on_change_state old: X  new: Y" single-line form)
    # (PARSER.STATE_NEW_PREFIX).
    parser_state_new_prefix: str = DEFAULTS['PARSER']['STATE_NEW_PREFIX']
    parser_encoding: str = DEFAULTS['PARSER']['ENCODING']
    # Raw DEBUG mirror handler (validated by AshaParserSettings).
    parser_raw_mirror_decode_errors: str = DEFAULTS['PARSER']['RAW_MIRROR_DECODE_ERRORS']
    # Upper bound on each select() slice in the graceful-shutdown drain
    # loop (ASHA.DRAIN_SELECT_CAP).
    drain_select_cap: float = DEFAULTS['ASHA']['DRAIN_SELECT_CAP']
    # Restart the managed sink on a reported PAUSED -> STREAMING transition
    # (ASHA.RESTART_SINK_ON_STREAMING_TRANSITION).  Defaulted like
    # drain_timeout so SimpleNamespace-based test settings without the
    # field keep constructing; the monitor captures and validates it once.
    restart_sink_on_streaming_transition: bool = DEFAULTS['ASHA']['RESTART_SINK_ON_STREAMING_TRANSITION']
    # Minimum pause duration before such a transition schedules the restart
    # (ASHA.RESTART_SINK_MIN_PAUSE_SECONDS).  Defaulted like the boolean so
    # SimpleNamespace-based test settings without the field keep
    # constructing; the monitor captures it with the other recovery flags.
    restart_sink_min_pause_seconds: float = DEFAULTS['ASHA']['RESTART_SINK_MIN_PAUSE_SECONDS']


@dataclass(frozen=True, slots=True)
class AshaSinkSourceSettings:
    """Sink binary location and automatic source/build policy, resolved once.

    ASHA.SINK_SOURCE selects which copy of the sink is used. 'external' (the
    default) is the outside repository: the binary is
    CLONE_DIR/BUILD_SUBDIR/EXECUTABLE_NAME and AUTO_BUILD clones APP.REPO_URL
    into CLONE_DIR when it is needed (nonempty EXPECTED_COMMIT required, compared
    with the GIT_REV_PARSE_CMD output when VERIFY_COMMIT is on). 'internal' is
    the copy bundled with the application: the binary is
    INTERNAL_DIR/BUILD_SUBDIR/EXECUTABLE_NAME and AUTO_BUILD copies SOURCE_DIR
    into INTERNAL_DIR (atomically, via a temporary sibling) and builds there;
    the network is never used. SOURCE_DIR must name the bundled source and
    SOURCE_COMMIT_FILE its readable commit manifest (identity); a nonempty
    EXPECTED_COMMIT is optional and, with VERIFY_COMMIT, is compared with the
    manifest content. The two trees never overwrite each other.

    '~' in CLONE_DIR / INTERNAL_DIR is expanded once at capture and the parts
    are joined with os.path.join (an absolute later part replaces the earlier
    ones; relative paths stay relative to the working directory). Existence and
    realpath are checked at lookup time. AUTO_BUILD permits seed/clone, revision
    check, configure and build only while the binary is missing; an existing
    binary is never verified. A relative SOURCE_DIR resolves against the
    installation root (the parent directory of the installed asha_manager
    package), not the working directory; '~' expands to home.
    BUILD_LOCK_FILE, opened in the build directory with BUILD_LOCK_PERMS (subject
    to the umask), serialises concurrent builds.
    """
    auto_build: bool = DEFAULTS['ASHA']['AUTO_BUILD']
    clone_dir: str = DEFAULTS['APP']['CLONE_DIR']
    build_subdir: str = DEFAULTS['ASHA_BUILD']['BUILD_SUBDIR']
    executable_name: str = DEFAULTS['ASHA_BUILD']['EXECUTABLE_NAME']
    repo_url: str = DEFAULTS['APP']['REPO_URL']
    expected_commit: str = DEFAULTS['APP']['EXPECTED_COMMIT']
    verify_commit: bool = DEFAULTS['APP']['VERIFY_COMMIT']
    build_lock_file: str = DEFAULTS['ASHA_BUILD']['BUILD_LOCK_FILE']
    build_lock_perms: int = DEFAULTS['ASHA_BUILD']['BUILD_LOCK_PERMS']
    source_dir: str = DEFAULTS['ASHA_BUILD']['SOURCE_DIR']
    source_commit_file: str = DEFAULTS['ASHA_BUILD']['SOURCE_COMMIT_FILE']
    sink_source: str = DEFAULTS['ASHA']['SINK_SOURCE']
    internal_dir: str = DEFAULTS['ASHA_BUILD']['INTERNAL_DIR']
    internal: bool = field(init=False, repr=False, compare=False)
    clone_path: str = field(init=False, repr=False, compare=False)
    build_dir: str = field(init=False, repr=False, compare=False)
    executable_path: str = field(init=False, repr=False, compare=False)
    build_lock_path: str = field(init=False, repr=False, compare=False)
    source_path: str = field(init=False, repr=False, compare=False)
    source_commit_path: str = field(init=False, repr=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'auto_build': ('ASHA.AUTO_BUILD', bool),
        'clone_dir': ('APP.CLONE_DIR', str),
        'build_subdir': ('ASHA_BUILD.BUILD_SUBDIR', str),
        'executable_name': ('ASHA_BUILD.EXECUTABLE_NAME', str),
        'repo_url': ('APP.REPO_URL', str),
        'expected_commit': ('APP.EXPECTED_COMMIT', str),
        'verify_commit': ('APP.VERIFY_COMMIT', bool),
        'build_lock_file': ('ASHA_BUILD.BUILD_LOCK_FILE', str),
        'build_lock_perms': ('ASHA_BUILD.BUILD_LOCK_PERMS', int),
        'source_dir': ('ASHA_BUILD.SOURCE_DIR', str),
        'source_commit_file': ('ASHA_BUILD.SOURCE_COMMIT_FILE', str),
        'sink_source': ('ASHA.SINK_SOURCE', str),
        'internal_dir': ('ASHA_BUILD.INTERNAL_DIR', str)})

    def __post_init__(self):
        import os
        keys = self.CONFIG_KEYS
        for name in ('auto_build', 'verify_commit'):
            # A failed conversion used to become the DEFAULTS value silently.
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{keys[name][0]} requires a boolean')
        for name in ('clone_dir', 'build_subdir', 'executable_name', 'repo_url',
                     'expected_commit', 'build_lock_file', 'source_dir', 'source_commit_file',
                     'sink_source', 'internal_dir'):
            value = getattr(self, name)
            if not isinstance(value, str) or '\0' in value:
                raise ValueError(f'{keys[name][0]} requires a string without NUL')
        if self.sink_source not in ('external', 'internal'):
            raise ValueError("ASHA.SINK_SOURCE requires 'external' or 'internal'")
        internal = self.sink_source == 'internal'
        # An empty name, '.', '..' or a trailing separator can never name the
        # binary: every start() used to fail with "Cannot find ASHA executable".
        if os.path.basename(self.executable_name) in ('', '.', '..'):
            raise ValueError('ASHA_BUILD.EXECUTABLE_NAME must name a file (nonempty final '
                             "component other than '.' or '..')")
        perms = self.build_lock_perms
        if type(perms) is not int or not 0 <= perms <= 0o777:
            raise ValueError('ASHA_BUILD.BUILD_LOCK_PERMS requires an integer permission mode '
                             '0..511 (0o777); the default 384 is 0o600')
        if self.auto_build:
            # Historical security gate: start() refused every launch with this
            # combination at run time, after the existing-sink sweep.
            if not internal and not self.expected_commit:
                raise ValueError('ASHA.AUTO_BUILD requires APP.EXPECTED_COMMIT (a known-good commit '
                                 "of the sink repository) with ASHA.SINK_SOURCE 'external'; set it, "
                                 "use ASHA.SINK_SOURCE 'internal', or disable ASHA.AUTO_BUILD")
            if self.verify_commit and self.expected_commit != self.expected_commit.strip():
                raise ValueError('APP.EXPECTED_COMMIT must not have leading or trailing whitespace: '
                                 'it is compared exactly with the stripped revision output')
            if os.path.basename(self.build_lock_file) in ('', '.', '..'):
                raise ValueError('ASHA_BUILD.BUILD_LOCK_FILE must name a file when ASHA.AUTO_BUILD '
                                 'is enabled')
            if internal and os.path.basename(self.source_commit_file) in ('', '.', '..'):
                raise ValueError('ASHA_BUILD.SOURCE_COMMIT_FILE must name a file when ASHA.AUTO_BUILD '
                                 "is enabled with ASHA.SINK_SOURCE 'internal' (it identifies the "
                                 'bundled source)')
        if internal:
            if not self.source_dir:
                raise ValueError("ASHA.SINK_SOURCE 'internal' requires ASHA_BUILD.SOURCE_DIR (the "
                                 'bundled sink source)')
            if not self.internal_dir:
                raise ValueError("ASHA.SINK_SOURCE 'internal' requires ASHA_BUILD.INTERNAL_DIR")
        clone_path = os.path.expanduser(self.internal_dir if internal else self.clone_dir)
        build_dir = os.path.join(clone_path, self.build_subdir)
        # Vendored seed source: '~' expands, absolute paths are used as is, and a
        # relative path is an installation-root resource (the parent directory of
        # the installed asha_manager package), NOT working-directory-relative.
        source_path = os.path.expanduser(self.source_dir)
        if source_path and not os.path.isabs(source_path):
            source_path = os.path.join(
                os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))),
                source_path)
        object.__setattr__(self, 'internal', internal)
        object.__setattr__(self, 'clone_path', clone_path)
        object.__setattr__(self, 'build_dir', build_dir)
        object.__setattr__(self, 'executable_path', os.path.join(build_dir, self.executable_name))
        object.__setattr__(self, 'build_lock_path', os.path.join(build_dir, self.build_lock_file))
        object.__setattr__(self, 'source_path', source_path)
        object.__setattr__(self, 'source_commit_path',
                           os.path.join(source_path, self.source_commit_file) if source_path else '')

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
class ExistingSinkCleanupSettings:
    """Pre-launch sweep of existing same-user sink processes, resolved once.

    start() runs the sweep only after is_running() found a process executing the
    resolved sink binary. The sweep signals each same-real-UID process, other than
    this application, whose executable is that binary or whose psutil process name
    equals PROC_NAME exactly; empty PROC_NAME disables name matching. Delivery is
    PID-only. The executable-identity wait/refusal that follows remains the only
    exit evidence.
    """
    cleanup_signal: str = DEFAULTS['CLEANUP']['SIGNAL']
    proc_name: str = DEFAULTS['CLEANUP']['PROC_NAME']
    cleanup_signum: object = field(init=False, repr=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'cleanup_signal': ('CLEANUP.SIGNAL', str),
        'proc_name': ('CLEANUP.PROC_NAME', str)})

    def __post_init__(self):
        name, member = _platform_signal('CLEANUP.SIGNAL', self.cleanup_signal)
        object.__setattr__(self, 'cleanup_signal', name)
        object.__setattr__(self, 'cleanup_signum', member)
        # A non-string or NUL-containing name can never equal a process name;
        # it used to disable name matching silently.
        if not isinstance(self.proc_name, str) or '\0' in self.proc_name:
            raise ValueError('CLEANUP.PROC_NAME requires a process-name string without NUL '
                             '(empty disables name matching)')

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
class AshaTerminationSignalSettings:
    """Owned-sink termination signals and graceful-shutdown grace, resolved once.

    Names are case-insensitive members of this platform's signal.Signals
    (aliases such as SIGIOT allowed). A chosen signal is not proof that the
    child exits, drains output or performs any remote Bluetooth cleanup.
    """
    terminate_signal: str = DEFAULTS['ASHA']['TERMINATE_SIGNAL']
    force_kill_signal: str = DEFAULTS['ASHA']['FORCE_KILL_SIGNAL']
    shutdown_signal: str = DEFAULTS['ASHA']['SHUTDOWN_SIGNAL']
    shutdown_grace_timeout: float = DEFAULTS['ASHA']['SHUTDOWN_GRACE_TIMEOUT']
    terminate_signum: object = field(init=False, repr=False, compare=False)
    force_kill_signum: object = field(init=False, repr=False, compare=False)
    shutdown_signum: object = field(init=False, repr=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'terminate_signal': ('ASHA.TERMINATE_SIGNAL', str),
        'force_kill_signal': ('ASHA.FORCE_KILL_SIGNAL', str),
        'shutdown_signal': ('ASHA.SHUTDOWN_SIGNAL', str),
        'shutdown_grace_timeout': ('ASHA.SHUTDOWN_GRACE_TIMEOUT', float)})

    def __post_init__(self):
        import math
        import threading
        for name in ('terminate_signal', 'force_kill_signal', 'shutdown_signal'):
            # Historical resolution upper-cased names; unknown, empty, numeric
            # or non-signal module attributes (SIG_DFL, NSIG, ...) used to fall
            # back silently or send signal 0. They are rejected before effects.
            canonical, member = _platform_signal(self.CONFIG_KEYS[name][0], getattr(self, name))
            object.__setattr__(self, name, canonical)
            object.__setattr__(self, name.replace('_signal', '_signum'), member)
        grace = self.shutdown_grace_timeout
        if (isinstance(grace, bool) or not isinstance(grace, (int, float)) or not math.isfinite(grace)
                or not 0 <= grace <= threading.TIMEOUT_MAX):
            raise ValueError('ASHA.SHUTDOWN_GRACE_TIMEOUT requires finite seconds in 0..threading.TIMEOUT_MAX')
        object.__setattr__(self, 'shutdown_grace_timeout', float(grace))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()})


_STARTUP_VOLUME_HEX = re.compile(r'(?:0[xX])?([0-9A-Fa-f]{1,2})')
_BYTE_SIGN_BIT = 0x80


def startup_volume_from_hex(value) -> int:
    """The sink's ``--volume`` integer for one hexadecimal ASHA volume byte.

    The sink parses ``--volume`` with ``std::stoi`` and accepts only -128..0, so the byte (signed
    8-bit two's complement, as the sink itself writes it) is converted to that decimal; 0x01..0x7F
    would be positive and are rejected, never clamped. Text only: a JSON number cannot be told from
    a decimal by intent."""
    key = 'ASHA.STARTUP_VOLUME_VALUE'
    if not isinstance(value, str):
        raise ValueError(f"{key} requires a hexadecimal string such as '0xC0', got {type(value).__name__}")
    match = _STARTUP_VOLUME_HEX.fullmatch(value.strip())
    if match is None:
        raise ValueError(f"{key} requires 1-2 hexadecimal digits with an optional 0x prefix, got {value!r}")
    byte = int(match.group(1), 16)
    signed = (byte ^ _BYTE_SIGN_BIT) - _BYTE_SIGN_BIT
    if signed > 0:
        raise ValueError(f"{key} {value!r} decodes to +{signed}; the sink accepts -128..0 (0x80..0xFF or 0x00)")
    return signed


def resolve_sink_volume(config) -> int | None:
    """The decimal ``--volume`` for a launch: ASHA.STARTUP_VOLUME_VALUE when it is set in any
    source, otherwise the original ASHA.SINK_VOLUME (None when that cannot be coerced, as before)."""
    get_raw = getattr(config, 'get_raw', None)       # minimal config carriers only offer get()
    raw = get_raw('ASHA.STARTUP_VOLUME_VALUE') if get_raw is not None else None
    if raw is None:
        return config.get('ASHA.SINK_VOLUME', int, None)
    return startup_volume_from_hex(raw)


@dataclass(frozen=True, slots=True)
class AshaLaunchCommandSettings:
    """Sink argv/stdio launch profile.

    Token validation is not executable, option-meaning or privilege attestation.
    """
    args: tuple = tuple(DEFAULTS['ASHA']['ARGS'])
    extra_args: tuple = tuple(DEFAULTS['ASHA']['EXTRA_ARGS'])
    sink_volume: int = DEFAULTS['ASHA']['SINK_VOLUME']
    startup_volume_enabled: bool = DEFAULTS['ASHA']['STARTUP_VOLUME_ENABLED']
    wrapper_cmd: tuple = tuple(DEFAULTS['ASHA']['WRAPPER_CMD'])
    use_pty: bool = DEFAULTS['ASHA']['USE_PTY']
    close_fds: bool = DEFAULTS['ASHA']['CLOSE_FDS']
    CONFIG_KEYS = MappingProxyType({
        'args': ('ASHA.ARGS', list), 'extra_args': ('ASHA.EXTRA_ARGS', list),
        'sink_volume': ('ASHA.SINK_VOLUME', int),
        'startup_volume_enabled': ('ASHA.STARTUP_VOLUME_ENABLED', bool),
        'wrapper_cmd': ('ASHA.WRAPPER_CMD', list), 'use_pty': ('ASHA.USE_PTY', bool),
        'close_fds': ('ASHA.CLOSE_FDS', bool)})
    # Failed source conversion must stay distinct from historical direct
    # wrapper None, which means "no wrapper".
    COERCION_FAILED = object()

    def __post_init__(self):
        for name in ('args', 'extra_args'):
            value = getattr(self, name)
            if not isinstance(value, (list, tuple)) or any(
                    not isinstance(token, str) or '\0' in token for token in value):
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires a list of argv strings without NUL')
            object.__setattr__(self, name, tuple(value))
        wrapper = self.wrapper_cmd
        if wrapper is self.COERCION_FAILED:
            raise ValueError('ASHA.WRAPPER_CMD failed configuration coercion')
        # Historical launch normalization, now performed once before effects:
        # None/"" mean no wrapper; a string is ONE argv token (never shell
        # split); None/"" list entries are dropped. Other entries must be text.
        if wrapper is None:
            wrapper = ()
        elif isinstance(wrapper, str):
            wrapper = (wrapper,) if wrapper else ()
        elif isinstance(wrapper, (list, tuple)):
            wrapper = tuple(token for token in wrapper if token is not None and token != '')
        else:
            raise ValueError('ASHA.WRAPPER_CMD requires argv strings without NUL')
        if any(not isinstance(token, str) or '\0' in token for token in wrapper):
            raise ValueError('ASHA.WRAPPER_CMD requires argv strings without NUL')
        object.__setattr__(self, 'wrapper_cmd', wrapper)
        # ASHA.SINK_VOLUME: the --volume argument of the launched sink, one signed
        # decimal in the sink's documented -128..0 range (see defaults.py for the
        # source-verified encoding). Booleans are ints in Python and are rejected
        # explicitly; the resolver's failed conversion (None) is rejected too --
        # a failed source never silently launches with a defaulted volume.
        volume = self.sink_volume
        if isinstance(volume, bool) or not isinstance(volume, int) \
                or not -128 <= volume <= 0:
            raise ValueError('ASHA.SINK_VOLUME requires an integer -128..0')
        for name in ('use_pty', 'close_fds', 'startup_volume_enabled'):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires boolean')

    def command(self, executable, *, volume=None):
        """Fresh argv list per launch: wrapper, executable, the configured
        --volume tokens, ARGS, EXTRA_ARGS.

        The volume tokens are emitted BEFORE ARGS/EXTRA_ARGS: the sink's argv
        loop applies each occurrence in order and the last --volume wins, so
        an explicit --volume in ASHA.ARGS / ASHA.EXTRA_ARGS keeps precedence
        over ASHA.SINK_VOLUME (existing launch behavior preserved). Separate
        argv tokens, never a shell string.

        ``volume`` (keyword-only, default None) replaces the ASHA.SINK_VOLUME
        value for THIS argv only, without mutating the frozen profile: the
        launch caller passes the last GUI-requested byte converted with
        core.requested_volume.hex_to_volume (one signed 8-bit two's-
        complement decode; the sink's --volume rejects values > 0).  None keeps the
        configured value byte-identical.
        """
        if volume is None and self.startup_volume_enabled:
            volume = self.sink_volume
        volume_tokens = [] if volume is None else ['--volume', str(int(volume))]
        return [*self.wrapper_cmd, executable, *volume_tokens, *self.args, *self.extra_args]

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        values = {name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()}
        values['sink_volume'] = resolve_sink_volume(config)
        # Registered/source list values never resolve to None; None here is
        # the resolver's failed-conversion fallback, not "no wrapper".
        if values['wrapper_cmd'] is None:
            values['wrapper_cmd'] = cls.COERCION_FAILED
        return cls(**values)


@dataclass(frozen=True, slots=True)
class AshaStartupReadinessSettings:
    """Child-output startup observation, not confirmed device/GATT readiness."""
    startup_delay: float = DEFAULTS['ASHA']['STARTUP_DELAY']
    startup_ready_marker: str = DEFAULTS['ASHA']['STARTUP_READY_MARKER']
    startup_ready_timeout: float = DEFAULTS['ASHA']['STARTUP_READY_TIMEOUT']
    select_timeout: float = DEFAULTS['ASHA']['SELECT_TIMEOUT']
    read_buf_size: int = DEFAULTS['ASHA']['READ_BUF_SIZE']
    # The readiness reader decodes with the ASHA output codec.
    parser_encoding: str = DEFAULTS['PARSER']['ENCODING']
    parser_decode_errors: str = DEFAULTS['PARSER']['DECODE_ERRORS']
    CONFIG_KEYS = MappingProxyType({name: ('ASHA.' + name.upper(), hint) for name, hint in (
        ('startup_delay', float), ('startup_ready_marker', str),
        ('startup_ready_timeout', float), ('select_timeout', float), ('read_buf_size', int))})
    # Shared with the stream parser (AshaParserSettings); kept apart from the
    # ASHA-section CONFIG_KEYS so the section's own contracts stay intact.
    PARSER_KEYS = MappingProxyType({'parser_encoding': ('PARSER.ENCODING', str),
                                    'parser_decode_errors': ('PARSER.DECODE_ERRORS', str)})

    def __post_init__(self):
        import math
        import sys
        import threading
        for name in ('startup_delay', 'startup_ready_timeout', 'select_timeout'):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
                raise ValueError(f'ASHA.{name.upper()} requires finite numeric seconds')
            # The marker deadline is only compared; nonpositive retains immediate
            # timeout/proceed semantics. Sleep/select require valid wait budgets.
            if name != 'startup_ready_timeout' and not 0 <= value <= threading.TIMEOUT_MAX:
                raise ValueError(f'ASHA.{name.upper()} requires nonnegative platform-sized seconds')
            object.__setattr__(self, name, float(value))
        if not isinstance(self.startup_ready_marker, str):
            raise ValueError('ASHA.STARTUP_READY_MARKER requires a literal string')
        if type(self.read_buf_size) is not int or not 1 <= self.read_buf_size <= sys.maxsize:
            raise ValueError('ASHA.READ_BUF_SIZE requires integer 1..sys.maxsize')
        # Same domains as the stream parser (AshaParserSettings).
        import codecs
        try:
            codec = codecs.lookup(self.parser_encoding)
        except (LookupError, TypeError) as exc:
            raise ValueError('PARSER.ENCODING requires a supported text codec') from exc
        if codec.name not in ('utf-8', 'ascii', 'iso8859-1'):
            raise ValueError('PARSER.ENCODING supports utf-8, ascii or iso8859-1')
        object.__setattr__(self, 'parser_encoding', codec.name)
        if self.parser_decode_errors not in ('ignore', 'replace', 'strict', 'backslashreplace',
                                             'surrogateescape', 'surrogatepass'):
            raise ValueError('PARSER.DECODE_ERRORS requires a supported standard decoding handler')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in (*cls.CONFIG_KEYS, *cls.PARSER_KEYS)})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None)
                      for name, (key, hint) in (*cls.CONFIG_KEYS.items(), *cls.PARSER_KEYS.items())})


@dataclass(frozen=True, slots=True)
class AshaCapabilitySettings:
    """Optional post-build capability command, not a privilege/success guarantee."""
    auto_setcap: bool = DEFAULTS['ASHA']['AUTO_SETCAP']
    setcap_cmd: tuple[str, ...] = tuple(DEFAULTS['ASHA']['SETCAP_CMD'])
    setcap_timeout: float = DEFAULTS['APP']['SETCAP_TIMEOUT']

    def __post_init__(self):
        import math
        import threading
        if type(self.auto_setcap) is not bool:
            raise ValueError('ASHA.AUTO_SETCAP requires boolean')
        argv = self.setcap_cmd
        if (not isinstance(argv, (list, tuple))
                or (self.auto_setcap and not argv) or (argv and not argv[0])
                or any(not isinstance(v, str) or '\0' in v for v in argv)):
            raise ValueError('ASHA.SETCAP_CMD requires argv without NUL; nonempty when enabled')
        object.__setattr__(self, 'setcap_cmd', tuple(argv))
        value = self.setcap_timeout
        if (isinstance(value, bool) or not isinstance(value, (int, float))
                or not math.isfinite(value) or not 0 <= value <= threading.TIMEOUT_MAX):
            raise ValueError('APP.SETCAP_TIMEOUT requires finite nonnegative platform-sized seconds')
        object.__setattr__(self, 'setcap_timeout', float(value))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{f.name: getattr(settings, f.name, f.default) for f in fields(cls)})

    @classmethod
    def from_config(cls, config):
        return cls(config.get('ASHA.AUTO_SETCAP', bool, None, cli_key='auto_setcap'),
                   config.get('ASHA.SETCAP_CMD', list, None),
                   config.get('APP.SETCAP_TIMEOUT', float, None))


@dataclass(frozen=True, slots=True)
class BuildCommandSettings:
    """Immutable command/budget profile captured before any build side effects."""
    git_cmd: tuple[str, ...] = tuple(DEFAULTS['ASHA_BUILD']['GIT_CMD'])
    git_rev_parse_cmd: tuple[str, ...] = tuple(DEFAULTS['ASHA_BUILD']['GIT_REV_PARSE_CMD'])
    cmake_cmd: tuple[str, ...] = tuple(DEFAULTS['ASHA_BUILD']['CMAKE_CMD'])
    make_cmd: tuple[str, ...] = tuple(DEFAULTS['ASHA_BUILD']['MAKE_CMD'])
    cmake_args: tuple[str, ...] = tuple(DEFAULTS['ASHA']['CMAKE_ARGS'])
    make_args: tuple[str, ...] = tuple(DEFAULTS['ASHA']['MAKE_ARGS'])
    clone_timeout: float = DEFAULTS['ASHA_BUILD']['CLONE_TIMEOUT']
    revision_timeout: float = DEFAULTS['ASHA_BUILD']['REVISION_TIMEOUT']
    configure_timeout: float = DEFAULTS['ASHA_BUILD']['CONFIGURE_TIMEOUT']
    build_timeout: float = DEFAULTS['ASHA_BUILD']['BUILD_TIMEOUT']
    lock_timeout: float = DEFAULTS['ASHA_BUILD']['LOCK_TIMEOUT']
    lock_poll_interval: float = DEFAULTS['ASHA_BUILD']['LOCK_POLL_INTERVAL']

    def __post_init__(self):
        import math
        for item in fields(self):
            value = getattr(self, item.name)
            if item.name.endswith(('_timeout', '_interval')):
                if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value < .001:
                    raise ValueError(f'ASHA_BUILD.{item.name.upper()} must be finite seconds >= 0.001')
            else:
                if not isinstance(value, (list, tuple)) or any(not isinstance(v, str) or '\0' in v for v in value):
                    raise ValueError(f'{item.name} must contain argv strings without NUL')
                if item.name.endswith('_cmd') and (not value or not value[0]):
                    raise ValueError(f'{item.name} must have a nonempty executable')
                object.__setattr__(self, item.name, tuple(value))

    @classmethod
    def from_process_settings(cls, settings):
        # None is the historical direct-construction sentinel. An explicitly
        # empty configured command must never silently select another binary.
        values = {f.name: getattr(settings, f.name, f.default) for f in fields(cls)}
        for f in fields(cls):
            if f.name.endswith('_cmd') and values[f.name] is None:
                values[f.name] = f.default
        return cls(**values)


# PARSER.RAW_MIRROR_DECODE_ERRORS domain: 'strict' could stop the reader thread.
RAW_MIRROR_DECODE_ERRORS = ('ignore', 'replace', 'backslashreplace', 'surrogateescape')


@dataclass(frozen=True, slots=True)
class AshaParserSettings:
    encoding: str = DEFAULTS['PARSER']['ENCODING']
    line_delim: str = DEFAULTS['PARSER']['LINE_DELIM']
    decode_errors: str = DEFAULTS['PARSER']['DECODE_ERRORS']
    remove_marker: str = DEFAULTS['PARSER']['REMOVE_MARKER']
    ring_marker: str = DEFAULTS['PARSER']['RING_MARKER']
    ready_marker: str = DEFAULTS['PARSER']['READY_MARKER']
    state_marker: str = DEFAULTS['PARSER']['STATE_MARKER']
    paused_marker: str = DEFAULTS['PARSER']['PAUSED_MARKER']
    streaming_marker: str = DEFAULTS['PARSER']['STREAMING_MARKER']
    connected_false_marker: str = DEFAULTS['PARSER']['CONNECTED_FALSE_MARKER']
    state_new_prefix: str = DEFAULTS['PARSER']['STATE_NEW_PREFIX']
    re_ring_pattern: str = DEFAULTS['REGEX']['RING_PATTERN']
    re_remove_pattern: str = DEFAULTS['REGEX']['REMOVE_PATTERN']
    re_crit_pattern: str = DEFAULTS['REGEX']['CRIT_PATTERN']
    re_ready_pattern: str = DEFAULTS['REGEX']['READY_PATTERN']
    max_buf_size: int = DEFAULTS['APP']['PARSER_MAX_BUF_SIZE']
    # DEBUG raw-output mirror handler (never 'strict').
    raw_mirror_decode_errors: str = DEFAULTS['PARSER']['RAW_MIRROR_DECODE_ERRORS']
    delimiter: bytes = field(init=False, repr=False)
    retain_size: int = field(init=False)
    ring_regex: object = field(init=False, repr=False)
    remove_regex: object = field(init=False, repr=False)
    crit_regex: object = field(init=False, repr=False)
    ready_regex: object = field(init=False, repr=False)

    @classmethod
    def config_key(cls, name):
        if name == 'max_buf_size':
            return 'APP.PARSER_MAX_BUF_SIZE'
        if name.startswith('re_'):
            return 'REGEX.' + name[3:].upper()
        return 'PARSER.' + name.upper()

    @classmethod
    def defaults(cls):
        return {f.name: f.default for f in fields(cls) if f.init}

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(cls.config_key(name), type(default), None)
                      for name, default in cls.defaults().items()})

    def __post_init__(self):
        import codecs
        import re
        import sys
        try:
            codec = codecs.lookup(self.encoding)
        except (TypeError, LookupError) as exc:
            raise ValueError('PARSER.ENCODING requires a supported text codec') from exc
        if codec.name not in ('utf-8', 'ascii', 'iso8859-1'):
            raise ValueError('PARSER.ENCODING supports utf-8, ascii or iso8859-1')
        object.__setattr__(self, 'encoding', codec.name)
        if self.decode_errors not in ('ignore', 'replace', 'strict', 'backslashreplace', 'surrogateescape', 'surrogatepass'):
            raise ValueError('PARSER.DECODE_ERRORS requires a supported standard decoding handler')
        if self.raw_mirror_decode_errors not in RAW_MIRROR_DECODE_ERRORS:
            raise ValueError('PARSER.RAW_MIRROR_DECODE_ERRORS must be one of ' + ', '.join(RAW_MIRROR_DECODE_ERRORS))
        if type(self.max_buf_size) is not int or not 1 <= self.max_buf_size <= sys.maxsize:
            raise ValueError('APP.PARSER_MAX_BUF_SIZE must be a positive platform-sized integer')
        # Preserve the historical negative-floor-slice rounding for odd limits.
        object.__setattr__(self, 'retain_size', (self.max_buf_size + 1) // 2)
        for name in ('line_delim', 'remove_marker', 'ring_marker', 'ready_marker', 'state_marker',
                     'paused_marker', 'streaming_marker', 'connected_false_marker', 'state_new_prefix'):
            text = getattr(self, name)
            if not isinstance(text, str) or '\0' in text:
                raise ValueError(f'{self.config_key(name)} must be a NUL-free string')
            if not text and name not in ('connected_false_marker', 'state_new_prefix'):
                raise ValueError(f'{self.config_key(name)} must not be empty')
            try:
                text.encode('utf-8')
            except UnicodeError as exc:
                raise ValueError(f'{self.config_key(name)} requires valid UTF-8 text') from exc
        try:
            delimiter = self.line_delim.encode(self.encoding)
        except UnicodeError as exc:
            raise ValueError('PARSER.LINE_DELIM is not encodable in PARSER.ENCODING') from exc
        if len(delimiter) > self.retain_size:
            raise ValueError('PARSER.LINE_DELIM must fit in the retained overflow tail')
        object.__setattr__(self, 'delimiter', delimiter)
        if self.paused_marker in self.streaming_marker or self.streaming_marker in self.paused_marker:
            raise ValueError('PARSER state tokens must not equal or contain one another')
        for role in ('ring', 'remove', 'crit', 'ready'):
            name = 're_' + role + '_pattern'
            pattern = getattr(self, name)
            if not isinstance(pattern, str):
                raise ValueError(f'{self.config_key(name)} requires regex text')
            if pattern == '':
                pattern = self.defaults()[name]  # historical empty-pattern default selection
                object.__setattr__(self, name, pattern)
            try:
                compiled = re.compile(pattern)
            except (re.error, TypeError) as exc:
                raise ValueError(f'{self.config_key(name)} must be a valid regex') from exc
            if role in ('ring', 'remove') and compiled.groups < 1:
                raise ValueError(f'{self.config_key(name)} requires at least one capture group')
            object.__setattr__(self, role + '_regex', compiled)


@dataclass(frozen=True, slots=True)
class AshaCleanupTimingSettings:
    """Owned process-manager timing; unrelated shutdown/grace budgets stay separate."""
    kill_settle_delay: float = DEFAULTS['ASHA']['KILL_SETTLE_DELAY']
    kill_existing_deadline: float = DEFAULTS['ASHA']['KILL_EXISTING_DEADLINE']
    kill_poll_interval: float = DEFAULTS['ASHA']['KILL_POLL_INTERVAL']
    kill_retry_count: int = DEFAULTS['ASHA']['KILL_RETRY_COUNT']
    terminate_wait_timeout: float = DEFAULTS['ASHA']['TERMINATE_WAIT_TIMEOUT']
    post_sigkill_wait_timeout: float = DEFAULTS['ASHA']['POST_SIGKILL_WAIT_TIMEOUT']

    @classmethod
    def config_key(cls, name):
        return 'ASHA.' + name.upper()

    @classmethod
    def from_config(cls, config):
        return cls(**{f.name: config.get(cls.config_key(f.name), type(f.default), None)
                      for f in fields(cls)})

    @classmethod
    def from_process_settings(cls, settings):
        return cls(**{f.name: getattr(settings, f.name, f.default) for f in fields(cls)})

    def __post_init__(self):
        import math
        import sys
        import threading
        for item in fields(self):
            value = getattr(self, item.name)
            key = self.config_key(item.name)
            if item.name == 'kill_retry_count':
                if type(value) is not int or not 0 <= value <= sys.maxsize:
                    raise ValueError(f'{key} requires a nonnegative platform-sized integer')
                continue
            if isinstance(value, bool) or not isinstance(value, (float, int)):
                raise ValueError(f'{key} requires finite seconds')
            if not 0 <= value <= threading.TIMEOUT_MAX or not math.isfinite(value):
                raise ValueError(f'{key} requires finite seconds in 0..threading.TIMEOUT_MAX')
            if item.name == 'kill_poll_interval' and value == 0:
                raise ValueError(f'{key} must be positive to avoid busy polling')
