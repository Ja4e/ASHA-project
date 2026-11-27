"""Configured CLI verification; commands, native probes and executors are mocked."""
import asyncio
from concurrent.futures import Future
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.settings import ConnectionVerificationSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.backend.bluetoothctl import BluetoothctlBackend
import asha_manager.bluetooth.backend.bluetoothctl as backend_module
import asha_manager.bluetooth.connector as connector_module
import asha_manager.bluetooth.reconnect as reconnect_module
from asha_manager.tests.test_configuration_rewiring import config, bootstrap_settings
from test_configuration_rewiring import force_fields

MAC = 'AA:BB:CC:DD:EE:FF'


@pytest.fixture(autouse=True)
def clean_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def configured(data=None, argv=()):
    base = {'APP': {'RETRY_DELAY':0, 'ENABLE_ASYNC_LOOP':False},
            'BTP': {'BLUETOOTHCTL_CMD':['custom-cli','--plain'], 'DEVICE_NOT_AVAILABLE_MARKER':'GONE'},
            'BT': {'VERIFY_CONNECTED_CMD':'inspect', 'CONNECTED_MARKER':'LINK_UP', 'CONNECTED_NOT_MARKER':'LINK_DOWN'}}
    for section, values in (data or {}).items():
        base.setdefault(section, {}).update(values)
    return config(base, argv), base


def make_connector(settings):
    return connector_module.BluetoothConnector(
        context=Mock(primary_devices=[], secondary_devices=[], blacklist=[]),
        backend=Mock(), device_manager=Mock(), connection_delay=Mock(),
        asha_process=Mock(), packet_loss=Mock(), reconnect_manager=Mock(),
        settings=settings, logger=Mock(), post_connect_executor=Mock())


class ImmediateLoop:
    def run_coroutine_threadsafe(self, coro):
        # Execute the real coroutine branch on this test's thread; no worker/bus.
        future = Future()
        try:
            future.set_result(asyncio.run(coro))
        except BaseException as exc:
            future.set_exception(exc)
        return future


async def inline_call(fn, *args, **kwargs):
    return fn(*args, **kwargs)


@pytest.mark.parametrize('output,expected', [
    ('LINK_UP','connected'), ('LINK_DOWN','disconnected'), ('GONE','missing'),
    ('LINK_UP\nLINK_DOWN','unknown'), ('LINK_DOWN\nLINK_UP','unknown'),
    ('LINK_UP\nGONE','missing'), ('LINK_DOWN\nGONE','missing'),
    ('unrecognized','unknown'), ('','unknown'), (None,'unknown'),
])
def test_profile_classification(output, expected):
    cfg, _ = configured()
    profile = ConnectionVerificationSettings.from_config(cfg)
    assert profile.classify(output) == expected
    assert profile.is_connected(output) is (expected == 'connected')


@pytest.mark.parametrize('output,expected', [('LINK_UP',True), ('LINK_DOWN',False),
    ('LINK_UP\nLINK_DOWN',False), ('LINK_UP\nGONE',False), ('unrecognized',False), (None,False)])
def test_backend_nondefault_profile_is_consumed_by_actual_command(output, expected):
    cfg, _ = configured()
    backend = BluetoothctlBackend(Mock(), Mock(), cfg, Mock(), cmd_settings=Mock())
    with patch.object(backend_module, 'cached_cmd', return_value=output) as command:
        assert backend.is_connected(MAC) is expected
    command.assert_called_once_with(['custom-cli','--plain','inspect',MAC],
                                    ttl=0, cmd_settings=backend._cmd_settings)


def test_inactive_negative_key_now_changes_real_backend_result():
    cfg, _ = configured({'BT':{'CONNECTED_NOT_MARKER':'BLOCKED'}})
    backend = BluetoothctlBackend(Mock(), Mock(), cfg, Mock())
    with patch.object(backend_module, 'cached_cmd', return_value='LINK_UP\nBLOCKED'):
        assert backend.is_connected(MAC) is False
    other_cfg, _ = configured({'BT':{'CONNECTED_NOT_MARKER':'OTHER_NEGATIVE'}})
    other = BluetoothctlBackend(Mock(), Mock(), other_cfg, Mock())
    with patch.object(backend_module, 'cached_cmd', return_value='LINK_UP\nBLOCKED'):
        assert other.is_connected(MAC) is True


