"""AudioSessionSettings and the AUDIO latency refresh audit.

AUDIO.ENABLED, SAVE_ON_APPLY and RESET_LATENCY_ON_RECONNECT, plus the
*configured* LAT1/LAT2, are resolved once per session. The running latency
stays live: GTK Apply/Reset, packet-loss adjustment and the reconnect reset
change it through set_latencies. No real audio server, radio or GTK is used.
"""
import ast
from dataclasses import FrozenInstanceError, asdict
from types import SimpleNamespace
from unittest.mock import MagicMock, Mock, patch

import pytest

import asha_manager.audio.combiner as combiner
from asha_manager.app import application as app_module
from asha_manager.bluetooth import manager as manager_module
from asha_manager.bluetooth import scanner as scanner_module
from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import AudioSessionSettings as Audio
from asha_manager.core.state import RuntimeState
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_lifecycle import _make_audio_settings
from test_configuration_rewiring import force_fields

KEYS = ('AUDIO.ENABLED', 'AUDIO.LAT1', 'AUDIO.LAT2', 'AUDIO.SAVE_ON_APPLY',
        'AUDIO.RESET_LATENCY_ON_RECONNECT')
FLAGS = ('enabled', 'save_on_apply', 'reset_latency_on_reconnect')
BAD_LATENCIES = (-1, 501, True, False, 34.0, '34', None)
BAD_FLAGS = (1, 0, 'true', None)


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def valid(**changes):
    values = dict(enabled=True, lat1=34, lat2=0, save_on_apply=True, reset_latency_on_reconnect=False)
    values.update(changes)
    return Audio(**values)


# --- snapshot -------------------------------------------------------------------

def test_registered_defaults_and_immutability():
    snap = Audio.from_config(config())
    assert asdict(snap) == dict(enabled=DEFAULTS['AUDIO']['ENABLED'], lat1=DEFAULTS['AUDIO']['LAT1'],
                                lat2=DEFAULTS['AUDIO']['LAT2'], save_on_apply=DEFAULTS['AUDIO']['SAVE_ON_APPLY'],
                                reset_latency_on_reconnect=DEFAULTS['AUDIO']['RESET_LATENCY_ON_RECONNECT'])
    assert asdict(snap) == dict(enabled=True, lat1=34, lat2=0, save_on_apply=True, reset_latency_on_reconnect=False)
    assert tuple(key for key, _ in Audio.CONFIG_KEYS.values()) == KEYS
    with pytest.raises(FrozenInstanceError):
        snap.lat1 = 50
    assert Audio.capture(snap) is snap


def test_user_profile_values_from_file():
    # The shape of a real personalised config (LAT1 34, LAT2 0, no saving,
    # reset on reconnect) resolves unchanged.
    snap = Audio.from_config(config({'AUDIO': {'LAT1': 34, 'LAT2': 0, 'SAVE_ON_APPLY': False,
                                               'RESET_LATENCY_ON_RECONNECT': True, 'ENABLED': True}}))
    assert asdict(snap) == dict(enabled=True, lat1=34, lat2=0, save_on_apply=False, reset_latency_on_reconnect=True)


def test_documented_precedence_env_then_cli_then_file():
    # The project's precedence is ENV > CLI > file (see
    # test_false_env_beats_true_cli_even_for_gtk_alias); the snapshot keeps it.
    data = {'AUDIO': {'LAT1': 10, 'LAT2': 20, 'SAVE_ON_APPLY': True, 'RESET_LATENCY_ON_RECONNECT': False}}
    argv = ['--lat1', '120', '--lat2', '130', '--no-save-on-apply', '--reset-latency-on-reconnect',
            '--no-audio-combiner']
    cli = Audio.from_config(config(data, argv=argv))
    assert (cli.lat1, cli.lat2) == (120, 130)
    assert (cli.save_on_apply, cli.reset_latency_on_reconnect, cli.enabled) == (False, True, False)
    with patch.dict('os.environ', {'ASHA_AUDIO_LAT1': '77', 'ASHA_AUDIO_SAVE_ON_APPLY': 'true'}):
        env = Audio.from_config(config(data, argv=argv))
    assert (env.lat1, env.lat2, env.save_on_apply) == (77, 130, True)


@pytest.mark.parametrize('field', ['lat1', 'lat2'])
@pytest.mark.parametrize('value', BAD_LATENCIES)
def test_invalid_latency_rejected_with_key(field, value):
    with pytest.raises(ValueError, match=rf'AUDIO\.{field.upper()} requires an integer 0\.\.500'):
        valid(**{field: value})


