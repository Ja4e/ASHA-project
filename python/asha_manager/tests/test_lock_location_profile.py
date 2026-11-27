"""Lock location, file modes and handoff names.

Filesystem effects stay inside tmp_path; no Bluetooth, D-Bus, audio or process
operations run.
"""
import ast
import fcntl
import os
import stat
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import Mock, call, patch

import pytest

from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import (LockFileModeSettings, LockHandoffSettings,
                                          LockLocationSettings, LockSettings)
from asha_manager.app import wiring as bootstrap
from asha_manager.core import lock as module
from asha_manager.core.events import BackendRestartRequired
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_no_device_startup import invoke
from test_configuration_rewiring import force_fields

KEYS = ('LOCK.DIR', 'LOCK.FILE', 'LOCK.STATE_FILE', 'LOCK.PERMS', 'LOCK.FALLBACK_PERMS',
        'LOCK.DIR_PERMS', 'ENV.LOCK_FD_KEY', 'ENV.LOCK_PATH_KEY')
EXCLUSIVE = fcntl.LOCK_EX | fcntl.LOCK_NB
FD_NAME, PATH_NAME = DEFAULTS['ENV']['LOCK_FD_KEY'], DEFAULTS['ENV']['LOCK_PATH_KEY']
SAME = NS(st_ino=5, st_dev=6)
LATE = AssertionError('late config read')


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {'HOME': '/home/tester'}, clear=True):
        yield


def run_lock_section(cfg, **names):
    """Execute bootstrap's actual lock statements with the effects replaced."""
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    # The Bootstrap stage method whose own statements assign lock_location.
    stage = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and any(
        isinstance(s, ast.Assign) and any(isinstance(t, ast.Name) and t.id == 'lock_location' for t in s.targets)
        for s in n.body))
    targets = [next((t.id for t in s.targets if isinstance(t, ast.Name)), None)
               if isinstance(s, ast.Assign) else None for s in stage.body]
    start, end = targets.index('lock_location'), targets.index('lock_manager')
    code = compile(ast.Module(body=stage.body[start:end + 1], type_ignores=[]),
                   str(ROOT / 'app/wiring.py'), 'exec')
    scope = dict(vars(bootstrap), config=cfg, logger=Mock(),
                 thread_settings=bootstrap.ThreadSettings.from_config(cfg),
                 audio_session=bootstrap.AudioSessionSettings.from_config(cfg), **names)
    exec(code, scope)
    return scope


def owner_for(cfg, logger=None, paths=None):
    """Bootstrap-evaluated location and carrier feeding a real ProcessLockManager."""
    location = bootstrap_settings('lock_location', cfg)
    settings = bootstrap_settings('lock_settings', cfg)
    lock_path, state_path = paths or (location.lock_path, location.state_path)
    with patch.object(module.atexit, 'register'):
        owner = module.ProcessLockManager(lock_path, state_path, settings, logger or Mock())
    return location, settings, owner


def handoff_owner(data=None, logger=None):
    _, settings, owner = owner_for(config(data), logger, ('/mock/lock', '/mock/state'))
    owner._write_state = Mock()
    owner._read_old_state = Mock(return_value={})
    owner._cleanup_leftover = Mock()
    return settings, owner


# ------------------------------------------------------------------ location
def test_defaults_come_from_the_registry_only():
    location = bootstrap_settings('lock_location', config())
    # The registered default is the environment-independent '{uid}' template;
    # the resolved directory expands it per user (see {uid} tests below).
    assert DEFAULTS['LOCK']['DIR'] == '/run/user/{uid}/asha_manager'
    assert location.directory == f'/run/user/{os.getuid()}/asha_manager'
    assert location.lock_path == os.path.join(location.directory, DEFAULTS['LOCK']['FILE'])
    assert location.state_path == os.path.join(location.directory, DEFAULTS['LOCK']['STATE_FILE'])
    assert location.dir_perms == DEFAULTS['LOCK']['DIR_PERMS'] == 0o700
    modes, names = LockFileModeSettings(), LockHandoffSettings()
    assert (modes.mode, modes.parse_failed, modes.fallback_perms) == (0o600, False, 0o600)
    assert (names.env_lock_fd_key, names.env_lock_path_key) == ('_ASHA_LOCK_FD', '_ASHA_LOCK_PATH')


