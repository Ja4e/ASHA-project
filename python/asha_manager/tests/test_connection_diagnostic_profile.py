"""Actual terminal diagnostic branches, with mock transport and no wire effects."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectionDiagnosticSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector, execute_async_immediately
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

@pytest.mark.parametrize('asynchronous', [False, True])
@pytest.mark.parametrize('length', [20, 37, 10000])
def test_real_missing_device_diagnostic_truncates_only_log_and_retains_terminal_outcome(asynchronous,length):
    cfg = config({'APP': {'CONNECT_RAW_SNIPPET_CHARS': length}})
    settings = bootstrap_settings('connector_settings', cfg)
    owner = make_connector(settings)
    owner._is_obsolete = Mock(return_value=False)
    # Put the classifier's missing-object marker after the log boundary. A
    # mistaken truncation of the classifier input would miss terminal handling.
    raw = '  ' + 'é' * (length + 5) + ' ' + owner._device_not_available_marker + '  '
    owner._run_connect_cmd = Mock(return_value=raw)
    owner._verify_connected = Mock(return_value=False)
    owner._verify_connected_detail = Mock(return_value='disconnected')
    force_fields(settings, connect_raw_snippet_chars=21)
    cfg._loader._file_data['APP']['CONNECT_RAW_SNIPPET_CHARS'] = 22
    owner._use_async = asynchronous
    if asynchronous: execute_async_immediately(owner)
    async def run_function(fn,*args,**kwargs): return fn(*args,**kwargs)
    with patch.object(cm,'_asyncio_to_thread',side_effect=run_function), patch.object(ConfigResolver,'get',side_effect=AssertionError('late config read')):
        assert owner._connect_via_bluetoothctl('AA:BB:CC:DD:EE:FF') is False
    owner._run_connect_cmd.assert_called_once()
    calls = [call.args for call in owner.logger.debug.call_args_list if 'retries (raw=%r)' in str(call.args[0])]
    assert len(calls) == 1
    assert calls[0][-1] == raw.strip()[:length] == 'é' * length
    owner._verify_connected.assert_not_called()
    owner._verify_connected_detail.assert_not_called()

@pytest.mark.parametrize('bad', [None, True, 19, 10001, 20.5, '37'])
def test_invalid_typed_profile_before_resources(bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError,match='APP.CONNECT_RAW_SNIPPET_CHARS'):
            make_connector(_settings(connect_raw_snippet_chars=bad))
    semaphore.assert_not_called()

@pytest.mark.parametrize('bad', [True, 19, 10001, 20.5, 'invalid'])
def test_invalid_source_preflight_and_bootstrap_preserve_failure(bad):
    cfg = config({'APP': {'CONNECT_RAW_SNIPPET_CHARS': bad}})
    assert any('APP.CONNECT_RAW_SNIPPET_CHARS' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError):
        ConnectionDiagnosticSettings.capture(bootstrap_settings('connector_settings',cfg))


def test_precedence_overlay_default_frozen_and_classification():
    cfg = config({'APP': {'CONNECT_RAW_SNIPPET_CHARS': 31}}, ['--app-connect-raw-snippet-chars=32'])
    with patch.dict('os.environ', {'ASHA_APP_CONNECT_RAW_SNIPPET_CHARS':'33'}):
        old = ConnectionDiagnosticSettings.from_config(cfg)
    assert old.connect_raw_snippet_chars == 33
    assert ConnectionDiagnosticSettings.from_config(cfg).connect_raw_snippet_chars == 32
    overlay = SessionConfig(cfg); overlay.set('APP.CONNECT_RAW_SNIPPET_CHARS',34)
    assert ConnectionDiagnosticSettings.from_config(overlay).connect_raw_snippet_chars == 34
    assert old.connect_raw_snippet_chars == 33
    with pytest.raises(FrozenInstanceError): old.connect_raw_snippet_chars = 35
    assert ConnectionDiagnosticSettings.capture(SimpleNamespace()).connect_raw_snippet_chars == 120
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.CONNECT_RAW_SNIPPET_CHARS') == 'session_restart'

