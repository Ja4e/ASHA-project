"""Persistent transport consumers: no executable, Bluetooth, bus or application launch."""
from collections import deque
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
import io
import itertools
import sys
from types import SimpleNamespace
from unittest.mock import Mock, call, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator, ConfigValue
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import PersistentProcessSettings, PersistentTextSettings
from asha_manager.process.persistent import PersistentProcess
import asha_manager.process.persistent as pp


@pytest.fixture(autouse=True)
def clean_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def resolver(values=None, argv=()):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)),
                                      file_data={'PP': values or {}}), DEFAULTS)


class Wire:
    def __init__(self):
        self.now = 100.
        self.pending = deque()
        self.read_sizes = []
        self.select_waits = []
        self.sleeps = []

    def monotonic(self):
        self.now += .00001
        return self.now

    def select(self, readers, writers, errors, timeout):
        self.select_waits.append(timeout)
        if self.pending:
            self.now += .00001
            return readers, [], []
        self.now += timeout
        return [], [], []

    def read(self, fd, size):
        assert fd == 123
        assert self.pending, 'read without readiness'
        self.read_sizes.append(size)
        chunk = self.pending.popleft()
        if len(chunk) > size:
            self.pending.appendleft(chunk[size:])
        return chunk[:size]

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.now += seconds


@pytest.fixture
def transport():
    owned = []
    with ExitStack() as stack:
        def make(values=None, argv=(), initial=(), commands=None, stdin=None):
            wire = Wire(); wire.pending.extend(initial)
            child = Mock(); child.stdout.fileno.return_value = 123
            if stdin is not None:
                child.stdin = stdin
            launch = stack.enter_context(patch.object(pp.subprocess, 'Popen', return_value=child))
            stack.enter_context(patch.object(pp.fcntl, 'fcntl', return_value=0))
            stack.enter_context(patch.object(pp.select, 'select', side_effect=wire.select))
            stack.enter_context(patch.object(pp.os, 'read', side_effect=wire.read))
            stack.enter_context(patch.object(pp.time, 'monotonic', side_effect=wire.monotonic))
            stack.enter_context(patch.object(pp.time, 'sleep', side_effect=wire.sleep))
            source = dict(DRAIN_TIMEOUT=.04, READ_TIMEOUT=.2, SELECT_TIMEOUT=.01,
                          SEND_SLEEP=0., TERMINATE_WAIT=.03, PRE_SEND_DRAIN=.02)
            source.update(values or {})
            cfg = resolver(source, argv)
            command = commands if commands is not None else ['fake-child', '--interactive']
            proc = PersistentProcess(command, cfg, Mock())
            owned.append(proc)
            return SimpleNamespace(proc=proc, wire=wire, child=child, launch=launch,
                                   cfg=cfg, source=source)
        yield make
        for proc in reversed(owned):
            proc.close()


def reply_on_write(t, data):
    t.child.stdin.write.side_effect = lambda command: t.wire.pending.extend(data)


def test_launch_values_are_real_and_argv_is_copied(transport):
    argv = ['fake-child', '--one']
    t = transport({'ENCODING':'latin1', 'BUF_SIZE':8192, 'CLOSE_FDS':False}, commands=argv)
    argv.append('--changed')
    assert t.launch.call_args.args == (['fake-child', '--one'],)
    kwargs = t.launch.call_args.kwargs
    assert kwargs['encoding'] == 'iso8859-1'
    assert kwargs['errors'] == 'strict'
    assert kwargs['text'] is True
    assert kwargs['bufsize'] == 8192
    assert kwargs['close_fds'] is False
    assert kwargs['stdin'] == pp.subprocess.PIPE
    assert kwargs['stdout'] == pp.subprocess.PIPE
    assert kwargs['stderr'] == pp.subprocess.STDOUT
    reply_on_write(t, [b'caf\xe9\n'])
    assert t.proc.send('status', wait_for='caf') == 'café\n'


@pytest.mark.parametrize('encoding,errors,response,command', list(itertools.product(
    ('utf-8', 'ascii', 'latin1'), ('strict', 'replace', 'ignore'), ('\n', '\r\n'), ('\n', '\r\n'))))
