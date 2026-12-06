"""Independent manual GATT settings, serialization, lifecycle and UI layout."""
import threading
from unittest.mock import Mock, patch
import pytest

from asha_manager.bluetooth.manual_gatt import ManualGattController
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.core.event_bus import EventBus
from asha_manager.core.events import ManualGattResult
from test_dbus_proxy_architecture import _GLibTestBase

MAC='0A:0B:0C:0D:0E:10'

def make(values=None):
    data={'GTK':{'GATT':values or {}}, 'GATT':{'ALLOW':False,'FREQUENCY_INT':99,'TRIGGER_DURATION':30,'VOLUME_VALUE':'0x01'}}
    config=ConfigResolver(ConfigLoader({},file_data=data),DEFAULTS)
    backend=Mock();backend.write_manual_characteristic.return_value=True
    devices=Mock();devices.list_connected.return_value=[(MAC,'test','primary')]
    bus=EventBus();states=[];bus.subscribe('ManualGattResult',states.append)
    ctl=ManualGattController(config,backend,devices,bus,Mock())
    return ctl,backend,devices,states


def test_defaults_independent_and_one_immediate_write():
    c,b,d,s=make()
    try:
        c.start();c.submit('0xE0',1).result(2)
        b.write_manual_characteristic.assert_called_once_with(MAC,DEFAULTS['GTK']['GATT']['VOLUME_ID'],'0xE0',timeout=4.0)
        assert s[-1].state=='completed'
        assert c._settings()['TRIGGER_DURATION']==0 and c._settings()['FREQUENCY_INT']==1
        assert c._settings()['VOLUME_VALUE']=='0xff'
        b.write_characteristic.assert_not_called()
    finally:c.shutdown()


def test_zero_delay_does_not_call_wait():
    c,b,d,s=make();cancel=Mock();cancel.is_set.return_value=False
    try:
        c._run(d.list_connected(),c._settings(),'0xE0',1,cancel)
        cancel.wait.assert_not_called();assert b.write_manual_characteristic.call_count==1
    finally:c.shutdown()

@pytest.mark.parametrize('mode,expected',[('fixed',[.2,.2,.2]),('increment',[.2,.4,.6])])
def test_manual_custom_delay_and_repetition(mode,expected):
    c,b,d,s=make({'TRIGGER_MODE':mode,'TRIGGER_DURATION':.2,'FREQUENCY_INT':3})
    cancel=Mock();cancel.is_set.return_value=False;cancel.wait.return_value=False
    try:
        c._run(d.list_connected(),c._settings(),'0xE1',2,cancel)
        assert [v.args[0] for v in cancel.wait.call_args_list]==pytest.approx(expected)
        assert b.write_manual_characteristic.call_count==3
    finally:c.shutdown()


def test_independent_uuid_and_secondary_selection():
    c,b,d,s=make({'VOLUME_ID':'1234','VOLUME_SEC_ID':'5678','WRITE_TIMEOUT':2.0})
    d.list_connected.return_value=[(MAC,'p','primary'),('AA:BB:CC:DD:EE:FF','s','secondary')]
    try:
        c.start();c.submit('0xFF').result(2)
        assert [call.args[1] for call in b.write_manual_characteristic.call_args_list]==['1234','5678']
        assert all(call.kwargs['timeout']==2.0 for call in b.write_manual_characteristic.call_args_list)
    finally:c.shutdown()

@pytest.mark.parametrize('reason',['not_started','disabled','disconnected','invalid'])
def test_no_write_when_not_eligible(reason):
    c,b,d,s=make({'ALLOW':reason!='disabled'})
    try:
        if reason!='not_started':c.start()
        if reason=='disconnected':d.list_connected.return_value=[]
        assert c.submit('0x1234' if reason=='invalid' else '0xE0') is None
        b.write_manual_characteristic.assert_not_called()
        assert s[-1].state in ('skipped','disabled','failed')
    finally:c.shutdown()

