"""Hardware-matched configuration profiles.

Definitions live in their own JSON file, never in the application configuration:

    {"profiles": {"<name>": {"priority": 0,
                             "match_any": [{"wifi": {...}, "bluetooth": {...}}, ...],
                             "settings": {<ordinary nested configuration>}}}}

Everything here is pure policy: parsing and validating definitions, matching them
against a ``HardwareInventory`` and choosing at most one profile. Discovery is
``hardware.sysfs``; merging into the effective configuration is the loader's
profile tier. Matching uses hardware IDs only, never names or device paths.

Matching policy (conservative, see ``physical_relation``): sysfs cannot prove that a
Wi-Fi PCI function and a USB Bluetooth device are the same physical adapter. An
entry that names both sides therefore matches only when exactly one device satisfies
each side; several candidates on either side make the entry ambiguous and it is
skipped with a diagnostic. An entry naming one side needs no pairing.
"""
from __future__ import annotations

import copy
import json
import os
import re
from dataclasses import dataclass

from . import cache as inventory_cache
from .paths import resolve_beside_config
from .sysfs import HardwareInventory, get_inventory, normalize_hex, physical_relation

PROFILE_FILE_NAME = 'hardware_profiles.json'
EMPTY_PROFILE_FILE = '{\n  "profiles": {}\n}\n'
NAME_PATTERN = re.compile(r'^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$')
MAX_MATCH_ENTRIES = 64
PRIORITY_RANGE = (-1000, 1000)

_SIDES = {
    'wifi': {'bus': 'pci', 'fields': {'vendor': 4, 'device': 4, 'subsystem_vendor': 4,
                                      'subsystem_device': 4, 'revision': 2, 'class': 6}},
    'bluetooth': {'bus': 'usb', 'fields': {'vendor': 4, 'device': 4, 'bcd_device': 4}},
}


class ProfileError(ValueError):
    """Invalid profile file or definitions; ``errors`` holds one actionable line each."""

    def __init__(self, errors):
        self.errors = list(errors)
        super().__init__('; '.join(self.errors))


@dataclass(frozen=True)
class Requirement:
    bus: str | None
    fields: tuple


@dataclass(frozen=True)
class MatchEntry:
    wifi: Requirement | None
    bluetooth: Requirement | None


@dataclass(frozen=True)
class HardwareProfile:
    name: str
    priority: int
    match_any: tuple
    settings: dict


@dataclass
class Selection:
    selected: HardwareProfile | None
    matched: tuple
    messages: list


@dataclass
class ProfileResolution:
    """What the profile stage decided. ``settings`` is the nested dict for the loader tier."""
    settings: dict
    selected: str | None
    path: str
    messages: list

    def log_to(self, logger):
        for level, text in self.messages:
            getattr(logger, level)(text)


def resolve_profile_path(configured: str, app_config_path: str) -> str:
    """Deterministic location: empty -> hardware_profiles.json beside the application config file;
    ``~`` expands; a relative path is relative to that directory, never the working directory."""
    return resolve_beside_config(configured, app_config_path, PROFILE_FILE_NAME)


def ensure_profile_file(path: str, encoding: str = 'utf-8') -> str | None:
    """Create parent directories and an inert empty profile file when none exists.

    Never overwrites (exclusive create) and never writes an active profile. Returns a
    warning text when permissions or the filesystem prevent it, else None."""
    try:
        os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
        with open(path, 'x', encoding=encoding) as handle:
            handle.write(EMPTY_PROFILE_FILE)
    except FileExistsError:
        return None
    except OSError as exc:
        return f'{path}: cannot create the profile file ({exc.strerror or exc})'
    return None


def load_profile_file(path: str, encoding: str = 'utf-8'):
    """Parsed JSON, or None when the file does not exist. Anything else wrong raises ProfileError."""
    try:
        with open(path, encoding=encoding) as handle:
            return json.load(handle)
    except FileNotFoundError:
        return None
    except json.JSONDecodeError as exc:
        raise ProfileError([f'{path}: invalid JSON at line {exc.lineno} column {exc.colno}: {exc.msg}']) from exc
    except (OSError, UnicodeError) as exc:
        raise ProfileError([f'{path}: cannot read the profile file ({getattr(exc, "strerror", None) or exc})']) from exc


