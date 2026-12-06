"""Combiner timing consumers with mocked audio commands and fake time."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.config.settings import AudioTimingSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.audio import combiner as module
from test_lifecycle import _make_combiner, _make_audio_settings
from test_configuration_rewiring import config, bootstrap_settings
from test_bluetooth_startup import Clock
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def owner(values):
    settings = _make_audio_settings(.4, .03)
    for name, value in values.items(): force_fields(settings, **{name: value})
    with patch('test_lifecycle._make_audio_settings', return_value=settings):
        result = _make_combiner()
    for name in values: force_fields(settings, **{name: 99})
    return result


def test_start_passes_cached_wait_and_poll_to_real_wait_consumer():
    audio = owner({'sink_wait_timeout': .13, 'sink_poll_interval': .04})
    audio._cleanup_owned_modules = Mock()
    clock = Clock()
    with patch.object(module, 'cached_cmd', return_value=''), patch.object(module.time, 'monotonic', side_effect=clock.now), patch.object(module.time, 'sleep', side_effect=clock.sleep) as sleep:
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
            assert audio.start() is False
    assert [c.args[0] for c in sleep.call_args_list] == [.04] * 4
    assert clock.t == pytest.approx(.16)  # Existing un-clipped final sleep preserved.


def test_stop_joins_with_cached_budget():
    audio = owner({'join_timeout': .27})
    audio._running = True
    worker = Mock(); audio._thread = worker
    audio.comb = Mock(); audio.sink1 = Mock(); audio.sink2 = Mock()
    audio._restore_default_sink = Mock()
    audio.stop()
    worker.join.assert_called_once_with(timeout=.27)


def test_default_sink_query_uses_captured_ttl():
    audio = owner({'default_sink_ttl': 7})
    with patch.object(module, 'cached_cmd', return_value='original') as command:
        audio._save_default_sink()
    assert command.call_args.kwargs['ttl'] == 7
    assert audio._orig_default_sink == 'original'

@pytest.mark.parametrize('now,cleanup', [(1.9, False), (2.1, True)])
def test_monitor_cache_sleep_and_zombie_threshold(now, cleanup):
    audio = owner({'sink_ttl': .73, 'monitor_interval': .17, 'zombie_cleanup_interval': 2.0})
    audio.cleanup_zombie_modules = Mock()
    with patch.object(module, 'cached_cmd', return_value='') as command, patch.object(module.time, 'monotonic', return_value=now), patch.object(module.time, 'sleep', side_effect=lambda seconds: audio._stop.set()) as sleep:
        audio._monitor()
    assert command.call_args.kwargs['ttl'] == .73
    sleep.assert_called_once_with(.17)
    assert audio.cleanup_zombie_modules.called is cleanup

@pytest.mark.parametrize('field', list(AudioTimingSettings.CONFIG_KEYS))
@pytest.mark.parametrize('bad', [True, float('nan'), -1])
def test_invalid_direct_profile_before_events(field, bad):
    settings = _make_audio_settings(.4, .03)
    force_fields(settings, **{field: bad})
    with patch.object(module.threading, 'Event') as event:
        with pytest.raises(ValueError): module.AudioCombinerManager(Mock(), settings, Mock())
    event.assert_not_called()

@pytest.mark.parametrize('key,bad', [('ZOMBIE_CLEANUP_INTERVAL', -1), ('ZOMBIE_CLEANUP_INTERVAL', 'inf'),
    ('DEFAULT_SINK_TTL', -1), ('MONITOR_INTERVAL', 'random:-1,1'), ('SINK_WAIT_TIMEOUT', 'choice:1,-1')])
def test_preflight_validates_domains_without_random_sample(key, bad):
    cfg = config({'AUDIO': {key: bad}, 'PL': {'COOLDOWN': 1}})
    with patch('asha_manager.config.loader.random.uniform', side_effect=AssertionError('sampled preflight')):
        assert any('AUDIO.' + key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


def test_wrappers_sample_once_at_bootstrap_and_capture_does_not_resample():
    data = {name.upper(): 'random:1.1,1.9' for name in ('monitor_interval', 'sink_wait_timeout', 'sink_poll_interval', 'sink_ttl', 'join_timeout')}
    cfg = config({'AUDIO': data})
    with patch('asha_manager.config.loader.random.uniform', return_value=1.25) as sample:
        settings = bootstrap_settings('audio_settings', cfg)
        before = sample.call_count
        profile = AudioTimingSettings.capture(settings)
        assert sample.call_count == before == 5
    assert profile.monitor_interval == 1.25
    with pytest.raises(FrozenInstanceError): profile.sink_ttl = 2


def test_precedence_overlay_and_classification():
    cfg = config({'AUDIO': {'MONITOR_INTERVAL': 3}}, ['--audio-monitor-interval=2'])
    with patch.dict('os.environ', {'ASHA_AUDIO_MONITOR_INTERVAL': '1'}):
        old = AudioTimingSettings.capture(bootstrap_settings('audio_settings', cfg))
    assert old.monitor_interval == 1
    assert bootstrap_settings('audio_settings', cfg).monitor_interval == 2
    overlay = SessionConfig(cfg); overlay.set('AUDIO.MONITOR_INTERVAL', 4)
    assert AudioTimingSettings.capture(bootstrap_settings('audio_settings', overlay)).monitor_interval == 4
    assert old.monitor_interval == 1
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'
    assert handler.classify('AUDIO.LAT1') == handler.classify('AUDIO.LAT2') == 'live'

