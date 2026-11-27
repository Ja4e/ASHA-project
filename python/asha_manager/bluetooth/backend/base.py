
class BluetoothBackend:
    supports_gatt_read = False
    # Composite backends (a primary transport with an internal fallback
    # transport) set this True and accept the optional ``authorize``
    # parameter on write_characteristic: a callable returning False when
    # the caller's operation was invalidated while a slow primary attempt
    # was in flight.  Such a backend must consult it before starting a
    # write through ANY secondary/fallback transport, so an obsolete
    # operation never begins an external side effect through another
    # backend.  Callers pass ``authorize`` only when this flag is True;
    # single-transport backends keep the plain signature.
    supports_write_authorization = False

    def connect(self, mac: str) -> bool:
        raise NotImplementedError

    def disconnect(self, mac: str) -> None:
        raise NotImplementedError

    def remove(self, mac: str) -> None:
        raise NotImplementedError

    def is_connected(self, mac: str) -> bool:
        raise NotImplementedError

    def scan_devices(self) -> dict[str, str]:
        raise NotImplementedError

    def write_characteristic(self, mac: str, uuid: str, value: str, timeout: float= None,
                             authorize=None) -> bool:
        """Write-with-response.  ``authorize`` is the optional fallback-boundary
        authorization callback described on supports_write_authorization; the
        base contract ignores it (single transport, nothing to revalidate)."""
        raise NotImplementedError

    def write_manual_characteristic(self, mac, uuid, value, timeout=None):
        """One GTK request; CLI backends retain their existing transport."""
        return self.write_characteristic(mac, uuid, value, timeout=timeout)

    def read_characteristic(self, mac, uuid, timeout=None):
        raise NotImplementedError("GATT readback is unsupported by this backend")

    def health(self) -> dict:
        return {}
