"""Audio topology profile (AudioTopologySettings).

Keys: AUDIO.SINK1, SINK2, COMB, TARGET1, TARGET2, DESC1, DESC2, DESC3, CHAN1,
CHAN2, LOOPBACK_VOLUME, CHANNEL_MAP_LEFT, CHANNEL_MAP_RIGHT.
pactl calls are intercepted at combiner.cached_cmd; the server-side argument
parsing is modelled by small ports of PulseAudio pa_modargs/pa_proplist and
PipeWire module_args_add_props (module-protocol-pulse/module.c).
"""
from asha_manager.config.keymap import rewrite_message
import dataclasses
import os
import re
from dataclasses import asdict
from pathlib import Path
from unittest.mock import MagicMock, Mock, patch

import pytest

import asha_manager.audio.combiner as combiner
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import AudioTopologySettings as Topology
from test_lifecycle import _make_audio_settings
from test_configuration_rewiring import force_fields

ROOT = Path(__file__).resolve().parents[1]
KEYS = list(Topology.CONFIG_KEYS.values())


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


def config(data=None):
    return ConfigResolver(ConfigLoader({}, file_data=data or {}), DEFAULTS)


def base():
    return Topology.capture(_make_audio_settings(0.5, 0.05))


def variant(**changes):
    return Topology(**{**asdict(base()), **changes})


class Recorder:
    def __init__(self, replies=None):
        self.calls, self.replies = [], dict(replies or {})

    def __call__(self, cmd, ttl=None, cmd_settings=None, **kw):
        self.calls.append(list(cmd))
        return self.replies.get(cmd[1], '17')


def manager(**changes):
    settings = _make_audio_settings(0.5, 0.05)
    for name, value in changes.items():
        force_fields(settings, **{name: value})
    return combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())


# --- server argument parsers (ported for evidence) ----------------------------

def pa_modargs(args):
    """PulseAudio pa_modargs parse(): None on failure, else {key: unescaped value}."""
    out, state, key, value = {}, 'WS', '', ''
    for ch in args:
        if state == 'WS':
            if ch == '=':
                return None
            if not ch.isspace():
                key, state = ch, 'KEY'
        elif state == 'KEY':
            if ch == '=':
                state, value = 'VS', ''
            elif ch.isspace():
                return None
            else:
                key += ch
        elif state == 'VS':
            if ch in '\'"':
                state, quote = 'Q', ch
            elif ch.isspace():
                out[key], state = '', 'WS'
            else:
                state, value = 'SIMPLE', ch
        elif state == 'SIMPLE':
            if ch.isspace():
                out[key], state = value, 'WS'
            else:
                value += ch
        elif state == 'Q':
            if ch == quote:
                out[key], state = value, 'WS'
            else:
                value += ch
    if state == 'VS':
        out[key] = ''
    elif state == 'SIMPLE':
        out[key] = value
    elif state != 'WS':
        return None
    return out


def pw_module_args(text):
    """PipeWire module_args_add_props(): stops at a chunk without '='."""
    out, p = {}, 0
    while p < len(text):
        while p < len(text) and text[p].isspace():
            p += 1
        e = text.find('=', p)
        if e < 0:
            break
        key, p = text[p:e], e + 1
        f = ' '
        if p < len(text) and text[p] in '"\'':
            f, p = text[p], p + 1
        value = ''
        while p < len(text) and text[p] != f:
            if text[p] == '\\':
                p += 1
                if p >= len(text):
                    break
            value += text[p]
            p += 1
        if p < len(text):
            p += 1
        out[key] = value
    return out


def pactl_join(argv):
    return ' '.join(argv)  # pactl.c load-module: sprintf("%s%s", " ", argv[i])


def description_on_pulseaudio(argument):
    outer = pa_modargs(pactl_join(['sink_name=x', argument]))
    if outer is None:
        return None
    inner = pa_modargs(outer['sink_properties'])  # pa_proplist_from_string: same quoting rules
    return None if inner is None else inner.get('device.description')


def description_on_pipewire(argument):
    outer = pw_module_args(pactl_join(['sink_name=x', argument]))
    return pw_module_args(outer['sink_properties']).get('device.description')


@pytest.mark.parametrize('description', ['ASHA Null', 'Combined', 'Left  ear (ASHA) 100%', 'x=y'])
def test_quoted_description_survives_both_servers(description):
    argument = combiner.description_property('device.description', description)
    assert description_on_pulseaudio(argument) == description
    assert description_on_pipewire(argument) == description


def test_old_unquoted_description_failed_on_pulseaudio_and_was_cut_on_pipewire():
    old = 'sink_properties=device.description=ASHA Null'
    assert description_on_pulseaudio(old) is None
    assert description_on_pipewire(old) == 'ASHA'


