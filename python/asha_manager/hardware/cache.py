"""Persistent hardware inventory cache.

The cache stores the *inventory* ``hardware.sysfs`` discovered, never the selected profile, so
profile selection always runs the unchanged matching code on whatever inventory is supplied here.

Correctness rule: a cached inventory is used only after it has been re-validated against the
current sysfs; anything that cannot be validated falls back to fresh discovery.

What a cache file holds (schema 1, strict: unknown or missing fields reject the file)::

    {"schema": 1, "created": "<UTC timestamp, informational>", "sysfs_root": "/sys",
     "inventory": {"wifi": [<device>...], "bluetooth": [<device>...]},
     "evidence": {"pci": {<entry name>: <observation>}, "usb": {<entry name>: {...}}}}

``evidence`` records, for EVERY entry of ``bus/pci/devices`` and ``bus/usb/devices`` (relevant or
not), the exact inputs discovery classifies from (``sysfs.pci_observation`` /
``usb_observation``). Validation re-reads those inputs and compares:

* an entry added or removed, or any classification input changed (vendor, device, class, bound
  driver, ``ieee80211``, interface class triplets and drivers) invalidates the cache, so a new
  relevant device, a replaced device at an old path and a driver rebind are all caught;
* every cached device is rebuilt from sysfs (identifiers, subsystem, revision, driver, evidence
  names, resolved path, ancestors, firmware node) and must be identical;
* the cached inventory must equal what its own evidence classifies as relevant.

Timestamps are never trusted. Validation re-reads the classification inputs of every entry, so a
hit saves the full classification and per-device resolution work rather than every sysfs read.
"""
from __future__ import annotations

import fcntl
import json
import os
import tempfile
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path

from . import sysfs
from .paths import resolve_beside_config
from .sysfs import DiscoveredDevice, HardwareInventory

CACHE_SCHEMA_VERSION = 1
CACHE_FILE_NAME = 'hardware_inventory_cache.json'
MAX_CACHE_BYTES = 4194304
_INDENT = 2

_DOCUMENT_KEYS = frozenset({'schema', 'created', 'sysfs_root', 'inventory', 'evidence'})
_DEVICE_KEYS = frozenset({'bus', 'ids', 'driver', 'detected_by', 'path', 'resolved_path', 'ancestors',
                          'firmware_node'})
_PCI_FIELDS = ('vendor', 'device', 'class', 'driver', 'ieee80211')
_USB_FIELDS = ('vendor', 'device', 'interfaces', 'device class')


def resolve_cache_path(configured: str, app_config_path: str) -> str:
    """Empty -> ``hardware_inventory_cache.json`` beside the application config file; ``~``
    expands; a relative path is relative to that directory, never the working directory."""
    return resolve_beside_config(configured, app_config_path, CACHE_FILE_NAME)


class CacheInvalid(Exception):
    """The cache cannot be trusted. ``kind``: ``malformed`` (structure), ``schema`` (unsupported
    version) or ``stale`` (well-formed but no longer true of this machine)."""

    def __init__(self, kind: str, reason: str):
        self.kind, self.reason = kind, reason
        super().__init__(reason)


@dataclass
class CacheReport:
    """What the cache layer did. ``status``: ``hit``, ``created`` (no cache existed), ``invalidated``
    (a cache existed and was rejected; fresh discovery was used) or ``unavailable`` (the cache
    could not be read or written; the inventory is still correct)."""
    status: str
    path: str
    reason: str = ''
    written: bool = False
    messages: list = field(default_factory=list)


# ---------------------------------------------------------------- JSON <-> value helpers

def _jsonable(value):
    """Tuples become lists so an observation compares equal to its stored form."""
    if isinstance(value, (tuple, list)):
        return [_jsonable(item) for item in value]
    return value


def _bad(reason):
    return CacheInvalid('malformed', reason)


def _is_text(value):
    return isinstance(value, str)


def _is_optional_text(value):
    return value is None or isinstance(value, str)


