"""Sink binary location and automatic source/build policy: real lookup/build/start paths.

File-system checks, subprocess launches, build locks and process enumeration are
mocked. No repository is cloned, nothing is built or executed, and no Bluetooth,
D-Bus, audio or radio operation occurs.
"""
import copy
import os
import re
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch
import pytest
from asha_manager.process import asha
from asha_manager.app import wiring as bootstrap
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import AshaSinkSourceSettings, BuildCommandSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.events import BackendRestartRequired, ConfigChanged
from test_configuration_rewiring import config, bootstrap_settings, force_fields
from test_no_device_startup import invoke

HOME = '/home/tester'
SOURCE = {
    'ASHA': {'AUTO_BUILD': True, 'AUTO_SETCAP': True, 'SETCAP_CMD': ['cap-tool'],
             # Skip startup observation waits in the start() test.
             'STARTUP_READY_MARKER': '', 'STARTUP_DELAY': 0},
    'APP': {'CLONE_DIR': '~/src/sink', 'REPO_URL': 'https://example.invalid/sink.git',
            'EXPECTED_COMMIT': 'abc123', 'VERIFY_COMMIT': True},
    'ASHA_BUILD': {'BUILD_SUBDIR': 'out', 'EXECUTABLE_NAME': 'sink-bin',
                   'BUILD_LOCK_FILE': 'custom.lock', 'BUILD_LOCK_PERMS': 0o640,
                   'GIT_CMD': ['clone-tool'], 'GIT_REV_PARSE_CMD': ['revision-tool'],
                   'CMAKE_CMD': ['configure-tool'], 'MAKE_CMD': ['build-tool']}}
CLONE = HOME + '/src/sink'
BUILD = CLONE + '/out'
EXE = BUILD + '/sink-bin'
LOCK = BUILD + '/custom.lock'
KEY = {name: key for name, (key, _hint) in AshaSinkSourceSettings.CONFIG_KEYS.items()}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {'HOME': HOME}, clear=True):
        yield


def source(**sections):
    data = copy.deepcopy(SOURCE)
    for section, values in sections.items():
        data.setdefault(section, {}).update(values)
    return data


def owner_for(data, argv=()):
    cfg = config(data, list(argv))
    settings = bootstrap_settings('process_settings', cfg)
    return cfg, settings, asha.AshaProcessManager(settings, Mock())


def mutate_everything(cfg, settings):
    """Carrier, source and HOME changes after construction must stay invisible."""
    for name, value in (('auto_build', False), ('clone_dir', '/mutated'),
                        ('build_subdir', 'mutated'), ('executable_name', 'mutated'),
                        ('repo_url', 'https://mutated.invalid'), ('expected_commit', 'mutated'),
                        ('verify_commit', False), ('build_lock_file', 'mutated.lock'),
                        ('build_lock_perms', 0o777), ('source_dir', '/mutated-source'),
                        ('source_commit_file', 'mutated.txt'), ('internal_dir', '/mutated-internal')):
        force_fields(settings, **{name: value})
    data = cfg._loader._file_data
    data['ASHA']['AUTO_BUILD'] = False
    data['APP'].update(CLONE_DIR='/source-mutated', EXPECTED_COMMIT='source-mutated')
    data['ASHA_BUILD'].update(EXECUTABLE_NAME='source-mutated', BUILD_SUBDIR='source-mutated')
    os.environ['HOME'] = '/elsewhere'


@pytest.fixture
def io():
    with ExitStack() as stack:
        yield NS(
            run=stack.enter_context(patch.object(asha.subprocess, 'run',
                                                 return_value=NS(stdout='abc123\n', returncode=0))),
            isfile=stack.enter_context(patch.object(asha.os.path, 'isfile', return_value=False)),
            isdir=stack.enter_context(patch.object(asha.os.path, 'isdir', return_value=False)),
            makedirs=stack.enter_context(patch.object(asha.os, 'makedirs')),
            open=stack.enter_context(patch.object(asha.os, 'open', return_value=42)),
            close=stack.enter_context(patch.object(asha.os, 'close')),
            flock=stack.enter_context(patch.object(asha.fcntl, 'flock')))


def tools(run):
    return [c.args[0][0] for c in run.call_args_list]


