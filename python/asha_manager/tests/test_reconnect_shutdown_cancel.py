
#!/usr/bin/env python3
"""B1 regression: in-flight secondary reconnect futures are cancellable
at shutdown.

SecondaryReconnectionManager._reconnect_via_bluetoothctl (async path)
blocks its worker thread in future.result() for up to
RECONN.TOTAL_TIMEOUT + RECONN.ASYNC_TIMEOUT_BUFFER (default 30 + 5 s).
During shutdown the shared async event loop stops (ServiceContainer
stops services in reversed registration order, so "reconnect" stops
before "async_manager"), and a cross-thread future whose coroutine has
not finished can then never resolve: the worker waits out its whole
budget -- past the shutdown watchdog -- and the process dies in
os._exit(1) with a healthy-looking reconnect worker as the culprit.

The fix tracks each submitted future per mac and cancels them in
stop_all() (invoked by shutdown() and by the partial-restart path)
while the loop can still deliver the cancellation.  These tests pin the
contract with a REAL AsyncEventLoopManager and a cached_cmd stub that
hangs inside the coroutine: stop_all() must unblock the worker promptly
(no full-budget wait) and the tracking map must drain.
"""

import concurrent.futures
import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.bluetooth import reconnect as _reconnect_mod
from asha_manager.bluetooth.reconnect import SecondaryReconnectionManager
from asha_manager.config.settings import SecondaryReconnectSettings
from asha_manager.core.async_loop import AsyncEventLoopManager

MAC = "0A:0B:0C:0D:0E:1D"
NAME = "AudioStream Adapter"


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *args):
        self.records.append((level, msg % args if args else msg))

    # exc_info mirrors LazyLogger.debug/warning/error; accepted, not recorded.
    def debug(self, msg, *args, exc_info=False):
        self._rec("DEBUG", msg, *args)

    def warning(self, msg, *args, exc_info=False):
        self._rec("WARNING", msg, *args)

    def info(self, msg, *args):
        self._rec("INFO", msg, *args)

    def error(self, msg, *args, exc_info=False):
        self._rec("ERROR", msg, *args)

    def reconn(self, msg, *args):
        self._rec("RECONN", msg, *args)

    def gatt(self, msg, *args):
        self._rec("GATT", msg, *args)

    def find(self, needle):
        return [m for _, m in self.records if needle in m]


class _FakeEventBus:
    def __init__(self):
        self.events = []

    def publish(self, event):
        self.events.append(event)


def _settings(total_timeout=5.0, async_timeout_buffer=0.2):
    # use_dbus=False -> the bluetoothctl path; enable_async_loop=True ->
    # the async path under test.  total_timeout+buffer is the budget a
    # NON-cancelled worker would wait out: small enough that a broken
    # implementation fails the join(2.0) assertion below instead of
    # hanging the suite.
    return SecondaryReconnectSettings(
        mode="incremental",
        initial_delay=0.01,
        max_delay=1.0,
        max_attempts=3,
        backoff_multiplier=1.5,
        retry_attempts=2,
        apply_gatt_on_reconnect=False,
        partial_restart_clear_devices=True,
        partial_restart_clear_processed=True,
        volume_sec_value="0xff",
        volume_sec_id="2a01",  # valid 16-bit UUID (validated)
        pool_max_workers=1,
        enable_async_loop=True,
        use_dbus=False,
        bt_cmd=["bluetoothctl"],
        retry_delay=0.01,
        bt_connect_marker="Connection successful",
        bt_already_connected_marker="already connected",
        bt_verify_cmd="info",
        bt_connected_marker="Connected: yes",
        total_timeout=total_timeout,
        async_timeout_buffer=async_timeout_buffer,
    )


