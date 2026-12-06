"""Bundled (internal) sink source and the ASHA.SINK_SOURCE selection.

ASHA.SINK_SOURCE='external' (the default) is the outside repository: the clone
flow of APP.CLONE_DIR / APP.REPO_URL, unchanged. 'internal' copies the sink
bundled with this application into ASHA_BUILD.INTERNAL_DIR and builds it there,
never touching the network. Real temporary directories, real copy/rename/manifest
reads; subprocess launches, the executable lookup and the build lock are mocked.
No repository is cloned, nothing is compiled or executed, and no network,
Bluetooth, D-Bus or audio operation occurs.
"""
import json
import os
from pathlib import Path
from unittest.mock import Mock, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.catalog import configuration_options
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import AshaSinkSourceSettings
from asha_manager.process import asha
from test_configuration_rewiring import config, bootstrap_settings

PROJECT_ROOT = Path(__file__).resolve().parents[2]
VENDORED = PROJECT_ROOT / 'native' / 'asha_pipewire_sink'
MANIFEST = 'VENDORED_COMMIT'
PIN = (VENDORED / MANIFEST).read_text(encoding='utf-8').strip()

HOME = '/home/tester'


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {'HOME': HOME}, clear=True):
        yield


def build_owner(clone_dir, source_dir=None, internal=True, **overrides):
    """A real AshaProcessManager whose captured profile points at real paths.

    ``internal`` (the default here, because most tests exercise the seeding
    flow) selects ASHA.SINK_SOURCE='internal' with INTERNAL_DIR=clone_dir;
    internal=False is the external clone flow with CLONE_DIR=clone_dir.
    AUTO_BUILD is on, as seeding and cloning both need it."""
    app = {} if internal else {'CLONE_DIR': str(clone_dir)}
    asha_build = {'INTERNAL_DIR': str(clone_dir)} if internal else {}
    if source_dir is not None:
        asha_build['SOURCE_DIR'] = str(source_dir)
    for key, value in overrides.items():
        (app if key in ('EXPECTED_COMMIT', 'VERIFY_COMMIT') else asha_build)[key] = value
    data = {'ASHA': {'AUTO_SETCAP': False, 'AUTO_BUILD': True,
                     'SINK_SOURCE': 'internal' if internal else 'external'},
            'APP': app, 'ASHA_BUILD': asha_build}
    if not internal:
        data['APP'].setdefault('EXPECTED_COMMIT', PIN)
    settings = bootstrap_settings('process_settings', config(data))
    return asha.AshaProcessManager(settings, Mock())


def fake_source(tmp_path, commit=PIN, manifest=True):
    """A minimal identifiable seed source."""
    src = tmp_path / 'src'
    src.mkdir()
    (src / 'CMakeLists.txt').write_text('project(fake)\n', encoding='utf-8')
    (src / 'asha.cxx').write_text('int main() { return 0; }\n', encoding='utf-8')
    if manifest:
        (src / MANIFEST).write_text(commit + '\n', encoding='utf-8')
    return src


def build_tools(owner, run):
    """Recorded subprocess tool invocations (first argv element per call)."""
    del owner
    return [c.args[0][0] for c in run.call_args_list]


def error_text(owner):
    """The last error record rendered to its final message text."""
    call = owner.logger.error.call_args
    try:
        return call.args[0] % call.args[1:]
    except (TypeError, ValueError):
        return repr(call)


@pytest.fixture
def build_env():
    """Mocked build subprocesses and lock; the filesystem stays fully real
    (the executable lookup, the manifest check and the lock file included)."""
    with patch.object(asha.subprocess, 'run') as run, \
         patch.object(asha.fcntl, 'flock'):
        yield Mock(run=run)


