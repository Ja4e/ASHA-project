"""pactl protocol profile (PactlProtocolSettings).

Keys: AUDIO.PACTL_LOAD_MODULE, PACTL_LIST_SHORT_SINKS, PACTL_LIST_SHORT_MODULES,
PACTL_GET_DEFAULT_SINK, PACTL_SET_DEFAULT_SINK, PACTL_GET_SINK_VOLUME,
PACTL_SET_SINK_VOLUME, MODULE_NULL_SINK, MODULE_LOOPBACK, MODULE_COMBINE_SINK,
the ten PACTL_SINK_PARAM_* names/suffixes and REGEX.VOLUME_PERCENT.
Every pactl call is intercepted at combiner.cached_cmd; no audio server is used.
"""
from asha_manager.config.keymap import rewrite_message
import dataclasses
import os
import re
from dataclasses import replace
from pathlib import Path
from unittest.mock import MagicMock, Mock, patch

import pytest

import asha_manager.audio.combiner as combiner
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import PactlProtocolSettings as Pactl
from test_lifecycle import _make_audio_settings, _make_combiner
from test_configuration_rewiring import force_fields

ROOT = Path(__file__).resolve().parents[1]
KEYS = [key for key, _attr in Pactl.CONFIG_KEYS.values() if key != 'AUDIO.PACTL_UNLOAD_MODULE']

# Every protocol field changed at once, so each argv position is attributable.
CUSTOM = dict(
    pactl_load_module=['lm', '--x'], pactl_unload_module=['um'],
    pactl_list_short_sinks=['ls', 'sinks'], pactl_list_short_modules=['ls', 'mods'],
    pactl_get_default_sink=['gds'], pactl_set_default_sink=['sds'],
    pactl_get_sink_volume=['gsv'], pactl_set_sink_volume=['ssv'],
    module_null_sink='m-null', module_loopback='m-loop', module_combine_sink='m-comb',
    pactl_sink_param_source='SRC', pactl_sink_param_sink='SNK', pactl_sink_param_latency_msec='LAT',
    pactl_sink_param_volume='VOL', pactl_sink_param_channel_map='MAP', pactl_sink_param_sink_name='NAME',
    pactl_sink_param_slaves='SLV', pactl_sink_param_description='DESC',
    pactl_sink_param_source_monitor_suffix='.mon', pactl_sink_param_volume_suffix='pct',
    volume_percent=r'level=(\d+)')


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


def config(data=None):
    return ConfigResolver(ConfigLoader({}, file_data=data or {}), DEFAULTS)


def custom_settings():
    settings = _make_audio_settings(0.5, 0.05)
    for name, value in CUSTOM.items():
        force_fields(settings, **{name: value})
    force_fields(settings, channel_map_left='rear-left,rear-left')
    return settings


class Recorder:
    def __init__(self, replies=None):
        self.calls, self.replies = [], dict(replies or {})

    def __call__(self, cmd, ttl=None, cmd_settings=None, **kw):
        self.calls.append(list(cmd))
        return self.replies.get(cmd[1], '17')


def sink(settings, channel='left'):
    lock = MagicMock()
    return combiner.Sink('s1', 'target1', 'Desc One', channel, 40, settings, Mock(), lock)


# --- profile ---------------------------------------------------------------

def test_registered_defaults_frozen_and_immutable():
    profile = Pactl.from_config(config())
    assert profile == Pactl.capture(_make_audio_settings(0.5, 0.05))
    assert profile.load_module == tuple(DEFAULTS['AUDIO']['PACTL_LOAD_MODULE'])
    assert isinstance(profile.list_short_sinks, tuple)
    assert profile.volume_percent.pattern == DEFAULTS['REGEX']['VOLUME_PERCENT']
    with pytest.raises(dataclasses.FrozenInstanceError):
        profile.module_loopback = 'x'
    assert Pactl.capture(profile) is profile
    assert ConfigValidator.validate(config(), CONFIG_SCHEMA) == []


def test_file_values_reach_the_profile():
    data = {'AUDIO': {'PACTL_LOAD_MODULE': ['lm'], 'MODULE_LOOPBACK': 'm-loop',
                      'PACTL_SINK_PARAM_SINK_NAME': 'NAME', 'PACTL_SINK_PARAM_VOLUME_SUFFIX': ''},
            'REGEX': {'VOLUME_PERCENT': r'v=(\d+)'}}
    profile = Pactl.from_config(config(data))
    assert (profile.load_module, profile.module_loopback, profile.param_sink_name, profile.volume_suffix) == \
        (('lm',), 'm-loop', 'NAME', '')
    assert profile.volume_percent.pattern == r'v=(\d+)'


def test_env_overrides_file():
    with patch.dict('os.environ', {'ASHA_AUDIO_MODULE_LOOPBACK': 'env-loop'}):
        assert Pactl.from_config(config({'AUDIO': {'MODULE_LOOPBACK': 'file-loop'}})).module_loopback == 'env-loop'