def test_supported_profiles_reach_send_and_read(transport, encoding, errors, response, command):
    t = transport({'ENCODING':encoding, 'DECODE_ERRORS':errors,
                   'RESPONSE_DELIMITER':response, 'COMMAND_TERMINATOR':command,
                   'READ_BUF_SIZE':1})
    reply_on_write(t, [('OK' + response).encode(encoding)])
    assert t.proc.send('status', wait_for='OK') == 'OK' + response
    t.child.stdin.write.assert_called_once_with('status' + command)
    t.child.stdin.flush.assert_called_once()
    assert set(t.wire.read_sizes) == {1}


@pytest.mark.parametrize('method', ['marker', 'quiet', 'drain'])
def test_multibyte_codepoint_and_crlf_survive_split_reads(transport, method):
    t = transport({'READ_BUF_SIZE':1, 'RESPONSE_DELIMITER':'\r\n'})
    t.wire.pending.extend(['café\r\n'.encode()])
    if method == 'marker':
        result = t.proc._read_until(marker='café')
    elif method == 'quiet':
        result = t.proc._read_until_quiet(.03, .1)
    else:
        sink = []; t.proc._drain(.1, sink=sink); result = ''.join(sink)
    assert result == 'café\r\n'


def test_incremental_decoder_is_shared_across_drain_and_read(transport):
    t = transport(); sink = []
    t.wire.pending.append(b'caf\xc3')
    t.proc._drain(.05, sink=sink)
    t.wire.pending.append(b'\xa9\n')
    assert ''.join(sink) + t.proc._read_until(marker='é') == 'café\n'


@pytest.mark.parametrize('errors,expected', [('replace', '\ufffdOK\n'), ('ignore', 'OK\n'), ('strict', '')])
@pytest.mark.parametrize('method', ['send', 'quiet'])
def test_output_error_policy_is_consumed_and_strict_blocks_next_write(transport, errors, expected, method):
    t = transport({'DECODE_ERRORS':errors})
    reply_on_write(t, [b'\xffOK\n'])
    result = (t.proc.send('mutate', wait_for='OK') if method == 'send'
              else t.proc.send_quiet('mutate', .03, .1))
    assert result == expected
    assert t.proc._failed is (errors == 'strict')
    if errors == 'strict':
        assert not t.proc._closed  # failed I/O is not completed resource cleanup
        assert t.proc.send('must-not-repeat') == ''
        assert t.proc.send_quiet('must-not-repeat', .03, .1) == ''
        t.child.stdin.write.assert_called_once()
        t.proc.logger.warning.assert_called_once()


def test_strict_error_discards_partial_unconfirmed_response(transport):
    t = transport({'DECODE_ERRORS':'strict'})
    t.wire.pending.extend([b'partial\n', b'\xff'])
    assert t.proc._read_until(marker='NEVER') == ''
    assert t.proc._read_buf == ''


def test_strict_bad_initial_output_closes_owned_child_without_a_command(transport):
    t = transport({'DECODE_ERRORS':'strict'}, initial=[b'\xff'])
    assert t.proc._failed and t.proc._closed
    t.child.stdin.write.assert_not_called()
    t.child.terminate.assert_called_once()
    t.child.stdout.close.assert_called_once()


@pytest.mark.parametrize('errors,expected', [('replace', 'x\ufffd'), ('ignore', 'x'), ('strict', 'x')])
def test_decoder_finalizes_pending_codepoint_at_eof(transport, errors, expected):
    t = transport({'DECODE_ERRORS':errors}); sink = []
    t.wire.pending.extend([b'x\xc3', b''])
    t.proc._drain(.1, sink=sink)
    assert ''.join(sink) == expected
    assert t.proc._failed is (errors == 'strict')


@pytest.mark.parametrize('method', ['marker', 'quiet'])
def test_exact_read_line_cap_and_buffered_lines_need_no_new_readiness(transport, method):
    t = transport({'MAX_LINES':2})
    t.wire.pending.append(b'one\ntwo\nthree\n')
    result = (t.proc._read_until() if method == 'marker' else t.proc._read_until_quiet(.03, .1))
    assert result == 'one\ntwo\n'
    assert t.proc._read_buf == 'three\n'
    read_count = len(t.wire.read_sizes); select_count = len(t.wire.select_waits)
    assert t.proc._read_until(marker='three') == 'three\n'
    assert len(t.wire.read_sizes) == read_count
    assert len(t.wire.select_waits) == select_count