# ---------------------------------------------------------------- binary lookup
def test_target_lookup_uses_captured_nondefault_location_despite_later_changes():
    cfg, settings, owner = owner_for(source(ASHA={'AUTO_BUILD': False}))
    profile = owner._source_settings
    assert (profile.clone_path, profile.build_dir, profile.executable_path,
            profile.build_lock_path) == (CLONE, BUILD, EXE, LOCK)
    mutate_everything(cfg, settings)
    with patch.object(asha.os.path, 'isfile', return_value=True) as isfile, \
         patch.object(asha.os.path, 'realpath', side_effect=lambda p: '/resolved' + p) as realpath, \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        assert owner._get_target_path() == '/resolved' + EXE
        assert owner._get_target_path() == '/resolved' + EXE  # cached for the manager's lifetime
    isfile.assert_called_once_with(EXE)
    realpath.assert_called_once_with(EXE)
    assert owner._source_settings is profile


def test_missing_binary_is_looked_up_again_at_each_operation():
    _, _, owner = owner_for(source(ASHA={'AUTO_BUILD': False}))
    with patch.object(asha.os.path, 'isfile', side_effect=[False, True]) as isfile, \
         patch.object(asha.os.path, 'realpath', side_effect=lambda p: p):
        assert owner._get_target_path() is None
        assert owner._get_target_path() == EXE
    assert [c.args for c in isfile.call_args_list] == [(EXE,), (EXE,)]


def test_is_running_matches_processes_by_the_resolved_nondefault_binary():
    _, _, owner = owner_for(source(ASHA={'AUTO_BUILD': False}))
    procs = [NS(info={'exe': '/usr/bin/other'}), NS(info={'exe': EXE})]
    with patch.object(asha.os.path, 'isfile', return_value=True), \
         patch.object(asha.os.path, 'realpath', side_effect=lambda p: p), \
         patch.object(asha.os.path, 'samefile', side_effect=lambda a, b: a == b) as samefile, \
         patch.object(asha.psutil, 'process_iter', side_effect=lambda attrs: iter(procs)):
        assert owner.is_running() is True
    assert [c.args for c in samefile.call_args_list] == [('/usr/bin/other', EXE), (EXE, EXE)]


def test_home_expansion_happens_once_at_capture():
    profile = AshaSinkSourceSettings(clone_dir='~/src')
    os.environ['HOME'] = '/elsewhere'
    assert profile.clone_path == HOME + '/src'
    assert AshaSinkSourceSettings(clone_dir='~/src').clone_path == '/elsewhere/src'


def test_historical_join_semantics_are_preserved_without_invented_constraints():
    # Empty BUILD_SUBDIR is the checkout itself; a relative CLONE_DIR stays
    # relative to the working directory; a leading '-' is not special.
    p = AshaSinkSourceSettings(clone_dir='rel/src', build_subdir='', executable_name='-sink')
    assert (p.clone_path, p.build_dir, p.executable_path) == ('rel/src', 'rel/src/', 'rel/src/-sink')
    # An absolute later component replaces the earlier ones (os.path.join).
    p = AshaSinkSourceSettings(clone_dir='~/src', build_subdir='/opt/build',
                               executable_name='/usr/local/bin/sink')
    assert (p.clone_path, p.build_dir, p.executable_path) == (HOME + '/src', '/opt/build',
                                                              '/usr/local/bin/sink')
    assert AshaSinkSourceSettings(build_lock_file='/run/lock/b.lock').build_lock_path == '/run/lock/b.lock'
    assert AshaSinkSourceSettings(repo_url='').repo_url == ''
    assert AshaSinkSourceSettings(clone_dir='').executable_path == 'build/asha_pipewire_sink'
    assert [AshaSinkSourceSettings(build_lock_perms=v).build_lock_perms for v in (0, 0o777)] == [0, 0o777]


