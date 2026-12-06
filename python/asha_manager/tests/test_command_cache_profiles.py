"""No executable launches: actual command/cache consumers with mocked run()."""
from dataclasses import FrozenInstanceError
import gc
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch
import weakref

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator, ConfigValue
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import CmdSettings
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.process import subprocess_cache as cache
from settings_source import settings_package_source


@pytest.fixture(autouse=True)
def isolated_cache():
    with patch.dict('os.environ', {}, clear=True):
        with cache._CMD_LOCK:
            saved = list(cache._CMD_CACHES.items())
            cache._CMD_CACHES.clear()
        yield
        with cache._CMD_LOCK:
            cache._CMD_CACHES.clear()
            cache._CMD_CACHES.update(saved)


def config(data=None, argv=()):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)), file_data=data or {}), DEFAULTS)


def policy(**changes):
    return CmdSettings(default_timeout=.2, **changes)


def result(text='ok', code=0):
    return NS(stdout=text, returncode=code)


def test_direct_default_timeout_is_sampled_numeric_and_cached_without_source_reads():
    assert isinstance(CmdSettings().default_timeout, float)
    with patch.object(cache.subprocess, 'run', return_value=result(' done \n')) as run, \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('runtime resolution')), \
         patch.object(ConfigValue, 'get', side_effect=AssertionError('runtime sampling')), \
         patch.dict(DEFAULTS['CMD'], {'DEFAULT_TIMEOUT':'invalid', 'MERGE_STDERR':False}):
        assert cache.cached_cmd(['fake']) == 'done'
    args = run.call_args.kwargs
    assert 8 <= args['timeout'] <= 12
    assert args['stderr'] == cache.subprocess.STDOUT


def test_cli_env_file_to_real_launch_and_error_preview():
    source = {'CMD': {'DEFAULT_TIMEOUT':.4, 'MERGE_STDERR':True, 'CACHE_MAX_SIZE':4},
              'LOG': {'CMD_ERROR_PREVIEW_CHARS':40}}
    cfg = config(source, ['--cmd-default-timeout=static:0.3', '--cmd-cache-max-size=2',
                          '--log-cmd-error-preview-chars=30'])
    with patch.dict('os.environ', {'ASHA_CMD_MERGE_STDERR':'false', 'ASHA_CMD_DEFAULT_TIMEOUT':'0.25'}):
        settings = CmdSettings.from_config(cfg)
    with patch.object(cache.subprocess, 'run', return_value=result('x'*80, 1)) as run, \
         patch.object(cache.logger, 'warning') as warning:
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'x'*80
    assert run.call_args.kwargs['timeout'] == .25
    assert run.call_args.kwargs['stderr'] == cache.subprocess.DEVNULL
    assert warning.call_args.args[-1] == 'x'*30
    assert settings.cache_max_size == 2


def test_wrapper_samples_once_and_source_changes_cannot_change_operation_policy():
    data = {'CMD': {'DEFAULT_TIMEOUT':'random:0.2,0.4', 'MERGE_STDERR':False, 'DEFAULT_TTL':5}}
    cfg = config(data)
    with patch('asha_manager.config.loader.random.uniform', return_value=.3) as sample:
        settings = CmdSettings.from_config(cfg)
        sample.assert_called_once_with(.2, .4)
    def run(argv, **kwargs):
        data['CMD'].update(DEFAULT_TIMEOUT=10, MERGE_STDERR=True, DEFAULT_TTL=0)
        assert kwargs['timeout'] == .3 and kwargs['stderr'] == cache.subprocess.DEVNULL
        return result()
    with patch.object(cache.subprocess, 'run', side_effect=run) as execute, \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('runtime lookup')), \
         patch.object(ConfigValue, 'get', side_effect=AssertionError('runtime sample')):
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'ok'
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'ok'
        execute.assert_called_once()
    with pytest.raises(FrozenInstanceError):
        settings.default_ttl = 0
    rebuilt = CmdSettings.from_config(cfg)
    assert rebuilt.default_ttl == 0 and rebuilt.default_timeout == 10
    assert rebuilt.merge_stderr is True


def test_nondefault_ttl_expiry_and_per_call_override():
    settings = policy(default_ttl=3)
    clock = [100.]
    with patch.object(cache.time, 'monotonic', side_effect=lambda: clock[0]), \
         patch.object(cache.subprocess, 'run', side_effect=[result('one'), result('two'), result('three')]) as run:
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'one'
        clock[0] = 102.9
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'one'
        clock[0] = 103.
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'two'
        clock[0] = 104.
        assert cache.cached_cmd(['fake'], ttl=.5, cmd_settings=settings) == 'three'
        assert run.call_count == 3


def test_cli_capacity_is_exact_lru_and_hits_update_recency():
    settings = CmdSettings.from_config(config(argv=['--cmd-cache-max-size=2', '--cmd-default-ttl=10']))
    with patch.object(cache.subprocess, 'run', side_effect=lambda argv, **kw: result(argv[0])) as run:
        for name in ('a', 'b', 'a', 'c'):
            assert cache.cached_cmd([name], cmd_settings=settings) == name
        state = cache._CMD_CACHES[settings]
        assert list(state.entries) == [('a',), ('c',)]
        assert run.call_count == 3
        assert cache.cached_cmd(['b'], cmd_settings=settings) == 'b'
        assert list(state.entries) == [('c',), ('b',)]


