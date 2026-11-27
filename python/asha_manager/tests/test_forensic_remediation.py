"""Focused F1–F7 regressions. All audio/bus/process boundaries are inert."""
import ast
import threading
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock

import pytest

from asha_manager.audio.combiner import AudioCombinerManager
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.event_bus import EventBus
from asha_manager.core.lock import ProcessLockManager
from asha_manager.core.state import RuntimeState

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def clean_environment(monkeypatch):
    import os
    for key in tuple(os.environ):
        if key.startswith('ASHA_'):
            monkeypatch.delenv(key)


def config(data=None):
    return ConfigResolver(ConfigLoader({}, file_data=data or {}), DEFAULTS)


class Sink:
    def __init__(self, latency, runtime):
        self.latency = latency
        self.runtime = runtime
        self.loopback_id = 'active'
        self.applied = latency
        self.fail_values = set()
        self.raise_values = set()
        self.calls = []
        self.observe = lambda: None

    def cleanup_loopback(self):
        self.loopback_id = None
        self.applied = None

    def create_loopback(self):
        self.observe()
        self.calls.append((self.latency, self.runtime.get_latencies()))
        if self.latency in self.raise_values:
            raise RuntimeError('injected audio application error')
        if self.latency in self.fail_values:
            return None
        self.loopback_id = 'recreated'
        self.applied = self.latency
        return self.loopback_id


def make_audio(save=True):
    runtime = RuntimeState(); runtime.set_latencies(34, 0)
    # Exercise the real state setter, without acquiring a file lock or starting
    # the state writer. _schedule_write is the only mocked persistence boundary.
    lock = ProcessLockManager.__new__(ProcessLockManager)
    lock._held = True; lock._settings = NS(persist_latencies_enabled=True)
    from asha_manager.config.settings import LockPersistenceSettings
    lock._persistence_settings = LockPersistenceSettings.capture(lock._settings)
    lock._lock_mutex = threading.RLock()
    lock._data = {'latencies': {'lat1': 34, 'lat2': 0}}
    lock._schedule_write = Mock()
    audio = AudioCombinerManager.__new__(AudioCombinerManager)
    audio.runtime = runtime; audio._lat1, audio._lat2 = 34, 0
    audio._lock = threading.Lock(); audio._loopback_lock = threading.Lock()
    audio.sink1, audio.sink2 = Sink(34, runtime), Sink(0, runtime)
    audio.lock_manager = lock; audio.logger = Mock(); audio.event_bus = EventBus(Mock())
    audio._settings = NS(save_on_apply=save); audio._save_on_apply = save
    saved = []
    def observe_uncommitted():
        assert (audio.lat1, audio.lat2) == runtime.get_latencies()
        assert lock.get_latencies() == dict(zip(('lat1', 'lat2'), runtime.get_latencies()))
    audio.sink1.observe = audio.sink2.observe = observe_uncommitted
    audio._save_callback = lambda: saved.append(runtime.get_latencies())
    return audio, saved


def assert_state(audio, pair):
    assert (audio.lat1, audio.lat2) == pair
    assert audio.runtime.get_latencies() == pair
    assert audio.lock_manager.get_latencies() == dict(zip(('lat1', 'lat2'), pair))
    assert (audio.sink1.latency, audio.sink2.latency) == pair


@pytest.mark.parametrize('save', [True, False])
def test_both_sinks_commit_before_persistence_and_never_speculate(save):
    audio, saved = make_audio(save)
    handler = ConfigChangeHandler(audio.event_bus, Mock(), audio.runtime, audio_combiner=audio)
    assert handler.handle_latency_pair(50, 10) is True
    assert_state(audio, (50, 10))
    assert audio.sink1.applied == 50 and audio.sink2.applied == 10
    assert audio.sink1.calls == [(50, (34, 0))]
    assert audio.sink2.calls == [(10, (34, 0))]
    assert saved == ([(50, 10)] if save else [])


@pytest.mark.parametrize('sink_index,raises', [(0, False), (0, True), (1, False), (1, True)])
def test_failure_restores_every_authority_and_already_applied_sink(sink_index, raises):
    audio, saved = make_audio()
    sinks = (audio.sink1, audio.sink2)
    target = (50, 10)[sink_index]
    (sinks[sink_index].raise_values if raises else sinks[sink_index].fail_values).add(target)
    with pytest.raises(RuntimeError):
        audio.set_latencies(50, 10)
    assert_state(audio, (34, 0))
    assert (audio.sink1.applied, audio.sink2.applied) == (34, 0)
    assert saved == []
    audio.lock_manager._schedule_write.assert_not_called()
    if sink_index == 1:
        assert [entry[0] for entry in audio.sink1.calls] == [50, 34]
    audio.set_latencies(34, 0)
    assert_state(audio, (34, 0))
    assert saved == []


