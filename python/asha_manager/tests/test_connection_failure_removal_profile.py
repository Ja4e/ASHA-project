"""Failure removal gates and actual failure paths; all backend effects mocked."""
import asyncio
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectionFailureRemovalSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('guard',['eligible','shutdown','obsolete','cancelled'])
def test_real_cleanup_gate_snapshot_and_cancellation_guards(enabled,guard):
    settings=_settings(remove_on_timeout=enabled)
    owner=make_connector(settings); force_fields(settings, remove_on_timeout=not enabled)
    owner._shutdown_pending=guard=='shutdown'
    owner._is_obsolete=Mock(return_value=guard=='obsolete')
    future=Mock(); future.cancelled.return_value=guard=='cancelled'
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner._remove_failed_connection('AA',future)
    assert owner.backend.remove.call_count==int(enabled and guard=='eligible')
    if enabled and guard=='eligible': owner.backend.remove.assert_called_once_with('AA')

@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('asynchronous',[False,True])
def test_real_failed_cli_attempt_routes_to_captured_removal_gate(enabled,asynchronous):
    cfg=config({'APP':{'REMOVE_ON_TIMEOUT':enabled}})
    settings=bootstrap_settings('connector_settings',cfg)
    force_fields(settings, connect_max_retries=1); force_fields(settings, retry_delay=0)
    owner=make_connector(settings)
    force_fields(settings, remove_on_timeout=not enabled)
    cfg._loader._file_data['APP']['REMOVE_ON_TIMEOUT']=not enabled
    owner._is_obsolete=Mock(return_value=False)
    owner._run_connect_cmd=Mock(return_value='unrecognized failure')
    owner._use_async=asynchronous
    future=Mock(); future.cancelled.return_value=False
    owner._async_manager=Mock()
    def submit(coro):
        future.result.return_value=asyncio.run(coro)
        return future
    owner._async_manager.run_coroutine_threadsafe.side_effect=submit
    async def run(fn,*args,**kwargs): return fn(*args,**kwargs)
    with patch.object(cm,'_asyncio_to_thread',side_effect=run), patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        assert owner._connect_via_bluetoothctl('AA') is False
    owner._run_connect_cmd.assert_called_once()
    assert owner.backend.remove.call_count==int(enabled)
    assert not owner._inflight_futures and not owner._inflight_by_mac

@pytest.mark.parametrize('bad',[None,0,1,'true','false'])
def test_invalid_typed_before_resources(bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError,match='APP.REMOVE_ON_TIMEOUT'):
            make_connector(_settings(remove_on_timeout=bad))
    semaphore.assert_not_called()


def test_invalid_source_preflight_and_bootstrap():
    cfg=config({'APP':{'REMOVE_ON_TIMEOUT':'invalid'}})
    assert any('APP.REMOVE_ON_TIMEOUT' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionFailureRemovalSettings.capture(bootstrap_settings('connector_settings',cfg))


def test_precedence_overlay_frozen_default_and_classification():
    cfg=config({'APP':{'REMOVE_ON_TIMEOUT':False}},['--remove-on-timeout'])
    with patch.dict('os.environ',{'ASHA_APP_REMOVE_ON_TIMEOUT':'false'}): old=ConnectionFailureRemovalSettings.from_config(cfg)
    assert old.remove_on_timeout is False
    assert ConnectionFailureRemovalSettings.from_config(cfg).remove_on_timeout is True
    overlay=SessionConfig(cfg); overlay.set('APP.REMOVE_ON_TIMEOUT',False)
    assert ConnectionFailureRemovalSettings.from_config(overlay).remove_on_timeout is False
    assert old.remove_on_timeout is False
    with pytest.raises(FrozenInstanceError): old.remove_on_timeout=True
    assert ConnectionFailureRemovalSettings.capture(SimpleNamespace()).remove_on_timeout is False
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.REMOVE_ON_TIMEOUT')=='session_restart'

