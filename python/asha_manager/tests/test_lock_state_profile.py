"""Lock writer profile: fake I/O, no actual state files, processes or workers."""
import json
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, mock_open, patch
import pytest
from asha_manager.core import lock as module
from asha_manager.config.settings import LockStateSettings
from asha_manager.config.loader import ConfigValidator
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
    return cfg, settings, owner


def test_version_and_suffix_reach_atomic_write_and_are_source_isolated():
    cfg, settings, owner = make({'LOCK': {'VERSION': 'custom-v4', 'STATE_TMP_SUFFIX': '.pending'}})
    force_fields(settings, version='changed'); force_fields(settings, state_tmp_suffix='.changed')
    cfg._loader._file_data['LOCK'].update(VERSION='changed again', STATE_TMP_SUFFIX='.bad')
    owner._held = True; owner._dirty = True
    opened = mock_open()
    with patch('builtins.open', opened), patch.object(module.os, 'fsync'), patch.object(module.os, 'chmod') as chmod, patch.object(module.os, 'replace') as replace, patch.object(module.os, 'open', return_value=42), patch.object(module.os, 'close'):
        owner._write_state()
    assert opened.call_count == 1 and opened.call_args.args == ('/mock/state.pending', 'wb')
    assert set(opened.call_args.kwargs) == {'opener'}    # created private, never through a symlink
    data = json.loads(opened().write.call_args.args[0])
    assert data['version'] == 'custom-v4'
    chmod.assert_called_once_with('/mock/state.pending', owner._perms_int)
    replace.assert_called_once_with('/mock/state.pending', '/mock/state')
    assert not owner._dirty

@pytest.mark.parametrize('delay', [0, .23])
def test_flush_delay_reaches_condition_wait_and_write_failure_sleep(delay):
    cfg, settings, owner = make({'LOCK': {'FLUSH_DELAY': delay}})
    force_fields(settings, flush_delay='99'); owner._held = True
    owner._cv = Mock()
    owner._cv.wait.side_effect = lambda **kw: setattr(owner, '_held', False)
    owner._flush_worker()
    owner._cv.wait.assert_called_once_with(timeout=delay)
    owner._held = True; owner._dirty = True
    with patch('builtins.open', side_effect=OSError('injected')), patch.object(module.time, 'sleep') as sleep:
        owner._write_state()
    sleep.assert_called_once_with(delay)
    assert owner._dirty

@pytest.mark.parametrize('timeout', [0, .37])
def test_direct_join_budget_reaches_release(timeout):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, flush_thread_join_timeout=timeout)
    with patch.object(module.atexit, 'register'):
        owner = module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    force_fields(settings, flush_thread_join_timeout=99)
    owner._held = True; owner._flush_thread = Mock(); owner._write_state = Mock()
    with patch.object(module.os, 'remove'):
        owner.release()
    owner._flush_thread.join.assert_called_once_with(timeout=timeout)

@pytest.mark.parametrize('field,bad', [
    ('version', None), ('state_tmp_suffix', None), ('state_tmp_suffix', '/outside'),
    ('state_tmp_suffix', '../other'), ('state_tmp_suffix', '\\other'), ('state_tmp_suffix', '\0'),
    ('flush_thread_join_timeout', True), ('flush_thread_join_timeout', 'nan'),
    ('flush_thread_join_timeout', -1), ('flush_thread_join_timeout', 10**1000),
    ('flush_delay', True), ('flush_delay', 'nan'), ('flush_delay', 'random:-1,2'),
    ('flush_delay', 'random:[.1,inf]'), ('flush_delay', 'random:2,1'), ('flush_delay', 'random:[]'),
])
def test_invalid_direct_profile_before_resources(field, bad):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(module.threading, 'RLock') as mutex, patch.object(module.atexit, 'register') as register:
        with pytest.raises(ValueError): module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    mutex.assert_not_called(); register.assert_not_called()

@pytest.mark.parametrize('key,bad', [('STATE_TMP_SUFFIX', '/other'), ('FLUSH_DELAY', 'random:[.1,-1]'),
                                    ('FLUSH_THREAD_JOIN_TIMEOUT', 'nan')])
def test_preflight_rejects_invalid_source(key, bad):
    cfg = config({'LOCK': {key: bad}})
    assert any('LOCK.' + key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


def test_preflight_does_not_sample_but_owner_samples_once():
    cfg = config({'LOCK': {'FLUSH_DELAY': 'random:.1,.4'}})
    with patch('asha_manager.config.loader.random.uniform', side_effect=AssertionError('sampled preflight')):
        LockStateSettings.validate_config(cfg)
    settings = bootstrap_settings('lock_settings', cfg)
    with patch('asha_manager.config.loader.random.uniform', return_value=.27) as sample, patch.object(module.atexit, 'register'):
        owner = module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
        assert sample.call_count == 1
        assert LockStateSettings.capture(owner._state_settings) is owner._state_settings
        assert sample.call_count == 1
    assert owner._flush_delay == .27
    with pytest.raises(FrozenInstanceError): owner._state_settings.version = 'bad'


def test_direct_compatibility_and_overlay_restart_contract():
    settings = LockStateSettings.capture(SimpleNamespace(flush_delay=0, flush_thread_join_timeout='.2', state_tmp_suffix=''))
    assert settings.state_tmp_suffix == '.tmp' and settings.flush_thread_join_timeout == .2
    cfg = config({'LOCK': {'VERSION': 'json'}}, ['--lock-version=cli'])
    with patch.dict('os.environ', {'ASHA_LOCK_VERSION': 'env'}):
        old = LockStateSettings.capture(bootstrap_settings('lock_settings', cfg))
    assert old.version == 'env'
    assert bootstrap_settings('lock_settings', cfg).version == 'cli'
    overlay = SessionConfig(cfg); overlay.set('LOCK.VERSION', 'overlay')
    assert LockStateSettings.capture(bootstrap_settings('lock_settings', overlay)).version == 'overlay'
    assert old.version == 'env'
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key, _, _ in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

