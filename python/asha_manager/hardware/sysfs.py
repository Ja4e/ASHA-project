"""Wi-Fi (PCI) and Bluetooth (USB) discovery from Linux sysfs.

sysfs only: no lsusb, lspci or other helper is run. Discovery knows nothing about
profiles or configuration; it returns an immutable inventory of stable identifiers.

Device paths are recorded for diagnostics but are never identity: bus addresses
such as ``0000:00:14.3`` or ``3-10`` change with slots, ports and enumeration order.
Identity is the normalized hardware ID tuple.

Review notes against the sample code this started from:
* A PCI network controller (class 0x02xxxx) is not necessarily Wi-Fi: Ethernet is
  0x0200. A device counts as Wi-Fi only with an ``ieee80211`` entry, the wireless
  class 0x0280xx, or a driver known to be a Wi-Fi driver.
* USB device class 0xe0 alone is not Bluetooth (it covers every wireless
  controller). Bluetooth needs the 0xe0/0x01/0x01 triplet on an interface (or on
  the device when no interface is readable), or a Bluetooth driver bound to one.
* Several Wi-Fi driver names in the sample are module names, not the driver names
  sysfs reports (for example rtw89 PCI drivers appear as ``rtw89_8852ae``), so
  known prefixes are matched too. The driver sets are hints, not a complete list.
* The sample re-scanned the whole USB bus once per device; this lists it once.
"""
from __future__ import annotations

import os
import threading
from dataclasses import dataclass, field
from pathlib import Path

SYSFS_ROOT = Path('/sys')

WIFI_DRIVERS = frozenset({
    'iwlwifi', 'iwl3945', 'iwl4965', 'ath5k', 'ath9k', 'ath10k_pci', 'ath11k_pci',
    'ath12k_pci', 'brcmfmac', 'brcmsmac', 'b43', 'wl', 'mt7921e', 'mt7925e',
    'mt7915e', 'mt7996e', 'mt76x2e', 'mwifiex_pcie', 'rtl8192ce', 'rtl8723be',
    'rtl8821ae', 'rt2800pci', 'qtnfmac_pcie', 'wil6210',
})
WIFI_DRIVER_PREFIXES = ('rtw89_', 'rtw88_', 'rtw_', 'rtl88', 'mt76')
BLUETOOTH_DRIVERS = frozenset({'btusb', 'ath3k', 'bcm203x', 'bpa10x', 'bfusb'})

_PCI_WIDTHS = {'vendor': 4, 'device': 4, 'subsystem_vendor': 4, 'subsystem_device': 4,
               'revision': 2, 'class': 6}
_USB_WIDTHS = {'idVendor': 4, 'idProduct': 4, 'bcdDevice': 4}
_HEX = frozenset('0123456789abcdef')


def normalize_hex(value, width: int):
    """Lower-case, ``0x``-less, zero-padded hex text, or None when value is not hex.

    ``None``, empty text and anything longer than ``width`` digits are None, so a
    missing or malformed observation can never equal a specified requirement."""
    if not isinstance(value, str):
        return None
    text = value.strip().lower()
    if text.startswith('0x'):
        text = text[2:]
    if not text or len(text) > width or not set(text) <= _HEX:
        return None
    return text.zfill(width)


@dataclass(frozen=True)
class DiscoveredDevice:
    """One observed device. ``ids`` holds only normalized, non-missing identifiers."""
    bus: str
    ids: tuple
    driver: str | None
    detected_by: tuple
    path: str = field(compare=False, default='')
    resolved_path: str | None = field(compare=False, default=None)
    ancestors: tuple = field(compare=False, default=())
    firmware_node: str | None = field(compare=False, default=None)

    def value(self, name: str):
        for key, value in self.ids:
            if key == name:
                return value
        return None

    @property
    def identity(self) -> tuple:
        return (self.bus,) + self.ids


@dataclass(frozen=True)
class HardwareInventory:
    wifi: tuple = ()
    bluetooth: tuple = ()


def _read(path: Path):
    try:
        value = path.read_text(encoding='utf-8').strip()
    except (OSError, UnicodeError):
        return None
    return value or None


