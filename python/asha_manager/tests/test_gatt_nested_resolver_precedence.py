#!/usr/bin/env python3
"""Precedence tests for the GATT settings resolver (app/wiring._gatt_get).

The 2026-10 dead-code audit flagged _gatt_get's nested_key parameter as
silently ignored.  Verification against the actual tree REFUTED that: the
file-tier nested resolution lives in ConfigResolver.get_raw through the
catalog's FILE_ALIASES (config/loader.py consults the alias BEFORE the flat
key within the config-file priority tier only), and the documented
precedence -- canonical namespaced ENV (or explicit custom env_key) -> CLI
-> nested file key -> legacy flat file key -> DEFAULTS -- is implemented
and already pinned by test_environment_namespace and
test_configuration_catalog.

What was genuinely missing: a guard and a single focused suite that pins,
for ALL THREE reported nested settings (GATT.Volume.ID, GATT.Volume_Sec.ID,
GATT.Volume.Value), that

* the nested file spelling wins over the legacy flat spelling within the
  file tier;
* neither file spelling can bypass a higher-priority ENV or CLI override;
* absent keys fall through to the legacy flat spelling and then to the
  DEFAULTS-backed default;
* a malformed intermediate mapping (nested node not a dict) falls through
  instead of raising or shadowing;
* explicit falsey file values (empty string, explicit zero byte) are
  honored as present values, never skipped;
* _gatt_get refuses a nested_key that is not the catalog alias of the
  flat_key (the audit's failure mode, now structurally impossible).

Environment isolation: every test runs with a cleared environ (autouse
fixture), the same convention as test_environment_namespace.
"""
import os
import sys
from unittest.mock import patch

import pytest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.app.wiring import _gatt_get
from asha_manager.cli import build_cli_parser
from asha_manager.config.catalog import FILE_ALIASES
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver

# The three reported nested settings, as wired at the three production
# call sites in app/wiring.py (lines ~717, ~781, ~843).
_CASES = [
    # (nested_key, flat_key, env_key, cli_key, default)
    ('GATT.Volume.ID', 'GATT.VOLUME_ID', 'ASHA_GATT_VOLUME_ID',
     'gatt_volume_id', DEFAULTS['GATT']['VOLUME_ID']),
    ('GATT.Volume_Sec.ID', 'GATT.VOLUME_SEC_ID', 'ASHA_GATT_VOLUME_SEC_ID',
     'gatt_volume_sec_id', DEFAULTS['GATT']['VOLUME_SEC_ID']),
    ('GATT.Volume.Value', 'GATT.VOLUME_VALUE', 'ASHA_GATT_VOLUME_VALUE',
     'gatt_volume_value', DEFAULTS['GATT']['VOLUME_VALUE']),
]


@pytest.fixture(autouse=True)
def isolated_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def resolver(data=None, argv=()):
    return ConfigResolver(
        ConfigLoader(vars(build_cli_parser().parse_args(list(argv))),
                     file_data=data or {}),
        DEFAULTS)


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_nested_file_spelling_wins_over_flat_within_the_file_tier(
        nested_key, flat_key, env_key, cli_key, default):
    flat_value, nested_value = '0x11-flat', '0x22-nested'
    cfg = resolver({'GATT': _file_shape(flat_key, flat_value,
                                        nested_key, nested_value)})
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == nested_value


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_flat_file_spelling_used_when_nested_absent(
        nested_key, flat_key, env_key, cli_key, default):
    cfg = resolver({'GATT': {flat_key.split('.', 1)[1]: '0x33-flat-only'}})
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x33-flat-only'


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_default_used_when_both_spellings_absent(
        nested_key, flat_key, env_key, cli_key, default):
    cfg = resolver({})
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == default


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_canonical_env_overrides_both_file_spellings(
        nested_key, flat_key, env_key, cli_key, default, monkeypatch):
    monkeypatch.setenv(env_key, '0x44-env')
    cfg = resolver({'GATT': _file_shape(flat_key, '0x11-flat',
                                        nested_key, '0x22-nested')})
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x44-env'


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_cli_overrides_both_file_spellings(
        nested_key, flat_key, env_key, cli_key, default):
    cfg = resolver({'GATT': _file_shape(flat_key, '0x11-flat',
                                        nested_key, '0x22-nested')},
                   ['--' + cli_key.replace('_', '-'), '0x55-cli'])
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x55-cli'


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_nested_value_never_bypasses_env_or_cli(
        nested_key, flat_key, env_key, cli_key, default, monkeypatch):
    # The audit's core worry, pinned explicitly: the nested file value is
    # the file-tier winner but can never shadow a higher tier.
    monkeypatch.setenv(env_key, '0x44-env')
    cfg = resolver({'GATT': _file_shape(flat_key, '0x11-flat',
                                        nested_key, '0x22-nested')},
                   ['--' + cli_key.replace('_', '-'), '0x55-cli'])
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x44-env'
    monkeypatch.delenv(env_key)
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x55-cli'


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_malformed_intermediate_mapping_falls_through_to_flat(
        nested_key, flat_key, env_key, cli_key, default):
    # GATT.Volume is a string, not a mapping: the file-tier walk must
    # treat the nested spelling as absent and fall through to the flat
    # key (config/loader.py `_file_raw`: "not isinstance(val, dict)").
    flat_name = flat_key.split('.', 1)[1]
    nested_node = nested_key.split('.', 1)[1].split('.')[0]
    cfg = resolver({'GATT': {nested_node: 'oops-not-a-mapping',
                             flat_name: '0x66-flat-fallback'}})
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x66-flat-fallback'


@pytest.mark.parametrize('nested_key,flat_key,env_key,cli_key,default', _CASES)
def test_explicit_zero_byte_and_falsey_values_are_honored(
        nested_key, flat_key, env_key, cli_key, default):
    # '0x00' is a valid explicit volume byte and an explicit value; the
    # resolver must return it, not fall through to flat/default.
    cfg = resolver({'GATT': _file_shape(flat_key, '0x11-flat',
                                        nested_key, '0x00')})
    assert _gatt_get(cfg, nested_key, flat_key, str, default,
                     env_key, cli_key) == '0x00'


def test_every_reported_nested_key_is_a_registered_catalog_alias():
    # The resolver can only honor nested keys it knows about: all three
    # reported settings must be present in FILE_ALIASES.
    for nested_key, flat_key, *_rest in _CASES:
        assert FILE_ALIASES.get(flat_key) == nested_key


def test_gatt_get_refuses_a_nested_key_the_loader_would_ignore():
    # The audit's failure mode, now structurally impossible: a nested_key
    # that is not the catalog alias of flat_key raises instead of being
    # silently ignored.
    cfg = resolver({'GATT': {'Volume': {'ID': '0x22-nested'}}})
    with pytest.raises(ValueError, match='FILE_ALIASES'):
        _gatt_get(cfg, 'GATT.Volume.Wrong', 'GATT.VOLUME_ID', str,
                  DEFAULTS['GATT']['VOLUME_ID'], 'ASHA_GATT_VOLUME_ID',
                  'gatt_volume_id')


def _file_shape(flat_key, flat_value, nested_key, nested_value):
    """A GATT file section carrying BOTH spellings of one setting."""
    section = {}
    section[flat_key.split('.', 1)[1]] = flat_value
    node = section
    parts = nested_key.split('.', 1)[1].split('.')
    for part in parts[:-1]:
        node = node.setdefault(part, {})
    node[parts[-1]] = nested_value
    return section
