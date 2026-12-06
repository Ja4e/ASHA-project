"""Run real dbus-python/GLib against a private daemon and simulated BlueZ.
Dependencies: dbus-python, PyGObject, dbus-next, dbus-daemon.
Usage: python asha_manager/tests/integration/run_native_pairing.py [success|abort|hang]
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
        return {'DBUS.CALL_TIMEOUT': 2.0, 'DBUS.CONNECT_TIMEOUT': 1.2}.get(key, default)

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
        real = proxy.wait_for_interface()
        assert real is not None
        import dbus
        if MODE == 'power':
            from asha_manager.bluetooth.startup import enable_bluetooth
            from unittest.mock import patch
            # Real temporary SystemBus/GetAll/Set: only OS helpers are mocked.
            with patch('asha_manager.bluetooth.startup.ensure_bluetooth_service'), \
                 patch('asha_manager.bluetooth.startup.rfkill_state', return_value=[]):
                enable_bluetooth(Config())
            print('PASS native private preflight Set variant; off -> off-enabling -> on')
        if MODE == 'startup':
            from asha_manager.bluetooth.startup import wait_until_ready
            prop = dbus.Interface(real.adapter, 'org.freedesktop.DBus.Properties')
            states = []
            def unexpected_set(budget):
                raise AssertionError('off-enabling must not cause another Set')
            wait_until_ready(lambda budget: prop.GetAll('org.bluez.Adapter1', timeout=budget),
                             unexpected_set, timeout=3, report=states.append)
            assert any('off-enabling' in x for x in states), states
            assert any('READY' in x for x in states), states
            print('PASS native delayed off-enabling -> on preflight')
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
        from asha_manager.bluetooth.manual_pairing import ManualPairingWorkflow
        workflow = ManualPairingWorkflow(proxy, logging.getLogger('pair-test'))
        pair_result = []
        start_pair = time.monotonic()
        pt = threading.Thread(target=lambda: pair_result.append(workflow.run(MAC, lambda: False)))
        pt.start()
        time.sleep(.15)
        read_start = time.monotonic()
        assert MAC in proxy.get_devices()
        assert time.monotonic() - read_start < .4
        pt.join(8)
        assert pair_result == [False], pair_result
        assert time.monotonic() - start_pair < 3.0
        # Explicit test call, NOT a workflow retry; fake Pair now succeeds.
        assert proxy.manual_pair_device(MAC) == 'success'
        # A fresh workflow must preserve the existing bond and use Connect.  In 'abort' mode the
        # simulator aborts that Connect locally, which DBUS.MANUAL_PAIR_ABORT_ERROR/_DETAIL classify as retryable.
        expected = 'retryable' if MODE == 'abort' else 'success'
        assert proxy.manual_pair_device(MAC) == expected
        print('PASS native single Pair failure without retry; explicit separate Pair success; bonded Connect')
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
        if MODE in ('success', 'startup', 'power'):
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
        proxy.stop()
        assert not proxy._worker.is_alive()
        assert not proxy._glib_loop_thread.is_alive()
        print('PASS shutdown; NATIVE TEST PASS')
    finally:
        if proxy is not None:
            proxy.stop()
        fake.terminate()
        fake.wait(timeout=5)
        daemon.terminate()
        daemon.wait(timeout=5)

