#!/usr/bin/env python3
"""Regression tests for the discovery -> connection startup path.

These cover the refactor regression in which the modular application
started Bluetooth and the event loop but never initiated any device
discovery or connection attempt.

Two independent defects are covered:

  1. BluetoothScanner ran EITHER the known-device enumeration poll (D-Bus
     backend) OR the `bluetoothctl scan on` line parser, never both.  With
     BT.USE_DBUS false -- the default -- only the line parser ran, and a
     device already known to BlueZ (paired/trusted hearing aid) never
     emits a fresh [NEW] line, so BluetoothConnector.handle_device_found
     was never reached.  The monolith polled `bluetoothctl devices` from
     its main loop in addition to parsing scan lines.

  2. BluetoothScanner recorded a mac in its de-duplication set BEFORE
     applying the device-name filter.  APP.PROCESSED_TTL defaults to 0
     (entries never expire), so a device first seen without a resolved
     name -- `[NEW] Device AA:BB:.. AA-BB-..`, which bluetoothctl emits
     before `[CHG] Device AA:BB:.. Name: <name>` -- was discarded
     permanently.  The monolith filtered first and only then recorded.

The headless tests below also assert that ASHA_APP_PRIMARY_ONLY (the
environment variable used in the original reproducer) narrows which
devices are CONNECTED without disabling discovery itself.
"""
import json
import os
import re
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.scanner import BluetoothScanner
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import ScannerSettings

PRIMARY_MAC = "AA:BB:CC:DD:EE:01"
PRIMARY_NAME = "My Hearing Device"
SECONDARY_MAC = "AA:BB:CC:DD:EE:02"
SECONDARY_NAME = "R-Phonak hearing aid"


class _Logger:
    """Recording logger; also satisfies the `dev` method the connector uses."""

    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a, **k):
        self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec("debug", msg, *a, **k)

    def info(self, msg, *a, **k):
        self._rec("info", msg, *a, **k)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a, **k)

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a, **k)

    def dev(self, msg, *a, **k):
        self._rec("dev", msg, *a, **k)


class _ScanContext:
    """Minimal stand-in for the SimpleNamespace BluetoothManager builds."""

    event_bus = None
    re_new = re.compile(DEFAULTS["REGEX"]["NEW_PATTERN"])
    re_chg = re.compile(DEFAULTS["REGEX"]["CHG_PATTERN"])
    re_device = re.compile(DEFAULTS["REGEX"]["DEVICE_PATTERN"])


class _EnumerationOnlyBackend:
    """Backend that knows about devices but emits no scan lines.

    Models a BlueZ that has the hearing aids paired and trusted: they are
    listed by `bluetoothctl devices`, but `scan on` does not re-announce
    them with a [NEW] line.
    """

    def __init__(self, devices):
        self._devices = dict(devices)
        self.scan_devices_calls = 0
        self._lock = threading.Lock()

    def scan_devices(self):
        with self._lock:
            self.scan_devices_calls += 1
            return dict(self._devices)


def _scanner_settings(**overrides):
    base = dict(
        dbus_poll_interval=2.0,
        scan_command="scan on",
        restart_delay=0.05,
        processed_ttl=DEFAULTS["APP"]["PROCESSED_TTL"],
        connect_worker_pool_size=2,
        use_dbus=False,
        bluetoothctl_cmd=["/nonexistent/bluetoothctl"],
        max_processed_size=1000,
        join_timeout=5.0,
        select_timeout=0.05,
        read_buf_size=4096,
        proc_wait_timeout=1.0,
        poll_interval=0.05,
    )
    base.update(overrides)
    return ScannerSettings(**base)


def _make_scanner(backend, callback, primary=None, secondary=None, **overrides):
    scanner = BluetoothScanner(
        _scanner_settings(**overrides),
        _ScanContext(),
        backend,
        primary if primary is not None else [PRIMARY_NAME],
        secondary if secondary is not None else [SECONDARY_NAME],
        _Logger(),
    )
    scanner.set_device_callback(callback)
    return scanner


def _wait_for(predicate, timeout=5.0, interval=0.02):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return predicate()


