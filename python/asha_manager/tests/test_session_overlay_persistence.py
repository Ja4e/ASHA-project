"""MAINT-026: session-overlay writes are validated and never contaminate
the persisted configuration.

Historical behavior (the defect): ``SessionConfig.set()`` stored anything,
``get()`` silently fell back to the caller default for values that failed
coercion, and ``save()`` merged the unvalidated overlay into the user's
config.json -- so an invalid or unregistered runtime write vanished
without a signal AND resurfaced as a persisted unknown key at the next
startup.

Corrected policy (compatibility-preserving, per the remediation brief):

* the write itself stays ACCEPTED -- reads keep today's fallback
  semantics, so no caller can break on a raise;
* an invalid value or unregistered key logs a warning at ``set()`` with
  key, value and reason;
* ``save()`` skips such entries (one summary warning) so the persisted
  config only ever contains valid, registered keys.

The two production callers (``gui/gtk_manager.py`` ``AUDIO.LAT1/LAT2``
writes, GUI-bounded integers behind ``change_handler.handle_latency_pair``)
keep working unchanged: their values are valid by construction, which the
first test pins in exactly the shape the GUI writes them.
"""
import json
from unittest.mock import Mock

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config


@pytest.fixture(autouse=True)
def environment():
    with patch_dict_os_environ():
        yield


def patch_dict_os_environ():
    import unittest.mock
    return unittest.mock.patch.dict('os.environ', {}, clear=True)


def make_session():
    session = SessionConfig(config(), Mock())
    return session


def load_resolver(path):
    with open(path, encoding='utf-8') as f:
        file_data = json.load(f)
    return ConfigResolver(ConfigLoader({}, file_data=file_data), DEFAULTS)


def test_gui_shaped_valid_writes_are_silent_and_persisted(tmp_path):
    session = make_session()
    path = tmp_path / 'config.json'
    # Exactly the production write shape: GUI-bounded integers for the
    # two keys the GTK apply path writes.
    session.set('AUDIO.LAT1', 72)
    session.set('AUDIO.LAT2', 34)
    session.save(str(path))
    session.logger.warning.assert_not_called()
    persisted = json.loads(path.read_text(encoding='utf-8'))
    assert persisted == {'AUDIO': {'LATENCY': {'LAT1': 72, 'LAT2': 34}}}   # canonical path
    # The persisted value seeds the next startup's resolver.
    assert load_resolver(path).get('AUDIO.LAT1', int, 0) == 72


def test_invalid_value_warns_falls_back_and_is_not_persisted(tmp_path):
    session = make_session()
    path = tmp_path / 'config.json'
    session.set('AUDIO.LAT1', 'not-an-int')
    (warning,) = session.logger.warning.call_args_list
    assert warning.args[0] == (
        'Session config write %s=%r is invalid (%s); kept in the session '
        'overlay, reads fall back to the configured default, and it will '
        'not be persisted')
    assert warning.args[1] == 'AUDIO.LAT1'
    assert warning.args[2] == 'not-an-int'
    assert 'coercible' in warning.args[3]
    # Read fallback semantics unchanged: silent caller default.
    assert session.get('AUDIO.LAT1', int, 55) == 55
    # The invalid entry must not contaminate the persisted config.
    session.save(str(path))
    persisted = json.loads(path.read_text(encoding='utf-8'))
    assert 'AUDIO' not in persisted
    save_warnings = [c for c in session.logger.warning.call_args_list
                     if 'not persisting' in str(c.args[0])]
    assert len(save_warnings) == 1
    assert 'AUDIO.LAT1' in save_warnings[0].args[3]
    # The entry is still in the session overlay (reads unchanged)...
    assert 'AUDIO.LAT1' in session.get_session_overlay()


def test_unregistered_key_warns_and_is_not_persisted(tmp_path):
    session = make_session()
    path = tmp_path / 'config.json'
    session.set('APP.NO.SUCH.SETTING', 1)
    assert session.logger.warning.call_args.args[3] == 'unregistered key'
    session.save(str(path))
    persisted = json.loads(path.read_text(encoding='utf-8'))
    assert persisted == {}
    assert 'APP.NO.SUCH.SETTING' in session.get_session_overlay()


def test_corrected_write_clears_the_persistence_bar(tmp_path):
    session = make_session()
    path = tmp_path / 'config.json'
    session.set('AUDIO.LAT1', 'junk')
    session.set('AUDIO.LAT1', 81)
    session.save(str(path))
    persisted = json.loads(path.read_text(encoding='utf-8'))
    assert persisted == {'AUDIO': {'LATENCY': {'LAT1': 81}}}
    assert load_resolver(path).get('AUDIO.LAT1', int, 0) == 81


def test_valid_and_invalid_entries_can_share_one_save(tmp_path):
    session = make_session()
    path = tmp_path / 'config.json'
    session.set('AUDIO.LAT2', 29)
    session.set('NO.SUCH.KEY', 'x')
    session.save(str(path))
    persisted = json.loads(path.read_text(encoding='utf-8'))
    assert persisted == {'AUDIO': {'LATENCY': {'LAT2': 29}}}


def test_validated_persistence_roundtrip_preserves_fallback_defaults(tmp_path):
    session = make_session()
    path = tmp_path / 'config.json'
    session.set('AUDIO.LAT1', 100)
    session.save(str(path))
    # A fresh session over the persisted file: no overlay, value from file.
    fresh = SessionConfig(load_resolver(path), Mock())
    assert fresh.get('AUDIO.LAT1', int, 0) == 100
    # An untouched key still resolves to its registered default.
    assert fresh.get('AUDIO.LAT2', int, 0) == DEFAULTS['AUDIO']['LAT2']