def _resolve(path: Path):
    try:
        return str(path.resolve(strict=True))
    except (OSError, RuntimeError):
        return None


def _link_name(path: Path):
    try:
        if not path.is_symlink():
            return None
        return Path(os.readlink(path)).name or None
    except OSError:
        return None


def _list(path: Path):
    try:
        return sorted(os.listdir(path))
    except OSError:
        return []


def _ancestors(resolved: str | None, devices_root: Path) -> tuple:
    if not resolved:
        return ()
    current, result = Path(resolved), []
    while True:
        try:
            current.relative_to(devices_root)
        except ValueError:
            break
        result.append(str(current))
        if current == devices_root:
            break
        current = current.parent
    return tuple(result)


def _ids(path: Path, widths: dict, names: dict) -> tuple:
    found = []
    for attribute, width in widths.items():
        value = normalize_hex(_read(path / attribute), width)
        if value is not None:
            found.append((names.get(attribute, attribute), value))
    return tuple(found)


def _is_wifi_driver(name):
    return bool(name) and (name in WIFI_DRIVERS or name.startswith(WIFI_DRIVER_PREFIXES))


_E0 = ('e0', '01', '01')


def pci_observation(path: Path):
    """The inputs that decide whether one PCI entry is a Wi-Fi function, or None when the
    entry has no readable vendor/device. Shared by discovery and cache validation so both
    classify from exactly the same evidence."""
    vendor = normalize_hex(_read(path / 'vendor'), _PCI_WIDTHS['vendor'])
    device = normalize_hex(_read(path / 'device'), _PCI_WIDTHS['device'])
    if vendor is None or device is None:
        return None
    return (vendor, device, normalize_hex(_read(path / 'class'), _PCI_WIDTHS['class']),
            _link_name(path / 'driver'), (path / 'ieee80211').is_dir())


def wifi_detected_by(observation) -> tuple:
    """Evidence names for a PCI observation; empty means not Wi-Fi."""
    if observation is None:
        return ()
    _vendor, _device, pci_class, driver, has_ieee80211 = observation
    detected_by = []
    if has_ieee80211:
        detected_by.append('ieee80211')
    if (pci_class or '').startswith('0280'):
        detected_by.append('class')
    if _is_wifi_driver(driver):
        detected_by.append('driver')
    return tuple(detected_by)


def wifi_device(root: Path, name: str):
    """The Wi-Fi device behind one ``bus/pci/devices`` entry, or None."""
    path = root / 'bus/pci/devices' / name
    observation = pci_observation(path)
    detected_by = wifi_detected_by(observation)
    if not detected_by:
        return None
    resolved = _resolve(path)
    *_identity, driver, _has_ieee80211 = observation
    return DiscoveredDevice(
        bus='pci', ids=_ids(path, _PCI_WIDTHS, {'class': 'class'}), driver=driver,
        detected_by=detected_by, path=str(path), resolved_path=resolved,
        ancestors=_ancestors(resolved, root / 'devices'),
        firmware_node=_link_name(path / 'firmware_node'))


def discover_wifi(root: Path = SYSFS_ROOT) -> tuple:
    """PCI Wi-Fi functions, sorted by path. Anything unreadable is skipped."""
    devices = (wifi_device(root, name) for name in pci_entries(root))
    return tuple(device for device in devices if device is not None)


def pci_entries(root: Path = SYSFS_ROOT) -> tuple:
    """Names in ``bus/pci/devices``, sorted."""
    return tuple(_list(root / 'bus/pci/devices'))


def usb_entries(root: Path = SYSFS_ROOT) -> dict:
    """USB device name -> its interface entry names, from one directory listing."""
    names = _list(root / 'bus/usb/devices')
    interfaces = {}
    for name in names:
        device, separator, _rest = name.partition(':')
        if separator:
            interfaces.setdefault(device, []).append(name)
    return {name: tuple(interfaces.get(name, ())) for name in names if ':' not in name}


