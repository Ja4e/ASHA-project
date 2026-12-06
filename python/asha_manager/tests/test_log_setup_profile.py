"""Logging initialization through real basicConfig on an isolated root logger."""
from contextlib import contextmanager
from dataclasses import FrozenInstanceError
from io import StringIO
import logging
import time
from unittest.mock import Mock, patch
import pytest
from asha_manager import logger as module
from asha_manager.config.settings import LogSetupSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config
from test_no_device_startup import invoke

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

@contextmanager
def isolated_root():
    root = logging.RootLogger(logging.WARNING)
    stream = StringIO()
    with patch.object(logging, 'root', root), patch('sys.stderr', stream):
        try:
            yield root, stream
        finally:
            for handler in list(root.handlers):
                root.removeHandler(handler)
                handler.close()

@pytest.mark.parametrize('debug', [False, True])
def test_debug_flag_reaches_actual_root_level_and_emission(debug):
    cfg = config({'APP': {'DEBUG': debug}, 'LOG': {'FORMAT': '%(levelname)s:%(message)s'}})
    with isolated_root() as (root, stream):
        module.setup_logging(cfg)
        cfg._loader._file_data['APP']['DEBUG'] = not debug
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
            root.debug('details'); root.info('normal')
        assert root.level == (logging.DEBUG if debug else logging.INFO)
        assert stream.getvalue() == ('DEBUG:details\n' if debug else '')+'INFO:normal\n'

@pytest.mark.parametrize('fmt,datefmt,expected', [
    ('%(asctime)s | %(message)s', '%Y/%m/%d', '1970/01/01 | hello'),
    ('%(asctime)s | %(levelname)s | %(message)s', '%H-%M', '00-00 | INFO | hello'),
    ('%(name)s::%(message)s', '', 'root::hello'),
    ('', '', 'hello'),
])
def test_format_and_timestamp_reach_real_formatter(fmt,datefmt,expected):
    cfg = config({'LOG': {'FORMAT': fmt, 'DATE_FORMAT': datefmt}})
    with isolated_root() as (root, stream):
        module.setup_logging(cfg)
        cfg._loader._file_data['LOG'].update(FORMAT='%(bad)s', DATE_FORMAT='changed')
        root.handlers[0].formatter.converter = lambda _: time.gmtime(0)
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
            root.info('hello')
        assert stream.getvalue() == expected+'\n'


def test_existing_handler_is_not_forcibly_reconfigured():
    with isolated_root() as (root, stream):
        existing = logging.StreamHandler(stream); root.addHandler(existing)
        original_level = root.level
        module.setup_logging(LogSetupSettings(debug=True))
        assert root.handlers == [existing] and root.level == original_level

@pytest.mark.parametrize('fmt', ['%(missing)s', '%(message)d', '{message}', '%(asctime', '%(message)q'])
def test_invalid_format_preflight_before_startup_effects(tmp_path, fmt, capsys):
    cfg = config({'LOG': {'FORMAT': fmt}})
    assert any('LOG.FORMAT' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    assert invoke(tmp_path, {'LOG': {'FORMAT': fmt}, 'APP': {'PRIMARY_DEVICES': ['Aid']}}) != 0
    assert 'LOG.FORMAT' in capsys.readouterr().err

@pytest.mark.parametrize('field,bad', [('debug', 1), ('format', None), ('date_format', None), ('date_format', 42)])
def test_invalid_typed_values_before_handler_creation(field,bad):
    with patch.object(logging, 'basicConfig') as setup:
        with pytest.raises(ValueError): module.setup_logging(LogSetupSettings(**{field:bad}))
    setup.assert_not_called()


def test_direct_resolver_rejection_before_basic_config():
    cfg = config({'LOG': {'FORMAT': '%(not_supplied)s'}})
    with patch.object(logging, 'basicConfig') as setup:
        with pytest.raises(ValueError): module.setup_logging(cfg)
    setup.assert_not_called()


def test_profile_precedence_overlay_immutability_and_classification():
    cfg = config({'LOG': {'DATE_FORMAT': '%Y'}}, ['--log-date-format=%H'])
    with patch.dict('os.environ', {'ASHA_LOG_DATE_FORMAT': '%M'}): old = LogSetupSettings.from_config(cfg)
    assert old.date_format == '%M'
    assert LogSetupSettings.from_config(cfg).date_format == '%H'
    overlay = SessionConfig(cfg); overlay.set('LOG.DATE_FORMAT', '%S')
    assert LogSetupSettings.from_config(overlay).date_format == '%S'
    assert old.date_format == '%M'
    with pytest.raises(FrozenInstanceError): old.debug = True
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')), isolated_root():
        module.setup_logging(old)
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key, _ in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

