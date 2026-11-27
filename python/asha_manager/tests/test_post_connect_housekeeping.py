"""Regression tests for the post-connect housekeeping fixes.

Real-hardware trace showed ``trust_and_pair`` and
``disable_discoverable_pairable`` each burning ~19 s before ASHA
startup.  Root cause: marker-less ``PersistentProcess.send()`` waits
out its full timeout even when bluetoothctl answers instantly, and both
phases unconditionally re-ran ``pair``/``trust``/``discoverable off``/
``pairable off`` without checking the current BlueZ state (``pair`` on
an already-bonded device removes and recreates the pairing).

These tests pin the fixed behavior: state pre-checks, only-if-needed
commands, quiescence-based reads, and failure never being silently
converted into success.
"""

import collections
import os
import threading
import time
import unittest

from asha_manager.bluetooth.bluetoothctl.pool import BluetoothctlPool
from asha_manager.process.persistent import PersistentProcess

MAC = "0A:0B:0C:0D:0E:10"


class _Logger:
    def __init__(self):
        self.records = []

    def debug(self, msg, *args):
        self.records.append(("DEBUG", msg % args if args else msg))

    def warning(self, msg, *args):
        self.records.append(("WARNING", msg % args if args else msg))

    def error(self, msg, *args):
        self.records.append(("ERROR", msg % args if args else msg))

    def info(self, msg, *args):
        self.records.append(("INFO", msg % args if args else msg))

    def find(self, needle):
        return [m for lvl, m in self.records if needle in m]


class _FakeProc:
    """Stands in for a pooled PersistentProcess: send_quiet() consumes
    a scripted list of responses and records every command."""

    def __init__(self, responses=(), default=""):
        self._responses = list(responses)
        self._default = default
        self.calls = []
        self.closed = False

    def send_quiet(self, cmd, settle, cap):
        self.calls.append(cmd)
        if self._responses:
            return self._responses.pop(0)
        return self._default

    def close(self):
        self.closed = True

    @property
    def commands(self):
        return self.calls


def _make_pool(fake):
    pool = BluetoothctlPool.__new__(BluetoothctlPool)
    pool._lock = threading.Lock()
    pool._pool = collections.deque([fake])
    pool._max = 3
    pool._closing = False
    pool._bt_cmd = ["bluetoothctl"]
    pool.config = None
    pool.logger = _Logger()
    pool._stop_event = None
    pool._gatt_timeout = 5.0
    return pool


class TestTrustAndPairStateAwareness(unittest.TestCase):
    _INFO_ALL_YES = (
        "Device %s\n"
        "  Paired: yes\n"
        "  Bonded: yes\n"
        "  Trusted: yes\n"
        "  Connected: yes\n" % MAC
    )

    def test_already_paired_bonded_trusted_skips_pair_and_trust(self):
        """Requirement 1/2: an already paired+bonded+trusted device must
        NOT receive `pair` (which would remove and recreate the
        bonding) or `trust`."""
        fake = _FakeProc(responses=[self._INFO_ALL_YES])
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        self.assertEqual(fake.commands, ["info %s" % MAC])
        self.assertFalse(fake.closed, "responsive process must return to the pool")
        self.assertEqual(len(pool._pool), 1)
        self.assertTrue(pool.logger.find("pair skipped: already paired/bonded"))
        self.assertTrue(pool.logger.find("trust skipped: already trusted"))

    def test_unpaired_device_receives_pair(self):
        """Requirement 3: a genuinely unpaired device does get `pair`."""
        info = ("Device %s\n  Paired: no\n  Bonded: no\n  Trusted: no\n" % MAC)
        fake = _FakeProc(responses=[info, "Pairing successful\n"])
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        self.assertIn("pair %s" % MAC, fake.commands)

    def test_untrusted_paired_device_receives_trust_but_not_pair(self):
        """Requirement 4: paired but untrusted -> trust only, no re-pair."""
        info = ("Device %s\n  Paired: yes\n  Bonded: yes\n  Trusted: no\n" % MAC)
        fake = _FakeProc(responses=[info, "[CHG] Trusted: yes\n"])
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        self.assertNotIn("pair %s" % MAC, fake.commands)
        self.assertIn("trust %s" % MAC, fake.commands)

    def test_bonded_but_unpaired_marker_skips_pair(self):
        """Bonded: yes alone is sufficient to skip `pair` (bonded implies
        a long-term key exists; re-pairing would destroy it)."""
        info = ("Device %s\n  Paired: no\n  Bonded: yes\n  Trusted: yes\n" % MAC)
        fake = _FakeProc(responses=[info])
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        self.assertNotIn("pair %s" % MAC, fake.commands)

    def test_invalid_mac_rejected_without_any_command(self):
        fake = _FakeProc(responses=[])
        pool = _make_pool(fake)

        pool.trust_and_pair("not-a-mac")

        self.assertEqual(fake.commands, [])
        self.assertTrue(pool.logger.find("Rejected trust/pair"))


