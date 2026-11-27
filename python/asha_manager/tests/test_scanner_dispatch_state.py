"""Regression tests for the scanner connection-dispatch state gate.

Live DEBUG output showed an already-connected primary being re-entered
into the connection path every ~2 s, only to be rejected with
"deduplicated: already in scanner processed set".  The processed set is
dispatch bookkeeping, not the owner of connection state, and a
successfully-connected mac stays in it forever -- so the dedup branch
fired on every enumeration pass.

The fix gates dispatch on the shared ConnectTracer state machine
(verified against the live session via an is_connected callable):
CONNECTED -> skip with an explicit "already connected" reason,
QUEUED/CONNECTING -> skip as "attempt in flight", stale CONNECTED
(disconnect/restart) and FAILED -> eligible for reconnect/retry.
"""

import concurrent.futures
import threading
import time
import types
import unittest

from asha_manager.bluetooth.connect_trace import (
    CONNECTED, CONNECTING, FAILED, QUEUED, ConnectTracer,
)
from asha_manager.bluetooth.connector import BluetoothConnector
from asha_manager.bluetooth.manager import BluetoothManager
from asha_manager.bluetooth.scanner import BluetoothScanner

MAC = "0A:0B:0C:0D:0E:10"
NAME = "My Hearing Device"
OTHER_MAC = "0A:0B:0C:0D:0E:1D"


class _Logger:
    def __init__(self):
        self.records = []

    def debug(self, msg, *args):
        self.records.append(("DEBUG", msg % args if args else msg))

    def warning(self, msg, *args):
        self.records.append(("WARNING", msg % args if args else msg))

    def info(self, msg, *args):
        self.records.append(("INFO", msg % args if args else msg))

    def error(self, msg, *args):
        self.records.append(("ERROR", msg % args if args else msg))

    def find(self, needle):
        return [m for _, m in self.records if needle in m]


class _FakePool:
    def __init__(self):
        self.submitted = []

    def submit(self, fn, *args):
        self.submitted.append((fn, args))


def _make_scanner(tracer, is_connected, logger=None):
    from asha_manager.config.settings import DfuFilterSettings
    s = BluetoothScanner.__new__(BluetoothScanner)
    s._dfu_profile = DfuFilterSettings()
    s._primary_devices = [NAME]
    s._secondary_devices = ["AudioStream Adapter"]
    # Share one logger between scanner and tracer so assertions see both
    # the scanner's own DEBUG lines and the [DISPATCH-TRACE] REJECTED
    # lines the tracer emits.
    s.logger = logger if logger is not None else _Logger()
    s.tracer = tracer
    s._is_connected = is_connected
    s._processed = {}
    s._processed_lock = threading.Lock()
    s._processed_ttl = 0
    s._max_processed_size = 1000
    s._connect_pool = _FakePool()
    return s


class TestConnectedDeviceNotRedispatched(unittest.TestCase):
    """Requirement 1/2: CONNECTED (and CONNECTING) devices are not
    dispatched again when rediscovered -- and the reason reported is
    the actual state, not 'deduplicated'."""

    def test_connected_device_skipped_with_real_reason(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, CONNECTED)
        s = _make_scanner(tracer, is_connected=lambda m: True, logger=logger)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(s._connect_pool.submitted, [])
        self.assertTrue(logger.find("already CONNECTED, connection dispatch skipped"))
        self.assertTrue(logger.find("REJECTED") and any(
            "reason=already connected" in m for m in logger.find("REJECTED")))
        # The old misleading reason must NOT appear for a connected device.
        self.assertFalse(logger.find("deduplicated: already in scanner processed set"))

    def test_connecting_device_skipped(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, CONNECTING)
        s = _make_scanner(tracer, is_connected=lambda m: False)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(s._connect_pool.submitted, [])
        self.assertTrue(any(
            "reason=already connecting (attempt in flight)" in m
            for m in logger.find("REJECTED")))

    def test_other_devices_still_dispatched_while_primary_connected(self):
        """Requirement 6: discovery continues; only the connected mac is
        gated."""
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, CONNECTED)
        connected = {MAC}
        s = _make_scanner(tracer, is_connected=lambda m: m in connected)

        s._maybe_dispatch(OTHER_MAC, NAME)

        self.assertEqual(len(s._connect_pool.submitted), 1)


