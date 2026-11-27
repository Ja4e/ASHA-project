"""LockSettings is a frozen carrier with tuple collections.

ProcessLockManager already captured validated sub-profiles at construction.
The carrier is now frozen, stores list values as tuples, and the configured
latency seed is validated with the AudioSessionSettings rule before any lock
resource exists. The unused ``_pactl_cmd`` copy is gone.
"""
import dataclasses
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.settings import AudioCleanupSettings, LockSettings
from asha_manager.core import lock as lock_module
from test_configuration_rewiring import bootstrap_settings, config, force_fields

FIELDS = tuple(f.name for f in dataclasses.fields(LockSettings))


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {'HOME': '/home/tester'}, clear=True):
        yield


def carrier(data=None):
    return bootstrap_settings('lock_settings', config(data))


def owner(settings, tmp_path):
    with patch.object(lock_module.atexit, 'register'):
        return lock_module.ProcessLockManager(str(tmp_path / 'asha.lock'), str(tmp_path / 'asha.state'),
                                              settings, Mock())


def test_declared_frozen_with_slots():
    assert LockSettings.__dataclass_params__.frozen
    assert hasattr(LockSettings, '__slots__')
    assert len(FIELDS) == 24  # Owner cmdline markers/suffixes, state codec


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_bootstrap_carrier_holds_no_mutable_collections():
    settings = carrier()
    assert isinstance(settings.pactl_unload_module, tuple)
    for name in FIELDS:
        assert not isinstance(getattr(settings, name), (list, dict, set)), name


def test_nondefault_list_becomes_equal_tuple_and_source_isolated():
    cfg = config({'AUDIO': {'PACTL_UNLOAD_MODULE': ['unload-module', '--x']}})
    settings = bootstrap_settings('lock_settings', cfg)
    cfg._loader._file_data['AUDIO']['PACTL_UNLOAD_MODULE'].append('late')
    assert settings.pactl_unload_module == ('unload-module', '--x')


def test_wrong_type_left_for_the_sub_profile():
    wrong = dataclasses.replace(carrier(), pactl_unload_module='unload-module')
    assert wrong.pactl_unload_module == 'unload-module'
    # A str is a sequence of one-character argv entries for the cleanup profile;
    # an int is rejected with the profile's own message.
    with pytest.raises(ValueError, match='AUDIO.PACTL_UNLOAD_MODULE must be nonempty argv'):
        AudioCleanupSettings.from_lock_settings(dataclasses.replace(carrier(), pactl_unload_module=5))


def test_equal_carriers_compare_equal_and_hash():
    assert carrier() == carrier()
    assert hash(carrier()) == hash(carrier())


def test_manager_seeds_configured_latencies(tmp_path):
    manager = owner(carrier({'AUDIO': {'LAT1': 120, 'LAT2': 45}}), tmp_path)
    assert manager.get_latencies() == {'lat1': 120, 'lat2': 45}


def test_forced_write_cannot_reach_the_manager(tmp_path):
    settings = carrier({'AUDIO': {'LAT1': 120, 'LAT2': 45}})
    manager = owner(settings, tmp_path)
    force_fields(settings, lat1_default=1, gui_reopen_signal='SIGKILL', persist_latencies_enabled=False)
    assert manager.get_latencies() == {'lat1': 120, 'lat2': 45}
    assert manager._gui_reopen_signal == carrier().gui_reopen_signal


def test_unused_pactl_copy_removed(tmp_path):
    assert not hasattr(owner(carrier(), tmp_path), '_pactl_cmd')


@pytest.mark.parametrize('field,value,key', [('lat1_default', 501, 'AUDIO.LAT1'), ('lat1_default', True, 'AUDIO.LAT1'),
                                             ('lat2_default', -1, 'AUDIO.LAT2'), ('lat2_default', None, 'AUDIO.LAT2'),
                                             ('lat2_default', 3.0, 'AUDIO.LAT2')])
def test_invalid_latency_seed_refused_before_resources(field, value, key, tmp_path):
    settings = dataclasses.replace(carrier(), **{field: value})
    with patch.object(lock_module.atexit, 'register') as register, \
            patch.object(lock_module.threading, 'RLock') as rlock, \
            pytest.raises(ValueError, match=rf'{key} requires an integer 0\.\.500'):
        lock_module.ProcessLockManager(str(tmp_path / 'a.lock'), str(tmp_path / 'a.state'), settings, Mock())
    register.assert_not_called()
    rlock.assert_not_called()


@pytest.mark.parametrize('value', [0, 500])
def test_latency_seed_bounds_inclusive(value, tmp_path):
    settings = dataclasses.replace(carrier(), lat1_default=value, lat2_default=value)
    assert owner(settings, tmp_path).get_latencies() == {'lat1': value, 'lat2': value}


# Restored latencies use the AudioSessionSettings domain
# (LATENCY_MIN..LATENCY_MAX) instead of a second hard-coded 0..500 copy.
@pytest.mark.parametrize('value,restored', [(0, True), (500, True), (501, False), (-1, False),
                                            (True, False), (12.0, False), ('40', False)])
def test_restored_latency_uses_owner_domain(value, restored, tmp_path):
    manager = owner(carrier(), tmp_path)
    seed = manager.get_latencies()['lat1']
    manager.logger = Mock()
    manager._restore_latencies({'latencies': {'lat1': value}})
    assert manager.get_latencies()['lat1'] == (value if restored else seed)
    if restored:
        manager.logger.warning.assert_not_called()
    else:
        args = manager.logger.warning.call_args.args
        assert 'expected integer %d..%d' in args[0] and args[-2:] == (0, 500)


def test_restored_latency_follows_owner_bounds_not_a_local_copy(tmp_path):
    from asha_manager.config.settings import AudioSessionSettings
    manager = owner(carrier(), tmp_path)
    manager.logger = Mock()
    with patch.object(AudioSessionSettings, 'LATENCY_MAX', 600):
        manager._restore_latencies({'latencies': {'lat1': 550}})
    assert manager.get_latencies()['lat1'] == 550
    with patch.object(AudioSessionSettings, 'LATENCY_MIN', 10):
        manager._restore_latencies({'latencies': {'lat2': 5}})
    assert manager.get_latencies()['lat2'] != 5
    assert manager.logger.warning.call_args.args[-2:] == (10, 500)