class TestScannerEnumerationTrigger(unittest.TestCase):
    """The regression: discovery must not depend on [NEW] scan lines."""

    def test_enumeration_poll_runs_on_bluetoothctl_path(self):
        """Core regression.

        With BT.USE_DBUS false and no scan lines whatsoever, a device the
        backend already knows about must still reach the device callback.
        Before the fix the scanner only parsed `scan on` output on this
        path, so this test hangs at zero dispatches -- exactly the
        reported symptom.
        """
        backend = _EnumerationOnlyBackend({PRIMARY_MAC: PRIMARY_NAME})
        seen = []
        scanner = _make_scanner(backend, lambda m, n: seen.append((m, n)) or True)
        scanner.start()
        try:
            self.assertTrue(
                _wait_for(lambda: seen),
                "known device was never dispatched: enumeration poll did not run "
                "on the bluetoothctl path",
            )
        finally:
            scanner.stop()
        self.assertEqual(seen[0], (PRIMARY_MAC, PRIMARY_NAME))
        self.assertGreater(backend.scan_devices_calls, 0)

    def test_enumeration_poll_dispatches_each_device_once(self):
        """The poll repeats; de-duplication must still hold."""
        backend = _EnumerationOnlyBackend(
            {PRIMARY_MAC: PRIMARY_NAME, SECONDARY_MAC: SECONDARY_NAME}
        )
        seen = []
        scanner = _make_scanner(backend, lambda m, n: seen.append((m, n)) or True)
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: len(seen) >= 2))
            # Let several further poll cycles elapse.
            time.sleep(0.4)
        finally:
            scanner.stop()
        self.assertEqual(sorted(seen), sorted([(PRIMARY_MAC, PRIMARY_NAME),
                                               (SECONDARY_MAC, SECONDARY_NAME)]))
        self.assertGreater(backend.scan_devices_calls, 2,
                           "poll should run repeatedly, not once")

    def test_unmatched_device_is_never_dispatched(self):
        backend = _EnumerationOnlyBackend({"11:22:33:44:55:66": "Some Random Speaker"})
        seen = []
        scanner = _make_scanner(backend, lambda m, n: seen.append((m, n)) or True)
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: backend.scan_devices_calls > 2))
        finally:
            scanner.stop()
        self.assertEqual(seen, [], "non-matching device must not be dispatched")

    def test_stop_joins_both_worker_threads(self):
        backend = _EnumerationOnlyBackend({PRIMARY_MAC: PRIMARY_NAME})
        scanner = _make_scanner(backend, lambda m, n: True)
        scanner.start()
        self.assertIsNotNone(scanner._enumerate_thread)
        self.assertIsNotNone(scanner._scan_thread)
        enumerate_thread, scan_thread = scanner._enumerate_thread, scanner._scan_thread
        scanner.stop()
        self.assertFalse(enumerate_thread.is_alive(), "enumeration thread not joined")
        self.assertFalse(scan_thread.is_alive(), "scan-line thread not joined")

    def test_restart_after_stop_recreates_both_threads(self):
        """Partial restart calls scanner.start() again."""
        backend = _EnumerationOnlyBackend({PRIMARY_MAC: PRIMARY_NAME})
        seen = []
        scanner = _make_scanner(backend, lambda m, n: seen.append((m, n)) or True)
        scanner.start()
        self.assertTrue(_wait_for(lambda: seen))
        scanner.stop(permanent=False)
        scanner.clear_processed()
        seen.clear()
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: seen),
                            "enumeration poll did not resume after restart")
        finally:
            scanner.stop()


class TestScannerFilterBeforeDedup(unittest.TestCase):
    """Second regression: filter must be applied before de-duplication."""

    def test_late_resolved_name_is_still_dispatched(self):
        backend = _EnumerationOnlyBackend({})
        seen = []
        scanner = _make_scanner(backend, lambda m, n: seen.append((m, n)) or True)
        # bluetoothctl announces the device before BlueZ resolves its name,
        # then follows up with the name.
        scanner._process_scan_line(f"[NEW] Device {PRIMARY_MAC} AA-BB-CC-DD-EE-01")
        scanner._process_scan_line(f"[CHG] Device {PRIMARY_MAC} Name: {PRIMARY_NAME}")
        self.assertTrue(_wait_for(lambda: seen, timeout=2.0),
                        "device whose name resolved late was permanently discarded")
        self.assertEqual(seen[0], (PRIMARY_MAC, PRIMARY_NAME))
        scanner.stop()

    def test_unmatched_line_does_not_poison_processed_set(self):
        backend = _EnumerationOnlyBackend({})
        scanner = _make_scanner(backend, lambda m, n: True)
        scanner._process_scan_line(f"[NEW] Device {PRIMARY_MAC} AA-BB-CC-DD-EE-01")
        self.assertNotIn(PRIMARY_MAC, scanner._processed,
                         "a non-matching sighting must not reserve the mac")
        scanner.stop()

    def test_processed_ttl_default_is_permanent(self):
        """Documents why ordering matters: entries never expire by default."""
        self.assertEqual(DEFAULTS["APP"]["PROCESSED_TTL"], 0.0)