@pytest.mark.parametrize('field', FLAGS)
@pytest.mark.parametrize('value', BAD_FLAGS)
def test_non_boolean_switch_rejected_with_key(field, value):
    key = dict((name, key) for name, (key, _) in Audio.CONFIG_KEYS.items())[field]
    with pytest.raises(ValueError, match=rf'{key} requires boolean'):
        valid(**{field: value})


@pytest.mark.parametrize('value', [0, 500])
def test_latency_bounds_inclusive(value):
    assert valid(lat1=value, lat2=value).lat1 == value
    assert Audio.valid_latency(value)


def test_bounds_match_schema_and_lock_restoration():
    for key in ('LAT1', 'LAT2'):
        schema = CONFIG_SCHEMA[f'AUDIO.{key}']
        assert (schema.get('min'), schema.get('max')) == (Audio.LATENCY_MIN, Audio.LATENCY_MAX)
    source = (ROOT / 'core/lock.py').read_text()
    # The restoration check delegates to the owner instead of repeating 0..500.
    assert 'AudioSessionSettings.valid_latency(value)' in source
    assert '<= 500' not in source


@pytest.mark.parametrize('key,value', [('LAT1', 501), ('LAT2', -1), ('SAVE_ON_APPLY', 'maybe')])
def test_schema_reports_invalid_file_values(key, value):
    errors = ConfigValidator.validate(config({'AUDIO': {key: value}}), CONFIG_SCHEMA)
    assert any(f'AUDIO.{key}' in error for error in errors)


def test_failed_conversion_is_rejected_not_defaulted():
    with pytest.raises(ValueError, match='AUDIO.LAT1'):
        Audio.from_config(config({'AUDIO': {'LAT1': 'abc'}}))


# --- bootstrap: one snapshot, no rereads -----------------------------------------

def _create():
    # Bootstrap.create together with the stage methods it calls (the whole composition root).
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    return next(n for n in ast.walk(tree) if isinstance(n, ast.ClassDef) and n.name == 'Bootstrap')


def test_bootstrap_reads_the_audio_session_keys_only_through_the_snapshot():
    reads = [n for n in ast.walk(_create()) if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute)
             and n.func.attr in ('get', 'get_cv') and n.args and isinstance(n.args[0], ast.Constant)
             and n.args[0].value in KEYS]
    assert reads == []
    source = ast.unparse(_create())
    assert source.count('AudioSessionSettings.from_config(config)') == 1
    assert "services.register('audio_session', audio_session)" in source
    assert 'runtime.set_latencies(audio_session.lat1, audio_session.lat2)' in source
    assert 'latency_defaults=(audio_session.lat1, audio_session.lat2)' in source
    assert 'audio_enabled = audio_session.enabled' in source


def test_snapshot_built_before_runtime_seed():
    body = ast.unparse(_create())
    assert body.index('AudioSessionSettings.from_config(config)') < body.index('runtime = RuntimeState()')


def test_bootstrap_carriers_all_receive_the_same_values():
    cfg = config({'AUDIO': {'LAT1': 120, 'LAT2': 45, 'SAVE_ON_APPLY': False, 'RESET_LATENCY_ON_RECONNECT': True}})
    audio = bootstrap_settings('audio_settings', cfg)
    bt = bootstrap_settings('bt_manager_settings', cfg)
    lock = bootstrap_settings('lock_settings', cfg)
    assert (audio.lat1, audio.lat2, audio.save_on_apply) == (120, 45, False)
    assert (bt.lat1_default, bt.lat2_default, bt.reset_latency_on_reconnect) == (120, 45, True)
    assert (lock.lat1_default, lock.lat2_default) == (120, 45)


# --- combiner -------------------------------------------------------------------

def make_combiner(save_callback=None, **changes):
    settings = _make_audio_settings(0.5, 0.05)
    for name, value in changes.items():
        force_fields(settings, **{name: value})
    runtime = RuntimeState()
    context = Mock(logger=Mock(), runtime=runtime, event_bus=Mock())
    return combiner.AudioCombinerManager(context, settings, MagicMock(), save_callback=save_callback), settings


@pytest.mark.parametrize('save', [True, False])
def test_combiner_save_switch_captured_at_construction(save):
    callback = Mock()
    audio, settings = make_combiner(save_callback=callback, save_on_apply=save)
    force_fields(settings, save_on_apply=not save)            # later carrier mutation is ignored
    audio.set_latencies(60, 5)
    assert callback.call_count == int(save)
    assert audio.runtime.get_latencies() == (60, 5)


