"""Connection monitor real loop with fake status reads, clock, waits and joins."""
from dataclasses import FrozenInstanceError, fields
from types import SimpleNamespace
from unittest.mock import Mock, patch
import threading

import pytest

from asha_manager.config.settings import ConnectionMonitorSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.connection_monitor import ConnectionMonitor
from test_configuration_rewiring import config, bootstrap_settings

KEYS=tuple('MONITOR.'+f.name.upper() for f in fields(ConnectionMonitorSettings))
MAC='AA:BB:CC:DD:EE:FF'

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(values=None, active=True):
    cfg=config({'MONITOR':values or {}})
    settings=bootstrap_settings('monitor_settings',cfg)
    dm=Mock();dm.list_connected.return_value=[(MAC,'device','primary')]
    dm.primary_count.return_value=int(active);dm.secondary_count.return_value=0
    monitor=ConnectionMonitor(settings,Mock(),dm,Mock(),Mock())
    return cfg,monitor


def one_pass(m, now=100.):
    # A real Event controls cancellation; only its blocking wait is replaced.
    def finish(timeout):m._stop.set();return True
    with patch.object(m._stop,'wait',side_effect=finish) as wait, \
         patch('asha_manager.bluetooth.connection_monitor.time.monotonic',return_value=now):
        m._loop()
    return wait


@pytest.mark.parametrize('count',[1,2,4])
def test_nondefault_loss_count_reaches_actual_reads_removal_and_event(count):
    _,m=make({'LOSS_CONFIRMATION_CHECKS':count})
    m.backend.is_connected.return_value=False
    one_pass(m)
    assert m.backend.is_connected.call_count==count
    m.device_manager.remove.assert_called_once_with(MAC)
    event=m.event_bus.publish.call_args.args[0]
    assert (event.mac,event.device_name,event.dtype)==(MAC,'device','primary')
    assert MAC not in m._last_check


@pytest.mark.parametrize('positive_at',[1,2,4])
def test_any_confirmed_read_stops_remaining_checks_and_preserves_device(positive_at):
    _,m=make({'LOSS_CONFIRMATION_CHECKS':4})
    m.backend.is_connected.side_effect=[False]*(positive_at-1)+[True]
    one_pass(m)
    assert m.backend.is_connected.call_count==positive_at
    m.device_manager.remove.assert_not_called();m.event_bus.publish.assert_not_called()
    assert m._last_check[MAC]==100.


@pytest.mark.parametrize('active,key,value',[(True,'ACTIVE_SLEEP',.13),(False,'IDLE_SLEEP',.27)])
def test_actual_event_wait_uses_selected_captured_sleep(active,key,value):
    cfg,m=make({key:value},active)
    cfg._loader._file_data['MONITOR'][key]=8.
    m.backend.is_connected.return_value=True
    wait=one_pass(m)
    wait.assert_called_once_with(value)


@pytest.mark.parametrize('last,ttl,now,expected',[(90.,20.,100.,0),(90.,10.,100.,1),(90.,0.,90.,1),(None,1000.,.1,1),(0.,1.,.1,0)])
def test_ttl_reuses_only_previously_confirmed_addresses(last,ttl,now,expected):
    _,m=make({'CHECK_TTL':ttl})
    if last is not None:m._last_check[MAC]=last
    m.backend.is_connected.return_value=True
    one_pass(m,now)
    assert m.backend.is_connected.call_count==expected


def test_stale_timestamp_reconciliation_is_retained():
    _,m=make();m._last_check['old']=20.;m.backend.is_connected.return_value=True
    one_pass(m)
    assert m._last_check=={MAC:100.}


@pytest.mark.parametrize('result',[False,True])
def test_stop_during_status_read_never_removes_or_publishes_or_caches(result):
    _,m=make({'LOSS_CONFIRMATION_CHECKS':4})
    def read(mac):m._stop.set();return result
    m.backend.is_connected.side_effect=read
    with patch.object(m._stop,'wait') as wait:m._loop()
    m.backend.is_connected.assert_called_once_with(MAC)
    m.device_manager.remove.assert_not_called();m.event_bus.publish.assert_not_called()
    assert not m._last_check;wait.assert_not_called()