def _is_text_list(value):
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def _is_pair(value):
    return isinstance(value, list) and len(value) == len(_PAIR) and all(_is_text(item) for item in value)


_PAIR = ('key', 'value')


def _check_pci_observation(name, value):
    if value is None:
        return
    try:
        vendor, device, pci_class, driver, has_ieee80211 = value
    except (TypeError, ValueError):
        raise _bad(f'evidence.pci.{name}: invalid observation') from None
    if not (isinstance(value, list) and _is_text(vendor) and _is_text(device) and _is_optional_text(pci_class)
            and _is_optional_text(driver) and isinstance(has_ieee80211, bool)):
        raise _bad(f'evidence.pci.{name}: invalid observation')


def _check_usb_observation(name, value):
    if value is None:
        return
    try:
        vendor, device, interfaces, device_triplet = value
    except (TypeError, ValueError):
        raise _bad(f'evidence.usb.{name}: invalid observation') from None
    ok = (isinstance(value, list) and _is_text(vendor) and _is_text(device) and isinstance(interfaces, list)
          and _is_text_list(device_triplet))
    if ok:
        for entry in interfaces:
            try:
                interface, triplet, driver = entry
            except (TypeError, ValueError):
                ok = False
                break
            ok = ok and isinstance(entry, list) and _is_text(interface) and _is_text_list(triplet) \
                and _is_optional_text(driver)
    if not ok:
        raise _bad(f'evidence.usb.{name}: invalid observation')


def _decode_device(raw, where) -> DiscoveredDevice:
    if not isinstance(raw, dict) or set(raw) != _DEVICE_KEYS:
        extra = sorted(set(raw) ^ _DEVICE_KEYS) if isinstance(raw, dict) else []
        raise _bad(f'{where}: expected exactly the fields {sorted(_DEVICE_KEYS)}'
                   + (f' (differs: {extra})' if extra else ''))
    ids = raw['ids']
    if not (isinstance(ids, list) and all(_is_pair(pair) for pair in ids)):
        raise _bad(f'{where}.ids: invalid')
    if raw['bus'] not in ('pci', 'usb') or not _is_optional_text(raw['driver']) or not _is_text_list(raw['detected_by']) \
            or not raw['detected_by'] or not _is_text(raw['path']) or not raw['path'] \
            or not _is_optional_text(raw['resolved_path']) or not _is_text_list(raw['ancestors']) \
            or not _is_optional_text(raw['firmware_node']):
        raise _bad(f'{where}: invalid field type or value')
    return DiscoveredDevice(
        bus=raw['bus'], ids=tuple((key, value) for key, value in ids), driver=raw['driver'],
        detected_by=tuple(raw['detected_by']), path=raw['path'], resolved_path=raw['resolved_path'],
        ancestors=tuple(raw['ancestors']), firmware_node=raw['firmware_node'])


def _encode_device(device: DiscoveredDevice) -> dict:
    return {'bus': device.bus, 'ids': [list(pair) for pair in device.ids], 'driver': device.driver,
            'detected_by': list(device.detected_by), 'path': device.path, 'resolved_path': device.resolved_path,
            'ancestors': list(device.ancestors), 'firmware_node': device.firmware_node}


def _device_fields(device: DiscoveredDevice) -> dict:
    return _encode_device(device)


# ---------------------------------------------------------------- observation of the current machine

def observe(root: Path) -> dict:
    """The classification inputs of every PCI and USB entry, in stored (JSON) form."""
    pci = {name: _jsonable(sysfs.pci_observation(root / 'bus/pci/devices' / name))
           for name in sysfs.pci_entries(root)}
    usb = {name: {'interfaces': list(interfaces),
                  'observation': _jsonable(sysfs.usb_observation(root, name, interfaces))}
           for name, interfaces in sysfs.usb_entries(root).items()}
    return {'pci': pci, 'usb': usb}


