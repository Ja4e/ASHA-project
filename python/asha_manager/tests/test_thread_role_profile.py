"""Immutable diagnostic classification; no real threads/processes are inspected."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.core import snapshot
from asha_manager.config.settings import ThreadRoleSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config

@pytest.fixture(autouse=True)
def isolate_policy():
    old = snapshot._role_config
    with patch.dict('os.environ', {}, clear=True):
        try:
            yield
        finally:
            snapshot._role_config = old


def thread(name):
    return SimpleNamespace(name=name, ident=42, daemon=True, is_alive=lambda: True)

@pytest.mark.parametrize('values,name,expected', [
    ({'THREAD_ROLE_MAP': {'custom': 'mapped'}}, 'custom', 'mapped'),
    ({'GATT_SEQ_PREFIX': 'custom-'}, 'custom-1', DEFAULTS['SNAP']['GATT_SEQ_ROLE']),
    ({'GATT_SEQ_ROLE': 'custom gatt'}, 'gatt-seq-1', 'custom gatt'),
    ({'POOL_EXECUTOR_PREFIX': 'custom-'}, 'custom-1', DEFAULTS['SNAP']['POOL_EXECUTOR_ROLE']),
    ({'POOL_EXECUTOR_ROLE': 'custom pool'}, 'ThreadPoolExecutor-1', 'custom pool'),
    ({'EMPTY_NAME_ROLE': 'blank'}, '', 'blank'),
    ({'UNCLASSIFIED_ROLE': 'other'}, 'something else', 'other'),
])
def test_each_nondefault_reaches_snapshot_and_formatted_output(values, name, expected):
    cfg = config({'SNAP': values})
    profile = ThreadRoleSettings.from_config(cfg)
    snapshot.configure_thread_roles(settings=profile)
    cfg._loader._file_data['SNAP'].clear()
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        with patch.object(snapshot.threading, 'enumerate', return_value=[thread(name)]):
            result = snapshot.build_snapshot('test')
    assert result['threads'][0]['role'] == expected
    assert 'role=' + expected in snapshot.format_snapshot(result)


def test_map_copy_string_conversion_and_immutable_profile():
    source = {'exact': 'old', 17: 25}
    policy = ThreadRoleSettings(role_map=source)
    source['exact'] = 'new'
    assert policy.role_map == {'exact': 'old', '17': '25'}
    with pytest.raises(TypeError): policy.role_map['exact'] = 'bad'
    with pytest.raises(FrozenInstanceError): policy.gatt_seq_prefix = 'bad'
    snapshot.configure_thread_roles(settings=policy)
    assert snapshot._thread_role('exact') == 'old'


def test_one_policy_for_whole_inflight_snapshot():
    old = ThreadRoleSettings(unclassified_role='old')
    new = ThreadRoleSettings(unclassified_role='new')
    snapshot.configure_thread_roles(settings=old)
    def sequence():
        yield thread('one')
        snapshot.configure_thread_roles(settings=new)
        yield thread('two')
    with patch.object(snapshot.threading, 'enumerate', side_effect=sequence):
        assert [r['role'] for r in snapshot.snapshot_threads()] == ['old', 'old']
    assert snapshot._thread_role('three') == 'new'


def test_precedence_and_legacy_empty_fallback():
    snapshot.configure_thread_roles(role_map={'same-exact': 'exact'},
        gatt_seq_prefix='same', gatt_seq_role='gatt',
        pool_executor_prefix='same', pool_executor_role='pool')
    assert snapshot._thread_role('same-exact') == 'exact'
    assert snapshot._thread_role('same-other') == 'gatt'
    snapshot.configure_thread_roles(role_map={}, gatt_seq_prefix='', gatt_seq_role='')
    assert not snapshot._role_config.role_map
    assert snapshot._thread_role('gatt-seq-1') == DEFAULTS['SNAP']['GATT_SEQ_ROLE']
    assert snapshot._thread_role('MainThread') == DEFAULTS['SNAP']['UNCLASSIFIED_ROLE']
    snapshot.configure_thread_roles()
    assert snapshot._thread_role('MainThread') == DEFAULTS['SNAP']['THREAD_ROLE_MAP']['MainThread']

@pytest.mark.parametrize('bad', [[], 'bad', 1])
def test_bad_direct_map_does_not_publish_partial_profile(bad):
    old = snapshot._role_config
    with pytest.raises(ValueError): snapshot.configure_thread_roles(role_map=bad, gatt_seq_role='partial')
    assert snapshot._role_config is old

@pytest.mark.parametrize('name', ['gatt_seq_prefix', 'gatt_seq_role', 'pool_executor_prefix',
                                  'pool_executor_role', 'empty_name_role', 'unclassified_role'])
def test_typed_nonstring_rejected(name):
    with pytest.raises(ValueError): ThreadRoleSettings(**{name: []})


def test_invalid_source_map_preflight_and_no_publication():
    cfg = config({'SNAP': {'THREAD_ROLE_MAP': 'not a mapping'}})
    assert any('SNAP.THREAD_ROLE_MAP' in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    old = snapshot._role_config
    with pytest.raises(ValueError):
        snapshot.configure_thread_roles(settings=ThreadRoleSettings.from_config(cfg))
    assert snapshot._role_config is old


def test_no_operational_defaults_read():
    snapshot.configure_thread_roles()
    old = snapshot._thread_role('MainThread')
    with patch.dict(DEFAULTS['SNAP'], {'THREAD_ROLE_MAP': {'MainThread': 'changed'},
                                      'UNCLASSIFIED_ROLE': 'changed'}):
        assert snapshot._thread_role('MainThread') == old
        assert snapshot._thread_role('not-known') == 'unclassified'


def test_environment_cli_json_overlay_and_classification():
    cfg = config({'SNAP': {'UNCLASSIFIED_ROLE': 'json'}}, ['--snap-unclassified-role=cli'])
    with patch.dict('os.environ', {'ASHA_SNAP_UNCLASSIFIED_ROLE': 'env'}):
        old = ThreadRoleSettings.from_config(cfg)
    assert old.unclassified_role == 'env'
    assert ThreadRoleSettings.from_config(cfg).unclassified_role == 'cli'
    overlay = SessionConfig(cfg); overlay.set('SNAP.UNCLASSIFIED_ROLE', 'overlay')
    assert ThreadRoleSettings.from_config(overlay).unclassified_role == 'overlay'
    assert old.unclassified_role == 'env'
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key, _ in old.CONFIG_KEYS.values():
        assert handler.classify(key) == 'session_restart'

