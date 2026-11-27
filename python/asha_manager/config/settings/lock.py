from ..defaults import DEFAULTS
from ._common import _check_text_codec, _check_text_list, _platform_signal
from dataclasses import dataclass, field
from types import MappingProxyType


@dataclass(frozen=True, slots=True)
class GuiReopenSettings:
    """Shared sender/receiver signal contract, separate from shutdown signals."""
    signal_name: str = DEFAULTS['LOCK']['GUI_REOPEN_SIGNAL']
    signal_number: int = field(init=False)

    def __post_init__(self):
        import signal
        if not isinstance(self.signal_name, str):
            raise ValueError('LOCK.GUI_REOPEN_SIGNAL requires a signal name')
        name = (self.signal_name or DEFAULTS['LOCK']['GUI_REOPEN_SIGNAL']).upper()
        if name not in ('SIGUSR1', 'SIGUSR2') or not hasattr(signal, name):
            raise ValueError('LOCK.GUI_REOPEN_SIGNAL supports available SIGUSR1/SIGUSR2 only; shutdown and uncatchable signals are unsupported')
        object.__setattr__(self, 'signal_name', name)
        object.__setattr__(self, 'signal_number', int(getattr(signal, name)))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(getattr(settings, 'gui_reopen_signal', DEFAULTS['LOCK']['GUI_REOPEN_SIGNAL']))

    @classmethod
    def from_config(cls, config):
        return cls(config.get('LOCK.GUI_REOPEN_SIGNAL', str, None))


def _lock_state_tmp_suffix(value):
    """LOCK.STATE_TMP_SUFFIX rule shared by the state writer and the lock-location checks."""
    if not isinstance(value, str):
        raise ValueError('LOCK.STATE_TMP_SUFFIX requires string')
    value = value or DEFAULTS['LOCK']['STATE_TMP_SUFFIX']
    if any(char in value for char in ('/', '\\', '\0')):
        raise ValueError('LOCK.STATE_TMP_SUFFIX must be a filename suffix without separators or NUL')
    return value


@dataclass(frozen=True, slots=True)
class LockStateSettings:
    """Captured state-write metadata and waits; wrapper sampled once per owner."""
    version: str = DEFAULTS['LOCK']['VERSION']
    flush_delay: float = DEFAULTS['LOCK']['FLUSH_DELAY']
    flush_thread_join_timeout: float = DEFAULTS['LOCK']['FLUSH_THREAD_JOIN_TIMEOUT']
    state_tmp_suffix: str = DEFAULTS['LOCK']['STATE_TMP_SUFFIX']
    # Lock-state JSON codec.
    state_encoding: str = DEFAULTS['LOCK']['STATE_ENCODING']
    CONFIG_KEYS = MappingProxyType({
        'version': ('LOCK.VERSION', str, 'lock_version'),
        'flush_delay': ('LOCK.FLUSH_DELAY', str, 'lock_flush_delay'),
        'flush_thread_join_timeout': ('LOCK.FLUSH_THREAD_JOIN_TIMEOUT', float, None),
        'state_tmp_suffix': ('LOCK.STATE_TMP_SUFFIX', str, None),
        'state_encoding': ('LOCK.STATE_ENCODING', str, None),
    })

    @staticmethod
    def _validate(values):
        import math
        import threading
        from ..loader import ConfigValue
        if not isinstance(values['version'], str):
            raise ValueError('LOCK.VERSION requires string metadata')
        suffix = _lock_state_tmp_suffix(values['state_tmp_suffix'])
        _check_text_codec('LOCK.STATE_ENCODING', values['state_encoding'], ascii_compatible=True)
        join = values['flush_thread_join_timeout']
        if isinstance(join, bool):
            raise ValueError('LOCK.FLUSH_THREAD_JOIN_TIMEOUT requires seconds, not boolean')
        try:
            join = float(join)
        except (ValueError, TypeError, OverflowError) as exc:
            raise ValueError('LOCK.FLUSH_THREAD_JOIN_TIMEOUT requires finite seconds') from exc
        if not math.isfinite(join) or not 0 <= join <= threading.TIMEOUT_MAX:
            raise ValueError('LOCK.FLUSH_THREAD_JOIN_TIMEOUT requires nonnegative platform-sized seconds')
        try:
            cv = ConfigValue(values['flush_delay'])
            candidates = ([cv.static_val] if cv.mode == 'static' else
                          cv.rand_choices if cv.rand_choices is not None else [cv.rand_min, cv.rand_max])
            if not candidates or any(isinstance(v, bool) or not isinstance(v, (int, float))
                                    or not 0 <= v <= threading.TIMEOUT_MAX or not math.isfinite(v)
                                    for v in candidates):
                raise ValueError('invalid domain')
            if cv.mode != 'static' and cv.rand_choices is None and cv.rand_min > cv.rand_max:
                raise ValueError('reversed range')
        except (ValueError, TypeError, OverflowError) as exc:
            raise ValueError('LOCK.FLUSH_DELAY requires finite nonnegative seconds/range/choices') from exc
        return cv, join, suffix

    def __post_init__(self):
        cv, join, suffix = self._validate({name: getattr(self, name) for name in self.CONFIG_KEYS})
        object.__setattr__(self, 'flush_delay', float(cv.get()))
        object.__setattr__(self, 'flush_thread_join_timeout', join)
        object.__setattr__(self, 'state_tmp_suffix', suffix)
        object.__setattr__(self, 'state_encoding', _check_text_codec(
            'LOCK.STATE_ENCODING', self.state_encoding, ascii_compatible=True))

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def validate_config(cls, config):
        # Do not sample randomness in preflight; inspect the entire domain.
        cls._validate({name: config.get(key, hint, None, cli_key=cli)
                       for name, (key, hint, cli) in cls.CONFIG_KEYS.items()})


