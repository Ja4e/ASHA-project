"""AshaMonitorSettings frozen.

AshaMonitor already captured every field into validated profiles at
construction: recovery events, readiness watchdog, restart suppression, reader
timing and the stream parser. The carrier is now frozen, so that snapshot
contract is also enforced structurally. These tests pin down three things:
every field has a capturing profile, nothing reads the carrier after
construction, and the carrier holds only scalars.
"""
import dataclasses
from dataclasses import FrozenInstanceError
from unittest.mock import patch

import pytest

from asha_manager.bluetooth import asha_monitor as module
from asha_manager.config.settings import (
    AshaMonitorSettings, AshaParserSettings, AshaReaderSettings, AshaReadinessWatchdogSettings,
    AshaRecoveryEventSettings, AshaRestartSuppressionSettings,
)
from test_configuration_rewiring import bootstrap_settings, config, force_fields
import test_gatt_trigger_session as fixture

FIELDS = tuple(f.name for f in dataclasses.fields(AshaMonitorSettings))
PARSER_FIELDS = {n if n.startswith('re_') else 'parser_' + n for n in AshaParserSettings.defaults()}
NONDEFAULT = {
    'ASHA': {'CRITICAL_RESTART': False, 'TIMEOUT_TEARDOWN': False, 'READER_DRAIN_TIMEOUT': 0.4,
             'DRAIN_SELECT_CAP': 0.06, 'RESTART_SINK_ON_STREAMING_TRANSITION': True,
             'RESTART_SINK_MIN_PAUSE_SECONDS': 12.0},
    'APP': {'TIMEOUT_QS': 7, 'READER_THREAD_JOIN_TIMEOUT': 0.3, 'ASHA_MONITOR_SELECT_TIMEOUT': 0.2,
            'ASHA_MONITOR_READ_BUF_SIZE': 2048, 'ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT': 0.9},
    'PARSER': {'READY_MARKER': 'READY-X', 'RING_MARKER': 'RING-X'},
}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def carrier(data=None):
    return bootstrap_settings('asha_monitor_settings', config(data))


def monitor(settings):
    with patch.object(fixture, '_monitor_settings', return_value=settings):
        owner, _ = fixture._make_monitor()
    return owner


def captured(owner):
    values = {
        'critical_restart': owner._critical_restart,
        'restart_on_critical': owner._restart_on_critical,
        'timeout_teardown': owner._timeout_teardown,
        'restart_sink_on_streaming_transition': owner._restart_sink_on_streaming,
        'restart_sink_min_pause_seconds': owner._restart_sink_min_pause,
        'timeout_qs': owner._timeout_qs,
        'suppress_restart_during_partial': owner._suppress_restart_during_partial,
        'parser': owner.parser._settings,
    }
    for field in AshaReaderSettings.CONFIG_KEYS:
        values[field] = getattr(owner, '_' + field)
    return values


def test_declared_frozen_with_slots():
    assert AshaMonitorSettings.__dataclass_params__.frozen
    assert hasattr(AshaMonitorSettings, '__slots__')
    assert len(FIELDS) == 30  # restart_sink_on_streaming_transition,
    # restart_sink_min_pause_seconds


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_every_field_has_exactly_one_capturing_profile():
    groups = [
        set(AshaRecoveryEventSettings.CONFIG_KEYS),
        {f.name for f in dataclasses.fields(AshaReadinessWatchdogSettings)},
        {f.name for f in dataclasses.fields(AshaRestartSuppressionSettings)},
        set(AshaReaderSettings.CONFIG_KEYS),
        PARSER_FIELDS,
    ]
    assert sum(len(g) for g in groups) == len(FIELDS)
    assert set().union(*groups) == set(FIELDS)


def test_bootstrap_carrier_holds_only_scalars():
    settings = carrier()
    for name in FIELDS:
        assert isinstance(getattr(settings, name), (bool, int, float, str)), name


def test_copy_compares_equal_and_hashes():
    settings = carrier()
    assert dataclasses.replace(settings) == settings
    assert hash(dataclasses.replace(settings)) == hash(settings)


def test_keyword_defaults_still_construct():
    required = {f.name: getattr(carrier(), f.name) for f in dataclasses.fields(AshaMonitorSettings)
                if f.default is dataclasses.MISSING}
    settings = AshaMonitorSettings(**required)
    assert settings.drain_select_cap == carrier().drain_select_cap


def test_nondefault_values_reach_the_monitor():
    owner = monitor(carrier(NONDEFAULT))
    values = captured(owner)
    assert values['critical_restart'] is False and values['timeout_teardown'] is False
    assert values['restart_sink_min_pause_seconds'] == 12.0
    assert values['timeout_qs'] == 7
    assert (values['reader_join_timeout'], values['select_timeout'], values['read_buf_size'],
            values['lifecycle_join_timeout'], values['drain_timeout'], values['drain_select_cap']) == \
        (0.3, 0.2, 2048, 0.9, 0.4, 0.06)
    assert values['parser'].ready_marker == 'READY-X' and values['parser'].ring_marker == 'RING-X'


def test_forced_writes_after_construction_do_not_reach_the_monitor():
    settings = carrier(NONDEFAULT)
    owner = monitor(settings)
    before = captured(owner)
    for name in FIELDS:
        value = getattr(settings, name)
        forced = (not value if isinstance(value, bool) else
                  value * 3 + 1 if isinstance(value, (int, float)) else value + '-forced')
        force_fields(settings, **{name: forced})
    assert captured(owner) == before


def test_monitor_never_reads_the_stored_carrier():
    source = module.__loader__.get_source(module.__name__)
    assert 'self.settings.' not in source

