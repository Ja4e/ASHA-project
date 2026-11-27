"""Real readback controller + DbusProxy async queue, with controlled replies."""
import threading
from types import SimpleNamespace
from unittest.mock import Mock, patch
from asha_manager.bluetooth.gatt_readback import GattReadbackController
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.core.event_bus import EventBus
from asha_manager.core.events import DeviceConnected, DeviceDisconnected
from test_dbus_proxy_architecture import _GLibTestBase

class Calls(list):
    def __init__(self):
        super().__init__(); self.changed=threading.Condition()
    def append(self, value):
        with self.changed:
            super().append(value); self.changed.notify_all()
    def wait_size(self, size):
        with self.changed:
            return self.changed.wait_for(lambda:len(self)>=size,timeout=1)

class TestReadback(_GLibTestBase):
    def build(self, devices=None, timeout=.2):
        started=threading.Event();calls=Calls()
        def begin(mac, uuid, timeout, done):
            calls.append((mac,uuid,done));started.set()
        real=SimpleNamespace(begin_gatt_read=begin, get_devices=lambda:{'AA':'Aid'}, close=lambda:None)
        proxy=self._make_proxy_with_real_iface(real)
        backend=self._mod.DBusBackend.__new__(self._mod.DBusBackend);backend._proxy=proxy
        config=ConfigResolver(ConfigLoader({},file_data={'GTK':{'GATT':{'READ_TIMEOUT':timeout,'VOLUME_ID':'1234','VOLUME_SEC_ID':'5678'}}}),DEFAULTS)
        devices=devices or [('AA','Aid','primary')]
        manager=SimpleNamespace(list_connected=lambda:list(devices))
        bus=EventBus(); updates=[];completed=threading.Event()
        def updated(e):
            updates.append(e.rows)
            if e.rows and all(r.state!='reading' for r in e.rows):completed.set()
        bus.subscribe('GattReadbackUpdated',updated)
        ctl=GattReadbackController(config,backend,manager,bus,Mock())
        self.addCleanup(proxy.stop);self.addCleanup(ctl.shutdown)
        return ctl,proxy,calls,started,completed,updates,bus,devices

    def test_one_read_actual_value_and_nonblocking_proxy(self):
        c,p,calls,started,done,updates,bus,devices=self.build()
        c.open_window();assert not calls # startup barrier
        c.start();assert started.wait(1)
        assert p._call('get_devices',timeout=.1)=={'AA':'Aid'} # pending read doesn't own worker
        c.refresh();bus.publish(DeviceConnected(mac='AA'));assert len(calls)==1
        calls[0][2](b'\xe1',None);assert done.wait(1)
        assert updates[-1][0].value==b'\xe1' # not configured ff
        assert updates[-1][0].state=='obtained'
        assert len(calls)==1

    def test_failure_and_unsupported(self):
        for error,state in [(RuntimeError('transport lost'),'unconfirmed'),(NotImplementedError('read unsupported'),'unsupported')]:
            c,p,calls,started,done,updates,*_=self.build()
            c.start();c.open_window();assert started.wait(1)
            calls[0][2](None,error);assert done.wait(1)
            assert updates[-1][0].state==state and updates[-1][0].value is None
            c.refresh();assert len(calls)==1
            c.shutdown();p.stop()

    def test_timeout_no_retry_and_late_reply_discarded(self):
        c,p,calls,started,done,updates,*_=self.build(timeout=.1)
        c.start();c.open_window();assert started.wait(1);assert done.wait(1)
        assert updates[-1][0].state=='timeout' and updates[-1][0].value is None
        calls[0][2](b'\xff',None)
        assert p._call('get_devices')=={'AA':'Aid'}
        assert updates[-1][0].value is None and len(calls)==1

    def test_multiple_devices_and_secondary_uuid(self):
        c,p,calls,started,done,updates,*_=self.build([('AA','same','primary'),('BB','same','secondary')])
        c.start();c.open_window();assert started.wait(1)
        calls[0][2](b'\xe0',None)
        assert calls.wait_size(2)
        assert calls[0][1]=='1234' and calls[1][1]=='5678'
        calls[1][2](b'\xd0',None)
        assert done.wait(1)
        assert {r.mac:r.value for r in updates[-1]}=={'AA':b'\xe0','BB':b'\xd0'}

    def test_close_disconnect_and_reopen_invalidate_stale_read(self):
        c,p,calls,started,done,updates,bus,devices=self.build()
        c.start();c.open_window();assert started.wait(1)
        c.close_window();calls[0][2](b'\xaa',None)
        c.pause();assert not any(r.value==b'\xaa' for rows in updates for r in rows)
        devices.clear();bus.publish(DeviceDisconnected(mac='AA',device_name='Aid',dtype='primary'))
        c.start();c.open_window();assert updates[-1]==()
        devices.append(('BB','Second','secondary'));started.clear()
        bus.publish(DeviceConnected(mac='BB'));assert started.wait(1)
        calls[-1][2](b'\xbb',None);assert done.wait(1)
        assert updates[-1][0].mac=='BB'

    def test_cli_backend_reports_unsupported(self):
        from asha_manager.bluetooth.backend.base import BluetoothBackend
        with self.assertRaises(NotImplementedError):BluetoothBackend().read_characteristic('AA','1234')


