"""Actual async/sync dispatch selection; no shared live loop or native backend."""
import asyncio
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm, reconnect as rm
from asha_manager.config.settings import ConnectionDispatchSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield


def connector(settings,manager):
    context=SimpleNamespace(runtime=Mock(),event_bus=Mock(),mode_override=None,re_mac=None,
        volume_value='ff',volume_sec_value='ff',loudness=False,reconnect=False,
        primary_devices=[],secondary_devices=[],blacklist=[])
    return cm.BluetoothConnector(context,Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),settings,Mock(),async_manager=manager)

@pytest.mark.parametrize('kind',['connector','reconnect'])
@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('supplied',[False,True])
def test_real_path_selection_cache_and_missing_manager_fallback(kind,enabled,supplied):
    cfg=config({'APP':{'ENABLE_ASYNC_LOOP':enabled}})
    manager=Mock(); future=Mock(); future.cancelled.return_value=False
    def submit(coro):
        future.result.return_value=asyncio.run(coro)
        return future
    manager.run_coroutine_threadsafe.side_effect=submit
    if kind=='connector':
        settings=bootstrap_settings('connector_settings',cfg)
        owner=connector(settings,manager if supplied else None); module=cm
        owner._is_obsolete=Mock(return_value=False)
        owner._run_connect_cmd=Mock(return_value='Connection successful')
        owner._verify_connected=Mock(return_value=True)
        owner._verify_connected_detail=Mock(return_value='connected')
        operation=lambda:owner._connect_via_bluetoothctl('AA')
    else:
        settings=bootstrap_settings('reconnect_settings',cfg); module=rm
        with patch.object(rm,'ThreadPoolExecutor'):
            owner=rm.SecondaryReconnectionManager(settings,Mock(),Mock(),Mock(),Mock(),async_manager=manager if supplied else None)
        operation=lambda:owner._reconnect_via_bluetoothctl('AA',1)
    force_fields(settings, enable_async_loop=not enabled)
    cfg._loader._file_data['APP']['ENABLE_ASYNC_LOOP']=not enabled
    async def run(fn,*args,**kwargs): return fn(*args,**kwargs)
    with patch.object(module,'cached_cmd',side_effect=['Connection successful','Connected: yes']), patch.object(module,'_asyncio_to_thread',side_effect=run) as to_thread, patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        assert operation() is True
    assert manager.run_coroutine_threadsafe.call_count==int(enabled and supplied)
    assert bool(to_thread.call_count)==(enabled and supplied)
    assert owner._async_manager is (manager if enabled and supplied else None)
    if kind=='connector':
        assert owner._verify_connected_detail.call_count==int(enabled and supplied)
        assert owner._verify_connected.call_count==int(not(enabled and supplied))

@pytest.mark.parametrize('kind',['connector','reconnect'])
@pytest.mark.parametrize('bad',[None,0,1,'true','false'])
def test_invalid_typed_before_resources(kind,bad):
    settings=bootstrap_settings('connector_settings' if kind=='connector' else 'reconnect_settings',config())
    force_fields(settings, enable_async_loop=bad)
    with patch.object(cm.threading,'Semaphore') as semaphore, patch.object(rm,'ThreadPoolExecutor') as pool:
        with pytest.raises(ValueError,match='APP.ENABLE_ASYNC_LOOP'):
            if kind=='connector': connector(settings,Mock())
            else: rm.SecondaryReconnectionManager(settings,Mock(),Mock(),Mock(),Mock())
    semaphore.assert_not_called(); pool.assert_not_called()


def test_invalid_source_preflight_and_both_bootstrap_profiles():
    cfg=config({'APP':{'ENABLE_ASYNC_LOOP':'invalid'}})
    assert any('APP.ENABLE_ASYNC_LOOP' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    for name in ('connector_settings','reconnect_settings'):
        with pytest.raises(ValueError): ConnectionDispatchSettings.capture(bootstrap_settings(name,cfg))


def test_precedence_overlay_frozen_default_and_classification():
    cfg=config({'APP':{'ENABLE_ASYNC_LOOP':False}},['--app-enable-async-loop'])
    with patch.dict('os.environ',{'ASHA_APP_ENABLE_ASYNC_LOOP':'false'}): old=ConnectionDispatchSettings.from_config(cfg)
    assert old.enable_async_loop is False
    assert ConnectionDispatchSettings.from_config(cfg).enable_async_loop is True
    overlay=SessionConfig(cfg); overlay.set('APP.ENABLE_ASYNC_LOOP',False)
    assert ConnectionDispatchSettings.from_config(overlay).enable_async_loop is False
    assert old.enable_async_loop is False
    with pytest.raises(FrozenInstanceError): old.enable_async_loop=True
    assert ConnectionDispatchSettings.capture(SimpleNamespace()).enable_async_loop is True
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.ENABLE_ASYNC_LOOP')=='session_restart'

