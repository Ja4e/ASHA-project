"""Resolved list/dict values are caller-owned copies.

Before, ConfigResolver.get() and SessionConfig.get() returned the registry
DEFAULTS object, the loaded JSON value or the overlay value itself, so an
in-place change by any consumer altered every later resolution of the key.
"""
import copy
import os
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, _independent
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import ROOT, config

SNAPSHOT = copy.deepcopy(DEFAULTS)


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield
    assert DEFAULTS == SNAPSHOT, 'a test changed the registry'


@pytest.mark.parametrize('key,hint', [('BTP.BLUETOOTHCTL_CMD', list), ('BT.INIT_COMMANDS', list),
                                      ('BLACKLIST', list), ('SNAP.THREAD_ROLE_MAP', dict),
                                      ('APP.PRIMARY_DEVICES', list)])
def test_registry_defaults_are_never_handed_out(key, hint):
    cfg = config()
    first = cfg.get(key, hint)
    assert first == ConfigResolver._nested_get(None, DEFAULTS, key)
    registry = ConfigResolver._nested_get(None, DEFAULTS, key)
    assert first is not registry
    if isinstance(first, list):
        first.append('changed')
        for item in first:
            if isinstance(item, list):
                item.append('changed')
    else:
        first['changed'] = 'changed'
    assert cfg.get(key, hint) == registry and DEFAULTS == SNAPSHOT


def test_nested_matrix_rows_are_copied_too():
    cfg = config()
    rows = cfg.get('BT.INIT_COMMANDS', list)
    rows[0].append('--injected')
    assert cfg.get('BT.INIT_COMMANDS', list)[0] == DEFAULTS['BT']['INIT_COMMANDS'][0]
    assert '--injected' not in DEFAULTS['BT']['INIT_COMMANDS'][0]


def test_loaded_json_values_are_not_changed_through_a_result():
    data = {'APP': {'PRIMARY_DEVICES': ['left']}, 'BT': {'AGENT_OFF_CMD': ['a', 'off']}}
    cfg = config(data)
    cfg.get('APP.PRIMARY_DEVICES', list).clear()
    cfg.get('BT.AGENT_OFF_CMD', list)[0] = 'rm'
    assert data == {'APP': {'PRIMARY_DEVICES': ['left']}, 'BT': {'AGENT_OFF_CMD': ['a', 'off']}}
    assert cfg.get('APP.PRIMARY_DEVICES', list) == ['left']


def test_explicit_caller_default_is_copied_when_coercion_fails():
    fallback = [['keep']]
    cfg = config({'BT': {'INIT_COMMANDS': '[not json'}})  # a failed list coercion
    result = cfg.get('BT.INIT_COMMANDS', list, fallback)
    assert result == fallback and result is not fallback and result[0] is not fallback[0]


def test_session_overlay_values_are_copied():
    session = SessionConfig(config(), Mock())
    session._overlay['APP.PRIMARY_DEVICES'] = ['overlay']
    session.get('APP.PRIMARY_DEVICES', list).append('changed')
    assert session._overlay['APP.PRIMARY_DEVICES'] == ['overlay']
    assert session.get('APP.PRIMARY_DEVICES', list) == ['overlay']
    fallback = ['fallback']
    session._overlay['BT.AGENT_OFF_CMD'] = '[not json'
    assert session.get('BT.AGENT_OFF_CMD', list, fallback) is not fallback


def test_scalars_and_sentinels_are_returned_unchanged():
    marker = object()
    assert _independent(marker) is marker
    assert _independent('text') == 'text' and _independent(None) is None
    assert config().get('BT.SHOW_CMD', str) == DEFAULTS['BT']['SHOW_CMD']
    assert config({'BT': {'SHOW_CMD': 'abc'}}).get('BT.SHOW_CMD', int, marker) is marker


def test_environment_and_cli_lists_are_fresh_per_call():
    with patch.dict('os.environ', {'ASHA_BT_AGENT_OFF_CMD': '["e", "off"]'}):
        cfg = config()
        first = cfg.get('BT.AGENT_OFF_CMD', list)
        first.append('x')
        assert cfg.get('BT.AGENT_OFF_CMD', list) == ['e', 'off']


def test_get_raw_keeps_its_documented_raw_contract():
    # get_raw() is the uncoerced precedence lookup; it is not a consumer API.
    data = {'APP': {'PRIMARY_DEVICES': ['left']}}
    assert config(data).get_raw('APP.PRIMARY_DEVICES') is data['APP']['PRIMARY_DEVICES']
    source = (ROOT / 'config/loader.py').read_text()
    assert 'return _independent(result)' in source and 'return _independent(default)' in source

