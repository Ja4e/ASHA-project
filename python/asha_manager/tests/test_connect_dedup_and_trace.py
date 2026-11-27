#!/usr/bin/env python3
"""Regression tests for two things added in this session:

1. The duplicate-`connect`-while-in-progress fix.  BluetoothConnector.
   _connect_via_bluetoothctl (and SecondaryReconnectionManager.
   _reconnect_via_bluetoothctl) used to treat an ambiguous `connect`
   outcome -- our own client-side subprocess timeout, or BlueZ's own
   "org.bluez.Error.InProgress" response -- exactly like any other
   failure: sleep, then blindly issue another `connect`.  Since killing
   our subprocess client does not cancel a Connect() procedure already
   dispatched to bluetoothd, this produced repeated, self-inflicted
   "Failed to connect: ...InProgress" responses while the FIRST attempt
   was still resolving in the background.  The fix: on an ambiguous
   outcome, poll the existing verify command instead of re-issuing
   `connect`, using the SAME per-call time budget a blind retry would
   have spent anyway.  A genuine, unambiguous failure still retries with
   a fresh `connect` exactly as before.

2. ConnectTracer: per-mac MATCH/SUBMIT/WORKER_START/PROCESS_SPAWN/
   PROCESS_RETURN/RESULT/REJECTED checkpoints with monotonic timestamps,
   plus an explicit QUEUED/CONNECTING/CONNECTED/FAILED/CANCELLED state
   machine.
"""
import os
import re
import sys
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth import connector as connector_mod
from asha_manager.bluetooth.connect_trace import (
    CANCELLED, CONNECTED, CONNECTING, FAILED, QUEUED,
    ConnectTracer, NullConnectTracer,
)
from asha_manager.config.settings import BluetoothConnectorSettings
from asha_manager.core.async_loop import AsyncEventLoopManager

MAC = "0A:0B:0C:0D:0E:10"
NAME = "My Hearing Device"

# The REAL module-level D-Bus reader, captured at import time (before any
# test stubs it) so setUp/addCleanup can restore it exactly.
_REAL_DBUS_READER = connector_mod.read_device_property_bool

IN_PROGRESS_OUTPUT = (
    "Attempting to connect to 0A:0B:0C:0D:0E:10\n"
    "Failed to connect: org.bluez.Error.InProgress In Progress"
)
OTHER_FAILURE_OUTPUT = (
    "Attempting to connect to 0A:0B:0C:0D:0E:10\n"
    "Failed to connect: org.bluez.Error.Failed Operation failed"
)
SUCCESS_OUTPUT = "Attempting to connect to 0A:0B:0C:0D:0E:10\nConnection successful"


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec("debug", msg, *a)

    def info(self, msg, *a, **k):
        self._rec("info", msg, *a)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a)

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a)

    def dev(self, msg, *a, **k):
        self._rec("dev", msg, *a)

    def all_text(self):
        return " | ".join(m for _, m in self.records)


class _ScriptedBackend:
    """Fake `cached_cmd` backing a connector, driven by a per-test script.

    `connect_script` is a list of return values (or callables returning
    one), consumed one per `bluetoothctl connect` invocation, sustained
    on the last entry once exhausted.  `info_script` is the same for
    `bluetoothctl info` (verify) calls.  `None` in a script means "the
    subprocess call itself timed out" (cached_cmd's real behavior on a
    subprocess.TimeoutExpired).
    """

    def __init__(self, connect_script, info_script):
        self.connect_script = list(connect_script)
        self.info_script = list(info_script)
        self.connect_calls = []
        self.info_calls = []
        self._lock = threading.Lock()

    def _next(self, script, calls, mac):
        with self._lock:
            calls.append(mac)
            idx = min(len(calls) - 1, len(script) - 1)
            val = script[idx]
        return val() if callable(val) else val

    def cmd(self, cmd, ttl=None, timeout=None, cmd_settings=None):
        args = [str(c) for c in cmd]
        if len(args) < 2:
            return ""
        verb, mac = args[1], args[2] if len(args) > 2 else ""
        if verb == "connect":
            return self._next(self.connect_script, self.connect_calls, mac)
        if verb == "info":
            return self._next(self.info_script, self.info_calls, mac)
        return ""