def test_uid_placeholder_expands_in_default_and_user_values():
    """'{uid}' resolves to the numeric UID at the same expansion point as '~'."""
    from unittest.mock import patch
    default = LockLocationSettings()
    assert default.lock_dir == '/run/user/{uid}/asha_manager'
    assert default.directory == f'/run/user/{os.getuid()}/asha_manager'
    with patch('os.getuid', return_value=4242):
        # The registered default text is identical for every user; only the
        # per-instance expansion differs.
        assert DEFAULTS['LOCK']['DIR'] == '/run/user/{uid}/asha_manager'
        assert LockLocationSettings().directory == '/run/user/4242/asha_manager'
        # A user-supplied path gets the same uniform expansion.
        assert LockLocationSettings(lock_dir='/tmp/asha-{uid}').directory == '/tmp/asha-4242'
    # '~' still expands, and both forms compose.
    assert LockLocationSettings(lock_dir='~/asha-{uid}').directory == \
        os.path.expanduser(f'~/asha-{os.getuid()}')
    # A path without the placeholder is untouched.
    assert LockLocationSettings(lock_dir='/var/lib/asha').directory == '/var/lib/asha'


def test_bootstrap_section_uses_one_location_snapshot_for_directory_and_paths():
    cfg = config({'LOCK': {'DIR': '~/locks', 'FILE': 'custom.lock', 'STATE_FILE': 'custom.state',
                           'DIR_PERMS': 0o750}})
    effects = Mock()
    scope = run_lock_section(cfg, prepare_lock_directory=effects.prepare,
                             ProcessLockManager=effects.manager)
    location = scope['lock_location']
    assert isinstance(location, LockLocationSettings)
    assert (location.directory, location.lock_path, location.state_path, location.dir_perms) == (
        '/home/tester/locks', '/home/tester/locks/custom.lock', '/home/tester/locks/custom.state', 0o750)
    assert [name for name, _args, _kwargs in effects.mock_calls] == ['prepare', 'manager']
    effects.prepare.assert_called_once_with(location)
    args, kwargs = effects.manager.call_args
    assert args[:2] == ('/home/tester/locks/custom.lock', '/home/tester/locks/custom.state')
    assert isinstance(args[2], LockSettings) and args[3] is scope['logger']
    assert kwargs == {'thread_settings': scope['thread_settings']}
    # '~' was expanded once, at capture; the snapshot is immutable.
    with patch.dict('os.environ', {'HOME': '/elsewhere'}):
        assert location.lock_path == '/home/tester/locks/custom.lock'
    with pytest.raises(FrozenInstanceError):
        location.lock_path = '/tmp/other'


def test_bootstrap_carrier_feeds_the_mode_and_handoff_profiles():
    cfg = config({'LOCK': {'PERMS': '0o640', 'FALLBACK_PERMS': 0o660, 'DIR_PERMS': 0o710},
                  'ENV': {'LOCK_FD_KEY': 'MY_FD', 'LOCK_PATH_KEY': 'MY_PATH'}})
    scope = run_lock_section(cfg, prepare_lock_directory=Mock(), ProcessLockManager=Mock())
    carrier = scope['lock_settings']
    assert (carrier.perms, carrier.fallback_perms, carrier.dir_perms) == ('0o640', 0o660, 0o710)
    assert (carrier.env_lock_fd_key, carrier.env_lock_path_key) == ('MY_FD', 'MY_PATH')
    assert LockFileModeSettings.capture(carrier).mode == 0o640
    assert LockHandoffSettings.capture(carrier).env_lock_path_key == 'MY_PATH'


