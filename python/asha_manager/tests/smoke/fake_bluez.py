# fake org.bluez for sandbox validation of the dbus_property fast path
import asyncio
import re
import sys

from dbus_next.aio.message_bus import MessageBus
from dbus_next import BusType
from dbus_next.service import ServiceInterface, dbus_property
from dbus_next import PropertyAccess

DEFAULT_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"
DEVICE_PATH = sys.argv[1] if len(sys.argv) > 1 else DEFAULT_PATH
VALUE = (sys.argv[2] == "true") if len(sys.argv) > 2 else True


def _default_address(path: str) -> str:
    m = re.search(r"/dev_([0-9A-Fa-f]{2}(?:_[0-9A-Fa-f]{2}){5})$", path or "")
    if not m:
        return "00:00:00:00:00:00"
    return m.group(1).replace("_", ":").upper()


# Device1.Address; derived from the path suffix so the classic
# suffix==address shape stays intact unless an explicit address is given
# (used to reproduce the real-hardware failure where
# 0A:0B:0C:0D:0E:10 lives at dev_0A_0B_0C_0D_0E_98).
ADDRESS = sys.argv[3] if len(sys.argv) > 3 else _default_address(DEVICE_PATH)


class Device1(ServiceInterface):
    def __init__(self, value: bool, address: str):
        super().__init__("org.bluez.Device1")
        self._value = value
        self._address = address

    @dbus_property(access=PropertyAccess.READ)
    def ServicesResolved(self) -> "b":
        return self._value

    @dbus_property(access=PropertyAccess.READ)
    def Address(self) -> "s":
        return self._address


async def main() -> None:
    bus = await MessageBus(bus_type=BusType.SYSTEM).connect()
    bus.export(DEVICE_PATH, Device1(VALUE, ADDRESS))
    await bus.request_name("org.bluez")
    print("READY", flush=True)
    await bus.wait_for_disconnect()


asyncio.run(main())