# ---------------------------------------------------------------- automatic build
def test_auto_build_uses_every_captured_nondefault_value_despite_later_changes(io):
    cfg, settings, owner = owner_for(source())
    mutate_everything(cfg, settings)
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        assert owner._auto_build() is True
    assert [c.args[0] for c in io.run.call_args_list] == [
        ['clone-tool', 'https://example.invalid/sink.git', CLONE], ['revision-tool'],
        ['configure-tool', *DEFAULTS['ASHA']['CMAKE_ARGS']], ['build-tool', *DEFAULTS['ASHA']['MAKE_ARGS']],
        ['cap-tool', EXE]]
    assert io.run.call_args_list[1].kwargs['cwd'] == CLONE
    assert [c.kwargs['cwd'] for c in io.run.call_args_list[2:4]] == [BUILD, BUILD]
    # The external source (the default) is the historical flow: no vendored
    # seed lookup and no manifest read, only the executable and clone checks.
    assert [c.args for c in io.isfile.call_args_list] == [(EXE,), (EXE,)]
    io.isdir.assert_called_once_with(CLONE)
    io.makedirs.assert_called_once_with(BUILD, exist_ok=True)
    io.open.assert_called_once_with(LOCK, os.O_CREAT | os.O_RDWR, 0o640)
    io.close.assert_called_once_with(42)


def test_verify_commit_false_builds_a_pinned_source_without_the_revision_command(io):
    _, _, owner = owner_for(source(APP={'VERIFY_COMMIT': False}))
    assert owner._auto_build() is True
    assert tools(io.run) == ['clone-tool', 'configure-tool', 'build-tool', 'cap-tool']


@pytest.mark.parametrize('stdout,built', [('abc123\n', True), ('  abc123 \n', True),
                                          ('abc1234\n', False), ('ABC123\n', False),
                                          ('abc12\n', False)])
def test_commit_comparison_is_exact_against_stripped_revision_output(io, stdout, built):
    _, _, owner = owner_for(source())
    io.run.return_value = NS(stdout=stdout, returncode=0)
    assert owner._auto_build() is built
    if not built:
        assert tools(io.run) == ['clone-tool', 'revision-tool']
        io.makedirs.assert_not_called(); io.open.assert_not_called()
        owner.logger.error.assert_called_once()
        assert owner.logger.error.call_args.args[1:] == ('abc123', stdout.strip())


def test_existing_checkout_is_verified_but_never_recloned(io):
    io.isdir.return_value = True
    _, _, owner = owner_for(source())
    assert owner._auto_build() is True
    assert tools(io.run) == ['revision-tool', 'configure-tool', 'build-tool', 'cap-tool']


def test_existing_binary_is_used_as_is_without_verification_or_build(io):
    io.isfile.return_value = True
    _, _, owner = owner_for(source())
    assert owner._auto_build() is True
    io.run.assert_not_called(); io.isdir.assert_not_called()
    io.open.assert_not_called(); io.makedirs.assert_not_called()
    io.isfile.assert_called_once_with(EXE)


def test_auto_build_off_performs_no_source_action_even_when_the_binary_is_missing(io):
    _, _, owner = owner_for(source(ASHA={'AUTO_BUILD': False}))
    assert owner._auto_build() is True
    io.run.assert_not_called(); io.isfile.assert_not_called()
    io.isdir.assert_not_called(); io.open.assert_not_called()


def test_start_builds_then_launches_the_resolved_nondefault_binary(io):
    # is_running lookup, pre-build check, locked re-check: missing; lookup after build: present.
    io.isfile.side_effect = [False, False, False, True]
    _, _, owner = owner_for(source())
    proc = Mock(pid=42)
    proc.stdout.fileno.return_value = 17
    proc.poll.return_value = None
    with patch.object(asha.os.path, 'realpath', side_effect=lambda p: '/resolved' + p), \
         patch.object(asha.subprocess, 'Popen', return_value=proc) as popen, \
         patch.object(asha.pty, 'openpty', return_value=(30, 31)), \
         patch.object(asha.fcntl, 'fcntl', return_value=0), \
         patch.object(asha.time, 'sleep'), \
         patch.object(asha.psutil, 'process_iter') as scan:
        assert owner.start() == (42, proc, 30, True)
    scan.assert_not_called()  # no binary yet, so nothing can be matched or swept
    assert tools(io.run) == ['clone-tool', 'revision-tool', 'configure-tool', 'build-tool', 'cap-tool']
    assert '/resolved' + EXE in popen.call_args.args[0]