def test_prepare_creates_directory_and_applies_mode_on_every_start(tmp_path):
    target = tmp_path / 'outer' / 'locks'
    location = LockLocationSettings(lock_dir=str(target), dir_perms=0o750)
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        module.prepare_lock_directory(location)
    assert (tmp_path / 'outer').is_dir()
    assert stat.S_IMODE(target.stat().st_mode) == 0o750
    target.chmod(0o777)
    module.prepare_lock_directory(location)  # existing directory: chmod again (unchanged behavior)
    assert stat.S_IMODE(target.stat().st_mode) == 0o750


def test_prepare_ignores_chmod_errors_but_propagates_makedirs_errors():
    location = LockLocationSettings(lock_dir='/mock/locks', dir_perms=0o770)
    with patch.object(module.os, 'makedirs') as makedirs, \
         patch.object(module.os, 'chmod', side_effect=PermissionError) as chmod:
        module.prepare_lock_directory(location)
    makedirs.assert_called_once_with('/mock/locks', exist_ok=True)
    chmod.assert_called_once_with('/mock/locks', 0o770)
    with patch.object(module.os, 'makedirs', side_effect=PermissionError), \
         patch.object(module.os, 'chmod') as chmod:
        with pytest.raises(PermissionError):
            module.prepare_lock_directory(location)
    chmod.assert_not_called()


def test_real_acquire_uses_configured_names_and_modes(tmp_path):
    base = {'DIR': str(tmp_path / 'locks'), 'PERMS': '0o640', 'DIR_PERMS': 0o750}
    cfg = config({'LOCK': dict(base, FILE='custom.lock', STATE_FILE='custom.state')})
    location, settings, owner = owner_for(cfg)
    _, _, rival = owner_for(cfg)
    _, _, separate = owner_for(config({'LOCK': dict(base, FILE='other.lock', STATE_FILE='other.state')}))
    module.prepare_lock_directory(location)
    lock_file, state_file = tmp_path / 'locks' / 'custom.lock', tmp_path / 'locks' / 'custom.state'
    with patch.object(module.threading, 'Thread'), patch.object(module.subprocess, 'run') as run, \
         patch.object(ConfigResolver, 'get', side_effect=LATE):
        assert owner.acquire()
        try:
            assert lock_file.is_file() and state_file.is_file()
            assert stat.S_IMODE(state_file.stat().st_mode) == 0o640  # exact chmod
            lock_mode = stat.S_IMODE(lock_file.stat().st_mode)
            assert lock_mode & ~0o640 == 0 and lock_mode & 0o600 == 0o600  # umask applies
            assert not (tmp_path / 'locks' / 'custom.state.tmp').exists()
            assert not (tmp_path / 'locks' / DEFAULTS['LOCK']['FILE']).exists()
            assert rival.acquire() is False  # the real flock on the configured file
            assert separate.acquire() is True  # another LOCK.FILE is a separate instance
            separate.release()
        finally:
            owner.release(remove_state=True)
    run.assert_not_called()
    assert not lock_file.exists() and not state_file.exists()


# ------------------------------------------------------------------ modes
@pytest.mark.parametrize('perms,fallback,mode,warned', [
    ('0o640', 0o600, 0o640, False), ('640', 0o600, 0o640, False), ('0640', 0o600, 0o640, False),
    (' 660 ', 0o600, 0o660, False), ('6_00', 0o620, 0o600, False),
    ('rw-r-----', 0o640, 0o640, True), ('', 0o660, 0o660, True), ('0x1a0', 0o620, 0o620, True)])