# ---------------------------------------------------------------- shipped tree
def test_vendored_tree_ships_the_pinned_sink_source():
    assert VENDORED.is_dir()
    for relative in ('CMakeLists.txt', 'pipewire_sink.cxx', 'asha/Asha.cxx', 'asha/Bluetooth.cxx',
                     'pw/Stream.cxx', 'pw/Stream.hh', 'g722/g722_encode.c',
                     'python/asha_forwarding_control.py', MANIFEST):
        assert (VENDORED / relative).is_file(), relative
    # No build artifacts or git metadata are vendored.
    for absent in ('.git', 'build', 'build-warn'):
        assert not (VENDORED / absent).exists(), absent
    # The vendored gate client matches the manager's own copy in spirit: the
    # vendored tree carries the forwarding-gate implementation.
    client = (VENDORED / 'python' / 'asha_forwarding_control.py').read_text(encoding='utf-8')
    assert 'HOLD' in client and 'RESTART' in client


def test_default_is_the_external_clone_and_never_builds_on_its_own():
    # The outside repository (cloned through APP.REPO_URL) is the default; the
    # bundled copy is strictly opt-in, and nothing compiles unless asked to.
    assert DEFAULTS['ASHA']['SINK_SOURCE'] == 'external'
    assert DEFAULTS['ASHA']['AUTO_BUILD'] is False
    assert DEFAULTS['APP']['EXPECTED_COMMIT'] == ''
    assert DEFAULTS['ASHA_BUILD']['SOURCE_DIR'] == 'native/asha_pipewire_sink'
    assert DEFAULTS['ASHA_BUILD']['SOURCE_COMMIT_FILE'] == MANIFEST
    profile = AshaSinkSourceSettings()
    assert profile.sink_source == 'external' and profile.internal is False
    assert profile.clone_path == os.path.join(HOME, 'asha_pipewire_sink')
    assert profile.executable_path == os.path.join(HOME, 'asha_pipewire_sink', 'build', 'asha_pipewire_sink')
    assert profile.source_path == str(VENDORED)            # resolved, but unused when external
    assert profile.source_commit_path == str(VENDORED / MANIFEST)


def test_internal_source_uses_its_own_tree_and_needs_no_pin():
    profile = AshaSinkSourceSettings(sink_source='internal', auto_build=True)
    assert profile.internal is True
    assert profile.clone_path == os.path.join(HOME, '.local', 'share', 'asha_manager', 'asha_pipewire_sink')
    assert profile.executable_path.endswith('/asha_pipewire_sink/build/asha_pipewire_sink')
    assert profile.expected_commit == ''                   # auto-build allowed without a pin
    # The external tree is a different directory: switching never overwrites it.
    assert profile.clone_path != AshaSinkSourceSettings().clone_path


def test_external_auto_build_still_requires_a_pin_but_internal_does_not():
    with pytest.raises(ValueError, match='EXPECTED_COMMIT'):
        AshaSinkSourceSettings(auto_build=True)
    AshaSinkSourceSettings(auto_build=True, expected_commit=PIN)
    AshaSinkSourceSettings(sink_source='internal', auto_build=True)


def test_invalid_sink_source_is_rejected_not_ignored():
    with pytest.raises(ValueError, match='external.*internal'):
        AshaSinkSourceSettings(sink_source='bundled')
    with pytest.raises(ValueError, match='SOURCE_DIR'):
        AshaSinkSourceSettings(sink_source='internal', source_dir='')
    with pytest.raises(ValueError, match='INTERNAL_DIR'):
        AshaSinkSourceSettings(sink_source='internal', internal_dir='')
    with pytest.raises(ValueError, match='SOURCE_COMMIT_FILE'):
        AshaSinkSourceSettings(sink_source='internal', auto_build=True, source_commit_file='')


# ---------------------------------------------------------------- seeding
def test_seeding_materializes_the_internal_dir_from_the_bundled_source(tmp_path, build_env):
    clone = tmp_path / 'sink'
    owner = build_owner(clone)
    assert owner._auto_build() is True
    # No git, no revision command: the seed identity is checked from the manifest.
    assert build_tools(owner, build_env.run) == ['cmake', 'make']
    assert (clone / 'CMakeLists.txt').is_file()
    assert (clone / MANIFEST).is_file()
    assert (clone / 'asha' / 'Asha.cxx').is_file()
    # No staging directory is left behind.
    assert [p.name for p in tmp_path.iterdir()] == ['sink']
    owner.logger.info.assert_any_call(
        '[SINK-PROCESS] seeded the internal ASHA source from the bundled copy %s (commit %s) into %s',
        str(VENDORED), PIN, str(clone))


