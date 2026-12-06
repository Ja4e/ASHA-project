"""Each configured log color reaches actual LazyLogger emission; no global handlers."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import logging
import pytest
from asha_manager import logger as module
from asha_manager.config.settings import LogColorSettings
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

# Plain level roles carry no bracketed tag of their own: the default LOG.FORMAT
# already prints the level, and repeating it produced "[DEBUG] [DEBUG] ...".
EMITTERS = {
    'INFO': ('info', {}, ''), 'WARN': ('warning', {}, ''),
    'ERR': ('error', {}, ''), 'DEBUG': ('debug', {}, ''),
    'CONFIG': ('config', {}, 'CONFIG'), 'ASHA': ('asha', {}, 'ASHA'),
    'GATT': ('gatt', {}, 'GATT'), 'AUDIO': ('audio', {}, 'AUDIO'),
    'RECONN': ('reconn', {}, 'RECONN'), 'DELAY': ('delay', {}, 'DELAY'),
    'GTK': ('gtk', {}, 'GTK'), 'PKTLOSS': ('pl', {}, 'PKTLOSS'),
    'COLOR_CONN_SUCCESS': ('conn', {'status': 'success'}, 'CONN'),
    'COLOR_CONN_ERROR': ('conn', {'status': 'error'}, 'CONN'),
    'COLOR_CONN_WARNING': ('conn', {'status': 'warning'}, 'CONN'),
    'COLOR_CONN_INFO': ('conn', {'status': 'info'}, 'CONN'),
    'COLOR_DEV_PRIMARY': ('dev', {'dtype': 'primary'}, 'PRIMARY'),
    'COLOR_DEV_SECONDARY': ('dev', {'dtype': 'secondary'}, 'SECONDARY'),
    'COLOR_DEV_DEVICE': ('dev', {'dtype': 'device'}, 'DEVICE'),
}

@pytest.mark.parametrize('role', list(LogColorSettings.CONFIG_KEYS))
def test_nondefault_color_actual_emitter_and_source_isolation(role):
    key = LogColorSettings.CONFIG_KEYS[role]; name = key.split('.')[1]
    color = 'BLUE' if DEFAULTS['LOG'][name] != 'BLUE' else 'RED'
    cfg = config({'LOG': {name: color.lower()}})
    output = Mock(); output.isEnabledFor.return_value = True
    fore = SimpleNamespace(BLUE='\x1b[34m', RED='\x1b[31m')
    with patch.object(module, 'HAS_COLOR', True), patch.object(module, 'Fore', fore), patch.object(module, 'Style', SimpleNamespace(RESET_ALL='\x1b[0m')), patch.object(module.logging, 'getLogger', return_value=output):
        logger = module.LazyLogger('test', cfg)
        cfg._loader._file_data['LOG'][name] = 'unrecognized'
        method, kwargs, prefix = EMITTERS[role]
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
            getattr(logger, method)('message %d', 17, **kwargs)
    level = {'WARN': logging.WARNING, 'ERR': logging.ERROR, 'DEBUG': logging.DEBUG}.get(role, logging.INFO)
    output.log.assert_called_once_with(level, getattr(fore, color)+(('['+prefix+'] ') if prefix else '')+'message 17\x1b[0m', exc_info=False)
    with pytest.raises(TypeError): logger._colors[role] = 'changed'
    with pytest.raises(TypeError): logger._color_settings.colors[role] = 'changed'

@pytest.mark.parametrize('name,available', [('', True), ('unknown', True), ('BLUE', False)])
def test_empty_unknown_or_unavailable_color_remains_plain(name, available):
    output = Mock(); output.isEnabledFor.return_value = True
    with patch.object(module, 'HAS_COLOR', available), patch.object(module, 'Fore', SimpleNamespace(BLUE='blue')), patch.object(module.logging, 'getLogger', return_value=output):
        logger = module.LazyLogger('test', config({'LOG': {'COLOR_INFO': name}}))
        logger.info('plain')
    assert output.log.call_args.args[1] == 'plain'


def test_no_config_direct_construction_remains_uncolored():
    output = Mock(); output.isEnabledFor.return_value = True
    with patch.object(module, 'HAS_COLOR', True), patch.object(module.logging, 'getLogger', return_value=output):
        logger = module.LazyLogger('test'); logger.info('plain')
    assert logger._color_settings.colors == {}
    assert output.log.call_args.args[1] == 'plain'


def test_disabled_level_does_not_format_and_exception_extra_preserved():
    output = Mock(); output.isEnabledFor.return_value = False
    with patch.object(module.logging, 'getLogger', return_value=output):
        logger = module.LazyLogger('test')
        logger.debug('%d', object())
        output.log.assert_not_called()
        output.isEnabledFor.return_value = True
        logger.error('broken %s', 'x', extra={'device': 'Aid'}, exc_info=True)
    output.log.assert_called_once_with(logging.ERROR, 'broken x | device=Aid', exc_info=True)

@pytest.mark.parametrize('role', list(LogColorSettings.CONFIG_KEYS))
def test_invalid_typed_value_before_logger_lookup(role):
    with patch.object(module.logging, 'getLogger') as lookup:
        with pytest.raises(ValueError): module.LazyLogger('test', LogColorSettings({role: None}))
    lookup.assert_not_called()


def test_map_copy_and_frozen_profile():
    data = {'INFO': 'BLUE'}; profile = LogColorSettings(data); data['INFO'] = 'RED'
    assert profile.colors['INFO'] == 'BLUE'
    with pytest.raises(FrozenInstanceError): profile.colors = {}
    with pytest.raises(ValueError): LogColorSettings({'not-a-role': 'BLUE'})


def test_preflight_source_and_precedence_overlay_classification():
    bad = config({'LOG': {'COLOR_INFO': {'invalid': 'mapping'}}})
    assert any('LOG.COLOR_INFO' in e for e in ConfigValidator.validate(bad, CONFIG_SCHEMA))
    cfg = config({'LOG': {'COLOR_INFO': 'RED'}}, ['--color-info=BLUE'])
    with patch.dict('os.environ', {'ASHA_LOG_COLOR_INFO': 'CYAN'}): old = LogColorSettings.from_config(cfg)
    assert old.colors['INFO'] == 'CYAN'
    assert LogColorSettings.from_config(cfg).colors['INFO'] == 'BLUE'
    overlay = SessionConfig(cfg); overlay.set('LOG.COLOR_INFO', 'GREEN')
    assert LogColorSettings.from_config(overlay).colors['INFO'] == 'GREEN'
    assert old.colors['INFO'] == 'CYAN'
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'



def _emitted(level_method, log_format=None, **kwargs):
    output = Mock(); output.isEnabledFor.return_value = True
    overrides = {'LOG': {'FORMAT': log_format}} if log_format else {}
    with patch.object(module, 'HAS_COLOR', False), patch.object(module.logging, 'getLogger', return_value=output):
        logger = module.LazyLogger('test', config(overrides) if overrides else None)
        getattr(logger, level_method)('msg', **kwargs)
    return output.log.call_args.args[1]


@pytest.mark.parametrize('method', ['debug', 'info', 'warning', 'error'])
def test_default_format_never_repeats_the_level_inside_the_message(method):
    # The formatter prints [%(levelname)s]; the message must not add a second one.
    assert _emitted(method) == 'msg'


@pytest.mark.parametrize('method,tag', [('debug', 'DEBUG'), ('info', 'INFO'), ('warning', 'WARN'), ('error', 'ERR')])
def test_format_without_levelname_keeps_a_level_tag(method, tag):
    assert _emitted(method, '%(asctime)s %(message)s') == f'[{tag}] msg'


def test_domain_tags_are_unaffected_by_level_tag_removal():
    assert _emitted('asha') == '[ASHA] msg'
    assert _emitted('gatt') == '[GATT] msg'


def test_inline_component_header_replaces_the_domain_tag():
    output = Mock(); output.isEnabledFor.return_value = True
    with patch.object(module, 'HAS_COLOR', False), patch.object(module.logging, 'getLogger', return_value=output):
        logger = module.LazyLogger('test')
        logger.gatt('[MANUAL-GATT] writing %s', 'x')
        assert output.log.call_args.args[1] == '[MANUAL-GATT] writing x'
        logger.gatt('[1, 2] is a list, not a header')
        assert output.log.call_args.args[1] == '[GATT] [1, 2] is a list, not a header'