def _leaf_ids(settings: dict):
    from ..config.catalog import FILE_ALIASES, CONFIG_COMPATIBILITY_KEYS, configuration_options
    from ..config.keymap import CANONICAL_BY_ID, registered_id
    names = ({o.key for o in configuration_options()} | set(FILE_ALIASES.values())
             | set(CANONICAL_BY_ID.values()) | set(CONFIG_COMPATIBILITY_KEYS))
    found = []

    def walk(node, prefix):
        for key, value in node.items():
            dotted = f'{prefix}.{key}' if prefix else key
            if dotted in names:
                found.append(registered_id(dotted))
            elif isinstance(value, dict):
                walk(value, dotted)
    walk(settings, '')
    return found


def validate_settings(settings, where: str) -> list:
    """Errors for one profile's ``settings`` object: structure, unknown names, settings a profile
    may not supply, and every value against the registry schema (ENV/CLI never consulted)."""
    from ..config.loader import ConfigLoader, ConfigResolver, ConfigValidator, profile_excluded
    from ..config.defaults import DEFAULTS
    from ..config.schema import CONFIG_SCHEMA
    if not isinstance(settings, dict):
        return [f'{where}: "settings" must be an object, got {type(settings).__name__}']
    errors, warnings = ConfigValidator.file_diagnostics(settings)
    problems = [f'{where}.settings: {text}' for text in errors]
    # Advisories about accepted legacy spellings are harmless; unknown names and
    # contradictory spellings are mistakes a profile must not carry.
    problems += [f'{where}.settings: {text}' for text in warnings if 'unknown setting' in text or 'conflicts with' in text]
    ids = _leaf_ids(settings)
    for key in ids:
        if profile_excluded(key):
            problems.append(f'{where}.settings: {key} locates or selects configuration and cannot be set by a profile')
    if problems:
        return problems
    isolated = ConfigLoader({}, env_prefix='ASHA_HARDWARE_PROFILE_VALIDATION_ISOLATED', file_data=copy.deepcopy(settings))
    resolver = ConfigResolver(isolated, DEFAULTS)
    return [f'{where}.settings: {text}' for text in ConfigValidator.validate_keys(resolver, CONFIG_SCHEMA, ids)]


def _parse_side(side_name, raw, where):
    spec = _SIDES[side_name]
    if not isinstance(raw, dict):
        return None, [f'{where}.{side_name}: must be an object, got {type(raw).__name__}']
    errors, fields = [], []
    bus = None
    for key, value in raw.items():
        if key == 'bus':
            if value != spec['bus']:
                errors.append(f'{where}.{side_name}.bus: {value!r}; only "{spec["bus"]}" is discovered for {side_name}')
            else:
                bus = value
        elif key in spec['fields']:
            normalized = normalize_hex(value, spec['fields'][key]) if isinstance(value, str) else None
            if normalized is None:
                errors.append(f'{where}.{side_name}.{key}: {value!r}; expected 1-{spec["fields"][key]} hex digits as text, optional 0x prefix')
            else:
                fields.append((key, normalized))
        else:
            allowed = ', '.join(['bus'] + list(spec['fields']))
            errors.append(f'{where}.{side_name}.{key}: unknown field (allowed: {allowed})')
    if not errors and not fields:
        errors.append(f'{where}.{side_name}: needs at least one identifier besides bus (an empty requirement would match any device)')
    return (Requirement(bus=bus, fields=tuple(sorted(fields))) if not errors else None), errors