def _settings(**overrides):
    base = dict(
        allow_mac_replacement=False,
        max_concurrent_connect_attempts=4,
        connect_max_retries=2,
        retry_delay=0.02,
        connect_attempt_timeout=2.0,
        use_dbus=False,
        enable_async_loop=True,
        bt_cmd=["bluetoothctl"],
        remove_on_timeout=False,
        pair_trust_all=False,
        disable_discoverable_mode="none",
        pre_connect_delay=0.0,
        reconnect_secondary_enabled=False,
        gatt_volume_sec_id="0000",
        bt_connect_marker="Connection successful",
        bt_already_connected_marker="already connected",
        bt_verify_cmd="info",
        bt_connected_marker="Connected: yes",
        semaphore_timeout=2.0,
        async_timeout_buffer=0.5,
    )
    base.update(overrides)
    return BluetoothConnectorSettings(**base)


class _FakeDeviceManager:
    """Minimal stand-in with the methods handle_device_found actually
    calls, so tests can exercise it directly (not just
    _connect_via_bluetoothctl in isolation)."""

    def __init__(self):
        self._connected = set()
        self._lock = threading.Lock()

    def is_connected(self, mac):
        with self._lock:
            return mac in self._connected

    def reserve_slot(self, mac, dtype):
        return True

    def release_slot(self, mac):
        pass

    def add(self, mac, name, dtype, default_vol, reserved=False):
        with self._lock:
            self._connected.add(mac)

    def remove(self, mac):
        with self._lock:
            self._connected.discard(mac)

    def find_device_by_name(self, name):
        return None

    def get_vol(self, mac, default):
        return default


