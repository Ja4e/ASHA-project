"""CC: a refused scanner start during controller-recovery resume is logged.

If the pause-time ``scanner.stop(permanent=False)`` join timed out, the
producer thread is still alive and the next ``scanner.start()`` refuses
(returns False, no exception).  ``resume_controller_discovery`` starts
advertising first and the scanner second.  Reproduction for item 57: the
refusal is already reported by the scanner itself at WARNING ("Scanner
start refused: previous producer worker is still alive"), so no code
change was made; this test pins that behaviour and the order.

Real BluetoothManager.resume_controller_discovery, real
BluetoothScanner.start refusal branch.
"""
import threading
from unittest.mock import Mock

from asha_manager.bluetooth.manager import BluetoothManager
from asha_manager.bluetooth.scanner import BluetoothScanner


def _scanner_with_live_producer(order):
    s = BluetoothScanner.__new__(BluetoothScanner)
    s.logger = Mock()
    s.logger.warning.side_effect = lambda msg, *a: order.append(('scanner-warning', msg))
    s._automatic_discovery_enabled = True
    s._lifecycle_lock = threading.Lock()
    s._permanent_stop = False
    s._stop_in_progress = False
    release = threading.Event()
    producer = threading.Thread(target=release.wait, daemon=True)
    producer.start()  # the producer whose pause-time join timed out
    s._scan_thread = producer
    s._enumerate_thread = None
    s._scan_stop = threading.Event()
    s._scan_stop.set()
    return s, release


def test_resume_with_refused_scanner_start_is_logged_after_advertising():
    order = []
    scanner, release = _scanner_with_live_producer(order)
    mgr = BluetoothManager.__new__(BluetoothManager)
    mgr._disable_advert = False
    mgr.start_advertising = lambda: order.append(('advertising',))
    mgr.scanner = scanner
    try:
        mgr.resume_controller_discovery()
    finally:
        release.set()
    assert order == [
        ('advertising',),
        ('scanner-warning', "Scanner start refused: previous producer worker is still alive"),
    ]
    assert scanner._scan_stop.is_set(), "a refused start must not re-arm the producer"

