"""Reconnect operation controls at real consumers, without Bluetooth/native I/O."""
import asyncio
import threading
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch, call
import pytest
from asha_manager.bluetooth import reconnect as module
from asha_manager.config.settings import ReconnectOperationSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_reconnect_backoff_profile import make, run
from test_application_runtime_settings import make as make_app
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

@pytest.mark.parametrize('enabled', [False, True])
@pytest.mark.parametrize('confirmed', [False, True])
def test_gatt_gate_after_success_uses_cached_flag_without_retry(enabled, confirmed):
    cfg, settings, owner = make({'APPLY_GATT_ON_RECONNECT': enabled})
    force_fields(settings, apply_gatt_on_reconnect=not enabled)
    owner.device_manager = Mock(); owner.device_manager.reserve_slot.return_value = True
    owner.device_manager.get_vol.return_value = '0x44'
    owner.backend.write_characteristic.return_value = confirmed
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        run(owner, results=[True])
    assert owner.backend.write_characteristic.call_count == int(enabled)
    assert owner.device_manager.set_vol.call_count == int(enabled and confirmed)
    owner.device_manager.add.assert_called_once()
    assert owner.event_bus.publish.call_count == 2
    assert owner._reconnect_attempt.call_count == 1

@pytest.mark.parametrize('devices,processed', [(False,False),(False,True),(True,False),(True,True)])
def test_partial_restart_flags_are_captured_and_order_preserved(devices, processed):
    cfg, app, objects = make_app({'RECONN': {'PARTIAL_RESTART_CLEAR_DEVICES': devices,
                                           'PARTIAL_RESTART_CLEAR_PROCESSED': processed}})
    cfg._loader._file_data['RECONN'].update(PARTIAL_RESTART_CLEAR_DEVICES=not devices,
                                           PARTIAL_RESTART_CLEAR_PROCESSED=not processed)
    app.audio.is_running.return_value = False
    calls = Mock()
    for name, obj in [('bt', app.bluetooth), ('reconnect', app.reconnect_manager),
                      ('delay', app.connection_delay), ('dm', app.device_manager), ('audio', app.audio)]:
        calls.attach_mock(obj, name)
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')): app._partial_restart()
    expected = [call.bt.stop(), call.reconnect.stop_all(), call.delay.reset()]
    if devices: expected += [call.dm.clear_all()]
    if processed: expected += [call.bt.clear_processed()]
    expected += [call.audio.is_running(), call.bt.initialize_bluetooth(), call.bt.start(), call.audio.force_reapply_latencies()]
    assert calls.mock_calls == expected
    assert app.bluetooth._in_partial_restart is False


def test_partial_restart_marker_restored_on_failure():
    _, app, _ = make_app()
    app.bluetooth.stop.side_effect = RuntimeError('injected')
    with pytest.raises(RuntimeError): app._partial_restart()
    assert app.bluetooth._in_partial_restart is False


def test_sync_total_budget_is_divided_at_actual_commands():
    _, settings, owner = make({'TOTAL_TIMEOUT': .8})
    force_fields(settings, total_timeout=99); owner._use_async = False
    with patch.object(module, 'cached_cmd', side_effect=[settings.bt_connect_marker, 'Connected: yes']) as command:
        assert owner._reconnect_via_bluetoothctl('AA:BB:CC:DD:EE:FF', 2)
    assert [c.kwargs['timeout'] for c in command.call_args_list] == [.4, .4]


def test_async_outer_per_try_and_future_wait_budgets_are_captured():
    _, settings, owner = make({'TOTAL_TIMEOUT': .8, 'ASYNC_TIMEOUT_BUFFER': .3})
    force_fields(settings, total_timeout=99); force_fields(settings, async_timeout_buffer=99)
    owner._use_async = True; owner._async_manager = Mock()
    future = Mock(); budgets = []
    real_wait_for = asyncio.wait_for
    async def wait_for(awaitable, timeout):
        budgets.append(timeout)
        return await real_wait_for(awaitable, timeout)
    outputs = iter([settings.bt_connect_marker, 'Connected: yes'])
    async def run_command(*args, **kwargs): return next(outputs)
    def submit(coro):
        future.result.return_value = asyncio.run(coro)
        return future
    owner._async_manager.run_coroutine_threadsafe.side_effect = submit
    with patch.object(module.asyncio, 'wait_for', side_effect=wait_for), patch.object(module, '_asyncio_to_thread', side_effect=run_command):
        assert owner._reconnect_via_bluetoothctl('AA:BB:CC:DD:EE:FF', 2)
    assert budgets == [.8, .4, .4]
    assert future.result.call_args.kwargs['timeout'] == pytest.approx(1.1)
    assert owner._inflight_futs == {}

@pytest.mark.parametrize('field,bad', [
    ('apply_gatt_on_reconnect', 1), ('partial_restart_clear_devices', 'true'),
    ('partial_restart_clear_processed', None), ('total_timeout', 0), ('total_timeout', True),
    ('total_timeout', float('inf')), ('async_timeout_buffer', True),
    ('async_timeout_buffer', -1), ('async_timeout_buffer', float('nan'))])
def test_invalid_direct_before_locks_executor(field,bad):
    settings = bootstrap_settings('reconnect_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(module.threading, 'Lock') as lock, patch.object(module, 'ThreadPoolExecutor') as executor:
        with pytest.raises(ValueError): module.SecondaryReconnectionManager(settings, Mock(), Mock(), Mock(), Mock())
    lock.assert_not_called(); executor.assert_not_called()

@pytest.mark.parametrize('values', [
    {'TOTAL_TIMEOUT': 0}, {'ASYNC_TIMEOUT_BUFFER': -1}, {'APPLY_GATT_ON_RECONNECT': 'bad'},
    {'PARTIAL_RESTART_CLEAR_DEVICES': 'bad'}, {'PARTIAL_RESTART_CLEAR_PROCESSED': 'bad'},
    {'TOTAL_TIMEOUT': threading.TIMEOUT_MAX, 'ASYNC_TIMEOUT_BUFFER': 1},
])
def test_invalid_preflight_and_bootstrap_capture(values):
    cfg = config({'RECONN': values})
    assert any('RECONN.' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError): ReconnectOperationSettings.capture(bootstrap_settings('reconnect_settings', cfg))


def test_precedence_zero_buffer_and_overlay_restart_contract():
    cfg = config({'RECONN': {'TOTAL_TIMEOUT': 4, 'ASYNC_TIMEOUT_BUFFER': 0}}, ['--reconn-total-timeout=3'])
    with patch.dict('os.environ', {'ASHA_RECONN_TOTAL_TIMEOUT': '2'}): old = ReconnectOperationSettings.from_config(cfg)
    assert old.total_timeout == 2 and old.async_timeout_buffer == 0
    assert ReconnectOperationSettings.from_config(cfg).total_timeout == 3
    overlay = SessionConfig(cfg); overlay.set('RECONN.TOTAL_TIMEOUT', 5)
    assert ReconnectOperationSettings.from_config(overlay).total_timeout == 5
    assert old.total_timeout == 2
    with pytest.raises(FrozenInstanceError): old.total_timeout = 9
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