def test_read_exception_is_not_counted_as_confirmed_loss():
    _,m=make({'LOSS_CONFIRMATION_CHECKS':3})
    m.backend.is_connected.side_effect=[False,RuntimeError('unknown')]
    one_pass(m)
    assert m.backend.is_connected.call_count==2
    m.device_manager.remove.assert_not_called();m.event_bus.publish.assert_not_called()
    assert not m._last_check;m.logger.error.assert_called_once()


def test_stop_join_budget_is_captured_and_reaches_thread_join():
    cfg,m=make({'JOIN_TIMEOUT':.19});cfg._loader._file_data['MONITOR']['JOIN_TIMEOUT']=99.
    m._thread=Mock();m.stop()
    m._thread.join.assert_called_once_with(timeout=.19)
    assert m._stop.is_set()


def test_mutable_direct_input_is_copied_and_reconstruction_applies_changes():
    source=SimpleNamespace(active_sleep=.1,idle_sleep=.2,check_ttl=0.,join_timeout=0.,loss_confirmation_checks=3)
    m=ConnectionMonitor(source,Mock(),Mock(),Mock(),Mock())
    source.loss_confirmation_checks=1;source.active_sleep=9.
    assert m.settings.loss_confirmation_checks==3 and m.settings.active_sleep==.1
    with pytest.raises(FrozenInstanceError):m.settings.active_sleep=4.
    rebuilt=ConnectionMonitor(source,Mock(),Mock(),Mock(),Mock())
    assert rebuilt.settings.loss_confirmation_checks==1 and rebuilt.settings.active_sleep==9.


def test_mid_pass_source_mutation_does_not_shorten_confirmation():
    cfg,m=make({'LOSS_CONFIRMATION_CHECKS':4})
    def read(mac):cfg._loader._file_data['MONITOR']['LOSS_CONFIRMATION_CHECKS']=1;return False
    m.backend.is_connected.side_effect=read;one_pass(m)
    assert m.backend.is_connected.call_count==4
    m.device_manager.remove.assert_called_once()


@pytest.mark.parametrize('key,value',[(k,v) for k in KEYS for v in (-1,'nan',True)] + [
    ('MONITOR.ACTIVE_SLEEP',0),('MONITOR.IDLE_SLEEP',0),('MONITOR.CHECK_TTL',float('inf')),
    ('MONITOR.JOIN_TIMEOUT',threading.TIMEOUT_MAX*2),('MONITOR.LOSS_CONFIRMATION_CHECKS',0),
    ('MONITOR.LOSS_CONFIRMATION_CHECKS',1.5),('MONITOR.LOSS_CONFIRMATION_CHECKS',2**80)])
def test_invalid_values_fail_preflight_and_bootstrap_before_thread(key,value):
    cfg=config({'MONITOR':{key.split('.')[1]:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch('asha_manager.bluetooth.connection_monitor.threading.Thread') as thread:
        with pytest.raises(ValueError):bootstrap_settings('monitor_settings',cfg)
        thread.assert_not_called()


def test_session_overlay_rejects_fractional_count():
    cfg=SessionConfig(config());cfg.set('MONITOR.LOSS_CONFIRMATION_CHECKS',2.5)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):ConnectionMonitorSettings.from_config(cfg)


@pytest.mark.parametrize('key',KEYS)
def test_monitor_settings_require_session_reconstruction(key):
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_environment_over_cli_new_policy_reaches_real_consumer():
    cfg=config(argv=['--monitor-loss-confirmation-checks=3'])
    with patch.dict('os.environ',{'ASHA_MONITOR_LOSS_CONFIRMATION_CHECKS':'1'}):
        settings=bootstrap_settings('monitor_settings',cfg)
    _,m=make();m=ConnectionMonitor(settings,m.backend,m.device_manager,m.event_bus,m.logger)
    m.backend.is_connected.return_value=False;one_pass(m)
    m.backend.is_connected.assert_called_once_with(MAC)

