"""Automatic GATT policy (11 GATT keys) at their real consumers.

GattManager/GATTOperationBatcher (batch writes) and AshaMonitor (state-change
one-shot bluetoothctl script) share one frozen GattManagerSettings built by
bootstrap. No real Bluetooth, D-Bus or subprocess is used.
"""
import math
import threading
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import gatt as gatt_module
from asha_manager.bluetooth.gatt import GATTOperationBatcher
from asha_manager.bluetooth.gatt_manager import GattManager
from asha_manager.bluetooth.gatt_outcome import GattOutcome
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBUS_REPLY_TIMEOUT_MAX, GattManagerSettings
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_gatt_trigger_session import MAC, NAME, _make_monitor

KEYS = [key for key, _hint in GattManagerSettings.CONFIG_KEYS.values()]
UUID = '0000abcd-0000-1000-8000-00805f9b34fb'


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def build(data=None):
    return bootstrap_settings('gatt_settings', config(data or {}))


def direct(**over):
    base = dict(allow=True, trigger_mode='increment', trigger_duration=0.3, frequency_int=3,
                batch_per_call_timeout='random:2.0,4.0', batch_timeout=15.0, max_concurrent=3,
                volume_id=UUID, volume_value='0xff', volume_sec_id=UUID, volume_sec_value='0xff',
                batch_per_call_timeout_resolved=2.0)
    base.update(over)
    return GattManagerSettings(**base)


def preflight(data):
    return ConfigValidator.validate(config(data), CONFIG_SCHEMA)


def poke(settings, returncode=0, stdout='', stderr=''):
    monitor, logger = _make_monitor()
    monitor._gatt_settings = settings
    proc = Mock(returncode=returncode, stdout=stdout, stderr=stderr)
    with patch('asha_manager.bluetooth.asha_monitor.subprocess.run', return_value=proc) as run, \
            patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        outcome = monitor.perform_gatt_operations(MAC, NAME, 'secondary')
    return outcome, run, logger


# ------------------------------------------------------------------ defaults / snapshot

def test_defaults_are_unchanged():
    settings = build()
    g = DEFAULTS['GATT']
    assert (settings.allow, settings.trigger_mode, settings.trigger_duration, settings.frequency_int,
            settings.max_concurrent, settings.batch_timeout, settings.volume_sec_id,
            settings.bluetoothctl_timeout, settings.fail_log_excerpt_chars) == (
        g['ALLOW'], g['TRIGGER_MODE'], g['TRIGGER_DURATION'], g['FREQUENCY_INT'], g['MAX_CONCURRENT'],
        g['BATCH_TIMEOUT'], g['VOLUME_SEC_ID'], g['BLUETOOTHCTL_TIMEOUT'], g['FAIL_LOG_EXCERPT_CHARS'])
    assert settings.fail_markers == tuple(g['FAIL_MARKERS'])
    assert 2.0 <= settings.batch_per_call_timeout_resolved <= 4.0


def test_profile_is_frozen_and_owns_immutable_collections():
    source = ['Failed To Write']
    settings = direct(fail_markers=source, bluetoothctl_cmd=['btctl', '--x'])
    source.append('x')
    assert settings.fail_markers == ('failed to write',)
    assert settings.bluetoothctl_cmd == ('btctl', '--x')
    with pytest.raises(FrozenInstanceError):
        settings.allow = False


def test_nested_aliases_and_precedence_reach_the_profile():
    cfg = {'GATT': {'Allow': False, 'Trigger': {'Modes': 'fixed', 'Duration_s': 0.7},
                    'Frequency_int': 5, 'Volume_Sec': {'ID': 'abcd'}}}
    settings = build(cfg)
    assert (settings.allow, settings.trigger_mode, settings.trigger_duration,
            settings.frequency_int, settings.volume_sec_id) == (False, 'fixed', 0.7, 5, 'abcd')
    with patch.dict('os.environ', {'ASHA_GATT_FREQUENCY_INT': '2'}):
        settings = bootstrap_settings('gatt_settings', config(cfg, ['--gatt-frequency-int', '4']))
    assert settings.frequency_int == 2