@pytest.mark.parametrize('different_stderr', [False, True])
def test_independent_owners_never_share_cached_results(different_stderr):
    first = policy(default_ttl=10, merge_stderr=True)
    second = policy(default_ttl=10, merge_stderr=not different_stderr)
    with patch.object(cache.subprocess, 'run', side_effect=[result('first'), result('second')]) as run:
        assert cache.cached_cmd(['same'], cmd_settings=first) == 'first'
        assert cache.cached_cmd(['same'], cmd_settings=second) == 'second'
        assert cache.cached_cmd(['same'], cmd_settings=first) == 'first'
        assert run.call_count == 2


def test_zero_ttl_bypasses_and_invalidates_old_cache_without_storing():
    settings = policy(default_ttl=10)
    with patch.object(cache.subprocess, 'run', side_effect=[result('old'), result('fresh'), result('next')]) as run:
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'old'
        assert cache.cached_cmd(['fake'], ttl=0, cmd_settings=settings) == 'fresh'
        assert not cache._CMD_CACHES[settings].entries
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'next'
        assert run.call_count == 3


def test_zero_timeout_reaches_run_without_fallback_or_retry():
    settings = policy(default_ttl=10)
    with patch.object(cache.subprocess, 'run', side_effect=cache.subprocess.TimeoutExpired('fake', 0)) as run:
        assert cache.cached_cmd(['fake'], timeout=0, cmd_settings=settings) is None
        run.assert_called_once()
        assert run.call_args.kwargs['timeout'] == 0
    state = cache._CMD_CACHES[settings]
    assert not state.entries and not state.inflight


@pytest.mark.parametrize('failure', [result('failed output', 1), OSError('unknown execution outcome')])
def test_failed_fresh_attempt_never_returns_old_cached_success(failure):
    settings = policy(default_ttl=10)
    with patch.object(cache.subprocess, 'run', side_effect=[result('old'), failure, result('new')]) as run:
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'old'
        out = cache.cached_cmd(['fake'], ttl=0, cmd_settings=settings)
        assert out == (None if isinstance(failure, Exception) else 'failed output')
        assert not cache._CMD_CACHES[settings].entries
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'new'
        assert run.call_count == 3  # each explicit request exactly once


@pytest.mark.parametrize('newer_fails', [False, True])
def test_older_inflight_result_cannot_overwrite_newer_attempt(newer_fails):
    settings = policy(default_ttl=10)
    count = [0]
    def run(argv, **kwargs):
        count[0] += 1
        state = cache._CMD_CACHES[settings]
        assert not state.lock.locked() and not cache._CMD_LOCK.locked()
        if count[0] == 1:
            expected = 'failure' if newer_fails else 'new'
            assert cache.cached_cmd(['fake'], cmd_settings=settings) == expected
            return result('old')
        return result('failure', 1) if newer_fails else result('new')
    with patch.object(cache.subprocess, 'run', side_effect=run):
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == 'old'
    state = cache._CMD_CACHES[settings]
    assert not state.inflight
    if newer_fails:
        assert not state.entries
    else:
        assert state.entries[('fake',)][1] == 'new'


def test_owned_cache_is_reclaimed_without_retaining_settings():
    settings = policy(default_ttl=10)
    with patch.object(cache.subprocess, 'run', return_value=result()):
        cache.cached_cmd(['fake'], cmd_settings=settings)
    owner_ref = weakref.ref(settings)
    state_ref = weakref.ref(cache._CMD_CACHES[settings])
    del settings
    gc.collect()
    assert owner_ref() is None and state_ref() is None
    assert len(cache._CMD_CACHES) == 0


def test_argv_is_copied_before_execution_and_key_matches_executed_command():
    settings = policy(default_ttl=10)
    source = [Path('fake'), '--original']
    def run(argv, **kwargs):
        source[1] = '--changed'
        assert argv == ('fake', '--original')
        return result()
    with patch.object(cache.subprocess, 'run', side_effect=run) as execute:
        assert cache.cached_cmd(source, cmd_settings=settings) == 'ok'
        assert cache.cached_cmd(['fake', '--original'], cmd_settings=settings) == 'ok'
        execute.assert_called_once()


@pytest.mark.parametrize('field,value', [
    ('default_timeout',0), ('default_timeout',float('nan')), ('default_timeout',True),
    ('default_timeout','random:0.01,1'), ('default_timeout','random:[0.2,400]'),
    ('default_timeout','random:1,0.5'), ('default_timeout','random:[]'), ('default_timeout','invalid'),
    ('default_ttl',-1), ('default_ttl',float('inf')), ('default_ttl',True),
    ('cache_max_size',0), ('cache_max_size',100001), ('cache_max_size',2.5),
    ('merge_stderr','false'), ('error_preview_chars',19), ('error_preview_chars',10001),
])
def test_invalid_direct_snapshot_rejected_before_execution(field, value):
    with patch.object(cache.subprocess, 'run') as run:
        with pytest.raises((ValueError, TypeError)):
            CmdSettings(**{field:value})
        run.assert_not_called()


