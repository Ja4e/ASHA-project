"""JSON latency persistence snapshot tests; only temporary test files are written."""
import json
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.config.settings import LatencyPersistenceSettings
from asha_manager.config import config_save as module
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.core.state import RuntimeState
from test_configuration_rewiring import config
from test_application_runtime_settings import make as make_app

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

@pytest.mark.parametrize('locking', [False, True])
def test_actual_json_path_suffix_indent_lock_and_owner_isolation(tmp_path, locking):
    path = tmp_path / 'custom.json'
    path.write_text('{"KEEP":17}')
    cfg = config({'APP': {'CONFIG_PATH': str(path), 'CONFIG_TMP_SUFFIX': '.pending', 'JSON_INDENT': 4},
                  'PERSIST': {'CONFIG_LOCK': locking}})
    runtime = RuntimeState(); runtime.set_latencies(61, 9)
    saver = module.LatencyConfigSaver(cfg, Mock(), runtime)
    cfg._loader._file_data['APP'].update(CONFIG_PATH=str(tmp_path/'wrong.json'), CONFIG_TMP_SUFFIX='.wrong', JSON_INDENT=1)
    cfg._loader._file_data['PERSIST']['CONFIG_LOCK'] = not locking
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')), patch.object(module.fcntl, 'flock') as flock, patch.object(module.os, 'replace', wraps=module.os.replace) as replace:
        assert saver.flush()
    replace.assert_called_once_with(str(path)+'.pending', str(path))
    assert flock.call_count == (2 if locking else 0)
    assert json.loads(path.read_text()) == {'KEEP': 17, 'AUDIO': {'LATENCY': {'LAT1': 61, 'LAT2': 9}}}
    assert '\n    "AUDIO": {' in path.read_text()
    assert not (tmp_path/'wrong.json').exists()

@pytest.mark.parametrize('enabled', [False, True])
def test_enable_controls_load_and_save_without_late_reads(tmp_path, enabled):
    path = tmp_path/'config.json'; path.write_text('{"AUDIO":{"LAT1":51,"LAT2":8}}')
    cfg = config({'APP': {'CONFIG_PATH': str(path)}, 'PERSIST': {'LATENCIES_ENABLED': enabled}})
    profile = LatencyPersistenceSettings.from_config(cfg)
    cfg._loader._file_data['PERSIST']['LATENCIES_ENABLED'] = not enabled
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        assert module.load_latencies_from_config(profile, Mock()) == ((51,8) if enabled else (None,None))
        assert module.save_latencies_to_config(profile, Mock(), 62, 7) is enabled
    audio = json.loads(path.read_text())['AUDIO']
    # enabled: the save lands at the canonical path; disabled: the file keeps its original legacy layout
    assert (audio['LATENCY']['LAT1'] if enabled else audio['LAT1']) == (62 if enabled else 51)


def test_cooldown_force_failure_and_unthrottled_save(tmp_path):
    cfg = config({'APP': {'CONFIG_PATH': str(tmp_path/'config.json'), 'SAVE_CONFIG_COOLDOWN': 7}})
    saver = module.LatencyConfigSaver(cfg, Mock(), RuntimeState())
    cfg._loader._file_data['APP']['SAVE_CONFIG_COOLDOWN'] = 999
    with patch.object(module.time, 'monotonic', return_value=100), patch.object(module, 'save_latencies_to_config', side_effect=[False, True, True, True]) as save:
        assert saver() is False and saver._last_saved is None
        assert saver() is True
        assert saver() is False
        assert saver.flush() is True
        assert save.call_count == 3
        with patch.object(module.time, 'monotonic', return_value=108): assert saver() is True
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        assert module.save_latencies_to_config(saver._settings, Mock(), 41, 0)


def test_direct_operation_captures_before_first_io(tmp_path):
    path = tmp_path/'original.json'
    cfg = config({'APP': {'CONFIG_PATH': str(path), 'JSON_INDENT': 3}})
    original_open = open
    def changing_open(*args, **kwargs):
        cfg._loader._file_data['APP'].update(CONFIG_PATH=str(tmp_path/'changed.json'), JSON_INDENT=9)
        return original_open(*args, **kwargs)
    with patch('builtins.open', side_effect=changing_open):
        assert module.save_latencies_to_config(cfg, Mock(), 42, 0)
    assert '\n   "AUDIO"' in path.read_text()
    assert not (tmp_path/'changed.json').exists()

@pytest.mark.parametrize('field,bad', [('enabled', 1), ('config_lock', 'true'), ('config_path', ''),
    ('config_path', 'bad\0path'), ('tmp_suffix', ''), ('tmp_suffix', '/bad'), ('tmp_suffix', '\\bad'),
    ('tmp_suffix', '\0'), ('json_indent', True), ('json_indent', 2.5), ('cooldown', True),
    ('cooldown', -1), ('cooldown', float('nan'))])
def test_direct_domains(field, bad):
    with pytest.raises(ValueError): LatencyPersistenceSettings(**{field: bad})

@pytest.mark.parametrize('section,key,bad', [('APP','CONFIG_TMP_SUFFIX',''), ('APP','CONFIG_PATH',''),
    ('APP','SAVE_CONFIG_COOLDOWN',-1), ('PERSIST','CONFIG_LOCK','unsupported')])
def test_invalid_sources_before_saver_mutex_and_files(section,key,bad):
    cfg = config({section: {key: bad}})
    assert any(section+'.'+key in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    runtime = RuntimeState()
    with patch.object(module.threading, 'Lock') as lock, patch('builtins.open') as opened:
        with pytest.raises(ValueError): module.LatencyConfigSaver(cfg, Mock(), runtime)
    lock.assert_not_called(); opened.assert_not_called()


def test_application_captures_final_save_policy(tmp_path):
    cfg, app, _ = make_app({'APP': {'CONFIG_PATH': str(tmp_path/'first.json')}})
    cfg._loader._file_data['APP']['CONFIG_PATH'] = str(tmp_path/'second.json')
    assert app._latency_config_settings.config_path == str(tmp_path/'first.json')
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        assert module.save_latencies_to_config(app._latency_config_settings, Mock(), 50, 4)
    assert not (tmp_path/'second.json').exists()


def test_precedence_overlay_expansion_and_restart_contract(tmp_path):
    cfg = config({'APP': {'JSON_INDENT': 3}}, ['--app-json-indent=4'])
    with patch.dict('os.environ', {'ASHA_APP_JSON_INDENT': '5'}): old = LatencyPersistenceSettings.from_config(cfg)
    assert old.json_indent == 5
    assert LatencyPersistenceSettings.from_config(cfg).json_indent == 4
    overlay = SessionConfig(cfg); overlay.set('APP.JSON_INDENT', 6)
    assert LatencyPersistenceSettings.from_config(overlay).json_indent == 6
    with pytest.raises(FrozenInstanceError): old.json_indent = 2
    with patch.dict('os.environ', {'HOME': str(tmp_path)}):
        expanded = LatencyPersistenceSettings(config_path='~/custom.json')
    assert expanded.config_path == str(tmp_path/'custom.json')
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key, _, _ in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

