"""Canonical effective-volume resolution for the Bluetooth subsystem.

B6 consolidation history: the selection semantics below are exactly the
pre-B6 ones shared by the GattManager, BluetoothConnector and
SecondaryReconnectionManager call paths (each keeps its own thin method for
signature stability; see tests/test_effective_volume_consolidation.py):

  * ``"secondary"`` selects the secondary default, anything else falls to
    the else-branch and selects the primary default;
  * loudness short-circuits to the selected default BEFORE any
    device_manager dereference;
  * otherwise the live lookup is ``device_manager.get_vol(mac, default)``.

No device_manager=None guard lives here on purpose: the gatt/connector
paths historically dereference unconditionally (None raises
AttributeError) and reconnect keeps its own reconnect-specific
guard-first wrapper, so every caller's pre-B6 fallback/exception
behavior is preserved exactly.

Ownership note (architecture remediation): this policy used to live in
``bluetooth/connector.py``, which forced ``gatt_manager`` (and the module
identity pins in the consolidation tests) to import the whole heavyweight
connector module for one pure function.  The function is subsystem policy
shared by three services, so it is owned here, in a neutral
bluetooth-subsystem module; the previous import paths keep working through
deliberate re-exports in ``connector.py``.
"""


def _effective_volume(mac, dtype, *, primary_value, secondary_value,
                      loudness, device_manager):
    default = secondary_value if dtype == "secondary" else primary_value
    if loudness:
        return default
    return device_manager.get_vol(mac, default)
