"""Real scanner framing/dispatch with frozen configuration and mocked resources."""
from dataclasses import replace, FrozenInstanceError
import re
import sys
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import scanner as module
from asha_manager.config.settings import ScannerSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from test_scanner_profiles import make
from test_configuration_rewiring import config, bootstrap_settings

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def framed(data=None):
    cfg,m,_=make({'SCAN':data or {}})
    m._process_scan_line=Mock()
    return cfg,m


def test_nondefault_latin1_delimiter_and_error_policy_reach_actual_dispatch():
    _,m,_=make({'SCAN':{'ENCODING':'latin-1','LINE_DELIM':'||','DECODE_ERRORS':'strict'}})
    m._re_new=re.compile(r'NEW (\S+)( )(.+)')
    m._re_chg=re.compile(r'(?!)');m._re_device=None
    buf=m.consume_scan_chunk('',b'NEW addr target caf\xe9|')
    assert m._connect_pool.submit.call_count==0
    assert m.consume_scan_chunk(buf,b'|')==''
    assert m._connect_pool.submit.call_args.args[1:]==('addr','target café')
    assert m.settings.encoding=='iso8859-1'
    assert m.settings.scan_request==b'scan on\n'  # output codec does not change command bytes


@pytest.mark.parametrize('split',[1,2,3])
def test_split_utf8_character_reassembled_without_loss(split):
    _,m=framed()
    data='a😀b\n'.encode()
    buf=m.consume_scan_chunk('',data[:1+split]);assert not m._process_scan_line.called
    assert m.consume_scan_chunk(buf,data[1+split:])==''
    m._process_scan_line.assert_called_once_with('a😀b')


@pytest.mark.parametrize('errors,expected',[
    ('ignore','ab'),('replace','a�b'),('backslashreplace',r'a\xffb'),('surrogateescape','a\udcffb')])
def test_nondefault_decoding_policy_is_consumed(errors,expected):
    _,m=framed({'DECODE_ERRORS':errors})
    assert m.consume_scan_chunk('',b'a\xffb\n')==''
    m._process_scan_line.assert_called_once_with(expected)


def test_ascii_decoder_and_utf8_surrogatepass_supported_profiles():
    _,m=framed({'ENCODING':'US-ASCII','DECODE_ERRORS':'replace'})
    m.consume_scan_chunk('',b'\xc3\xa9\n');m._process_scan_line.assert_called_once_with('��')
    _,m=framed({'DECODE_ERRORS':'surrogatepass'})
    m.consume_scan_chunk('',b'\xed\xa0\x80\n');m._process_scan_line.assert_called_once_with('\ud800')


@pytest.mark.parametrize('delimiter',['||','abab','\r\n','☃','\0'])
def test_delimiter_boundaries_and_whitespace_keep_historical_stripping(delimiter):
    _,m=framed({'LINE_DELIM':delimiter})
    buf=''
    for byte in ('  one '+delimiter+'two'+delimiter+'tail').encode():
        buf=m.consume_scan_chunk(buf,bytes([byte]))
    assert buf=='tail'
    assert [c.args[0] for c in m._process_scan_line.call_args_list]==['one','two']


def test_limit_exact_boundary_and_overflow_discard_entire_record():
    _,m=framed({'MAX_LINE_CHARS':3,'LINE_DELIM':'||'})
    assert m.consume_scan_chunk('',b'abc||abcd||ok||')==''
    assert [c.args[0] for c in m._process_scan_line.call_args_list]==['abc','ok']
    assert m.logger.warning.call_count==1


def test_oversize_suffix_is_never_a_new_device_record():
    _,m,_=make({'SCAN':{'MAX_LINE_CHARS':30}})
    m._re_new=re.compile(r'NEW (\S+)( )(.+)');m._re_chg=re.compile(r'(?!)');m._re_device=None
    tail=m.consume_scan_chunk('',b'X'*31)
    assert tail=='' and m._scan_discarding
    tail=m.consume_scan_chunk(tail,b'NEW forged target\nNEW genuine target\n')
    assert tail==''
    assert [c.args[1:] for c in m._connect_pool.submit.call_args_list]==[('genuine','target')]
    assert 'forged' not in m._processed