class TestScannerRetryOnFailedAttempt(unittest.TestCase):
    """A failed attempt must be retried, as the monolith did via
    processed_devices.discard(mac) on every failure path."""

    def test_failed_callback_is_retried_on_next_pass(self):
        backend = _EnumerationOnlyBackend({PRIMARY_MAC: PRIMARY_NAME})
        calls = []

        def callback(mac, name):
            calls.append((mac, name))
            return False  # connection did not succeed

        scanner = _make_scanner(backend, callback)
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: len(calls) >= 3, timeout=5.0),
                            "failed attempt was never retried")
        finally:
            scanner.stop()

    def test_successful_callback_is_not_resubmitted(self):
        backend = _EnumerationOnlyBackend({PRIMARY_MAC: PRIMARY_NAME})
        calls = []

        def callback(mac, name):
            calls.append((mac, name))
            return True  # connected

        scanner = _make_scanner(backend, callback)
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: calls))
            time.sleep(0.4)  # several further poll cycles
        finally:
            scanner.stop()
        self.assertEqual(len(calls), 1, "connected device must not be re-submitted")

    def test_raising_callback_is_retried_and_logged(self):
        backend = _EnumerationOnlyBackend({PRIMARY_MAC: PRIMARY_NAME})
        calls = []

        def callback(mac, name):
            calls.append(mac)
            raise RuntimeError("boom")

        scanner = _make_scanner(backend, callback)
        scanner.start()
        try:
            self.assertTrue(_wait_for(lambda: len(calls) >= 2, timeout=5.0))
        finally:
            scanner.stop()
        self.assertTrue(
            any(level == "error" for level, _ in scanner.logger.records),
            "callback exception must be logged, not swallowed silently")


# ---------------------------------------------------------------------
# Headless (--no-gtk-ui) integration, driven through the real Bootstrap
# ---------------------------------------------------------------------

class _FakePersistentProcess:
    """Stand-in for the bluetoothctl worker processes the pool spawns."""

    def __init__(self, *args, **kwargs):
        self.closed = False

    def send(self, *a, **k):
        return ""

    def close(self, *a, **k):
        self.closed = True

    def is_alive(self):
        return not self.closed

    def health(self):
        return {"alive": not self.closed}


def _fake_bluetoothctl(devices, connected, connect_log):
    """Return a cached_cmd replacement backed by an in-memory BlueZ."""

    def _cmd(cmd, ttl=None, timeout=None, cmd_settings=None):
        args = [str(c) for c in cmd]
        if len(args) < 2:
            return ""
        verb = args[1]
        if verb == "devices":
            return "\n".join(f"Device {m} {n}" for m, n in devices.items())
        if verb == "connect":
            mac = args[2]
            connect_log.append(mac)
            connected.add(mac)
            return "Connection successful"
        if verb == "info":
            return "Connected: yes" if args[2] in connected else "Connected: no"
        if verb == "show":
            return "Controller 00:11:22:33:44:55\n\tPowered: yes"
        return ""

    return _cmd