def test_start_with_auto_build_off_and_missing_binary_launches_nothing():
    _, _, owner = owner_for(source(ASHA={'AUTO_BUILD': False}))
    with patch.object(asha.os.path, 'isfile', return_value=False) as isfile, \
         patch.object(asha.psutil, 'process_iter') as scan, \
         patch.object(asha.subprocess, 'Popen') as popen, \
         patch.object(asha.pty, 'openpty') as openpty, \
         patch.object(asha.subprocess, 'run') as run:
        assert owner.start() is None
    popen.assert_not_called(); openpty.assert_not_called(); run.assert_not_called(); scan.assert_not_called()
    assert [c.args for c in isfile.call_args_list] == [(EXE,), (EXE,)]


# ---------------------------------------------------------------- security gate / validation
@pytest.mark.parametrize('verify', [True, False])
def test_auto_build_without_pin_is_refused_before_manager_resources(verify):
    settings = bootstrap_settings('process_settings', config(
        source(APP={'EXPECTED_COMMIT': '', 'VERIFY_COMMIT': verify})))
    with patch.object(asha.threading, 'Lock') as lock, \
         pytest.raises(ValueError, match=r'^ASHA\.AUTO_BUILD requires APP\.EXPECTED_COMMIT'):
        asha.AshaProcessManager(settings, Mock())
    lock.assert_not_called()


@pytest.mark.parametrize('pin,auto,verify,accepted', [
    (' abc123\n', True, True, False), (' abc123\n', True, False, True),
    (' abc123\n', False, True, True), (' abc123\n', False, False, True),
    # The historical gate is truthiness only; whitespace is refused only where compared.
    ('   ', True, False, True), ('   ', True, True, False)])
def test_surrounding_whitespace_pin_is_refused_only_where_it_is_compared(pin, auto, verify, accepted):
    kwargs = dict(auto_build=auto, verify_commit=verify, expected_commit=pin)
    if accepted:
        assert AshaSinkSourceSettings(**kwargs).expected_commit == pin
    else:
        with pytest.raises(ValueError, match='leading or trailing whitespace'):
            AshaSinkSourceSettings(**kwargs)


@pytest.mark.parametrize('name', ['', '.', '..', 'locks/'])
def test_unusable_lock_file_name_is_refused_only_with_auto_build(name):
    assert AshaSinkSourceSettings(build_lock_file=name).build_lock_file == name
    with pytest.raises(ValueError, match=r'ASHA_BUILD\.BUILD_LOCK_FILE must name a file'):
        AshaSinkSourceSettings(auto_build=True, expected_commit='abc123', build_lock_file=name)


@pytest.mark.parametrize('name', ['', '.', '..', 'manifests/'])
def test_unusable_source_commit_file_name_is_refused_only_for_an_internal_auto_build(name):
    # Never used (so never refused) unless the internal source is auto-built.
    assert AshaSinkSourceSettings(source_commit_file=name).source_commit_file == name
    assert AshaSinkSourceSettings(auto_build=True, expected_commit='abc123',
                                  source_commit_file=name).source_commit_file == name
    assert AshaSinkSourceSettings(sink_source='internal', source_commit_file=name).source_commit_file == name
    with pytest.raises(ValueError, match=r'ASHA_BUILD\.SOURCE_COMMIT_FILE must name a file'):
        AshaSinkSourceSettings(sink_source='internal', auto_build=True, source_commit_file=name)


@pytest.mark.parametrize('field,bad', [
    ('auto_build', None), ('auto_build', 1), ('auto_build', 'true'),
    ('verify_commit', None), ('verify_commit', 0), ('verify_commit', 'false'),
    ('clone_dir', None), ('clone_dir', 5), ('clone_dir', 'a\0b'),
    ('build_subdir', None), ('build_subdir', 'a\0b'),
    ('executable_name', ''), ('executable_name', 'bin/'), ('executable_name', '.'),
    ('executable_name', '..'), ('executable_name', 'x/..'), ('executable_name', None),
    ('executable_name', 'a\0b'),
    ('repo_url', None), ('repo_url', 'https://x\0y'),
    ('expected_commit', None), ('expected_commit', 'abc\0'),
    ('build_lock_file', None), ('build_lock_file', 'a\0b'),
    ('source_dir', None), ('source_dir', 5), ('source_dir', 'a\0b'),
    ('source_commit_file', None), ('source_commit_file', 'a\0b'),
    ('internal_dir', None), ('internal_dir', 5), ('internal_dir', 'a\0b'),
    ('sink_source', None), ('sink_source', 5), ('sink_source', 'bundled'),
    ('build_lock_perms', -1), ('build_lock_perms', 0o1000), ('build_lock_perms', True),
    ('build_lock_perms', '384'), ('build_lock_perms', 384.0), ('build_lock_perms', None)])
