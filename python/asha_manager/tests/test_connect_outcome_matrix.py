
#!/usr/bin/env python3
"""B4 Phase 1 characterization tests: the four `bluetoothctl connect`
attempt paths, pinned AS THEY ARE TODAY.

These tests exist so the B4 deduplication refactor (extracting one pure
outcome classifier shared by all four paths) can be shown to change
routing nowhere.  They deliberately pin CURRENT semantics -- including
the known quirks called out in the B4 audit:

  * reconnect has NO `Device not available` terminal handling: such an
    output burns every retry (connector terminates on the first);
  * reconnect has NO [CHG] Connected:yes handling and NO tri-state
    (missing Device1) verification -- its verify is text-marker-only;
  * WS3 intentionally corrects cancellation cleanup: shutdown/obsolete
    aborts and cancelled futures do NOT remove the device object;
    ordinary failed attempts retain configured failure cleanup;
  * the connector sync loop bounds each retry by the FULL
    connect_attempt_timeout (the async path divides the budget) --
    only the routing is pinned here, not the budgets.

If any assertion here fails after the refactor, the refactor changed
behavior and must be corrected -- these tests must NOT be relaxed to
make a refactor pass.  Changing the pinned semantics themselves (e.g.
giving reconnect not-available handling) is a separate, explicit
behavioral decision with its own tests.
"""

import os
import sys
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.bluetooth import connector as connector_mod
from asha_manager.bluetooth import reconnect as reconnect_mod
from asha_manager.bluetooth.reconnect import SecondaryReconnectionManager
from asha_manager.config.settings import SecondaryReconnectSettings
from asha_manager.core.async_loop import AsyncEventLoopManager
from asha_manager.core.events import DeviceConnected, DeviceReconnected
from test_connect_dedup_and_trace import (  # shared fakes (see that file)
    _REAL_DBUS_READER,
    IN_PROGRESS_OUTPUT, MAC, NAME, OTHER_FAILURE_OUTPUT, SUCCESS_OUTPUT,
    _ScriptedBackend, _make_connector,
)
from test_reconnect_shutdown_cancel import _Logger as _ReconnLogger

IN_PROGRESS_MARKER = "org.bluez.Error.InProgress"
CONNECT_MARKER = "Connection successful"
ALREADY_CONNECTED_MARKER = "already connected"
CONNECTED_MARKER = "Connected: yes"

# bluetoothctl output when the addressed device has no org.bluez.Device1
# object (the connector's DEVICE_NOT_AVAILABLE_MARKER matches "not
# available" anywhere in the output).
NOT_AVAILABLE_OUTPUT = "Device %s not available" % MAC

# Success-ELIGIBLE event line the connector watches for (exactly the
# string _saw_connected_event matches); carries none of the text markers.
CONNECTED_EVENT_OUTPUT = (
    "Attempting to connect to %s\n[CHG] Device %s Connected: yes" % (MAC, MAC))


class _EventRecorder:
    def __init__(self):
        self.events = []

    def publish(self, event):
        self.events.append(event)


class _SessionBackend:
    """Recording stand-in for the connector's `backend` attribute
    (remove/disconnect calls), for remove_on_timeout characterization."""

    def __init__(self):
        self.removed = []
        self.disconnected = []

    def remove(self, mac):
        self.removed.append(mac)

    def disconnect(self, mac):
        self.disconnected.append(mac)


class _DBusBackend:
    """Recording backend for the two D-Bus retry variants."""

    def __init__(self, connect_result=False, is_connected_result=False):
        self.connect_result = connect_result
        self.is_connected_result = is_connected_result
        self.connect_calls = 0
        self.is_connected_calls = 0

    def connect(self, mac):
        self.connect_calls += 1
        return self.connect_result

    def is_connected(self, mac):
        self.is_connected_calls += 1
        return self.is_connected_result


class _WorkerDeviceManager:
    """Device-manager stand-in for SecondaryReconnectionManager._worker."""

    def __init__(self, reserve_result=True):
        self.reserve_result = reserve_result
        self.reserved = []
        self.released = []
        self.added = []
        self.vol_set = []

    def reserve_slot(self, mac, dtype):
        self.reserved.append((mac, dtype))
        return self.reserve_result

    def release_slot(self, mac):
        self.released.append(mac)

    def is_connected(self, mac):
        return mac in self.added

    def add(self, mac, name, dtype, default_vol, reserved=False):
        self.added.append(mac)

    def set_vol(self, mac, vol):
        self.vol_set.append((mac, vol))

    def get_vol(self, mac, default):
        return default


