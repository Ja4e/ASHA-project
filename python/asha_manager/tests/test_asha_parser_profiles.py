"""Parser/profile and monitor event-contract tests; no child, bus or GATT I/O."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.settings import AshaParserSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.process.stream_parser import AshaStreamParser
import asha_manager.config.regex_safety as regex_safety_module
from asha_manager.tests.test_configuration_rewiring import config, bootstrap_settings
from test_configuration_rewiring import force_fields


@pytest.fixture(autouse=True)
def clean_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def configured(extra=None):
    data = {'PARSER': {'LINE_DELIM':'|', 'REMOVE_MARKER':'DEL', 'RING_MARKER':'STATS',
        'READY_MARKER':'PROPS', 'STATE_MARKER':'TRANS', 'PAUSED_MARKER':'WAIT',
        'STREAMING_MARKER':'PLAY', 'CONNECTED_FALSE_MARKER':'LINK_DOWN', 'STATE_NEW_PREFIX':'next='},
        'REGEX': {'RING_PATTERN':r'STATS (\d+),(\d+),(\d+),(\d+),(\d+),(\d+),(\d+),(\d+)',
                  'REMOVE_PATTERN':r'DEL (.+)', 'CRIT_PATTERN':'FATAL', 'READY_PATTERN':'READY'},
        'APP': {'PARSER_MAX_BUF_SIZE':512}}
    for section, values in (extra or {}).items():data.setdefault(section, {}).update(values)
    cfg = config(data)
    settings = bootstrap_settings('asha_monitor_settings', cfg)
    return cfg, settings, data


@pytest.mark.parametrize('text,expected', [
    ('PROPS', {'type':'props_read'}), ('READY', {'type':'ready'}),
    ('FATAL', {'type':'critical'}), ('DEL test device', {'type':'remove','name':'test device'}),
    ('LINK_DOWN', {'type':'connected_false'}),
    ('TRANS old=WAIT next=PLAY', {'type':'state_change','new_state':'STREAMING'}),
    ('TRANS old=PLAY next=WAIT', {'type':'state_change','new_state':'PAUSED'}),
    ('STATS 1,2,3,4,5,6,7,8', {'type':'stats','data':dict(occ=1,high=2,ring_drop=3,ring_tot=4,adapt_drop=5,adapt_tot=6,silence=7,silence_tot=8)}),
])
def test_all_custom_markers_regexes_and_framing_reach_real_parser(text, expected):
    cfg, settings, _ = configured()
    assert not ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    parser = AshaStreamParser.from_settings(settings)
    assert parser.feed(text.encode()) == []
    assert parser.feed(b'|') == [expected]


@pytest.mark.parametrize('codec,payload', [('utf-8','DEL café|'.encode()), ('latin1',b'DEL caf\xe9|'), ('ascii',b'DEL cafe|')])
def test_encoding_and_split_multibyte_frames_are_consumed(codec,payload):
    _, settings, _ = configured({'PARSER':{'ENCODING':codec}})
    parser = AshaStreamParser.from_settings(settings)
    events=[]
    for byte in payload:events.extend(parser.feed(bytes([byte])))
    assert events == [{'type':'remove','name':'cafe' if codec=='ascii' else 'café'}]


def test_multibyte_delimiter_is_encoded_with_selected_codec():
    _, settings, _ = configured({'PARSER':{'ENCODING':'latin1','LINE_DELIM':'é'}})
    parser = AshaStreamParser.from_settings(settings)
    assert parser.feed(b'PROPS\xe9') == [{'type':'props_read'}]


@pytest.mark.parametrize('policy,expected', [('ignore','x'), ('replace','x\ufffd'),
                                          ('backslashreplace','x\\xff'), ('surrogateescape','x\udcff')])
def test_decode_policy_changes_actual_event_payload(policy,expected):
    _, settings, _ = configured({'PARSER':{'DECODE_ERRORS':policy}})
    parser = AshaStreamParser.from_settings(settings)
    assert parser.feed(b'DEL x\xff|') == [{'type':'remove','name':expected}]


@pytest.mark.parametrize('policy', ['strict','surrogatepass'])
def test_strict_invalid_byte_is_not_converted_to_an_event(policy):
    parser=AshaStreamParser(decode_errors=policy)
    with pytest.raises(UnicodeDecodeError):parser.feed(b'\xff\n')


def test_surrogatepass_preserves_encoded_surrogate():
    _, settings, _ = configured({'PARSER':{'DECODE_ERRORS':'surrogatepass'}})
    parser = AshaStreamParser.from_settings(settings)
    assert parser.feed(b'DEL x\xed\xa0\x80|') == [{'type':'remove','name':'x\ud800'}]


def test_partial_capture_layout_preserves_legacy_stats_contract():
    parser=AshaStreamParser(ring_marker='S:', re_ring_pattern=r'S:(\d+)')
    assert parser.feed(b'S:12\n') == [{'type':'stats','data':{'occ':12}}]


@pytest.mark.parametrize('pattern,text', [(r'S:(\w+)','S:bad'), (r'S:(\d+)?','S:')])
def test_malformed_numeric_capture_cannot_crash_or_become_critical(pattern,text):
    logger=Mock()
    parser=AshaStreamParser(ring_marker='S:', re_ring_pattern=pattern,
                            re_crit_pattern='S:',logger=logger)
    assert parser.feed((text+'\n').encode()) == []
    logger.warning.assert_called_once()
    assert parser.feed(b'S:7\n') == [{'type':'stats','data':{'occ':7}}]


def test_optional_remove_capture_does_not_raise():
    parser=AshaStreamParser(remove_marker='DEL',re_remove_pattern=r'DEL(?: (.+))?')
    assert parser.feed(b'DEL\n') == [{'type':'remove','name':''}]


@pytest.mark.parametrize('limit,retained', [(4,2),(5,3),(1,1)])
def test_nondefault_byte_cap_preserves_historical_odd_rounding(limit,retained):
    _, settings, _ = configured({'APP':{'PARSER_MAX_BUF_SIZE':limit}})
    parser=AshaStreamParser.from_settings(settings)
    assert parser.feed(b'123456789') == []
    assert parser._buf == b'123456789'[-retained:]


def test_overflow_does_not_bridge_state_fallback_across_lost_data():
    parser=AshaStreamParser(max_buf_size=16, state_marker='S', streaming_marker='PLAY',paused_marker='WAIT')
    assert parser.feed(b'S\n') == []
    assert parser.feed(b'x'*20+b'PLAY\n') == []
    assert parser._state_pending is None


def test_empty_connected_false_marker_remains_explicit_disable():
    parser=AshaStreamParser(connected_false_marker='',re_crit_pattern='NEVER')
    assert parser.feed(b'Connected: false\n') == []


def test_empty_new_prefix_supports_new_state_only_format():
    parser=AshaStreamParser(state_marker='S:', state_new_prefix='',streaming_marker='PLAY',paused_marker='WAIT')
    assert parser.feed(b'S:PLAY\n') == [{'type':'state_change','new_state':'STREAMING'}]


def test_two_line_nondefault_state_tokens_normalize():
    _, settings, _ = configured()
    parser=AshaStreamParser.from_settings(settings)
    assert parser.feed(b'TRANS|PLAY|') == [{'type':'state_change','new_state':'STREAMING'}]
    assert parser.feed(b'TRANS|WAIT|') == [{'type':'state_change','new_state':'PAUSED'}]


def test_source_changes_do_not_change_incomplete_frame_or_cached_regex():
    cfg, settings, data = configured()
    parser=AshaStreamParser.from_settings(settings)
    assert parser.feed(b'PRO') == []
    force_fields(settings, parser_line_delim='\n');force_fields(settings, parser_ready_marker='CHANGED')
    data['REGEX']['READY_PATTERN']='CHANGED'
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('runtime resolution')), \
         patch.object(regex_safety_module.re,'compile',side_effect=AssertionError('runtime compile')):  # global re module: catches any runtime compile
        assert parser.feed(b'PS|READY|') == [{'type':'props_read'},{'type':'ready'}]
    with pytest.raises(FrozenInstanceError):parser._settings.line_delim='\n'
    rebuilt=AshaStreamParser.from_settings(settings)
    assert rebuilt.feed(b'CHANGED\n') == [{'type':'props_read'}]


def test_custom_streaming_token_reaches_actual_monitor_gate_without_io():
    import asha_manager.tests.test_gatt_trigger_session as harness
    _, settings, _ = configured()
    with patch.object(harness,'_monitor_settings',return_value=settings):
        monitor,_=harness._make_monitor()
    monitor.fire_gatt_for_all_devices=Mock(return_value=1)
    for event in monitor.parser.feed(b'TRANS next=WAIT|'):
        monitor._handle_state_change_gatt(event)
    monitor.fire_gatt_for_all_devices.assert_not_called()
    for event in monitor.parser.feed(b'TRANS next=PLAY|TRANS next=PLAY|'):
        monitor._handle_state_change_gatt(event)
    monitor.fire_gatt_for_all_devices.assert_called_once()
    assert monitor.gatt_triggered is True


@pytest.mark.parametrize('section,key,value', [
    ('PARSER','LINE_DELIM',''), ('PARSER','LINE_DELIM','\0'),
    ('PARSER','ENCODING','utf-16'), ('PARSER','ENCODING','rot13'),
    ('PARSER','DECODE_ERRORS','xmlcharrefreplace'), ('PARSER','DECODE_ERRORS','unknown'),
    ('PARSER','READY_MARKER',''), ('PARSER','STATE_MARKER',''),
    ('PARSER','PAUSED_MARKER','PLAY'), ('PARSER','PAUSED_MARKER','PL'),
    ('PARSER','STATE_NEW_PREFIX','\ud800'), ('APP','PARSER_MAX_BUF_SIZE',0),
    ('APP','PARSER_MAX_BUF_SIZE',-1), ('APP','PARSER_MAX_BUF_SIZE',5.5),
    ('REGEX','RING_PATTERN','STATS'), ('REGEX','REMOVE_PATTERN','DEL'),
])
def test_invalid_profiles_rejected_by_preflight_and_actual_parser(section,key,value):
    cfg, settings, _ = configured({section:{key:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):AshaStreamParser.from_settings(settings)


def test_delimiter_encoding_and_retention_coherence_rejected():
    with pytest.raises(ValueError):AshaStreamParser(encoding='ascii',line_delim='é')
    with pytest.raises(ValueError):AshaStreamParser(line_delim='abc',max_buf_size=4)


def test_empty_regex_selects_registered_default_but_invalid_preflight_does_not_fallback():
    cfg=config({'REGEX':{'RING_PATTERN':'','REMOVE_PATTERN':''}})
    assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    assert AshaParserSettings.from_config(cfg).ring_regex.groups >= 1
    cfg=config({'REGEX':{'RING_PATTERN':'['}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    # Direct parser's syntax fallback remains covered by the untouched
    # test_safe_compile_consolidation characterization suite.


def test_encoding_env_over_cli_reaches_real_parser():
    cfg=config(argv=['--parser-encoding=ascii'])
    with patch.dict('os.environ',{'ASHA_PARSER_ENCODING':'latin1'}):
        parser=AshaStreamParser.from_settings(bootstrap_settings('asha_monitor_settings',cfg))
    assert parser.feed(b'Removing bluetooth device caf\xe9\n') == [{'type':'remove','name':'café'}]


@pytest.mark.parametrize('key', [AshaParserSettings.config_key(n) for n in AshaParserSettings.defaults()])
def test_parser_profiles_require_reconstruction(key):
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    assert handler.classify(key) == 'session_restart'


def test_invalid_profile_rejected_by_monitor_before_reader_or_pipe_creation():
    import asha_manager.tests.test_gatt_trigger_session as harness
    import asha_manager.bluetooth.asha_monitor as module
    _, settings, _ = configured({'PARSER':{'LINE_DELIM':''}})
    with patch.object(harness,'_monitor_settings',return_value=settings), \
         patch.object(module.threading,'Thread') as thread, \
         patch.object(module.os,'pipe') as pipe:
        with pytest.raises(ValueError):harness._make_monitor()
        thread.assert_not_called();pipe.assert_not_called()


def test_session_overlay_cannot_truncate_fractional_parser_capacity():
    from asha_manager.config.session_config import SessionConfig
    session=SessionConfig(config())
    session.set('APP.PARSER_MAX_BUF_SIZE',3.5)
    assert ConfigValidator.validate(session,CONFIG_SCHEMA)
    with pytest.raises(ValueError):AshaParserSettings.from_config(session)