def test_resolved_mode_reaches_lock_open_and_exact_state_chmod(tmp_path, perms, fallback, mode, warned):
    cfg = config({'LOCK': {'DIR': str(tmp_path), 'PERMS': perms, 'FALLBACK_PERMS': fallback}})
    logger = Mock()
    location, settings, owner = owner_for(cfg, logger)
    messages = [c.args[0] for c in logger.warning.call_args_list]
    assert any('LOCK.PERMS' in m and 'LOCK.FALLBACK_PERMS' in m for m in messages) is warned
    force_fields(settings, perms='0o666', fallback_perms=0o666)  # late carrier edits are ignored
    with patch.object(module.threading, 'Thread'), \
         patch.object(module.os, 'open', wraps=os.open) as opened, \
         patch.object(module.os, 'chmod', wraps=os.chmod) as chmod, \
         patch.object(ConfigResolver, 'get', side_effect=LATE):
        assert owner.acquire()
        try:
            assert opened.call_args_list[0] == call(location.lock_path, os.O_CREAT | os.O_RDWR, mode)
            assert call(location.state_path + '.tmp', mode) in chmod.call_args_list
            assert stat.S_IMODE(os.stat(location.state_path).st_mode) == mode
        finally:
            owner.release()
    with pytest.raises(FrozenInstanceError):
        owner._file_modes.mode = 0o666


def test_session_overlay_after_construction_does_not_reach_the_owner(tmp_path):
    session = SessionConfig(config({'LOCK': {'DIR': str(tmp_path), 'PERMS': '0o640'},
                                    'ENV': {'LOCK_FD_KEY': 'MY_FD', 'LOCK_PATH_KEY': 'MY_PATH'}}), logger=Mock())
    _, _, owner = owner_for(session)
    session.set('LOCK.PERMS', '0o666')
    session.set('ENV.LOCK_FD_KEY', 'OTHER_FD')
    assert owner._perms_int == 0o640 and owner._env_lock_fd_key == 'MY_FD'
    assert session.get('LOCK.PERMS', str) == '0o666'


# ------------------------------------------------------------------ handoff
def test_custom_names_are_consumed_and_default_names_left_alone():
    settings, owner = handoff_owner({'ENV': {'LOCK_FD_KEY': 'MY_FD', 'LOCK_PATH_KEY': 'MY_PATH'}})
    force_fields(settings, env_lock_fd_key=FD_NAME)  # late carrier edit is ignored
    env = {'MY_FD': '17', 'MY_PATH': '/not/compared', FD_NAME: '99', PATH_NAME: '/mock/lock'}
    with patch.dict('os.environ', env), patch.object(module.os, 'fstat', return_value=SAME), \
         patch.object(module.os, 'stat', return_value=SAME), patch.object(module.os, 'open') as opened, \
         patch.object(module.fcntl, 'fcntl'), patch.object(module.fcntl, 'flock') as flock, \
         patch.object(module.threading, 'Thread'), patch.object(ConfigResolver, 'get', side_effect=LATE):
        assert owner.acquire()
        remaining = dict(os.environ)
    assert owner._lock_fd == 17 and owner._held
    flock.assert_called_once_with(17, EXCLUSIVE)
    opened.assert_not_called()
    assert 'MY_FD' not in remaining and 'MY_PATH' not in remaining
    assert remaining[FD_NAME] == '99' and remaining[PATH_NAME] == '/mock/lock'


@pytest.mark.parametrize('present', ['fd', 'path'])
def test_handoff_needs_both_names_and_still_removes_one(present):
    settings, owner = handoff_owner({'ENV': {'LOCK_FD_KEY': 'MY_FD', 'LOCK_PATH_KEY': 'MY_PATH'}})
    env = {'MY_FD': '17'} if present == 'fd' else {'MY_PATH': '/mock/lock'}
    with patch.dict('os.environ', env), patch.object(module.os, 'fstat') as fstat, \
         patch.object(module.os, 'open', return_value=23) as opened, patch.object(module.fcntl, 'fcntl'), \
         patch.object(module.fcntl, 'flock') as flock, patch.object(module.threading, 'Thread'):
        assert owner.acquire()
        remaining = dict(os.environ)
    fstat.assert_not_called()
    opened.assert_called_once_with('/mock/lock', os.O_CREAT | os.O_RDWR, 0o600)
    assert flock.call_args_list == [call(23, EXCLUSIVE)] and owner._lock_fd == 23
    assert 'MY_FD' not in remaining and 'MY_PATH' not in remaining