@pytest.mark.parametrize('section,key,value', [
    ('CMD','DEFAULT_TTL',-1), ('CMD','DEFAULT_TTL',float('nan')),
    ('CMD','DEFAULT_TIMEOUT','random:[0.2,400]'), ('CMD','CACHE_MAX_SIZE',2.5),
    ('LOG','CMD_ERROR_PREVIEW_CHARS',20.5), ('CMD','MERGE_STDERR','invalid'),
])
def test_canonical_preflight_and_constructor_agree_on_bad_domains(section,key,value):
    cfg = config({section:{key:value}})
    assert ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    with pytest.raises((TypeError, ValueError)):
        CmdSettings.from_config(cfg)


@pytest.mark.parametrize('name', ['ttl', 'timeout'])
@pytest.mark.parametrize('value', [-1, float('nan'), float('inf'), True, '1'])
def test_bad_per_call_budget_cannot_execute(name, value):
    with patch.object(cache.subprocess, 'run') as run:
        with pytest.raises(ValueError):
            cache.cached_cmd(['fake'], **{name:value})
        run.assert_not_called()


@pytest.mark.parametrize('argv', [[], [''], ['fake','\0']])
def test_invalid_command_cannot_execute(argv):
    with patch.object(cache.subprocess, 'run') as run:
        with pytest.raises(ValueError):
            cache.cached_cmd(argv)
        run.assert_not_called()


@pytest.mark.parametrize('key', ['CMD.DEFAULT_TTL','CMD.DEFAULT_TIMEOUT','CMD.CACHE_MAX_SIZE',
                                 'CMD.MERGE_STDERR','LOG.CMD_ERROR_PREVIEW_CHARS'])
def test_snapshot_has_no_live_refresh_claim(key):
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    assert handler.classify(key) == 'session_restart'


@pytest.mark.parametrize('key', ['CMD.CACHE_MAX_SIZE', 'LOG.CMD_ERROR_PREVIEW_CHARS'])
def test_session_overlay_cannot_bypass_integer_validation(key):
    from asha_manager.config.session_config import SessionConfig
    session = SessionConfig(config())
    session.set(key, 23.5)
    assert ConfigValidator.validate(session, CONFIG_SCHEMA)
    with pytest.raises(ValueError):
        CmdSettings.from_config(session)


def test_refreshing_existing_entry_does_not_evict_an_unrelated_entry():
    settings = policy(default_ttl=5, cache_max_size=2)
    clock = [100.]
    with patch.object(cache.time, 'monotonic', side_effect=lambda: clock[0]), \
         patch.object(cache.subprocess, 'run', side_effect=[result('a1'), result('b'), result('a2')]) as run:
        cache.cached_cmd(['a'], cmd_settings=settings)
        cache.cached_cmd(['b'], cmd_settings=settings)
        clock[0] = 106.
        assert cache.cached_cmd(['a'], cmd_settings=settings) == 'a2'
        assert list(cache._CMD_CACHES[settings].entries) == [('b',), ('a',)]
        assert cache.cached_cmd(['b'], ttl=10, cmd_settings=settings) == 'b'
        assert run.call_count == 3


def test_successful_empty_output_can_be_reused_without_another_execution():
    settings = policy(default_ttl=10)
    with patch.object(cache.subprocess, 'run', return_value=result(' \n')) as run:
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == ''
        assert cache.cached_cmd(['fake'], cmd_settings=settings) == ''
        run.assert_called_once()


def test_cancellation_propagates_and_clears_inflight_bookkeeping():
    settings = policy(default_ttl=10)
    with patch.object(cache.subprocess, 'run', side_effect=KeyboardInterrupt) as run:
        with pytest.raises(KeyboardInterrupt):
            cache.cached_cmd(['fake'], cmd_settings=settings)
        run.assert_called_once()
    assert not cache._CMD_CACHES[settings].inflight
    assert not cache._CMD_CACHES[settings].entries


@pytest.mark.parametrize('key', ['ASHA.READ_BUF_SIZE','PP.READ_BUF_SIZE','PP.BUF_SIZE',
                                 'PP.MAX_LINES','PP.DRAIN_MAX_LINES'])
def test_shared_key_coercion_preserves_exact_read_count_in_session_overlay(key):
    import sys
    from asha_manager.config.session_config import SessionConfig
    session = SessionConfig(config())
    session.set(key, str(sys.maxsize))
    assert session.get(key, int) == sys.maxsize


def test_single_canonical_policy_and_compatibility_import():
    import ast
    import asha_manager.config.settings as settings_module
    assert cache.CmdSettings is settings_module.CmdSettings
    definitions = [node for node in ast.parse(settings_package_source()).body
                   if isinstance(node, ast.ClassDef) and node.name == 'CmdSettings']
    assert len(definitions) == 1

