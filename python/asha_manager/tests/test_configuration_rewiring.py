"""Configuration-to-consumer regressions; no real radios, bus or commands."""
import ast
import copy
import importlib.util
import json
import sys
import threading
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import ConnectionDelaySettings
from asha_manager.core.state import RuntimeState

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def clean_environment(monkeypatch):
    import os
    for key in tuple(os.environ):
        if key.startswith('ASHA_'):
            monkeypatch.delenv(key)


def config(data=None, argv=()):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)),
                                       file_data=data or {}), DEFAULTS)


def bootstrap_settings(name, cfg):
    """Execute the actual settings-construction expression, not a test copy.

    Excludes Bootstrap.create's process, bus, filesystem and worker startup.
    """
    import asha_manager.app.wiring as module
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    call = next(n.value for n in ast.walk(tree) if isinstance(n, ast.Assign)
                and any(isinstance(t, ast.Name) and t.id == name for t in n.targets))
    scope = dict(vars(module), config=cfg, use_dbus=False,
                 batch_per_call_timeout_float=(cfg.get_cv("GATT.BATCH_PER_CALL_TIMEOUT").get() if name == "gatt_settings" else None),
                 automatic_volume_defaults=module.AutomaticVolumeDefaults.from_config(cfg),
                 audio_session=module.AudioSessionSettings.from_config(cfg),
                 thread_settings=module.ThreadSettings.from_config(cfg))
    return eval(compile(ast.Expression(call), str(ROOT / 'app/wiring.py'), 'eval'), scope)



def force_fields(obj, **changes):
    """Write fields of a (possibly frozen) carrier on purpose.

    Simulates a writer that bypasses immutability, so tests can inject
    invalid values into a capture or show that consumers ignore later edits.
    """
    for name, value in changes.items():
        object.__setattr__(obj, name, value)
    return obj

@pytest.mark.parametrize('flag', ['--connection-delay', '--delay-connection-seconds'])
def test_delay_cli_numeric_and_legacy_enable(flag):
    from asha_manager.bluetooth.delay import ConnectionDelayManager
    cfg = config(argv=[flag, '5'])
    settings = bootstrap_settings('delay_settings', cfg)
    # Consumer must ignore even deliberately contradictory raw arguments/ENV.
    with patch.dict('os.environ', {'ASHA_DELAY_CONNECTION_SECONDS': '999'}):
        manager = ConnectionDelayManager(settings, Mock(), NS(connection_delay='bad'))
    assert manager.seconds == 5.0 and isinstance(manager.seconds, float)
    assert manager.enabled is True


@pytest.mark.parametrize('enabled', [True, False])
def test_delay_resolved_precedence_and_explicit_enable(enabled, monkeypatch):
    monkeypatch.setenv('ASHA_DELAY_CONNECTION_SECONDS', '9')
    cfg = config({'DELAY': {'CONNECTION_SECONDS': 3, 'CONNECTION_ENABLED': enabled}},
                 ['--connection-delay', '5'])
    settings = bootstrap_settings('delay_settings', cfg)
    assert settings.connection_seconds == 9
    assert settings.enabled is enabled


