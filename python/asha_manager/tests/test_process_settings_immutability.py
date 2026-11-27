"""ProcessSettings is a frozen carrier with tuple collections.

Every consumer already captured validated sub-profiles at construction; the
carrier itself could still be edited (fields, or the shared lists in place).
It is now frozen and stores list values as tuples. Field validation stays
with the sub-profiles, so their messages are unchanged.
"""
import ast
import dataclasses
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.asha_monitor import AshaMonitor
from asha_manager.config.settings import (AshaCapabilitySettings, AshaLaunchCommandSettings, BuildCommandSettings,
                                          ProcessSettings)
from asha_manager.process import asha
from test_configuration_rewiring import ROOT, bootstrap_settings, config, force_fields

FIELDS = tuple(f.name for f in dataclasses.fields(ProcessSettings))
LIST_FIELDS = ('args', 'extra_args', 'cmake_args', 'make_args', 'setcap_cmd', 'wrapper_cmd',
               'git_cmd', 'git_rev_parse_cmd', 'cmake_cmd', 'make_cmd')


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def carrier(data=None):
    return bootstrap_settings('process_settings', config(data))


def test_declared_frozen_with_slots():
    assert ProcessSettings.__dataclass_params__.frozen
    assert hasattr(ProcessSettings, '__slots__')


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_bootstrap_carrier_holds_no_mutable_collections():
    settings = carrier()
    for name in FIELDS:
        assert not isinstance(getattr(settings, name), (list, dict, set)), name
    for name in LIST_FIELDS:
        assert isinstance(getattr(settings, name), tuple), name


def test_nondefault_lists_become_equal_tuples():
    settings = carrier({'ASHA': {'ARGS': ['--a', '1'], 'EXTRA_ARGS': ['--b'], 'WRAPPER_CMD': ['nice', '-n', '5'],
                                 'CMAKE_ARGS': ['-DX=1'], 'MAKE_ARGS': ['-j2'], 'SETCAP_CMD': ['cap-tool', 'x']}})
    assert settings.args == ('--a', '1') and settings.extra_args == ('--b',)
    assert settings.wrapper_cmd == ('nice', '-n', '5')
    assert (settings.cmake_args, settings.make_args, settings.setcap_cmd) == (('-DX=1',), ('-j2',), ('cap-tool', 'x'))


def test_source_list_edits_do_not_reach_the_carrier():
    cfg = config({'ASHA': {'ARGS': ['--a']}})
    settings = bootstrap_settings('process_settings', cfg)
    cfg._loader._file_data['ASHA']['ARGS'].append('late')
    assert settings.args == ('--a',)
    with pytest.raises(AttributeError):
        settings.args.append('x')


def test_non_list_values_are_left_for_the_sub_profiles():
    base = carrier()
    # None build commands keep their "use the registered default" meaning.
    none_cmds = dataclasses.replace(base, git_cmd=None)
    assert none_cmds.git_cmd is None
    assert BuildCommandSettings.from_process_settings(none_cmds).git_cmd == BuildCommandSettings().git_cmd
    # A wrong type is not coerced into a tuple; the sub-profile rejects it with its message.
    wrong = dataclasses.replace(base, args='--a --b')
    assert wrong.args == '--a --b'
    with pytest.raises(ValueError, match='ASHA.ARGS requires a list of argv strings'):
        AshaLaunchCommandSettings.capture(wrong)


def test_replace_builds_a_new_frozen_carrier():
    base = carrier()
    changed = dataclasses.replace(base, setcap_cmd=['cap-tool'], auto_setcap=True)
    assert changed.setcap_cmd == ('cap-tool',) and base.setcap_cmd != changed.setcap_cmd
    assert AshaCapabilitySettings.capture(changed).setcap_cmd == ('cap-tool',)


def test_equal_carriers_compare_equal_and_hash():
    assert carrier() == carrier()
    assert hash(carrier()) == hash(carrier())


def test_process_manager_and_monitor_capture_from_the_frozen_carrier():
    settings = carrier({'ASHA': {'ARGS': ['--x'], 'PERSIST_ON_EXIT': True, 'TERMINATE_SIGNAL': 'SIGINT'}})
    manager = asha.AshaProcessManager(settings, Mock())
    assert manager._launch_command_settings.args == ('--x',)
    assert manager.settings is settings
    monitor_settings = bootstrap_settings('asha_monitor_settings', config())
    context = Mock()
    monitor = AshaMonitor(monitor_settings, context, manager, Mock(), Mock(), Mock(), Mock(), Mock())
    assert monitor._persist_on_exit is True
    assert monitor._termination_signal_settings is manager._termination_signal_settings


def test_registered_default_still_readable_for_minimal_managers():
    assert ProcessSettings.__dataclass_fields__['persist_on_exit'].default is False


def test_forced_write_still_cannot_reach_captured_profiles():
    # force_fields simulates a writer that bypasses the freeze.
    settings = carrier({'ASHA': {'ARGS': ['--a']}})
    manager = asha.AshaProcessManager(settings, Mock())
    force_fields(settings, args=('--changed',), use_pty=not settings.use_pty)
    assert manager._launch_command_settings.args == ('--a',)


def test_no_production_code_assigns_process_settings_fields():
    offenders = []
    for path in ROOT.rglob('*.py'):
        if 'tests' in path.parts:
            continue
        for node in ast.walk(ast.parse(path.read_text())):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(
                node, (ast.AugAssign, ast.AnnAssign)) else []
            for target in targets:
                if (isinstance(target, ast.Attribute) and isinstance(target.value, (ast.Name, ast.Attribute))
                        and ast.unparse(target.value) in ('process_settings', 'self.settings')
                        and target.attr in FIELDS and path.name in ('bootstrap.py', 'asha.py')):
                    offenders.append(f'{path.name}:{node.lineno}')
    assert offenders == []