def test_combiner_manual_change_flushes_when_saving():
    callback = Mock()
    callback.flush = Mock()
    audio, _ = make_combiner(save_callback=callback, save_on_apply=True)
    audio.set_latencies(70, 3, source='manual')
    callback.flush.assert_called_once_with()
    callback.assert_not_called()


def test_combiner_initial_latencies_from_carrier():
    audio, settings = make_combiner(lat1=90, lat2=12)
    force_fields(settings, lat1=1)
    assert (audio._lat1, audio._lat2) == (90, 12)
    assert (audio.sink1.latency, audio.sink2.latency) == (90, 12)


@pytest.mark.parametrize('field,value,key', [('lat1', 501, 'AUDIO.LAT1'), ('lat2', True, 'AUDIO.LAT2'),
                                             ('save_on_apply', 1, 'AUDIO.SAVE_ON_APPLY')])
def test_invalid_combiner_carrier_refused_before_events(field, value, key):
    settings = _make_audio_settings(0.5, 0.05)
    force_fields(settings, **{field: value})
    with patch.object(combiner.threading, 'Event') as event, pytest.raises(ValueError, match=key):
        combiner.AudioCombinerManager(Mock(logger=Mock(), runtime=Mock(), event_bus=Mock()), settings, MagicMock())
    event.assert_not_called()


# --- Bluetooth manager reconnect reset ---------------------------------------

def make_manager(data=None, argv=()):
    cfg = config(data, argv=argv)
    settings = bootstrap_settings('bt_manager_settings', cfg)
    runtime = RuntimeState()
    audio = Mock(manages_runtime_latencies=True)
    context = SimpleNamespace(logger=Mock(), runtime=runtime, event_bus=Mock(), mode_override=None, config=cfg)
    patches = [patch.object(manager_module, name) for name in ('GattManager', 'AshaMonitor', 'ConnectionMonitor')]
    patches += [patch.object(manager_module, 'ThreadPoolExecutor', side_effect=lambda **kw: Mock()),
                patch.object(scanner_module, 'ThreadPoolExecutor')]
    for item in patches:
        item.start()
    try:
        owner = manager_module.BluetoothManager(
            context, Mock(), Mock(), audio, Mock(), Mock(), Mock(), Mock(), settings, Mock(),
            scanner_settings=bootstrap_settings('scanner_settings', cfg),
            connector_settings=bootstrap_settings('connector_settings', cfg))
    finally:
        for item in patches:
            item.stop()
    return owner, settings, audio


def connect(owner, mac='AA:BB:CC:DD:EE:FF'):
    owner.connect_context.mode_override = None
    owner._on_device_connected(SimpleNamespace(mac=mac))


def test_reset_on_every_connection_uses_captured_values():
    owner, settings, audio = make_manager({'AUDIO': {'RESET_LATENCY_ON_RECONNECT': True, 'LAT1': 80, 'LAT2': 9}})
    force_fields(settings, lat1_default=1, lat2_default=2, reset_latency_on_reconnect=False)
    connect(owner)
    connect(owner)                       # first connection and reconnection alike
    assert [c.args for c in audio.set_latencies.call_args_list] == [(80, 9), (80, 9)]
    assert all(c.kwargs == {'source': 'manual'} for c in audio.set_latencies.call_args_list)


def test_no_reset_when_disabled_even_if_carrier_later_enabled():
    owner, settings, audio = make_manager({'AUDIO': {'RESET_LATENCY_ON_RECONNECT': False}})
    force_fields(settings, reset_latency_on_reconnect=True)
    connect(owner)
    audio.set_latencies.assert_not_called()


def test_cli_flag_reaches_reset():
    owner, _, audio = make_manager(argv=['--reset-latency-on-reconnect', '--lat2', '30'])
    connect(owner)
    audio.set_latencies.assert_called_once_with(34, 30, source='manual')


def test_non_runtime_owner_gets_runtime_seed():
    owner, _, audio = make_manager({'AUDIO': {'RESET_LATENCY_ON_RECONNECT': True, 'LAT1': 55, 'LAT2': 4}})
    audio.manages_runtime_latencies = False
    connect(owner)
    assert owner.runtime.get_latencies() == (55, 4)


@pytest.mark.parametrize('field,value,key', [('reset_latency_on_reconnect', 'yes', 'AUDIO.RESET_LATENCY_ON_RECONNECT'),
                                             ('lat1_default', 900, 'AUDIO.LAT1'),
                                             ('lat2_default', None, 'AUDIO.LAT2')])