def build_document(inventory: HardwareInventory, evidence: dict, root: Path, created: str) -> dict:
    return {'schema': CACHE_SCHEMA_VERSION, 'created': created, 'sysfs_root': str(root),
            'inventory': {'wifi': [_encode_device(d) for d in inventory.wifi],
                          'bluetooth': [_encode_device(d) for d in inventory.bluetooth]},
            'evidence': evidence}


def _payload(document: dict) -> str:
    """Canonical text of everything except the informational timestamp (change detection)."""
    return json.dumps({key: value for key, value in document.items() if key != 'created'},
                      sort_keys=True, separators=(',', ':'))


# ---------------------------------------------------------------- strict decoding and validation

def decode_document(data) -> dict:
    """Structure check only; raises CacheInvalid('malformed' | 'schema')."""
    if not isinstance(data, dict):
        raise _bad('the cache root must be an object')
    if 'schema' in data and not (type(data['schema']) is int and data['schema'] == CACHE_SCHEMA_VERSION):
        raise CacheInvalid('schema', f'unsupported schema version {data["schema"]!r} (supported: {CACHE_SCHEMA_VERSION})')
    if set(data) != _DOCUMENT_KEYS:
        raise _bad(f'expected exactly the fields {sorted(_DOCUMENT_KEYS)} (differs: {sorted(set(data) ^ _DOCUMENT_KEYS)})')
    if not _is_text(data['created']) or not _is_text(data['sysfs_root']):
        raise _bad('created and sysfs_root must be text')
    inventory, evidence = data['inventory'], data['evidence']
    if not isinstance(inventory, dict) or set(inventory) != {'wifi', 'bluetooth'} \
            or not all(isinstance(inventory[side], list) for side in inventory):
        raise _bad('inventory must hold exactly the lists "wifi" and "bluetooth"')
    if not isinstance(evidence, dict) or set(evidence) != {'pci', 'usb'} \
            or not all(isinstance(evidence[bus], dict) for bus in evidence):
        raise _bad('evidence must hold exactly the objects "pci" and "usb"')
    for name, value in evidence['pci'].items():
        _check_pci_observation(name, value)
    for name, value in evidence['usb'].items():
        if not isinstance(value, dict) or set(value) != {'interfaces', 'observation'} \
                or not _is_text_list(value['interfaces']):
            raise _bad(f'evidence.usb.{name}: invalid entry')
        _check_usb_observation(name, value['observation'])
    return data


def _changed(fields, old, new) -> str:
    if old is None or new is None:
        return 'readable identity' if (old is None) != (new is None) else 'identity'
    names = [label for label, a, b in zip(fields, old, new) if a != b]
    return ', '.join(names) or 'identity'


def validate(document: dict, root: Path) -> HardwareInventory:
    """The cached inventory when (and only when) it is still true of ``root``; otherwise raises
    CacheInvalid. Never partially trusts a cache."""
    if document['sysfs_root'] != str(root):
        raise CacheInvalid('stale', f'built for sysfs root {document["sysfs_root"]!r}, not {str(root)!r}')
    evidence = document['evidence']

    current_pci = set(sysfs.pci_entries(root))
    cached_pci = set(evidence['pci'])
    if current_pci != cached_pci:
        raise CacheInvalid('stale', _entry_change('PCI', current_pci, cached_pci))
    for name in sorted(cached_pci):
        now = _jsonable(sysfs.pci_observation(root / 'bus/pci/devices' / name))
        if now != evidence['pci'][name]:
            raise CacheInvalid('stale', f'PCI {name} changed ({_changed(_PCI_FIELDS, evidence["pci"][name], now)})')

    current_usb = sysfs.usb_entries(root)
    cached_usb = evidence['usb']
    if set(current_usb) != set(cached_usb):
        raise CacheInvalid('stale', _entry_change('USB', set(current_usb), set(cached_usb)))
    for name in sorted(cached_usb):
        if list(current_usb[name]) != cached_usb[name]['interfaces']:
            raise CacheInvalid('stale', f'USB {name} interface entries changed')
        now = _jsonable(sysfs.usb_observation(root, name, current_usb[name]))
        if now != cached_usb[name]['observation']:
            raise CacheInvalid('stale', f'USB {name} changed ({_changed(_USB_FIELDS, cached_usb[name]["observation"], now)})')

    wifi = _validated_side(document['inventory']['wifi'], 'wifi', 'pci', root,
                           lambda name: sysfs.wifi_device(root, name),
                           {n for n, o in evidence['pci'].items() if sysfs.wifi_detected_by(_tuple(o))})
    bluetooth = _validated_side(document['inventory']['bluetooth'], 'bluetooth', 'usb', root,
                                lambda name: sysfs.usb_device(root, name, current_usb[name]) if name in current_usb else None,
                                {n for n, e in cached_usb.items() if sysfs.usb_detected_by(_tuple(e['observation']))[0]})
    return HardwareInventory(wifi=wifi, bluetooth=bluetooth)