def test_delay_custom_environment_and_validation(monkeypatch):
    monkeypatch.setenv('CUSTOM_DELAY', '11')
    cfg = config({'ENV': {'DELAY_SECONDS_KEY': 'CUSTOM_DELAY'}}, ['--connection-delay', '5'])
    assert ConnectionDelaySettings.from_config(cfg).connection_seconds == 11
    monkeypatch.setenv('CUSTOM_DELAY', 'not-a-number')
    assert any('DELAY.CONNECTION_SECONDS' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


def audio_fixture(save=True):
    from asha_manager.audio.combiner import AudioCombinerManager
    from asha_manager.core.event_bus import EventBus
    audio = AudioCombinerManager.__new__(AudioCombinerManager)
    audio.runtime = RuntimeState(); audio.runtime.set_latencies(34, 0)
    audio._lat1, audio._lat2 = 34, 0
    audio._lock = threading.Lock(); audio._loopback_lock = threading.Lock()
    audio.sink1 = NS(latency=34, loopback_id=None)
    audio.sink2 = NS(latency=0, loopback_id=None)
    audio.lock_manager = Mock(); audio.logger = Mock(); audio.event_bus = EventBus()
    audio._settings = NS(save_on_apply=save); audio._save_on_apply = save
    saved = []
    audio._save_callback = lambda: saved.append(audio.runtime.get_latencies())
    audio.register_events()
    return audio, saved


@pytest.mark.parametrize('save', [True, False])
def test_automatic_latency_runtime_lock_and_save_are_coherent(save):
    from asha_manager.core.events import LatencyAdjusted
    audio, saved = audio_fixture(save)
    for lat in (39, 44):
        audio.event_bus.publish(LatencyAdjusted(asha_latency=lat, bt_latency=0, reason='auto'))
        assert audio.runtime.get_latencies() == (lat, 0)
        assert (audio.lat1, audio.lat2) == (lat, 0)
        audio.lock_manager.set_latencies.assert_called_with(lat, 0)
    assert saved == ([(39, 0), (44, 0)] if save else [])
    audio.runtime.set_latencies(0, 0)
    audio.set_latencies(44, 0)
    assert audio.runtime.get_latencies() == (44, 0)
    assert len(saved) == (2 if save else 0)  # unchanged application does not save again


def test_failed_audio_application_does_not_publish_new_runtime():
    audio, saved = audio_fixture()
    audio.sink1 = Mock(loopback_id='active')
    audio.sink1.create_loopback.side_effect = RuntimeError('failed')
    with pytest.raises(RuntimeError):
        audio.set_latencies(39, 0)
    assert audio.runtime.get_latencies() == (34, 0)
    assert (audio.lat1, audio.lat2) == (34, 0)
    assert saved == []


@pytest.mark.parametrize('chars', [20, 37, 80])
def test_command_error_preview_config_to_bootstrap_to_log(chars):
    from asha_manager.process import subprocess_cache as module
    settings = bootstrap_settings('cmd_settings', config({'LOG': {'CMD_ERROR_PREVIEW_CHARS': chars}}))
    with patch.object(module.subprocess, 'run', return_value=NS(stdout='x' * 120, returncode=1)), patch.object(module.logger, 'warning') as warning:
        assert module.cached_cmd(['fake'], ttl=0, cmd_settings=settings) == 'x' * 120
    assert warning.call_args.args[-1] == 'x' * chars


def test_marker_bootstrap_to_real_connector_terminal_branch():
    from asha_manager.bluetooth.connector import BluetoothConnector
    settings = bootstrap_settings('connector_settings', config({'BTP': {'DEVICE_NOT_AVAILABLE_MARKER': 'gone-custom'}}))
    connector = BluetoothConnector.__new__(BluetoothConnector)
    # Constructor initialization of the stored marker is also checked from source.
    tree = ast.parse((ROOT / 'bluetooth/connector.py').read_text())
    assign = next(n for n in ast.walk(tree) if isinstance(n, ast.Assign) and any(
        isinstance(t, ast.Attribute) and t.attr == '_device_not_available_marker' for t in n.targets))
    from asha_manager.config.settings import ConnectionVerificationSettings
    connector._verification = ConnectionVerificationSettings.from_settings(settings)
    from asha_manager.config.settings import ConnectionOutcomeSettings
    connector._outcome_settings = ConnectionOutcomeSettings.capture(settings)
    exec(compile(ast.Module(body=[assign], type_ignores=[]), '<marker initialization>', 'exec'),
         {'self': connector, 'settings': settings, 'DEVICE_NOT_AVAILABLE_MARKER': 'not available'})
    connector.settings = settings; connector._use_async = False
    connector._connect_max_retries = 3; connector._shutdown_pending = False
    connector._connect_attempt_timeout = 1; connector._in_progress_marker = 'in-progress'
    connector._is_obsolete = lambda mac: False
    connector._run_connect_cmd = Mock(return_value='Device gone-custom')
    connector.tracer = Mock(); connector.logger = Mock(); connector._connect_raw_snippet_chars = 100
    connector._remove_failed_connection = Mock()  # no physical failure cleanup
    assert connector._connect_via_bluetoothctl('AA:BB:CC:DD:EE:FF') is False
    connector._remove_failed_connection.assert_called_once()
    assert connector._run_connect_cmd.call_count == 1


@pytest.mark.parametrize('clear_devices,clear_processed', [(False, False), (False, True), (True, False), (True, True)])
def test_partial_restart_flags_independent(clear_devices, clear_processed):
    from asha_manager.app.application import Application
    cfg = config({'RECONN': {'PARTIAL_RESTART_CLEAR_DEVICES': clear_devices,
                            'PARTIAL_RESTART_CLEAR_PROCESSED': clear_processed}})
    settings = bootstrap_settings('reconnect_settings', cfg)
    app = Application.__new__(Application)
    from asha_manager.config.settings import ReconnectOperationSettings
    app._reconnect_operation_settings = ReconnectOperationSettings.capture(settings)
    app.logger = Mock(); app.bluetooth = Mock(); app.reconnect_manager = Mock(settings=settings)
    app.connection_delay = Mock(); app.device_manager = Mock(); app.audio = Mock()
    app.audio.is_running.return_value = False
    app._partial_restart()
    assert app.device_manager.clear_all.call_count == int(clear_devices)
    assert app.bluetooth.clear_processed.call_count == int(clear_processed)
    assert app.bluetooth._in_partial_restart is False
    app.bluetooth.initialize_bluetooth.assert_called_once()
    app.audio.force_reapply_latencies.assert_called_once()


@pytest.mark.parametrize('locking', [True, False])
def test_config_lock_toggle_keeps_atomic_replace(tmp_path, locking):
    from asha_manager.config import config_save as module
    path = tmp_path / 'config.json'
    path.write_text('{"CONTROLLER":{"RESTART_ENABLED":true}}')
    cfg = config({'APP': {'CONFIG_PATH': str(path)}, 'PERSIST': {'CONFIG_LOCK': locking}})
    with patch.object(module.fcntl, 'flock') as flock, patch.object(module.os, 'replace', wraps=module.os.replace) as replace:
        assert module.save_latencies_to_config(cfg, Mock(), 39, 1) is True
    assert flock.call_count == (2 if locking else 0)
    assert (tmp_path / 'config.json.lock').exists() is locking
    replace.assert_called_once()
    data = json.loads(path.read_text())
    assert data['AUDIO'] == {'LATENCY': {'LAT1': 39, 'LAT2': 1}}
    assert data['CONTROLLER']['RESTART_ENABLED'] is True


def test_save_cooldown_scoped_and_shutdown_final_save(tmp_path):
    from asha_manager.config import config_save as module
    path = tmp_path / 'config.json'
    cfg = config({'APP': {'CONFIG_PATH': str(path), 'SAVE_CONFIG_COOLDOWN': 5}})
    runtime = RuntimeState(); runtime.set_latencies(39, 0)
    saver = module.LatencyConfigSaver(cfg, Mock(), runtime)
    with patch.object(module.time, 'monotonic', return_value=100):
        assert saver() is True
        runtime.set_latencies(44, 0)
        assert saver() is False
        assert json.loads(path.read_text())['AUDIO']['LATENCY']['LAT1'] == 39
        # Application.shutdown uses the direct, deliberately unthrottled path.
        assert module.save_latencies_to_config(cfg, Mock(), *runtime.get_latencies()) is True
        assert json.loads(path.read_text())['AUDIO']['LATENCY']['LAT1'] == 44
    with patch.object(module.time, 'monotonic', return_value=106):
        runtime.set_latencies(49, 0)
        assert saver() is True
    assert json.loads(path.read_text())['AUDIO']['LATENCY']['LAT1'] == 49


def test_save_disabled_or_failed_does_not_consume_cooldown(tmp_path):
    from asha_manager.config import config_save as module
    cfg = config({'APP': {'CONFIG_PATH': str(tmp_path / 'c.json')}})
    saver = module.LatencyConfigSaver(cfg, Mock(), RuntimeState())
    with patch.object(module, 'save_latencies_to_config', side_effect=[False, True]):
        assert saver() is False
        assert saver() is True


@pytest.mark.parametrize('data,key', [
    ({'GTK': {'WINDOW_TITLE': {}}}, 'GTK.WINDOW_TITLE'),
    ({'CONTROLLER': {'GDBUS_COMMAND': 123}}, 'CONTROLLER.GDBUS_COMMAND'),
    ({'CONTROLLER': {'GDBUS_COMMAND': ['gdbus', {}]}}, 'CONTROLLER.GDBUS_COMMAND'),
    ({'BT': {'INIT_COMMANDS': [['rfkill', 123]]}}, 'BT.INIT_COMMANDS'),
    ({'SNAP': {'THREAD_ROLE_MAP': []}}, 'SNAP.THREAD_ROLE_MAP'),
    ({'REGEX': {'MAC_PATTERN': '['}}, 'REGEX.MAC_PATTERN'),
    ({'DBUS': {'SHORT_UUID_PATTERN': '['}}, 'DBUS.SHORT_UUID_PATTERN'),
    ({'PL': {'AFFECT_SINK': 'nonsense'}}, 'PL.AFFECT_SINK'),
    ({'GTK': {'LATENCY_MIN': 400, 'LATENCY_MAX': 100}}, 'GTK.LATENCY_MIN'),
    ({'APP': {'PRE_CONNECT_DELAY': 'random:-2,-1'}}, 'APP.PRE_CONNECT_DELAY'),
    ({'APP': {'PRE_CONNECT_DELAY': 'random:[1,-2]'}}, 'APP.PRE_CONNECT_DELAY'),
    ({'APP': {'PRE_CONNECT_DELAY': 'random:2,1'}}, 'APP.PRE_CONNECT_DELAY'),
    ({'APP': {'PRE_CONNECT_DELAY': 'static:nan'}}, 'APP.PRE_CONNECT_DELAY'),
    ({'AUDIO': {'LAT1': 'static:600'}}, 'AUDIO.LAT1'),
    ({'APP': 42}, 'APP'),
])
def test_validation_fails_before_consumer(data, key):
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert any(key in e for e in errors), errors


@pytest.mark.parametrize('value', ['random:1,2', 'static:0', 'random:[0,1,2]', 0, '0'])
def test_supported_wrapper_and_flexible_numeric_values(value):
    assert ConfigValidator.validate(config({'APP': {'PRE_CONNECT_DELAY': value}}), CONFIG_SCHEMA) == []


def test_defaults_valid_sample_requires_supported_separation_flag_and_permissive_integer_unchanged():
    assert ConfigValidator.validate(config(), CONFIG_SCHEMA) == []
    # The tracked example configuration is the valid real-world sample: every
    # registered setting at its default, kept in step with the registry by
    # validation/example_config.py, so it validates cleanly.
    sample = json.loads((ROOT.parent / 'config.example.json').read_text())
    assert ConfigValidator.validate(config(sample), CONFIG_SCHEMA) == []
    # The unsupported value itself is still rejected.
    sample['APP']['COMPATIBILITY']['SEPARATE_BOOLEAN'] = True      # the example is in the canonical layout
    assert ConfigValidator.validate(config(sample), CONFIG_SCHEMA) == [
        'APP.SEPARATE_BOOLEAN: True (bool); expected one of [False] [canonical: APP.COMPATIBILITY.SEPARATE_BOOLEAN]']
    sample['APP']['COMPATIBILITY']['SEPARATE_BOOLEAN'] = False
    assert ConfigValidator.validate(config(sample), CONFIG_SCHEMA) == []
    assert ConfigValidator.validate(config({'CONTROLLER': {'FAILURE_THRESHOLD': 3.9}}), CONFIG_SCHEMA) == []


@pytest.mark.parametrize('root', [None, 42, [], 'text'])
def test_invalid_root_is_clear_error(root):
    from asha_manager.config.migration import ConfigMigration
    with pytest.raises(ValueError, match='root.*object'):
        ConfigMigration.migrate_if_needed(root)


def test_migration_preserves_modern_values_and_input():
    from asha_manager.config.migration import ConfigMigration
    data = {'Devices': {'Primary': ['Aid']}, 'CONTROLLER': {'RESTART_ENABLED': True},
            'DBUS': {'ADAPTER_PATH': '/org/bluez/hci7'}, 'AUDIO': {'LAT1': 77},
            'AudioCombiner': {'Lat1': 55, 'Lat2': 12}}
    original = copy.deepcopy(data)
    result = ConfigMigration.migrate_if_needed(data)
    assert data == original
    assert result['AUDIO']['LAT1'] == 77 and result['AUDIO']['LAT2'] == 12
    assert result['CONTROLLER'] == data['CONTROLLER'] and result['DBUS'] == data['DBUS']
    assert result['APP']['PRIMARY_DEVICES'] == ['Aid']


def test_unknown_keys_and_alias_conflicts_warn_without_changing_priority():
    data = {'PL': {'ENABLD': True}, 'GATT': {'VOLUME_VALUE': '0xD0', 'Volume': {'Value': '0xE0'}}}
    errors, warnings = ConfigValidator.file_diagnostics(data)
    assert errors == []
    assert any('PL.ENABLD' in x and 'unknown' in x for x in warnings)
    assert any('conflicts' in x and 'wins' in x for x in warnings)
    assert config(data).get('GATT.VOLUME_VALUE', str) == '0xE0'


@pytest.mark.parametrize('mode', ['missing', 'raises', 'false'])
def test_live_failure_never_reports_success(mode):
    from asha_manager.config.change_handler import ConfigChangeHandler
    from asha_manager.core.event_bus import EventBus
    bus = EventBus(); events = []; bus.subscribe('ConfigChanged', events.append)
    handler = ConfigChangeHandler(bus, Mock(), RuntimeState())
    if mode != 'missing':
        handler.register_live_applier('GTK.WINDOW_TITLE', Mock(
            side_effect=RuntimeError('fail')) if mode == 'raises' else lambda value: False)
    assert handler.handle_change('GTK.WINDOW_TITLE', 'old', 'new') is False
    assert events[-1].applied_live is False
    assert 'not applied live' in handler.logger.config.call_args.args[0]


def test_scan_alias_config_to_existing_scanner_setting(monkeypatch):
    cfg = config({'SCAN': {'ON_CMD': 'scan bredr'}})
    assert bootstrap_settings('scanner_settings', cfg).scan_command == 'scan bredr'
    cfg = config({'SCAN': {'ON_CMD': 'scan bredr', 'COMMAND': 'scan le'}})
    assert bootstrap_settings('scanner_settings', cfg).scan_command == 'scan le'
    monkeypatch.setenv('ASHA_SCAN_ON_CMD', 'scan off')
    assert bootstrap_settings('scanner_settings', cfg).scan_command == 'scan off'


@pytest.mark.parametrize('enabled', [True, False])
def test_per_device_volume_controls_existing_effective_volume_path(enabled):
    from asha_manager.process.device_manager import DeviceManager
    from asha_manager.bluetooth.connector import _effective_volume
    lock = Mock(); lock.get_volume.return_value = '0x80'
    dm = DeviceManager(config({'GATT': {'PER_DEVICE_VOLUME': enabled}}), Mock(), lock, RuntimeState())
    assert _effective_volume('AA', 'primary', primary_value='0xff', secondary_value='0xee',
                             loudness=False, device_manager=dm) == ('0x80' if enabled else '0xff')
    assert lock.get_volume.call_count == int(enabled)


@pytest.mark.parametrize('persist', [True, False])
def test_saved_latency_precedence_is_conditional_and_validated(persist):
    from asha_manager.core.lock import ProcessLockManager
    lock = ProcessLockManager.__new__(ProcessLockManager)
    lock._settings = NS(persist_latencies_enabled=persist)
    from asha_manager.config.settings import LockPersistenceSettings
    lock._persistence_settings = LockPersistenceSettings.capture(lock._settings)
    lock._data = {'latencies': {'lat1': 40, 'lat2': 5}}; lock.logger = Mock()
    lock._restore_latencies({'latencies': {'lat1': 70, 'lat2': 'invalid'}})
    assert lock._data['latencies'] == {'lat1': 70 if persist else 40, 'lat2': 5}


def test_custom_short_uuid_pattern_reaches_actual_characteristic_resolution():
    from _bluez_stub import _install_dbus_stub
    # Load an isolated module; restore exact sys.modules identities, including
    # any preexisting dbus/GI objects, on success or failure.
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location('asha_manager.bluetooth.backend._config_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module)
        # An expansion must be a canonical UUID, so the custom
        # pattern now disables expansion instead of expanding two digits.
        for pattern, expected in [('^(?!)', None), ('^[0-9a-f]{4}$', '/device/service/char')]:
            iface = module.BluezDBusInterface(config({'DBUS': {'AGENT': True, 'SHORT_UUID_PATTERN': pattern}}), Mock())
            iface.device_manager = Mock()
            iface.device_manager.GetManagedObjects.return_value = {
                '/device': {'org.bluez.Device1': {'Address': 'AA:BB:CC:DD:EE:FF'}},
                '/device/service': {'org.bluez.GattService1': {'Device': '/device'}},
                '/device/service/char': {'org.bluez.GattCharacteristic1': {
                    'Service': '/device/service', 'UUID': '0000ab12-0000-1000-8000-00805f9b34fb'}}}
            assert iface.resolve_characteristic_path('AA:BB:CC:DD:EE:FF', 'ab12') == expected


def test_cli_organization_preserves_normal_advanced_internal_and_aliases():
    parser = build_cli_parser(); text = parser.format_help()
    for heading in ('Normal user configuration', 'Advanced configuration', 'Internal/debug tuning', 'Compatibility aliases'):
        assert heading in text
    assert '--connection-delay' in text and '--delay-connection-seconds' in text
    assert parser.parse_args(['--connection-delay', '5']).connection_delay == 5.0


def test_scan_alias_reaches_subprocess_stdin_without_real_process():
    from asha_manager.bluetooth import scanner as module
    scanner = module.BluetoothScanner.__new__(module.BluetoothScanner)
    scanner.settings = bootstrap_settings('scanner_settings', config({'SCAN': {'ON_CMD': 'scan bredr'}}))
    scanner._scan_stop = threading.Event(); scanner._scan_wrapper_cmd = []
    scanner._scan_wrapper_unavailable = False; scanner.logger = Mock()
    scanner._build_scan_cmd = lambda: ['fake-bluetoothctl']
    proc = Mock(); proc.poll.return_value = 0
    proc.stdin.write.side_effect = lambda data: scanner._scan_stop.set()
    with patch.object(module.subprocess, 'Popen', return_value=proc), patch.object(module.fcntl, 'fcntl'), patch.object(module.time, 'sleep'):
        scanner._scan_worker_bluetoothctl()
    proc.stdin.write.assert_called_once_with(b'scan bredr\n')
    proc.stdin.close.assert_called_once(); proc.stdout.close.assert_called_once()


def test_manual_latency_pair_not_lost_to_automatic_save_cooldown(tmp_path):
    from asha_manager.config.config_save import LatencyConfigSaver
    from asha_manager.config.change_handler import ConfigChangeHandler
    path = tmp_path / 'config.json'
    cfg = config({'APP': {'CONFIG_PATH': str(path), 'SAVE_CONFIG_COOLDOWN': 100}})
    audio, _ = audio_fixture()
    audio._save_callback = LatencyConfigSaver(cfg, Mock(), audio.runtime)
    handler = ConfigChangeHandler(audio.event_bus, Mock(), audio.runtime, audio_combiner=audio)
    assert handler.handle_change('AUDIO.LAT1', 34, 50)
    assert handler.handle_change('AUDIO.LAT2', 0, 10)
    assert json.loads(path.read_text())['AUDIO'] == {'LATENCY': {'LAT1': 50, 'LAT2': 10}}
    assert audio.runtime.get_latencies() == (50, 10)


@pytest.mark.parametrize('failure', ['exception', 'false'])
def test_failed_latency_handler_reports_failure_and_restores_runtime(failure):
    from asha_manager.config.change_handler import ConfigChangeHandler
    audio, saved = audio_fixture()
    if failure == 'exception':
        audio.set_latencies = Mock(side_effect=RuntimeError('failed'))
    else:
        audio.set_latencies = Mock(return_value=False)
    handler = ConfigChangeHandler(audio.event_bus, Mock(), audio.runtime, audio_combiner=audio)
    assert handler.handle_change('AUDIO.LAT1', 34, 50) is False
    assert audio.runtime.get_latencies() == (34, 0)
    assert saved == []


def test_loopback_negative_result_does_not_persist_success():
    audio, saved = audio_fixture()
    audio.sink1 = Mock(loopback_id='active')
    audio.sink1.create_loopback.return_value = None
    with pytest.raises(RuntimeError, match='Failed to apply'):
        audio.set_latencies(39, 0)
    assert audio.runtime.get_latencies() == (34, 0)
    assert saved == []


@pytest.mark.parametrize('document', [None, 42, [], {'APP': 42}, {'Devices': []}, {'GTK': {'WINDOW_TITLE': {}}}])
def test_invalid_documents_fail_at_bootstrap_before_services(tmp_path, document, capsys):
    from asha_manager.app.wiring import Bootstrap
    path = tmp_path / 'invalid.json'; path.write_text(json.dumps(document))
    args = build_cli_parser().parse_args(['--config', str(path)])
    with pytest.raises(SystemExit) as result:
        Bootstrap.create(args)
    assert result.value.code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert 'Config error:' in capsys.readouterr().err


def test_both_mode_flags_preserve_actual_final_setter_order():
    from asha_manager.bluetooth.manager import BluetoothManager
    from asha_manager.config.settings import SessionModeSettings
    cfg = config({'APP': {'PRIMARY_ONLY': True, 'SECONDARY_ONLY': True}})
    manager = BluetoothManager.__new__(BluetoothManager)
    manager.connect_context = NS(mode_override=None)
    manager._bt_context = NS(mode_override=None)
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    expressions = [n for n in ast.walk(tree) if isinstance(n, ast.Expr)
                   and isinstance(n.value, ast.Call) and isinstance(n.value.func, ast.Attribute)
                   and n.value.func.attr in ('set_primary_only', 'set_secondary_only')]
    expressions.sort(key=lambda n: n.lineno)
    exec(compile(ast.Module(body=expressions, type_ignores=[]), '<bootstrap mode setters>', 'exec'),
         {'bluetooth': manager, 'config': cfg, 'DEFAULTS': DEFAULTS,
          # Bootstrap reads the SessionModeSettings snapshot.
          'session_modes': SessionModeSettings.from_config(cfg)})
    assert manager.connect_context.mode_override == 'secondary_only'
    assert manager._bt_context.mode_override == 'secondary_only'


@pytest.mark.parametrize('data,key', [
    ({'PL': {'HISTORY_SIZE': -1}}, 'PL.HISTORY_SIZE'),
    ({'DBUS': {'UUID_BASE_FMT': 'missing-placeholder'}}, 'DBUS.UUID_BASE_FMT'),
    ({'BTP': {'SERVICES_RESOLVED_TIMEOUT': 4}}, 'BTP.SERVICES_RESOLVED_TIMEOUT'),
])
def test_consumer_specific_shape_domain_errors(data, key):
    assert any(key in e for e in ConfigValidator.validate(config(data), CONFIG_SCHEMA))