BAD = [
    ('pactl_load_module', []), ('pactl_load_module', ['']), ('pactl_load_module', 'load-module'),
    ('pactl_list_short_sinks', ['list', 'a\0b']), ('pactl_set_sink_volume', [3]),
    ('module_null_sink', 'module null'), ('module_loopback', ''), ('module_combine_sink', 'a=b'),
    ('pactl_sink_param_source', 'src='), ('pactl_sink_param_sink', ''), ('pactl_sink_param_latency_msec', 'lat msec'),
    ('pactl_sink_param_volume', None), ('pactl_sink_param_channel_map', 'map\n'),
    ('pactl_sink_param_sink_name', 'sink name'), ('pactl_sink_param_slaves', ''),
    ('pactl_sink_param_description', 'a b'),
    ('pactl_sink_param_source_monitor_suffix', ''), ('pactl_sink_param_source_monitor_suffix', '.mon itor'),
    ('pactl_sink_param_volume_suffix', ' %'), ('pactl_sink_param_volume_suffix', '123456789'),
    ('volume_percent', r'Volume: \d+%'), ('volume_percent', '('), ('volume_percent', 5),
]


@pytest.mark.parametrize('attr,value', BAD)
def test_invalid_values_rejected_with_key(attr, value):
    settings = _make_audio_settings(0.5, 0.05)
    force_fields(settings, **{attr: value})
    key = next(k for k, a in Pactl.CONFIG_KEYS.values() if a == attr)
    with pytest.raises(ValueError, match=re.escape(key)):
        Pactl.capture(settings)


@pytest.mark.parametrize('attr,value', [b for b in BAD if not (isinstance(b[1], str) and b[0].startswith('pactl_load')
                                                                or b[1] is None or b[1] == 5 or b[1] == [3])])
def test_invalid_values_fail_preflight_exactly_once(attr, value):
    key = next(k for k, a in Pactl.CONFIG_KEYS.values() if a == attr)
    section, option = key.split('.')
    errors = ConfigValidator.validate(config({section: {option: value}}), CONFIG_SCHEMA)
    assert sum(key in e for e in errors) == 1, errors


@pytest.mark.parametrize('key', [k for k in KEYS if '.PACTL_' in k and '_PARAM_' not in k])
def test_empty_subcommand_list_is_a_schema_error(key):
    section, option = key.split('.')
    errors = ConfigValidator.validate(config({section: {option: []}}), CONFIG_SCHEMA)
    assert errors == [rewrite_message(f'{key}: [] (list); expected nonempty command argv without NUL')]


def test_profile_only_rules_are_labelled():
    errors = ConfigValidator.validate(config({'AUDIO': {'MODULE_LOOPBACK': 'module loopback'}}), CONFIG_SCHEMA)
    assert errors == [rewrite_message('Pactl protocol: AUDIO.MODULE_LOOPBACK requires one token of letters, digits, "_", "." or "-"')]


def test_malformed_regex_reports_the_compile_error():
    settings = _make_audio_settings(0.5, 0.05)
    force_fields(settings, volume_percent='(unclosed')
    with pytest.raises(ValueError, match='REGEX.VOLUME_PERCENT is not a valid regular expression: missing'):
        Pactl.capture(settings)


def test_failed_conversion_rejected_not_defaulted():
    with pytest.raises(ValueError, match='AUDIO.PACTL_LOAD_MODULE'):
        Pactl.from_config(config({'AUDIO': {'PACTL_LOAD_MODULE': '[not json'}}))


def test_invalid_profile_refused_before_combiner_events():
    settings = _make_audio_settings(0.5, 0.05)
    force_fields(settings, module_loopback='bad module')
    with patch.object(combiner.threading, 'Event') as event, pytest.raises(ValueError, match='AUDIO.MODULE_LOOPBACK'):
        combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())
    event.assert_not_called()


# --- consumers (every argv position) -----------------------------------------

def test_null_sink_argv_uses_load_verb_module_and_param_names():
    rec = Recorder()
    with patch.object(combiner, 'cached_cmd', rec):
        assert sink(custom_settings()).create_null() == '17'
    assert rec.calls == [['pactl', 'lm', '--x', 'm-null', 'NAME=s1', 'sink_properties="DESC=\'Desc One\'"']]


@pytest.mark.parametrize('channel,mapping', [('left', ['MAP=rear-left,rear-left']), ('right', ['MAP=front-right,front-right']),
                                             ('both', [])])