def _describe(key, cached, current) -> str:
    """Which field differs; for identifiers, which of them."""
    if key != 'ids':
        return key
    old, new = dict(map(tuple, cached)), dict(map(tuple, current))
    return 'ids: ' + ', '.join(sorted(name for name in old.keys() | new.keys() if old.get(name) != new.get(name)))


def _tuple(value):
    if isinstance(value, list):
        return tuple(_tuple(item) for item in value)
    return value


def _entry_change(label, current, cached) -> str:
    parts = []
    if current - cached:
        parts.append('added: ' + ', '.join(sorted(current - cached)))
    if cached - current:
        parts.append('removed: ' + ', '.join(sorted(cached - current)))
    return f'{label} entries changed ({"; ".join(parts)})'


def _validated_side(raw_devices, side, bus, root, rebuild, relevant_names) -> tuple:
    prefix = str(root / 'bus' / bus / 'devices') + os.sep
    devices, names = [], []
    for index, raw in enumerate(raw_devices):
        device = _decode_device(raw, f'inventory.{side}[{index}]')
        if device.bus != bus or not device.path.startswith(prefix) or '/' in device.path[len(prefix):]:
            raise _bad(f'inventory.{side}[{index}]: path {device.path!r} is not an entry of {prefix}')
        name = device.path[len(prefix):]
        fresh = rebuild(name)
        if fresh is None:
            raise CacheInvalid('stale', f'{bus.upper()} {name} is no longer a {side} device')
        wanted = _device_fields(device)
        differing = [_describe(key, wanted[key], value) for key, value in _device_fields(fresh).items()
                     if value != wanted[key]]
        if differing:
            raise CacheInvalid('stale', f'{bus.upper()} {name} changed ({", ".join(differing)})')
        devices.append(device)
        names.append(name)
    if sorted(names) != sorted(relevant_names) or len(set(names)) != len(names):
        raise _bad(f'inventory.{side} does not match what its own evidence classifies as {side}')
    return tuple(devices)


# ---------------------------------------------------------------- file handling

def _read_document(path: str):
    """(document, None) | (None, 'none') when absent | raises CacheInvalid | OSError."""
    try:
        size = os.stat(path).st_size
    except FileNotFoundError:
        return None, 'none'
    if size > MAX_CACHE_BYTES:
        raise _bad(f'{size} bytes exceeds the {MAX_CACHE_BYTES}-byte limit')
    with open(path, encoding='utf-8') as handle:
        try:
            data = json.load(handle)
        except (json.JSONDecodeError, UnicodeError) as exc:
            raise _bad(f'invalid JSON ({exc})') from exc
    return decode_document(data), None