def test_failed_restoration_remains_pending_and_old_request_retries():
    audio, saved = make_audio()
    audio.sink1.fail_values = {50, 34}
    with pytest.raises(RuntimeError):
        audio.set_latencies(50, 10)
    assert_state(audio, (34, 0))
    assert audio._latency_reconcile_pending == {0}
    assert audio.sink1.loopback_id is None
    audio.logger.exception.assert_called_once()
    audio.sink1.fail_values.clear()
    count = len(audio.sink1.calls)
    audio.set_latencies(34, 0)
    assert len(audio.sink1.calls) > count  # cannot incorrectly equality-return
    assert audio.sink1.applied == 34
    assert_state(audio, (34, 0))
    assert audio._latency_reconcile_pending == set()
    assert saved == []


def test_persistence_exception_is_not_misreported_as_audio_rejection():
    audio, _ = make_audio()
    audio._save_callback = Mock(spec=[], side_effect=OSError('storage unavailable'))
    handler = ConfigChangeHandler(audio.event_bus, Mock(), audio.runtime, audio_combiner=audio)
    assert handler.handle_latency_pair(50, 10) is True
    assert_state(audio, (50, 10))
    audio.logger.exception.assert_called_once()


class Spin:
    def __init__(self, value): self.value = value
    def get_value(self): return self.value
    def set_value(self, value): self.value = value


def make_ui(monkeypatch, overlay):
    from asha_manager.gui import gtk_manager as gm
    monkeypatch.setattr(gm, 'GLib', NS(idle_add=lambda fn, *args: fn(*args)), raising=False)
    audio, saved = make_audio()
    session = SessionConfig(config({'AUDIO': {'LAT1': 40, 'LAT2': 5}}))
    if overlay:
        session.set('AUDIO.LAT1', 34); session.set('AUDIO.LAT2', 0)
    handler = ConfigChangeHandler(audio.event_bus, Mock(), audio.runtime, audio_combiner=audio)
    ui = gm.GtkUIManager(session, Mock(), audio.runtime, Mock(), audio.event_bus,
                         audio, change_handler=handler)
    ui._spin1, ui._spin2 = Spin(50), Spin(10)
    return ui, audio, saved


@pytest.mark.parametrize('action', ['apply', 'reset'])
@pytest.mark.parametrize('prior_overlay', [False, True])
@pytest.mark.parametrize('failure', ['none', 'first', 'second', 'exception'])
def test_apply_reset_commit_pair_or_preserve_exact_previous_overlay(monkeypatch, action, prior_overlay, failure):
    ui, audio, saved = make_ui(monkeypatch, prior_overlay)
    before = ui.config.get_session_overlay()
    target = (50, 10) if action == 'apply' else (40, 5)
    if failure == 'first': audio.sink1.fail_values.add(target[0])
    if failure == 'second': audio.sink2.fail_values.add(target[1])
    if failure == 'exception': audio.sink2.raise_values.add(target[1])
    result = (ui._on_apply if action == 'apply' else ui._on_reset)(None)
    if failure == 'none':
        assert result is True
        assert_state(audio, target)
        assert ui.config.get_session_overlay() == {'AUDIO.LAT1': target[0], 'AUDIO.LAT2': target[1]}
        assert saved == [target]  # not two intermediate per-field saves
    else:
        assert result is False
        assert_state(audio, (34, 0))
        assert ui.config.get_session_overlay() == before
        assert (ui._spin1.value, ui._spin2.value) == (34, 0)
        assert saved == []


@pytest.mark.parametrize('action', ['apply', 'reset'])
def test_unexpected_handler_exception_leaves_overlay_untouched(monkeypatch, action):
    ui, audio, saved = make_ui(monkeypatch, True)
    before = ui.config.get_session_overlay()
    ui.change_handler.handle_latency_pair = Mock(side_effect=RuntimeError('updater exception'))
    assert (ui._on_apply if action == 'apply' else ui._on_reset)(None) is False
    assert ui.config.get_session_overlay() == before
    assert_state(audio, (34, 0)); assert saved == []