def test_carried_fields_keep_their_own_owners():
    settings = build({'GATT': {'VOLUME_ID': 'fedc', 'SCRIPT_TEMPLATE': 'a %s\nb %s\nc %s\n'},
                      'BTP': {'BLUETOOTHCTL_CMD': ['ctl', '-x']}})
    assert (settings.volume_id, settings.script_template, settings.bluetoothctl_cmd) == (
        'fedc', 'a %s\nb %s\nc %s\n', ('ctl', '-x'))


# ------------------------------------------------------------------ batch path

def batch_owner(settings, devices=(('P', 'Left', 'primary'), ('S', 'Right', 'secondary'))):
    dm = Mock(); dm.list_connected.return_value = list(devices)
    dm.get_vol.side_effect = lambda mac, default: default
    backend = Mock(); backend.write_characteristic.return_value = True
    with patch('asha_manager.bluetooth.gatt_manager.GATTOperationBatcher'):
        owner = GattManager(settings, Mock(), backend, dm)
    stop = Mock(); stop.is_set.return_value = False; stop.wait.return_value = False
    owner._batcher.batch_gatt.side_effect = lambda devs, task, budget: [task(*d, stop, budget) for d in devs]
    return owner, backend, stop


@pytest.mark.parametrize('mode,expected', [('increment', [0.25, 0.5, 0.75]), ('fixed', [0.25] * 3),
                                            ('constant', [0.25] * 3)])
def test_batch_uses_mode_duration_frequency_sec_uuid_and_resolved_budget(mode, expected):
    settings = build({'GATT': {'TRIGGER_MODE': mode, 'TRIGGER_DURATION': 0.25, 'FREQUENCY_INT': 3,
                               'VOLUME_SEC_ID': 'beef', 'BATCH_PER_CALL_TIMEOUT': 3.5}})
    owner, backend, stop = batch_owner(settings, devices=[('S', 'Right', 'secondary')])
    owner.trigger_volume()
    assert [c.args[0] for c in stop.wait.call_args_list] == expected
    assert {c.args[1] for c in backend.write_characteristic.call_args_list} == {'beef'}
    assert {c.kwargs['timeout'] for c in backend.write_characteristic.call_args_list} == {3.5}
    assert owner._batcher.batch_gatt.call_args.args[2] == 3.5


def test_zero_frequency_performs_no_batch_write_and_allow_false_skips():
    owner, backend, _ = batch_owner(build({'GATT': {'FREQUENCY_INT': 0}}))
    owner.trigger_volume(); backend.write_characteristic.assert_not_called()
    owner, backend, _ = batch_owner(build({'GATT': {'ALLOW': False}}))
    owner.trigger_volume(); owner._batcher.batch_gatt.assert_not_called()


def test_random_per_call_budget_is_sampled_once_per_session():
    cfg = config({'GATT': {'BATCH_PER_CALL_TIMEOUT': 'random:1.0,9.0'}})
    with patch('asha_manager.config.loader.random.uniform', side_effect=[1.5, 8.5]) as sample:
        settings = bootstrap_settings('gatt_settings', cfg)
    assert settings.batch_per_call_timeout_resolved == 1.5 and sample.call_count == 1
    owner, backend, _ = batch_owner(settings)
    owner.trigger_volume(); owner.trigger_volume()
    assert {c.kwargs['timeout'] for c in backend.write_characteristic.call_args_list} == {1.5}