def _parse_entry(raw, where):
    if not isinstance(raw, dict):
        return None, [f'{where}: must be an object, got {type(raw).__name__}']
    errors, sides = [], {}
    for key, value in raw.items():
        if key in _SIDES:
            requirement, side_errors = _parse_side(key, value, where)
            errors.extend(side_errors)
            sides[key] = requirement
        else:
            errors.append(f'{where}.{key}: unknown field (allowed: wifi, bluetooth)')
    if not sides:
        errors.append(f'{where}: needs "wifi" and/or "bluetooth"')
    return (MatchEntry(wifi=sides.get('wifi'), bluetooth=sides.get('bluetooth')) if not errors else None), errors


def parse_profiles(data) -> dict:
    """Validated profiles keyed by name; raises ProfileError listing every problem found."""
    if not isinstance(data, dict):
        raise ProfileError([f'profile file root must be an object, got {type(data).__name__}'])
    errors = [f'{key}: unknown top-level field (allowed: profiles)' for key in data if key != 'profiles']
    raw_profiles = data.get('profiles')
    if not isinstance(raw_profiles, dict):
        raise ProfileError(errors + ['"profiles" must be an object mapping profile names to definitions'])
    profiles = {}
    for name, raw in raw_profiles.items():
        where = f'profiles.{name}'
        if not NAME_PATTERN.match(name):
            errors.append(f'{where}: invalid profile name (letters, digits, "_", ".", "-"; at most 64 characters, starting alphanumeric)')
            continue
        if not isinstance(raw, dict):
            errors.append(f'{where}: must be an object, got {type(raw).__name__}')
            continue
        before = len(errors)
        errors.extend(f'{where}.{key}: unknown field (allowed: match_any, settings, priority)'
                      for key in raw if key not in ('match_any', 'settings', 'priority'))
        priority = raw.get('priority', 0)
        if type(priority) is not int or not PRIORITY_RANGE[0] <= priority <= PRIORITY_RANGE[1]:
            errors.append(f'{where}.priority: {priority!r}; expected an integer {PRIORITY_RANGE[0]}..{PRIORITY_RANGE[1]}')
        raw_entries = raw.get('match_any')
        entries = []
        if not isinstance(raw_entries, list) or not raw_entries:
            errors.append(f'{where}.match_any: must be a non-empty list of hardware combinations')
        elif len(raw_entries) > MAX_MATCH_ENTRIES:
            errors.append(f'{where}.match_any: {len(raw_entries)} entries; at most {MAX_MATCH_ENTRIES}')
        else:
            for index, raw_entry in enumerate(raw_entries):
                entry, entry_errors = _parse_entry(raw_entry, f'{where}.match_any[{index}]')
                errors.extend(entry_errors)
                if entry is not None:
                    entries.append(entry)
        if 'settings' not in raw:
            errors.append(f'{where}.settings: missing')
            settings = {}
        else:
            settings_errors = validate_settings(raw['settings'], where)
            errors.extend(settings_errors)
            settings = raw['settings'] if not settings_errors else {}
        if len(errors) == before:
            profiles[name] = HardwareProfile(name=name, priority=priority, match_any=tuple(entries),
                                             settings=copy.deepcopy(settings))
    if errors:
        raise ProfileError(errors)
    return profiles


def _satisfies(requirement: Requirement, device) -> bool:
    if requirement.bus is not None and device.bus != requirement.bus:
        return False
    return all(device.value(name) == value for name, value in requirement.fields)


def match_profile(profile: HardwareProfile, inventory: HardwareInventory):
    """(matched, notes). Missing observed attributes never satisfy a specified field."""
    notes = []
    for index, entry in enumerate(profile.match_any):
        wifi = [d for d in inventory.wifi if _satisfies(entry.wifi, d)] if entry.wifi else None
        bluetooth = [d for d in inventory.bluetooth if _satisfies(entry.bluetooth, d)] if entry.bluetooth else None
        if (entry.wifi and not wifi) or (entry.bluetooth and not bluetooth):
            continue
        if entry.wifi and entry.bluetooth:
            if len(wifi) > 1 or len(bluetooth) > 1:
                notes.append(f'profile {profile.name} match_any[{index}] skipped: ambiguous pairing '
                             f'({len(wifi)} Wi-Fi and {len(bluetooth)} Bluetooth candidates; physical association cannot be verified)')
                continue
            notes.append(f'profile {profile.name} match_any[{index}]: Wi-Fi and Bluetooth are both present; '
                         f'physical association is {physical_relation(wifi[0], bluetooth[0])}')
        return True, notes
    return False, notes


