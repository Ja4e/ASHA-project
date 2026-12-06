"""Actual outer reconnect worker scheduling, with no wire attempts or real waits."""
from dataclasses import FrozenInstanceError,replace
from types import SimpleNamespace
from unittest.mock import Mock,patch
import sys
import threading
import pytest
from asha_manager.bluetooth import reconnect as module
from asha_manager.config.settings import ReconnectBackoffSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config,bootstrap_settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(values=None):
    cfg=config({'RECONN':values or {}})
    settings=bootstrap_settings('reconnect_settings',cfg)
    with patch.object(module,'ThreadPoolExecutor'):
        m=module.SecondaryReconnectionManager(settings,Mock(),Mock(),Mock(),Mock())
    return cfg,settings,m


def run(m, results=None, cancel_at=None):
    event=threading.Event();waits=[]
    m._worker_gens['mac']=1;m._stop_events['mac']=event
    m._reconnect_attempt=Mock(return_value=False,side_effect=results)
    def wait(seconds):
        waits.append(seconds)
        if cancel_at==len(waits):event.set();return True
        return False
    with patch.object(event,'wait',side_effect=wait):m._worker('mac','name',event,1)
    return waits


@pytest.mark.parametrize('mode,expected',[
    ('constant',[4,4,4,4]),('incremental',[4,2,1,.5]),
    ('exponential',[4,2,1,.5]),('legacy-other',[4,2,1,.5]),
])
def test_real_wait_sequence_and_inner_count_match_captured_configuration(mode,expected):
    _,_,m=make({'SECONDARY_MODE':mode,'SECONDARY_INITIAL_DELAY':4.,'SECONDARY_MAX_DELAY':2.,
                'SECONDARY_BACKOFF_MULTIPLIER':.5,'SECONDARY_MAX_ATTEMPTS':4,'SECONDARY_RETRY_ATTEMPTS':3})
    assert run(m)==expected
    assert m._reconnect_attempt.call_count==4
    assert all(c.args==('mac',3) for c in m._reconnect_attempt.call_args_list)
    m.backend.connect.assert_not_called();m.backend.write_characteristic.assert_not_called()


@pytest.mark.parametrize('mode,expected',[('incremental',[10,2,1,.5]),('exponential',[10,2,2,1.25])])
def test_decaying_capped_algorithms_remain_distinct(mode,expected):
    _,_,m=make({'SECONDARY_MODE':mode,'SECONDARY_INITIAL_DELAY':10.,'SECONDARY_MAX_DELAY':2.,
                'SECONDARY_BACKOFF_MULTIPLIER':.5,'SECONDARY_MAX_ATTEMPTS':4})
    assert run(m)==expected


@pytest.mark.parametrize('factor,expected',[(0,[1,0,0]),(1,[1,1,1]),(2,[1,2,3])])
def test_multiplier_zero_unity_and_growth_reach_waits(factor,expected):
    _,_,m=make({'SECONDARY_INITIAL_DELAY':1.,'SECONDARY_MAX_DELAY':3.,
                'SECONDARY_BACKOFF_MULTIPLIER':factor,'SECONDARY_MAX_ATTEMPTS':3})
    assert run(m)==expected


def test_zero_attempts_does_not_mean_unlimited():
    _,_,m=make({'SECONDARY_MAX_ATTEMPTS':0})
    assert run(m)==[];m._reconnect_attempt.assert_not_called()


def test_zero_inner_count_is_forwarded_without_invented_minimum():
    _,_,m=make({'SECONDARY_MAX_ATTEMPTS':1,'SECONDARY_RETRY_ATTEMPTS':0,'SECONDARY_INITIAL_DELAY':0})
    assert run(m)==[0];m._reconnect_attempt.assert_called_once_with('mac',0)


def test_wait_cancellation_stops_before_next_attempt():
    _,_,m=make({'SECONDARY_MAX_ATTEMPTS':5,'SECONDARY_INITIAL_DELAY':.13})
    assert run(m,cancel_at=1)==[.13];m._reconnect_attempt.assert_not_called()


def test_success_stops_outer_retries_without_extra_writes():
    _,_,m=make({'SECONDARY_MAX_ATTEMPTS':5,'SECONDARY_INITIAL_DELAY':.2})
    assert run(m,results=[True])==[.2]
    m._reconnect_attempt.assert_called_once();assert m.event_bus.publish.call_count==2
    m.backend.write_characteristic.assert_not_called()  # no device manager in fixture


def test_source_and_original_settings_edits_do_not_change_current_or_later_worker():
    cfg,settings,m=make({'SECONDARY_MODE':'constant','SECONDARY_INITIAL_DELAY':.17,'SECONDARY_MAX_ATTEMPTS':2,'SECONDARY_RETRY_ATTEMPTS':3})
    cfg._loader._file_data['RECONN'].update(SECONDARY_INITIAL_DELAY=9,SECONDARY_MAX_ATTEMPTS=1)
    force_fields(settings, initial_delay=8);force_fields(settings, max_attempts=7);force_fields(settings, retry_attempts=99);force_fields(settings, mode='incremental')
    assert run(m)==[.17,.17] and run(m)==[.17,.17]
    assert m._reconnect_attempt.call_args.args==('mac',3)
    assert ReconnectBackoffSettings.from_config(cfg).initial_delay==9
    with pytest.raises(FrozenInstanceError):m._backoff.mode='changed'