def test_limit_counts_characters_not_utf8_bytes_and_retains_possible_delimiter():
    _,m=framed({'MAX_LINE_CHARS':1,'LINE_DELIM':'END'})
    tail=m.consume_scan_chunk('','😀EN'.encode())
    assert tail=='😀EN' and len(tail)==1+len('END')-1
    assert m.consume_scan_chunk(tail,b'D')==''
    m._process_scan_line.assert_called_once_with('😀')


def test_overflow_keeps_split_delimiter_but_not_suffix_and_logs_once_per_record():
    _,m=framed({'MAX_LINE_CHARS':3,'LINE_DELIM':'||'})
    buf=m.consume_scan_chunk('',b'xxxx|');assert buf=='|'
    buf=m.consume_scan_chunk(buf,b'not-a-delimiter|');assert buf=='|'
    assert m.consume_scan_chunk(buf,b'|ok||')==''
    m._process_scan_line.assert_called_once_with('ok')
    m.logger.warning.assert_called_once()


def test_zero_limit_preserves_unlimited_tail_and_whole_records():
    _,m=framed({'MAX_LINE_CHARS':0})
    tail=m.consume_scan_chunk('',b'x'*100_000);assert len(tail)==100_000
    assert m.consume_scan_chunk(tail,b'\n')==''
    m._process_scan_line.assert_called_once_with('x'*100_000)


@pytest.mark.parametrize('first,second,settings,expected',[
    (b'\xc3',b'\xa9\n',{},''),
    (b'too long',b'X\n',{'MAX_LINE_CHARS':1},'X'),
    (b'old tail',b'new\n',{},'new'),
])
def test_real_worker_resets_decoder_overflow_and_tail_per_child(first,second,settings,expected):
    _,m=framed(settings)
    p1=Mock();p1.poll.side_effect=[None,0,0];p1.stdout.fileno.return_value=8
    p2=Mock();p2.poll.return_value=None;p2.stdout.fileno.return_value=9
    chunks=iter([first,second])
    def read(*args):
        data=next(chunks)
        if data==second:m._scan_stop.set()
        return data
    with patch.object(module.subprocess,'Popen',side_effect=[p1,p2]), \
         patch.object(module.fcntl,'fcntl'),patch.object(module.select,'select',return_value=([8],[],[])), \
         patch.object(module.os,'read',side_effect=read), \
         patch.object(m._scan_stop,'wait',side_effect=[False,True]):
        m._scan_worker_bluetoothctl()
    m._process_scan_line.assert_called_once_with(expected)
    for p in (p1,p2):
        p.stdin.close.assert_called_once();p.stdout.close.assert_called_once()


def test_strict_decode_error_cleans_child_without_wrapper_bypass():
    _,m=framed({'DECODE_ERRORS':'strict','WRAPPER_CMD':['wrapper']})
    proc=Mock();proc.poll.return_value=None;proc.stdout.fileno.return_value=8
    with patch.object(module.subprocess,'Popen',return_value=proc) as popen, \
         patch.object(module.fcntl,'fcntl'),patch.object(module.select,'select',return_value=([8],[],[])), \
         patch.object(module.os,'read',return_value=b'bad\xff\n'), \
         patch.object(m._scan_stop,'wait',return_value=True):
        m._scan_worker_bluetoothctl()
    assert popen.call_count==1 and not m._scan_wrapper_unavailable
    m._process_scan_line.assert_not_called()
    proc.terminate.assert_called_once();proc.wait.assert_called_once()
    proc.stdin.close.assert_called_once();proc.stdout.close.assert_called_once()
    assert isinstance(m.logger.error.call_args.args[-1],UnicodeDecodeError)


