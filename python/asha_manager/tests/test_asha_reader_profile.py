"""Real reader joins, lock waits and drain I/O with fake time and transports."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock,patch
import threading
import sys
import pytest
from asha_manager.config.settings import AshaReaderSettings
from asha_manager.config.loader import ConfigValidator,ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.bluetooth import asha_monitor as module
from test_configuration_rewiring import config,bootstrap_settings
from test_bluetooth_startup import Clock
import test_gatt_trigger_session as fixture
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(data=None):
    cfg=config(data);settings=bootstrap_settings('asha_monitor_settings',cfg)
    with patch.object(fixture,'_monitor_settings',return_value=settings):owner,_=fixture._make_monitor()
    return cfg,settings,owner

@pytest.mark.parametrize('timeout',[0,.13])
def test_reader_join_uses_captured_budget(timeout):
    cfg,settings,owner=make({'APP':{'READER_THREAD_JOIN_TIMEOUT':timeout}})
    force_fields(settings, reader_join_timeout=9);cfg._loader._file_data['APP']['READER_THREAD_JOIN_TIMEOUT']=8
    thread=Mock();thread.is_alive.return_value=False;owner._reader_thread=thread;owner._wake_w=None
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):owner._stop_reader()
    thread.join.assert_called_once_with(timeout=timeout)
    assert owner._last_lifecycle['reader_joined']

@pytest.mark.parametrize('timeout',[0,.17])
def test_lifecycle_lock_and_old_reader_join_use_captured_budget(timeout):
    cfg,settings,owner=make({'APP':{'ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT':timeout}})
    force_fields(settings, lifecycle_join_timeout=9)
    lock=Mock();lock.acquire.return_value=False;owner._lifecycle_lock=lock
    owner.restart();lock.acquire.assert_called_once_with(timeout=timeout)
    assert not owner._restarting
    lock.reset_mock();lock.acquire.return_value=True
    owner.runtime.asha_handle=None;owner._wake_w=None
    thread=Mock();thread.is_alive.return_value=False;owner._reader_thread=thread
    owner.start=Mock();owner._close_wake_pipe=Mock()
    owner.device_manager=Mock();owner.device_manager.primary_count.return_value=0
    owner.restart()
    lock.acquire.assert_called_once_with(timeout=timeout);thread.join.assert_called_once_with(timeout=timeout)
    lock.release.assert_called_once()

@pytest.mark.parametrize('select_timeout,slice_cap,expected',[(.08,.1,[.08,.05]),(.2,.07,[.07,.06])])
def test_drain_select_is_clipped_to_remaining_deadline(select_timeout,slice_cap,expected):
    cfg,settings,owner=make({'APP':{'ASHA_MONITOR_SELECT_TIMEOUT':select_timeout},'ASHA':{'DRAIN_SELECT_CAP':slice_cap,'READER_DRAIN_TIMEOUT':.13}})
    force_fields(settings, select_timeout=9);force_fields(settings, drain_select_cap=9);force_fields(settings, drain_timeout=9)
    clock=Clock()
    def select(*args):clock.sleep(args[3]);return [],[],[]
    with patch.object(module.time,'monotonic',side_effect=clock.now),patch.object(module.select,'select',side_effect=select) as poll:
        owner._drain_until_eof(11)
    assert [c.args[3] for c in poll.call_args_list]==pytest.approx(expected)
    assert clock.t==pytest.approx(.13)


def test_nondefault_read_size_reaches_os_read_and_drain_logs_bytes():
    cfg,settings,owner=make({'APP':{'ASHA_MONITOR_READ_BUF_SIZE':17},'ASHA':{'READER_DRAIN_TIMEOUT':.1}})
    force_fields(settings, read_buf_size=99);owner._log_raw=Mock()
    with patch.object(module.select,'select',return_value=([11],[],[])),patch.object(module.os,'read',side_effect=[b'final bytes',b'']) as read:
        owner._drain_until_eof(11)
    assert [c.args for c in read.call_args_list]==[(11,17),(11,17)]
    owner._log_raw.assert_called_once_with(b'final bytes')


def test_zero_drain_does_no_transport_work():
    _,_,owner=make({'ASHA':{'READER_DRAIN_TIMEOUT':0}})
    with patch.object(module.select,'select') as poll,patch.object(module.os,'read') as read:
        owner._drain_until_eof(11)
    poll.assert_not_called();read.assert_not_called()

@pytest.mark.parametrize('key',[key for key,hint in AshaReaderSettings.CONFIG_KEYS.values()])
@pytest.mark.parametrize('bad',[-1,True,'nan'])
def test_invalid_profile_rejected_before_monitor_events(key,bad):
    section,name=key.split('.');cfg=config({section:{name:bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('asha_monitor_settings',cfg)
    with patch.object(module.threading,'Event') as event:
        with pytest.raises(ValueError):module.AshaMonitor(settings,Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),False)
        event.assert_not_called()

@pytest.mark.parametrize('field,bad',[
    ('select_timeout',0),('drain_select_cap',0),('read_buf_size',0),('read_buf_size',1.5),
    ('read_buf_size',sys.maxsize+1),('reader_join_timeout',threading.TIMEOUT_MAX*2),
    ('lifecycle_join_timeout',float('inf')),('drain_timeout',10**1000)])
def test_direct_domains(field,bad):
    with pytest.raises(ValueError):AshaReaderSettings.capture(SimpleNamespace(**{field:bad}))


def test_defaults_numeric_drain_compatibility_snapshot_and_overlay():
    assert AshaReaderSettings.capture(SimpleNamespace())==AshaReaderSettings()
    assert AshaReaderSettings.capture(SimpleNamespace(drain_timeout='.3')).drain_timeout==.3
    cfg=config({'ASHA':{'READER_DRAIN_TIMEOUT':.8}},['--asha-reader-drain-timeout=.6'])
    with patch.dict('os.environ',{'ASHA_ASHA_READER_DRAIN_TIMEOUT':'.4'}):old=AshaReaderSettings.from_config(cfg)
    assert old.drain_timeout==.4
    with pytest.raises(FrozenInstanceError):old.drain_timeout=.2
    overlay=SessionConfig(cfg);overlay.set('ASHA.READER_DRAIN_TIMEOUT',.9)
    assert AshaReaderSettings.from_config(overlay).drain_timeout==.9 and old.drain_timeout==.4
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key,_ in old.CONFIG_KEYS.values():assert handler.classify(key)=='session_restart'


def test_main_reader_loop_uses_captured_select_timeout_and_read_size():
    # The main loop (not only the drain path) must use the
    # captured values; forced carrier writes after construction are ignored.
    cfg,settings,owner=make({'APP':{'ASHA_MONITOR_SELECT_TIMEOUT':.23,'ASHA_MONITOR_READ_BUF_SIZE':19}})
    force_fields(settings, select_timeout=9, read_buf_size=99)
    owner._reader_thread=threading.current_thread()
    owner.runtime.asha_handle=(4242,Mock(),42,False)
    owner._wake_r=43; owner.event_bus=Mock(); owner.parser=Mock(); owner.parser.feed.return_value=[]
    owner._log_raw=Mock()
    ready=iter([([42],[],[]),([43],[],[])])
    def select(*args):
        result=next(ready)
        if result[0]==[43]:owner._reader_stop.set()
        return result
    with patch.object(module.os,'kill'),patch.object(module.os,'read',return_value=b'x\n') as read,\
            patch.object(module.select,'select',side_effect=select) as poll,\
            patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner._read_output()
    assert [c.args[3] for c in poll.call_args_list]==[.23,.23]
    assert [c.args for c in read.call_args_list]==[(42,19),(43,19)]
    owner._log_raw.assert_called_once_with(b'x\n')


def _run_reader_on_events(owner, events):
    """Drive the real reader loop: one fd read whose parsed events are
    `events`, then (if the reader is still running) a wake-pipe stop.
    Returns the number of os.read calls on the child fd."""
    owner._reader_thread=threading.current_thread()
    owner.runtime.asha_handle=(4242,Mock(),42,False)
    owner._wake_r=43; owner.parser=Mock(); owner.parser.feed.return_value=events
    owner._log_raw=Mock()
    ready=iter([([42],[],[]),([43],[],[])])
    def select(*args):
        result=next(ready)
        if result[0]==[43]:owner._reader_stop.set()
        return result
    with patch.object(module.os,'kill'),patch.object(module.os,'read',return_value=b'x\n') as read,\
            patch.object(module.select,'select',side_effect=select):
        owner._read_output()
    return sum(1 for c in read.call_args_list if c.args[0]==42)


@pytest.mark.parametrize('adjust',[False,True])
@pytest.mark.parametrize('reconnect',[False,True])
def test_reader_stats_event_applies_the_packet_loss_policy(adjust,reconnect):
    from asha_manager.core.events import AshaStats,LatencyAdjusted,AshaCritical
    _,_,owner=make()
    owner.event_bus=Mock(); published=[]
    owner.event_bus.publish.side_effect=published.append
    owner.packet_loss=Mock(); owner.packet_loss.feed.return_value=adjust
    owner.packet_loss.compute_new.return_value=(55,66)
    owner.packet_loss.should_reconnect_on_loss.return_value=reconnect
    first,second={'loss':1},{'loss':2}
    with patch.object(owner.runtime,'get_latencies',return_value=(11,22)):
        _run_reader_on_events(owner,[{'type':'stats','data':first},{'type':'stats','data':second}])
    expected=[]
    for data in ((first,) if reconnect else (first,second)):
        expected.append(AshaStats(data=data))
        if adjust:
            expected.append(LatencyAdjusted(asha_latency=55,bt_latency=66,reason='auto'))
        if reconnect:
            expected.append(AshaCritical(reason='packet_loss'))
    # A reached loss threshold ends the reader: the second stats event of
    # the same read is never dispatched.
    assert published==expected
    assert owner.packet_loss.reset.call_count==(1 if reconnect else 0)
    if adjust:
        owner.packet_loss.compute_new.assert_called_with(11,22)


def test_reader_stats_event_without_packet_loss_only_publishes_stats():
    from asha_manager.core.events import AshaStats
    _,_,owner=make()
    owner.event_bus=Mock(); owner.packet_loss=None
    _run_reader_on_events(owner,[{'type':'stats','data':{'a':1}}])
    owner.event_bus.publish.assert_called_once_with(AshaStats(data={'a':1}))


@pytest.mark.parametrize('restarting',[False,True])
def test_reader_critical_event_is_suppressed_only_during_an_active_restart(restarting):
    from asha_manager.core.events import AshaStats
    _,_,owner=make()
    owner.event_bus=Mock(); owner._restarting=restarting
    owner._kill_current_session=Mock(); owner._teardown_all_devices=Mock()
    owner._critical_restart=True; owner._restart_on_critical=True; owner._reconnect=True
    _run_reader_on_events(owner,[{'type':'critical'},{'type':'stats','data':{}}])
    published=[type(c.args[0]).__name__ for c in owner.event_bus.publish.call_args_list]
    # Either way the reader exits on the critical event (stats not reached).
    assert AshaStats.__name__ not in published
    if restarting:
        owner._kill_current_session.assert_not_called()
        owner._teardown_all_devices.assert_not_called()
        assert published==[]
    else:
        owner._kill_current_session.assert_called_once_with('critical')
        owner._teardown_all_devices.assert_called_once_with()
        assert published==['AshaRestart','AshaCritical']