# --- profile ------------------------------------------------------------------

def test_registered_defaults_frozen_and_immutable():
    profile = Topology.from_config(config())
    assert profile.loopback_volume == '' == DEFAULTS['AUDIO']['LOOPBACK_VOLUME']
    assert (profile.sink1, profile.comb, profile.desc1) == ('asha_null', 'combined_asha', 'ASHA Null')
    with pytest.raises(dataclasses.FrozenInstanceError):
        profile.sink1 = 'x'
    assert Topology.capture(profile) is profile
    assert ConfigValidator.validate(config(), CONFIG_SCHEMA) == []


def test_real_world_pipewire_names_accepted_from_file():
    data = {'AUDIO': {'SINK1': 'sink_asha', 'SINK2': 'sink_bt', 'COMB': 'sink_combined',
                      'TARGET1': 'asha_16450405641617933895', 'TARGET2': 'bluez_output.0A_0B_0C_0D_0E_2D.1',
                      'DESC1': 'ASHA_Sink', 'DESC3': 'Combined Sink', 'CHAN1': 'left',
                      'LOOPBACK_VOLUME': '0x10000', 'CHANNEL_MAP_LEFT': 'mono'}}
    profile = Topology.from_config(config(data))
    assert (profile.target2, profile.desc3, profile.chan1, profile.loopback_volume, profile.channel_map_left) == \
        ('bluez_output.0A_0B_0C_0D_0E_2D.1', 'Combined Sink', 'left', '0x10000', 'mono')
    assert ConfigValidator.validate(config(data), CONFIG_SCHEMA) == []


def test_env_overrides_file():
    with patch.dict('os.environ', {'ASHA_AUDIO_TARGET1': 'env_sink'}):
        assert Topology.from_config(config({'AUDIO': {'TARGET1': 'file_sink'}})).target1 == 'env_sink'


def test_empty_environment_value_restores_omitted_volume():
    with patch.dict('os.environ', {'ASHA_AUDIO_LOOPBACK_VOLUME': ''}):
        assert Topology.from_config(config({'AUDIO': {'LOOPBACK_VOLUME': '0x10000'}})).loopback_volume == ''


BAD = [
    ('sink1', ''), ('sink1', 'my sink'), ('sink1', 'a,b'), ('sink1', 'a=b'), ('sink1', 'x' * 129), ('sink1', 5),
    ('sink2', 'bt null'), ('sink2', 'caf\u00e9'), ('comb', ''), ('comb', 'comb"x'),
    ('target1', ''), ('target1', 'a b'), ('target1', "a'b"), ('target1', 'a\\b'), ('target1', 'a\tb'),
    ('target1', 'x' * 256), ('target2', 'a"b'), ('target2', None),
    ('desc1', ''), ('desc1', '   '), ('desc1', "Bob's"), ('desc1', 'a"b'), ('desc1', 'a\\b'), ('desc1', 'a\nb'),
    ('desc2', 'x' * 129), ('desc3', ''),
    ('chan1', 'mono'), ('chan1', 'Left'), ('chan1', ''), ('chan2', 'stereo'), ('chan2', None),
    ('loopback_volume', '100 %'), ('loopback_volume', 'x' * 17), ('loopback_volume', "'1'"), ('loopback_volume', None),
    ('channel_map_left', ''), ('channel_map_left', 'Front-Left'), ('channel_map_left', 'front-left,'),
    ('channel_map_left', 'front left'), ('channel_map_right', ','.join(['mono'] * 33)),
]


@pytest.mark.parametrize('field,value', BAD)
def test_invalid_values_rejected_with_key(field, value):
    with pytest.raises(ValueError, match=re.escape(Topology.CONFIG_KEYS[field])):
        variant(**{field: value})


GOOD = [
    ('sink1', 'a'), ('sink1', 'x' * 128), ('target1', 'alsa_output.pci-0000:00:1f.3.analog-stereo'),
    ('target1', 'x' * 255), ('desc1', 'x' * 128), ('desc1', 'Left ear (ASHA) 100%'),
    ('chan1', 'left'), ('chan2', 'right'), ('loopback_volume', ''), ('loopback_volume', '65536'),
    ('loopback_volume', '100%'), ('loopback_volume', '-3dB'), ('channel_map_left', 'mono'),
    ('channel_map_right', ','.join(['aux0'] * 32)),
]


@pytest.mark.parametrize('field,value', GOOD)
def test_boundary_values_accepted(field, value):
    assert getattr(variant(**{field: value}), field) == value


