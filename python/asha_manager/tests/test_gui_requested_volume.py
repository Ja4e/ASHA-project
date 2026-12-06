#!/usr/bin/env python3
"""The GATT trigger volume follows the last GUI (GTK)-requested volume.

Field direction (2026-10-16): "Update the GATT trigger volume to use the
last requested volume by GUI GTK ... with this [hex_to_volume] to feed
into that ASHA on the second session, and also update that GATT Trigger
volume with the updated HEX so they are consistent what user requested
through GTK UI."

Pinned here:

  * hex_to_volume is the exact inverse of the sink's own two's-complement
    encoding (unsigned_byte = signed_volume & 0xFF), including the three
    field-given examples (0x80 -> -128, 0xC0 -> -64, 0xFF -> -1).
  * RequestedVolumeState records the GTK request (ManualGattTrigger),
    normalizes the byte, ignores junk, never raises.
  * the automatic trigger's poke (AshaMonitor.perform_gatt_operations)
    writes the requested byte for BOTH device roles; the UUID selection
    and the no-request configured behavior are unchanged.
  * the next sink launch (AshaProcessManager.start, in
    test_asha_launch_command_profile.py) feeds the requested byte as
    --volume converted with hex_to_volume; the running sink is never
    adjusted, so the first launch keeps the configured value.
  * the composition root wires ONE holder to all three consumers
    (source-level pins, same convention as the lifecycle abort-check
    pins).
"""
import inspect
import subprocess
import threading
import unittest
from types import SimpleNamespace

from asha_manager.core.requested_volume import RequestedVolumeState, hex_to_volume

from test_gatt_trigger_session import MAC, MAC2, NAME, _make_monitor


def _poke_script(test, monitor, mac, name, dtype):
    """Run one poke with a fake bluetoothctl and return the stdin script
    (TestGattOperationHonesty stub convention)."""
    import asha_manager.bluetooth.asha_monitor as asha_monitor_mod
    captured = {}

    def fake_run(argv, **kw):
        captured["input"] = kw.get("input")
        return SimpleNamespace(returncode=0,
                               stdout="Connection successful\nAttribute written\n",
                               stderr="")

    stub = SimpleNamespace(run=fake_run, TimeoutExpired=subprocess.TimeoutExpired)
    real = asha_monitor_mod.subprocess
    asha_monitor_mod.subprocess = stub
    test.addCleanup(setattr, asha_monitor_mod, "subprocess", real)
    monitor.perform_gatt_operations(mac, name, dtype)
    return captured.get("input", "")


class TestHexToVolume(unittest.TestCase):
    """The user-provided conversion, pinned against the sink's own encoding."""

    def test_field_examples(self):
        self.assertEqual(hex_to_volume('0x80'), -128)
        self.assertEqual(hex_to_volume('0xC0'), -64)
        self.assertEqual(hex_to_volume('0xFF'), -1)

    def test_edges_and_case(self):
        self.assertEqual(hex_to_volume('0x00'), 0)
        self.assertEqual(hex_to_volume('0x7F'), 127)
        self.assertEqual(hex_to_volume('c0'), -64)   # lowercase
        self.assertEqual(hex_to_volume('C0'), -64)   # bare byte (int(_, 16))

    def test_inverse_of_sink_encoding_for_every_byte(self):
        # ASHA.SINK_VOLUME annotation: unsigned_byte = signed_volume & 0xFF.
        for unsigned in range(256):
            signed = hex_to_volume('0x%02X' % unsigned)
            self.assertTrue(-128 <= signed <= 127)
            self.assertEqual(unsigned, signed & 0xFF)