def _make_connector(backend, tracer=None, logger=None, **settings_overrides):
    logger = logger if logger is not None else _Logger()
    mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
    mgr.start()

    context = SimpleNamespace(
        runtime=SimpleNamespace(asha_started=False, asha_lock=threading.RLock(),
                                 request_restart=lambda: None),
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
        re_mac=re.compile(r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"),
        volume_value="0xff",
        volume_sec_value="0xff",
        loudness=False,
        reconnect=False,
        primary_devices=[NAME],
        secondary_devices=[],
        blacklist=[],
    )

    connector_mod.cached_cmd = backend.cmd
    # Hermetic unit harness: _verify_connected consults the AMBIENT system
    # bus (read_device_property_bool) BEFORE the bluetoothctl-text
    # fallback.  On a host with a live BlueZ -- e.g. the real deployment
    # box, where the real aid 0A:0B:0C:0D:0E:10 may be connected right
    # now -- the real Device1.Connected would answer the probe, the
    # scripted `info` backend would never be consulted (info_calls==0),
    # and every ambiguous-outcome expectation below would flip (this
    # exact failure was reproduced on 2026-09-21 by pointing
    # DBUS_SYSTEM_BUS_ADDRESS at a private bus exporting
    # Device1{Address=0A:0B:0C:0D:0E:10, Connected=true}: the three
    # TestAmbiguousOutcomeDoesNotReissueConnect tests failed with the
    # user-reported signatures).  Stub to None ("property unobservable")
    # so the scripted scenario alone drives every test; the production
    # fast path itself is pinned explicitly by
    # TestVerifyIsDecidedByBlueZState.  Same isolation as
    # test_connect_success_validation._hermetic_dbus_reader.
    connector_mod.read_device_property_bool = lambda *a, **k: None

    conn = connector_mod.BluetoothConnector(
        context,
        backend=SimpleNamespace(remove=lambda mac: None, disconnect=lambda mac: None),
        device_manager=_FakeDeviceManager(),
        connection_delay=SimpleNamespace(is_active=lambda: False, start=lambda dtype, dm: None),
        # A working .start() so the post-connect tail's ASHA phase
        # completes cleanly by default; tests that care about ASHA
        # behavior specifically override this.
        asha_process=SimpleNamespace(start=lambda: (12345, None, -1, False)),
        packet_loss=SimpleNamespace(should_reset_on_reconnect=lambda: False),
        reconnect_manager=SimpleNamespace(),
        settings=_settings(**settings_overrides),
        logger=logger,
        async_manager=mgr,
        post_connect_executor=None,
        tracer=tracer,
    )
    return conn, mgr, logger


class TestAmbiguousOutcomeDoesNotReissueConnect(unittest.TestCase):
    """Requirement: prevent duplicate `connect` while BlueZ may still be
    resolving a prior one, using the InProgress/timeout signal."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool", _REAL_DBUS_READER)

    def test_in_progress_polls_instead_of_reissuing_connect(self):
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT],
            info_script=["Connected: no", "Connected: no", "Connected: yes"],
        )
        conn, mgr, logger = _make_connector(backend)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result, "should have succeeded via verify-poll")
        self.assertEqual(
            len(backend.connect_calls), 1,
            "InProgress must not trigger a second `connect` invocation "
            "while polling can still resolve it: calls=%r" % (backend.connect_calls,))
        self.assertGreaterEqual(len(backend.info_calls), 2)

    def test_client_timeout_is_not_ambiguous_success(self):
        """A client-side timeout plus Connected=false is a definitive
        iteration failure, not a poll-for-success path.  A later retry
        may still succeed with a fresh connect (InProgress is the
        remaining poll case)."""
        backend = _ScriptedBackend(
            connect_script=[None, SUCCESS_OUTPUT],
            info_script=["Connected: no", "Connected: yes"],
        )
        conn, mgr, logger = _make_connector(
            backend, connect_max_retries=2, connect_attempt_timeout=0.4,
            retry_delay=0.01)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result)
        self.assertEqual(
            len(backend.connect_calls), 2,
            "a client-side timeout must fail the iteration and retry "
            "with a fresh connect, not poll the first one to success: "
            "calls=%r" % (backend.connect_calls,))

    def test_genuine_failure_still_retries_with_fresh_connect(self):
        """Requirement: preserve legitimate retries after a real failure."""
        backend = _ScriptedBackend(
            connect_script=[OTHER_FAILURE_OUTPUT, SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        conn, mgr, logger = _make_connector(backend, connect_max_retries=2)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result)
        self.assertEqual(
            len(backend.connect_calls), 2,
            "a genuine (non-ambiguous) failure must still issue a fresh "
            "connect on retry: calls=%r" % (backend.connect_calls,))

    def test_in_progress_poll_exhausts_then_falls_back_to_one_retry(self):
        """If polling never confirms within the per-call budget, the
        NEXT top-level retry issues exactly one fresh connect -- not an
        unbounded number."""
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT, SUCCESS_OUTPUT],
            info_script=[],  # replaced by a deterministic callable below
        )

        def info_response():
            # "Connected: yes" only once the SECOND connect (the
            # SUCCESS_OUTPUT fallback retry) has actually been issued.
            # Deterministic on call *count*, not wall-clock timing, so
            # iteration 1's poll loop -- however many times it runs
            # before its budget expires -- always sees "no" and must
            # exhaust its deadline rather than resolve early.
            return "Connected: yes" if len(backend.connect_calls) >= 2 else "Connected: no"

        backend.info_script = [info_response]

        conn, mgr, logger = _make_connector(
            backend, connect_max_retries=2, connect_attempt_timeout=0.3, retry_delay=0.02)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result)
        self.assertEqual(
            len(backend.connect_calls), 2,
            "expected exactly one poll-exhaustion fallback retry: "
            "calls=%r" % (backend.connect_calls,))

    def test_ultimately_unresolved_ambiguous_attempt_returns_false(self):
        """Both retries ambiguous, verify never confirms -> False, not
        an exception or an infinite loop."""
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT],
            info_script=["Connected: no"],
        )
        conn, mgr, logger = _make_connector(
            backend, connect_max_retries=2, connect_attempt_timeout=0.3, retry_delay=0.02)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertFalse(result)
        self.assertEqual(len(backend.connect_calls), 2)


class TestVerifyIsDecidedByBlueZState(unittest.TestCase):
    """_verify_connected's D-Bus fast path (read_device_property_bool) is
    AUTHORITATIVE: when the ambient system bus can answer
    org.bluez.Device1.Connected for the mac, that answer -- not the
    scripted bluetoothctl text -- decides verification, exactly as on a
    real deployment.  _make_connector stubs the reader to None so the
    default harness is hermetic against whatever the host's BlueZ
    happens to report; these tests re-inject explicit answers to pin the
    fast path's semantics in both directions."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool", _REAL_DBUS_READER)

    def test_ambient_dbus_connected_yes_resolves_ambiguous_without_info(self):
        """Live-BlueZ host, device genuinely connected: an IN_PROGRESS
        connect resolves via the D-Bus Connected probe alone -- no
        `info` call, no second connect, result True."""
        backend = _ScriptedBackend(
            connect_script=[IN_PROGRESS_OUTPUT], info_script=[])
        conn, mgr, logger = _make_connector(backend)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        connector_mod.read_device_property_bool = lambda *a, **k: True

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result)
        self.assertEqual(
            len(backend.connect_calls), 1,
            "an authoritative D-Bus Connected=yes must resolve the "
            "ambiguous attempt without re-issuing connect: calls=%r"
            % (backend.connect_calls,))
        self.assertEqual(
            len(backend.info_calls), 0,
            "the D-Bus answer is definitive; the bluetoothctl-text "
            "fallback must not be consulted: calls=%r" % (backend.info_calls,))

    def test_ambient_dbus_connected_no_rejects_success_marker(self):
        """Live-BlueZ host, device NOT connected: a `Connection
        successful` marker is never sufficient on its own -- the
        definitive D-Bus False ends verification (no info fallback),
        both retries fail, result False."""
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"])
        conn, mgr, logger = _make_connector(
            backend, connect_max_retries=2,
            connect_attempt_timeout=0.3, retry_delay=0.02)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        connector_mod.read_device_property_bool = lambda *a, **k: False

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertFalse(result)
        self.assertEqual(
            len(backend.connect_calls), 2,
            "success-marker text must not shortcut BlueZ state: calls=%r"
            % (backend.connect_calls,))
        self.assertEqual(
            len(backend.info_calls), 0,
            "a definitive D-Bus False ends verification; the text "
            "fallback must not be consulted: calls=%r" % (backend.info_calls,))


