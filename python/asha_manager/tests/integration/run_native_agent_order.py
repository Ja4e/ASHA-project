"""Native GLib/Agent1 startup barrier, no hardware. Modes: success, power, agentfail, agenthang."""
import logging
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
MODE = sys.argv[1] if len(sys.argv) > 1 else 'success'
PROCEED = False   # DBUS.AGENT_PROCEED_ON_FAILURE=true is rejected: registration must succeed when enabled
class Config:
    def get(self, key, typ, default, cli_key=None, env_key=None):
        return {'DBUS.AGENT': True, 'DBUS.AGENT_PROCEED_ON_FAILURE': PROCEED, 'DBUS.ADAPTER_PATH': '/org/bluez/hci7',
                'DBUS.STARTUP_TIMEOUT': 3.0}.get(key, default)

with tempfile.TemporaryDirectory(prefix='asha-agent-order-') as tmp:
    conf = Path(tmp)/'bus.conf'
    conf.write_text(f'<busconfig><type>session</type><listen>unix:path={tmp}/bus</listen>'
        '<policy context="default"><allow send_destination="*"/><allow own="*"/>'
        '<allow receive_sender="*"/></policy></busconfig>')
    daemon = subprocess.Popen(['dbus-daemon', '--nofork', '--print-address=1', '--config-file='+str(conf)], stdout=subprocess.PIPE, text=True)
    address = daemon.stdout.readline().strip()
    os.environ.update(DBUS_SYSTEM_BUS_ADDRESS=address, ASHA_TEST_REQUIRE_AGENT='1', ASHA_TEST_ADAPTER='/org/bluez/hci7')
    os.environ.pop('ASHA_TEST_ALLOW_AGENT_FAILURE', None)
    fake = subprocess.Popen([sys.executable, str(Path(__file__).resolve().parent/'fake_bluez_async.py'), address, MODE], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    proxy = None
    try:
        assert fake.stdout.readline().strip() == 'READY'
        import dbus
        from asha_manager.bluetooth.backend.dbus import DbusProxy
        from asha_manager.bluetooth.agent import LifecycleAgent
        from asha_manager.bluetooth.lifecycle import BluetoothDBusLifecycle
        from asha_manager.bluetooth.manager import BluetoothManager
        logging.basicConfig(level=logging.INFO)
        events = []
        original_export = LifecycleAgent.__init__
        def exported(self, *a, **kw):
            original_export(self, *a, **kw)
            events.append('Agent1 creation/export completed')
        original_register = DbusProxy.register_lifecycle_agent
        def registered(self):
            try:
                result = original_register(self)
            except Exception:
                raise
            events.append('RegisterAgent completion received')
            return result
        def trace_method(original):
            def traced(self, bus_name, path, interface, method, *args, **kwargs):
                if interface not in ('org.freedesktop.DBus', 'org.bluez.AgentManager1'):
                    assert 'RegisterAgent completion received' in events, (interface, method, events)
                    if not any(e.startswith('First subsequent BlueZ') for e in events):
                        events.append('First subsequent BlueZ call: ' + interface + '.' + method)
                return original(self, bus_name, path, interface, method, *args, **kwargs)
            return traced
        proxy = DbusProxy(Config(), logging.getLogger('native-order'))
        assert proxy._worker is None and proxy._real is None
        assert proxy._glib_loop_thread is None
        lifecycle = BluetoothDBusLifecycle(Config(), SimpleNamespace(_proxy=proxy), logging.getLogger('lifecycle'), enable_power=MODE == 'power')
        manager = BluetoothManager.__new__(BluetoothManager)
        manager.dbus_lifecycle = lifecycle
        manager.logger = logging.getLogger('manager')
        manager._use_dbus = True
        manager.backend = SimpleNamespace(_proxy=proxy)
        with patch.object(LifecycleAgent, '__init__', exported), patch.object(DbusProxy, 'register_lifecycle_agent', registered), \
             patch.object(dbus.connection.Connection, 'call_async', trace_method(dbus.connection.Connection.call_async)), \
             patch.object(dbus.connection.Connection, 'call_blocking', trace_method(dbus.connection.Connection.call_blocking)):
            if MODE in ('agentfail', 'agenthang'):
                try:
                    manager.initialize_bluetooth()
                except RuntimeError as exc:
                    assert 'Bluetooth startup stopped' in str(exc)
                else:
                    raise AssertionError('startup continued after failed registration')
                try:
                    manager.start()
                except RuntimeError as exc:
                    assert 'must complete' in str(exc)
                else:
                    raise AssertionError('start bypassed failed barrier')
            else:
                manager.initialize_bluetooth()
        real = proxy.wait_for_interface()
        assert real is not None
        # Exclude these test-only inspection methods from the simulator's trace.
        am = dbus.Interface(real.bus.get_object('org.bluez', '/org/bluez', introspect=False), 'org.bluez.AgentManager1')
        wire_events = list(map(str, am.TestEvents()))
        assert not any('VIOLATION' in e for e in wire_events), wire_events
        if MODE in ('agentfail', 'agenthang'):
            assert not lifecycle.started and not proxy._startup_ready
            assert real.adapter is None and real.device_manager is None
            assert not any(e.startswith('BlueZ:') for e in wire_events), wire_events
            assert events == ['Agent1 creation/export completed'], events
            print('PASS registration failure/timeout stops startup: no subsequent BlueZ operations; start blocked')
        else:
            assert events[:2] == ['Agent1 creation/export completed', 'RegisterAgent completion received'], events
            assert len(events) == 3 and events[2].startswith('First subsequent BlueZ'), events
            first_bluez = next(i for i, e in enumerate(wire_events) if e.startswith('BlueZ:'))
            assert wire_events.index('Agent1 exported and callable') < wire_events.index('RegisterAgent reply') < first_bluez, wire_events
            assert lifecycle.started and proxy._startup_ready
            counts = list(am.TestCounts())
            manager.initialize_bluetooth()
            assert list(am.TestCounts()) == counts == [1, 0]
            proxy.start_scan()
            if MODE == 'power':
                props = dbus.Interface(real.adapter, 'org.freedesktop.DBus.Properties')
                assert props.Get('org.bluez.Adapter1', 'Powered')
            proxy.stop_scan()
            proxy.unregister_lifecycle_agent()
            print('PASS actual Agent1 export < RegisterAgent reply/completion < first BlueZ adapter operation')
            print('PASS inert bootstrap proxy, configured hci7, partial initialization reuse, subsequent discovery')
        print('Client events:', events)
        print('Wire events:', wire_events)
        print('NATIVE AGENT ORDER PASS:', MODE)
    finally:
        if proxy is not None:
            proxy.stop()
        fake.terminate()
        fake.wait(timeout=5)
        errors = fake.stderr.read()
        if errors:
            print(errors, file=sys.stderr)
        daemon.terminate()
        daemon.wait(timeout=5)