def test_inherited_descriptor_that_cannot_take_the_lock_is_not_adopted():
    logger = Mock()
    settings, owner = handoff_owner(logger=logger)
    with patch.dict('os.environ', {FD_NAME: '17', PATH_NAME: '/mock/lock'}), \
         patch.object(module.os, 'fstat', return_value=SAME), patch.object(module.os, 'stat', return_value=SAME), \
         patch.object(module.os, 'open', return_value=23), patch.object(module.os, 'close') as close, \
         patch.object(module.fcntl, 'fcntl'), patch.object(module.fcntl, 'flock', side_effect=BlockingIOError) as flock, \
         patch.object(module.threading, 'Thread') as worker:
        assert owner.acquire() is False
    assert flock.call_args_list == [call(17, EXCLUSIVE), call(23, EXCLUSIVE)]
    close.assert_called_once_with(23)  # only the fresh descriptor; the inherited one is left alone
    assert not owner._held and owner._lock_fd is None
    worker.assert_not_called()
    owner._write_state.assert_not_called()
    assert 'does not hold' in logger.warning.call_args_list[0].args[0]


def test_mismatched_inherited_descriptor_is_neither_locked_nor_closed():
    settings, owner = handoff_owner()
    with patch.dict('os.environ', {FD_NAME: '17', PATH_NAME: '/mock/lock'}), \
         patch.object(module.os, 'fstat', return_value=NS(st_ino=1, st_dev=6)), \
         patch.object(module.os, 'stat', return_value=SAME), patch.object(module.os, 'open', return_value=23), \
         patch.object(module.os, 'close') as close, patch.object(module.fcntl, 'fcntl'), \
         patch.object(module.fcntl, 'flock') as flock, patch.object(module.threading, 'Thread'):
        assert owner.acquire()
    assert flock.call_args_list == [call(23, EXCLUSIVE)] and owner._lock_fd == 23
    close.assert_not_called()