class TestHeadlessPrimaryOnlyStartup(unittest.TestCase):
    """`--no-gtk-ui` with ASHA_APP_PRIMARY_ONLY=true must start the
    discovery/connection machinery, not just Bluetooth and the loop."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        cfg = {
            "APP": {
                "PRIMARY_DEVICES": [PRIMARY_NAME],
                "SECONDARY_DEVICES": [SECONDARY_NAME],
                "MAX_DEVICES": 2,
            },
            "BLACKLIST": [],
            "AUDIO": {"ENABLED": False},
            "GTK": {"ENABLED": False},
            "PERSIST": {"LATENCIES_ENABLED": False},
        }
        self.config_path = os.path.join(self._tmp.name, "config.json")
        with open(self.config_path, "w") as f:
            json.dump(cfg, f)

        self._env_backup = {}
        for key, value in {
            "ASHA_APP_PRIMARY_ONLY": "true",
            "ASHA_SCAN_POLL_INTERVAL": "0.1",
            "ASHA_SCAN_RESTART_DELAY": "0.05",
            "ASHA_LOCK_DIR": os.path.join(self._tmp.name, "lock"),
        }.items():
            self._env_backup[key] = os.environ.get(key)
            os.environ[key] = value
        self.addCleanup(self._restore_env)

        self.connect_log = []
        self.connected = set()
        self.devices = {PRIMARY_MAC: PRIMARY_NAME, SECONDARY_MAC: SECONDARY_NAME}

    def _restore_env(self):
        for key, value in self._env_backup.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value

    def _build(self):
        from asha_manager.cli import build_cli_parser
        from asha_manager.app.wiring import Bootstrap

        fake_cmd = _fake_bluetoothctl(self.devices, self.connected, self.connect_log)
        patches = [
            patch("asha_manager.bluetooth.bluetoothctl.pool.PersistentProcess",
                  _FakePersistentProcess),
            patch("asha_manager.bluetooth.cache.cached_cmd", fake_cmd),
            patch("asha_manager.bluetooth.connector.cached_cmd", fake_cmd),
            patch("asha_manager.bluetooth.backend.bluetoothctl.cached_cmd", fake_cmd),
            patch("asha_manager.bluetooth.manager.cached_cmd", fake_cmd),
            patch("asha_manager.bluetooth.connector.read_device_property_bool", return_value=None),
        ]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)

        parser = build_cli_parser()
        args = parser.parse_args([
            "--no-gtk-ui", "--no-audio-combiner", "--no-persist-latencies",
            "--disable-advertisement", "--config", self.config_path,
        ])
        services = Bootstrap.create(args)
        bluetooth = services.get("bluetooth")
        from scanner_subprocess import command
        bluetooth.scanner._bt_cmd = command()
        bluetooth.scanner._scan_wrapper_cmd = []
        bluetooth.scanner._scan_wrapper_unavailable = True

        # Neutralise the post-connect tail: it is covered by its own
        # tests and would otherwise drive the real pool.
        bluetooth.backend.pool.trust_and_pair = lambda mac: None
        bluetooth.backend.pool.disable_discoverable_pairable = lambda: None
        bluetooth.asha_monitor.start = lambda: None
        bluetooth.connector._run_post_connect_tail = lambda *a, **k: None
        return services, bluetooth

    @staticmethod
    def _shutdown(services, bluetooth):
        """Stop in the same order Application.shutdown() does, and let any
        in-flight connect worker drain before the event loop goes away."""
        bluetooth.begin_shutdown()
        bluetooth.stop()
        # Drain real scanner dispatch before stopping its async loop. No timing
        # sleep: a slow host must not leave a worker using torn-down fixtures.
        bluetooth.scanner._connect_pool.shutdown(wait=True, cancel_futures=True)
        services.get("async_manager").stop()

    def test_headless_run_starts_discovery_and_connects_primary(self):
        services, bluetooth = self._build()
        device_manager = services.get("device_manager")
        services.get("async_manager").start()

        # Exactly what Application.run() calls after initialize_bluetooth().
        bluetooth.start()
        try:
            connected = _wait_for(
                lambda: device_manager.primary_count() >= 1, timeout=10.0)
        finally:
            self._shutdown(services, bluetooth)

        self.assertTrue(
            connected,
            "headless startup made no connection attempt; connect log=%r"
            % (self.connect_log,))
        self.assertIn(PRIMARY_MAC, self.connect_log)

    def test_primary_only_filters_connection_not_discovery(self):
        services, bluetooth = self._build()
        device_manager = services.get("device_manager")
        services.get("async_manager").start()

        bluetooth.start()
        try:
            connected = _wait_for(
                lambda: device_manager.primary_count() >= 1, timeout=10.0)
            time.sleep(0.4)  # further poll cycles, in case the filter leaks
        finally:
            self._shutdown(services, bluetooth)

        self.assertTrue(connected, "primary was not connected under PRIMARY_ONLY")
        self.assertEqual(bluetooth.connect_context.mode_override, "primary_only")
        # Discovery itself must not be gated by PRIMARY_ONLY: the backend
        # enumerated both devices and the scanner dispatched both.
        self.assertIn(PRIMARY_MAC, self.connect_log)
        self.assertNotIn(SECONDARY_MAC, self.connect_log,
                         "PRIMARY_ONLY must reject the secondary at the "
                         "connection decision")
        self.assertEqual(device_manager.secondary_count(), 0)

    def test_headless_mode_registers_no_gtk_manager(self):
        services, _ = self._build()
        self.assertFalse(services.has("gtk_manager"),
                         "--no-gtk-ui must not register a GTK manager")

    def test_scanner_enumeration_thread_is_started_by_manager(self):
        """Guards the wiring: BluetoothManager.start() must start the poll."""
        # No devices: this test is about the thread existing, not about
        # connecting, and a connect worker still in flight at teardown
        # would race the event loop being stopped.
        self.devices.clear()
        services, bluetooth = self._build()
        services.get("async_manager").start()
        bluetooth.start()
        try:
            self.assertIsNotNone(bluetooth.scanner._enumerate_thread)
            self.assertTrue(bluetooth.scanner._enumerate_thread.is_alive())
        finally:
            self._shutdown(services, bluetooth)


if __name__ == "__main__":
    unittest.main(verbosity=2)