@pytest.mark.parametrize('output,expected', [('LINK_UP','connected'), ('LINK_DOWN','disconnected'),
    ('LINK_UP\nLINK_DOWN','disconnected'), ('LINK_UP\nGONE','missing'), ('unknown','disconnected')])
def test_connector_bootstrap_settings_reach_real_fallback(output, expected):
    cfg, _ = configured()
    settings = bootstrap_settings('connector_settings', cfg)
    connector = make_connector(settings)
    try:
        with patch.object(connector_module, 'read_device_property_bool', return_value=None) as probe, \
             patch.object(connector_module, 'cached_cmd', return_value=output) as command:
            assert connector._verify_connected_detail(MAC) == expected
        probe.assert_called_once_with(MAC, 'Connected', logger=connector.logger,
                                      timeout=connector._dbus_probe_timeout)
        assert command.call_args.args[0] == ['custom-cli','--plain','inspect',MAC]
        assert command.call_args.kwargs['ttl'] == 0
        assert command.call_args.kwargs['timeout'] == connector._connect_attempt_timeout
    finally:
        connector.close()


@pytest.mark.parametrize('native_state,expected', [(True,'connected'), (False,'disconnected')])
def test_native_boolean_authority_does_not_consult_contradictory_cli_text(native_state, expected):
    cfg, _ = configured()
    connector = make_connector(bootstrap_settings('connector_settings', cfg))
    try:
        with patch.object(connector_module, 'read_device_property_bool', return_value=native_state), \
             patch.object(connector_module, 'cached_cmd', return_value='LINK_UP\nLINK_DOWN') as command:
            assert connector._verify_connected_detail(MAC) == expected
            command.assert_not_called()
    finally:
        connector.close()


@pytest.mark.parametrize('async_mode', [False, True])
@pytest.mark.parametrize('output,expected', [('LINK_UP',True), ('LINK_UP\nLINK_DOWN',False),
                                          ('LINK_UP\nGONE',False)])
def test_reconnect_sync_and_async_consume_profile_without_extra_attempt(async_mode, output, expected):
    cfg, _ = configured({'APP': {'ENABLE_ASYNC_LOOP':async_mode}})
    settings = bootstrap_settings('reconnect_settings', cfg)
    with patch.object(reconnect_module, 'ThreadPoolExecutor') as executor, \
         patch.object(reconnect_module, '_asyncio_to_thread', inline_call), \
         patch.object(reconnect_module, 'cached_cmd', side_effect=[settings.bt_connect_marker,output]) as command:
        manager = reconnect_module.SecondaryReconnectionManager(
            settings, Mock(), None, Mock(), Mock(), async_manager=ImmediateLoop())
        try:
            assert manager._reconnect_via_bluetoothctl(MAC, retries=1) is expected
            assert command.call_count == 2  # one requested connect, one verify
            assert command.call_args_list[1].args[0] == ['custom-cli','--plain','inspect',MAC]
            manager.backend.write_characteristic.assert_not_called()
            assert not manager._inflight_futs
        finally:
            manager.shutdown()
        executor.return_value.shutdown.assert_called_once()


def test_reconnect_poll_does_not_accept_conflicting_output():
    cfg, _ = configured()
    settings = bootstrap_settings('reconnect_settings', cfg)
    with patch.object(reconnect_module, 'ThreadPoolExecutor'), \
         patch.object(reconnect_module, 'cached_cmd', return_value='LINK_UP\nLINK_DOWN') as command:
        manager = reconnect_module.SecondaryReconnectionManager(settings, Mock(), None, Mock(), Mock())
        try:
            assert manager._poll_verify_sync(MAC, 'inspect', 'LINK_UP', .2, 0) is False
            command.assert_called_once()
            assert command.call_args.args[0] == ['custom-cli','--plain','inspect',MAC]
        finally:
            manager.shutdown()