def test_previous_prefetched_reply_is_not_a_new_command_reply(transport):
    t = transport({'COMMAND_TERMINATOR':'\r\n', 'RESPONSE_DELIMITER':'\r\n'})
    t.proc._read_buf = 'old-success\r\n'
    reply_on_write(t, [b'new-status\r\n'])
    sink = []
    assert t.proc.send_quiet('status', .03, .1, drain_sink=sink) == 'new-status\r\n'
    assert sink == ['old-success\r\n']
    t.child.stdin.write.assert_called_once_with('status\r\n')


@pytest.mark.parametrize('method', ['marker', 'quiet', 'drain'])
@pytest.mark.parametrize('zero', ['timeout', 'max_lines'])
def test_explicit_zero_never_falls_back_or_reads(transport, method, zero):
    t = transport(); t.wire.pending.append(b'data\n')
    t.wire.select_waits.clear()
    if method == 'marker':
        assert t.proc._read_until(**({'timeout':0} if zero == 'timeout' else {'max_lines':0})) == ''
    elif method == 'quiet':
        assert t.proc._read_until_quiet(.03, 0 if zero == 'timeout' else .1,
                                       max_lines=0 if zero == 'max_lines' else None) == ''
    else:
        t.proc._drain(0 if zero == 'timeout' else .1, max_lines=0 if zero == 'max_lines' else None)
    assert not t.wire.select_waits
    assert not t.wire.read_sizes


def test_drain_counts_delimiter_split_between_chunks(transport):
    t = transport({'DRAIN_MAX_LINES':1, 'RESPONSE_DELIMITER':'\r\n', 'READ_BUF_SIZE':7})
    t.wire.pending.extend([b'one\r', b'\n', b'two\r\n'])
    sink = []; t.proc._drain(.1, sink=sink)
    assert ''.join(sink) == 'one\r\n'
    assert list(t.wire.pending) == [b'two\r\n']
    assert t.wire.read_sizes == [7, 7]


def test_timing_settings_reach_initial_drain_select_send_and_cleanup(transport):
    t = transport({'DRAIN_TIMEOUT':.013, 'SELECT_TIMEOUT':.03, 'READ_TIMEOUT':.085,
                   'PRE_SEND_DRAIN':.012, 'SEND_SLEEP':.017, 'TERMINATE_WAIT':.08})
    assert t.wire.select_waits[0] == pytest.approx(.013, abs=.0001)
    t.wire.select_waits.clear()
    assert t.proc.send('no-reply', wait_for='MISSING') == ''
    assert t.wire.select_waits[0] == pytest.approx(.012, abs=.0001)
    assert t.wire.sleeps == [.017]
    waits = t.wire.select_waits[1:]
    assert max(waits) == .03
    assert sum(waits) == pytest.approx(.085, abs=.001)
    t.child.wait.side_effect = [pp.subprocess.TimeoutExpired('fake-child', .08), None]
    t.proc.close(); t.proc.close()
    t.child.terminate.assert_called_once(); t.child.kill.assert_called_once()
    assert t.child.wait.call_args_list == [call(timeout=.08), call(timeout=.08)]


def test_wrappers_sample_once_and_source_mutation_does_not_change_in_flight_transport(transport):
    sampled = []
    original = ConfigValue.get
    def sample(cv):
        sampled.append(cv); return original(cv)
    with patch.object(ConfigValue, 'get', sample):
        t = transport({'SEND_SLEEP':'random:[0.01,0.02]', 'COMMAND_TERMINATOR':'\r\n'})
        assert len(sampled) == 5 and len(set(sampled)) == 5
        captured = t.proc._settings
        t.source['COMMAND_TERMINATOR'] = '\n'
        t.cfg._loader._file_data['PP']['READ_TIMEOUT'] = .031
        with patch.dict('os.environ', {'ASHA_PP_COMMAND_TERMINATOR':'\n', 'ASHA_PP_SEND_SLEEP':'9'}), \
             patch.object(ConfigResolver, 'get', side_effect=AssertionError('runtime lookup')), \
             patch.object(ConfigResolver, 'get_cv', side_effect=AssertionError('runtime sampling')):
            reply_on_write(t, [b'OK\n'])
            assert t.proc.send('status', wait_for='OK') == 'OK\n'
            t.proc.close()
        assert len(sampled) == 5
        assert t.wire.sleeps == [captured.send_sleep]
        t.child.stdin.write.assert_called_once_with('status\r\n')
        with pytest.raises(FrozenInstanceError):
            captured.read_timeout = 9
        with pytest.raises(FrozenInstanceError):
            captured.text.encoding = 'ascii'