class TestRetryAndReconnectEligibility(unittest.TestCase):
    """Requirements 3/4: FAILED devices retry; a CONNECTED state without
    a live session (disconnect detected / partial restart) reconnects.
    Neither is permanently 'processed'."""

    def test_failed_device_is_dispatched_again(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, FAILED)
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(len(s._connect_pool.submitted), 1)
        self.assertTrue(logger.find("retry eligible"))

    def test_stale_connected_state_reconnects(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, CONNECTED)
        # Device manager no longer reports a live session.
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(len(s._connect_pool.submitted), 1)
        self.assertTrue(logger.find("reconnect eligible"))
        # match() reset the state machine for the new attempt.
        self.assertEqual(tracer.get_state(MAC), QUEUED)

    def test_no_is_connected_callable_preserves_processed_dedup(self):
        """Minimal wiring (tests) without the callable keeps the
        historical processed-set behavior -- no new gate applies."""
        logger = _Logger()
        tracer = ConnectTracer(logger)
        s = _make_scanner(tracer, is_connected=None)
        s._processed[MAC] = 1.0

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(s._connect_pool.submitted, [])
        self.assertTrue(logger.find("deduplicated: already in scanner processed set"))


class TestFilterReasons(unittest.TestCase):
    """The DEBUG trace must say WHY a device was not dispatched."""

    def _connector(self, mode_override=None):
        import re
        from asha_manager.config.settings import DfuFilterSettings
        c = BluetoothConnector.__new__(BluetoothConnector)
        c._dfu_profile = DfuFilterSettings()
        c._blacklist = []
        c._re_mac = re.compile(r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$")
        # _mode_override is a read-only property backed by
        # self._context.mode_override -- stub the backing object.
        c._context = types.SimpleNamespace(mode_override=mode_override)
        return c

    def test_primary_only_reason(self):
        c = self._connector(mode_override="primary_only")
        self.assertEqual(
            c._reject_reason(OTHER_MAC, "AudioStream Adapter", "secondary"),
            "filtered by PRIMARY_ONLY mode")
        self.assertIsNone(c._reject_reason(MAC, NAME, "primary"))

    def test_blacklist_reason(self):
        c = self._connector()
        c._blacklist = ["spam"]
        self.assertEqual(
            c._reject_reason(OTHER_MAC, "spam speaker", "primary"),
            "filtered by blacklist")

    def test_should_connect_device_unchanged_boolean_contract(self):
        c = self._connector(mode_override="primary_only")
        self.assertTrue(c._should_connect_device(MAC, NAME, "primary"))
        self.assertFalse(
            c._should_connect_device(OTHER_MAC, "AudioStream Adapter", "secondary"))


class TestAshaStartedStartsMonitorReader(unittest.TestCase):
    """The asha-reader thread must start when ASHA comes up; previously
    AshaStarted had no subscriber, so no reader ever ran after a normal
    connect-driven ASHA startup (no [SINK-OUTPUT] output, no stats feed,
    watchdog never armed)."""

    def test_register_events_subscribes_asha_started(self):
        mgr = BluetoothManager.__new__(BluetoothManager)
        subscribed = {}

        class _Bus:
            def subscribe(self, topic, cb):
                subscribed.setdefault(topic, []).append(cb)

        starts = []
        rearm_calls = []
        mgr.event_bus = _Bus()
        # The monitor also exposes rearm_on_device_disconnected,
        # subscribed alongside AshaStarted/DeviceDisconnected in
        # register_events -- the stub carries it so the wiring runs.
        mgr.asha_monitor = types.SimpleNamespace(
            restart=lambda: None, start=lambda: starts.append(True),
            rearm_on_device_disconnected=lambda e: rearm_calls.append(e))

        BluetoothManager.register_events(mgr)

        self.assertIn("AshaStarted", subscribed)
        for cb in subscribed["AshaStarted"]:
            cb(None)
        self.assertEqual(starts, [True])


class TestReleaseProcessedPublic(unittest.TestCase):
    """The public release_processed() lets the ASHA monitor's
    critical/timeout teardown re-open the dispatch gate for torn-down
    macs.  Without it, a processed entry (APP.PROCESSED_TTL=0, success
    never releases) rejects every future rediscovery of the torn-down
    device -- "deduplicated: already in scanner processed set" -- so it
    can never reconnect and ASHA can never be started again (the silent
    dead end visible at the tail of the 02:18 real-hardware log)."""

    def test_release_processed_removes_only_target_mac(self):
        s = _make_scanner(ConnectTracer(_Logger()), lambda m: False)
        now = time.monotonic()
        s._processed[MAC] = now
        s._processed[OTHER_MAC] = now

        s.release_processed(MAC)

        self.assertNotIn(MAC, s._processed)
        self.assertIn(OTHER_MAC, s._processed,
                      "only the requested mac may be released")

    def test_release_processed_tolerates_unknown_mac(self):
        s = _make_scanner(ConnectTracer(_Logger()), lambda m: False)
        s.release_processed(MAC)  # must not raise
        self.assertEqual(s._processed, {})


class _FutPool:
    """Connect pool stand-in whose submit() returns a controllable
    concurrent.futures.Future (the production pool does; the plain
    _FakePool above returns None, which the scanner must tolerate)."""

    def __init__(self):
        self.futs = []

    def submit(self, fn, *args):
        fut = concurrent.futures.Future()
        self.futs.append((fn, args, fut))
        return fut


class TestDispatchFutureCleanup(unittest.TestCase):
    """B2: _dispatch_futs must not grow without bound.

    The map only exists so cancel_pending_except() can cancel queued
    dispatches at PRIMARY_ONLY selection time; its entries used to be
    removed only there.  Every MAC ever dispatched kept its completed
    future forever -- with rotating RPAs, unbounded growth.  Cleanup now
    happens (a) worker-side, when the dispatch future is done, and
    (b) dispatch-side, sweeping completed entries before recording a
    new one.
    """

    def _scanner_with_fut_pool(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)
        s._dispatch_futs = {}
        s._dispatch_futs_lock = threading.Lock()
        s._connect_pool = _FutPool()
        return s

    @staticmethod
    def _mac(r, i):
        return "5C:%02X:%02X:00:00:0A" % (r, i)

    def test_completed_entries_swept_on_next_dispatch(self):
        s = self._scanner_with_fut_pool()
        macs = [self._mac(0, i) for i in range(8)]

        for m in macs:
            s._maybe_dispatch(m, NAME)
        self.assertEqual(len(s._connect_pool.futs), 8)
        self.assertEqual(len(s._dispatch_futs), 8)

        for _fn, _args, fut in s._connect_pool.futs:
            fut.set_result(True)

        # The next dispatch sweeps the eight completed entries.
        tail = self._mac(0, 99)
        s._maybe_dispatch(tail, NAME)
        self.assertEqual(list(s._dispatch_futs), [tail])

    def test_worker_cleanup_drops_done_entry_keeps_pending(self):
        s = self._scanner_with_fut_pool()
        s._device_callback = lambda mac, name: False

        done = concurrent.futures.Future()
        done.set_result(True)
        s._dispatch_futs[MAC] = done
        s._on_device_found(MAC, NAME)
        self.assertNotIn(
            MAC, s._dispatch_futs,
            "a completed dispatch future must be dropped when its worker finishes")

        # A pending entry means a NEWER dispatch for the same mac was
        # recorded while the old worker was finishing: the old worker's
        # cleanup must keep it.
        pending = concurrent.futures.Future()
        s._dispatch_futs[MAC] = pending
        s._on_device_found(MAC, NAME)
        self.assertIs(
            s._dispatch_futs.get(MAC), pending,
            "cleanup must not drop a newer, still-pending dispatch future")

    def test_dispatch_future_map_stays_bounded_across_rounds(self):
        s = self._scanner_with_fut_pool()
        s._device_callback = lambda mac, name: False

        peak = 0
        for r in range(25):
            for i in range(4):
                s._maybe_dispatch(self._mac(r, i), NAME)
            peak = max(peak, len(s._dispatch_futs))
            # The pool completes and runs the workers; worker-side
            # cleanup removes each entry as its dispatch finishes.
            for _fn, _args, fut in s._connect_pool.futs:
                if not fut.done():
                    fut.set_result(True)
            for fn, args, _fut in s._connect_pool.futs:
                fn(*args)
            s._connect_pool.futs.clear()
            self.assertEqual(
                len(s._dispatch_futs), 0,
                "round %d left completed dispatch entries behind" % r)

        self.assertLessEqual(
            peak, 4,
            "the map must stay bounded by the in-flight dispatches "
            "(peak was %d for 100 dispatched MACs)" % peak)


if __name__ == "__main__":
    unittest.main()


class TestRepeatedPassesLogOnce(unittest.TestCase):
    """The enumeration poll re-evaluates every known device each pass; an
    unchanged outcome must be reported once, not on every poll."""

    def test_connected_device_reported_once_across_passes(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, CONNECTED)
        s = _make_scanner(tracer, is_connected=lambda m: True, logger=logger)
        for _ in range(5):
            s._maybe_dispatch(MAC, NAME)
        self.assertEqual(len(logger.find("already CONNECTED")), 1)
        self.assertEqual(len(logger.find("REJECTED")), 1)
        self.assertEqual(s._connect_pool.submitted, [])

    def test_unmatched_unnamed_device_reported_once(self):
        logger = _Logger()
        s = _make_scanner(ConnectTracer(logger), is_connected=lambda m: False, logger=logger)
        for _ in range(4):
            s._maybe_dispatch(OTHER_MAC, "")
        self.assertEqual(len(logger.find("no match")), 1)

    def test_name_change_is_reported_again(self):
        logger = _Logger()
        s = _make_scanner(ConnectTracer(logger), is_connected=lambda m: False, logger=logger)
        s._maybe_dispatch(OTHER_MAC, "")
        s._maybe_dispatch(OTHER_MAC, "Some Speaker")
        self.assertEqual(len(logger.find("no match")), 2)

    def test_disconnect_then_reconnect_reports_again(self):
        logger = _Logger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, CONNECTED)
        live = {"up": True}
        s = _make_scanner(tracer, is_connected=lambda m: live["up"], logger=logger)
        s._maybe_dispatch(MAC, NAME)
        s._maybe_dispatch(MAC, NAME)
        live["up"] = False          # link dropped: reconnect-eligible dispatch
        s._maybe_dispatch(MAC, NAME)
        self.assertEqual(len(s._connect_pool.submitted), 1)
        tracer.set_state(MAC, CONNECTED)
        live["up"] = True
        s._maybe_dispatch(MAC, NAME)
        self.assertEqual(len(logger.find("already CONNECTED")), 2)

    def test_dbus_string_is_logged_as_plain_text(self):
        dbus = __import__("pytest").importorskip("dbus")
        logger = _Logger()
        s = _make_scanner(ConnectTracer(logger), is_connected=lambda m: False, logger=logger)
        s._maybe_dispatch(dbus.String(OTHER_MAC), dbus.String("Some Speaker", variant_level=1))
        text = " ".join(logger.find("no match"))
        self.assertNotIn("dbus.String", text)