class TestStopAllCancelsInflightReconnectFuture(unittest.TestCase):
    def test_stop_all_unblocks_worker_blocked_in_result(self):
        logger = _Logger()
        loop_mgr = AsyncEventLoopManager(logger, join_timeout=2.0)
        loop_mgr.start()
        self.addCleanup(loop_mgr.stop)

        entered = threading.Event()
        release = threading.Event()

        def hanging_cached_cmd(cmd, ttl=None, timeout=None, cmd_settings=None):
            # Runs on the loop's default-executor thread inside
            # asyncio.to_thread: proves the coroutine was scheduled and
            # the reconnect worker is parked in future.result().
            entered.set()
            release.wait(timeout=5.0)
            return ""

        orig_cached_cmd = _reconnect_mod.cached_cmd
        _reconnect_mod.cached_cmd = hanging_cached_cmd
        self.addCleanup(setattr, _reconnect_mod, "cached_cmd",
                        orig_cached_cmd)
        # Cleanup order (LIFO): the hung to_thread thread must be
        # released BEFORE the loop is stopped/joined.
        self.addCleanup(release.set)

        mgr = SecondaryReconnectionManager(
            _settings(),
            logger,
            runtime=None,
            event_bus=_FakeEventBus(),
            backend=object(),  # use_dbus=False -> backend never consulted
            async_manager=loop_mgr,
        )
        # Production path: start() registers the per-mac stop event and
        # submits the worker to the reconnect executor -- the exact
        # bookkeeping stop_all() manipulates.
        self.addCleanup(mgr.shutdown)
        mgr.start(MAC, NAME)
        self.assertTrue(
            entered.wait(timeout=5.0),
            "the reconnect coroutine must have been scheduled on the loop")
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and not mgr._inflight_futs:
            time.sleep(0.01)
        self.assertTrue(
            mgr._inflight_futs,
            "the in-flight cross-thread future must be tracked while the "
            "worker waits in future.result()")

        # stop_all() is exactly what shutdown() and the partial-restart
        # path call.  The worker is blocked in future.result(); without
        # the fix it waits out total_timeout + async_timeout_buffer
        # (5.2 s here) even though the work was ordered to stop.  With
        # the fix it returns promptly.
        t0 = time.monotonic()
        mgr.stop_all()
        deadline = t0 + 2.0
        while time.monotonic() < deadline and not logger.find("Giving up"):
            time.sleep(0.02)
        elapsed = time.monotonic() - t0

        self.assertTrue(
            logger.find("Giving up"),
            "the reconnect worker must exit its attempt loop after "
            "stop_all() (still running after 2 s; the un-cancelled "
            "budget is %.1f s)" % (5.0 + 0.2))
        self.assertLess(
            elapsed, 2.0,
            "stop_all() must not wait for the reconnect budget itself")
        self.assertTrue(
            any("cancelled" in m.lower() for m in logger.find(MAC)),
            "the unblocked worker must log the cancellation, got: %r"
            % (logger.records,))
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and mgr._inflight_futs:
            time.sleep(0.02)
        self.assertEqual(
            mgr._inflight_futs, {},
            "the tracking map must drain once the worker unwinds")

    def test_cancelled_future_surfaces_as_clean_false(self):
        """A future cancelled before the result wait (the stop_all race)
        must surface as a clean False via the cancellation handler, not
        as an exception out of _reconnect_via_bluetoothctl."""

        class _CancelOnSubmitManager:
            def run_coroutine_threadsafe(self, coro):
                coro.close()  # never scheduled; do not leak it
                fut = concurrent.futures.Future()
                fut.cancel()
                return fut

        logger = _Logger()
        mgr = SecondaryReconnectionManager(
            _settings(total_timeout=1.0, async_timeout_buffer=0.1),
            logger, runtime=None, event_bus=_FakeEventBus(),
            backend=object(), async_manager=_CancelOnSubmitManager(),
        )

        self.assertFalse(
            mgr._reconnect_via_bluetoothctl(MAC, retries=1),
            "a cancelled submission must be reported as a failed attempt")
        self.assertTrue(
            any("cancelled" in m.lower() for m in logger.find(MAC)))
        self.assertEqual(
            mgr._inflight_futs, {},
            "the finally bookkeeping must drain the tracking map even on "
            "the cancellation path")


if __name__ == "__main__":
    unittest.main()