def make_ui():
    from asha_manager.gui import gtk_manager as gm
    ui=gm.GtkUIManager.__new__(gm.GtkUIManager)
    ui._stop_requested=False;ui._window=object();ui._gatt_volume_entry=Mock()
    ui._gatt_entry_initialized=False;ui._gatt_entry_edited=False;ui._setting_readback=False
    ui._gatt_volume_entry.set_text.side_effect=lambda value:ui._on_gatt_entry_changed(ui._gatt_volume_entry)
    return ui


def deliver(ui, rows):
    from asha_manager.gui import gtk_manager as gm
    from asha_manager.core.events import GattReadbackUpdated
    pending=[];glib=Mock();glib.idle_add.side_effect=pending.append
    with patch.object(gm,'GLib',glib,create=True):
        ui._on_readback(GattReadbackUpdated(tuple(rows)))
    return pending.pop()


def test_readback_populates_entry_once_on_gtk_dispatch():
    from asha_manager.bluetooth.gatt_readback import ReadbackRow
    ui=make_ui();row=ReadbackRow(1,'AA','Aid','1234','obtained',b'\xe0')
    apply=deliver(ui,[row]);ui._gatt_volume_entry.set_text.assert_not_called();apply()
    ui._gatt_volume_entry.set_text.assert_called_once_with('0xE0')
    assert not ui._gatt_entry_edited
    deliver(ui,[ReadbackRow(2,'AA','Aid','1234','obtained',b'\xd0')])()
    ui._gatt_volume_entry.set_text.assert_called_once()


def test_late_read_does_not_overwrite_user_edit():
    from asha_manager.bluetooth.gatt_readback import ReadbackRow
    ui=make_ui();apply=deliver(ui,[ReadbackRow(1,'AA','Aid','1234','obtained',b'\xe0')])
    ui._on_gatt_entry_changed(ui._gatt_volume_entry);apply()
    ui._gatt_volume_entry.set_text.assert_not_called()


def test_failed_read_has_no_default_substitution():
    from asha_manager.bluetooth.gatt_readback import ReadbackRow
    for state in ('timeout','unsupported','unconfirmed'):
        ui=make_ui();deliver(ui,[ReadbackRow(1,'AA','Aid','1234',state)])()
        ui._gatt_volume_entry.set_text.assert_not_called()
        ui._gatt_volume_entry.set_placeholder_text.assert_called_with('Read unavailable')


def test_multiple_reads_wait_for_completion_and_do_not_choose_arbitrary_value():
    from asha_manager.bluetooth.gatt_readback import ReadbackRow
    ui=make_ui();one=ReadbackRow(1,'AA','Aid','1234','obtained',b'\xe0')
    deliver(ui,[one,ReadbackRow(2,'BB','Other','1234','reading')])()
    assert not ui._gatt_entry_initialized
    deliver(ui,[one,ReadbackRow(2,'BB','Other','1234','obtained',b'\xd0')])()
    ui._gatt_volume_entry.set_text.assert_not_called()
    ui._gatt_volume_entry.set_placeholder_text.assert_called_with('Different device values')
    assert 'BB' in ui._gatt_volume_entry.set_tooltip_text.call_args.args[0]


def test_matching_multiple_devices_fill_entry():
    from asha_manager.bluetooth.gatt_readback import ReadbackRow
    ui=make_ui();deliver(ui,[ReadbackRow(i,mac,'Aid','1234','obtained',b'\xe0')
                            for i,mac in enumerate(('AA','BB'))])()
    ui._gatt_volume_entry.set_text.assert_called_once_with('0xE0')


def test_old_window_read_does_not_fill_new_entry():
    from asha_manager.bluetooth.gatt_readback import ReadbackRow
    ui=make_ui();apply=deliver(ui,[ReadbackRow(1,'AA','Aid','1234','obtained',b'\xe0')])
    ui._gatt_volume_entry=Mock();apply()
    ui._gatt_volume_entry.set_text.assert_not_called()

class TestNativeReadDispatch(_GLibTestBase):
    def test_readvalue_uses_existing_bus_native_callbacks_and_typed_options(self):
        iface=self._make_iface(object())
        iface._async_lock=threading.Lock();iface._pending_async={};iface._service_name='org.bluez'
        iface.resolve_characteristic_path=Mock(return_value='/actual/device/char')
        char=Mock();iface.bus=Mock();iface.bus.get_object.return_value=char
        callback={};entered=threading.Event();results=[]
        def read(options, **kwargs):
            assert options=={}
            callback.update(kwargs);entered.set();return Mock()
        char.ReadValue.side_effect=read
        proxy=self._make_proxy_with_real_iface(iface)
        def caller():
            try:results.append(proxy.gatt_read('AA','1234',timeout=.5))
            except Exception as exc:results.append(exc)
        with patch.object(self._mod.dbus,'Interface',lambda obj,interface:obj), \
             patch.object(self._mod.dbus,'Dictionary',side_effect=lambda value,signature:dict(value)) as dictionary:
            t=threading.Thread(target=caller);t.start()
            try:
                assert entered.wait(1)
                dictionary.assert_called_once_with({},signature='sv')
                assert callback['timeout']==.5
                iface.resolve_characteristic_path.assert_called_once_with('AA','1234')
                iface.bus.get_object.assert_called_once_with('org.bluez','/actual/device/char',introspect=False)
                callback['reply_handler']([0xe2]);t.join(1)
                assert results==[b'\xe2'] and iface._pending_async=={}
                char.ReadValue.assert_called_once()
            finally:proxy.stop();t.join(1)