class TestRequestedVolumeState(unittest.TestCase):
    """The holder: request recorded, normalized, junk ignored, never raises."""

    def test_record_normalizes_and_replaces(self):
        holder = RequestedVolumeState()
        self.assertIsNone(holder.volume())
        self.assertIsNone(holder.signed_volume())
        self.assertTrue(holder.record('c0'))
        self.assertEqual(holder.volume(), '0xC0')
        self.assertEqual(holder.signed_volume(), -64)
        self.assertTrue(holder.record('0Xff'))  # last request wins
        self.assertEqual(holder.volume(), '0xFF')
        self.assertEqual(holder.signed_volume(), -1)

    def test_invalid_requests_are_ignored(self):
        holder = RequestedVolumeState()
        holder.record('0xC0')
        for junk in ('', '   ', '0x123', '12345', 'zz', '0x', '0xC', 5, None,
                     ['0xC0'], object()):
            with self.subTest(junk=junk):
                self.assertFalse(holder.record(junk))
        self.assertEqual(holder.volume(), '0xC0')

    def test_clear(self):
        holder = RequestedVolumeState()
        holder.record('0xC0')
        holder.clear()
        self.assertIsNone(holder.volume())
        self.assertIsNone(holder.signed_volume())

    def test_concurrent_records_and_reads(self):
        holder = RequestedVolumeState()
        errors = []

        def writer(byte):
            for _ in range(200):
                holder.record('0x%02X' % byte)

        def reader():
            for _ in range(200):
                value = holder.volume()
                if value is not None:
                    try:
                        hex_to_volume(value)
                    except Exception as exc:  # any read must stay decodable
                        errors.append(exc)

        threads = [threading.Thread(target=writer, args=(0xC0,))
                   for _ in range(3)] + [threading.Thread(target=reader)
                                         for _ in range(3)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        self.assertEqual(holder.volume(), '0xC0')


class TestTriggerUsesRequestedVolume(unittest.TestCase):
    """The automatic trigger pokes the last GUI-requested byte."""

    def _monitor(self, devices=None):
        monitor, logger = _make_monitor(devices=devices)
        holder = RequestedVolumeState()
        monitor._requested_volume = holder
        return monitor, logger, holder

    def test_primary_poke_uses_requested_byte(self):
        monitor, logger, holder = self._monitor()
        holder.record('0x99')
        script = _poke_script(self, monitor, MAC, NAME, "primary")
        self.assertIn('gatt.write 0x99', script)
        self.assertNotIn('gatt.write 0xDF', script)
        self.assertTrue(logger.find(
            "last GUI-requested 0x99 overrides configured automatic 0xDF"))
        self.assertTrue(logger.find(
            "Starting GATT operations for %s with volume 0x99" % NAME))

    def test_secondary_keeps_uuid_and_uses_requested_byte(self):
        monitor, logger, holder = self._monitor(devices=[(MAC2, NAME, "secondary")])
        holder.record('0x99')
        script = _poke_script(self, monitor, MAC2, NAME, "secondary")
        self.assertIn('gatt.select-attribute 0xDF', script)  # volume_sec_id unchanged
        self.assertIn('gatt.write 0x99', script)

    def test_no_request_keeps_configured_byte(self):
        monitor, logger, holder = self._monitor()  # holder present but empty
        script = _poke_script(self, monitor, MAC, NAME, "primary")
        self.assertIn('gatt.write 0xDF', script)
        self.assertFalse(logger.find("last GUI-requested"))

    def test_without_holder_keeps_configured_byte(self):
        monitor, logger = _make_monitor()  # minimal wiring: no holder at all
        script = _poke_script(self, monitor, MAC, NAME, "primary")
        self.assertIn('gatt.write 0xDF', script)

    def test_rerecord_updates_the_next_poke(self):
        monitor, logger, holder = self._monitor()
        holder.record('0x99')
        self.assertIn('gatt.write 0x99', _poke_script(self, monitor, MAC, NAME, "primary"))
        holder.record('0x7F')  # a later GTK request replaces it
        self.assertIn('gatt.write 0x7F', _poke_script(self, monitor, MAC, NAME, "primary"))

    def test_invalid_record_attempt_never_changes_the_poke(self):
        monitor, logger, holder = self._monitor()
        holder.record('0xC0')
        holder.record('not-a-byte')  # GTK UI validates; holder is the backstop
        script = _poke_script(self, monitor, MAC, NAME, "primary")
        self.assertIn('gatt.write 0xC0', script)


class TestCompositionRootWiring(unittest.TestCase):
    """Source-level pins (lifecycle abort-check convention): ONE holder wired
    from the process stage to the manager, the monitor and the launcher."""

    def test_bootstrap_constructs_and_registers_the_holder(self):
        from asha_manager.app.wiring import Bootstrap
        src = inspect.getsource(Bootstrap._create_asha_process)
        # The holder is constructed from the registered ASHA.VOLUME_BYTE_*
        # settings carried by ProcessSettings (defaults = hex_to_volume).
        self.assertIn('RequestedVolumeState(', src)
        self.assertIn('base=process_settings.volume_byte_base', src)
        self.assertIn('sign_boundary=process_settings.volume_byte_sign_boundary', src)
        self.assertIn('modulus=process_settings.volume_byte_modulus', src)
        self.assertIn('byte_format=process_settings.volume_byte_format', src)
        self.assertIn('services.register("requested_volume", requested_volume)', src)
        self.assertIn('requested_volume=requested_volume', src)

    def test_bootstrap_hands_the_holder_to_the_bluetooth_manager(self):
        from asha_manager.app.wiring import Bootstrap
        src = inspect.getsource(Bootstrap._create_bluetooth_manager)
        self.assertIn('services.get("requested_volume")', src)

    def test_manager_records_manual_gatt_trigger_events(self):
        from asha_manager.bluetooth.manager import BluetoothManager
        src = inspect.getsource(BluetoothManager.register_events)
        self.assertIn('subscribe("ManualGattTrigger", _record_requested_volume)', src)

    def test_manager_passes_holder_to_monitor_and_keeps_attribute(self):
        from asha_manager.bluetooth.manager import BluetoothManager
        ctor = inspect.getsource(BluetoothManager.__init__)
        self.assertIn('requested_volume=requested_volume', ctor)
        self.assertIn('self.requested_volume = requested_volume', ctor)

    def test_recorded_request_flows_through_a_real_event_bus(self):
        # The exact subscription the manager registers, exercised end to end.
        from asha_manager.core.event_bus import EventBus
        from asha_manager.core.events import ManualGattTrigger
        holder = RequestedVolumeState()
        bus = EventBus()
        bus.subscribe("ManualGattTrigger", lambda e: holder.record(getattr(e, 'volume', '')))
        bus.publish(ManualGattTrigger(volume='0xC0', request_id=1))
        self.assertEqual(holder.signed_volume(), -64)
        bus.publish(ManualGattTrigger(volume='garbage', request_id=2))  # ignored
        self.assertEqual(holder.volume(), '0xC0')


if __name__ == "__main__":
    unittest.main(verbosity=2)