@pytest.mark.parametrize('key,value',[
    ('ENCODING','not-a-codec'),('ENCODING','utf-16'),('ENCODING','base64_codec'),
    ('DECODE_ERRORS','undefined'),('LINE_DELIM',''),
    ('MAX_LINE_CHARS',-1),('MAX_LINE_CHARS',2.5),('MAX_LINE_CHARS',True),
    ('MAX_LINE_CHARS',sys.maxsize+1),('MAX_LINE_CHARS','random:1:2'),
])
def test_invalid_profiles_fail_preflight_before_resources(key,value):
    cfg=config({'SCAN':{key:value}})
    with patch.object(module,'ThreadPoolExecutor') as pool,patch.object(module.subprocess,'Popen') as popen:
        assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
        with pytest.raises(ValueError):bootstrap_settings('scanner_settings',cfg)
        pool.assert_not_called();popen.assert_not_called()


def test_delimiter_encoding_coherence_and_direct_type_validation():
    cfg=config({'SCAN':{'ENCODING':'ascii','LINE_DELIM':'☃'}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):ScannerSettings.from_config(cfg)
    _,m=framed()
    for change in ({'max_line_chars':False},{'max_line_chars':1.5},{'line_delim':None},{'encoding':None}):
        with pytest.raises(ValueError):replace(m.settings,**change)
    session=SessionConfig(config());session.set('SCAN.MAX_LINE_CHARS',1.5)
    with pytest.raises(ValueError):ScannerSettings.from_config(session)


def test_cached_snapshot_source_edits_need_reconstruction_for_all_four_fields():
    cfg,m=framed({'ENCODING':'latin-1','DECODE_ERRORS':'strict','LINE_DELIM':'|','MAX_LINE_CHARS':2})
    cfg._loader._file_data['SCAN'].update(ENCODING='ascii',DECODE_ERRORS='ignore',LINE_DELIM='!',MAX_LINE_CHARS=1)
    m.consume_scan_chunk('',b'\xe9x|xxx|')
    m._process_scan_line.assert_called_once_with('éx')
    fresh=bootstrap_settings('scanner_settings',cfg)
    assert (fresh.encoding,fresh.decode_errors,fresh.line_delim,fresh.max_line_chars)==('ascii','ignore','!',1)
    with pytest.raises(FrozenInstanceError):m.settings.max_line_chars=10


def test_env_cli_json_precedence_reaches_text_profile_and_zero_is_authoritative():
    cfg=config({'SCAN':{'ENCODING':'utf-8','DECODE_ERRORS':'strict','LINE_DELIM':'|','MAX_LINE_CHARS':9}},
               argv=['--scan-encoding=ascii','--scan-decode-errors=replace','--scan-line-delim=!','--scan-max-line-chars=2'])
    with patch.dict('os.environ',{'ASHA_SCAN_ENCODING':'latin-1','ASHA_SCAN_DECODE_ERRORS':'ignore',
                                 'ASHA_SCAN_LINE_DELIM':';','ASHA_SCAN_MAX_LINE_CHARS':'0'}):
        settings=bootstrap_settings('scanner_settings',cfg)
    assert (settings.encoding,settings.decode_errors,settings.line_delim,settings.max_line_chars)==('iso8859-1','ignore',';',0)


def test_legacy_positional_constructor_keeps_enable_flag_position_and_new_defaults():
    _,m=framed()
    old_fields=('dbus_poll_interval','scan_command','restart_delay','processed_ttl',
                'connect_worker_pool_size','use_dbus','bluetoothctl_cmd','max_processed_size',
                'join_timeout','select_timeout','read_buf_size','proc_wait_timeout',
                'poll_interval','scan_wrapper_cmd')
    settings=ScannerSettings(*(getattr(m.settings,name) for name in old_fields),False)
    assert settings.poll_devices_enabled is False
    assert (settings.encoding,settings.decode_errors,settings.line_delim,settings.max_line_chars)==('utf-8','ignore','\n',0)


def test_stream_reset_and_feed_use_cached_decoder_factory_not_new_codec_lookup():
    _,m=framed({'ENCODING':'latin-1'})
    with patch('codecs.lookup',side_effect=AssertionError('operational codec lookup')):
        m._reset_scan_parser()
        m.consume_scan_chunk('',b'caf\xe9\n')
    m._process_scan_line.assert_called_once_with('café')