def test_invalid_manager_carrier_rejected(field, value, key):
    cfg = config()
    settings = bootstrap_settings('bt_manager_settings', cfg)
    force_fields(settings, **{field: value})
    context = SimpleNamespace(logger=Mock(), runtime=RuntimeState(), event_bus=Mock(), mode_override=None, config=cfg)
    with patch.object(manager_module, 'ThreadPoolExecutor') as pools, pytest.raises(ValueError, match=key):
        manager_module.BluetoothManager(context, Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), settings, Mock())
    pools.assert_not_called()


# --- GTK Reset --------------------------------------------------------------------

def make_gtk(latency_defaults=None, data=None):
    from asha_manager.gui.gtk_manager import GtkUIManager
    from test_lifecycle import _runtime_owning_audio, MockLogger
    session = SessionConfig(config(data), logger=MockLogger())
    runtime = RuntimeState(); runtime.set_latencies(34, 0)
    audio = _runtime_owning_audio(runtime)
    handler = ConfigChangeHandler(Mock(), MockLogger(), runtime, audio_combiner=audio)
    from asha_manager.core.event_bus import EventBus
    kwargs = {} if latency_defaults is None else {'latency_defaults': latency_defaults}
    gtk = GtkUIManager(session, MockLogger(), runtime, MagicMock(), EventBus(logger=MockLogger()), audio,
                       change_handler=handler, **kwargs)
    gtk._spin1, gtk._spin2 = MagicMock(), MagicMock()
    return gtk, session, runtime


def test_gtk_reset_uses_session_defaults_without_resolver_read():
    gtk, session, runtime = make_gtk((120, 45), data={'AUDIO': {'LAT1': 1, 'LAT2': 2}})
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        gtk._on_reset(None)
    assert runtime.get_latencies() == (120, 45)
    gtk._spin1.set_value.assert_called_with(120)
    gtk._spin2.set_value.assert_called_with(45)


def test_gtk_reset_after_apply_restores_configured_not_overlay():
    gtk, session, runtime = make_gtk((60, 7))
    gtk._spin1.get_value.return_value, gtk._spin2.get_value.return_value = 200, 100
    gtk._on_apply(None)
    assert runtime.get_latencies() == (200, 100)          # live runtime change
    assert session.get('AUDIO.LAT1', int) == 200           # session overlay
    gtk._on_reset(None)
    assert runtime.get_latencies() == (60, 7)


def test_gtk_without_defaults_resolves_configured_values_once_at_construction():
    # Direct embeddings resolve the configured values in
    # __init__; Reset no longer reads the resolver.
    gtk, session, runtime = make_gtk(data={'AUDIO': {'LAT1': 88, 'LAT2': 11}})
    assert gtk._latency_defaults == (88, 11)
    session._resolver._loader._file_data['AUDIO'] = {'LAT1': 5, 'LAT2': 6}
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        gtk._on_reset(None)
    assert runtime.get_latencies() == (88, 11)


@pytest.mark.parametrize('defaults,key', [((501, 0), 'AUDIO.LAT1'), ((0, True), 'AUDIO.LAT2'),
                                          ((1, 2, 3), r'\(AUDIO.LAT1, AUDIO.LAT2\)')])
def test_gtk_invalid_defaults_rejected(defaults, key):
    with pytest.raises(ValueError, match=key):
        make_gtk(defaults)


# --- Application ------------------------------------------------------------------

def make_app(data=None, snapshot=None, saved=None):
    cfg = config(data)
    objects = {name: Mock() for name in ('bluetooth', 'audio', 'event_bus', 'logger', 'device_manager',
                                         'connection_delay', 'reconnect', 'lock', 'async_manager', 'health')}
    objects.update(config=cfg, runtime=RuntimeState())
    objects['bluetooth'].controller_recovery = None
    objects['audio'].manages_runtime_latencies = True
    objects['lock'].acquire.return_value = True
    objects['lock'].get_latencies.return_value = saved or {}
    if snapshot is not None:
        objects['audio_session'] = snapshot
    services = Mock()
    services.get.side_effect = objects.__getitem__
    services.has.side_effect = lambda name: name == 'audio_session' and snapshot is not None
    services.iterate_services.return_value = ()
    with patch.object(app_module.Bootstrap, 'create', return_value=services), \
            patch.object(app_module.Application, '_setup_signal_handlers'):
        app = app_module.Application(SimpleNamespace())
    app._main_loop = Mock(); app.shutdown = Mock()
    return app, objects