def test_mid_cycle_settings_edits_do_not_change_constant_delay():
    _,settings,m=make({'SECONDARY_MODE':'constant','SECONDARY_INITIAL_DELAY':.1,'SECONDARY_MAX_ATTEMPTS':3})
    def results():
        for _ in range(3):
            force_fields(settings, initial_delay=99)
            yield False
    assert run(m,results=results())==[.1,.1,.1]


@pytest.mark.parametrize('mode',['incremental','exponential','legacy-other'])
def test_large_multiplier_is_capped_without_worker_overflow(mode):
    _,_,m=make({'SECONDARY_MODE':mode,'SECONDARY_INITIAL_DELAY':1.,'SECONDARY_MAX_DELAY':7.,
                'SECONDARY_BACKOFF_MULTIPLIER':1e308,'SECONDARY_MAX_ATTEMPTS':4})
    assert run(m)==[1,7,7,7]
    m.logger.error.assert_not_called()


def test_tiny_initial_delay_avoids_intermediate_power_overflow_without_premature_cap():
    p=ReconnectBackoffSettings(mode='exponential',initial_delay=1e-308,max_delay=300,backoff_multiplier=1e155)
    assert p.next_delay(1e-153,2)==pytest.approx(100.)
    assert p.next_delay(100.,3)==300


def test_direct_integer_factor_uses_bounded_float_power_and_zero_stays_zero():
    p=ReconnectBackoffSettings(mode='exponential',backoff_multiplier=2)
    assert type(p.backoff_multiplier) is float
    assert p.next_delay(1,sys.maxsize)==p.max_delay
    assert replace(p,initial_delay=0).next_delay(0,sys.maxsize)==0
    assert replace(p,max_delay=0).next_delay(1,sys.maxsize)==0


@pytest.mark.parametrize('key,bad',[
 ('SECONDARY_INITIAL_DELAY',-1),('SECONDARY_INITIAL_DELAY',float('inf')),
 ('SECONDARY_MAX_DELAY',-1),('SECONDARY_MAX_DELAY',threading.TIMEOUT_MAX*2),
 ('SECONDARY_BACKOFF_MULTIPLIER',-1),('SECONDARY_BACKOFF_MULTIPLIER','nan'),
 ('SECONDARY_MAX_ATTEMPTS',1.5),('SECONDARY_MAX_ATTEMPTS',True),('SECONDARY_MAX_ATTEMPTS',-1),
 ('SECONDARY_RETRY_ATTEMPTS',1.5),('SECONDARY_RETRY_ATTEMPTS',-1),('SECONDARY_RETRY_ATTEMPTS',sys.maxsize+1),
])
def test_invalid_policies_fail_preflight_and_before_executor(key,bad):
    cfg=config({'RECONN':{key:bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):ReconnectBackoffSettings.from_config(cfg)
    _,settings,_=make();field=next(n for n,k in ReconnectBackoffSettings.CONFIG_KEYS.items() if k=='RECONN.'+key)
    force_fields(settings, **{field: bad})
    with patch.object(module,'ThreadPoolExecutor') as pool:
        with pytest.raises(ValueError):module.SecondaryReconnectionManager(settings,Mock(),Mock(),Mock(),Mock())
        pool.assert_not_called()


def test_overlay_fractional_count_and_direct_boolean_duration_fail():
    cfg=SessionConfig(config());cfg.set('RECONN.SECONDARY_MAX_ATTEMPTS',1.5)
    with pytest.raises(ValueError):ReconnectBackoffSettings.from_config(cfg)
    with pytest.raises(ValueError):ReconnectBackoffSettings(initial_delay=True)
    with pytest.raises(ValueError):ReconnectBackoffSettings(backoff_multiplier=10**1000)
    with pytest.raises(ValueError):ReconnectBackoffSettings(mode=None)
    assert ReconnectBackoffSettings.capture(SimpleNamespace())==ReconnectBackoffSettings()


@pytest.mark.parametrize('name,key',list(ReconnectBackoffSettings.CONFIG_KEYS.items()))
def test_each_key_precedence_and_session_reconstruction(name,key):
    value='constant' if name=='mode' else '2'
    env='exponential' if name=='mode' else '3'
    cfg=config(argv=['--'+key.lower().replace('.','-').replace('_','-')+'='+value])
    with patch.dict('os.environ',{'ASHA_'+key.replace('.','_'):env}):p=ReconnectBackoffSettings.from_config(cfg)
    assert getattr(p,name)==('exponential' if name=='mode' else 3)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'