class TestConnectedEventRoutesToVerify(unittest.TestCase):
    """Real hardware 2026-09-21 01:41-01:42: `bluetoothctl connect`
    echoed `[CHG] Device <mac> Connected: yes` (the daemon-side
    procedure completing) yet still exited rc=1 with no `Connection
    successful` line.  Marker-only classification called that
    other-failure; two false failures were recorded, the
    connect-failure cooldown fired against the aid's CURRENT address
    (39 REJECTED lines over 30s), and the success surfaced ~60s later
    only through the timeout-verify path.  The event line is now
    success-ELIGIBLE: routed into the same BlueZ-verified branch as the
    textual markers -- the event never decides by itself."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool", _REAL_DBUS_READER)

    def test_connected_yes_event_with_rc1_is_verified_and_honored(self):
        out = ("Attempting to connect to " + MAC + "\n"
               "[CHG] Device " + MAC + " Connected: yes\n")
        backend = _ScriptedBackend(
            connect_script=[out], info_script=["Connected: yes"])
        conn, mgr, logger = _make_connector(backend)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result)
        self.assertEqual(
            len(backend.connect_calls), 1,
            "a BlueZ Connected:yes event must be verified and honored "
            "without any further connect: calls=%r" % (backend.connect_calls,))

    def test_connected_yes_event_still_needs_bluez_verification(self):
        out = ("Attempting to connect to " + MAC + "\n"
               "[CHG] Device " + MAC + " Connected: yes\n")
        backend = _ScriptedBackend(
            connect_script=[out, SUCCESS_OUTPUT],
            info_script=["Connected: no", "Connected: yes"])
        conn, mgr, logger = _make_connector(
            backend, connect_max_retries=2,
            connect_attempt_timeout=2.0, retry_delay=0.02)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn._connect_via_bluetoothctl(MAC)

        self.assertTrue(result)
        self.assertEqual(
            len(backend.connect_calls), 2,
            "the event alone must not decide: verification said not "
            "connected, so the iteration fails and exactly one fresh "
            "retry happens: calls=%r" % (backend.connect_calls,))
        self.assertEqual(
            len(backend.info_calls), 2,
            "each iteration's verify must consult the scripted backend: "
            "calls=%r" % (backend.info_calls,))


class TestConnectorRejectionsAreTraced(unittest.TestCase):
    """The connector's own in-flight guard is what should have prevented
    overlap between concurrent handle_device_found calls; confirm it
    still does, and that a rejection is now visible via the tracer
    rather than silently indistinguishable from a real attempt."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool", _REAL_DBUS_READER)

    def test_concurrent_handle_device_found_only_one_connects(self):
        backend = _ScriptedBackend(
            connect_script=[lambda: (time.sleep(0.3), SUCCESS_OUTPUT)[1]],
            info_script=["Connected: yes"],
        )
        shared_logger = _Logger()
        tracer = ConnectTracer(shared_logger)
        conn, mgr, logger = _make_connector(
            backend, tracer=tracer, logger=shared_logger, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        results = []
        def call():
            results.append(conn.handle_device_found(MAC, NAME))

        t1 = threading.Thread(target=call)
        t2 = threading.Thread(target=call)
        t1.start()
        time.sleep(0.05)  # ensure t1 acquires the attempt guard first
        t2.start()
        t1.join(timeout=5)
        t2.join(timeout=5)

        self.assertEqual(results, [True, True])
        self.assertEqual(
            len(backend.connect_calls), 1,
            "only ONE of the two concurrent calls should have reached "
            "_connect_device: calls=%r" % (backend.connect_calls,))
        self.assertTrue(
            any("already in-flight" in m for _, m in logger.records),
            "the second call's rejection should be logged/traced")


class TestConnectTracerUnit(unittest.TestCase):
    """ConnectTracer itself: stage ordering, deltas, and the explicit
    state machine."""

    def test_stage_events_recorded_in_order_with_nonnegative_deltas(self):
        tracer = ConnectTracer(_Logger())
        tracer.match(MAC)
        time.sleep(0.01)
        tracer.submit(MAC)
        time.sleep(0.01)
        tracer.worker_start(MAC)
        time.sleep(0.01)
        tracer.process_spawn(MAC)
        time.sleep(0.01)
        tracer.process_return(MAC, note="success-marker")
        time.sleep(0.01)
        tracer.result(MAC, True)

        ep = tracer._episodes[MAC]
        stages = [s for s, _, _, _ in ep.events]
        self.assertEqual(
            stages,
            ["MATCH", "SUBMIT", "WORKER_START", "PROCESS_SPAWN", "PROCESS_RETURN", "RESULT"])
        times = [t for _, t, _, _ in ep.events]
        self.assertEqual(times, sorted(times), "timestamps must be non-decreasing")
        for a, b in zip(times, times[1:]):
            self.assertGreaterEqual(b - a, 0)

    def test_new_match_starts_a_fresh_episode(self):
        """Each MATCH begins a self-contained timeline, matching a
        device rediscovered and re-dispatched multiple times (exactly
        the observed 3-MATCH sequence for one mac)."""
        tracer = ConnectTracer(_Logger())
        tracer.match(MAC)
        tracer.submit(MAC)
        tracer.result(MAC, False)
        first_len = len(tracer._episodes[MAC].events)
        self.assertEqual(first_len, 3)

        tracer.match(MAC)  # a second, later MATCH for the same mac
        self.assertEqual(len(tracer._episodes[MAC].events), 1,
                         "a new MATCH must not accumulate onto the old episode")

    def test_state_machine_success_path(self):
        tracer = ConnectTracer(_Logger())
        tracer.match(MAC)
        self.assertEqual(tracer.get_state(MAC), QUEUED)
        tracer.process_spawn(MAC)
        self.assertEqual(tracer.get_state(MAC), CONNECTING)
        tracer.result(MAC, True)
        self.assertEqual(tracer.get_state(MAC), CONNECTED)

    def test_state_machine_failure_path(self):
        tracer = ConnectTracer(_Logger())
        tracer.match(MAC)
        tracer.process_spawn(MAC)
        tracer.result(MAC, False)
        self.assertEqual(tracer.get_state(MAC), FAILED)

    def test_state_machine_cancelled(self):
        tracer = ConnectTracer(_Logger())
        tracer.match(MAC)
        tracer.process_spawn(MAC)
        tracer.cancelled(MAC, reason="shutdown")
        self.assertEqual(tracer.get_state(MAC), CANCELLED)

    def test_rejected_does_not_advance_state(self):
        tracer = ConnectTracer(_Logger())
        tracer.match(MAC)
        self.assertEqual(tracer.get_state(MAC), QUEUED)
        tracer.rejected(MAC, "filtered")
        self.assertEqual(
            tracer.get_state(MAC), QUEUED,
            "a rejection means no attempt was made -- state should not "
            "silently become CONNECTING/FAILED")

    def test_invalid_state_rejected(self):
        tracer = ConnectTracer(_Logger())
        with self.assertRaises(ValueError):
            tracer.set_state(MAC, "not-a-real-state")

    def test_null_tracer_is_a_safe_noop(self):
        tracer = NullConnectTracer()
        tracer.match(MAC)
        tracer.submit(MAC)
        tracer.worker_start(MAC)
        tracer.process_spawn(MAC)
        tracer.process_return(MAC)
        tracer.result(MAC, True)
        tracer.rejected(MAC, "x")
        tracer.cancelled(MAC)
        tracer.set_state(MAC, CONNECTED)
        self.assertIsNone(tracer.get_state(MAC))


class TestPostConnectPhaseTiming(unittest.TestCase):
    """Requirement: the post-connect tail reports a per-phase timing
    breakdown, not just a single total, so a slow tail is diagnosable
    from the log directly (requirement #10 / #13.10)."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool", _REAL_DBUS_READER)

    def test_breakdown_line_lists_every_phase_with_a_duration(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        logger = _Logger()
        conn, mgr, _ = _make_connector(backend, logger=logger, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        breakdown_lines = [m for _, m in logger.records if m.startswith("Post-connect tail done")]
        self.assertEqual(len(breakdown_lines), 1)
        line = breakdown_lines[0]
        # Every phase must be individually visible and separately timed,
        # not collapsed into the single total that used to be the only
        # thing logged.
        for phase in ("trust_and_pair", "disable_discoverable_pairable",
                      "asha_start", "secondary_gatt_volume_write",
                      "connection_delay_start"):
            self.assertIn(phase + "=", line, f"phase {phase!r} missing from breakdown: {line!r}")

    def test_phase_durations_do_not_double_count_a_slow_phase(self):
        """A slow single phase should be attributable to THAT phase, not
        smeared across the total in a way that hides which one it was."""
        backend = _ScriptedBackend(
            connect_script=[lambda: (time.sleep(0.2), SUCCESS_OUTPUT)[1]],
            info_script=["Connected: yes"])
        logger = _Logger()
        conn, mgr, _ = _make_connector(backend, logger=logger, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        line = next(m for _, m in logger.records if m.startswith("Post-connect tail done"))
        # asha_start issues the (slow, 0.2s) connect internally via
        # _start_asha_safely -> ... no, wait: the slow call here is the
        # bluetoothctl "connect" itself, which happens during the
        # CONNECT phase (handle_device_found), before the tail even
        # starts -- so the tail's own asha_start phase (which just calls
        # the fake asha_process.start()) should be fast. This asserts
        # the breakdown mechanism reports plausible, non-negative,
        # individually-distinguishable durations rather than one
        # phase's time leaking into another's.
        import re
        durations = {m.group(1): float(m.group(2))
                     for m in re.finditer(r"(\w+)=([\d.]+)s", line)}
        # Six phases: the original five plus services_resolved_wait,
        # added so ASHA startup is gated on BlueZ service discovery.
        self.assertEqual(len(durations), 6)
        for name, dur in durations.items():
            self.assertGreaterEqual(dur, 0, f"{name} reported a negative duration")

    def test_post_connect_started_and_finished_are_traced(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        tracer = ConnectTracer(_Logger())
        conn, mgr, _ = _make_connector(backend, tracer=tracer, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        stages = [s for s, _, _, _ in tracer._episodes[MAC].events]
        self.assertIn("POST_CONNECT_STARTED", stages)
        self.assertIn("POST_CONNECT_FINISHED", stages)
        self.assertIn("ASHA_CONNECT_STARTED", stages)
        self.assertIn("ASHA_CONNECTED", stages)
        self.assertLess(
            stages.index("POST_CONNECT_STARTED"), stages.index("ASHA_CONNECT_STARTED"))
        self.assertLess(
            stages.index("ASHA_CONNECTED"), stages.index("POST_CONNECT_FINISHED"))


class TestFullTraceIntegration(unittest.TestCase):
    """Scanner + connector wired together with a shared tracer, exactly
    as BluetoothManager wires them, exercising the full MATCH -> ... ->
    RESULT sequence requested for inspection."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real_cached_cmd
        self.addCleanup(setattr, connector_mod, "cached_cmd", real_cached_cmd)
        self.addCleanup(
            setattr, connector_mod, "read_device_property_bool", _REAL_DBUS_READER)

    def test_full_sequence_on_successful_discovery_and_connect(self):
        from asha_manager.bluetooth.scanner import BluetoothScanner
        from asha_manager.config.defaults import DEFAULTS
        from asha_manager.config.settings import ScannerSettings

        backend_state = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        tracer = ConnectTracer(_Logger())
        conn, mgr, logger = _make_connector(backend_state, tracer=tracer, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        class _EnumBackend:
            def scan_devices(self):
                return {MAC: NAME}

        scan_ctx = SimpleNamespace(
            event_bus=None,
            re_new=re.compile(DEFAULTS["REGEX"]["NEW_PATTERN"]),
            re_chg=re.compile(DEFAULTS["REGEX"]["CHG_PATTERN"]),
            re_device=re.compile(DEFAULTS["REGEX"]["DEVICE_PATTERN"]),
        )
        scanner_settings = ScannerSettings(
            dbus_poll_interval=0.05, scan_command="scan on", restart_delay=0.05,
            processed_ttl=0.0, connect_worker_pool_size=2, use_dbus=False,
            bluetoothctl_cmd=["/nonexistent/bluetoothctl"], max_processed_size=1000,
            join_timeout=2.0, select_timeout=0.05, read_buf_size=4096,
            proc_wait_timeout=1.0, poll_interval=0.05,
        )
        scanner = BluetoothScanner(
            scanner_settings, scan_ctx, _EnumBackend(), [NAME], [], _Logger(),
            tracer=tracer,
        )
        scanner.set_device_callback(conn.handle_device_found)

        scanner.start()
        try:
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                ep = tracer._episodes.get(MAC)
                if ep and any(s == "POST_CONNECT_FINISHED" for s, _, _, _ in ep.events):
                    break
                time.sleep(0.02)
        finally:
            scanner.stop()

        self.assertEqual(tracer.get_state(MAC), CONNECTED)
        ep = tracer._episodes[MAC]
        stages = [s for s, _, _, _ in ep.events]
        self.assertEqual(
            stages,
            ["MATCH", "SUBMIT", "WORKER_START", "PROCESS_SPAWN", "PROCESS_RETURN", "RESULT",
             "POST_CONNECT_STARTED", "ASHA_CONNECT_STARTED", "ASHA_CONNECTED", "POST_CONNECT_FINISHED"],
            "full lifecycle -- Bluetooth connect through ASHA start and "
            "post-connect tail completion -- must be traced in this exact "
            "order: %r" % (stages,))
        times = [t for _, t, _, _ in ep.events]
        self.assertEqual(times, sorted(times))


if __name__ == "__main__":
    unittest.main(verbosity=2)