class TestControllerStatePreCheck(unittest.TestCase):
    _SHOW_ALL_OFF = (
        "Controller XX\n  Discoverable: no\n  Pairable: no\n"
    )

    def test_already_off_skips_both_toggles(self):
        """Requirement 3: when the controller is already
        non-discoverable and non-pairable, no state-change commands are
        issued at all."""
        fake = _FakeProc(responses=[self._SHOW_ALL_OFF])
        pool = _make_pool(fake)

        pool.disable_discoverable_pairable()

        self.assertEqual(fake.commands, ["show"])
        self.assertFalse(fake.closed)
        self.assertTrue(pool.logger.find("discoverable off skipped: already off"))
        self.assertTrue(pool.logger.find("pairable off skipped: already off"))

    def test_discoverable_on_is_turned_off(self):
        show = "Controller XX\n  Discoverable: yes\n  Pairable: no\n"
        fake = _FakeProc(responses=[show, "[CHG] Discoverable: no\n"])
        pool = _make_pool(fake)

        pool.disable_discoverable_pairable()

        self.assertIn("discoverable off", fake.commands)
        self.assertNotIn("pairable off", fake.commands)

    def test_pairable_on_is_turned_off(self):
        show = "Controller XX\n  Discoverable: no\n  Pairable: yes\n"
        fake = _FakeProc(responses=[show, "[CHG] Pairable: no\n"])
        pool = _make_pool(fake)

        pool.disable_discoverable_pairable()

        self.assertIn("pairable off", fake.commands)
        self.assertNotIn("discoverable off", fake.commands)


class TestHousekeepingFailureHandling(unittest.TestCase):
    """Requirement 5/6: a genuine non-response is a failure -- the
    process is retired, a warning is logged, and nothing pretends the
    operation succeeded."""

    def test_unresponsive_info_retires_process(self):
        fake = _FakeProc(responses=[""])  # query itself gets no response
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        self.assertTrue(fake.closed, "unresponsive process must NOT return to the pool")
        self.assertEqual(len(pool._pool), 0)
        self.assertTrue(pool.logger.find("Trust/pair failed"))
        self.assertTrue(pool.logger.find("completed=False"))

    def test_failed_trust_command_retires_process(self):
        info = ("Device %s\n  Paired: no\n  Bonded: no\n  Trusted: no\n" % MAC)
        fake = _FakeProc(responses=[info, ""])  # pair command: no response
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        self.assertTrue(fake.closed)
        self.assertTrue(pool.logger.find("pair %s produced no response" % MAC))

    def test_failed_controller_toggle_retires_process(self):
        show = "Controller XX\n  Discoverable: yes\n  Pairable: yes\n"
        fake = _FakeProc(responses=[show, "", ""])  # both toggles silent
        pool = _make_pool(fake)

        pool.disable_discoverable_pairable()

        self.assertTrue(fake.closed)
        self.assertTrue(pool.logger.find("Disabling discoverable/pairable failed"))

    def test_timeout_cap_is_not_shortened(self):
        """The quiescence read is capped by the existing GATT timeout;
        the cap must be passed through verbatim (no arbitrary
        shortening to hide delays)."""
        info = "Device %s\n  Paired: yes\n  Bonded: yes\n  Trusted: yes\n" % MAC
        fake = _FakeProc(responses=[info])
        pool = _make_pool(fake)

        pool.trust_and_pair(MAC)

        # _hk passes cap=self._gatt_timeout to send_quiet; the fake
        # records only cmd, so assert via the debug trace line instead.
        trace = pool.logger.find("[BTCTL-TIMING] op=query_device_state")
        self.assertEqual(len(trace), 1)
        self.assertIn("timeout_cap=5.000", trace[0])
        self.assertIn("spawned_subprocess=False", trace[0])
        self.assertIn("completed=True", trace[0])


