"""config.example.json: every registered setting at its default, values only.

Kept in step with the registry by validation/example_config.py; this test
fails when a setting or default changes without `example_config.py --write`.
"""
import copy
import json
import os
import sys
from unittest.mock import patch

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.keymap import ALIAS_IDS
from asha_manager.config.settings import CONFIG_COMPATIBILITY_KEYS, configuration_options
from test_configuration_rewiring import ROOT, config

sys.path.insert(0, str(ROOT / 'tests' / 'validation'))
import example_config  # noqa: E402

PROJECT = ROOT.parent
EXAMPLE = PROJECT / 'config.example.json'
DATA = json.loads(EXAMPLE.read_text(encoding='utf-8'))


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


def test_file_is_up_to_date_with_the_generator():
    assert example_config.TARGET == EXAMPLE
    assert EXAMPLE.read_text(encoding='utf-8') == example_config.render()
    assert example_config.main(['--check']) == 0


def test_contains_every_registered_setting_except_compatibility_names():
    """Leaves are the CANONICAL hierarchical names; alias ids share their target's name."""
    registered = {o.canonical_key for o in configuration_options() if o.key not in ALIAS_IDS}
    present = set(example_config.leaves(DATA))
    assert present == registered
    assert len(present) == len(list(configuration_options())) - len(ALIAS_IDS) == 668
    for alias in ALIAS_IDS:
        option = next(o for o in configuration_options() if o.key == alias)
        assert alias not in present and option.canonical_key in present
    assert set(CONFIG_COMPATIBILITY_KEYS) <= ALIAS_IDS


def test_every_value_is_the_registry_default():
    defaults = {o.canonical_key: o.default for o in configuration_options() if o.key not in ALIAS_IDS}
    for key, value in example_config.leaves(DATA).items():
        assert value == defaults[key], key
    assert DATA['UI']['GATT']['ALLOW'] == DEFAULTS['GTK']['GATT']['ALLOW']
    assert DATA['BLUETOOTH']['DISCOVERY']['BLACKLIST']['NAME_SUBSTRINGS'] == DEFAULTS['BLACKLIST']


def test_values_only_plain_json():
    text = EXAMPLE.read_text(encoding='utf-8')
    assert json.loads(text) == DATA          # strict JSON: no comments, no NaN
    assert not any(line.lstrip().startswith(('//', '#')) for line in text.splitlines())


def test_loads_with_no_errors_and_no_warnings():
    errors, warnings = ConfigValidator.file_diagnostics(DATA)
    assert errors == [] and warnings == []
    assert ConfigValidator.validate(config(DATA), CONFIG_SCHEMA) == []


def test_resolves_exactly_like_an_empty_config():
    with_example, empty = config(DATA), config({})
    for option in configuration_options():
        assert with_example.get(option.key, None, None) == empty.get(option.key, None, None), option.key
        assert with_example.get(option.canonical_key, None, None) == empty.get(option.key, None, None), option.key


def test_bootstrap_reaches_bluetooth_startup_once_a_device_is_named(tmp_path):
    from test_no_device_startup import invoke
    data = copy.deepcopy(DATA)
    data['APP']['SESSION']['DEVICES']['PRIMARY_DEVICES'] = ['My Aid']   # canonical path: it wins over any legacy spelling
    invoke(tmp_path, data, allow=True)

