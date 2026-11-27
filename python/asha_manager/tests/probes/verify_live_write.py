
#!/usr/bin/env python3
"""Run asha_manager's REAL production GATT write path against the live bus.

Unlike a hand-built WriteValue script, this executes the actual production
methods with NO hardcoded characteristic path and NO hand-built payload:

  BluezDBusInterface.resolve_characteristic_path()
      MAC -> Device1.Address match -> GattCharacteristic1.UUID match
      (one GetManagedObjects round-trip; ownership chain checked)
  BluezDBusInterface.gatt_write()
      value conversion ("0xff" -> bytearray([0xFF])), characteristic
      cache, then _write_gatt_value():
          WriteValue(dbus.Array(bytearray([0xFF]), signature="y"), {})

The DbusProxy thread wrapper is bypassed deliberately -- it is a pure
request-queue passthrough (verified separately by
tests/test_gatt_write_dbus_transaction.py::TestDbusProxyWrapper).

Usage (on the machine, from the asha_manager repository root, with the
hearing aid connected):

    python3 verify_live_write.py                 # defaults: 0A:0B:0C:0D:0E:41
                                                 # 00e4ca9e-ab14-41e4-8823-f9e70c7e91df
                                                 # 0xff
    python3 verify_live_write.py MAC UUID HEX    # override any of them

python-dbus must be importable (the same session where your manual
script worked).
"""
import logging
import os
import sys

# project root (three levels above asha_manager/tests/probes/)
sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', '..')))

import dbus  # noqa: F401, E402  -- hard dependency of the production backend

from asha_manager.bluetooth.backend.dbus import BluezDBusInterface  # noqa: E402

# LIVE-EVIDENCE DEFAULTS (run of 2026-09-22 15:24 on the target machine):
# the aid's CURRENT Device1.Address is 0A:0B:0C:0D:0E:10, while BlueZ
# still exports the object under the ORIGINAL pairing's suffix
# /org/bluez/hci0/dev_0A_0B_0C_0D_0E_41.  Always pass the CURRENT
# address (what `scanner MATCH:` / `bluetoothctl devices` shows); the
# resolution logic maps it to the real (stale-suffixed) object path.
MAC = "0A:0B:0C:0D:0E:10"
UUID = "00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
VALUE = "0xff"


class _Config:
    """BluezDBusInterface.__init__ only needs .get() for
    DBUS.AD_MANAGER_IFACE, which the GATT write path never touches."""

    def get(self, key, type_hint, default, cli_key=None):
        return default


def main():
    mac = sys.argv[1] if len(sys.argv) > 1 else MAC
    uuid = sys.argv[2] if len(sys.argv) > 2 else UUID
    value = sys.argv[3] if len(sys.argv) > 3 else VALUE

    logging.basicConfig(level=logging.DEBUG,
                        format="%(asctime)s %(levelname)s %(message)s")
    logger = logging.getLogger("verify")

    iface = BluezDBusInterface(_Config(), logger)

    print(f"1) Resolving characteristic path for {mac} / {uuid} ...")
    path = iface.resolve_characteristic_path(mac, uuid)
    if not path:
        print("FAILED: no matching characteristic in the live BlueZ tree")
        return 2
    print(f"   resolved path: {path}")

    print(f"2) Executing production gatt_write(mac={mac!r}, uuid={uuid!r}, "
          f"value={value!r}) ...")
    ok = iface.gatt_write(mac, uuid, value)
    print(f"3) gatt_write returned: {ok}")
    print(f"   cached characteristic for {(mac.lower(), uuid.lower())}: "
          f"{iface._char_paths.get((mac.lower(), uuid.lower()))}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