def test_existing_binary_skips_seeding_entirely(tmp_path, build_env):
    clone = tmp_path / 'sink'
    exe = clone / 'build' / 'asha_pipewire_sink'
    exe.parent.mkdir(parents=True)
    exe.write_text('#!/bin/false\n', encoding='utf-8')
    owner = build_owner(clone)
    assert owner._auto_build() is True
    build_env.run.assert_not_called()
    assert [p.name for p in tmp_path.iterdir()] == ['sink']  # nothing was copied or cloned


def test_existing_internal_dir_is_never_reseeded(tmp_path, build_env):
    clone = tmp_path / 'sink'
    clone.mkdir()
    (clone / 'marker').write_text('earlier internal build', encoding='utf-8')
    owner = build_owner(clone)
    assert owner._auto_build() is True
    assert (clone / 'marker').read_text(encoding='utf-8') == 'earlier internal build'
    assert not (clone / 'CMakeLists.txt').exists()
    # No git anywhere for the internal source: straight to configure and build.
    assert build_tools(owner, build_env.run) == ['cmake', 'make']
    assert owner._auto_build() is True


def test_external_source_never_seeds_and_clones_as_before(tmp_path, build_env):
    clone = tmp_path / 'sink'
    owner = build_owner(clone, internal=False)
    build_env.run.return_value = Mock(stdout=PIN + '\n', returncode=0)
    assert owner._auto_build() is True
    assert build_tools(owner, build_env.run) == ['git', 'git', 'cmake', 'make']
    assert not (clone / MANIFEST).exists()                 # cloned, never seeded from native/


def test_external_source_ignores_the_bundled_directory_entirely(tmp_path, build_env):
    src = fake_source(tmp_path)                            # a perfectly valid bundled source
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src, internal=False)
    build_env.run.return_value = Mock(stdout=PIN + '\n', returncode=0)
    assert owner._auto_build() is True
    assert build_tools(owner, build_env.run)[0] == 'git'
    assert not (clone / 'CMakeLists.txt').exists()


def test_external_commit_mismatch_is_still_refused(tmp_path, build_env):
    clone = tmp_path / 'sink'
    owner = build_owner(clone, internal=False)
    build_env.run.return_value = Mock(stdout='deadbeef' + PIN[8:] + '\n', returncode=0)
    assert owner._auto_build() is False


def test_second_build_attempt_after_seeding_rebuilds_in_place(tmp_path, build_env):
    clone = tmp_path / 'sink'
    owner = build_owner(clone, EXPECTED_COMMIT=PIN)
    assert owner._auto_build() is True
    first = len(build_env.run.call_args_list)
    # The seeded checkout now exists: no reseed, no clone, no git verification
    # (a seeded tree has no .git; its manifest identifies it), straight to build.
    assert owner._auto_build() is True
    assert build_tools(owner, build_env.run)[first:first + 2] == ['cmake', 'make']


def test_manifest_mismatch_with_a_set_pin_refuses_seed_without_network_fallback(tmp_path, build_env):
    src = fake_source(tmp_path, commit='deadbeef' + PIN[8:])
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src, EXPECTED_COMMIT=PIN)
    assert owner._auto_build() is False
    build_env.run.assert_not_called()
    assert not clone.exists()
    message = error_text(owner)
    assert 'commit mismatch' in message
    assert PIN in message and 'deadbeef' in message  # both commits are named


def test_unreadable_manifest_refuses_without_network_fallback(tmp_path, build_env):
    src = fake_source(tmp_path, manifest=False)
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src)
    assert owner._auto_build() is False
    build_env.run.assert_not_called()
    assert not clone.exists()
    message = error_text(owner)
    assert MANIFEST in message and str(src) in message


