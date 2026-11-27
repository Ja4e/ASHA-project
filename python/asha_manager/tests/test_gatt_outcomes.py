"""Outcome vocabulary is operation-specific; a click is not confirmation."""
import threading
from unittest.mock import Mock
import pytest
from test_manual_gtk_gatt import make

@pytest.mark.parametrize('reason', ['disabled','no_device','invalid','shutdown'])
def test_manual_not_attempted(reason):
    c,b,d,status=make({'ALLOW':reason!='disabled'});events=[]
    c.events.subscribe('GattOperationResult',events.append)
    try:
        if reason!='shutdown':c.start()
        if reason=='no_device':d.list_connected.return_value=[]
        assert c.submit('bad' if reason=='invalid' else '0xE0',11) is None
        b.write_manual_characteristic.assert_not_called()
        assert events and events[-1].outcome=='NOT_ATTEMPTED'
        assert events[-1].request_id==11
        assert status[-1].outcome=='NOT_ATTEMPTED'
    finally:c.shutdown()

@pytest.mark.parametrize('response', [True, False, TimeoutError('unknown')])
def test_manual_confirmation_and_uncertainty(response):
    c,b,d,status=make({'FREQUENCY_INT':3});events=[]
    c.events.subscribe('GattOperationResult',events.append)
    if isinstance(response,Exception):b.write_manual_characteristic.side_effect=response
    else:b.write_manual_characteristic.return_value=response
    try:
        c.start();c.submit('0xE0',12).result(2)
        expected='BACKEND_CONFIRMED' if response is True else 'UNCONFIRMED'
        assert events and all(e.outcome==expected for e in events)
        assert b.write_manual_characteristic.call_count==(3 if response is True else 1)
        assert all(e.mac and e.uuid and e.backend and e.elapsed>=0 and e.repetition>=1 for e in events)
        assert all(e.operation=='write' and e.read_value is None for e in events)
        assert status[-1].outcome==expected
    finally:c.shutdown()


def test_click_does_not_confirm_pending_write():
    c,b,d,status=make();events=[];entered=threading.Event();release=threading.Event()
    c.events.subscribe('GattOperationResult',events.append)
    def pending(*args,**kwargs):entered.set();assert release.wait(2);return True
    b.write_manual_characteristic.side_effect=pending
    try:
        c.start();f=c.submit('0xE0',13);assert entered.wait(1)
        assert events==[] and not f.done()
        release.set();f.result(2)
        assert events[-1].outcome=='BACKEND_CONFIRMED'
    finally:release.set();c.shutdown()

@pytest.mark.parametrize('response,expected',[(b'\xe0','READBACK_OBTAINED'),
    (TimeoutError('unknown'),'UNCONFIRMED'),(RuntimeError('transport'),'UNCONFIRMED')])
def test_read_outcomes_never_confirm_a_write(response,expected):
    from asha_manager.bluetooth.gatt_readback import GattReadbackController
    c,b,d,_=make();events=[];done=threading.Event()
    def result(e):events.append(e);done.set()
    c.events.subscribe('GattOperationResult',result)
    if isinstance(response,Exception):b.read_characteristic.side_effect=response
    else:b.read_characteristic.return_value=response
    ctl=GattReadbackController(c.config,b,d,c.events,Mock())
    try:
        ctl.start();ctl.open_window();assert done.wait(1)
        ctl.refresh();ctl.pause()
        assert len(events)==1 and events[0].outcome==expected
        assert events[0].operation=='read' and events[0].requested_value==''
        assert events[0].read_value==(response if isinstance(response,bytes) else None)
        b.read_characteristic.assert_called_once()
    finally:ctl.shutdown();c.shutdown()


def test_unsupported_backend_is_not_attempted():
    from asha_manager.bluetooth.backend.base import BluetoothBackend
    from asha_manager.bluetooth.gatt_readback import GattReadbackController
    c,b,d,_=make();events=[];done=threading.Event()
    c.events.subscribe('GattOperationResult',lambda e:(events.append(e),done.set()))
    ctl=GattReadbackController(c.config,BluetoothBackend(),d,c.events,Mock())
    try:
        ctl.start();ctl.open_window();assert done.wait(1)
        assert events[-1].outcome=='NOT_ATTEMPTED' and events[-1].read_value is None
    finally:ctl.shutdown();c.shutdown()


@pytest.mark.parametrize('success',[True,False])
def test_batch_outcome_keeps_success_repeats_but_not_unconfirmed_repeats(success):
    from test_gatt_write_dbus_transaction import _make_gatt_manager, _RecordingBackend
    from asha_manager.core.event_bus import EventBus
    backend=_RecordingBackend(ok=success)
    manager,_=_make_gatt_manager(freq=3,backend=backend)
    bus=EventBus();events=[];bus.subscribe('GattOperationResult',events.append);manager.event_bus=bus
    try:
        manager.trigger_volume()
        assert len(backend.calls)==(6 if success else 2) # two devices
        expected='BACKEND_CONFIRMED' if success else 'UNCONFIRMED'
        assert events and all(e.outcome==expected and e.uuid and e.request_id for e in events)
    finally:manager.shutdown()


@pytest.mark.parametrize('mode',['success','error','timeout'])
def test_streaming_script_outcomes_and_no_repeat_after_unconfirmed(mode):
    import subprocess
    from types import SimpleNamespace
    from unittest.mock import patch
    from asha_manager.core.event_bus import EventBus
    from test_gatt_trigger_session import _make_monitor, MAC, NAME
    monitor,logger=_make_monitor();bus=EventBus();events=[]
    monitor.event_bus=bus;bus.subscribe('GattOperationResult',events.append)
    response=SimpleNamespace(returncode=0 if mode=='success' else 1,stdout='',stderr='')
    with patch('asha_manager.bluetooth.asha_monitor.subprocess.run',return_value=response) as run:
        if mode=='timeout':run.side_effect=subprocess.TimeoutExpired('test',.1)
        monitor.run_device_sequence(MAC,NAME,'primary')
        assert run.call_count==(3 if mode=='success' else 1)
    expected='BACKEND_CONFIRMED' if mode=='success' else 'UNCONFIRMED'
    assert events and all(e.outcome==expected for e in events)
    assert len({e.request_id for e in events})==1
    assert [e.repetition for e in events]==([1,2,3] if mode=='success' else [1])
    assert not any(e.read_value is not None for e in events)


def test_confirmed_write_is_not_reclassified_by_bookkeeping_failure():
    c,b,d,status=make();events=[];c.events.subscribe('GattOperationResult',events.append)
    d.set_vol.side_effect=OSError('storage unavailable')
    try:
        c.start();c.submit('0xE0',14).result(2)
        assert len(events)==1 and events[0].outcome=='BACKEND_CONFIRMED'
        assert status[-1].outcome=='BACKEND_CONFIRMED'
        assert 'bookkeeping error' in status[-1].message
    finally:c.shutdown()

