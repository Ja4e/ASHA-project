from unittest.mock import Mock
import pytest
from asha_manager.bluetooth.manual_pairing import ManualPairingWorkflow
from test_dbus_proxy_architecture import _GLibTestBase

def workflow(results):
    p=Mock();p.manual_pair_device.side_effect=results;p.is_connected.return_value=True
    w=ManualPairingWorkflow(p,Mock())
    return w,p

def test_single_attempt_only():
    w,p=workflow(['retryable','retryable'])
    assert not w.run('AA',lambda:False)
    assert not w.run('AA',lambda:False)
    assert p.manual_pair_device.call_count==1

def test_success_verifies():
    w,p=workflow(['success']);p.is_connected.return_value=False
    assert not w.run('AA',lambda:False)
    assert p.manual_pair_device.call_count==1

def test_unknown_suspends_all():
    w,p=workflow([TimeoutError('unknown')])
    with pytest.raises(TimeoutError):w.run('AA',lambda:False)
    assert not w.run('BB',lambda:False)
    assert p.manual_pair_device.call_count==1

def test_rejection_no_retry():
    w,p=workflow(['rejected']);assert not w.run('AA',lambda:False)
    assert p.manual_pair_device.call_count==1

def test_cancelled():
    w,p=workflow([]);assert not w.run('AA',lambda:True)
    p.manual_pair_device.assert_not_called()

def test_delay():
    assert ManualPairingWorkflow.INITIAL_DELAY==3.54

class PairBackendTests(_GLibTestBase):
    def setup_iface(self,props):
        dev,calls=self._make_device_obj();i=self._make_iface(dev)
        i._adapter_is_ready=Mock(return_value=True);i.resolve_device_path=Mock(return_value='/device')
        i._forget_device_path=Mock();i._service_name='org.bluez';i._trace_iface=Mock();i._trace_iface.return_value.GetAll.return_value=props
        i._begin_call=Mock();return i
    def test_unbonded_pair(self):
        i=self.setup_iface({'Paired':False});i.begin_manual_pair_device('AA',Mock())
        self.assertEqual(i._begin_call.call_args.args[2],'Pair')
    def test_bonded_connect(self):
        for props in ({'Paired':True},{'Paired':False,'Bonded':True}):
            i=self.setup_iface(props);i.begin_manual_pair_device('AA',Mock())
            self.assertEqual(i._begin_call.call_args.args[2],'Connect')
    def test_unreadable_no_pair(self):
        i=self.setup_iface({});i.begin_manual_pair_device('AA',Mock());i._begin_call.assert_not_called()
    def test_off_no_pair(self):
        i=self.setup_iface({'Paired':False});i._adapter_is_ready.return_value=False
        i.begin_manual_pair_device('AA',Mock());i._begin_call.assert_not_called()
    def test_failure_classification(self):
        i=self.setup_iface({'Paired':False});i.begin_manual_pair_device('AA',Mock())
        f=i._begin_call.call_args.kwargs['failure'];e=Mock()
        e.get_dbus_name.return_value='org.bluez.Error.ConnectionAttemptFailed';self.assertEqual(f(e),('retryable',None))
        e.get_dbus_name.return_value='org.freedesktop.DBus.Error.NoReply';self.assertIsInstance(f(e)[1],TimeoutError)
        e.get_dbus_name.return_value='org.bluez.Error.AuthenticationRejected';self.assertEqual(f(e),('rejected',None))

    def test_disappearance_during_properties_check(self):
        i=self.setup_iface({'Paired':False})
        class Missing(Exception):
            def get_dbus_name(self):
                return 'org.freedesktop.DBus.Error.UnknownObject'
        i._trace_iface.return_value.GetAll.side_effect=Missing('gone')
        done=Mock();i.begin_manual_pair_device('AA',done)
        done.assert_called_once_with('unreadable-state',None)
        i._begin_call.assert_not_called()
        i._forget_device_path.assert_called_once_with('AA')

    def test_missing_before_properties_check(self):
        i=self.setup_iface({'Paired':False});i.resolve_device_path.return_value=None
        done=Mock();i.begin_manual_pair_device('AA',done)
        done.assert_called_once_with('missing',None)
        i._begin_call.assert_not_called()


def test_serialization():
    import threading
    w,p=workflow([]);entered=threading.Event();release=threading.Event()
    def call(mac):
        entered.set();assert release.wait(2);return 'success'
    p.manual_pair_device.side_effect=call
    a=threading.Thread(target=lambda:w.run('AA',lambda:False));a.start();assert entered.wait(2)
    b=threading.Thread(target=lambda:w.run('BB',lambda:True));b.start();b.join(2)
    assert p.manual_pair_device.call_count==1
    release.set();a.join(2)

def test_capacity_rejection_clears_queued(monkeypatch):
    import test_connect_dedup_and_trace as h
    from asha_manager.bluetooth.connect_trace import ConnectTracer, CANCELLED
    # Harness mutates module readers; restore them with monkeypatch.
    monkeypatch.setattr(h.connector_mod,'cached_cmd',h.connector_mod.cached_cmd)
    monkeypatch.setattr(h.connector_mod,'read_device_property_bool',h.connector_mod.read_device_property_bool)
    tracer=ConnectTracer(h._Logger())
    conn,mgr,logger=h._make_connector(Mock(),tracer=tracer)
    try:
        conn._adopt_if_already_connected=Mock(return_value=False)
        conn.device_manager.reserve_slot=Mock(return_value=False)
        tracer.match(h.MAC)
        assert not conn.handle_device_found(h.MAC,h.NAME)
        assert tracer.get_state(h.MAC)==CANCELLED
    finally:
        conn.close();mgr.stop()


def test_missing_target_does_not_suspend_other_addresses():
    w,p=workflow(['missing','success'])
    assert not w.run('AA',lambda:False)
    assert not w.unknown
    assert w.run('BB',lambda:False)


def test_precheck_error_does_not_suspend():
    w,p=workflow(['unreadable-state','success'])
    assert not w.run('AA',lambda:False)
    assert w.run('BB',lambda:False)

def test_connector_uses_single_initial_delay(monkeypatch):
    import time
    from types import SimpleNamespace
    import test_connect_dedup_and_trace as h
    monkeypatch.setattr(h.connector_mod,'cached_cmd',h.connector_mod.cached_cmd)
    monkeypatch.setattr(h.connector_mod,'read_device_property_bool',h.connector_mod.read_device_property_bool)
    conn,mgr,_=h._make_connector(Mock(),pre_connect_delay=0)
    try:
        conn._adopt_if_already_connected=Mock(return_value=False)
        conn.backend.manual_pairing=SimpleNamespace(INITIAL_DELAY=.03)
        calls=[]
        conn._connect_device=lambda *args: calls.append(time.monotonic()) or False
        start=time.monotonic()
        assert not conn.handle_device_found(h.MAC,h.NAME)
        assert len(calls)==1
        assert calls[0]-start >= .03
    finally:
        conn.close();mgr.stop()