def test_empty_pin_seeds_the_internal_source_without_comparison(tmp_path, build_env):
    src = fake_source(tmp_path, commit='not-the-pin')
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src)             # no EXPECTED_COMMIT
    assert owner._auto_build() is True
    assert (clone / MANIFEST).read_text(encoding='utf-8').strip() == 'not-the-pin'


def test_verify_commit_off_seeds_a_mismatching_manifest_without_comparison(tmp_path, build_env):
    src = fake_source(tmp_path, commit='not-the-pin')
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src, EXPECTED_COMMIT=PIN, VERIFY_COMMIT=False)
    assert owner._auto_build() is True
    assert build_tools(owner, build_env.run) == ['cmake', 'make']
    assert (clone / MANIFEST).read_text(encoding='utf-8').strip() == 'not-the-pin'


def test_missing_bundled_source_is_an_error_not_a_network_clone(tmp_path, build_env):
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=tmp_path / 'absent')
    assert owner._auto_build() is False
    build_env.run.assert_not_called()                      # no git, no clone, no build
    assert not clone.exists()
    message = error_text(owner)
    assert 'internal' in message and 'no network fallback' in message
    assert str(tmp_path / 'absent') in message


def test_copy_failure_refuses_and_cleans_staging_without_fallback(tmp_path, build_env):
    src = fake_source(tmp_path)
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src)
    with patch.object(asha.shutil, 'copytree', side_effect=OSError('disk full')) as copytree:
        assert owner._auto_build() is False
    copytree.assert_called_once()
    build_env.run.assert_not_called()
    assert not clone.exists()
    assert [p.name for p in tmp_path.iterdir()] == ['src']
    message = error_text(owner)
    assert 'Failed to seed' in message and str(src) in message


def test_rename_failure_refuses_and_cleans_staging_without_fallback(tmp_path, build_env):
    src = fake_source(tmp_path)
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src)
    with patch.object(asha.os, 'rename', side_effect=OSError('target appeared')) as rename:
        assert owner._auto_build() is False
    rename.assert_called_once()
    build_env.run.assert_not_called()
    # The staging copy (and only it) was removed; the target never appeared.
    assert not clone.exists()
    assert [p.name for p in tmp_path.iterdir()] == ['src']
    assert 'Failed to seed' in error_text(owner)


def test_stale_internal_build_is_reported_once(tmp_path, build_env):
    src = fake_source(tmp_path, commit='b' * 40)
    clone = tmp_path / 'sink'
    (clone / 'build').mkdir(parents=True)
    (clone / 'build' / 'asha_pipewire_sink').write_text('#!/bin/false\n', encoding='utf-8')
    (clone / MANIFEST).write_text('a' * 40 + '\n', encoding='utf-8')     # seeded from an older bundle
    owner = build_owner(clone, source_dir=src)
    owner._get_target_path()
    owner._get_target_path()
    warnings = [c for c in owner.logger.warning.call_args_list if 'bundles' in c.args[0]]
    assert len(warnings) == 1
    assert 'a' * 40 in warnings[0].args and 'b' * 40 in warnings[0].args


def test_stale_staging_directory_from_a_dead_seeder_is_replaced(tmp_path, build_env):
    src = fake_source(tmp_path)
    clone = tmp_path / 'sink'
    owner = build_owner(clone, source_dir=src)
    stale = Path(str(clone) + f'.seed-{os.getpid()}')
    stale.mkdir()
    (stale / 'junk').write_text('x', encoding='utf-8')
    assert owner._auto_build() is True
    assert (clone / 'CMakeLists.txt').is_file()
    assert not stale.exists()


def test_seeded_checkout_is_used_when_the_binary_appears(tmp_path, build_env):
    clone = tmp_path / 'sink'
    owner = build_owner(clone)
    assert owner._auto_build() is True
    (clone / 'build' / 'asha_pipewire_sink').write_text('#!/bin/false\n', encoding='utf-8')
    calls = len(build_env.run.call_args_list)
    assert owner._auto_build() is True
    assert len(build_env.run.call_args_list) == calls  # existing binary: no source action


