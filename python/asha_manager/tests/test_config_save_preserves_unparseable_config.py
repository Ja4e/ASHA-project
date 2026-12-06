"""A latency save never overwrites a config file it cannot parse.

Only a missing or empty file starts fresh. Real files in tmp_path; the
user-facing path (LatencyConfigSaver.flush / __call__) is covered as well.
"""
import json
from unittest.mock import Mock, patch

import pytest
from test_configuration_rewiring import config

from asha_manager.config import config_save as module
from asha_manager.config.settings import LatencyPersistenceSettings
from asha_manager.core.state import RuntimeState

REPORTED = ('{\n  "APP": {"PRIMARY_DEVICES": ["My Hearing Device", "AudioStream Adapter"],},\n'
            '  "AUDIO": {"LAT1": 50, "LAT2": 4}\n}\n')


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def profile(path, **persist):
    return LatencyPersistenceSettings.from_config(
        config({'APP': {'CONFIG_PATH': str(path)}, 'PERSIST': {'LATENCIES_ENABLED': True, **persist}}))


@pytest.mark.parametrize('locking', [False, True])
@pytest.mark.parametrize('content', [
    REPORTED,                                   # trailing comma (the reported repro)
    '{"AUDIO": {"LAT1": 50, "LAT2": 4}',        # truncated mid-edit
    '{"APP": {"PRIMARY_DEVICES": ["A"]}} x',    # trailing garbage
])
def test_unparseable_config_is_left_byte_identical(tmp_path, content, locking):
    path = tmp_path / 'config.json'
    path.write_bytes(content.encode())
    logger = Mock()
    assert module.save_latencies_to_config(profile(path, CONFIG_LOCK=locking), logger, 120, 130) is False
    assert path.read_bytes() == content.encode()
    assert not (tmp_path / ('config.json' + profile(path).tmp_suffix)).exists()
    logger.error.assert_called_once()
    message, logged_path, _exc = logger.error.call_args.args
    assert 'not valid JSON' in message and 'file left unchanged' in message and logged_path == str(path)
    logger.config.assert_not_called()


@pytest.mark.parametrize('content', ['[1, 2]', '"text"', '7', 'null',
                                     '{"AUDIO": 5}', '{"AUDIO": [50, 4]}', '{"AUDIO": "x"}'])
def test_non_object_config_or_audio_section_is_left_unchanged(tmp_path, content):
    path = tmp_path / 'config.json'
    path.write_text(content)
    logger = Mock()
    assert module.save_latencies_to_config(profile(path), logger, 120, 130) is False
    assert path.read_text() == content
    logger.error.assert_called_once()
    assert 'not an object' in logger.error.call_args.args[0]


@pytest.mark.parametrize('content', ['', '   \n\t'])
def test_empty_file_starts_fresh(tmp_path, content):
    path = tmp_path / 'config.json'
    path.write_text(content)
    assert module.save_latencies_to_config(profile(path), Mock(), 120, 130) is True
    assert json.loads(path.read_text()) == {'AUDIO': {'LATENCY': {'LAT1': 120, 'LAT2': 130}}}


def test_missing_file_starts_fresh(tmp_path):
    path = tmp_path / 'sub' / 'config.json'
    assert module.save_latencies_to_config(profile(path), Mock(), 120, 130) is True
    assert json.loads(path.read_text()) == {'AUDIO': {'LATENCY': {'LAT1': 120, 'LAT2': 130}}}


def test_valid_config_keeps_every_other_key(tmp_path):
    path = tmp_path / 'config.json'
    data = {'APP': {'PRIMARY_DEVICES': ['A', 'B']}, 'AUDIO': {'LAT1': 50, 'LAT2': 4, 'OTHER': 1}, 'X': [1]}
    path.write_text(json.dumps(data))
    assert module.save_latencies_to_config(profile(path), Mock(), 120, 130) is True
    # the legacy AUDIO.LAT1/LAT2 are replaced by the canonical AUDIO.LATENCY pair; everything else is kept
    data['AUDIO'] = {'OTHER': 1, 'LATENCY': {'LAT1': 120, 'LAT2': 130}}
    assert json.loads(path.read_text()) == data


def test_user_save_on_a_broken_file_fails_and_does_not_consume_the_cooldown(tmp_path):
    path = tmp_path / 'config.json'
    path.write_text(REPORTED)
    cfg = config({'APP': {'CONFIG_PATH': str(path), 'SAVE_CONFIG_COOLDOWN': 60}})
    runtime = RuntimeState()
    runtime.set_latencies(120, 130)
    saver = module.LatencyConfigSaver(cfg, Mock(), runtime)
    assert saver.flush() is False                  # GTK Apply/Reset path
    assert saver() is False and saver._last_saved is None
    assert path.read_text() == REPORTED
    path.write_text(REPORTED.replace('],}', ']}'))  # the user fixes the typo
    assert saver() is True                         # not throttled by the failed attempts
    assert json.loads(path.read_text())['AUDIO'] == {'LATENCY': {'LAT1': 120, 'LAT2': 130}}
    assert json.loads(path.read_text())['APP']['PRIMARY_DEVICES'] == ["My Hearing Device", 'AudioStream Adapter']