def test_automatic_failed_request_does_not_display_requested_values(monkeypatch):
    from asha_manager.core.events import LatencyAdjusted
    ui, audio, saved = make_ui(monkeypatch, False)
    audio.register_events()
    # Simulate GTK scheduling: callbacks run after the audio event is processed.
    from asha_manager.gui import gtk_manager as gm
    pending = []
    monkeypatch.setattr(gm, 'GLib', NS(idle_add=lambda fn: pending.append(fn)))
    audio.sink2.fail_values.add(10)
    audio.event_bus.publish(LatencyAdjusted(asha_latency=50, bt_latency=10))
    for fn in pending: fn()
    assert (ui._spin1.value, ui._spin2.value) == (34, 0)
    assert_state(audio, (34, 0)); assert saved == []


@pytest.mark.parametrize('pattern,valid', [
    ('.*', False), ('(.*)', False), ('(a)(b)', False),
    ('(a)(b)(c)', True), ('(?P<address>a)(b)(?P<name>c)', True),
    ('(a)(b)(c)(d)', True), ('', True), ('[', False),
])
def test_new_pattern_capture_domain(pattern, valid):
    errors = ConfigValidator.validate(config({'REGEX': {'NEW_PATTERN': pattern}}), CONFIG_SCHEMA)
    assert (not any('REGEX.NEW_PATTERN' in e for e in errors)) is valid


@pytest.mark.parametrize('key', ['ASHA.READ_BUF_SIZE', 'GTK.LATENCY_STEP'])
@pytest.mark.parametrize('value,valid', [(-1, False), (0, False), (1, True), ('1', True), (2.9, True)])
def test_positive_integer_consumer_boundaries(key, value, valid):
    section, name = key.split('.')
    errors = ConfigValidator.validate(config({section: {name: value}}), CONFIG_SCHEMA)
    assert (not any(key in e for e in errors)) is valid


@pytest.mark.parametrize('tokens', [[1], ['true'], [1, 'true'], [0, 'false'], [True, None, 1.5]])
def test_trace_tokens_remain_supported_and_reach_normalizer(tokens):
    c = config({'ENV': {'TRUTHY_VALUES': tokens, 'FALSY_VALUES': [0, 'false']}})
    assert ConfigValidator.validate(c, CONFIG_SCHEMA) == []
    # Execute the actual normalizer without importing/creating D-Bus or GTK.
    tree = ast.parse((ROOT / 'bluetooth/backend/dbus.py').read_text())
    fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == 'configure_trace_gate')
    scope = {}; exec(compile(ast.Module(body=[fn], type_ignores=[]), '<trace-normalizer>', 'exec'), scope)
    scope['configure_trace_gate']('ASHA_DBUS_TRACE', c.get('ENV.TRUTHY_VALUES', list), c.get('ENV.FALSY_VALUES', list), tokens[0])
    assert scope['_TRACE_TRUTHY'] == tuple(str(t).strip().lower() for t in tokens)
    assert scope['_TRACE_ENV_MODE'] == 'on'


@pytest.mark.parametrize('tokens', [[{}], [[]], ['true', {'value': 1}]])
def test_nested_trace_tokens_rejected_without_weakening_commands(tokens):
    c = config({'ENV': {'TRUTHY_VALUES': tokens}, 'CONTROLLER': {'GDBUS_COMMAND': ['gdbus', 1]}})
    errors = ConfigValidator.validate(c, CONFIG_SCHEMA)
    assert any('ENV.TRUTHY_VALUES' in e for e in errors)
    assert any('CONTROLLER.GDBUS_COMMAND' in e for e in errors)


def test_null_audio_latency_is_explicitly_unsupported_not_runtime_only_success():
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    node = next(n for n in ast.walk(tree) if isinstance(n, ast.ClassDef) and n.name == 'NullAudioCombiner')
    scope = {}; exec(compile(ast.Module(body=[node], type_ignores=[]), '<production-null-audio>', 'exec'), scope)
    audio = scope['NullAudioCombiner']()
    runtime = RuntimeState(); runtime.set_latencies(34, 0)
    events = []; bus = EventBus(); bus.subscribe('ConfigChanged', events.append)
    handler = ConfigChangeHandler(bus, Mock(), runtime, audio_combiner=audio)
    assert handler.handle_change('AUDIO.LAT1', 34, 50) is False
    assert handler.handle_latency_pair(50, 10) is False
    assert all(e.applied_live is False for e in events)
    assert runtime.get_latencies() == (34, 0)
    assert audio.stop() is None  # unrelated null operations retain their contract