class TestCapacityGate(unittest.TestCase):
    """With every device slot occupied the enumeration poll stops looking; the
    moment a slot frees it resumes.  Only application-managed devices count."""

    def _worker_scanner(self, full):
        logger = _Logger()
        s = _make_scanner(ConnectTracer(logger), is_connected=lambda m: False, logger=logger)
        s._automatic_discovery_enabled = True
        s._scan_stop = threading.Event()
        s._poll_interval = 0.005
        s.settings = types.SimpleNamespace(priority_primary=False)
        s.calls = 0
        def scan_devices():
            s.calls += 1
            return {OTHER_MAC: NAME}
        s.backend = types.SimpleNamespace(scan_devices=scan_devices)
        state = {"full": full}
        s.set_capacity_check(lambda: state["full"])
        return s, state, logger

    def _run(self, s, seconds):
        t = threading.Thread(target=s._enumerate_worker, daemon=True)
        t.start()
        time.sleep(seconds)
        return t

    def test_full_scanner_does_not_enumerate_or_dispatch(self):
        s, state, logger = self._worker_scanner(full=True)
        t = self._run(s, 0.1)
        s._scan_stop.set(); t.join(1)
        self.assertEqual(s.calls, 0)
        self.assertEqual(s._connect_pool.submitted, [])
        self.assertEqual(len(logger.find("enumeration paused")), 1)

    def test_scanner_resumes_when_a_slot_frees(self):
        s, state, logger = self._worker_scanner(full=True)
        t = self._run(s, 0.05)
        self.assertEqual(s.calls, 0)
        state["full"] = False
        time.sleep(0.1)
        s._scan_stop.set(); t.join(1)
        self.assertGreater(s.calls, 0)
        self.assertEqual(len(logger.find("enumeration resumed")), 1)

    def test_trigger_two_is_gated_too(self):
        s, state, logger = self._worker_scanner(full=True)
        s._maybe_dispatch(OTHER_MAC, NAME)
        self.assertEqual(s._connect_pool.submitted, [])
        self.assertEqual(logger.records, [])

    def test_unreadable_capacity_never_stops_discovery(self):
        s, state, logger = self._worker_scanner(full=False)
        def boom():
            raise RuntimeError("table unavailable")
        s.set_capacity_check(boom)
        self.assertFalse(s._slots_full())

    def test_vanished_addresses_are_pruned_from_outcome_memory(self):
        logger = _Logger()
        s = _make_scanner(ConnectTracer(logger), is_connected=lambda m: False, logger=logger)
        s._maybe_dispatch(OTHER_MAC, "")
        s._maybe_dispatch("0A:0B:0C:0D:0E:20", "")
        s._prune_outcomes({OTHER_MAC})
        self.assertEqual(set(s._last_outcome), {OTHER_MAC})