def test_application_default_lat2_from_snapshot_without_config_read():
    with patch.object(ConfigResolver, 'get', wraps=ConfigResolver.get, autospec=True) as get:
        app, _ = make_app({'AUDIO': {'LAT2': 3}}, snapshot=valid(lat2=21))
    assert app._default_lat2 == 21
    assert not any(c.args[1] == 'AUDIO.LAT2' for c in get.call_args_list)


def test_application_default_lat2_falls_back_to_config():
    app, _ = make_app({'AUDIO': {'LAT2': 3}})
    assert app._default_lat2 == 3


def test_application_ignores_non_snapshot_service_value():
    app, _ = make_app({'AUDIO': {'LAT2': 3}}, snapshot=SimpleNamespace(lat2=99))
    assert app._default_lat2 == 3


def test_saved_lock_latencies_restore_with_default_lat2():
    app, objects = make_app(snapshot=valid(lat2=21), saved={'lat1': 70})
    with patch.object(app_module, 'load_latencies_from_config', return_value=(None, None)), \
            patch.object(app_module, 'log_snapshot'):
        app.run()
    objects['audio'].set_latencies.assert_called_once_with(70, 21)


@pytest.mark.parametrize('pair', [(600, 0), (True, 0), ('34', 0), (10, -1), (1.5, 2)])
def test_invalid_config_file_latencies_ignored_with_warning(pair):
    app, objects = make_app(snapshot=valid())
    with patch.object(app_module, 'load_latencies_from_config', return_value=pair), \
            patch.object(app_module, 'log_snapshot'):
        app.run()
    objects['audio'].set_latencies.assert_not_called()
    assert any('invalid' in str(c.args[0]) for c in objects['logger'].warning.call_args_list)


def test_invalid_config_file_latency_warning_reports_owner_bounds():
    # The warning prints AudioSessionSettings bounds, and the
    # accept/ignore decision follows the owner when its bounds move.
    app, objects = make_app(snapshot=valid())
    with patch.object(app_module, 'load_latencies_from_config', return_value=(600, 0)), \
            patch.object(app_module, 'log_snapshot'):
        app.run()
    warning = next(c for c in objects['logger'].warning.call_args_list if 'invalid' in str(c.args[0]))
    assert 'expected integers %d..%d' in warning.args[0] and warning.args[-2:] == (0, 500)
    app, objects = make_app(snapshot=valid())
    with patch.object(app_module, 'load_latencies_from_config', return_value=(600, 0)), \
            patch.object(app_module, 'log_snapshot'), patch.object(Audio, 'LATENCY_MAX', 700):
        app.run()
    objects['audio'].set_latencies.assert_called_once_with(600, 0)


def test_valid_config_file_latencies_applied_when_lock_has_none():
    app, objects = make_app(snapshot=valid())
    with patch.object(app_module, 'load_latencies_from_config', return_value=(500, 0)), \
            patch.object(app_module, 'log_snapshot'):
        app.run()
    objects['audio'].set_latencies.assert_called_once_with(500, 0)
    objects['logger'].warning.assert_not_called()


def test_standard_lock_state_is_always_seeded():
    # Why the config-file branch is unreachable with the real lock manager.
    cfg = config({'AUDIO': {'LAT1': 66, 'LAT2': 6}})
    lock = bootstrap_settings('lock_settings', cfg)
    assert (lock.lat1_default, lock.lat2_default) == (66, 6)


# --- classification, refresh contract and CLI text --------------------------------

@pytest.mark.parametrize('key', ['AUDIO.ENABLED', 'AUDIO.SAVE_ON_APPLY', 'AUDIO.RESET_LATENCY_ON_RECONNECT'])
def test_switches_are_session_scoped(key):
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(key) == 'session_restart'


@pytest.mark.parametrize('key', ['AUDIO.LAT1', 'AUDIO.LAT2'])
def test_latencies_stay_live(key):
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(key) == 'live'


def test_cli_help_describes_actual_behaviour():
    # The legacy spellings keep their help under "Compatibility aliases".
    helps = {action.dest: action.help for action in build_cli_parser()._actions
             if '--save-on-apply' in action.option_strings or '--reset-latency-on-reconnect' in action.option_strings}
    assert 'automatic adjustment' in helps['save_on_apply'] and 'reconnect reset' in helps['save_on_apply']
    assert 'every device connection' in helps['reset_latency_on_reconnect']
    assert 'first connections included' in helps['reset_latency_on_reconnect']