@pytest.mark.parametrize('changes,message', [
    ({'sink2': 'asha_null'}, 'AUDIO.SINK2 must differ from AUDIO.SINK1'),
    ({'comb': 'asha_null'}, 'AUDIO.COMB must differ from AUDIO.SINK1'),
    ({'comb': 'bt_null'}, 'AUDIO.COMB must differ from AUDIO.SINK2'),
    ({'sink1': 'asha_sink'}, 'AUDIO.SINK1 must differ from AUDIO.TARGET1'),
    ({'sink1': 'bt_sink'}, 'AUDIO.SINK1 must differ from AUDIO.TARGET1 and AUDIO.TARGET2'),
    ({'sink2': 'asha_sink'}, 'AUDIO.SINK2 must differ'),
    ({'comb': 'bt_sink'}, 'AUDIO.COMB must differ'),
    ({'target2': 'asha_null'}, 'AUDIO.SINK1 must differ'),
])
def test_created_names_distinct_and_never_a_target(changes, message):
    with pytest.raises(ValueError, match=re.escape(message)):
        variant(**changes)


def test_equal_targets_are_allowed():
    assert variant(target2='asha_sink').target2 == 'asha_sink'


PREFLIGHT = [(f, v) for f, v in BAD if isinstance(v, str) and not f.startswith('chan')]


@pytest.mark.parametrize('field,value', PREFLIGHT)
def test_invalid_values_fail_preflight_exactly_once(field, value):
    key = Topology.CONFIG_KEYS[field]
    section, option = key.split('.')
    errors = ConfigValidator.validate(config({section: {option: value}}), CONFIG_SCHEMA)
    assert sum(key in e for e in errors) == 1, errors
    assert errors[0].startswith('Audio topology: ')


@pytest.mark.parametrize('key', ['AUDIO.CHAN1', 'AUDIO.CHAN2'])
def test_channel_choice_is_a_schema_error_reported_once(key):
    errors = ConfigValidator.validate(config({'AUDIO': {key.split('.')[1]: 'mono'}}), CONFIG_SCHEMA)
    assert errors == [rewrite_message(f"{key}: 'mono' (str); expected one of ['both', 'left', 'right']")]


def test_non_string_type_reported_once_by_schema():
    errors = ConfigValidator.validate(config({'AUDIO': {'SINK1': 5}}), CONFIG_SCHEMA)
    assert len(errors) == 1 and errors[0].startswith('AUDIO.SINK1:')


def test_distinctness_failure_reaches_preflight():
    errors = ConfigValidator.validate(config({'AUDIO': {'COMB': 'bt_sink'}}), CONFIG_SCHEMA)
    assert errors == [rewrite_message('Audio topology: AUDIO.COMB must differ from AUDIO.TARGET1 and AUDIO.TARGET2 '
                                      '(a loopback into its own sink would feed back)')]


def test_invalid_topology_refused_before_combiner_events():
    settings = _make_audio_settings(0.5, 0.05)
    force_fields(settings, desc1="Bob's")
    with patch.object(combiner.threading, 'Event') as event, pytest.raises(ValueError, match='AUDIO.DESC1'):
        combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())
    event.assert_not_called()


# --- consumers ------------------------------------------------------------------

def test_manager_builds_every_sink_from_the_snapshot():
    audio = manager(sink1='n1', sink2='n2', comb='all', target1='t1', target2='t2',
                    desc1='D one', desc2='D two', desc3='D all', chan1='left', chan2='right')
    assert (audio.sink1.name, audio.sink1.target, audio.sink1.desc, audio.sink1.channel) == ('n1', 't1', 'D one', 'left')
    assert (audio.sink2.name, audio.sink2.target, audio.sink2.desc, audio.sink2.channel) == ('n2', 't2', 'D two', 'right')
    assert (audio.comb.name, audio.comb.slaves, audio.comb.desc) == ('all', ['n1', 'n2'], 'D all')
    assert audio.sink1._topology is audio._topology is audio.sink2._topology


def test_null_and_combined_sink_argv_quote_descriptions():
    audio = manager(desc1='ASHA Null', desc3='Both ears')
    rec = Recorder()
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink1.create_null(); audio.comb.create()
    assert rec.calls[0][-1] == 'sink_properties="device.description=\'ASHA Null\'"'
    assert rec.calls[1][-2:] == ['slaves=asha_null,bt_null', 'sink_properties="device.description=\'Both ears\'"']
    assert description_on_pulseaudio(rec.calls[0][-1]) == 'ASHA Null'


@pytest.mark.parametrize('channel,expected', [('left', ['channel_map=mono,mono']),
                                              ('right', ['channel_map=rear-right,rear-right']), ('both', [])])
