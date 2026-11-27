"""Real iteration paths with fake commands, no native connection operations."""
import sys
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectionRetrySettings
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
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('route',['dbus','sync','async'])
@pytest.mark.parametrize('count',[-1,0,1,3])
def test_nondefault_actual_iteration_counts_snapshot_and_async_divisor(route,count):
    cfg=config({'APP':{'CONNECT_MAX_RETRIES':count}})
    settings=bootstrap_settings('connector_settings',cfg)
    force_fields(settings, retry_delay=0); force_fields(settings, connect_attempt_timeout=6)
    owner=make_connector(settings)
    force_fields(settings, connect_max_retries=99); cfg._loader._file_data['APP']['CONNECT_MAX_RETRIES']=99
    owner._is_obsolete=Mock(return_value=False)
    owner._remove_failed_connection=Mock()
    owner.backend.manual_pairing=None
    owner.backend.connect.return_value=False
    owner._run_connect_cmd=Mock(return_value='unrecognized failure')
    owner._use_async=route=='async'
    if route=='async': execute_async_immediately(owner)
    async def run(fn,*args,**kwargs): return fn(*args,**kwargs)
    operation=owner._connect_via_dbus if route=='dbus' else owner._connect_via_bluetoothctl
    with patch.object(cm,'_asyncio_to_thread',side_effect=run), patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        assert operation('AA') is False
    command=owner.backend.connect if route=='dbus' else owner._run_connect_cmd
    assert command.call_count==max(0,count)
    if route!='dbus' and count>0:
        assert all(c.args==('AA',6/count if route=='async' else 6) for c in command.call_args_list)

@pytest.mark.parametrize('count',[0,3])
def test_manual_pairing_workflow_bypasses_automatic_iteration_policy(count):
    owner=make_connector(_settings(connect_max_retries=count))
    workflow=Mock(); workflow.run.return_value=True; owner.backend.manual_pairing=workflow
    assert owner._connect_via_dbus('AA') is True
    workflow.run.assert_called_once()
    assert workflow.run.call_args.args[0]=='AA'
    owner.backend.connect.assert_not_called()

@pytest.mark.parametrize('bad',[True,1.5,None,'3',sys.maxsize+1,-sys.maxsize-2])
def test_invalid_direct_before_resources(bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError,match='APP.CONNECT_MAX_RETRIES'):
            make_connector(_settings(connect_max_retries=bad))
    semaphore.assert_not_called()

@pytest.mark.parametrize('bad',[True,1.5,'invalid',sys.maxsize+1])
def test_source_preflight_and_bootstrap_preserve_invalid(bad):
    cfg=config({'APP':{'CONNECT_MAX_RETRIES':bad}})
    assert any('APP.CONNECT_MAX_RETRIES' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionRetrySettings.capture(bootstrap_settings('connector_settings',cfg))


def test_precedence_overlay_frozen_default_and_classification():
    cfg=config({'APP':{'CONNECT_MAX_RETRIES':4}},['--app-connect-max-retries=3'])
    with patch.dict('os.environ',{'ASHA_APP_CONNECT_MAX_RETRIES':'2'}): old=ConnectionRetrySettings.from_config(cfg)
    assert old.connect_max_retries==2
    assert ConnectionRetrySettings.from_config(cfg).connect_max_retries==3
    overlay=SessionConfig(cfg); overlay.set('APP.CONNECT_MAX_RETRIES',1)
    assert ConnectionRetrySettings.from_config(overlay).connect_max_retries==1
    assert old.connect_max_retries==2
    with pytest.raises(FrozenInstanceError): old.connect_max_retries=5
    assert ConnectionRetrySettings.capture(SimpleNamespace()).connect_max_retries==2
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.CONNECT_MAX_RETRIES')=='session_restart'