class _GattBackend:
    def __init__(self, write_result=True, raise_error=False):
        self.write_result = write_result
        self.raise_error = raise_error
        self.calls = []

    def write_characteristic(self, mac, char_id, vol):
        self.calls.append((mac, char_id, vol))
        if self.raise_error:
            raise RuntimeError("gatt link down")
        return self.write_result


def _reconn_settings(**over):
    base = dict(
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
        pool_max_workers=2,
        enable_async_loop=False,
        use_dbus=False,
        bt_cmd=["bluetoothctl"],
        retry_delay=0.01,
        bt_connect_marker=CONNECT_MARKER,
        bt_already_connected_marker=ALREADY_CONNECTED_MARKER,
        bt_verify_cmd="info",
        bt_connected_marker=CONNECTED_MARKER,
        total_timeout=0.5,
        async_timeout_buffer=0.1,
    )
    base.update(over)
    return SecondaryReconnectSettings(**base)


def _make_reconn(settings=None, *, backend=None, event_bus=None,
                 device_manager=None, loop_mgr=None, logger=None):
    logger = logger if logger is not None else _ReconnLogger()
    mgr = SecondaryReconnectionManager(
        settings if settings is not None else _reconn_settings(),
        logger,
        runtime=None,
        event_bus=event_bus if event_bus is not None else _EventRecorder(),
        backend=backend if backend is not None else object(),
        async_manager=loop_mgr,
    )
    if device_manager is not None:
        mgr.set_device_manager(device_manager)
    return mgr, logger


class _PatchedCmdsMixin:
    """Restore the real module-level cached_cmd / dbus reader after each
    test (same pattern as test_connect_dedup_and_trace.setUp)."""

    def patch_connector(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool",
            _REAL_DBUS_READER)

    def patch_reconnect(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, reconnect_mod, "cached_cmd", real_cached_cmd)


class TestClassifyTraceNoteContract(unittest.TestCase):
    """Pin the _classify PROCESS_RETURN note vocabulary exactly: the B4
    refactor makes _classify delegate to the shared pure classifier, and
    every one of these notes must be byte-identical afterwards."""

    def test_note_vocabulary_per_single_marker_output(self):
        classify = connector_mod._classify
        self.assertEqual(
            classify(None, IN_PROGRESS_MARKER, CONNECT_MARKER,
                     ALREADY_CONNECTED_MARKER, MAC),
            "client-side-timeout")
        self.assertEqual(
            classify(IN_PROGRESS_OUTPUT, IN_PROGRESS_MARKER, CONNECT_MARKER,
                     ALREADY_CONNECTED_MARKER, MAC),
            "in-progress")
        self.assertEqual(
            classify(SUCCESS_OUTPUT, IN_PROGRESS_MARKER, CONNECT_MARKER,
                     ALREADY_CONNECTED_MARKER, MAC),
            "success-marker")
        self.assertEqual(
            classify(CONNECTED_EVENT_OUTPUT, IN_PROGRESS_MARKER,
                     CONNECT_MARKER, ALREADY_CONNECTED_MARKER, MAC),
            "connected-event")
        self.assertEqual(
            classify(OTHER_FAILURE_OUTPUT, IN_PROGRESS_MARKER, CONNECT_MARKER,
                     ALREADY_CONNECTED_MARKER, MAC),
            "other-failure")
        self.assertEqual(
            classify("", IN_PROGRESS_MARKER, CONNECT_MARKER,
                     ALREADY_CONNECTED_MARKER, MAC),
            "other-failure")

    def test_not_available_output_is_still_noted_other_failure(self):
        # The trace-note vocabulary has never had a not-available category
        # (only the attempt routing detects it).  Delegation must keep it
        # that way.
        self.assertEqual(
            connector_mod._classify(
                NOT_AVAILABLE_OUTPUT, IN_PROGRESS_MARKER, CONNECT_MARKER,
                ALREADY_CONNECTED_MARKER, MAC),
            "other-failure")

    def test_saw_connected_event_exact_string_match(self):
        self.assertTrue(
            connector_mod._saw_connected_event(CONNECTED_EVENT_OUTPUT, MAC))
        other_mac = "0A:0B:0C:0D:0E:B5"
        self.assertFalse(
            connector_mod._saw_connected_event(CONNECTED_EVENT_OUTPUT,
                                               other_mac))
        self.assertFalse(connector_mod._saw_connected_event("", MAC))