def select_profile(profiles: dict, inventory: HardwareInventory) -> Selection:
    """At most one profile, independent of JSON order and sysfs enumeration order.

    One match wins. Several: the unique highest ``priority`` wins; a tie at the top rejects
    them all with a diagnostic. Profiles are never merged."""
    messages, matched = [], []
    for name in sorted(profiles):
        ok, notes = match_profile(profiles[name], inventory)
        messages.extend(('info', note) for note in notes)
        if ok:
            matched.append(profiles[name])
    names = tuple(p.name for p in matched)
    if not matched:
        return Selection(None, names, messages)
    top = max(p.priority for p in matched)
    leaders = [p for p in matched if p.priority == top]
    if len(matched) > 1 and len(leaders) > 1:
        messages.append(('warning', 'hardware profiles ' + ', '.join(p.name for p in leaders)
                         + f' all match with priority {top}; none applied (give them distinct "priority" values)'))
        return Selection(None, names, messages)
    return Selection(leaders[0], names, messages)


def _obtain_inventory(settings, app_config_path, sysfs_root, messages) -> HardwareInventory:
    """The machine's inventory: cached (validated) or scanned. Cache diagnostics are appended to
    ``messages``; the cache can degrade to a scan but never changes what the scan would return."""
    from . import sysfs
    root = sysfs.SYSFS_ROOT if sysfs_root is None else sysfs_root
    if not settings.cache_enabled:
        return get_inventory(root)
    path = inventory_cache.resolve_cache_path(settings.cache_path, app_config_path)
    found, report = inventory_cache.cached_inventory(path, root)
    messages.extend(report.messages)
    return found


def resolve_hardware_profile(settings, app_config_path: str, encoding: str = 'utf-8', inventory=None,
                             sysfs_root=None) -> ProfileResolution:
    """The whole profile stage. ``settings`` is a HardwareProfileSettings.

    Disabled: returns at once, touching neither sysfs nor the filesystem. Enabled: a missing file
    is initialized inert; an invalid file raises ProfileError; the inventory is obtained only when at
    least one profile is defined: from the validated inventory cache when ``cache_enabled``,
    otherwise by a (process-wide memoized) sysfs scan. ``inventory`` overrides discovery for tests;
    ``sysfs_root`` selects another sysfs tree (default: the live ``/sys``)."""
    path = resolve_profile_path(settings.config_path, app_config_path)
    if not settings.enabled:
        return ProfileResolution({}, None, path, [])
    messages = []
    data = load_profile_file(path, encoding)
    if data is None:
        warning = ensure_profile_file(path, encoding)
        messages.append(('warning', warning) if warning else ('info', f'hardware profiles: {path} did not exist; created an empty one'))
        return ProfileResolution({}, None, path, messages)
    profiles = parse_profiles(data)
    if not profiles:
        messages.append(('info', f'hardware profiles: {path} defines no profiles'))
        return ProfileResolution({}, None, path, messages)
    if inventory is None:
        inventory = _obtain_inventory(settings, app_config_path, sysfs_root, messages)
    selection = select_profile(profiles, inventory)
    messages.extend(selection.messages)
    if selection.selected is None:
        messages.append(('info', f'hardware profiles: none of {len(profiles)} defined profile(s) matched this machine'))
        return ProfileResolution({}, None, path, messages)
    others = [n for n in selection.matched if n != selection.selected.name]
    messages.append(('info', f'hardware profile {selection.selected.name!r} selected from {path}'
                             + (f' (also matched: {", ".join(others)}; priority decided)' if others else '')))
    return ProfileResolution(copy.deepcopy(selection.selected.settings), selection.selected.name, path, messages)