def test_loopback_argv_uses_every_param_name_and_suffix(channel, mapping):
    rec = Recorder({'gsv': 'level=42'})
    with patch.object(combiner, 'cached_cmd', rec):
        owner = sink(custom_settings(), channel)
        owner.create_loopback()
    assert rec.calls[0] == ['pactl', 'gsv', 'target1']
    assert rec.calls[1] == ['pactl', 'lm', '--x', 'm-loop', 'SRC=s1.mon', 'SNK=target1', 'LAT=40',
                            'VOL=0x10000', *mapping]
    assert owner.orig_volume == '42'


def test_volume_restore_uses_regex_group_one_set_verb_and_suffix():
    rec = Recorder({'gsv': 'noise level=63 more'})
    with patch.object(combiner, 'cached_cmd', rec):
        owner = sink(custom_settings())
        owner.create_loopback(); owner.cleanup()
    assert ['pactl', 'ssv', 'target1', '63pct'] in rec.calls
    assert ['pactl', 'um', '17'] in rec.calls


def test_default_regex_ignores_custom_output_so_nothing_is_restored():
    rec = Recorder({'get-sink-volume': 'level=63'})
    with patch.object(combiner, 'cached_cmd', rec):
        owner = sink(_make_audio_settings(0.5, 0.05))
        owner.create_loopback(); owner.cleanup()
    assert owner.orig_volume is None and not any(c[1] == 'set-sink-volume' for c in rec.calls)


def test_combined_sink_argv_and_default_sink():
    rec = Recorder()
    settings = custom_settings()
    with patch.object(combiner, 'cached_cmd', rec):
        comb = combiner.CombinedSink('comb', ['s1', 's2'], 'All', settings, Mock(), MagicMock())
        comb.create()
    assert rec.calls[0] == ['pactl', 'lm', '--x', 'm-comb', 'NAME=comb', 'SLV=s1,s2', 'sink_properties="DESC=\'All\'"']
    assert rec.calls[1] == ['pactl', 'sds', 'comb']


def test_manager_uses_one_snapshot_for_default_sink_list_and_modules():
    manager = _make_combiner()
    manager._pactl = Pactl.capture(custom_settings())
    rec = Recorder({'gds': 'orig', 'ls': "1\ttarget1\n"})
    with patch.object(combiner, 'cached_cmd', rec):
        manager._save_default_sink(); manager._restore_default_sink()
        assert manager._wait_target('target1', 1.0, 0.01) is True
        manager.lock_manager.get_known_module_ids.return_value = ['5']
        manager._cleanup_owned_modules()
    assert rec.calls == [['pactl', 'gds'], ['pactl', 'sds', 'orig'], ['pactl', 'ls', 'sinks'], ['pactl', 'um', '5']]


def test_sinks_share_the_manager_snapshot_and_ignore_later_carrier_edits():
    settings = _make_audio_settings(0.5, 0.05)
    manager = combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())
    assert manager.sink1._pactl is manager._pactl is manager.sink2._pactl is manager.comb._pactl
    # Frozen tuple carrier: replace instead of append.
    force_fields(settings, pactl_load_module=settings.pactl_load_module + ('MUTATED',)); force_fields(settings, module_null_sink='changed')
    rec = Recorder()
    with patch.object(combiner, 'cached_cmd', rec):
        manager.sink1.create_null()
    assert rec.calls[0][1:3] == ['load-module', 'module-null-sink']


@pytest.mark.parametrize('param', ['sink_name', 'NAME'])
def test_zombie_cleanup_matches_the_configured_sink_name_argument(param):
    manager = _make_combiner()
    manager._pactl = replace(manager._pactl, param_sink_name=param)
    listing = f"9\tmodule-null-sink\t{param}=asha_null sink_properties=x\n10\tmodule-null-sink\tsink_name=other\n"
    rec = Recorder({'list': listing})
    manager.lock_manager.get_known_module_ids.return_value = []
    with patch.object(combiner, 'cached_cmd', rec):
        manager.cleanup_zombie_modules()
    assert rec.calls == [['pactl', 'list', 'short', 'modules'], ['pactl', 'unload-module', '9']]


def test_zombie_cleanup_ignores_other_argument_names():
    manager = _make_combiner()
    manager._pactl = replace(manager._pactl, param_sink_name='NAME')
    rec = Recorder({'list': "9\tmodule-null-sink\tsink_name=asha_null\n"})
    manager.lock_manager.get_known_module_ids.return_value = []
    with patch.object(combiner, 'cached_cmd', rec):
        manager.cleanup_zombie_modules()
    assert rec.calls == [['pactl', 'list', 'short', 'modules']]


# --- classification / sources ------------------------------------------------

@pytest.mark.parametrize('key', KEYS)
def test_keys_are_explicit_session_restart(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'


def test_combiner_no_longer_reads_protocol_fields_from_the_carrier():
    source = (ROOT / 'audio/combiner.py').read_text()
    assert not re.search(r'self\._settings\.(pactl_(?!cmd)|module_|volume_percent)', source)
    assert "r'sink_name" not in source