def _write_atomic(path: str, text: str) -> None:
    """Complete replacement or nothing: a temporary file in the same directory is flushed to disk,
    then renamed over the target, so readers never see a partial file."""
    parent = os.path.dirname(path) or '.'
    descriptor, temporary = tempfile.mkstemp(prefix='.' + os.path.basename(path) + '.', suffix='.tmp', dir=parent)
    try:
        with os.fdopen(descriptor, 'w', encoding='utf-8') as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        try:
            os.unlink(temporary)
        except OSError:
            pass
        raise
    try:
        directory = os.open(parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    except OSError:
        pass


def _store(path: str, document: dict, root: Path):
    """Write ``document`` unless an identical-payload cache already exists. Returns (written, note).
    The cache directory is locked non-blockingly (flock) so concurrent writers cannot interleave; a
    busy lock means someone else is writing, and that is not waited for."""
    parent = os.path.dirname(path) or '.'
    os.makedirs(parent, exist_ok=True)
    descriptor = os.open(parent, os.O_RDONLY)
    try:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False, 'another process is updating the cache; not written'
        try:
            try:
                existing, _state = _read_document(path)
                if existing is not None and _payload(existing) == _payload(document):
                    return False, 'cache already current; not rewritten'
            except (CacheInvalid, OSError):
                pass
            _write_atomic(path, json.dumps(document, indent=_INDENT, sort_keys=True) + '\n')
            return True, ''
        finally:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
    finally:
        os.close(descriptor)


def _now() -> str:
    return datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')


def cached_inventory(path: str, root: Path | None = None, discover=None):
    """(inventory, CacheReport). The inventory is always one that is true of ``root`` right now:
    either the validated cached one or a fresh discovery. A cache that cannot be read, validated or
    written never prevents startup and never leaks stale data.

    ``discover`` (default ``sysfs.discover``) is the fresh-discovery function, called as
    ``discover(root)``."""
    root = Path(sysfs.SYSFS_ROOT if root is None else root)
    discover = discover or sysfs.discover
    report = CacheReport('created', path)
    try:
        document, state = _read_document(path)
        if document is not None:
            try:
                inventory = validate(document, root)
            except CacheInvalid as exc:
                _invalidate(report, exc)
            else:
                report.status, report.reason = 'hit', ''
                report.messages.append(('info', _summary('hardware inventory cache hit', path, inventory)))
                return inventory, report
    except CacheInvalid as exc:
        _invalidate(report, exc)
    except OSError as exc:
        report.status = 'unavailable'
        report.reason = f'cannot read the cache ({exc.strerror or exc})'
        report.messages.append(('warning', f'hardware inventory cache {path}: {report.reason}; using fresh discovery'))

    before = observe(root)
    inventory = discover(root)
    if observe(root) != before:
        report.status, report.reason = 'unavailable', 'sysfs changed during the scan'
        report.messages.append(('info', f'hardware inventory cache {path}: sysfs changed while scanning; not written'))
        return inventory, report
    try:
        report.written, note = _store(path, build_document(inventory, before, root, _now()), root)
    except OSError as exc:
        report.status = 'unavailable'
        report.reason = (report.reason + '; ' if report.reason else '') + f'cannot write the cache ({exc.strerror or exc})'
        report.messages.append(('warning', f'hardware inventory cache {path}: {report.reason}; discovery result still used'))
        return inventory, report
    if report.status == 'created':
        report.messages.append(('info', _summary('hardware inventory cache created', path, inventory)))
    elif report.status == 'invalidated':
        report.messages.append(('info', _summary('hardware inventory cache refreshed', path, inventory)
                                + f' ({report.reason})'))
    if note:
        report.messages.append(('info', f'hardware inventory cache {path}: {note}'))
    return inventory, report


def _invalidate(report: CacheReport, exc: CacheInvalid) -> None:
    report.status, report.reason = 'invalidated', f'{exc.kind}: {exc.reason}'
    level = 'info' if exc.kind == 'stale' else 'warning'
    report.messages.append((level, f'hardware inventory cache {report.path} invalidated ({report.reason}); '
                                   'running fresh discovery'))


def _summary(prefix, path, inventory) -> str:
    return f'{prefix}: {path} ({len(inventory.wifi)} Wi-Fi, {len(inventory.bluetooth)} Bluetooth)'