def test_real_handoff_adopts_only_a_description_that_holds_the_lock(tmp_path):
    cfg = config({'LOCK': {'DIR': str(tmp_path)}})
    location, _, owner = owner_for(cfg)
    _, _, heir = owner_for(cfg)
    holder = os.open(location.lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    other = os.open(location.lock_path, os.O_RDWR)
    try:
        fcntl.flock(holder, fcntl.LOCK_EX)  # another description holds the lock
        with patch.object(module.threading, 'Thread'), patch.object(module.subprocess, 'run') as run:
            # Same inode but not the lock: the old code adopted `other` and returned True.
            with patch.dict('os.environ', {FD_NAME: str(other), PATH_NAME: location.lock_path}):
                assert owner.acquire() is False
            assert not owner._held
            # The genuine handoff: the inherited description is the one holding the lock.
            with patch.dict('os.environ', {FD_NAME: str(holder), PATH_NAME: location.lock_path}):
                assert heir.acquire() is True
            assert heir._lock_fd == holder
            heir.release(remove_state=True)  # unlocks and closes `holder`
            holder = None
        run.assert_not_called()
    finally:
        os.close(other)
        if holder is not None:
            os.close(holder)


# ------------------------------------------------------------------ precedence
def _location(field):
    return lambda cfg: getattr(bootstrap_settings('lock_location', cfg), field)


def _owner(field):
    def read(cfg):
        _, _, owner = owner_for(cfg, paths=('/mock/lock', '/mock/state'))
        return getattr(owner, field)
    return read


PRECEDENCE = [
    ('LOCK.DIR', 'ASHA_LOCK_DIR', '--lock-dir', ('/json', '/cli', '/env'), _location('directory'), str),
    ('LOCK.FILE', 'ASHA_LOCK_FILE', '--lock-file', ('j.lock', 'c.lock', 'e.lock'),
     lambda cfg: os.path.basename(bootstrap_settings('lock_location', cfg).lock_path), str),
    ('LOCK.STATE_FILE', 'ASHA_LOCK_STATE_FILE', '--lock-state-file', ('j.state', 'c.state', 'e.state'),
     lambda cfg: os.path.basename(bootstrap_settings('lock_location', cfg).state_path), str),
    ('LOCK.DIR_PERMS', 'ASHA_LOCK_DIR_PERMS', '--lock-dir-perms', (0o750, 0o770, 0o710), _location('dir_perms'), int),
    ('LOCK.PERMS', 'ASHA_LOCK_PERMS', '--lock-perms', ('0o640', '0o660', '0o620'), _owner('_perms_int'),
     lambda value: int(value, 8)),
    ('LOCK.FALLBACK_PERMS', 'ASHA_LOCK_FALLBACK_PERMS', '--lock-fallback-perms', (0o640, 0o660, 0o620),
     lambda cfg: _owner('_file_modes')(cfg).fallback_perms, int),
    ('ENV.LOCK_FD_KEY', 'ASHA_ENV_LOCK_FD_KEY', '--env-lock-fd-key', ('J_FD', 'C_FD', 'E_FD'),
     _owner('_env_lock_fd_key'), str),
    ('ENV.LOCK_PATH_KEY', 'ASHA_ENV_LOCK_PATH_KEY', '--env-lock-path-key', ('J_PATH', 'C_PATH', 'E_PATH'),
     _owner('_env_lock_path_key'), str),
]


@pytest.mark.parametrize('key,env,flag,values,read,expect', PRECEDENCE, ids=[row[0] for row in PRECEDENCE])
def test_env_cli_json_precedence_reaches_the_captured_consumer_value(key, env, flag, values, read, expect):
    section, name = key.split('.')
    json_value, cli_value, env_value = values
    data = {section: {name: json_value}}
    argv = [f'{flag}={cli_value}']
    assert read(config(data)) == expect(json_value)
    assert read(config(data, argv)) == expect(cli_value)
    with patch.dict('os.environ', {env: str(env_value)}):
        assert read(config(data, argv)) == expect(env_value)


# ------------------------------------------------------------------ validation
INVALID = [
    ({'LOCK': {'DIR': ''}}, 'LOCK.DIR requires a nonempty path'),
    ({'LOCK': {'DIR': '/run/a\u0000b'}}, 'LOCK.DIR requires a nonempty path without NUL'),
    ({'LOCK': {'FILE': ''}}, 'LOCK.FILE must name a file'),
    ({'LOCK': {'FILE': '.'}}, 'LOCK.FILE must name a file'),
    ({'LOCK': {'FILE': '..'}}, 'LOCK.FILE must name a file'),
    ({'LOCK': {'FILE': 'sub/'}}, 'LOCK.FILE must name a file'),
    ({'LOCK': {'FILE': 'a\u0000b'}}, 'LOCK.FILE requires a path without NUL'),
    ({'LOCK': {'STATE_FILE': ''}}, 'LOCK.STATE_FILE must name a file'),
    ({'LOCK': {'STATE_FILE': 'x/..'}}, 'LOCK.STATE_FILE must name a file'),
    ({'LOCK': {'FILE': 'same', 'STATE_FILE': 'same'}}, 'must name different files'),
    ({'LOCK': {'FILE': 'process.state'}}, 'must name different files'),
    ({'LOCK': {'FILE': './process.state'}}, 'must name different files'),
    ({'LOCK': {'FILE': 'process.state.tmp'}}, "differ from the state writer's temporary file"),
    ({'LOCK': {'FILE': 'state.part', 'STATE_FILE': 'state', 'STATE_TMP_SUFFIX': '.part'}},
     "differ from the state writer's temporary file"),
    ({'LOCK': {'DIR': '/run/x/locks', 'FILE': '../locks'}}, 'not the directory itself'),
    ({'LOCK': {'DIR_PERMS': 0o500}}, 'LOCK.DIR_PERMS (0o500) must keep owner read/write/search'),
    ({'LOCK': {'DIR_PERMS': 0o1700}}, 'LOCK.DIR_PERMS must be a permission mode 0..511'),
    ({'LOCK': {'PERMS': '0o400'}}, "LOCK.PERMS '0o400' (0o400) must keep owner read/write"),
    ({'LOCK': {'PERMS': '-600'}}, "LOCK.PERMS '-600' must be a permission mode 0..511"),
    ({'LOCK': {'PERMS': '7777'}}, "LOCK.PERMS '7777' must be a permission mode 0..511"),
    ({'LOCK': {'PERMS': '1000'}}, "LOCK.PERMS '1000' must be a permission mode 0..511"),
    ({'LOCK': {'PERMS': 384}}, 'LOCK.PERMS: 384 (int); expected string'),
    ({'LOCK': {'FALLBACK_PERMS': 0o400}}, 'LOCK.FALLBACK_PERMS (0o400) must keep owner read/write'),
    ({'LOCK': {'FALLBACK_PERMS': 0o1600}}, 'LOCK.FALLBACK_PERMS must be a permission mode 0..511'),
    ({'ENV': {'LOCK_FD_KEY': ''}}, 'ENV.LOCK_FD_KEY requires a nonempty environment name'),
    ({'ENV': {'LOCK_PATH_KEY': 'A=B'}}, 'ENV.LOCK_PATH_KEY requires a nonempty environment name'),
    ({'ENV': {'LOCK_FD_KEY': 'X\u0000'}}, 'ENV.LOCK_FD_KEY requires a nonempty environment name'),
    ({'ENV': {'LOCK_FD_KEY': 'SAME', 'LOCK_PATH_KEY': 'SAME'}}, 'must name different environment variables'),
]


@pytest.mark.parametrize('data,message', INVALID)
def test_invalid_values_are_preflight_errors(data, message):
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert any(message in error for error in errors), errors


@pytest.mark.parametrize('data,message', INVALID[::3])
def test_invalid_values_stop_bootstrap_before_any_lock_or_startup_effect(tmp_path, data, message, capsys):
    with patch.object(bootstrap, 'prepare_lock_directory') as prepare, \
         patch.object(bootstrap, 'ProcessLockManager') as manager:
        code = invoke(tmp_path, dict(data, APP={'PRIMARY_DEVICES': ['Aid']}))
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err
    prepare.assert_not_called()
    manager.assert_not_called()


@pytest.mark.parametrize('origin', ['env', 'cli'])
def test_invalid_env_and_cli_values_are_preflight_errors(origin):
    if origin == 'env':
        with patch.dict('os.environ', {'ASHA_LOCK_FILE': 'process.state'}):
            errors = ConfigValidator.validate(config(), CONFIG_SCHEMA)
    else:
        errors = ConfigValidator.validate(config(argv=['--lock-perms=0o444']), CONFIG_SCHEMA)
    assert any(('must name different files' if origin == 'env' else 'must keep owner read/write') in e
               for e in errors), errors


def test_unparseable_perms_is_not_an_error_and_suffix_errors_are_reported_once():
    assert ConfigValidator.validate(config({'LOCK': {'PERMS': 'rw-------'}}), CONFIG_SCHEMA) == []
    errors = ConfigValidator.validate(config({'LOCK': {'STATE_TMP_SUFFIX': 'a/b'}}), CONFIG_SCHEMA)
    assert sum('LOCK.STATE_TMP_SUFFIX' in e for e in errors) == 1, errors


@pytest.mark.parametrize('field,bad', [
    ('perms', '0o400'), ('perms', '-600'), ('perms', None), ('perms', True), ('perms', 384.0),
    ('fallback_perms', 0o400), ('fallback_perms', None), ('fallback_perms', '384'), ('fallback_perms', True),
    ('env_lock_fd_key', ''), ('env_lock_fd_key', None), ('env_lock_path_key', 'A=B'),
    ('env_lock_path_key', FD_NAME)])
def test_invalid_direct_carrier_values_rejected_before_lock_resources(field, bad):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(module.threading, 'RLock') as mutex, patch.object(module.atexit, 'register') as register:
        with pytest.raises(ValueError):
            module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    mutex.assert_not_called()
    register.assert_not_called()


@pytest.mark.parametrize('lock_path,state_path,suffix', [
    ('/mock/same', '/mock/same', '.tmp'), ('/mock/./a', '/mock/a', '.tmp'),
    ('/mock/state.tmp', '/mock/state', '.tmp'), ('/mock/x.part', '/mock/x', '.part'),
    ('', '/mock/state', '.tmp'), ('/mock/dir/', '/mock/state', '.tmp'), ('/mock/lock', '/mock/..', '.tmp'),
    ('/mock/lo\0ck', '/mock/state', '.tmp'), (None, '/mock/state', '.tmp')])
def test_direct_paths_that_break_the_lock_are_rejected_before_resources(lock_path, state_path, suffix):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, state_tmp_suffix=suffix)
    with patch.object(module.threading, 'RLock') as mutex, patch.object(module.atexit, 'register') as register:
        with pytest.raises(ValueError):
            module.ProcessLockManager(lock_path, state_path, settings, Mock())
    mutex.assert_not_called()
    register.assert_not_called()