@pytest.mark.parametrize('failure',[False,TimeoutError('unknown outcome')])
def test_failure_stops_repetitions_without_retry(failure):
    c,b,d,s=make({'FREQUENCY_INT':4})
    if isinstance(failure,Exception):b.write_manual_characteristic.side_effect=failure
    else:b.write_manual_characteristic.return_value=failure
    try:
        c.start();c.submit('0xE0').result(2)
        assert b.write_manual_characteristic.call_count==1
        assert s[-1].state=='failed'
        d.set_vol.assert_not_called();b.write_characteristic.assert_not_called()
    finally:c.shutdown()


def test_newer_click_supersedes_unsent_old_repetitions_and_serializes():
    c,b,d,s=make({'FREQUENCY_INT':3});entered=threading.Event();release=threading.Event();values=[]
    def write(mac,uuid,volume,timeout):
        values.append(volume)
        if len(values)==1:entered.set();assert release.wait(2)
        return True
    b.write_manual_characteristic.side_effect=write
    try:
        c.start();old=c.submit('0xE0',1);assert entered.wait(2)
        new=c.submit('0xFF',2)
        assert not new.done() and values==['0xE0']
        release.set();old.result(2);new.result(2)
        assert values==['0xE0','0xFF','0xFF','0xFF']
        assert any(e.request_id==1 and e.state=='superseded' for e in s)
    finally:release.set();c.shutdown()


def test_pause_cancels_delays_and_can_resume_without_closing_backend():
    c,b,d,s=make({'TRIGGER_DURATION':60.0})
    try:
        c.start();f=c.submit('0xE0');c.pause();f.result(2)
        b.write_manual_characteristic.assert_not_called()
        assert c.submit('0xFF') is None
        c.start();assert c._accepting
        b.stop.assert_not_called();b.remove.assert_not_called()
    finally:c.shutdown()


def test_shutdown_rejects_new_work():
    c,b,d,s=make();c.start();c.shutdown();c.shutdown()
    assert c.submit('0xE0') is None
    b.write_manual_characteristic.assert_not_called()


def test_env_override_and_schema(monkeypatch):
    monkeypatch.setenv('ASHA_GTK_GATT_FREQUENCY_INT','2')
    monkeypatch.setenv('ASHA_GTK_GATT_TRIGGER_DURATION','0.05')
    c,b,d,s=make()
    try:
        assert c._settings()['FREQUENCY_INT']==2
        assert c._settings()['TRIGGER_DURATION']==.05
        monkeypatch.setenv('ASHA_GTK_GATT_FREQUENCY_INT','0')
        assert any('GTK.GATT.FREQUENCY_INT' in e for e in ConfigValidator.validate(c.config,CONFIG_SCHEMA))
    finally:c.shutdown()

class BackendRoutingTests(_GLibTestBase):
    def test_dbus_manual_bypasses_pool_even_when_pool_would_succeed(self):
        backend=self._mod.DBusBackend.__new__(self._mod.DBusBackend)
        backend._pool=Mock();backend._proxy=Mock();backend._proxy.gatt_write_manual.return_value=True
        assert backend.write_manual_characteristic(MAC,'1234','0xE0',timeout=2)
        backend._proxy.gatt_write_manual.assert_called_once_with(MAC,'1234','0xE0',timeout=2)
        backend._pool.execute.assert_not_called()

    def test_dbus_failure_does_not_fall_back_to_cli(self):
        backend=self._mod.DBusBackend.__new__(self._mod.DBusBackend)
        backend._pool=Mock();backend._proxy=Mock();backend._proxy.gatt_write_manual.side_effect=TimeoutError()
        with pytest.raises(TimeoutError):backend.write_manual_characteristic(MAC,'1234','0xE0',timeout=2)
        backend._pool.execute.assert_not_called()


def test_cli_manual_uses_existing_transport_once():
    from asha_manager.bluetooth.backend.base import BluetoothBackend
    b=BluetoothBackend();b.write_characteristic=Mock(return_value=True)
    assert b.write_manual_characteristic(MAC,'1234','0xE0',timeout=2)
    b.write_characteristic.assert_called_once_with(MAC,'1234','0xE0',timeout=2)