class TestWaitServicesResolved(unittest.TestCase):
    """Requirement 8: ServicesResolved is awaited (state-driven poll)
    before ASHA startup; the wait is bounded and never blocks forever."""

    def test_resolved_observed_after_polls(self):
        responses = ["ServicesResolved: no\n", "ServicesResolved: yes\n"]
        fake = _FakeProc(responses=responses)
        pool = _make_pool(fake)

        resolved = pool.wait_services_resolved(MAC, timeout=5.0)

        self.assertTrue(resolved)
        self.assertEqual(fake.commands, ["info %s" % MAC] * 2)
        self.assertFalse(fake.closed)

    def test_unresolved_within_cap_returns_false_and_warns(self):
        fake = _FakeProc(default="ServicesResolved: no\n")
        pool = _make_pool(fake)
        t0 = time.monotonic()

        resolved = pool.wait_services_resolved(MAC, timeout=0.4)

        self.assertFalse(resolved)
        self.assertLess(time.monotonic() - t0, 3.0, "wait must be bounded")
        self.assertTrue(pool.logger.find("ServicesResolved not observed"))


class TestReadUntilQuiet(unittest.TestCase):
    """Unit tests for the new quiescence-based read primitive that
    replaced full-timeout marker-less sends."""

    def _make_reader(self, pipe_r):
        proc = PersistentProcess.__new__(PersistentProcess)
        proc._stdout_fd = pipe_r
        proc._stop_event = None
        proc._select_timeout = 0.05
        proc._read_buf = ""
        proc._read_buf_size = 4096
        proc._max_lines = 200
        return proc

    def test_returns_at_quiescence_not_at_cap(self):
        """Data followed by silence: returns ~settle seconds after the
        last byte, far below the cap."""
        pipe_r, pipe_w = os.pipe()
        self.addCleanup(os.close, pipe_r)
        self.addCleanup(os.close, pipe_w)
        os.write(pipe_w, b"line one\nline two\n")
        proc = self._make_reader(pipe_r)

        t0 = time.monotonic()
        out = proc._read_until_quiet(settle=0.15, cap=10.0)
        dur = time.monotonic() - t0

        self.assertIn("line one", out)
        self.assertIn("line two", out)
        self.assertLess(dur, 2.0, "must return at quiescence, not at the 10 s cap")
        self.assertGreaterEqual(dur, 0.1)

    def test_silence_returns_after_settle(self):
        """No data at all: quiescence is satisfied after `settle`
        seconds and the read returns empty ('unresponsive', never
        success) -- far below the cap."""
        pipe_r, pipe_w = os.pipe()
        self.addCleanup(os.close, pipe_r)
        self.addCleanup(os.close, pipe_w)
        proc = self._make_reader(pipe_r)

        t0 = time.monotonic()
        out = proc._read_until_quiet(settle=0.1, cap=10.0)
        dur = time.monotonic() - t0

        self.assertEqual(out, "")
        self.assertGreaterEqual(dur, 0.08)
        self.assertLess(dur, 2.0)

    def test_cap_bounds_continuous_trickle(self):
        """Data that keeps arriving resets the quiescence clock, so the
        read is cut off by the hard cap -- this is what a genuinely hung
        BlueZ with a trickling process looks like; the cap role is
        unchanged from the old full-timeout behavior."""
        pipe_r, pipe_w = os.pipe()
        self.addCleanup(os.close, pipe_r)
        self.addCleanup(os.close, pipe_w)
        stop = []

        def writer():
            while not stop:
                try:
                    os.write(pipe_w, b"tick\n")
                except OSError:
                    break
                time.sleep(0.05)

        t = threading.Thread(target=writer, daemon=True)
        t.start()
        proc = self._make_reader(pipe_r)
        t0 = time.monotonic()
        out = proc._read_until_quiet(settle=0.4, cap=0.6)
        stop.append(True)

        self.assertIn("tick", out)
        self.assertLess(time.monotonic() - t0, 3.0,
                        "cap must bound the wait despite continuous output")


if __name__ == "__main__":
    unittest.main()