class TestConnectorSyncOutcomeMatrix(_PatchedCmdsMixin, unittest.TestCase):
    """The enable_async_loop=False branch of
    BluetoothConnector._connect_via_bluetoothctl, pinned outcome by
    outcome.  These contracts were previously only pinned on the async
    path."""

    def _conn(self, backend, **over):
        over.setdefault("enable_async_loop", False)
        conn, mgr, logger = _make_connector(backend, **over)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        session = _SessionBackend()
        conn.backend = session
        return conn, session, logger

    def setUp(self):
        self.patch_connector()

    def test_in_progress_polls_instead_of_reissuing_connect(self):
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT],
            info_script=["Connected: no", "Connected: yes"],
        )
        conn, session, _ = self._conn(backend)

        self.assertTrue(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(
            len(backend.connect_calls), 1,
            "sync path must poll the InProgress outcome, not re-issue "
            "connect: calls=%r" % (backend.connect_calls,))
        self.assertGreaterEqual(len(backend.info_calls), 2)

    def test_connect_output_not_available_is_terminal_and_removes(self):
        # remove_on_timeout=True is required for this pin: the terminal
        # break still falls through to the remove block.
        backend = _ScriptedBackend(
            connect_script=[NOT_AVAILABLE_OUTPUT],
            info_script=["Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=3, remove_on_timeout=True)

        self.assertFalse(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(
            len(backend.connect_calls), 1,
            "a 'not available' connect response must terminate the "
            "attempt on the first occurrence (no burned retries)")
        self.assertEqual(
            session.removed, [MAC],
            "the terminal break must fall through to the "
            "remove_on_timeout block")

    def test_timeout_plus_missing_device1_is_terminal_and_removes(self):
        # Client-side timeout (out is None) + verify says the Device1
        # object is gone -> terminal break (tri-state 'missing'), which
        # the sync path expresses via _verify_connected_detail.
        backend = _ScriptedBackend(
            connect_script=[None],
            info_script=[NOT_AVAILABLE_OUTPUT],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=2, remove_on_timeout=True)

        self.assertFalse(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(len(backend.connect_calls), 1)
        self.assertGreaterEqual(
            len(backend.info_calls), 1,
            "the timeout branch must run the tri-state verify")
        self.assertEqual(session.removed, [MAC])

    def test_timeout_plus_connected_is_honored(self):
        backend = _ScriptedBackend(
            connect_script=[None],
            info_script=["Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=2, remove_on_timeout=True)

        self.assertTrue(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(len(backend.connect_calls), 1)
        self.assertEqual(session.removed, [],
                         "a successful attempt must not remove the device")

    def test_timeout_plus_disconnected_retries_with_fresh_connect(self):
        backend = _ScriptedBackend(
            connect_script=[None, SUCCESS_OUTPUT],
            info_script=["Connected: no", "Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=2, remove_on_timeout=True)

        self.assertTrue(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(
            len(backend.connect_calls), 2,
            "a timeout verified as disconnected must fail the iteration "
            "and retry with a fresh connect")

    def test_retry_exhaustion_returns_false_and_removes(self):
        backend = _ScriptedBackend(
            connect_script=[OTHER_FAILURE_OUTPUT],
            info_script=["Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=2, remove_on_timeout=True)

        self.assertFalse(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(
            len(backend.connect_calls), 2,
            "every configured retry must be issued before exhaustion")
        self.assertEqual(session.removed, [MAC])

    def test_remove_on_timeout_disabled_keeps_device_object(self):
        backend = _ScriptedBackend(
            connect_script=[NOT_AVAILABLE_OUTPUT],
            info_script=["Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=3, remove_on_timeout=False)

        self.assertFalse(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(session.removed, [])

    def test_success_never_removes(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=2, remove_on_timeout=True)

        self.assertTrue(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(session.removed, [])

    def test_pre_loop_shutdown_returns_false_without_connect_or_remove(self):
        # The sync loop's FIRST statement checks the flag and returns
        # before the remove block: no spawn, no removal -- unlike the
        # async path's mid-flight flag abort, which (with
        # remove_on_timeout on) DOES remove.  Both behaviors are pinned.
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        conn, session, _ = self._conn(
            backend, connect_max_retries=2, remove_on_timeout=True)
        conn._shutdown_pending = True

        self.assertFalse(conn._connect_via_bluetoothctl(MAC))
        self.assertEqual(len(backend.connect_calls), 0)
        self.assertEqual(session.removed, [])

class TestConnectorAsyncCancellationRemoval(_PatchedCmdsMixin,
                                            unittest.TestCase):
    """Pin the ASYMMETRIC removal behavior of the async path on the two
    cancellation shapes (B4 audit finding: connector async removes the
    device object when the attempt is aborted by the in-flight
    shutdown/obsolete flag, but NOT when the future itself is cancelled
    by begin_shutdown()).  Both tests use remove_on_timeout=True and the
    same blocking-connect fixture; only the abort mechanism differs."""

    def setUp(self):
        self.patch_connector()

    def _run_attempt_with_blocking_connect(self, conn):
        entered = threading.Event()
        release = threading.Event()

        def blocking_connect(cmd, ttl=None, timeout=None, cmd_settings=None):
            entered.set()
            release.wait(timeout=5.0)
            return ""

        connector_mod.cached_cmd = blocking_connect
        # LIFO cleanup: unblock the parked to_thread worker before the
        # loop is stopped and joined (same ordering as the B1 test).
        self.addCleanup(release.set)

        result_box = {}

        def runner():
            result_box["value"] = conn._connect_via_bluetoothctl(MAC)

        t = threading.Thread(target=runner, daemon=True)
        t.start()
        self.assertTrue(
            entered.wait(timeout=5.0),
            "the coroutine must have been scheduled and reached the "
            "connect subprocess call")
        return release, result_box, t

    def test_midflight_shutdown_flag_aborts_without_removing_device_object(self):
        backend = _ScriptedBackend(connect_script=[], info_script=[])
        conn, mgr, _ = _make_connector(
            backend, connect_max_retries=2, remove_on_timeout=True)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        session = _SessionBackend()
        conn.backend = session

        release, result_box, t = self._run_attempt_with_blocking_connect(conn)
        # Setting the flag directly reproduces the in-flight abort branch
        # inside _attempt() (the same branch _is_obsolete takes for
        # suppressed PRIMARY_ONLY alternates): the coroutine returns
        # False, which the worker sees as `not result` -- and the
        # cleanup must distinguish that False from an ordinary failure.
        conn._shutdown_pending = True
        release.set()
        t.join(timeout=5.0)
        self.assertFalse(t.is_alive())

        self.assertFalse(result_box["value"])
        self.assertEqual(
            session.removed, [],
            "Shutdown-aborted False is not permission to remove a device")

    def test_future_cancellation_aborts_without_removing_device_object(self):
        backend = _ScriptedBackend(connect_script=[], info_script=[])
        conn, mgr, _ = _make_connector(
            backend, connect_max_retries=2, remove_on_timeout=True)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        session = _SessionBackend()
        conn.backend = session

        release, result_box, t = self._run_attempt_with_blocking_connect(conn)
        # begin_shutdown() sets the flag AND cancels the in-flight
        # future; the cancellation handler returns False WITHOUT
        # consulting the remove_on_timeout block.
        conn.begin_shutdown()
        release.set()
        t.join(timeout=5.0)
        self.assertFalse(t.is_alive())

        self.assertFalse(result_box["value"])
        self.assertEqual(
            session.removed, [],
            "CHARACTERIZATION: a future cancelled by begin_shutdown "
            "must NOT remove the device object -- the cancellation "
            "handler returns False before the remove_on_timeout block")


class TestReconnectSyncOutcomeMatrix(_PatchedCmdsMixin, unittest.TestCase):
    """The enable_async_loop=False branch of
    SecondaryReconnectionManager._reconnect_via_bluetoothctl: outcome
    matrix pinned for the first time (zero prior direct coverage)."""

    def setUp(self):
        self.patch_reconnect()

    def _mgr(self, backend, **over):
        over.setdefault("enable_async_loop", False)
        over.setdefault("total_timeout", 0.5)
        over.setdefault("async_timeout_buffer", 0.1)
        mgr, logger = _make_reconn(_reconn_settings(**over))
        return mgr, logger

    def test_success_via_marker_and_text_verify(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        reconnect_mod.cached_cmd = backend.cmd
        mgr, logger = self._mgr(backend)

        self.assertTrue(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(len(backend.connect_calls), 1)

    def test_in_progress_polls_instead_of_reissuing_connect(self):
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT],
            info_script=["Connected: no", "Connected: yes"],
        )
        reconnect_mod.cached_cmd = backend.cmd
        mgr, _ = self._mgr(backend)

        self.assertTrue(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(
            len(backend.connect_calls), 1,
            "reconnect must poll the InProgress outcome within the "
            "per-try budget, not re-issue connect")

    def test_client_timeout_polls_for_the_real_outcome(self):
        # CHARACTERIZATION: reconnect MERGES client-side timeout with
        # InProgress into the poll path (the connector instead verifies
        # once and retries with a fresh connect).
        backend = _ScriptedBackend(
            connect_script=[None],
            info_script=["Connected: yes"],
        )
        reconnect_mod.cached_cmd = backend.cmd
        mgr, _ = self._mgr(backend)

        self.assertTrue(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(
            len(backend.connect_calls), 1,
            "a timed-out connect must be followed by verify polling, "
            "not by an immediate fresh connect")

    def test_genuine_failure_exhausts_retries_then_false(self):
        backend = _ScriptedBackend(
            connect_script=[OTHER_FAILURE_OUTPUT],
            info_script=["Connected: yes"],
        )
        reconnect_mod.cached_cmd = backend.cmd
        mgr, logger = self._mgr(backend)

        self.assertFalse(mgr._reconnect_via_bluetoothctl(MAC, retries=3))
        self.assertEqual(
            len(backend.connect_calls), 3,
            "every configured retry must be issued before exhaustion")

    def test_not_available_connect_output_burns_all_retries(self):
        # CHARACTERIZATION OF A KNOWN GAP (B4 audit): reconnect has no
        # not-available terminal handling.  The connector would break on
        # the first occurrence; reconnect re-issues connect until the
        # retries are exhausted.  Pinning the CURRENT behavior so that
        # changing it later is an explicit decision.
        backend = _ScriptedBackend(
            connect_script=[NOT_AVAILABLE_OUTPUT],
            info_script=["Connected: yes"],
        )
        reconnect_mod.cached_cmd = backend.cmd
        mgr, logger = self._mgr(backend)

        self.assertFalse(mgr._reconnect_via_bluetoothctl(MAC, retries=3))
        self.assertEqual(
            len(backend.connect_calls), 3,
            "CHARACTERIZATION: 'not available' is NOT terminal on the "
            "reconnect path -- all retries are burned")

    def test_not_available_info_keeps_polling_until_deadline(self):
        # CHARACTERIZATION OF A KNOWN GAP: the text-only verify cannot
        # see a missing Device1 object -- 'not available' info text is
        # just "not connected yet", so the InProgress poll keeps polling
        # until the per-try deadline instead of failing fast like the
        # connector's tri-state poll does.
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT],
            info_script=[NOT_AVAILABLE_OUTPUT],
        )
        reconnect_mod.cached_cmd = backend.cmd
        mgr, _ = self._mgr(backend, total_timeout=0.15, retry_delay=0.01)

        t0 = time.monotonic()
        self.assertFalse(mgr._reconnect_via_bluetoothctl(MAC, retries=1))
        elapsed = time.monotonic() - t0
        self.assertEqual(len(backend.connect_calls), 1)
        self.assertGreaterEqual(
            len(backend.info_calls), 3,
            "CHARACTERIZATION: the poll does NOT fail fast on a missing "
            "device object (the connector's poll returns 'missing' after "
            "the first unavailable info)")
        self.assertGreaterEqual(
            elapsed, 0.10,
            "the poll must run until the per-try deadline, not abort early")


class TestReconnectAsyncOutcomeMatrix(_PatchedCmdsMixin, unittest.TestCase):
    """The enable_async_loop=True branch of _reconnect_via_bluetoothctl:
    outcome matrix (only its cancellation semantics were covered before,
    by test_reconnect_shutdown_cancel)."""

    def setUp(self):
        self.patch_reconnect()

    def _mgr_with_loop(self, backend, **over):
        over.setdefault("enable_async_loop", True)
        over.setdefault("total_timeout", 0.4)
        over.setdefault("async_timeout_buffer", 0.1)
        logger = _ReconnLogger()
        loop_mgr = AsyncEventLoopManager(logger, join_timeout=2.0)
        loop_mgr.start()
        self.addCleanup(loop_mgr.stop)
        mgr, logger = _make_reconn(
            _reconn_settings(**over), backend=backend, logger=logger)
        reconnect_mod.cached_cmd = backend.cmd
        return mgr, logger

    def test_success_via_marker_and_text_verify(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        mgr, _ = self._mgr_with_loop(backend)
        self.assertTrue(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(len(backend.connect_calls), 1)

    def test_in_progress_polls_instead_of_reissuing_connect(self):
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT],
            info_script=["Connected: no", "Connected: yes"],
        )
        mgr, _ = self._mgr_with_loop(backend)
        self.assertTrue(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(len(backend.connect_calls), 1)

    def test_client_timeout_polls_for_the_real_outcome(self):
        backend = _ScriptedBackend(
            connect_script=[None],
            info_script=["Connected: yes"],
        )
        mgr, _ = self._mgr_with_loop(backend)
        self.assertTrue(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(len(backend.connect_calls), 1)

    def test_genuine_failure_exhausts_retries_then_false(self):
        backend = _ScriptedBackend(
            connect_script=[OTHER_FAILURE_OUTPUT],
            info_script=["Connected: yes"],
        )
        mgr, _ = self._mgr_with_loop(backend)
        self.assertFalse(mgr._reconnect_via_bluetoothctl(MAC, retries=3))
        self.assertEqual(len(backend.connect_calls), 3)

    def test_not_available_connect_output_burns_all_retries(self):
        # CHARACTERIZATION OF A KNOWN GAP, async flavor (see the sync
        # twin above): no not-available terminal handling.
        backend = _ScriptedBackend(
            connect_script=[NOT_AVAILABLE_OUTPUT],
            info_script=["Connected: yes"],
        )
        mgr, _ = self._mgr_with_loop(backend)
        self.assertFalse(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(
            len(backend.connect_calls), 2,
            "CHARACTERIZATION: 'not available' is NOT terminal on the "
            "async reconnect path either")

    def test_connected_event_output_is_not_success(self):
        # CHARACTERIZATION OF A KNOWN GAP: reconnect ignores the
        # [CHG] Device ... Connected: yes event the connector treats as
        # success-eligible.  An rc=1 connect carrying only the event is
        # currently retried until exhaustion (audit finding: false
        # failures on real hardware 2026-09-21).
        backend = _ScriptedBackend(
            connect_script=[CONNECTED_EVENT_OUTPUT],
            info_script=["Connected: yes"],
        )
        mgr, _ = self._mgr_with_loop(backend)
        self.assertFalse(mgr._reconnect_via_bluetoothctl(MAC, retries=2))
        self.assertEqual(
            len(backend.connect_calls), 2,
            "CHARACTERIZATION: the [CHG] Connected event alone must NOT "
            "resolve the attempt (reconnect never consults it)")
        self.assertEqual(
            len(backend.info_calls), 0,
            "the event must not even trigger a verify today")


class TestReconnectWorkerLifecycle(_PatchedCmdsMixin, unittest.TestCase):
    """SecondaryReconnectionManager._worker lifecycle contracts, pinned
    for the first time: slot reservation abort, generation-guard cleanup,
    event ordering, apply_gatt_on_reconnect, slot release."""

    def setUp(self):
        self.patch_reconnect()

    def _scripted(self, connect, info):
        backend = _ScriptedBackend(
            connect_script=connect, info_script=info)
        reconnect_mod.cached_cmd = backend.cmd
        return backend

    def test_slot_reservation_failure_aborts_without_attempting(self):
        backend = self._scripted([SUCCESS_OUTPUT], ["Connected: yes"])
        dm = _WorkerDeviceManager(reserve_result=False)
        bus = _EventRecorder()
        mgr, logger = _make_reconn(
            _reconn_settings(retry_attempts=2),
            backend=backend, event_bus=bus, device_manager=dm)
        stop = threading.Event()
        mgr._stop_events[MAC] = stop
        mgr._worker_gens[MAC] = 1
        mgr._lost_device_names[MAC] = NAME

        mgr._worker(MAC, NAME, threading.Event(), 1)

        self.assertEqual(dm.reserved, [(MAC, "secondary")])
        self.assertEqual(len(backend.connect_calls), 0,
                         "no slot -> no connect attempt")
        self.assertEqual(dm.released, [],
                         "a failed reservation never owned a slot")
        self.assertEqual(mgr._worker_gens, {},
                         "the generation bookkeeping must be cleaned up")
        self.assertEqual(mgr._stop_events, {})
        self.assertEqual(mgr._lost_device_names, {})
        self.assertEqual(bus.events, [])

    def test_generation_guard_keeps_newer_generation_bookkeeping(self):
        # Contract: a worker of an OLD
        # generation must not pop the stop-event/generation entries of a
        # NEWER generation that replaced it while it was still unwinding,
        # and -- release_slot being generation-blind -- it must not
        # release the slot the newer generation now owns either.
        backend = self._scripted([OTHER_FAILURE_OUTPUT], ["Connected: yes"])
        dm = _WorkerDeviceManager()
        mgr, logger = _make_reconn(
            _reconn_settings(retry_attempts=1, max_attempts=1),
            backend=backend, event_bus=_EventRecorder(), device_manager=dm)
        newer_stop = threading.Event()
        mgr._worker_gens[MAC] = 2
        mgr._stop_events[MAC] = newer_stop

        mgr._worker(MAC, NAME, threading.Event(), 1)

        self.assertEqual(mgr._worker_gens.get(MAC), 2,
                         "the old generation must not clobber gen 2")
        self.assertIs(mgr._stop_events.get(MAC), newer_stop)
        self.assertEqual(dm.released, [],
                         "the slot belongs to the newer generation; a stale "
                         "give-up must not release it (MAINT-003)")

    def test_success_publishes_reconnected_then_connected_and_keeps_slot(self):
        self._scripted([SUCCESS_OUTPUT], ["Connected: yes"])
        dm = _WorkerDeviceManager()
        bus = _EventRecorder()
        gatt = _GattBackend(write_result=True)
        mgr, logger = _make_reconn(
            _reconn_settings(retry_attempts=2, apply_gatt_on_reconnect=True),
            backend=gatt, event_bus=bus, device_manager=dm)
        # The generation bookkeeping a real start() installs before the
        # worker ever runs (the worker verifies it).
        stop = threading.Event()
        mgr._stop_events[MAC] = stop
        mgr._worker_gens[MAC] = 1

        mgr._worker(MAC, NAME, stop, 1)

        self.assertEqual(len(bus.events), 2)
        self.assertIsInstance(bus.events[0], DeviceReconnected,
                              "DeviceReconnected must be published FIRST")
        self.assertIsInstance(bus.events[1], DeviceConnected)
        self.assertIn(MAC, dm.added)
        self.assertEqual(dm.released, [],
                         "the slot of a reconnected device is kept")
        self.assertEqual(
            gatt.calls, [(MAC, "2a01", "0xff")],
            "apply_gatt_on_reconnect=True must write the secondary "
            "volume characteristic")
        self.assertEqual(dm.vol_set, [(MAC, "0xff")])
        self.assertTrue(logger.find("Reconnected"))

    def test_apply_gatt_off_skips_the_write(self):
        self._scripted([SUCCESS_OUTPUT], ["Connected: yes"])
        dm = _WorkerDeviceManager()
        gatt = _GattBackend(write_result=True)
        mgr, _ = _make_reconn(
            _reconn_settings(retry_attempts=2, apply_gatt_on_reconnect=False),
            backend=gatt, event_bus=_EventRecorder(), device_manager=dm)
        stop = threading.Event()
        mgr._stop_events[MAC] = stop
        mgr._worker_gens[MAC] = 1

        mgr._worker(MAC, NAME, stop, 1)

        self.assertEqual(gatt.calls, [])
        self.assertEqual(dm.vol_set, [])
        self.assertIn(MAC, dm.added,
                      "the session is still registered without the write")

    def test_failed_gatt_write_is_survived(self):
        self._scripted([SUCCESS_OUTPUT], ["Connected: yes"])
        dm = _WorkerDeviceManager()
        bus = _EventRecorder()
        gatt = _GattBackend(write_result=False, raise_error=True)
        mgr, logger = _make_reconn(
            _reconn_settings(retry_attempts=2, apply_gatt_on_reconnect=True),
            backend=gatt, event_bus=bus, device_manager=dm)
        stop = threading.Event()
        mgr._stop_events[MAC] = stop
        mgr._worker_gens[MAC] = 1

        mgr._worker(MAC, NAME, stop, 1)

        self.assertEqual(len(bus.events), 2,
                         "a failed GATT write must not lose the session")
        self.assertEqual(dm.vol_set, [])
        self.assertTrue(any("Error applying GATT volume" in m
                            for m in logger.find(MAC) + logger.find("volume")))

    def test_exhaustion_releases_slot_and_publishes_nothing(self):
        backend = self._scripted([OTHER_FAILURE_OUTPUT], ["Connected: yes"])
        dm = _WorkerDeviceManager()
        bus = _EventRecorder()
        mgr, logger = _make_reconn(
            _reconn_settings(retry_attempts=1, max_attempts=2),
            backend=backend, event_bus=bus, device_manager=dm)
        stop = threading.Event()
        mgr._stop_events[MAC] = stop
        mgr._worker_gens[MAC] = 1

        mgr._worker(MAC, NAME, stop, 1)

        self.assertEqual(dm.released, [MAC],
                         "a worker giving up must release its slot")
        self.assertEqual(bus.events, [],
                         "no events on a failed reconnect campaign")
        self.assertTrue(
            any("Giving up" in m for m in logger.find("Giving up")))


class TestDBusRetryVariants(_PatchedCmdsMixin, unittest.TestCase):
    """Both D-Bus retry variants, pinned for the first time."""

    def setUp(self):
        self.patch_connector()
        self.patch_reconnect()

    def _sync_conn(self, **over):
        over.setdefault("enable_async_loop", False)
        conn, mgr, _ = _make_connector(
            _ScriptedBackend([], []), **over)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        return conn

    def test_connector_dbus_exhaustion_short_circuits_is_connected(self):
        conn = self._sync_conn(connect_max_retries=2, retry_delay=0.01)
        backend = _DBusBackend(connect_result=False,
                               is_connected_result=False)
        conn.backend = backend

        self.assertFalse(conn._connect_via_dbus(MAC))
        self.assertEqual(backend.connect_calls, 2)
        self.assertEqual(
            backend.is_connected_calls, 0,
            "connect() False short-circuits the `and` -- is_connected is "
            "never consulted on that iteration")

    def test_connector_dbus_connect_true_but_never_connected_exhausts(self):
        conn = self._sync_conn(connect_max_retries=2, retry_delay=0.01)
        backend = _DBusBackend(connect_result=True,
                               is_connected_result=False)
        conn.backend = backend

        self.assertFalse(conn._connect_via_dbus(MAC))
        self.assertEqual(backend.connect_calls, 2)
        self.assertEqual(backend.is_connected_calls, 2,
                         "is_connected gates every connect() success")

    def test_connector_dbus_success(self):
        conn = self._sync_conn(connect_max_retries=2, retry_delay=0.01)
        backend = _DBusBackend(connect_result=True,
                               is_connected_result=True)
        conn.backend = backend

        self.assertTrue(conn._connect_via_dbus(MAC))
        self.assertEqual(backend.connect_calls, 1)

    def test_connector_dbus_obsolete_aborts_without_connecting(self):
        conn = self._sync_conn(connect_max_retries=3, retry_delay=0.01)
        backend = _DBusBackend(connect_result=True,
                               is_connected_result=True)
        conn.backend = backend
        conn._obsolete_attempts.add(MAC.lower())

        self.assertFalse(conn._connect_via_dbus(MAC))
        self.assertEqual(backend.connect_calls, 0)

    def test_connector_dbus_shutdown_aborts_without_connecting(self):
        conn = self._sync_conn(connect_max_retries=3, retry_delay=0.01)
        backend = _DBusBackend(connect_result=True,
                               is_connected_result=True)
        conn.backend = backend
        conn._shutdown_pending = True

        self.assertFalse(conn._connect_via_dbus(MAC))
        self.assertEqual(backend.connect_calls, 0)

    def test_reconnect_attempt_routes_to_dbus_variant(self):
        settings = _reconn_settings(use_dbus=True)
        counting = _DBusBackend(connect_result=True,
                                is_connected_result=True)
        backend = SimpleNamespace(
            _proxy=object(),
            connect=counting.connect,
            is_connected=counting.is_connected)
        mgr, _ = _make_reconn(settings, backend=backend)

        self.assertTrue(mgr._reconnect_attempt(MAC, retries=2))
        self.assertEqual(counting.connect_calls, 1,
                         "use_dbus + _proxy must route to the D-Bus variant")

    def test_reconnect_dbus_exhaustion_then_false(self):
        settings = _reconn_settings(use_dbus=True)
        counting = _DBusBackend(connect_result=False,
                                is_connected_result=False)
        backend = SimpleNamespace(
            _proxy=object(),
            connect=counting.connect,
            is_connected=counting.is_connected)
        mgr, _ = _make_reconn(settings, backend=backend)

        self.assertFalse(mgr._reconnect_attempt(MAC, retries=2))
        self.assertEqual(counting.connect_calls, 2)


if __name__ == "__main__":
    unittest.main()