@pytest.mark.parametrize('enabled',[False,True])
def test_latency_widgets_conditional_but_gatt_always_present(enabled):
    from asha_manager.gui import gtk_manager as gm
    from asha_manager.config.session_config import SessionConfig
    from asha_manager.core.state import RuntimeState
    config=SessionConfig(ConfigResolver(ConfigLoader({}),DEFAULTS))
    dm=Mock();dm.list_connected.return_value=[];runtime=RuntimeState();runtime.set_latencies(34,0)
    gtk=Mock();gtk.Orientation.VERTICAL=1;gtk.Orientation.HORIZONTAL=2
    # Entry uses automatic configuration, not the separate manual default.
    config.set('GTK.GATT.VOLUME_VALUE','0xD0')
    config.set('GATT.VOLUME_VALUE','0xE0')
    with patch.object(gm,'Gtk',gtk,create=True),patch.object(gm,'GLib',Mock(),create=True):
        ui=gm.GtkUIManager(config,Mock(),runtime,dm,EventBus(),Mock(),show_latency_controls=enabled)
        ui._gtk_app=Mock();ui._create_window()
        labels=[c.kwargs.get('label') for c in gtk.Label.call_args_list]
        buttons=[c.kwargs.get('label') for c in gtk.Button.call_args_list]
        assert ('Latency Settings (ms)' in labels)==enabled
        assert ('Apply' in buttons)==enabled and ('Reset to startup' in buttons)==enabled
        assert 'Trigger GATT' in buttons
        assert gtk.SpinButton.new_with_range.call_count==(2 if enabled else 0)
        gtk.Entry.return_value.set_text.assert_called_with('0xE0')


def test_stale_manual_status_cannot_overwrite_new_click():
    from asha_manager.gui import gtk_manager as gm
    ui=gm.GtkUIManager.__new__(gm.GtkUIManager)
    ui._gatt_request_seq=2;ui._stop_requested=False;ui._gatt_status_label=Mock()
    glib=Mock();glib.idle_add.side_effect=lambda f:f()
    with patch.object(gm,'GLib',glib,create=True):
        ui._on_manual_gatt_result(ManualGattResult(request_id=1,message='old'))
        ui._gatt_status_label.set_text.assert_not_called()
        ui._on_manual_gatt_result(ManualGattResult(request_id=2,message='new'))
        ui._gatt_status_label.set_text.assert_called_once_with('new')


def test_readiness_tracks_start_pause_and_connected_devices_without_io():
    c,b,d,s=make()
    try:
        assert 'startup/restart/shutdown' in c.readiness()
        c.start();assert c.readiness().startswith('Ready:')
        assert s[-1].state == 'readiness'
        d.list_connected.return_value=[]
        assert c.readiness() == 'Not ready: no connected devices'
        c.pause();assert 'startup/restart/shutdown' in c.readiness()
        b.write_manual_characteristic.assert_not_called()
        b.read_characteristic.assert_not_called()
    finally:c.shutdown()


def test_readiness_disabled():
    c,b,d,s=make({'ALLOW':False})
    try:
        c.start();assert c.readiness() == 'Not ready: manual GATT is disabled'
    finally:c.shutdown()


def test_queued_readiness_cannot_overwrite_request_status():
    from asha_manager.gui import gtk_manager as gm
    ui=gm.GtkUIManager.__new__(gm.GtkUIManager)
    ui._stop_requested=False;ui._gatt_has_request=False;ui._gatt_status_label=Mock()
    pending=[]
    with patch.object(gm,'GLib',Mock(),create=True) as glib:
        glib.idle_add.side_effect=pending.append
        ui._refresh_gatt_readiness()
    ui._gatt_has_request=True
    pending.pop()()
    ui._gatt_status_label.set_text.assert_not_called()