def test_max_concurrent_and_batch_timeout_reach_the_real_batcher():
    settings = build({'GATT': {'MAX_CONCURRENT': 7, 'BATCH_TIMEOUT': 0.05}})
    with patch.object(gatt_module, 'ThreadPoolExecutor') as pool:
        batcher = GATTOperationBatcher(settings, Mock(), settings.batch_per_call_timeout_resolved)
    pool.assert_called_once_with(max_workers=7)
    batcher.shutdown()
    real = GATTOperationBatcher(settings, Mock(), 1.0)
    release = threading.Event(); seen = []
    def task(mac, name, dtype, stop, budget):
        seen.append(budget); release.wait(2)
    try:
        with patch.object(gatt_module.concurrent.futures, 'as_completed',
                          wraps=gatt_module.concurrent.futures.as_completed) as waited:
            real.batch_gatt([('P', 'L', 'primary')], task)
        assert waited.call_args.kwargs['timeout'] == 0.05 and seen == [1.0]
    finally:
        release.set(); real.shutdown()


def test_direct_invalid_max_concurrent_is_refused_not_replaced_by_one():
    with pytest.raises(ValueError):
        GATTOperationBatcher(Mock(max_concurrent=0, batch_timeout=1.0), Mock(), 1.0)


# ------------------------------------------------------------------ state-change path

def test_state_change_sequence_uses_mode_duration_and_frequency():
    monitor, _ = _make_monitor()
    monitor._gatt_settings = build({'GATT': {'TRIGGER_MODE': 'increment', 'TRIGGER_DURATION': 0.2,
                                             'FREQUENCY_INT': 2}})
    monitor.perform_gatt_operations = Mock(return_value='backend_confirmed')
    with patch('asha_manager.bluetooth.asha_monitor.time.sleep') as sleep:
        monitor._run_device_sequence_locked(MAC, NAME, 'primary')
    assert [c.args[0] for c in sleep.call_args_list] == [0.2, 0.4]
    assert monitor.perform_gatt_operations.call_count == 2


def test_state_change_allow_false_does_not_fire():
    monitor, logger = _make_monitor()
    monitor._gatt_settings = build({'GATT': {'ALLOW': False}})
    monitor.fire_gatt_for_all_devices = Mock()
    monitor._handle_state_change_gatt({'type': 'state_change', 'new_state': 'STREAMING'})
    monitor.fire_gatt_for_all_devices.assert_not_called()
    assert logger.find('GATT Allow is false')


def test_script_uses_sec_uuid_timeout_and_configured_argv():
    settings = build({'GATT': {'VOLUME_SEC_ID': 'beef', 'BLUETOOTHCTL_TIMEOUT': 2.5},
                      'BTP': {'BLUETOOTHCTL_CMD': ['ctl', '-a']}})
    outcome, run, _ = poke(settings)
    assert run.call_args.args[0] == ['ctl', '-a']
    assert run.call_args.kwargs['timeout'] == 2.5
    assert 'gatt.select-attribute beef\n' in run.call_args.kwargs['input']


def test_configured_fail_markers_are_case_normalized_and_classify_failure():
    settings = build({'GATT': {'FAIL_MARKERS': ['Write Rejected']}})
    outcome, _, logger = poke(settings, stdout='[CHG] ... WRITE REJECTED by peer')
    assert outcome == GattOutcome.UNCONFIRMED and logger.find('marker=write rejected')
    outcome, _, _ = poke(settings, stdout='failed to write (a default marker, not configured)')
    assert outcome == GattOutcome.BACKEND_CONFIRMED


def test_explicit_empty_fail_markers_disable_text_checks_as_documented():
    outcome, _, _ = poke(build({'GATT': {'FAIL_MARKERS': []}}), stdout='Failed to write')
    assert outcome == GattOutcome.BACKEND_CONFIRMED
    outcome, _, _ = poke(build(), stdout='Failed to write')
    assert outcome == GattOutcome.UNCONFIRMED


def test_excerpt_length_is_exact_configured_limit():
    output = 'failed to write ' + 'x' * 500
    _, _, logger = poke(build({'GATT': {'FAIL_LOG_EXCERPT_CHARS': 25}}), stdout=output)
    line = logger.find('GATT operations FAILED')[0]
    assert line.endswith('output=' + ' '.join(output.split())[:25])


# ------------------------------------------------------------------ validation