def test_accepted_edge_forms_are_documented_behavior():
    # Relative directory, absolute file name and nested names stay os.path.join semantics.
    relative = LockLocationSettings(lock_dir='locks', lock_file='/abs/x.lock', state_file='sub/x.state')
    assert (relative.directory, relative.lock_path, relative.state_path) == (
        'locks', '/abs/x.lock', 'locks/sub/x.state')
    assert LockLocationSettings(state_tmp_suffix='').state_tmp_suffix == '.tmp'
    captured = LockLocationSettings.capture(NS(lock_dir='/a', lock_file='b'))
    assert (captured.lock_path, captured.state_path) == ('/a/b', '/a/process.state')
    assert LockLocationSettings.capture(captured) is captured
    assert LockFileModeSettings(perms=0o640).mode == 0o640  # direct integer form


# ------------------------------------------------------------------ refresh contract
@pytest.mark.parametrize('key', KEYS)
def test_keys_are_session_restart_construction_contracts(key):
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), None)
    applier = Mock()
    handler.register_live_applier(key, applier)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, 'old', 'new') is False
    applier.assert_not_called()
    assert not any(isinstance(c.args[0], BackendRestartRequired) for c in bus.publish.call_args_list)


def test_no_duplicate_defaults_or_late_reads_remain_in_the_owners():
    source = (ROOT / 'app/wiring.py').read_text()
    assert 'os.getuid()' not in source
    for key in ('LOCK.DIR', 'LOCK.FILE', 'LOCK.STATE_FILE'):
        assert f'config.get("{key}"' not in source
    for section, name in (('LOCK', 'PERMS'), ('LOCK', 'FALLBACK_PERMS'), ('LOCK', 'DIR_PERMS'),
                          ('ENV', 'LOCK_FD_KEY'), ('ENV', 'LOCK_PATH_KEY')):
        assert f"DEFAULTS['{section}']['{name}']" not in source
    lock_source = (ROOT / 'core/lock.py').read_text()
    for stale in ('settings.perms', 'settings.fallback_perms', 'getattr(settings, "env_lock'):
        assert stale not in lock_source

