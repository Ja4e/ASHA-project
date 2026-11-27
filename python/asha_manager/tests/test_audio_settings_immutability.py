"""AudioSettings frozen; the pactl executable captured once.

AudioCombinerManager already captured its timing, protocol, topology and
latency profiles. The pactl executable was the exception: Sink and
CombinedSink re-read it from the carrier for every command and nothing
validated it on the combiner path. It is now validated once with the rule the
lock cleanup already used, and the manager hands the same value to its sinks.
"""
import dataclasses
from dataclasses import FrozenInstanceError
from unittest.mock import MagicMock, Mock, patch

import pytest

import asha_manager.audio.combiner as combiner
from asha_manager.config.settings import AudioCleanupSettings, AudioSettings
from test_configuration_rewiring import bootstrap_settings, config, force_fields
from test_lifecycle import _make_audio_settings

FIELDS = tuple(f.name for f in dataclasses.fields(AudioSettings))
LIST_FIELDS = tuple(f.name for f in dataclasses.fields(AudioSettings) if 'list' in str(f.type))
BAD_PACTL = ('', 'pa\0ctl', 5, None, ['pactl'])


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


class Recorder:
    def __init__(self):
        self.calls = []

    def __call__(self, cmd, ttl=None, cmd_settings=None, **kw):
        self.calls.append(list(cmd))
        return '17'


def carrier(data=None):
    return bootstrap_settings('audio_settings', config(data))


def manager(settings):
    return combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())


def sink(settings, **kw):
    return combiner.Sink('asha_null', 'asha_sink', 'ASHA Null', 'both', 34, settings, Mock(), MagicMock(), **kw)


# --- carrier ------------------------------------------------------------------

def test_declared_frozen_with_slots():
    assert AudioSettings.__dataclass_params__.frozen
    assert hasattr(AudioSettings, '__slots__')
    assert len(FIELDS) == 46
    assert len(LIST_FIELDS) == 8


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_bootstrap_carrier_holds_no_mutable_collections():
    settings = carrier()
    for name in LIST_FIELDS:
        assert isinstance(getattr(settings, name), tuple), name
    for name in FIELDS:
        assert not isinstance(getattr(settings, name), (list, dict, set)), name


def test_source_list_edits_do_not_reach_the_carrier():
    cfg = config({'AUDIO': {'PACTL_LOAD_MODULE': ['load-module']}})
    settings = bootstrap_settings('audio_settings', cfg)
    cfg._loader._file_data['AUDIO']['PACTL_LOAD_MODULE'].append('late')
    assert settings.pactl_load_module == ('load-module',)


def test_equal_carriers_compare_equal_and_hash():
    # Several timing defaults are "random:a,b" wrappers drawn once per
    # resolution, so compare a carrier with a copy of itself.
    settings = carrier()
    assert dataclasses.replace(settings) == settings
    assert hash(dataclasses.replace(settings)) == hash(settings)


# --- pactl executable -----------------------------------------------------------

def test_configured_pactl_reaches_every_command():
    audio = manager(carrier({'AUDIO': {'PACTL_CMD': '/opt/pa/bin/pactl'}}))
    assert audio._pactl_cmd == '/opt/pa/bin/pactl'
    assert audio.sink1._pactl_cmd == audio.sink2._pactl_cmd == audio.comb._pactl_cmd == '/opt/pa/bin/pactl'
    rec = Recorder()
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink1.create_null()
        audio.comb.create()
    assert rec.calls and all(call[0] == '/opt/pa/bin/pactl' for call in rec.calls)


def test_forced_carrier_write_cannot_reach_sink_commands():
    settings = _make_audio_settings(0.5, 0.05)
    audio = manager(settings)
    force_fields(settings, pactl_cmd='changed')
    rec = Recorder()
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink1.create_null()
        audio.sink2.create_null()
        audio.comb.create()
    assert len(rec.calls) >= 3 and {call[0] for call in rec.calls} == {'pactl'}


def test_direct_sink_captures_at_construction():
    settings = _make_audio_settings(0.5, 0.05)
    owner = sink(settings)
    force_fields(settings, pactl_cmd='changed')
    rec = Recorder()
    with patch.object(combiner, 'cached_cmd', rec):
        owner.create_null()
    assert rec.calls[0][0] == 'pactl'


def test_explicit_pactl_argument_wins_over_the_carrier():
    owner = sink(_make_audio_settings(0.5, 0.05), pactl_cmd='/x/pactl')
    assert owner._pactl_cmd == '/x/pactl'


@pytest.mark.parametrize('value', BAD_PACTL)
def test_invalid_pactl_refused_before_combiner_events(value):
    settings = dataclasses.replace(_make_audio_settings(0.5, 0.05), pactl_cmd=value)
    with patch.object(combiner.threading, 'Event') as event, \
            pytest.raises(ValueError, match='AUDIO.PACTL_CMD must be a nonempty executable without NUL'):
        manager(settings)
    event.assert_not_called()


@pytest.mark.parametrize('value', [v for v in BAD_PACTL if v is not None])
def test_invalid_pactl_refused_by_direct_sinks(value):
    with pytest.raises(ValueError, match='AUDIO.PACTL_CMD'):
        sink(_make_audio_settings(0.5, 0.05), pactl_cmd=value)
    with pytest.raises(ValueError, match='AUDIO.PACTL_CMD'):
        combiner.CombinedSink('c', ['a', 'b'], 'C', _make_audio_settings(0.5, 0.05), Mock(), MagicMock(),
                              pactl_cmd=value)


def test_rule_is_shared_with_lock_cleanup():
    assert AudioCleanupSettings.check_pactl_cmd('pactl') == 'pactl'
    for value in BAD_PACTL:
        with pytest.raises(ValueError, match='AUDIO.PACTL_CMD must be a nonempty executable without NUL'):
            AudioCleanupSettings.check_pactl_cmd(value)
    with pytest.raises(ValueError, match='AUDIO.PACTL_CMD'):
        AudioCleanupSettings(pactl_cmd='')


def test_no_sink_reads_the_carrier_executable():
    source = combiner.__loader__.get_source(combiner.__name__)
    assert 'self._settings.pactl_cmd' not in source


def test_manager_validates_before_building_any_sink():
    settings = dataclasses.replace(_make_audio_settings(0.5, 0.05), pactl_cmd='')
    with patch.object(combiner, 'Sink') as sink_cls, patch.object(combiner, 'CombinedSink') as comb_cls, \
            pytest.raises(ValueError, match='AUDIO.PACTL_CMD'):
        manager(settings)
    sink_cls.assert_not_called()
    comb_cls.assert_not_called()


def test_manager_passes_its_captured_executable_to_every_sink():
    seen = []
    real_sink, real_comb = combiner.Sink, combiner.CombinedSink

    def record(cls):
        def build(*args, **kwargs):
            seen.append((cls.__name__, kwargs.get('pactl_cmd')))
            return cls(*args, **kwargs)
        return build

    with patch.object(combiner, 'Sink', record(real_sink)), patch.object(combiner, 'CombinedSink', record(real_comb)):
        audio = manager(carrier({'AUDIO': {'PACTL_CMD': '/opt/pactl'}}))
    assert seen == [('Sink', '/opt/pactl'), ('Sink', '/opt/pactl'), ('CombinedSink', '/opt/pactl')]
    assert audio._pactl_cmd == '/opt/pactl'