@pytest.mark.parametrize('field,value', [
    ('allow', 'yes'), ('allow', 1),
    ('trigger_mode', ''), ('trigger_mode', '   '), ('trigger_mode', 'fixed\nx'), ('trigger_mode', 3),
    ('trigger_duration', -0.1), ('trigger_duration', math.nan), ('trigger_duration', math.inf),
    ('trigger_duration', True),
    ('frequency_int', -1), ('frequency_int', 1.5), ('frequency_int', True),
    ('max_concurrent', 0), ('max_concurrent', 33), ('max_concurrent', 2.0),
    ('batch_timeout', 0), ('batch_timeout', math.inf), ('batch_timeout', threading.TIMEOUT_MAX * 2),
    ('batch_per_call_timeout_resolved', 0), ('batch_per_call_timeout_resolved', None),
    ('batch_per_call_timeout_resolved', DBUS_REPLY_TIMEOUT_MAX * 2),
    ('bluetoothctl_timeout', 0), ('bluetoothctl_timeout', math.nan),
    ('volume_sec_id', ''), ('volume_sec_id', 'xyz1'), ('volume_sec_id', '12345'),
    ('volume_sec_id', '0000abcd-0000-1000-8000-00805f9b34f'), ('volume_sec_id', None),
    ('fail_markers', ['ok', '']), ('fail_markers', [' ']), ('fail_markers', 'failed'),
    ('fail_markers', [3]), ('fail_markers', ['a\0b']),
    ('fail_log_excerpt_chars', 19), ('fail_log_excerpt_chars', 10001), ('fail_log_excerpt_chars', 30.0),
])
def test_direct_profile_rejects_unusable_values(field, value):
    with pytest.raises(ValueError):
        direct(**{field: value})


def test_increment_total_wait_must_fit_platform_timeout():
    with pytest.raises(ValueError, match='GATT.TRIGGER_DURATION \\* GATT.FREQUENCY_INT'):
        direct(trigger_duration=threading.TIMEOUT_MAX / 2, frequency_int=3)
    direct(trigger_mode='fixed', trigger_duration=threading.TIMEOUT_MAX / 2, frequency_int=3)
    direct(trigger_duration=threading.TIMEOUT_MAX, frequency_int=0)


@pytest.mark.parametrize('value', ['beef', 'BEEF', 'deadbeef', UUID, UUID.upper()])
def test_accepted_uuid_forms_match_primary_volume_id(value):
    assert direct(volume_sec_id=value).volume_sec_id == value


@pytest.mark.parametrize('key,value', [
    ('TRIGGER_MODE', ''), ('TRIGGER_DURATION', -1), ('TRIGGER_DURATION', 'nan'),
    ('FREQUENCY_INT', -1), ('MAX_CONCURRENT', 0), ('BATCH_TIMEOUT', 0),
    ('BATCH_PER_CALL_TIMEOUT', 0), ('BLUETOOTHCTL_TIMEOUT', 0), ('VOLUME_SEC_ID', 'nope'),
    ('FAIL_MARKERS', ['']), ('FAIL_MARKERS', [1]), ('FAIL_LOG_EXCERPT_CHARS', 5), ('ALLOW', 'maybe'),
])
def test_bad_values_fail_preflight_once(key, value):
    errors = preflight({'GATT': {key: value}})
    assert sum(f'GATT.{key}' in e for e in errors) == 1, errors


def test_profile_only_rules_are_reported_by_preflight():
    errors = preflight({'GATT': {'VOLUME_SEC_ID': 'nope'}})
    assert any(e.startswith('Automatic GATT policy: GATT.VOLUME_SEC_ID') for e in errors), errors
    errors = preflight({'GATT': {'TRIGGER_DURATION': threading.TIMEOUT_MAX / 2, 'FREQUENCY_INT': 3}})
    assert any('Automatic GATT policy: GATT.TRIGGER_DURATION * GATT.FREQUENCY_INT' in e for e in errors)