@pytest.mark.parametrize('owner', ['backend','connector','reconnect'])
def test_source_and_settings_mutation_cannot_change_verification(owner):
    cfg, data = configured()
    with patch.object(reconnect_module, 'ThreadPoolExecutor'):
        if owner == 'backend':
            component = BluetoothctlBackend(Mock(), Mock(), cfg, Mock())
            settings = None
        elif owner == 'connector':
            settings = bootstrap_settings('connector_settings', cfg)
            component = make_connector(settings)
        else:
            settings = bootstrap_settings('reconnect_settings', cfg)
            component = reconnect_module.SecondaryReconnectionManager(settings, Mock(), None, Mock(), Mock())
        original = component._verification
        data['BTP']['BLUETOOTHCTL_CMD'].append('--changed')
        data['BT'].update(VERIFY_CONNECTED_CMD='changed', CONNECTED_MARKER='NEW_UP', CONNECTED_NOT_MARKER='NEW_DOWN')
        if settings:
            if isinstance(settings.bt_cmd, list):
                settings.bt_cmd.append('--also-changed')
            else:  # frozen tuple carrier
                force_fields(settings, bt_cmd=settings.bt_cmd + ('--also-changed',))
            force_fields(settings, bt_verify_cmd='changed')
            force_fields(settings, bt_connected_marker='NEW_UP')
            force_fields(settings, bt_connected_not_marker='NEW_DOWN')
            force_fields(settings, device_not_available_marker='NEW_GONE')
        with patch.dict('os.environ', {'ASHA_BT_CONNECTED_NOT_MARKER':'ENV_DOWN'}), \
             patch.object(ConfigResolver, 'get', side_effect=AssertionError('runtime lookup')):
            if owner == 'backend':
                with patch.object(backend_module, 'cached_cmd', return_value='LINK_UP\nLINK_DOWN') as command:
                    assert component.is_connected(MAC) is False
            elif owner == 'connector':
                with patch.object(connector_module, 'read_device_property_bool', return_value=None), \
                     patch.object(connector_module, 'cached_cmd', return_value='LINK_UP\nLINK_DOWN') as command:
                    assert component._verify_connected_detail(MAC) == 'disconnected'
            else:
                with patch.object(reconnect_module, 'cached_cmd', return_value='LINK_UP\nLINK_DOWN') as command:
                    assert component._poll_verify_sync(MAC, 'changed', 'NEW_UP', .1, 0) is False
            assert command.call_args.args[0] == ['custom-cli','--plain','inspect',MAC]
        with pytest.raises(FrozenInstanceError):
            original.disconnected_marker = 'override'
        assert ConnectionVerificationSettings.from_config(cfg).disconnected_marker == 'NEW_DOWN'
        if owner == 'connector':component.close()
        if owner == 'reconnect':component.shutdown()


@pytest.mark.parametrize('section,key,value', [
    ('BT','CONNECTED_NOT_MARKER',''), ('BT','CONNECTED_NOT_MARKER','   '),
    ('BT','CONNECTED_NOT_MARKER','LINK_UP'), ('BT','CONNECTED_NOT_MARKER','prefixLINK_UP'),
    ('BT','CONNECTED_NOT_MARKER','\0DOWN'), ('BT','CONNECTED_NOT_MARKER','\ud800'),
    ('BT','CONNECTED_MARKER',''), ('BT','CONNECTED_MARKER','GONE'),
    ('BT','VERIFY_CONNECTED_CMD',''), ('BT','VERIFY_CONNECTED_CMD','bad\0verb'),
    ('BTP','DEVICE_NOT_AVAILABLE_MARKER','LINK_DOWN'), ('BTP','DEVICE_NOT_AVAILABLE_MARKER',''),
    ('BTP','BLUETOOTHCTL_CMD',[]), ('BTP','BLUETOOTHCTL_CMD',['']),
    ('BTP','BLUETOOTHCTL_CMD',['fake','\0']), ('BTP','BLUETOOTHCTL_CMD',['fake',3]),
])
def test_invalid_profile_rejected_by_preflight_and_all_direct_owners_before_workers(section,key,value):
    cfg, _ = configured({section:{key:value}})
    assert ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    with patch.object(backend_module, 'cached_cmd') as command, \
         patch.object(reconnect_module, 'ThreadPoolExecutor') as executor, \
         patch.object(connector_module, 'ThreadPoolExecutor') as connector_executor:
        with pytest.raises(ValueError):
            BluetoothctlBackend(Mock(), Mock(), cfg, Mock())
        for cls, name in ((make_connector,'connector_settings'),
                          (lambda settings: reconnect_module.SecondaryReconnectionManager(settings, Mock(), None, Mock(), Mock()), 'reconnect_settings')):
            with pytest.raises(ValueError):
                cls(bootstrap_settings(name, cfg))
        command.assert_not_called(); executor.assert_not_called(); connector_executor.assert_not_called()


