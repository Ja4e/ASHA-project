"""Regressions for the 25-second RegisterAdvertisement/Connect queue stalls."""
import threading
from types import SimpleNamespace
from unittest.mock import Mock

from test_dbus_proxy_architecture import _GLibTestBase
from asha_manager.bluetooth.scanner import BluetoothScanner


class TestDeferredOperations(_GLibTestBase):
    def exercise(self, operation):
        started = threading.Event()
        callbacks = []
        results = []
        def begin(*args, done):
            callbacks.append(done)
            started.set()
        real = SimpleNamespace(get_devices=lambda: {'AA': 'device'}, close=lambda: None)
        setattr(real, 'begin_' + operation, begin)
        proxy = self._make_proxy_with_real_iface(real)
        def invoke():
            try:
                results.append(proxy._call(operation, 'argument'))
            except Exception as exc:
                results.append(exc)
        thread = threading.Thread(target=invoke)
        thread.start()
        try:
            self.assertTrue(started.wait(1))
            self.assertEqual(proxy._call('get_devices', timeout=.3), {'AA': 'device'})
            self.assertTrue(thread.is_alive())
            callbacks[0](True, None)
            thread.join(1)
            self.assertEqual(results, [True])
        finally:
            proxy.stop()
            thread.join(1)

    def test_connect_does_not_block_enumeration(self):
        self.exercise('connect_device')

    def test_registration_does_not_block_enumeration(self):
        self.exercise('register_advertisement')

    def test_unregister_does_not_block_enumeration(self):
        self.exercise('unregister_advertisement')

    def test_shutdown_releases_pending_async_caller(self):
        started = threading.Event()
        callbacks = []
        def begin(mac, done):
            callbacks.append(done)
            started.set()
        real = SimpleNamespace(begin_connect_device=begin, close=lambda: None)
        proxy = self._make_proxy_with_real_iface(real)
        errors = []
        def invoke():
            try:
                proxy.connect_device('AA')
            except Exception as exc:
                errors.append(exc)
        t = threading.Thread(target=invoke)
        t.start()
        self.assertTrue(started.wait(1))
        proxy.stop()
        t.join(1)
        self.assertFalse(t.is_alive())
        self.assertIsInstance(errors[0], RuntimeError)
        callbacks[0](True, None)  # late reply is discarded, not resurrected
        self.assertEqual(proxy._result_queues, {})

    def test_expired_queued_work_is_not_executed(self):
        entered, release = threading.Event(), threading.Event()
        late = Mock()
        def block():
            entered.set()
            release.wait(2)
        real = SimpleNamespace(block=block, late=late, close=lambda: None)
        proxy = self._make_proxy_with_real_iface(real)
        first = threading.Thread(target=lambda: proxy._call('block'))
        first.start()
        try:
            self.assertTrue(entered.wait(1))
            with self.assertRaises(TimeoutError):
                proxy._call('late', timeout=.03)
            release.set()
            first.join(1)
            # FIFO barrier establishes that the expired entry was examined.
            real.barrier = lambda: True
            self.assertTrue(proxy._call('barrier'))
            late.assert_not_called()
        finally:
            release.set()
            proxy.stop()
            first.join(1)


class TestDiscoveryLifecycle(_GLibTestBase):
    def test_scanner_starts_discovery_before_enumeration_and_stops_it(self):
        scanner = BluetoothScanner.__new__(BluetoothScanner)
        from asha_manager.config.settings import ThreadSettings
        scanner._thread_settings = ThreadSettings()
        order = []
        scanner._use_dbus = True
        scanner.backend = SimpleNamespace(_proxy=SimpleNamespace(
            start_scan=lambda: order.append('start-discovery'),
            stop_scan=lambda: order.append('stop-discovery')))
        scanner._scan_stop = threading.Event()
        # This fixture deliberately bypasses __init__; supply its lifecycle state.
        scanner._lifecycle_lock = threading.Lock()
        scanner._stop_in_progress = False
        scanner._permanent_stop = False
        scanner._pool_shutdown = False
        scanner._scan_thread = None
        scanner._enumerate_thread = None
        scanner._join_timeout = 1
        scanner._connect_pool = Mock()
        scanner.logger = Mock()
        scanner._enumerate_worker = lambda: order.append('enumerate')
        scanner.start()
        scanner.stop()
        self.assertEqual(order, ['start-discovery', 'enumerate', 'stop-discovery'])
        scanner._connect_pool.shutdown.assert_called_once()