def test_f3_blocker_reader_stop_is_bounded_not_proof_of_quiescence():
    """Documents the stop condition, NOT a claim that F3 has been remediated."""
    from asha_manager.bluetooth.asha_monitor import AshaMonitor
    reader = AshaMonitor.__new__(AshaMonitor)
    reader.logger = Mock(); reader._reader_stop = threading.Event(); reader._wake_w = None
    reader._reader_join_timeout = 0.25; reader._last_lifecycle = {}
    reader._reader_thread = Mock(name='still-active-reader')
    reader._reader_thread.is_alive.return_value = True
    reader._stop_reader()
    reader._reader_thread.join.assert_called_once_with(timeout=0.25)
    assert reader._reader_thread.is_alive()
    reader.logger.warning.assert_called_once()


# def test_documented_gatt_initializer_and_delay_help():
#     from asha_manager.cli import build_cli_parser
#     guide = (ROOT.parent / 'GTK_MANUAL_GATT_V11.md').read_text()
#     assert '| GTK.GATT.VOLUME_VALUE | Initial text' not in guide
#     assert 'ASHA_GATT_VOLUME_VALUE=0xE0' in guide
#     assert 'explicit enable switch takes precedence' in build_cli_parser().format_help()


@pytest.mark.parametrize('action', ['apply', 'reset'])
def test_unsupported_consumer_does_not_commit_gui_overlay(monkeypatch, action):
    ui, audio, saved = make_ui(monkeypatch, True)
    before = ui.config.get_session_overlay()
    audio.supports_live_latencies = False
    assert (ui._on_apply if action == 'apply' else ui._on_reset)(None) is False
    assert ui.config.get_session_overlay() == before
    assert_state(audio, (34, 0))
    assert saved == []


class OrderedLock:
    """Fail immediately on inversion/reentrancy, never block a test thread."""
    def __init__(self, rank, held):
        self.rank, self.held = rank, held
    def __enter__(self):
        assert not self.held or self.held[-1] < self.rank, 'lock order inversion'
        self.held.append(self.rank)
        return self
    def __exit__(self, *exc):
        assert self.held.pop() == self.rank


def test_latency_and_startup_abort_share_lock_order_without_blocking():
    audio, _ = make_audio()
    held = []
    audio._loopback_lock = OrderedLock(1, held)
    audio._lock = OrderedLock(2, held)
    audio.set_latencies(50, 10)
    assert_state(audio, (50, 10))
    audio._running = audio._starting = audio._stopping = audio._shutdown_pending = False
    audio._start_abort = threading.Event(); audio._stop = threading.Event()
    audio._sink_wait_timeout = audio._sink_poll_interval = 1
    audio._wait_target = Mock(return_value=True)
    audio._save_default_sink = Mock()
    cleanup_locks = []
    audio._cleanup_owned_modules = Mock(side_effect=lambda: cleanup_locks.append(tuple(held)))
    for sink in (audio.sink1, audio.sink2):
        sink.target = 'inert'; sink.create_null = Mock(return_value='null')
    def abort_after_creation():
        audio.begin_shutdown()
        return 'combined'
    audio.comb = NS(create=Mock(side_effect=abort_after_creation))
    assert audio.start() is False
    # The top-of-start cleanup now runs under _loopback_lock
    # (it mutates the module-ID fields stop()'s teardown and the monitor
    # mutate under that lock), so the first cleanup holds (1,), and the
    # post-create abort cleanup still holds both locks in order.
    assert cleanup_locks == [(1,), (1, 2)]
    assert not audio._running and not audio._starting
    assert audio._shutdown_pending
    assert held == []


def test_all_lexically_nested_combiner_locks_follow_one_order():
    tree = ast.parse((ROOT / 'audio/combiner.py').read_text())
    orders = []
    def visit(node, held=()):
        if isinstance(node, ast.With):
            for item in node.items:
                expr = ast.unparse(item.context_expr)
                if expr in ('self._lock', 'self._loopback_lock'):
                    assert not (expr == 'self._loopback_lock' and 'self._lock' in held)
                    held += (expr,)
            if len(held) == 2: orders.append(held)
        for child in ast.iter_child_nodes(node): visit(child, held)
    visit(tree)
    assert orders
    assert set(orders) == {('self._loopback_lock', 'self._lock')}