# ---------------------------------------------------------------- path resolution
def test_relative_source_dir_resolves_against_the_installation_root():
    profile = AshaSinkSourceSettings(source_dir='custom/sink-src')
    assert profile.source_path == str(PROJECT_ROOT / 'custom' / 'sink-src')
    assert profile.source_commit_path == str(PROJECT_ROOT / 'custom' / 'sink-src' / MANIFEST)


def test_home_and_absolute_source_dir_resolution():
    profile = AshaSinkSourceSettings(source_dir='~/my-sink-src')
    assert profile.source_path == HOME + '/my-sink-src'
    absolute = AshaSinkSourceSettings(source_dir='/opt/sink-src')
    assert absolute.source_path == '/opt/sink-src'
    disabled = AshaSinkSourceSettings(source_dir='')
    assert disabled.source_path == ''
    assert disabled.source_commit_path == ''


# ---------------------------------------------------------------- registration
@pytest.mark.parametrize('flag,value', [
    ('--asha-build-source-dir', '/tmp/other-src'),
    ('--asha-build-source-commit-file', 'OTHER_MANIFEST'),
    ('--asha-build-internal-dir', '/tmp/internal-sink'),
    ('--asha-sink-source', 'internal')])
def test_cli_flags_accept_vendored_source_values(flag, value):
    parser = build_cli_parser()
    args = parser.parse_args([flag + '=' + value])
    assert getattr(args, flag[2:].replace('-', '_')) == value


def test_source_keys_are_registered_with_expected_defaults():
    registered = {option.key: option for option in configuration_options()}
    for key, value in (('ASHA.SINK_SOURCE', 'external'),
                       ('ASHA_BUILD.INTERNAL_DIR', '~/.local/share/asha_manager/asha_pipewire_sink'),
                       ('ASHA_BUILD.SOURCE_DIR', 'native/asha_pipewire_sink'),
                       ('ASHA_BUILD.SOURCE_COMMIT_FILE', MANIFEST),
                       ('ASHA.AUTO_BUILD', False),
                       ('APP.EXPECTED_COMMIT', '')):
        assert key in registered and registered[key].default == value, key


def test_change_handler_classifies_source_keys_as_session_restart():
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key in ('ASHA.SINK_SOURCE', 'ASHA_BUILD.INTERNAL_DIR', 'ASHA_BUILD.SOURCE_DIR',
                'ASHA_BUILD.SOURCE_COMMIT_FILE', 'ASHA.AUTO_BUILD', 'APP.EXPECTED_COMMIT'):
        assert handler.classify(key) == 'session_restart', key


def test_example_config_carries_the_source_defaults():
    example = json.loads((PROJECT_ROOT / 'config.example.json').read_text(encoding='utf-8'))
    source = example['ASHA']['SINK']['SOURCE']           # canonical layout
    assert source['SINK_SOURCE'] == 'external'
    assert source['AUTO_BUILD'] is False
    assert source['EXPECTED_COMMIT'] == ''
    assert source['SOURCE_DIR'] == 'native/asha_pipewire_sink'
    assert source['SOURCE_COMMIT_FILE'] == MANIFEST
    assert source['INTERNAL_DIR'] == '~/.local/share/asha_manager/asha_pipewire_sink'


def test_vendored_gate_matches_the_pinned_sink_commit_content():
    """The vendored tree is the pinned commit's content: the forwarding gate's
    control socket implementation is present, as the sink's own."""
    gate = (VENDORED / 'asha' / 'ControlServer.cxx')
    assert gate.is_file()
    text = gate.read_text(encoding='utf-8')
    assert 'HOLD' in text and 'RELEASE' in text
    # The bundled copy also carries the stream-control commands the manager's
    # native readiness depends on.
    assert 'STREAM' in text and 'RESTART' in text
    assert (VENDORED / 'asha' / 'StreamControl.hh').is_file()