def test_preflight_does_not_sample_random_wrapper():
    with patch('asha_manager.config.loader.random.uniform', side_effect=AssertionError('sampled')):
        # PL.COOLDOWN's own profile samples its default wrapper; pin it static.
        assert not [e for e in preflight({'GATT': {'BATCH_PER_CALL_TIMEOUT': 'random:1.0,2.0'},
                                          'PL': {'COOLDOWN': 1}}) if 'GATT' in e]


def test_failed_conversion_is_rejected_not_defaulted():
    with pytest.raises(ValueError, match='GATT.FREQUENCY_INT'):
        build({'GATT': {'FREQUENCY_INT': 'three'}})
    with pytest.raises(ValueError, match='GATT.BATCH_PER_CALL_TIMEOUT'):
        build({'GATT': {'BATCH_PER_CALL_TIMEOUT': 'soon'}})


# ------------------------------------------------------------------ classification / source

@pytest.mark.parametrize('key', KEYS)
def test_keys_are_explicit_session_restart(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart' and handler.handle_change(key, 'a', 'b') is False


def test_no_duplicate_literal_fallbacks_remain():
    monitor = (ROOT / 'bluetooth/asha_monitor.py').read_text()
    assert 'max(20,' not in monitor and '"bluetoothctl_timeout", 10.0' not in monitor
    assert 'or self._GATT_FAIL_MARKERS' not in monitor and 'or ["bluetoothctl"]' not in monitor
    boot = (ROOT / 'app/wiring.py').read_text()
    assert '"GATT.TRIGGER_MODE", str, "increment"' not in boot
    assert 'GattManagerSettings.from_config(' in boot
    assert 'max_workers = 1' not in (ROOT / 'bluetooth/gatt.py').read_text()


def test_schema_reports_negative_count_and_duration_before_profile():
    for key, value in (('FREQUENCY_INT', -1), ('TRIGGER_DURATION', -1.0)):
        errors = preflight({'GATT': {key: value}})
        assert any(e.startswith(f'GATT.{key}:') for e in errors), errors
    assert CONFIG_SCHEMA['GATT.TRIGGER_DURATION']['max'] == threading.TIMEOUT_MAX


def test_secondary_seam_falls_back_to_the_secondary_keys_own_defaults(monkeypatch):
    # A settings object without the secondary fields uses GATT.VOLUME_SEC_*
    # registry defaults, never the primary keys' defaults.
    from dataclasses import fields
    from types import SimpleNamespace
    full = build()
    partial = SimpleNamespace(**{f.name: getattr(full, f.name) for f in fields(full)
                                 if f.name not in ('volume_sec_id', 'volume_sec_value')})
    monkeypatch.setitem(DEFAULTS['GATT'], 'VOLUME_SEC_ID', 'cafe')
    monkeypatch.setitem(DEFAULTS['GATT'], 'VOLUME_SEC_VALUE', '0x7f')
    _outcome, run, _ = poke(partial)
    script = run.call_args.kwargs['input']
    assert 'gatt.select-attribute cafe\n' in script
    assert '0x7f' in script
    assert DEFAULTS['GATT']['VOLUME_ID'] not in script and DEFAULTS['GATT']['VOLUME_VALUE'] not in script


def test_bootstrap_gatt_fallbacks_are_owned_by_their_own_key():
    # Each _gatt_get fallback resolves to DEFAULTS['GATT'][<its own key>],
    # directly or through a module constant bound to exactly that entry.
    import ast
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    constants = {node.targets[0].id: node.value for node in tree.body
                 if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name)}
    def owner(expr):
        expr = constants.get(expr.id, expr) if isinstance(expr, ast.Name) else expr
        assert isinstance(expr, ast.Subscript) and ast.unparse(expr.value.value) == 'DEFAULTS', ast.unparse(expr)
        return 'GATT.' + ast.literal_eval(expr.slice)
    calls = [n for n in ast.walk(tree) if isinstance(n, ast.Call) and getattr(n.func, 'id', None) == '_gatt_get']
    assert calls
    for call in calls:
        assert owner(call.args[4]) == ast.literal_eval(call.args[2]), call.lineno

