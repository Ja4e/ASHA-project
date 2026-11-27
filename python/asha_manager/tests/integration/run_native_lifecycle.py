"""Run real dbus-python/GLib against a private daemon and simulated BlueZ.
Dependencies: dbus-python, PyGObject, dbus-next, dbus-daemon.
Usage: python asha_manager/tests/integration/run_native_lifecycle.py [success|abort|hang]
"""
import os
import sys
import time
import threading
import subprocess
import tempfile
import logging
from pathlib import Path
from types import SimpleNamespace
ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
MODE = sys.argv[1] if len(sys.argv) > 1 else 'success'
MAC = '0A:0B:0C:0D:0E:81'
class Config:
    def get(self, key, type_hint, default, cli_key=None, env_key=None):
        return {'DBUS.AGENT': True, 'DBUS.ADAPTER_PATH': os.environ.get('ASHA_TEST_ADAPTER','/org/bluez/hci0'), 'DBUS.CALL_TIMEOUT': 2.0, 'DBUS.CONNECT_TIMEOUT': 1.2}.get(key, default)

with tempfile.TemporaryDirectory(prefix='asha-private-bus-') as tmp:
    config = Path(tmp)/'bus.conf'
    config.write_text(f'<busconfig><type>session</type><listen>unix:path={tmp}/bus</listen>'
        '<policy context="default"><allow send_destination="*"/><allow own="*"/>'
        '<allow receive_sender="*"/></policy></busconfig>')
    daemon = subprocess.Popen(['dbus-daemon', '--nofork', '--print-address=1',
        '--config-file='+str(config)], stdout=subprocess.PIPE, text=True)
    address = daemon.stdout.readline().strip()
    os.environ['DBUS_SYSTEM_BUS_ADDRESS'] = address
    fake = subprocess.Popen([sys.executable, str(Path(__file__).resolve().parent/'fake_bluez_async.py'),
        address, MODE], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    proxy = None
    try:
        assert fake.stdout.readline().strip() == 'READY'
        from asha_manager.bluetooth.backend.dbus import DbusProxy
        from asha_manager.bluetooth.advertisement import start_advertising, stop_advertising
        logging.basicConfig(level=logging.INFO)
        proxy = DbusProxy(Config(), logging.getLogger('native-test'))
        import dbus
        from asha_manager.bluetooth.lifecycle import BluetoothDBusLifecycle
        class LifecycleConfig(Config):
            def get(self, key, type_hint, default, cli_key=None, env_key=None):
                if key in ('DBUS.AGENT','DBUS.POWER_CONTROL'): return True
                return super().get(key,type_hint,default,cli_key,env_key)
        # enable_power mirrors --enable-bluetooth (power-ON at startup); DBUS.POWER_CONTROL only governs power-OFF at exit.
        lifecycle = BluetoothDBusLifecycle(LifecycleConfig(), SimpleNamespace(_proxy=proxy), logging.getLogger('lifecycle'),
                                           enable_power=True)
        if MODE == 'agentfail':
            try:
                lifecycle.start()
            except RuntimeError as exc:
                assert 'Bluetooth startup stopped' in str(exc)
            else:
                raise AssertionError('Expected startup stop on registration failure')
            assert proxy._real.adapter is None
            print('PASS registration failure stops startup before adapter operations')
            sys.exit(0)
        lifecycle.start()
        real = proxy.wait_for_interface()
        assert real is not None
        agent_manager = dbus.Interface(real.bus.get_object('org.bluez','/org/bluez'), 'org.bluez.AgentManager1')
        assert list(agent_manager.TestCounts()) == ([0,0] if MODE == 'agentfail' else [1,0])
        lifecycle.start()  # Partial restart must not register again.
        assert list(agent_manager.TestCounts()) == ([0,0] if MODE == 'agentfail' else [1,0])
        print('PASS registration awaited before discovery; exported Agent1 policy cancellation; idempotent startup')
        proxy.start_scan()
        import dbus
        props = dbus.Interface(real.adapter, 'org.freedesktop.DBus.Properties')
        assert props.Get('org.bluez.Adapter1', 'Discovering')
        print('PASS native StartDiscovery')
        settings = SimpleNamespace(ad_path_base='/org/asha/test_ad',
            ad_iface='org.bluez.LEAdvertisement1', ad_type='peripheral',
            volume_id='00001850-0000-1000-8000-00805f9b34fb',
            ad_local_name='ASHA Test', ad_includes=['tx-power'])
        backend = SimpleNamespace(_proxy=proxy)
        registered = []
        t = threading.Thread(target=lambda: registered.append(start_advertising(settings, backend)))
        t.start()
        time.sleep(.15)
        start = time.monotonic()
        assert MAC in proxy.get_devices()
        assert time.monotonic()-start < .4
        assert t.is_alive(), 'registration must still be pending'
        t.join(3)
        assert not t.is_alive() and registered[0][0] is not None
        print('PASS real exported GetAll callback; enumeration while registration pending')
        outcome = {}
        def connect():
            try:
                outcome['value'] = proxy.connect_device(MAC)
            except Exception as exc:
                outcome['error'] = exc
        t = threading.Thread(target=connect)
        t.start()
        time.sleep(.15)
        start = time.monotonic()
        assert MAC in proxy.get_devices()
        assert time.monotonic()-start < .4
        assert t.is_alive(), 'connect must still be pending'
        t.join(3)
        assert not t.is_alive()
        if MODE in ('success', 'startup', 'power', 'agentfail'):
            assert outcome == {'value': True}, outcome
            assert proxy.is_connected(MAC)
        elif MODE == 'abort':
            assert outcome == {'value': False}, outcome
        else:
            assert isinstance(outcome.get('error'), TimeoutError), outcome
        print('PASS native Connect '+MODE+'; enumeration remains responsive')
        if MODE == 'startup':
            adapter_iface = dbus.Interface(real.adapter, 'org.bluez.Adapter1')
            adapter_iface.TestPower(False)
            time.sleep(.05)
            assert proxy.get_scan_devices() == {}
            assert proxy.connect_device(MAC) is False
            adapter_iface.TestPower(True)
            deadline = time.monotonic() + 2
            while MAC not in proxy.get_scan_devices():
                assert time.monotonic() < deadline, 'discovery did not recover'
                time.sleep(.02)
            print('PASS native power loss suppresses scan/Connect; discovery reacquired on ON')
        stop_advertising(*registered[0], backend)
        proxy.stop_scan()
        assert not props.Get('org.bluez.Adapter1', 'Discovering')
        print('PASS native unregister + StopDiscovery')
        lifecycle.disconnect()
        assert list(agent_manager.TestCounts()) == ([0,0] if MODE == 'agentfail' else [1,1])
        assert not props.Get('org.bluez.Adapter1', 'Powered')
        print('PASS owned-only UnregisterAgent and native Powered=false before proxy close')
        proxy.stop()
        assert not proxy._worker.is_alive()
        assert not proxy._glib_loop_thread.is_alive()
        print('PASS shutdown; NATIVE TEST PASS')
    finally:
        if proxy is not None:
            proxy.stop()
        fake.terminate()
        fake.wait(timeout=5)
        print(fake.stderr.read(), file=sys.stderr)
        daemon.terminate()
        daemon.wait(timeout=5)