@pytest.mark.parametrize('mode', ['false', 'exception', 'success'])
@pytest.mark.parametrize('pair_api', [False, True])
def test_unmarked_legacy_setter_is_not_invoked_or_prepublished(mode, pair_api):
    runtime = RuntimeState(); runtime.set_latencies(34, 0)
    backend = {'target': (34, 0)}
    def obsolete_setter(*args, **kwargs):
        backend['target'] = args[:2]  # unsafe partial adapter mutation
        if mode == 'exception': raise RuntimeError('partial failure')
        return mode == 'success'
    adapter = NS(set_latencies=Mock(side_effect=obsolete_setter))
    bus = EventBus(); receipts = []; bus.subscribe('ConfigChanged', receipts.append)
    handler = ConfigChangeHandler(bus, Mock(), runtime, audio_combiner=adapter)
    result = (handler.handle_latency_pair(50, 10) if pair_api else
              handler.handle_change('AUDIO.LAT1', 34, 50))
    assert result is False
    adapter.set_latencies.assert_not_called()
    assert runtime.get_latencies() == backend['target'] == (34, 0)
    assert receipts and all(e.applied_live is False for e in receipts)
    assert handler.handle_latency_pair(34, 0) is False  # not false success on OLD
    assert backend['target'] == (34, 0)


@pytest.mark.parametrize('offset,valid', [(-1, True), (0, True), (1, False)])
@pytest.mark.parametrize('as_text', [False, True])
def test_read_count_platform_boundary_without_allocating(offset, valid, as_text):
    import sys
    value = sys.maxsize + offset
    c = config({'ASHA': {'READ_BUF_SIZE': str(value) if as_text else value}})
    assert c.get('ASHA.READ_BUF_SIZE', int) == value
    errors = ConfigValidator.validate(c, CONFIG_SCHEMA)
    assert (not any('ASHA.READ_BUF_SIZE' in e for e in errors)) is valid


@pytest.mark.parametrize('value', ['NaN', 'inf', '-inf', float('inf'), float('nan'),
                                  'not-a-count', '1e100', '1e1000', 10**400, str(10**400), -1, 0])
def test_invalid_read_counts_rejected(value):
    errors = ConfigValidator.validate(config({'ASHA': {'READ_BUF_SIZE': value}}), CONFIG_SCHEMA)
    assert any('ASHA.READ_BUF_SIZE' in e for e in errors)


@pytest.mark.parametrize('failure', [False, True])
@pytest.mark.parametrize('early_idle', [False, True])
def test_automatic_latency_post_commit_receipt_repairs_early_display(monkeypatch, failure, early_idle):
    from asha_manager.core.events import LatencyAdjusted
    from asha_manager.gui import gtk_manager as gm
    ui, audio, _ = make_ui(monkeypatch, False)
    ui._spin1.value, ui._spin2.value = 34, 0
    queued = []; displays = []
    def idle(fn):
        if early_idle:
            fn(); displays.append((ui._spin1.value, ui._spin2.value))
        else:
            queued.append(fn)
    monkeypatch.setattr(gm, 'GLib', NS(idle_add=idle))
    # Production subscription order: GTK constructor first, application audio
    # registration later. Immediate idle execution exercises the original race.
    audio.register_events()
    receipts = []; audio.event_bus.subscribe('ConfigChanged', receipts.append)
    if failure: audio.sink2.fail_values.add(10)
    audio.event_bus.publish(LatencyAdjusted(asha_latency=50, bt_latency=10))
    for fn in queued:
        fn(); displays.append((ui._spin1.value, ui._spin2.value))
    expected = (34, 0) if failure else (50, 10)
    assert_state(audio, expected)
    assert (ui._spin1.value, ui._spin2.value) == expected
    if early_idle: assert displays[0] == (34, 0)
    if failure:
        assert all(pair == (34, 0) for pair in displays)
        assert not receipts
    else:
        assert len(receipts) == 2 and all(e.applied_live for e in receipts)
        assert displays[-1] == expected
    assert ui.config.get_session_overlay() == {}


def test_queued_receipts_read_latest_committed_runtime(monkeypatch):
    from asha_manager.core.events import LatencyAdjusted
    from asha_manager.gui import gtk_manager as gm
    ui, audio, _ = make_ui(monkeypatch, False)
    queued = []
    monkeypatch.setattr(gm, 'GLib', NS(idle_add=lambda fn: queued.append(fn)))
    audio.register_events()
    audio.event_bus.publish(LatencyAdjusted(asha_latency=50, bt_latency=10))
    audio.event_bus.publish(LatencyAdjusted(asha_latency=60, bt_latency=20))
    # Even out-of-order queued refreshes must not restore a stale captured pair.
    for fn in reversed(queued): fn()
    assert (ui._spin1.value, ui._spin2.value) == audio.runtime.get_latencies() == (60, 20)