def test_invalid_direct_values_rejected_before_manager_resources(field, bad):
    settings = bootstrap_settings('process_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(asha.threading, 'Lock') as lock, \
         pytest.raises(ValueError, match=re.escape(KEY[field])):
        asha.AshaProcessManager(settings, Mock())
    lock.assert_not_called()


@pytest.mark.parametrize('section,key,bad', [
    ('ASHA', 'AUTO_BUILD', 'maybe'), ('APP', 'VERIFY_COMMIT', 'maybe'),
    ('ASHA_BUILD', 'BUILD_LOCK_PERMS', '0o600'), ('ASHA_BUILD', 'BUILD_LOCK_PERMS', -1),
    ('ASHA_BUILD', 'BUILD_LOCK_PERMS', 512), ('ASHA_BUILD', 'EXECUTABLE_NAME', ''),
    ('ASHA_BUILD', 'EXECUTABLE_NAME', 'bin/'), ('APP', 'CLONE_DIR', 5),
    ('APP', 'EXPECTED_COMMIT', 'abc\0'), ('APP', 'REPO_URL', 'https://x\0y'),
    ('ASHA_BUILD', 'BUILD_SUBDIR', 'a\0b'), ('ASHA_BUILD', 'BUILD_LOCK_FILE', 'a\0b'),
    ('ASHA_BUILD', 'SOURCE_DIR', 5), ('ASHA_BUILD', 'SOURCE_DIR', 'a\0b'),
    ('ASHA_BUILD', 'SOURCE_COMMIT_FILE', 'a\0b'), ('ASHA_BUILD', 'INTERNAL_DIR', 5),
    ('ASHA_BUILD', 'INTERNAL_DIR', 'a\0b'), ('ASHA', 'SINK_SOURCE', 'bundled'), ('ASHA', 'SINK_SOURCE', 5)])
def test_invalid_source_values_fail_preflight_and_bootstrap_carrier(section, key, bad):
    cfg = config({section: {key: bad}})
    assert any(f'{section}.{key}' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    # Failed conversions reach the profile as None instead of a DEFAULTS value.
    with pytest.raises(ValueError, match=re.escape(f'{section}.{key}')):
        AshaSinkSourceSettings.capture(bootstrap_settings('process_settings', cfg))


def test_preflight_requires_a_pin_for_auto_build_and_accepts_disabled_empty_fields():
    errors = ConfigValidator.validate(config({'ASHA': {'AUTO_BUILD': True}}), CONFIG_SCHEMA)
    profile_errors = [e for e in errors if e.startswith('ASHA sink source/build policy:')]
    assert len(profile_errors) == 1 and 'ASHA.AUTO_BUILD requires APP.EXPECTED_COMMIT' in profile_errors[0]
    relaxed = config({'ASHA': {'AUTO_BUILD': False},
                      'APP': {'REPO_URL': '', 'EXPECTED_COMMIT': '', 'CLONE_DIR': ''},
                      'ASHA_BUILD': {'BUILD_SUBDIR': '', 'BUILD_LOCK_FILE': '',
                                     'SOURCE_DIR': '', 'SOURCE_COMMIT_FILE': ''}})
    assert not [e for e in ConfigValidator.validate(relaxed, CONFIG_SCHEMA)
                if e.startswith('ASHA sink source/build policy:')]
    pinned = config({'ASHA': {'AUTO_BUILD': True}, 'APP': {'EXPECTED_COMMIT': 'abc123'}})
    assert not [e for e in ConfigValidator.validate(pinned, CONFIG_SCHEMA)
                if e.startswith('ASHA sink source/build policy:')]


@pytest.mark.parametrize('data,key', [
    ({'ASHA': {'AUTO_BUILD': True}}, 'ASHA.AUTO_BUILD requires APP.EXPECTED_COMMIT'),
    ({'ASHA_BUILD': {'EXECUTABLE_NAME': ''}}, 'ASHA_BUILD.EXECUTABLE_NAME'),
    ({'ASHA_BUILD': {'BUILD_LOCK_PERMS': 512}}, 'ASHA_BUILD.BUILD_LOCK_PERMS'),
    ({'APP': {'VERIFY_COMMIT': 'maybe'}}, 'APP.VERIFY_COMMIT')])
def test_entry_point_rejects_before_lock_process_or_bluetooth_effects(tmp_path, capsys, data, key):
    merged = {**data, 'APP': {**data.get('APP', {}), 'PRIMARY_DEVICES': ['Aid']}}
    with patch.object(bootstrap, 'ProcessLockManager') as locks, \
         patch.object(bootstrap, 'AshaProcessManager') as managers:
        assert invoke(tmp_path, merged) != 0
    locks.assert_not_called(); managers.assert_not_called()
    assert key in capsys.readouterr().err


def test_registered_defaults_unchanged():
    assert tuple(DEFAULTS[k.split('.')[0]][k.split('.')[1]] for k in KEY.values()) == (
        False, '~/asha_pipewire_sink', 'build', 'asha_pipewire_sink',
        'https://github.com/thewierdnut/asha_pipewire_sink.git', '', True, 'build.lock', 0o600,
        'native/asha_pipewire_sink', 'VENDORED_COMMIT', 'external',
        '~/.local/share/asha_manager/asha_pipewire_sink')
    profile = AshaSinkSourceSettings.from_config(config())
    assert profile == AshaSinkSourceSettings() == AshaSinkSourceSettings.capture(NS())
    assert profile.executable_path == HOME + '/asha_pipewire_sink/build/asha_pipewire_sink'
    assert profile.build_lock_path == HOME + '/asha_pipewire_sink/build/build.lock'
    assert profile.source_path == AshaSinkSourceSettings().source_path
    assert profile.source_commit_path == os.path.join(profile.source_path, 'VENDORED_COMMIT')
    assert AshaSinkSourceSettings.capture(profile) is profile


# ---------------------------------------------------------------- build-command bootstrap carriers
@pytest.mark.parametrize('key,field', [
    ('ASHA_BUILD.CLONE_TIMEOUT', 'clone_timeout'), ('ASHA_BUILD.REVISION_TIMEOUT', 'revision_timeout'),
    ('ASHA_BUILD.CONFIGURE_TIMEOUT', 'configure_timeout'), ('ASHA_BUILD.BUILD_TIMEOUT', 'build_timeout'),
    ('ASHA_BUILD.LOCK_TIMEOUT', 'lock_timeout'), ('ASHA_BUILD.LOCK_POLL_INTERVAL', 'lock_poll_interval'),
    ('ASHA.CMAKE_ARGS', 'cmake_args'), ('ASHA.MAKE_ARGS', 'make_args')])
def test_failed_build_budget_or_argument_conversion_is_rejected_not_defaulted(key, field):
    section, option = key.split('.')
    cfg = config({section: {option: '[broken' if field.endswith('_args') else 'bad'}})
    assert any(key in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    settings = bootstrap_settings('process_settings', cfg)
    assert getattr(settings, field) is None
    with pytest.raises(ValueError):
        BuildCommandSettings.from_process_settings(settings)


@pytest.mark.parametrize('option', ['GIT_CMD', 'GIT_REV_PARSE_CMD', 'CMAKE_CMD', 'MAKE_CMD'])
def test_failed_command_conversion_keeps_the_historical_none_sentinel_after_preflight(option):
    cfg = config({'ASHA_BUILD': {option: '[broken'}})
    # Production never reaches the carrier: preflight refuses the value first.
    assert any('ASHA_BUILD.' + option in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    settings = bootstrap_settings('process_settings', cfg)
    assert getattr(settings, option.lower()) is None
    assert getattr(BuildCommandSettings.from_process_settings(settings), option.lower()) == \
        tuple(DEFAULTS['ASHA_BUILD'][option])


# ---------------------------------------------------------------- precedence / refresh
def cli(flag, value):
    if isinstance(value, bool):
        return flag if value else '--no-' + flag[2:]
    return f'{flag}={value}'


CASES = [
    ('auto_build', '--asha-auto-build', (True, False, True, False)),
    ('auto_build', '--auto-build', (True, False, True, False)),
    ('verify_commit', '--app-verify-commit', (False, True, False, True)),
    ('verify_commit', '--verify-commit', (False, True, False, True)),
    ('clone_dir', '--app-clone-dir', ('/json/src', '/cli/src', '/env/src', '/overlay/src')),
    ('repo_url', '--app-repo-url', ('https://json.invalid', 'https://cli.invalid',
                                    'https://env.invalid', 'https://overlay.invalid')),
    ('expected_commit', '--app-expected-commit', ('json1', 'cli2', 'env3', 'overlay4')),
    ('build_subdir', '--asha-build-build-subdir', ('json-out', 'cli-out', 'env-out', 'overlay-out')),
    ('executable_name', '--asha-build-executable-name', ('json-sink', 'cli-sink', 'env-sink', 'overlay-sink')),
    ('build_lock_file', '--asha-build-build-lock-file', ('json.lock', 'cli.lock', 'env.lock', 'overlay.lock')),
    ('build_lock_perms', '--asha-build-build-lock-perms', (0o640, 0o620, 0o644, 0o700)),
    ('source_dir', '--asha-build-source-dir', ('json-src', 'cli-src', 'env-src', 'overlay-src')),
    ('source_commit_file', '--asha-build-source-commit-file', ('json.txt', 'cli.txt', 'env.txt', 'overlay.txt')),
    ('internal_dir', '--asha-build-internal-dir', ('json-int', 'cli-int', 'env-int', 'overlay-int'))]


@pytest.mark.parametrize('name,flag,tiers', CASES)
def test_precedence_overlay_immutable_and_classification(name, flag, tiers):
    json_value, cli_value, env_value, overlay_value = tiers
    key = KEY[name]
    section, option = key.split('.')
    data = {'APP': {'EXPECTED_COMMIT': 'abc123'}}  # keeps AUTO_BUILD=True valid
    data.setdefault(section, {})[option] = json_value
    cfg = config(data, [cli(flag, cli_value)])
    env = str(env_value).lower() if isinstance(env_value, bool) else str(env_value)
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): env}):
        old = AshaSinkSourceSettings.from_config(cfg)
    assert getattr(old, name) == env_value
    assert getattr(AshaSinkSourceSettings.from_config(cfg), name) == cli_value
    assert getattr(AshaSinkSourceSettings.from_config(config(data)), name) == json_value
    overlay = SessionConfig(cfg)
    overlay.set(key, overlay_value)
    assert getattr(AshaSinkSourceSettings.from_config(overlay), name) == overlay_value
    assert getattr(old, name) == env_value
    with pytest.raises(FrozenInstanceError):
        setattr(old, name, overlay_value)
    assert ConfigChangeHandler(Mock(), Mock(), Mock()).classify(key) == 'session_restart'


@pytest.mark.parametrize('key,old,new', [
    ('ASHA.AUTO_BUILD', False, True), ('APP.CLONE_DIR', '~/asha_pipewire_sink', '/opt/sink'),
    ('APP.REPO_URL', DEFAULTS['APP']['REPO_URL'], 'https://mirror.invalid/sink.git'),
    ('APP.EXPECTED_COMMIT', '', 'abc123'), ('APP.VERIFY_COMMIT', True, False),
    ('ASHA_BUILD.BUILD_SUBDIR', 'build', 'out'), ('ASHA_BUILD.EXECUTABLE_NAME', 'asha_pipewire_sink', 'sink'),
    ('ASHA_BUILD.BUILD_LOCK_FILE', 'build.lock', 'other.lock'), ('ASHA_BUILD.BUILD_LOCK_PERMS', 0o600, 0o640),
    ('ASHA_BUILD.SOURCE_DIR', 'native/asha_pipewire_sink', '/opt/sink-src'),
    ('ASHA_BUILD.SOURCE_COMMIT_FILE', 'VENDORED_COMMIT', 'other.txt'),
    ('ASHA_BUILD.INTERNAL_DIR', '~/.local/share/asha_manager/asha_pipewire_sink', '/opt/internal-sink')])
def test_change_requires_session_restart_and_requests_no_backend_restart(key, old, new):
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), Mock())
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, old, new, source='test') is False
    events = [c.args[0] for c in bus.publish.call_args_list]
    assert not any(isinstance(e, BackendRestartRequired) for e in events)
    assert [(e.applied_live, e.restart_backend) for e in events if isinstance(e, ConfigChanged)] == [(False, False)]