def test_loopback_uses_configured_channel_maps(channel, expected):
    audio = manager(chan1=channel, channel_map_left='mono,mono', channel_map_right='rear-right,rear-right')
    rec = Recorder({'get-sink-volume': ''})
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink1.create_loopback()
    loopback = rec.calls[-1]
    assert loopback[:4] == ['pactl', 'load-module', 'module-loopback', 'source=asha_null.monitor']
    assert [a for a in loopback if a.startswith('channel_map=')] == expected


@pytest.mark.parametrize('volume,expected', [('', []), ('0x10000', ['volume=0x10000']), ('80%', ['volume=80%'])])
def test_loopback_volume_argument_only_when_configured(volume, expected):
    audio = manager(loopback_volume=volume)
    rec = Recorder({'get-sink-volume': ''})
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink2.create_loopback()
    assert [a for a in rec.calls[-1] if a.startswith('volume=')] == expected
    assert rec.calls[-1][4:6] == ['sink=bt_sink', 'latency_msec=0']


def test_registered_default_sends_no_volume_argument():
    settings = _make_audio_settings(0.5, 0.05)
    force_fields(settings, loopback_volume=DEFAULTS['AUDIO']['LOOPBACK_VOLUME'])
    audio = combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())
    rec = Recorder({'get-sink-volume': ''})
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink1.create_loopback()
    assert not any(a.startswith('volume') for a in rec.calls[-1])


def test_later_carrier_edits_do_not_reach_the_sinks():
    settings = _make_audio_settings(0.5, 0.05)
    audio = combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())
    force_fields(settings, loopback_volume='5'); force_fields(settings, channel_map_left='changed'); force_fields(settings, sink1='changed')
    audio.sink1.channel = 'left'
    rec = Recorder({'get-sink-volume': ''})
    with patch.object(combiner, 'cached_cmd', rec):
        audio.sink1.create_loopback()
    assert 'volume=0x10000' in rec.calls[-1] and 'channel_map=front-left,front-left' in rec.calls[-1]
    assert audio.sink1.name == 'asha_null'


def test_standalone_sink_captures_its_own_snapshot():
    settings = _make_audio_settings(0.5, 0.05)
    owner = combiner.Sink('s', 't', 'D', 'right', 5, settings, Mock(), MagicMock())
    force_fields(settings, channel_map_right='changed')
    rec = Recorder({'get-sink-volume': ''})
    with patch.object(combiner, 'cached_cmd', rec):
        owner.create_loopback()
    assert 'channel_map=front-right,front-right' in rec.calls[-1]


def test_short_sink_names_are_exact_column_two():
    listing = "1\tasha_null\tmodule-null-sink.c\n2\tasha_sink_extra\tx\nbad line\n3\t bt_sink \ty\n"
    assert combiner.short_sink_names(listing) == {'asha_null', 'asha_sink_extra', 'bt_sink'}
    assert combiner.short_sink_names(None) == set() == combiner.short_sink_names('')


@pytest.mark.parametrize('listing,found', [("1\tasha_sink\tx\n", True), ("1\tasha_sink_extra\tx\n", False),
                                           ("1\tnot_asha_sink\tx\n", False)])
def test_wait_target_matches_exact_name(listing, found):
    audio = manager()
    with patch.object(combiner, 'cached_cmd', return_value=listing), patch.object(combiner.time, 'sleep'), \
            patch.object(combiner.time, 'monotonic', side_effect=[0, 0, 0, 5, 5]):
        assert audio._wait_target('asha_sink', 1.0, 0.1) is found


@pytest.mark.parametrize('listing,created', [
    ("1\tasha\tnull\n", True),
    ("1\tasha_null\tnull\n2\tbt_null\tnull\n", False),  # target 'asha' is only a substring of our own sink
])
def test_monitor_uses_exact_target_names(listing, created):
    audio = manager(target1='asha', target2='bt_real')
    audio.sink1.create_loopback = Mock(return_value='9'); audio.sink2.create_loopback = Mock()
    audio.cleanup_zombie_modules = Mock()
    with patch.object(combiner, 'cached_cmd', return_value=listing), \
            patch.object(combiner.time, 'sleep', side_effect=lambda s: audio._stop.set()):
        audio._monitor()
    assert audio.sink1.create_loopback.called is created
    audio.sink2.create_loopback.assert_not_called()


# --- classification / sources ---------------------------------------------------

@pytest.mark.parametrize('key', KEYS)
def test_keys_are_explicit_session_restart(key):
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(key) == 'session_restart'


def test_combiner_reads_topology_only_from_the_snapshot():
    source = (ROOT / 'audio/combiner.py').read_text()
    assert not re.search(r'settings\.(sink[12]|target[12]|desc[123]|comb|chan[12]|loopback_volume|channel_map_)\b',
                         source)
    assert 'sinks = short_sink_names(sinks)' in source