@pytest.mark.parametrize('key,value', [
    ('ENCODING','utf-16'), ('ENCODING','utf-8-sig'), ('ENCODING','rot13'), ('ENCODING','missing-codec'),
    ('DECODE_ERRORS','backslashreplace'), ('RESPONSE_DELIMITER',''), ('RESPONSE_DELIMITER','\r'),
    ('COMMAND_TERMINATOR',';'), ('COMMAND_TERMINATOR','\0'), ('READ_BUF_SIZE',0), ('BUF_SIZE',-2),
    ('MAX_LINES',-1), ('DRAIN_MAX_LINES',-1), ('PRE_SEND_DRAIN',-1), ('PRE_SEND_DRAIN',float('nan')),
    ('READ_BUF_SIZE',str(sys.maxsize + 1)), ('CLOSE_FDS','not-boolean'), ('READ_BUF_SIZE','bad'),
    ('SELECT_TIMEOUT','random:[0.001,0.02]'), ('READ_TIMEOUT','random:0.01,11'),
    ('SEND_SLEEP','random:1,0'), ('TERMINATE_WAIT','static:-1'), ('SEND_SLEEP',True),
])
def test_invalid_profiles_rejected_before_popen(key, value):
    with patch.object(pp.subprocess, 'Popen') as launch:
        with pytest.raises((ValueError, TypeError)):
            PersistentProcess(['fake-child'], resolver({key:value}), Mock())
        launch.assert_not_called()


@pytest.mark.parametrize('key,value', [('ENCODING','utf-16'), ('DECODE_ERRORS','invalid'),
                                       ('RESPONSE_DELIMITER',''), ('COMMAND_TERMINATOR','\r')])
def test_canonical_preflight_rejects_bad_text_profile(key, value):
    errors = ConfigValidator.validate(resolver({key:value}), CONFIG_SCHEMA)
    assert any('Persistent text profile' in e or 'PP.' + key in e for e in errors)


@pytest.mark.parametrize('command', [[], '', [''], ['fake-child', '\0'], ['fake-child', 3]])
def test_bad_command_argv_rejected_before_popen(command):
    with patch.object(pp.subprocess, 'Popen') as launch:
        with pytest.raises(ValueError):
            PersistentProcess(command, resolver(), Mock())
        launch.assert_not_called()


@pytest.mark.parametrize('value', [-1, float('nan'), float('inf'), True, '0.1'])
@pytest.mark.parametrize('method', ['send', 'quiet'])
def test_invalid_call_budget_cannot_write(transport, value, method):
    t = transport()
    with pytest.raises(ValueError):
        if method == 'send':
            t.proc.send('mutate', timeout=value)
        else:
            t.proc.send_quiet('mutate', .03, value)
    t.child.stdin.write.assert_not_called()


def test_failed_flush_cleanup_aborts_buffer_without_replaying_uncertain_write(transport):
    class UncertainRaw(io.RawIOBase):
        def __init__(self):
            super().__init__(); self.attempts = []
        def writable(self):
            return True
        def write(self, data):
            if self.closed:
                raise ValueError('raw stream closed')
            self.attempts.append(bytes(data))
            raise OSError('remote receipt is unknown')
    raw = UncertainRaw()
    stream = io.TextIOWrapper(io.BufferedWriter(raw), encoding='utf-8')
    t = transport(stdin=stream)
    assert t.proc.send('mutate', timeout=0) == ''
    assert t.proc._failed and not t.proc._closed
    assert t.proc.send('mutate', timeout=0) == ''
    t.proc.close(); t.proc.close()
    assert raw.closed and stream.closed
    assert raw.attempts == [b'mutate\n']
    t.child.terminate.assert_called_once()
    t.child.stdout.close.assert_called_once()
    t.child.wait.assert_called_once_with(timeout=.03)


def test_stdout_closed_even_if_nonblocking_fd_setup_fails():
    child = Mock(); child.stdout.fileno.return_value = 123
    with patch.object(pp.subprocess, 'Popen', return_value=child), \
         patch.object(pp.fcntl, 'fcntl', side_effect=OSError('setup failed')):
        proc = PersistentProcess(['fake-child'], resolver(), Mock())
        assert proc._stdout_fd == -1
        proc.close(); proc.close()
    child.stdout.close.assert_called_once()
    child.stdin.close.assert_called_once()
    child.terminate.assert_called_once()