@dataclass(frozen=True, slots=True)
class LockPersistenceSettings:
    """Construction policy for state restoration, setters and release bookkeeping."""
    mark_restart_flag: bool = DEFAULTS['LOCK']['MARK_RESTART_FLAG']
    remove_on_exit: bool = DEFAULTS['LOCK']['REMOVE_ON_EXIT']
    persist_volumes_enabled: bool = DEFAULTS['PERSIST']['VOLUMES_ENABLED']
    persist_latencies_enabled: bool = DEFAULTS['PERSIST']['LATENCIES_ENABLED']
    CONFIG_KEYS = MappingProxyType({
        'mark_restart_flag': ('LOCK.MARK_RESTART_FLAG', None),
        'remove_on_exit': ('LOCK.REMOVE_ON_EXIT', None),
        'persist_volumes_enabled': ('PERSIST.VOLUMES_ENABLED', 'persist_volumes'),
        'persist_latencies_enabled': ('PERSIST.LATENCIES_ENABLED', 'persist_latencies'),
    })

    def __post_init__(self):
        for name, (key, _cli) in self.CONFIG_KEYS.items():
            if type(getattr(self, name)) is not bool:
                raise ValueError(f'{key} requires boolean')

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, bool, None, cli_key=cli)
                      for name, (key, cli) in cls.CONFIG_KEYS.items()})


def _lock_permission_mode(label, value, required, purpose):
    """Exact integer permission bits 0..0o777 that keep the owner bits the lock code uses."""
    if type(value) is not int:
        raise ValueError(f'{label} requires an integer permission mode 0..511 (0o777)')
    if not 0 <= value <= 0o777:
        raise ValueError(f'{label} must be a permission mode 0..511 (0o777), not {value}')
    if value & required != required:
        raise ValueError(f'{label} ({value:#o}) must keep owner {purpose} permission ({required:#o})')
    return value


