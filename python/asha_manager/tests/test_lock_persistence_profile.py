"""Lock persistence policy consumers, with all filesystem/worker effects mocked."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch, call
import pytest
from asha_manager.core import lock as module
from asha_manager.config.settings import LockPersistenceSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def make(data=None):
    cfg = config(data)
    settings = bootstrap_settings('lock_settings', cfg)
    with patch.object(module.atexit, 'register'):
        owner = module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    owner._write_state = Mock()
    return cfg, settings, owner

@pytest.mark.parametrize('enabled', [False, True])
@pytest.mark.parametrize('inherited', [False, True])
def test_restore_consumers_fresh_and_inherited_acquisition(enabled, inherited):
    cfg, settings, owner = make({'PERSIST': {'VOLUMES_ENABLED': enabled, 'LATENCIES_ENABLED': enabled}})
    seeds = dict(owner.get_latencies())
    force_fields(settings, persist_volumes_enabled=not enabled)
    force_fields(settings, persist_latencies_enabled=not enabled)
    owner._read_old_state = Mock(return_value={'volumes': {'AA': '0x80'}, 'latencies': {'lat1': 72, 'lat2': 6}})
    owner._cleanup_leftover = Mock()
    stat = SimpleNamespace(st_ino=1, st_dev=2)
    env = {owner._env_lock_fd_key: '17', owner._env_lock_path_key: '/mock/lock'} if inherited else {}
    with patch.dict('os.environ', env), patch.object(module.os, 'open', return_value=17), patch.object(module.os, 'stat', return_value=stat), patch.object(module.os, 'fstat', return_value=stat), patch.object(module.fcntl, 'fcntl'), patch.object(module.fcntl, 'flock'), patch.object(module.threading, 'Thread') as worker:
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
            assert owner.acquire()
    assert owner.get_volume('AA') == ('0x80' if enabled else None)
    assert owner.get_latencies() == ({'lat1': 72, 'lat2': 6} if enabled else seeds)
    worker.return_value.start.assert_called_once()
    owner._write_state.assert_called_once()

@pytest.mark.parametrize('enabled', [False, True])
def test_setter_consumers_and_cached_policy(enabled):
    cfg, settings, owner = make({'PERSIST': {'VOLUMES_ENABLED': enabled, 'LATENCIES_ENABLED': enabled}})
    seeds = dict(owner.get_latencies()); owner._held = True
    owner._schedule_write = Mock()
    force_fields(settings, persist_volumes_enabled=not enabled); force_fields(settings, persist_latencies_enabled=not enabled)
    owner.set_volume('AA', '0x90'); owner.set_latencies(61, 7)
    assert owner.get_volume('AA') == ('0x90' if enabled else None)
    assert owner.get_latencies() == ({'lat1': 61, 'lat2': 7} if enabled else seeds)
    assert owner._schedule_write.call_count == (2 if enabled else 0)

@pytest.mark.parametrize('enabled', [False, True])
@pytest.mark.parametrize('held', [False, True])
def test_restart_marker_consumer(enabled, held):
    cfg, settings, owner = make({'LOCK': {'MARK_RESTART_FLAG': enabled}})
    force_fields(settings, mark_restart_flag=not enabled); owner._held = held
    owner.mark_restart()
    assert owner._data.get('restarting', False) is (enabled and held)
    assert owner._write_state.call_count == int(enabled and held)

@pytest.mark.parametrize('enabled', [False, True])
@pytest.mark.parametrize('remove_state', [False, True])
def test_release_file_removal_policy_does_not_change_unlock(enabled, remove_state):
    cfg, settings, owner = make({'LOCK': {'REMOVE_ON_EXIT': enabled}})
    force_fields(settings, remove_on_exit=not enabled)
    owner._held = True; owner._lock_fd = 17
    with patch.object(module.os, 'remove') as remove, patch.object(module.os, 'close') as close, patch.object(module.fcntl, 'flock') as flock:
        owner.release(remove_state=remove_state)
    flock.assert_called_once_with(17, module.fcntl.LOCK_UN)
    close.assert_called_once_with(17)
    expected = ([call('/mock/state')] if remove_state else []) + [call('/mock/lock')] if enabled else []
    assert remove.call_args_list == expected
    assert not owner._held and owner._lock_fd is None

@pytest.mark.parametrize('field', list(LockPersistenceSettings.CONFIG_KEYS))
@pytest.mark.parametrize('bad', [None, 'false', 1])
def test_invalid_direct_profile_before_resources(field, bad):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(module.threading, 'RLock') as mutex, patch.object(module.atexit, 'register') as register:
        with pytest.raises(ValueError): module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    mutex.assert_not_called(); register.assert_not_called()

@pytest.mark.parametrize('field', list(LockPersistenceSettings.CONFIG_KEYS))
def test_bad_source_preflight_and_bootstrap_sentinel(field):
    key, _ = LockPersistenceSettings.CONFIG_KEYS[field]
    section, name = key.split('.')
    cfg = config({section: {name: 'unsupported'}})
    assert any(key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError): LockPersistenceSettings.capture(bootstrap_settings('lock_settings', cfg))


def test_defaults_precedence_overlay_and_refresh_contract():
    assert LockPersistenceSettings.capture(SimpleNamespace()) == LockPersistenceSettings()
    cfg = config({'PERSIST': {'VOLUMES_ENABLED': False}}, ['--persist-volumes'])
    with patch.dict('os.environ', {'ASHA_PERSIST_VOLUMES_ENABLED': 'false'}):
        old = LockPersistenceSettings.from_config(cfg)
    assert not old.persist_volumes_enabled
    assert LockPersistenceSettings.from_config(cfg).persist_volumes_enabled
    overlay = SessionConfig(cfg); overlay.set('PERSIST.VOLUMES_ENABLED', False)
    assert not LockPersistenceSettings.from_config(overlay).persist_volumes_enabled
    with pytest.raises(FrozenInstanceError): old.remove_on_exit = False
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key, _ in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