@pytest.mark.parametrize('name', list(DEFAULTS['PP']))
def test_profile_settings_require_session_reconstruction(name):
    handler = ConfigChangeHandler.__new__(ConfigChangeHandler)
    assert handler.classify('PP.' + name) == 'session_restart'


def test_text_source_precedence_is_observed_by_real_consumer(transport):
    with patch.dict('os.environ', {'ASHA_PP_ENCODING':'latin1', 'ASHA_PP_COMMAND_TERMINATOR':'\r\n'}):
        t = transport({'ENCODING':'utf-8', 'COMMAND_TERMINATOR':'\n'}, argv=['--pp-encoding=ascii'])
    assert t.launch.call_args.kwargs['encoding'] == 'iso8859-1'
    reply_on_write(t, [b'caf\xe9\n'])
    assert t.proc.send('status', wait_for='caf') == 'café\n'
    t.child.stdin.write.assert_called_once_with('status\r\n')


def test_read_buffer_integer_resolution_does_not_round_via_float():
    cfg = resolver({'READ_BUF_SIZE': str(sys.maxsize)})
    assert PersistentProcessSettings.from_config(cfg).read_buf_size == sys.maxsize


@pytest.mark.parametrize('size', [-1, 0, 7])
def test_supported_buffer_modes_reach_popen(transport, size):
    t = transport({'BUF_SIZE':size})
    assert t.launch.call_args.kwargs['bufsize'] == size


def test_validation_metadata_cannot_be_mutated_through_profile(transport):
    t = transport()
    with pytest.raises(TypeError):
        t.proc._settings.TIMING_DOMAINS['select_timeout'] = (0, None)


def test_changed_source_only_takes_effect_on_reconstruction(transport):
    t = transport({'COMMAND_TERMINATOR':'\n'})
    t.cfg._loader._file_data['PP']['COMMAND_TERMINATOR'] = '\r\n'
    assert t.proc._settings.text.command_terminator == '\n'
    child = Mock(); child.stdout.fileno.return_value = 123
    with patch.object(pp.subprocess, 'Popen', return_value=child):
        rebuilt = PersistentProcess(['fake-child'], t.cfg, Mock())
        try:
            assert rebuilt._settings.text.command_terminator == '\r\n'
            rebuilt.send('status', timeout=0)
            child.stdin.write.assert_called_once_with('status\r\n')
        finally:
            rebuilt.close()


@pytest.mark.parametrize('encoding,expected,failed', [
    ('utf-8', b'caf\xc3\xa9\r\n', False), ('latin1', b'caf\xe9\r\n', False), ('ascii', b'', True)])
def test_real_memory_stream_input_encoding_remains_strict(transport, encoding, expected, failed):
    raw = io.BytesIO()
    stream = io.TextIOWrapper(raw, encoding=encoding, errors='strict')
    t = transport({'ENCODING':encoding, 'COMMAND_TERMINATOR':'\r\n', 'DECODE_ERRORS':'ignore'}, stdin=stream)
    assert t.launch.call_args.kwargs['encoding'] == PersistentTextSettings(encoding=encoding).encoding
    assert t.launch.call_args.kwargs['errors'] == 'strict'
    assert t.proc.send('café', timeout=0) == ''  # no response wait, not a success claim
    assert raw.getvalue() == expected
    assert t.proc._failed is failed


@pytest.mark.parametrize('value', ['1e-2', 'static:1e-2', 'random:[1e-2]', 'random:1e-2,1e-2'])
def test_exponent_timing_preflight_and_actual_read_budget_agree(transport, value):
    assert not ConfigValidator.validate(resolver({'READ_TIMEOUT':value}), CONFIG_SCHEMA)
    t = transport({'READ_TIMEOUT':value})
    t.wire.select_waits.clear()
    assert t.proc._read_until() == ''
    assert t.proc._settings.read_timeout == .01
    assert sum(t.wire.select_waits) == pytest.approx(.01, abs=.0001)


def test_exponent_range_is_not_truncated_to_integer_zero(transport):
    with patch('asha_manager.config.loader.random.uniform', return_value=.015) as uniform:
        t = transport({'READ_TIMEOUT':'random:1e-2,2e-2'})
        uniform.assert_called_once_with(.01, .02)
    assert t.proc._settings.read_timeout == .015