@dataclass(frozen=True, slots=True)
class LockLocationSettings:
    """Lock directory, lock/state file names and directory mode, resolved once.

    Bootstrap captures this before any lock-directory effect. '~' and '{uid}' in
    LOCK.DIR are expanded once here ('{uid}' becomes the numeric UID, so the
    registered default is environment-independent); relative paths stay relative
    to the working directory. prepare_lock_directory() creates the directory
    (intermediate directories get the default mode) and chmods it to
    LOCK.DIR_PERMS on every start, including an existing directory; chmod errors
    are ignored. The lock and state paths are os.path.join(directory, name): an
    absolute name replaces the directory and a name with directory components
    needs an existing directory. The state writer replaces the state file through
    state path + LOCK.STATE_TMP_SUFFIX, so the lock path must differ from both;
    the comparison is lexical (normpath), not a filesystem identity check.
    """
    lock_dir: str = DEFAULTS['LOCK']['DIR']
    lock_file: str = DEFAULTS['LOCK']['FILE']
    state_file: str = DEFAULTS['LOCK']['STATE_FILE']
    dir_perms: int = DEFAULTS['LOCK']['DIR_PERMS']
    state_tmp_suffix: str = DEFAULTS['LOCK']['STATE_TMP_SUFFIX']
    directory: str = field(init=False, repr=False, compare=False)
    lock_path: str = field(init=False, repr=False, compare=False)
    state_path: str = field(init=False, repr=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'lock_dir': ('LOCK.DIR', str),
        'lock_file': ('LOCK.FILE', str),
        'state_file': ('LOCK.STATE_FILE', str),
        'dir_perms': ('LOCK.DIR_PERMS', int),
        'state_tmp_suffix': ('LOCK.STATE_TMP_SUFFIX', str)})

    def __post_init__(self):
        import os
        # makedirs('') raised FileNotFoundError after startup had begun.
        if not isinstance(self.lock_dir, str) or not self.lock_dir or '\0' in self.lock_dir:
            raise ValueError('LOCK.DIR requires a nonempty path without NUL')
        _lock_permission_mode('LOCK.DIR_PERMS', self.dir_perms, 0o700, 'read/write/search')
        for name in ('lock_file', 'state_file'):
            if not isinstance(getattr(self, name), str):
                raise ValueError(f'{self.CONFIG_KEYS[name][0]} requires a file name string')
        # '~' expansion first (existing contract), then '{uid}' -> numeric UID so
        # the registered default "/run/user/{uid}/asha_manager" resolves per user.
        # Plain str.replace: str.format() would misread unrelated braces in a
        # user-supplied path; the UID is digits, so expansion cannot introduce NUL.
        directory = os.path.expanduser(self.lock_dir)
        directory = directory.replace('{uid}', str(os.getuid()))
        lock_path = os.path.join(directory, self.lock_file)
        state_path = os.path.join(directory, self.state_file)
        self._check_names(lock_path, state_path, ('LOCK.FILE', 'LOCK.STATE_FILE'))
        if os.path.normpath(directory) in (os.path.normpath(lock_path), os.path.normpath(state_path)):
            raise ValueError('LOCK.FILE and LOCK.STATE_FILE must name files inside LOCK.DIR, '
                             'not the directory itself')
        # Validated last: an invalid suffix is reported by the state-write policy.
        suffix = _lock_state_tmp_suffix(self.state_tmp_suffix)
        self._check_temporary(lock_path, state_path, suffix, ('LOCK.FILE', 'LOCK.STATE_FILE'))
        if os.path.normpath(state_path + suffix) == os.path.normpath(directory):
            raise ValueError('LOCK.STATE_FILE + LOCK.STATE_TMP_SUFFIX must not name LOCK.DIR itself')
        object.__setattr__(self, 'state_tmp_suffix', suffix)
        object.__setattr__(self, 'directory', directory)
        object.__setattr__(self, 'lock_path', lock_path)
        object.__setattr__(self, 'state_path', state_path)

    @staticmethod
    def _check_names(lock_path, state_path, labels):
        import os
        for label, path in zip(labels, (lock_path, state_path)):
            if not isinstance(path, str) or '\0' in path:
                raise ValueError(f'{label} requires a path without NUL')
            # os.open() of '', '.', '..' or a trailing separator fails (ENOENT or
            # EISDIR): acquire() then reported "Another instance is already
            # running" and every state write failed.
            if os.path.basename(path) in ('', '.', '..'):
                raise ValueError(f"{label} must name a file (nonempty final component other than "
                                 "'.' or '..')")
        if os.path.normpath(lock_path) == os.path.normpath(state_path):
            raise ValueError(f'{labels[0]} and {labels[1]} must name different files: the state '
                             'writer replaces the state file, which would swap the flocked lock inode')

    @staticmethod
    def _check_temporary(lock_path, state_path, suffix, labels):
        import os
        if os.path.normpath(lock_path) == os.path.normpath(state_path + suffix):
            raise ValueError(f"{labels[0]} must differ from the state writer's temporary file "
                             f'({labels[1]} + LOCK.STATE_TMP_SUFFIX {suffix!r})')

    @classmethod
    def check_paths(cls, lock_path, state_path, state_tmp_suffix):
        """Same file rules for direct ProcessLockManager construction."""
        labels = ('lock path', 'state path')
        cls._check_names(lock_path, state_path, labels)
        cls._check_temporary(lock_path, state_path, _lock_state_tmp_suffix(state_tmp_suffix), labels)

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
class LockFileModeSettings:
    """Lock-file creation mode and state-file mode, resolved once per lock owner.

    LOCK.PERMS is octal text parsed with int(text, 8) ('0o600', '600', '0600').
    Text that cannot be parsed keeps the documented LOCK.FALLBACK_PERMS contract;
    parse_failed lets the owner log it. The mode is passed to os.open() when the
    lock file is created (the umask applies) and applied exactly with chmod to the
    state writer's temporary file, after it is written and before it replaces the
    state file. Owner read/write is required: an existing lock file is reopened
    read/write and the state file is read back at acquire and by GUI reopen.
    """
    perms: object = DEFAULTS['LOCK']['PERMS']
    fallback_perms: int = DEFAULTS['LOCK']['FALLBACK_PERMS']
    mode: int = field(init=False, compare=False)
    parse_failed: bool = field(init=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'perms': ('LOCK.PERMS', str),
        'fallback_perms': ('LOCK.FALLBACK_PERMS', int)})

    def __post_init__(self):
        fallback = _lock_permission_mode('LOCK.FALLBACK_PERMS', self.fallback_perms, 0o600, 'read/write')
        perms, parse_failed = self.perms, False
        if isinstance(perms, str):
            try:
                mode = int(perms, 8)
            except ValueError:
                mode, parse_failed = fallback, True
        elif type(perms) is int:
            mode = perms  # direct construction keeps the historical integer form
        else:
            raise ValueError('LOCK.PERMS requires octal permission text such as 0o600')
        if not parse_failed:
            # '-600' parsed to -384 and '7777' to setuid/setgid/sticky bits.
            _lock_permission_mode(f'LOCK.PERMS {perms!r}', mode, 0o600, 'read/write')
        object.__setattr__(self, 'mode', mode)
        object.__setattr__(self, 'parse_failed', parse_failed)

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
class LockSettings:
    """Lock/state-file carrier built once in bootstrap (frozen).

    ProcessLockManager captures validated sub-profiles from it (state, file
    modes, persistence gates, stale-owner policy, GUI reopen, handoff, audio
    cleanup). List values are stored as tuples; validation stays with the
    sub-profiles.
    """
    version: str
    perms: str
    fallback_perms: int
    mark_restart_flag: bool
    remove_on_exit: bool
    flush_delay: str
    dir_perms: int
    pactl_cmd: str
    pactl_unload_module: list[str]
    cleanup_signal: str
    persist_volumes_enabled: bool
    persist_latencies_enabled: bool
    lat1_default: int
    lat2_default: int
    pid_reuse_threshold: float
    # Join timeout for the state-file flush thread on release
    # (LOCK.FLUSH_THREAD_JOIN_TIMEOUT).
    flush_thread_join_timeout: float = DEFAULTS['LOCK']['FLUSH_THREAD_JOIN_TIMEOUT']
    # Atomic state-file write temp suffix (LOCK.STATE_TMP_SUFFIX).
    state_tmp_suffix: str = DEFAULTS['LOCK']['STATE_TMP_SUFFIX']
    # Signal used to ask a lock-holding instance to reopen its GUI
    # (LOCK.GUI_REOPEN_SIGNAL; resolved via getattr(signal, name)).
    gui_reopen_signal: str = DEFAULTS['LOCK']['GUI_REOPEN_SIGNAL']
    # Environment variables of the lock-fd inheritance restart protocol
    # (ENV.LOCK_FD_KEY / ENV.LOCK_PATH_KEY).
    env_lock_fd_key: str = DEFAULTS['ENV']['LOCK_FD_KEY']
    env_lock_path_key: str = DEFAULTS['ENV']['LOCK_PATH_KEY']
    cleanup_command_timeout: float = DEFAULTS['LOCK']['CLEANUP_COMMAND_TIMEOUT']
    # Stale-owner command-line identity and the state codec.
    owner_cmdline_markers: tuple = tuple(DEFAULTS['LOCK']['OWNER_CMDLINE_MARKERS'])
    owner_cmdline_suffixes: tuple = tuple(DEFAULTS['LOCK']['OWNER_CMDLINE_SUFFIXES'])
    state_encoding: str = DEFAULTS['LOCK']['STATE_ENCODING']

    def __post_init__(self):
        for name in self.__dataclass_fields__:
            value = getattr(self, name)
            if isinstance(value, list):
                object.__setattr__(self, name, tuple(value))


