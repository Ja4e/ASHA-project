"""Real Application.run + GTK4 (Xvfb) + dbus-python/GLib + private BlueZ simulator.
Run via xvfb-run -a, with PYTHONPATH=/usr/lib/python3/dist-packages.
Modes: success, agentfail, agenthang, agentoff. No Bluetooth hardware needed.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
MODE = sys.argv[1] if len(sys.argv)>1 else 'success'
MAC = '0A:0B:0C:0D:0E:81'
UUID = '00e4ca9e-ab14-41e4-8823-f9e70c7e91df'
FAILED = MODE in ('agentfail','agenthang')
COMBINER = MODE in ('combiner', 'configprecedence')
REPEATS = 2 if MODE in ('manualcustom', 'configprecedence') else 1
with tempfile.TemporaryDirectory(prefix='asha-gtk-native-') as tmp:
    tmp=Path(tmp)
    busconf=tmp/'bus.conf'
    busconf.write_text(f'<busconfig><type>session</type><listen>unix:path={tmp}/bus</listen><policy context="default"><allow send_destination="*"/><allow own="*"/><allow receive_sender="*"/></policy></busconfig>')
    daemon=subprocess.Popen(['dbus-daemon','--nofork','--print-address=1','--config-file='+str(busconf)],stdout=subprocess.PIPE,text=True)
    address=daemon.stdout.readline().strip()
    os.environ.update(DBUS_SYSTEM_BUS_ADDRESS=address,DBUS_SESSION_BUS_ADDRESS=address,ASHA_TEST_ADAPTER='/org/bluez/hci7',GTK_A11Y='none')
    if MODE!='agentoff':os.environ['ASHA_TEST_REQUIRE_AGENT']='1'
    os.environ.pop('ASHA_TEST_ALLOW_AGENT_FAILURE',None)
    fake=subprocess.Popen([sys.executable,str(Path(__file__).resolve().parent/'fake_bluez_async.py'),address,MODE],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
    app=None
    try:
        assert fake.stdout.readline().strip()=='READY'
        import dbus
        from gi.repository import GLib
        from asha_manager.cli import build_cli_parser
        from asha_manager.app.application import Application
        from asha_manager.gui.gtk_manager import GtkUIManager
        from asha_manager.bluetooth.backend.dbus import DbusProxy
        from asha_manager.bluetooth.agent import LifecycleAgent
        cfg=tmp/'config.json'
        cfg.write_text(json.dumps({
            'LOCK':{'DIR':str(tmp/'lock')},
            'APP':{'PRIMARY_DEVICES':['NO_AUTOCONNECT'],'SECONDARY_DEVICES':[],
                   'SHUTDOWN_WATCHDOG_TIMEOUT':0,'DISCONNECT_ON_EXIT':not FAILED},
            'GTK':{'ENABLED':True,'KEEP_ON_RECONNECT':True,
                   'GATT':{'FREQUENCY_INT':REPEATS,'TRIGGER_DURATION':.01 if REPEATS>1 else 0.0}},
            'DBUS':{'AGENT':MODE!='agentoff','AGENT_PROCEED_ON_FAILURE':False,
                    'ADAPTER_PATH':'/org/bluez/hci7','POWER_CONTROL':not FAILED},
            'BTP':{'BLUETOOTHCTL_CMD':['/bin/cat']},
            'ASHA':{'AUTO_BUILD':False},
            'GATT':{'VOLUME_VALUE':'0xE0','FREQUENCY_INT':9,'TRIGGER_DURATION':10.0},
            'PERSIST':{'VOLUMES_ENABLED':False,'LATENCIES_ENABLED':False}}))
        args=build_cli_parser().parse_args(['--config',str(cfg),'--use-dbus','--enable-bluetooth','--audio-combiner' if COMBINER else '--no-audio-combiner','--no-persist-latencies'] + ([] if FAILED else ['--disconnect']))
        if MODE == 'configprecedence':
            # Deliberately conflicting sources exercise the real Bootstrap,
            # typed settings, GTK widgets and manual native GATT write count.
            data=json.loads(cfg.read_text())
            data['GTK']['ENABLED']=False
            data['GTK']['GATT']['FREQUENCY_INT']=4
            data['GATT']['VOLUME_VALUE']='0xB0'
            cfg.write_text(json.dumps(data))
            os.environ.update(ASHA_GTK_ENABLED='true', ASHA_AUDIO_ENABLED='true',
                              ASHA_GATT_VOLUME_VALUE='0xE0', ASHA_GTK_GATT_FREQUENCY_INT='2',
                              ASHA_DBUS_AGENT_PROXY_TIMEOUT='1.5', ASHA_DBUS_AGENT_WIRE_TIMEOUT='0.75')
            args=build_cli_parser().parse_args([
                '--config',str(cfg),'--use-dbus','--enable-bluetooth',
                '--no-gtk-ui','--no-audio-combiner','--no-persist-latencies','--disconnect',
                '--gatt-volume-value','0xC0','--gtk-gatt-frequency-int','3'])

        events=[];callback_threads=[];cli=[]
        activate=GtkUIManager._on_activate
        def activated(self, app):
            assert GLib.MainContext.default().is_owner()
            # Observe the actual readiness boundary before it releases the
            # startup thread; recording after activate() returns is a race.
            ready = self._window_ready.set
            def record_ready():
                assert GLib.MainContext.default().is_owner()
                assert self._window.get_visible()
                events.append('GTK visible/context owner')
                ready()
            with patch.object(self._window_ready, 'set', record_ready):
                activate(self,app)
        register=DbusProxy.register_lifecycle_agent
        def registered(self):
            assert 'GTK visible/context owner' in events
            result=register(self)
            events.append('RegisterAgent completion')
            return result
        auth=LifecycleAgent.RequestAuthorization
        def authorization(self,*args):
            assert GLib.MainContext.default().is_owner()
            callback_threads.append(threading.current_thread().name)
            return auth(self,*args)
        # Use the undecorated decision seam so the actual exported method's
        # dbus-python signature metadata remains untouched.
        decision=LifecycleAgent.decision
        def decided(self,*a):
            assert GLib.MainContext.default().is_owner()
            callback_threads.append(threading.current_thread().name)
            return decision(self,*a)
        def trace(original):
            def call(self,bus,path,interface,method,*a,**kw):
                if interface not in ('org.freedesktop.DBus','org.bluez.AgentManager1') and (bus=='org.bluez' or path.startswith('/org/bluez')):
                    if MODE!='agentoff':assert 'RegisterAgent completion' in events,(interface,method,events)
                    if 'first BlueZ call' not in events:events.append('first BlueZ call')
                return original(self,bus,path,interface,method,*a,**kw)
            return call
        # Only OS helper operations and CLI shutdown subprocess execution are
        # replaced here. The manual-button test also forces the existing pool
        # fallback (no real bluetoothctl) to exercise a real D-Bus GATT write.
        # Application/bootstrap/manager/proxy/GTK are production code.
        with patch('asha_manager.bluetooth.startup.prepare_bluetooth_os'), \
             patch('asha_manager.bluetooth.startup.rfkill_state',return_value=[]), \
             patch('asha_manager.bluetooth.startup.ensure_bluetooth_service'), \
             patch('asha_manager.bluetooth.manager.cached_cmd',side_effect=lambda cmd,**kw:cli.append(cmd)), \
             patch.object(GtkUIManager,'_on_activate',activated), \
             patch.object(DbusProxy,'register_lifecycle_agent',registered), \
             patch.object(LifecycleAgent,'decision',decided), \
             patch.object(dbus.connection.Connection,'call_async',trace(dbus.connection.Connection.call_async)), \
             patch.object(dbus.connection.Connection,'call_blocking',trace(dbus.connection.Connection.call_blocking)):
            app=Application(args)
            proxy=app.bluetooth.backend._proxy
            assert proxy._worker is None and proxy._glib_loop_thread is None
            checks=[]
            def exercise_then_shutdown():
                try:
                    gtk=app.gtk_manager
                    assert gtk.is_open() and gtk.context_is_ready()
                    assert gtk.show_latency_controls == COMBINER
                    assert (gtk._spin1 is not None) == COMBINER
                    assert (gtk._spin2 is not None) == COMBINER
                    assert proxy._glib_loop is None and proxy._glib_loop_thread is None
                    assert not any(t.name=='dbus-mainloop' for t in threading.enumerate())
                    if MODE!='agentoff':
                        assert events.index('GTK visible/context owner')<events.index('RegisterAgent completion')<events.index('first BlueZ call')
                        assert callback_threads==['gtk-ui'],callback_threads
                    real=proxy.wait_for_interface()
                    changed=threading.Event();changes=[]
                    def properties(interface,values,invalid):
                        assert GLib.MainContext.default().is_owner()
                        assert threading.current_thread().name=='gtk-ui'
                        changes.append(dict(values));changed.set()
                    match=real.bus.add_signal_receiver(properties,signal_name='PropertiesChanged',dbus_interface='org.freedesktop.DBus.Properties',bus_name='org.bluez')
                    assert proxy.connect_device(MAC)
                    assert proxy.is_connected(MAC) and proxy.services_resolved(MAC)
                    assert changed.wait(3)
                    assert any(v.get('Connected') for v in changes)
                    assert proxy.gatt_write(MAC,UUID,'0xE0')
                    char=dbus.Interface(real.bus.get_object('org.bluez','/org/bluez/hci7/dev_0A_0B_0C_0D_0E_81/service001/char001',introspect=False),'org.bluez.GattCharacteristic1')
                    assert bytes(char.ReadValue(dbus.Dictionary({},signature='sv')))==b'\xe0'
                    # Closing the window must not stop the shared dispatcher.
                    closed=threading.Event()
                    def close_window():
                        gtk._window.close();closed.set();return False
                    GLib.idle_add(close_window)
                    assert closed.wait(3) and gtk.context_is_ready()
                    assert not gtk.is_open()
                    pulse=threading.Event();GLib.idle_add(lambda:(pulse.set(),False)[1]);assert pulse.wait(3)
                    # Use existing close/reopen API, then the actual GTK GATT button handler.
                    gtk.close_ui()
                    barrier=threading.Event();GLib.idle_add(lambda:(barrier.set(),False)[1]);assert barrier.wait(3)
                    assert gtk.open_ui()
                    initial_status=[];initial_checked=threading.Event()
                    def check_initial_status():
                        initial_status.append(gtk._gatt_status_label.get_text())
                        initial_checked.set();return False
                    GLib.idle_add(check_initial_status);assert initial_checked.wait(3)
                    assert initial_status==['Not ready: no connected devices'],initial_status
                    app.device_manager.add(MAC,'native test','primary','0xE0')
                    from asha_manager.core.events import DeviceConnected
                    if MODE == 'configprecedence':
                        assert app.bluetooth.manual_gatt._settings().frequency_int == 2
                        assert proxy._op_settings.agent_proxy_timeout == 1.5
                        assert proxy._real._op_settings.agent_wire_timeout == 0.75
                        print('PASS ENV beats conflicting CLI and file through live Bootstrap/GTK/settings',flush=True)
                    reads_before=int(char.TestReadCount())
                    app.event_bus.publish(DeviceConnected(mac=MAC))
                    ui_values=[];ui_read=threading.Event()
                    def inspect_readback():
                        ui_values.extend([gtk._readback_label,gtk._gatt_volume_entry.get_text()])
                        assert gtk._gatt_status_label.get_text().startswith('Ready:'),gtk._gatt_status_label.get_text()
                        ui_read.set();return False
                    GLib.idle_add(inspect_readback);assert ui_read.wait(3)
                    assert ui_values[0] is None and ui_values[1]=='0xE0',ui_values

                    triggered=threading.Event(); written=threading.Event(); completed=threading.Event()
                    results=[]
                    def result_ready(event):
                        results.append(event)
                        if event.state=='completed':completed.set()
                    unsub_result=app.event_bus.subscribe('ManualGattResult',result_ready)
                    write=app.bluetooth.backend.write_manual_characteristic
                    def observed_write(*a,**kw):
                        result=write(*a,**kw)
                        if result:written.set()
                        return result
                    unsub=app.event_bus.subscribe('ManualGattTrigger',lambda e:triggered.set())
                    def click():
                        gtk._gatt_volume_entry.set_text('0xD0');gtk._on_trigger_gatt(None);return False
                    before=int(char.TestWriteCount())
                    with patch.object(app.bluetooth.backend,'write_manual_characteristic',observed_write), \
                         patch.object(app.bluetooth.backend._pool,'execute',side_effect=AssertionError('GTK must bypass CLI pool')) as pool:
                        GLib.idle_add(click);assert triggered.wait(3)
                        pulse.clear();GLib.idle_add(lambda:(pulse.set(),False)[1]);assert pulse.wait(3)
                        assert written.wait(3) and completed.wait(3),results
                        # Drain this request, then assert exactly one write.
                        app.bluetooth.manual_gatt.pause()
                        app.bluetooth.manual_gatt.start()
                        pool.assert_not_called()
                    assert int(char.TestReadCount())==reads_before # no read following write
                    assert bytes(char.ReadValue(dbus.Dictionary({},signature='sv')))==b'\xd0'
                    assert int(char.TestWriteCount()) == before + REPEATS
                    ui_checked=threading.Event();ui_text=[]
                    def check_status():
                        ui_text.extend([gtk._gatt_status_label.get_text(),gtk._gatt_volume_entry.get_text()]);ui_checked.set();return False
                    GLib.idle_add(check_status);assert ui_checked.wait(3)
                    assert ui_text==[f'Completed: 0xD0 ({REPEATS} write(s))','0xD0'],ui_text
                    gtk.close_ui()
                    barrier=threading.Event();GLib.idle_add(lambda:(barrier.set(),False)[1]);assert barrier.wait(3)
                    assert gtk.open_ui()
                    ui_values.clear();ui_read.clear()
                    GLib.idle_add(inspect_readback);assert ui_read.wait(3)
                    assert ui_values==[None,'0xE0'],ui_values
                    assert int(char.TestReadCount())==reads_before+1 # explicit test read only; GUI never reads
                    print('PASS configured E0, manual D0, reopen configured E0; zero GUI ReadValue calls; v11 confirmation/counts restored; no readback line',flush=True)
                    unsub_result()
                    print(f'PASS GTK latency controls={COMBINER}; manual writes={REPEATS} despite automatic frequency=9/delay=10; CLI pool never called; write completion event confirmed',flush=True)
                    unsub();app.device_manager.remove(MAC)
                    # Partial restart keeps the agent and the GTK dispatcher.
                    agent=real._lifecycle_agent if MODE!='agentoff' else None
                    app._partial_restart()
                    assert proxy._real is real and gtk.context_is_ready()
                    if agent is not None:assert real._lifecycle_agent is agent and real._agent_registered
                    changed.clear();proxy.disconnect_device(MAC)
                    assert not proxy.is_connected(MAC) and not proxy.services_resolved(MAC)
                    assert changed.wait(3)
                    assert any(v.get('Connected') is not None and not v['Connected'] for v in changes)
                    match.remove()
                    checks.append('all')
                    print('PASS GTK visible + UI callback, Agent1 callback on gtk-ui, discovery, Connected/ServicesResolved signals, GATT write, window reopen, partial restart, disconnect',flush=True)
                finally:
                    app.shutdown()
            app._main_loop=exercise_then_shutdown
            with patch.object(DbusProxy, 'gatt_read', side_effect=AssertionError('GUI must not issue reads')) as read_proxy:
                result=app.run()
                read_proxy.assert_not_called()
            if FAILED:
                assert result==app._exit_code_startup_failed
                assert events==['GTK visible/context owner'],events
                assert not app.bluetooth.dbus_lifecycle.started
                print('PASS registration failure/timeout stops Application.run even with legacy proceed flag',flush=True)
            else:
                assert result==app._exit_code_success and checks==['all'],(result,checks)
                assert len(cli)==2,cli
                assert proxy._stopped and app.gtk_manager._gtk_thread is None
                print('PASS full shutdown retained both CLI commands, D-Bus teardown, then GTK destruction',flush=True)
            print('Startup events:',events,flush=True)
            print('NATIVE GTK APPLICATION PASS:',MODE,flush=True)
    finally:
        if app is not None and not app._shutdown_done:app.shutdown()
        fake.terminate();fake.wait(timeout=5)
        errors=fake.stderr.read()
        if errors:print(errors,file=sys.stderr)
        daemon.terminate();daemon.wait(timeout=5)