def usb_observation(root: Path, name: str, interface_names: tuple):
    """The inputs that decide whether one USB device is a Bluetooth controller, or None when
    it has no readable vendor/device. Interfaces whose resolved parent is another device are
    ignored. The device-level class triplet only matters (and is only read) without interfaces."""
    usb = root / 'bus/usb/devices'
    path = usb / name
    vendor = normalize_hex(_read(path / 'idVendor'), _USB_WIDTHS['idVendor'])
    device = normalize_hex(_read(path / 'idProduct'), _USB_WIDTHS['idProduct'])
    if vendor is None or device is None:
        return None
    resolved = _resolve(path)
    seen = []
    for interface_name in interface_names:
        interface = usb / interface_name
        interface_resolved = _resolve(interface)
        if resolved and interface_resolved and str(Path(interface_resolved).parent) != resolved:
            continue
        triplet = tuple((_read(interface / attribute) or '').lower() for attribute in
                        ('bInterfaceClass', 'bInterfaceSubClass', 'bInterfaceProtocol'))
        seen.append((interface_name, triplet, _link_name(interface / 'driver')))
    device_triplet = () if interface_names else tuple(
        (_read(path / attribute) or '').lower() for attribute in
        ('bDeviceClass', 'bDeviceSubClass', 'bDeviceProtocol'))
    return (vendor, device, tuple(seen), device_triplet)


def usb_detected_by(observation):
    """(evidence names, bound Bluetooth driver or None) for a USB observation."""
    if observation is None:
        return (), None
    _vendor, _device, interfaces, device_triplet = observation
    detected_by, drivers = [], []
    for _name, triplet, driver in interfaces:
        if triplet == _E0:
            detected_by.append('interface-class')
        if driver in BLUETOOTH_DRIVERS:
            detected_by.append('driver')
            drivers.append(driver)
    if not detected_by and device_triplet == _E0:
        detected_by.append('device-class')
    return tuple(dict.fromkeys(detected_by)), (drivers[0] if drivers else None)


def usb_device(root: Path, name: str, interface_names: tuple):
    """The Bluetooth device behind one USB device entry, or None."""
    observation = usb_observation(root, name, interface_names)
    detected_by, driver = usb_detected_by(observation)
    if not detected_by:
        return None
    path = root / 'bus/usb/devices' / name
    resolved = _resolve(path)
    return DiscoveredDevice(
        bus='usb', ids=_ids(path, _USB_WIDTHS, {'idVendor': 'vendor', 'idProduct': 'device', 'bcdDevice': 'bcd_device'}),
        driver=driver, detected_by=detected_by, path=str(path), resolved_path=resolved,
        ancestors=_ancestors(resolved, root / 'devices'),
        firmware_node=_link_name(path / 'firmware_node'))


def discover_usb_bluetooth(root: Path = SYSFS_ROOT) -> tuple:
    """USB Bluetooth controllers, sorted by path. Interfaces are grouped from one listing."""
    devices = (usb_device(root, name, interfaces) for name, interfaces in usb_entries(root).items())
    return tuple(device for device in devices if device is not None)


def discover(root: Path = SYSFS_ROOT) -> HardwareInventory:
    return HardwareInventory(wifi=discover_wifi(root), bluetooth=discover_usb_bluetooth(root))


_cache: dict = {}
_cache_lock = threading.Lock()


def get_inventory(root: Path = SYSFS_ROOT, refresh: bool = False) -> HardwareInventory:
    """Process-wide inventory: sysfs is scanned once per root unless refresh is set."""
    key = str(root)
    with _cache_lock:
        if refresh or key not in _cache:
            _cache[key] = discover(Path(root))
        return _cache[key]


def physical_relation(wifi: DiscoveredDevice, bluetooth: DiscoveredDevice) -> str:
    """What sysfs can prove about one Wi-Fi/Bluetooth pair: ``ancestor`` when one device
    sits below the other in the device tree, otherwise ``unverified``.

    A shared host bridge (``pci0000:00``) proves nothing. On common combo modules the
    Wi-Fi function is a PCI function and the Bluetooth function a USB device behind a
    separate xHCI controller, so no parent/child relation exists even for one physical
    card; ``unverified`` therefore means "cannot tell", never "different cards"."""
    if wifi.resolved_path and bluetooth.resolved_path:
        if (wifi.resolved_path in bluetooth.ancestors[1:]
                or bluetooth.resolved_path in wifi.ancestors[1:]):
            return 'ancestor'
    return 'unverified'