@dataclass(frozen=True, slots=True)
class StaleLockOwnerSettings:
    """Previous-instance termination during lock acquisition, resolved once.

    Only a recorded owner PID other than ours that passes every identity guard
    (creation time within PID_REUSE_THRESHOLD seconds of the recorded start time,
    this interpreter's executable, an application command line) receives
    CLEANUP.SIGNAL. A guard that cannot be evaluated withholds the signal. A
    delivered signal is not proof that the previous instance exited.
    """
    cleanup_signal: str = DEFAULTS['CLEANUP']['SIGNAL']
    pid_reuse_threshold: float = DEFAULTS['LOCK']['PID_REUSE_THRESHOLD']
    # Application command-line identity (guard 3).
    owner_cmdline_markers: tuple = tuple(DEFAULTS['LOCK']['OWNER_CMDLINE_MARKERS'])
    owner_cmdline_suffixes: tuple = tuple(DEFAULTS['LOCK']['OWNER_CMDLINE_SUFFIXES'])
    cleanup_signum: object = field(init=False, repr=False, compare=False)
    CONFIG_KEYS = MappingProxyType({
        'cleanup_signal': ('CLEANUP.SIGNAL', str),
        'pid_reuse_threshold': ('LOCK.PID_REUSE_THRESHOLD', float),
        'owner_cmdline_markers': ('LOCK.OWNER_CMDLINE_MARKERS', list),
        'owner_cmdline_suffixes': ('LOCK.OWNER_CMDLINE_SUFFIXES', list)})

    def __post_init__(self):
        import math
        name, member = _platform_signal('CLEANUP.SIGNAL', self.cleanup_signal)
        object.__setattr__(self, 'cleanup_signal', name)
        object.__setattr__(self, 'cleanup_signum', member)
        threshold = self.pid_reuse_threshold
        message = 'LOCK.PID_REUSE_THRESHOLD requires finite nonnegative seconds'
        if isinstance(threshold, bool) or not isinstance(threshold, (int, float)):
            raise ValueError(message)
        try:
            threshold = float(threshold)
        except OverflowError:
            raise ValueError(message) from None
        # Negative values used to refuse every signal (abs() > negative); NaN
        # made the guard pass for any creation time; infinity disabled it.
        if not math.isfinite(threshold) or threshold < 0:
            raise ValueError(message)
        object.__setattr__(self, 'pid_reuse_threshold', threshold)
        for name in ('owner_cmdline_markers', 'owner_cmdline_suffixes'):
            object.__setattr__(self, name, _check_text_list(self.CONFIG_KEYS[name][0], getattr(self, name)))

    def owner_cmdline_matches(self, cmdline):
        """True when some argument identifies this application (empty lists never match)."""
        return any(any(marker in arg for marker in self.owner_cmdline_markers)
                   or arg.endswith(tuple(self.owner_cmdline_suffixes))
                   for arg in cmdline)

    @classmethod
    def capture(cls, settings):
        if isinstance(settings, cls):
            return settings
        return cls(**{name: getattr(settings, name, cls.__dataclass_fields__[name].default)
                      for name in cls.CONFIG_KEYS})

    @classmethod
    def from_config(cls, config):
        return cls(**{name: config.get(key, hint, None) for name, (key, hint) in cls.CONFIG_KEYS.items()})