def test_registered_negative_marker_env_cli_json_precedence_reaches_backend():
    cfg, _ = configured({'BT':{'CONNECTED_NOT_MARKER':'FILE_DOWN'}},
                        argv=['--bt-connected-not-marker=CLI_DOWN'])
    with patch.dict('os.environ', {'ASHA_BT_CONNECTED_NOT_MARKER':'ENV_DOWN'}):
        env_backend = BluetoothctlBackend(Mock(), Mock(), cfg, Mock())
    cli_backend = BluetoothctlBackend(Mock(), Mock(), cfg, Mock())
    with patch.object(backend_module, 'cached_cmd', return_value='LINK_UP\nENV_DOWN'):
        assert env_backend.is_connected(MAC) is False
        assert cli_backend.is_connected(MAC) is True
    assert cli_backend._verification.disconnected_marker == 'CLI_DOWN'


@pytest.mark.parametrize('key', [spec[0] for spec in ConnectionVerificationSettings.CONFIG_FIELDS.values()])
def test_verification_keys_require_session_reconstruction(key):
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    assert handler.classify(key) == 'session_restart'


def test_native_reconnect_branch_does_not_parse_cli_markers():
    cfg, _ = configured()
    settings = bootstrap_settings('reconnect_settings', cfg)
    backend = Mock(); backend.connect.return_value = True; backend.is_connected.return_value = True
    with patch.object(reconnect_module, 'ThreadPoolExecutor'), patch.object(reconnect_module, 'cached_cmd') as command:
        manager = reconnect_module.SecondaryReconnectionManager(settings, Mock(), None, Mock(), backend)
        try:
            assert manager._reconnect_via_dbus(MAC, 1) is True
            command.assert_not_called()
            backend.is_connected.assert_called_once_with(MAC)
        finally:
            manager.shutdown()


@pytest.mark.parametrize('async_mode', [False, True])
def test_inflight_reconnect_uses_original_command_and_markers(async_mode):
    cfg, _ = configured({'APP': {'ENABLE_ASYNC_LOOP':async_mode}})
    settings = bootstrap_settings('reconnect_settings', cfg)
    calls = []
    def command(argv, **kwargs):
        calls.append(argv)
        if len(calls) == 1:
            force_fields(settings, bt_cmd=('changed-cli',))  # frozen tuple carrier
            force_fields(settings, bt_verify_cmd='changed-verb')
            force_fields(settings, bt_connected_not_marker='DIFFERENT_NEGATIVE')
            return settings.bt_connect_marker
        return 'LINK_UP\nLINK_DOWN'
    with patch.object(reconnect_module, 'ThreadPoolExecutor'), \
         patch.object(reconnect_module, '_asyncio_to_thread', inline_call), \
         patch.object(reconnect_module, 'cached_cmd', side_effect=command):
        manager = reconnect_module.SecondaryReconnectionManager(
            settings, Mock(), None, Mock(), Mock(), async_manager=ImmediateLoop())
        try:
            assert manager._reconnect_via_bluetoothctl(MAC, 1) is False
            assert calls == [['custom-cli','--plain',settings.bt_connect_cmd,MAC],
                             ['custom-cli','--plain','inspect',MAC]]
            assert manager._bt_cmd == ['custom-cli','--plain']
        finally:
            manager.shutdown()


@pytest.mark.parametrize('bad', ['', 'LINK_UP'])
def test_session_edit_validation_rejects_empty_or_overlapping_negative_marker(bad):
    from asha_manager.config.session_config import SessionConfig
    cfg, _ = configured()
    session = SessionConfig(cfg)
    session.set('BT.CONNECTED_NOT_MARKER', bad)
    assert any('Connection verification profile' in e
               for e in ConfigValidator.validate(session, CONFIG_SCHEMA))
    with pytest.raises(ValueError):
        ConnectionVerificationSettings.from_config(session)

