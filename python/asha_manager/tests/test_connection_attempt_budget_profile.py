"""Actual sync/async budget consumers, with no native transport or live loop."""
import asyncio
import threading
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectionAttemptBudgetSettings, PersistentTimingRecipe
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

@pytest.mark.parametrize('buffer',[0, .75])
def test_real_async_outer_per_call_verification_and_future_budgets(buffer):
    settings=_settings(connect_attempt_timeout=6,async_timeout_buffer=buffer,connect_max_retries=2)
    owner=make_connector(settings)
    force_fields(settings, connect_attempt_timeout=99); force_fields(settings, async_timeout_buffer=99)
    owner._is_obsolete=Mock(return_value=False)
    owner._run_connect_cmd=Mock(return_value='Connection successful')
    owner._verify_connected_detail=Mock(return_value='connected')
    owner._async_manager=Mock(); future=Mock()
    def submit(coro):
        future.result.return_value=asyncio.run(coro)
        return future
    owner._async_manager.run_coroutine_threadsafe.side_effect=submit
    real_wait=asyncio.wait_for; waits=[]
    async def wait(coro,timeout):
        waits.append(timeout)
        return await real_wait(coro,timeout)
    async def run(fn,*args,**kwargs): return fn(*args,**kwargs)
    with patch.object(cm.asyncio,'wait_for',side_effect=wait), patch.object(cm,'_asyncio_to_thread',side_effect=run), patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        assert owner._connect_via_bluetoothctl('AA') is True
    assert waits == [6,3+buffer,3+buffer]
    owner._run_connect_cmd.assert_called_once_with('AA',3)
    owner._verify_connected_detail.assert_called_once_with('AA')
    future.result.assert_called_once_with(timeout=6+buffer)
    assert not owner._inflight_futures and not owner._inflight_by_mac


def test_real_sync_command_and_verification_fallback_use_full_budget_not_buffer():
    settings=_settings(connect_attempt_timeout=4.5,async_timeout_buffer=.7,enable_async_loop=False)
    owner=make_connector(settings); force_fields(settings, connect_attempt_timeout=99)
    owner._is_obsolete=Mock(return_value=False)
    owner._run_connect_cmd=Mock(return_value='Connection successful')
    with patch.object(cm,'read_device_property_bool',return_value=None), patch.object(cm,'cached_cmd',return_value='Connected: yes') as command, patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        assert owner._connect_via_bluetoothctl('AA') is True
    owner._run_connect_cmd.assert_called_once_with('AA',4.5)
    assert command.call_args.kwargs['timeout']==4.5

@pytest.mark.parametrize('field,bad',[
    ('connect_attempt_timeout',0),('connect_attempt_timeout',-1),
    ('connect_attempt_timeout',True),('connect_attempt_timeout',float('nan')),
    ('connect_attempt_timeout',float('inf')),('connect_attempt_timeout','2'),
    ('async_timeout_buffer',-1),('async_timeout_buffer',True),
    ('async_timeout_buffer',float('nan')),('async_timeout_buffer',float('inf')),
    ('async_timeout_buffer',None),('async_timeout_buffer',threading.TIMEOUT_MAX)])
def test_invalid_direct_or_combined_budget_before_resources(field,bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError): make_connector(_settings(**{field:bad}))
    semaphore.assert_not_called()

@pytest.mark.parametrize('raw',['random:-1,2','random:1,nan','invalid'])
def test_entire_attempt_domain_rejected_not_randomly_accepted(raw):
    cfg=config({'APP':{'CONNECT_ATTEMPT_TIMEOUT':raw}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError): ConnectionAttemptBudgetSettings.from_config(cfg,sample=False)

@pytest.mark.parametrize('bad',[-1,'nan',True,threading.TIMEOUT_MAX])
def test_buffer_and_combined_source_preflight(bad):
    cfg=config({'APP':{'CONNECT_ATTEMPT_TIMEOUT':2,'CONNECT_ASYNC_TIMEOUT_BUFFER':bad}})
    assert any('CONNECT_ASYNC_TIMEOUT_BUFFER' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionAttemptBudgetSettings.capture(bootstrap_settings('connector_settings',cfg))


def test_profile_preflight_does_not_sample_and_operational_profile_samples_once():
    cfg=config({'APP':{'CONNECT_ATTEMPT_TIMEOUT':'random:5.0,7.0'}})
    with patch.object(PersistentTimingRecipe,'sample',side_effect=AssertionError('sampling in profile preflight')):
        ConnectionAttemptBudgetSettings.from_config(cfg,sample=False)
    with patch.object(PersistentTimingRecipe,'sample',return_value=6) as sample:
        profile=ConnectionAttemptBudgetSettings.from_config(cfg)
        assert ConnectionAttemptBudgetSettings.capture(profile) is profile
        sample.assert_called_once()
    assert profile.connect_attempt_timeout==6
    # Small direct budgets remain useful for direct callers, while normal
    # schema still enforces its pre-existing 0.1..300 range.
    assert ConnectionAttemptBudgetSettings(.01).connect_attempt_timeout==.01

@pytest.mark.parametrize('name,key',list(ConnectionAttemptBudgetSettings.CONFIG_KEYS.items()))
def test_precedence_overlay_frozen_and_classification(name,key):
    cfg=config({'APP':{key.split('.')[1]:4}},['--'+key.lower().replace('.','-').replace('_','-')+'=3'])
    with patch.dict('os.environ',{'ASHA_'+key.replace('.','_'):'2'}): old=ConnectionAttemptBudgetSettings.from_config(cfg)
    assert getattr(old,name)==2
    assert getattr(ConnectionAttemptBudgetSettings.from_config(cfg),name)==3
    overlay=SessionConfig(cfg); overlay.set(key,1)
    assert getattr(ConnectionAttemptBudgetSettings.from_config(overlay),name)==1
    assert getattr(old,name)==2
    with pytest.raises(FrozenInstanceError): setattr(old,name,5)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'

