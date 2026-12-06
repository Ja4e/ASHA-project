"""Nondefault outcome markers through all four attempt paths; no native transport."""
import asyncio
import re
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.config.settings import ConnectionOutcomeSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.bluetooth import connector as cm, reconnect as rm
from test_configuration_rewiring import config, bootstrap_settings
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

VALUES = {'bt_connect_marker': 'CUSTOM-OK', 'bt_already_connected_marker': 'CUSTOM-EXISTS', 'bt_in_progress_marker': 'CUSTOM-PENDING'}


def make_connector(settings):
    context = SimpleNamespace(runtime=Mock(), event_bus=Mock(), mode_override=None,
        re_mac=re.compile('.*'), volume_value='ff', volume_sec_value='ff', loudness=False,
        reconnect=False, primary_devices=[], secondary_devices=[], blacklist=[])
    return cm.BluetoothConnector(context, Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), settings, Mock())


def execute_async_immediately(owner):
    owner._async_manager = Mock()
    def submit(coro):
        result = asyncio.run(coro)
        future = Mock(); future.result.return_value = result
        return future
    owner._async_manager.run_coroutine_threadsafe.side_effect = submit

@pytest.mark.parametrize('kind', ['connector', 'reconnect'])
@pytest.mark.parametrize('asynchronous', [False, True])
@pytest.mark.parametrize('field', list(VALUES))
def test_nondefault_marker_reaches_actual_attempt_branch_and_is_cached(kind, asynchronous, field):
    cfg = config({'BTP': {key.split('.')[1]: VALUES[name] for name,key in ConnectionOutcomeSettings.CONFIG_KEYS.items()}})
    if kind == 'connector':
        settings = _settings(**VALUES)
        owner = make_connector(settings); module = cm
        owner._is_obsolete = Mock(return_value=False)
        owner._verify_connected = Mock(return_value=True)
        owner._verify_connected_detail = Mock(return_value='connected')
        owner._poll_verify_sync = Mock(return_value=True)
        owner._run_connect_cmd = Mock(return_value=VALUES[field])
        operation = lambda: owner._connect_via_bluetoothctl('AA:BB:CC:DD:EE:FF')
    else:
        settings = bootstrap_settings('reconnect_settings', cfg)
        with patch.object(rm, 'ThreadPoolExecutor'):
            owner = rm.SecondaryReconnectionManager(settings, Mock(), Mock(), Mock(), Mock())
        module = rm
        operation = lambda: owner._reconnect_via_bluetoothctl('AA:BB:CC:DD:EE:FF', 1)
    for name in VALUES: force_fields(settings, **{name: 'mutated'})
    cfg._loader._file_data['BTP'].clear()
    owner._use_async = asynchronous
    if asynchronous: execute_async_immediately(owner)
    async def run_function(fn, *args, **kwargs): return fn(*args, **kwargs)
    with patch.object(module, 'cached_cmd', side_effect=[VALUES[field], 'Connected: yes']) as command, patch.object(module, '_asyncio_to_thread', side_effect=run_function), patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        assert operation() is True
    if kind == 'connector':
        owner._run_connect_cmd.assert_called_once()
        if not asynchronous:
            assert owner._poll_verify_sync.call_count == int(field == 'bt_in_progress_marker')
            assert owner._verify_connected.call_count == int(field != 'bt_in_progress_marker')
    else:
        assert command.call_count == 2

@pytest.mark.parametrize('name', list(VALUES))
@pytest.mark.parametrize('bad', [None, 'bad\0marker', '\ud800'])
def test_invalid_direct_profiles_before_owner_resources(name,bad):
    settings = _settings(**{name: bad})
    with patch.object(cm.threading, 'Semaphore') as semaphore:
        with pytest.raises(ValueError): make_connector(settings)
    semaphore.assert_not_called()
    settings = bootstrap_settings('reconnect_settings', config())
    force_fields(settings, **{name: bad})
    with patch.object(rm, 'ThreadPoolExecutor') as pool:
        with pytest.raises(ValueError): rm.SecondaryReconnectionManager(settings, Mock(), Mock(), Mock(), Mock())
    pool.assert_not_called()

@pytest.mark.parametrize('success,pending', [('same','same'), ('prefix','prefix.pending'), ('prefix.done','prefix')])
@pytest.mark.parametrize('key', ['CONNECT_MARKER', 'ALREADY_CONNECTED_MARKER'])
def test_conflicting_outcome_domains_reject_in_preflight(key,success,pending):
    cfg = config({'BTP': {key: success, 'IN_PROGRESS_MARKER': pending}})
    assert any('BTP.IN_PROGRESS_MARKER' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionOutcomeSettings.from_config(cfg)


def test_empty_markers_disable_matches_and_equivalent_success_aliases_remain_valid():
    disabled = ConnectionOutcomeSettings('', '', '')
    assert cm._classify_connect_outcome('anything', connect_marker=disabled.bt_connect_marker,
        already_connected_marker=disabled.bt_already_connected_marker,
        in_progress_marker=disabled.bt_in_progress_marker) == cm.OUTCOME_OTHER_FAILURE
    same = ConnectionOutcomeSettings('OK', 'OK', 'PENDING')
    assert same.bt_connect_marker == same.bt_already_connected_marker


def test_precedence_immutable_overlay_and_restart_classification():
    cfg = config({'BTP': {'CONNECT_MARKER': 'json'}}, ['--btp-connect-marker=cli'])
    with patch.dict('os.environ', {'ASHA_BTP_CONNECT_MARKER': 'env'}): old = ConnectionOutcomeSettings.from_config(cfg)
    assert old.bt_connect_marker == 'env'
    assert ConnectionOutcomeSettings.from_config(cfg).bt_connect_marker == 'cli'
    overlay = SessionConfig(cfg); overlay.set('BTP.CONNECT_MARKER', 'overlay')
    assert ConnectionOutcomeSettings.from_config(overlay).bt_connect_marker == 'overlay'
    assert old.bt_connect_marker == 'env'
    with pytest.raises(FrozenInstanceError): old.bt_connect_marker = 'changed'
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

