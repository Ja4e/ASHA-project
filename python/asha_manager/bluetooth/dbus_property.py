"""Authoritative BlueZ Device1 property reads over the system bus via CLI tools.

Why this module exists (real-hardware evidence, log at 01:08:33-41):

* ``bluetoothctl info`` NEVER prints ``ServicesResolved`` -- the command's
  fixed property list omits it entirely.  Twelve consecutive raw
  ``info`` dumps from the real machine all lacked the line, so polling
  ``info`` for that property is structurally blind, not a parser bug.
* The ``[CHG] Device <mac> ServicesResolved: yes`` notification only
  echoes a CHANGE.  When the app starts against an already-connected
  device (the common restart path -- the real log shows
  ``PROCESS_RETURN delta=0.016 success-marker`` and repeated
  ``already connected`` redispatches), the property changed long before
  this session's bluetoothctl existed, so no [CHG] can ever be echoed.
* The D-Bus property itself is always current -- but the python ``dbus``
  bindings / DBusBackend are not available on every deployment (the real
  log shows ``D-Bus backend not available; advertising disabled``).

Real-hardware evidence v2 (log at 01:36:54, [DBUS-PROP] lines): the
first implementation picked ONE tool (``busctl``) and one command shape
and never fell back when it failed.  On the real machine every read
failed with ``Method "Get" ... doesn't exist`` and the wait degenerated
into the structurally-blind bluetoothctl poll again.  Three defects
were identified and are fixed here:

1. ``busctl`` was invoked WITHOUT ``--system``.  busctl (via
   sd_bus_default) then follows session-bus semantics when
   DBUS_SESSION_BUS_ADDRESS / XDG_RUNTIME_DIR/bus is set in the caller's
   environment -- the read can land on a bus where the responder at
   org.bluez is NOT the real device tree, which is exactly the kind of
   environment that answers ``Method "Get" with signature "ss" on
   interface "org.freedesktop.DBus.Properties" doesn't exist``.
   dbus-send/gdbus already pinned ``--system``; busctl now does too.
2. One failing tool disabled the whole CLI chain.  The tool/form list is
   now a fallback CHAIN: busctl get-property -> busctl explicit
   Properties.Get call -> dbus-send -> gdbus.  The first form that
   returns a parseable boolean is cached and reused (one ~2-6 ms
   subprocess per read afterwards).  A failure now costs at most one
   bounded sweep instead of silently disabling the observer.
3. Adapter paths were guessed from /sys/class/bluetooth, which on
   modern kernels contains non-D-Bus sub-instances (the real log shows
   ``hci0:2048`` producing ``Invalid object path`` noise on every read).
   Candidates that cannot form a valid D-Bus path element are skipped,
   and if every guessed path fails, the REAL device path is resolved
   once via BlueZ's ObjectManager (GetManagedObjects) and the chain is
   retried against it -- the same tree bluetoothctl itself sees.

Real-hardware evidence v3 (device-path identity): on the target BlueZ
installation the hearing aid ``0A:0B:0C:0D:0E:10`` is exported at
``/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98`` -- the object-path suffix is
NOT derived from the device's current Address (stale suffix from the
original pairing / address identity change), while Device1.Address,
Connected, ServicesResolved and the FDF0 UUID are all live and correct
under the real path.  Every ``/org/bluez/<hci>/dev_<MAC>`` construction
is therefore only a GUESS; the authoritative resolution matches the
``org.bluez.Device1.Address`` property over GetManagedObjects and uses
the object path BlueZ itself reports.  A path whose suffix equals the
address is not special-cased -- both shapes resolve the same way.

The last-known-good object path (from a guess that answered or from
GetManagedObjects) is cached per address; when it stops answering it is
dropped and re-resolved fresh, so a re-pair that moves the device under
a different suffix is picked up automatically.

This module reads ``org.bluez.Device1.<Property>`` with bounded
subprocesses.  No Python bindings, no BlueZ changes, never raises,
bounded timeouts, and every attempt logged at DEBUG as ``[DBUS-PROP]``
with the exact argv, raw output and the parsed state -- consistent with
the [SERVICES-POLL]/[BTCTL-TIMING]/[SINK-LIFECYCLE] observability conventions.

Return contract (mirrors backend DBusBackend.services_resolved):
* ``True``  -- property read and is true  (authoritative: state reached)
* ``False`` -- property read and is false (authoritative: not yet resolved)
* ``None``  -- unobservable (no CLI tool, object missing, timeout, parse
  failure) -- callers MUST treat this as "fall back to the bluetoothctl
  text poll", never as success or failure.
"""
from __future__ import annotations
from ..config.defaults import DEFAULTS
from ..config.settings import BluezProtocolSettings, DBusDiagnosticSettings, DBusPathCacheSettings
from ..process import helper_text

import os
import re
import shutil
import subprocess
import threading
import time

__all__ = [
    "configure",
    "mac_to_object_path",
    "parse_bool_output",
    "parse_managed_objects_devices",
    "read_device_property_bool",
    "reset_cli_cache",
]

# BlueZ service/interface names (DBUS.SERVICE_NAME, DEVICE_IFACE,
# PROPERTIES_IFACE, OBJECT_MANAGER_IFACE): one validated snapshot, replaced
# as a whole by configure(); each read captures it once.
_PROTOCOL = BluezProtocolSettings()

# ---------------------------------------------------------------------
# MAC -> D-Bus object path
# ---------------------------------------------------------------------

# REGEX.MAC_PATTERN default until configure() installs the configured pattern.
_RE_MAC = re.compile(DEFAULTS['REGEX']['MAC_PATTERN'])

# A D-Bus object path element may only contain [A-Za-z0-9_].  Kernel
# sysfs sub-instances such as ``hci0:2048`` (LE-Audio connection dirs
# under /sys/class/bluetooth) contain ':' and can NEVER be part of a
# BlueZ D-Bus path -- probing them only produces ``Invalid object path``
# noise (real-hardware [DBUS-PROP] evidence).
_RE_DBUS_PATH_ELEMENT = re.compile(r"^[A-Za-z0-9_]+$")


def mac_to_object_path(mac: str, adapter: str = None, paths=None) -> str:
    """``0A:0B:0C:0D:0E:10`` -> ``/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10``.

    This is ONLY a candidate guess, never an authority: BlueZ exports
    Device1 under the suffix of the original pairing, which can differ
    from the device's current Address (see the module docstring).  The
    authoritative object path comes from GetManagedObjects via
    parse_managed_objects_devices()/Device1.Address matching.  Invalid
    MACs raise ValueError -- callers validate before reaching here, but
    the helper stays strict on its own.  ``adapter=None`` falls back to
    DBUS.DEFAULT_ADAPTER ("hci0").
    """
    if not isinstance(mac, str) or not _RE_MAC.match(mac):
        raise ValueError("invalid Bluetooth MAC: %r" % (mac,))
    ps = paths or _PATHS
    if not isinstance(adapter, str) or not adapter:
        adapter = ps.default_adapter
    # DBUS.DEVICE_PATH_FMT: adapter slot, then the address element.
    return ps.device_path_fmt % (adapter, mac.replace(":", "_").upper())


# ---------------------------------------------------------------------
# Output parsers (one per CLI tool) -- small, pure, unit-testable
# ---------------------------------------------------------------------

# busctl get-property prints "<type> <value>" (``b true``); the explicit
# call form prints the returned variant (``v boolean true`` on modern
# systemd, ``boolean true`` on older ones).  Optional type prefixes are
# accepted so every known busctl shape parses; a bare true/false is the
# last-resort shape.
_RE_BUSCTL = re.compile(
    r"(?:^|\s)(?:(?:v|b|boolean)\s+)*(true|false)(?:\s|$)", re.IGNORECASE)
_RE_DBUS_SEND = re.compile(r"\bboolean\s+(true|false)\b", re.IGNORECASE)
_RE_GDBUS = re.compile(r"<\s*(true|false)\s*>")


def parse_bool_output(tool: str, out: str) -> bool | None:
    """Parse one tool's representation of a D-Bus boolean property.

    busctl:    ``b true`` / ``v boolean true`` / ``boolean true`` / ``true``
    dbus-send: ``   boolean true``
    gdbus:     ``(<true>,)``

    Anything else -> None (unparseable; the caller logs the raw text).
    """
    if not out:
        return None
    text = out.strip()
    if tool == "busctl":
        m = _RE_BUSCTL.search(text)
    elif tool == "dbus-send":
        m = _RE_DBUS_SEND.search(text)
    elif tool == "gdbus":
        m = _RE_GDBUS.search(text)
    else:
        return None
    if not m:
        return None
    return m.group(1).lower() == "true"


# ---------------------------------------------------------------------
# Command forms -- an ordered fallback CHAIN, not a single choice
# ---------------------------------------------------------------------

def _tool(kind, paths):
    """Configured argv prefix for one reader tool kind (DBUS.PROP_*_COMMAND)."""
    return list((paths or _PATHS).tool_argv(kind))


def _cmd_busctl_get_property(path: str, prop: str, protocol=None, paths=None) -> list[str]:
    # --system is NOT optional: without it busctl follows
    # sd_bus_default() and can land on the caller's session bus where
    # the responder is not BlueZ's device tree (real-hardware failure).
    p = protocol or _PROTOCOL
    return _tool("busctl", paths) + ["--system", "get-property", p.service_name, path, p.device_iface, prop]


def _cmd_busctl_call_get(path: str, prop: str, protocol=None, paths=None) -> list[str]:
    # Explicit Properties.Get -- the identical D-Bus message through
    # busctl's call path; covers deployments where get-property's
    # output/argument handling misbehaves.
    p = protocol or _PROTOCOL
    return _tool("busctl", paths) + [
        "--system", "call", p.service_name, path,
        p.properties_iface, "Get", "ss", p.device_iface, prop,
    ]


def _cmd_dbus_send(path: str, prop: str, protocol=None, paths=None) -> list[str]:
    p = protocol or _PROTOCOL
    return _tool("dbus-send", paths) + [
        "--system", "--print-reply", "--dest=" + p.service_name,
        path, p.properties_iface + ".Get",
        "string:" + p.device_iface, "string:" + prop,
    ]


def _cmd_gdbus(path: str, prop: str, protocol=None, paths=None) -> list[str]:
    p = protocol or _PROTOCOL
    return _tool("gdbus", paths) + [
        "call", "--system", "--dest", p.service_name,
        "--object-path", path, "--method",
        p.properties_iface + ".Get", p.device_iface, prop,
    ]


# (tool kind, form-tag, argv builder).  DBUS.PROP_TOOL_ORDER orders and
# selects the kinds (see _configured_forms); the first form that yields a
# parseable boolean is cached in-session.
_FORMS: tuple[tuple[str, str, object], ...] = (
    ("busctl", "get-property", _cmd_busctl_get_property),
    ("busctl", "call-get", _cmd_busctl_call_get),
    ("dbus-send", "get", _cmd_dbus_send),
    ("gdbus", "get", _cmd_gdbus),
)


# ---------------------------------------------------------------------
# Tool + adapter/path discovery (cached; reset_cli_cache() for tests)
# ---------------------------------------------------------------------

_tool_lock = threading.Lock()
# list of (tool, form-tag) still considered available (which() passed);
# empty list == nothing available.  Decided on first use.
_tools_available: list[tuple[str, str]] | None = None

# The (tool, form-tag) that last produced a parseable boolean -- tried
# first on subsequent reads so the steady state is ONE subprocess.
_winner_lock = threading.Lock()
_winner: tuple[str, str] | None = None

_adapter_lock = threading.Lock()
# mac(lower) -> adapter name that answered for that device; devices are
# few and long-lived, so a plain dict under a lock is enough.
_adapter_cache: dict[str, str] = {}

_path_lock = threading.Lock()
# mac(lower) -> ("/org/bluez/...", monotonic expiry) resolved via the
# BlueZ ObjectManager.  Positive entries live for the process; negative
# entries (device absent) expire so a later reconnect is seen.
_path_cache: dict[str, tuple[str, float]] = {}

_sweep_lock = threading.Lock()
# mac(lower) -> monotonic time until which a full failed sweep is not
# repeated (bounded log/subprocess volume while unobservable).
_sweep_skip_until: dict[str, float] = {}

# ---------------------------------------------------------------------
# Path-cache and reader policy (DBUS.PATH_NEG_TTL, PROP_SWEEP_RETRY_SECS,
# PROP_READ_TIMEOUT, PROP_SNIPPET_CHARS, CACHE_MAX_SIZE, SYSFS_ADAPTER_DIR,
# DEFAULT_ADAPTER): one validated snapshot, replaced as a whole by
# configure() (called from the composition root app.wiring -- re-exported
# by the core.bootstrap shim -- before any backend exists);
# each read captures it once.
# ---------------------------------------------------------------------
_PATHS = DBusPathCacheSettings()


_diagnostics = DBusDiagnosticSettings()


def configure(path_neg_ttl=None, sweep_retry_secs=None,
              prop_read_timeout=None, snippet_chars=None,
              cache_max_size=None, sysfs_adapter_dir=None,
              default_adapter=None, service_name=None,
              device_iface=None, properties_iface=None,
              object_manager_iface=None, mac_pattern=None, diagnostics=None,
              protocol=None, paths=None) -> None:
    """Wire this module's tunables from the DBUS config section.

    This module is a singleton of module-level caches, so a one-time
    configure() call from bootstrap is the cleanest injection point
    (there is no settings object to pass through every function).
    Only supplied values are overridden; every parameter keeps the
    documented default otherwise.  Caches are not cleared -- production
    calls this before any property read has happened.

    ``protocol`` is a BluezProtocolSettings snapshot (bootstrap passes the
    validated profile).  The older ``service_name`` / ``device_iface`` /
    ``properties_iface`` / ``object_manager_iface`` parameters still
    override single names for direct callers; the merged names are
    validated and published together, never one at a time.
    ``paths`` is a DBusPathCacheSettings snapshot (bootstrap passes the
    validated profile); the older single-value parameters still override
    one field for direct callers.  Everything supplied -- protocol, paths,
    diagnostics and ``mac_pattern`` (REGEX.MAC_PATTERN) -- is merged and
    validated before any module state changes; an invalid value raises
    instead of being coerced, clamped or ignored.
    """
    global _diagnostics, _PROTOCOL
    # Merge and validate the protocol names before any module state changes.
    merged = _PROTOCOL if protocol is None else BluezProtocolSettings.capture(protocol)
    names = {name: value for name, value in (
        ('service_name', service_name), ('device_iface', device_iface),
        ('properties_iface', properties_iface),
        ('object_manager_iface', object_manager_iface)) if value}
    from dataclasses import replace
    if names:
        merged = replace(merged, **names)
    global _PATHS, _RE_MAC
    merged_paths = _PATHS if paths is None else DBusPathCacheSettings.capture(paths)
    single = {field: value for field, value, given in (
        ('path_neg_ttl', path_neg_ttl, path_neg_ttl is not None),
        ('prop_sweep_retry_secs', sweep_retry_secs, sweep_retry_secs is not None),
        ('prop_read_timeout', prop_read_timeout, prop_read_timeout is not None),
        ('prop_snippet_chars', snippet_chars, snippet_chars is not None),
        ('cache_max_size', cache_max_size, cache_max_size is not None),
        ('sysfs_adapter_dir', sysfs_adapter_dir, bool(sysfs_adapter_dir)),
        ('default_adapter', default_adapter, bool(default_adapter))) if given}
    if single:
        merged_paths = replace(merged_paths, **single)
    merged_diagnostics = _diagnostics if diagnostics is None else DBusDiagnosticSettings.capture(diagnostics)
    mac_regex = _RE_MAC
    if mac_pattern:
        try:
            mac_regex = re.compile(str(mac_pattern))
        except re.error as exc:
            raise ValueError(f'REGEX.MAC_PATTERN must be a valid regular expression: {exc}') from None
    global _tools_available
    tools_changed = (merged_paths.prop_tool_order, [merged_paths.tool_argv(k) for k in merged_paths.TOOL_KINDS]) != (
        _PATHS.prop_tool_order, [_PATHS.tool_argv(k) for k in _PATHS.TOOL_KINDS])
    _diagnostics, _PROTOCOL, _PATHS, _RE_MAC = merged_diagnostics, merged, merged_paths, mac_regex
    if tools_changed:
        with _tool_lock:
            _tools_available = None


def _configured_forms(paths=None):
    """_FORMS restricted to and ordered by DBUS.PROP_TOOL_ORDER."""
    order = (paths or _PATHS).prop_tool_order
    return [form for kind in order for form in _FORMS if form[0] == kind]


def _resolve_tools() -> list[tuple[str, str]]:
    """(tool, form-tag) pairs whose binary exists in PATH (cached)."""
    global _tools_available
    with _tool_lock:
        if _tools_available is not None:
            return _tools_available
        available: list[tuple[str, str]] = []
        seen: set[str] = set()
        for tool in _PATHS.prop_tool_order:
            try:
                if shutil.which(_PATHS.tool_argv(tool)[0]):
                    seen.add(tool)
            except Exception:
                continue
        for tool, tag, _builder in _configured_forms():
            if tool in seen:
                available.append((tool, tag))
        _tools_available = available
        return available


def _known_adapters(paths=None) -> list[str]:
    """Adapters to try, best guess first: cached-hits are handled by the
    caller; here we enumerate /sys/class/bluetooth and always fall back
    to hci0 so enumeration failure (containers, odd kernels) still
    yields a sane first candidate.  Entries that cannot form a valid
    D-Bus path element (e.g. kernel sub-instances ``hci0:2048``) are
    filtered out -- they are not BlueZ D-Bus adapter objects."""
    ps = paths or _PATHS
    adapters: list[str] = []
    try:
        for entry in sorted(os.listdir(ps.sysfs_adapter_dir)):
            if entry.startswith("hci") and _RE_DBUS_PATH_ELEMENT.match(entry):
                adapters.append(entry)
    except Exception:
        pass
    if ps.default_adapter not in adapters:
        adapters.insert(0, ps.default_adapter)
    return adapters


def reset_cli_cache() -> None:
    """Forget cached tool/adapter/path decisions (test seam; also lets a
    deployment pick up tools installed later at runtime if called)."""
    global _tools_available, _winner
    with _tool_lock:
        _tools_available = None
    with _winner_lock:
        _winner = None
    with _adapter_lock:
        _adapter_cache.clear()
    with _path_lock:
        _path_cache.clear()
    with _sweep_lock:
        _sweep_skip_until.clear()


# ---------------------------------------------------------------------
# ObjectManager path self-heal (authoritative Device1.Address match)
# ---------------------------------------------------------------------

# Device-shaped object paths only: DBUS.DEVICE_PATH_FMT, by default
# /org/bluez/<adapter>/dev_<suffix>; DBusPathCacheSettings.device_path_regex
# is derived from it, and this is the registry-default instance.
# Adapter objects (/org/bluez/hci0, 3 segments) and the GATT hierarchy
# (/org/bluez/hci0/dev_X/serviceYY -- e.g. Device1.Services values) can
# never match, so property values that happen to be object paths cannot
# pollute the device scan.
_RE_DEVICE_OBJECT_PATH = DBusPathCacheSettings().device_path_regex

# The Address property KEY as a complete quoted token -- busctl renders
# `"Address" s "60:..."`, dbus-send `string "Address"`, gdbus
# `'Address': <'60:...'>`.  Exact-quote matching is deliberate: it can
# never match the "AddressType" property prefix.
_RE_ADDRESS_KEY = re.compile(r'["\']Address["\']')

_RE_MAC_VALUE = re.compile(
    r'["\']?([0-9A-Fa-f]{2}(?::[0-9A-Fa-f]{2}){5})["\']?')


def parse_managed_objects_devices(text: str, device_iface: str = None, paths=None) -> dict[str, str]:
    """Parse a GetManagedObjects reply into {device_path: Device1.Address}.

    Understands the three CLI renderings used by this module (busctl,
    dbus-send, gdbus): every object path appears as a quoted
    ``/org/bluez/...`` string, each interface as a quoted
    ``org.bluez.Device1`` token and each property as a quoted key
    followed by its value.  Only objects that expose
    ``org.bluez.Device1`` AND carry a readable ``Address`` property are
    returned; addresses are normalised to upper case.  Never raises.
    """
    if not isinstance(text, str) or not text:
        return {}
    iface = device_iface or _PROTOCOL.device_iface
    devices: dict[str, str] = {}
    matches = list((paths or _PATHS).device_path_regex.finditer(text))
    for i, m in enumerate(matches):
        # The object's properties serialise between its own path and the
        # next object path; segment the dump accordingly.
        end = matches[i + 1].start() if i + 1 < len(matches) else len(text)
        seg = text[m.start():end]
        if iface not in seg:
            continue
        addr = _address_from_segment(seg)
        if addr:
            devices[m.group(1)] = addr.upper()
    return devices


def _address_from_segment(seg: str) -> str | None:
    """Device1.Address value inside one object's serialisation, or None."""
    for m in _RE_ADDRESS_KEY.finditer(seg):
        tail = seg[m.end():m.end() + _diagnostics.address_parse_window]
        a = _RE_MAC_VALUE.search(tail)
        if a:
            return a.group(1)
    return None


def _path_from_managed_objects(mac: str, text: str, device_iface: str = None, paths=None) -> str | None:
    """Find the Device1 object whose Address property equals ``mac``.

    Real-hardware ground truth: the hearing aid 0A:0B:0C:0D:0E:10 is
    exported at /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98 -- the path
    suffix is NOT the address.  Matching is therefore done ONLY on the
    Device1.Address property, using the object path BlueZ itself
    reports; a path suffix equal to the address is not special-cased.
    The first match in serialisation order wins (BlueZ registers each
    device exactly once, so there is at most one).
    """
    if not isinstance(mac, str) or not mac:
        return None
    target = mac.upper()
    devices = parse_managed_objects_devices(text, device_iface, paths)
    for path, addr in devices.items():
        if addr == target:
            return path
    return None


def _log_path_resolution(logger, mac: str, resolved: str | None,
                         devices: dict) -> None:
    """One DEBUG line that clearly separates the target ADDRESS from the
    resolved D-Bus OBJECT PATH (rate-limited by the sweep machinery)."""
    if logger is None:
        return
    try:
        if resolved:
            logger.debug(
                "[DBUS-PATH] target address=%s resolved object path=%s "
                "(Device1.Address match via GetManagedObjects, "
                "%d device(s) seen)",
                mac, resolved, len(devices))
        else:
            seen = ", ".join("%s=%s" % (p, a)
                             for p, a in list(devices.items())[:_diagnostics.path_log_device_limit]) or "none"
            logger.debug(
                "[DBUS-PATH] target address=%s no Device1.Address match "
                "in GetManagedObjects (%d device(s) seen: %s)",
                mac, len(devices), seen)
    except Exception:
        pass


def _resolve_device_path_macinput(mac: str, prop: str, timeout: float, logger, run,
                                  protocol=None, paths=None) -> str | None:
    """Ask BlueZ for the device's real object path (bounded, cached)."""
    p = protocol or _PROTOCOL
    ps = paths or _PATHS
    now = time.monotonic()
    with _path_lock:
        entry = _path_cache.get(mac.lower())
        if entry:
            path, expiry = entry
            if expiry is None or expiry > now:
                return path
            _path_cache.pop(mac.lower(), None)

    path = None
    devices_seen: dict = {}
    # One ObjectManager query via the first available tool; the output
    # shape differs per tool but the parser handles all of them.
    gmo = {
        "busctl": lambda _path: _tool("busctl", ps) + ["--system", "call", p.service_name, "/",
                                                        p.object_manager_iface,
                                                        "GetManagedObjects"],
        "dbus-send": lambda _path: _tool("dbus-send", ps) + [
            "--system", "--print-reply", "--dest=" + p.service_name, "/",
            p.object_manager_iface + ".GetManagedObjects"],
        "gdbus": lambda _path: _tool("gdbus", ps) + [
            "call", "--system", "--dest", p.service_name, "--object-path", "/",
            "--method", p.object_manager_iface + ".GetManagedObjects"],
    }
    for tool, _tag, builder in ((kind, "gmo", gmo[kind]) for kind in ps.prop_tool_order):
        if not shutil.which(ps.tool_argv(tool)[0]):
            continue
        cmd = builder("")
        t0 = time.monotonic()
        try:
            proc = run(cmd, timeout)
        except Exception as e:
            _log(logger, mac, prop, tool=tool, adapter="ObjectManager", cmd=cmd,
                 dur=time.monotonic() - t0, rc=None, state=None, raw="",
                 reason="path resolution %s: %s" % (type(e).__name__, e))
            continue
        out = getattr(proc, "stdout", "") or ""
        err = getattr(proc, "stderr", "") or ""
        rc = getattr(proc, "returncode", None)
        # Match by Device1.Address -- never by path suffix: the object
        # can live at dev_<original pairing address> while Device1.Address
        # is the current address (real-hardware evidence, module docstring).
        devices_seen = parse_managed_objects_devices(out, p.device_iface, ps) if rc == 0 else {}
        found = _path_from_managed_objects(mac, out, p.device_iface, ps) if rc == 0 else None
        _log(logger, mac, prop, tool=tool, adapter="ObjectManager", cmd=cmd,
             dur=time.monotonic() - t0, rc=rc,
             state=None, raw=(found or "")[:ps.prop_snippet_chars],
             reason="" if found else
             "no Device1.Address match for %s in managed objects (%d device(s) seen)"
             % (mac, len(devices_seen))
             if rc == 0 else (err.strip().splitlines() or [""])[0][:ps.prop_snippet_chars])
        if found:
            path = found
            break

    _log_path_resolution(logger, mac, path, devices_seen)
    with _path_lock:
        if len(_path_cache) > ps.cache_max_size:
            _path_cache.clear()
        _path_cache[mac.lower()] = (path, None if path else now + ps.path_neg_ttl)
    return path


# ---------------------------------------------------------------------
# The public read primitive
# ---------------------------------------------------------------------

def _default_runner(cmd, timeout):
    return subprocess.run(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
        check=False,
        **helper_text.current().popen_kwargs(),
    )


def _ordered_forms():
    """(tool, tag, builder) list with the cached winner first."""
    forms = [(t, tag, b) for (t, tag, b) in _configured_forms()
             if (t, tag) in _resolve_tools()]
    with _winner_lock:
        win = _winner
    if win:
        for i, (t, tag, _b) in enumerate(forms):
            if (t, tag) == win:
                if i:
                    forms.insert(0, forms.pop(i))
                break
    return forms


def _tool_result(tool, tag, proc, paths):
    """Classify one completed tool invocation for read_device_property_bool.

    Returns (state, stdout, returncode, reason): the parsed boolean on a zero
    exit with parseable output (reason ""), otherwise None with the log reason
    (unparseable output, or the exit code and the first stderr line truncated
    to DBUS.PROP_SNIPPET_CHARS).
    """
    out = getattr(proc, "stdout", "") or ""
    err = getattr(proc, "stderr", "") or ""
    rc = getattr(proc, "returncode", None)
    parsed = parse_bool_output(tool, out) if rc == 0 else None
    if parsed is not None:
        return parsed, out, rc, ""
    if rc == 0:
        return None, out, rc, "unparseable output from %s (%s)" % (tool, tag)
    err_line = (err.strip().splitlines() or [""])[0][:paths.prop_snippet_chars]
    return None, out, rc, "rc=%s err=%r" % (rc, err_line)


def _build_candidates(mac, prop, timeout, logger, run, protocol, paths, adapters, now, sweep_skipped):
    """Build the ordered object-path candidates for one read.

    Returns ``(candidates, cached_adapter, resolved_path)``.  Split out of
    ``read_device_property_bool`` unchanged; see the comments below for the
    resolution order.
    """
    #
    # Production mode (adapters=None): the object path is DISCOVERED
    # from BlueZ, not reconstructed from the address -- the
    # ObjectManager resolution (Device1.Address match) always comes
    # first (cached positive entries are reused as-is; misses are
    # rate-limited by the resolver's own negative TTL).  Guessed
    # dev_<MAC> paths remain only as fallback candidates for
    # deployments where the ObjectManager query itself fails.
    #
    # Explicit-adapters mode (test seam): candidates come from the
    # caller and the ObjectManager resolution runs as the last resort.
    if adapters is not None:
        guessed = [a for a in adapters
                   if isinstance(a, str) and a and _RE_DBUS_PATH_ELEMENT.match(a)]
        cached_adapter = None
        resolved_path = None
    else:
        with _adapter_lock:
            cached_adapter = _adapter_cache.get(mac.lower())
        guessed = _known_adapters(paths)
        if cached_adapter:
            # The adapter that answered last time is tried alone first;
            # if it fails again we do NOT hammer every other adapter on
            # this read (device objects move rarely).
            guessed = [cached_adapter]
        with _path_lock:
            entry = _path_cache.get(mac.lower())
            resolved_path = entry[0] if entry and (entry[1] is None or entry[1] > now) else None
        if resolved_path is None and not sweep_skipped:
            # No last-known-good path yet: ask BlueZ where the device
            # REALLY lives before probing any guessed suffix (the suffix
            # can differ from the current address -- real-hardware
            # evidence in the module docstring).
            resolved_path = _resolve_device_path_macinput(
                mac, prop, timeout, logger, run, protocol, paths)

    candidates: list[str] = []
    for adapter in guessed:
        try:
            p = mac_to_object_path(mac, adapter, paths)
        except ValueError:
            continue
        if p not in candidates:
            candidates.append(p)
    if resolved_path and resolved_path not in candidates:
        candidates.insert(0, resolved_path)
    return candidates, cached_adapter, resolved_path


def _probe_resolved_path(mac, prop, timeout, logger, run, protocol, paths, forms, tried_paths):
    """Last-resort probe: resolve the device path via the ObjectManager and
    query it when it has not already been tried.

    Returns ``(state, used_path, used_adapter)``; ``state`` is None when
    nothing answered.  Per-attempt failures never raise (they are logged and
    the next tool form is tried).
    """
    state = used_path = used_adapter = None
    resolved = _resolve_device_path_macinput(mac, prop, timeout, logger, run, protocol, paths)
    if resolved and resolved not in tried_paths:
        m_adapter = paths.adapter_regex.match(resolved)
        resolved_adapter = m_adapter.group(1) if m_adapter else None
        for tool, tag, builder in forms:
            cmd = builder(resolved, prop, protocol, paths)
            t0 = time.monotonic()
            try:
                proc = run(cmd, timeout)
            except Exception as e:
                _log(logger, mac, prop, tool=tool, adapter=resolved_adapter,
                     cmd=cmd, dur=time.monotonic() - t0, rc=None, state=None,
                     raw="", reason="%s: %s" % (type(e).__name__, e))
                continue
            dur = time.monotonic() - t0
            parsed, out, rc, reason = _tool_result(tool, tag, proc, paths)
            if parsed is not None:
                state = parsed
                used_path = resolved
                used_adapter = resolved_adapter
                with _winner_lock:
                    globals()["_winner"] = (tool, tag)
                _log(logger, mac, prop, tool=tool, adapter=used_adapter,
                     cmd=cmd, dur=dur, rc=rc, state=state, raw=out,
                     reason="")
                break
            _log(logger, mac, prop, tool=tool, adapter=resolved_adapter,
                 cmd=cmd, dur=dur, rc=rc, state=None, raw=out, reason=reason)
    return state, used_path, used_adapter


def _record_outcome(mac, state, used_path, used_adapter, cached_adapter, sweep_skipped, paths):
    """Update the sweep back-off and the path/adapter caches after one read."""
    if state is None:
        if not sweep_skipped:
            with _sweep_lock:
                if len(_sweep_skip_until) > paths.cache_max_size:
                    _sweep_skip_until.clear()
                _sweep_skip_until[mac.lower()] = time.monotonic() + paths.prop_sweep_retry_secs
        return

    with _sweep_lock:
        _sweep_skip_until.pop(mac.lower(), None)

    # The path that actually answered becomes the authoritative object
    # path for this address (whether it was the ObjectManager
    # resolution or a verified guess): future reads start there, one
    # subprocess, no re-derivation from the MAC.
    if used_path:
        with _path_lock:
            if len(_path_cache) > paths.cache_max_size:
                _path_cache.clear()
            _path_cache[mac.lower()] = (used_path, None)

    if cached_adapter is None and used_adapter:
        with _adapter_lock:
            if len(_adapter_cache) > paths.cache_max_size:  # safety bound
                _adapter_cache.clear()
            _adapter_cache[mac.lower()] = used_adapter


def read_device_property_bool(
    mac: str,
    prop: str,
    *,
    timeout: float = None,
    logger=None,
    runner=None,
    adapters=None,
):
    """Read one boolean org.bluez.Device1 property via the system bus.

    Returns True / False / None per the module contract.  NEVER raises.
    Bounded: every subprocess invocation gets ``timeout`` seconds; a
    hung tool is killed by subprocess and reported as None.

    ``logger`` receives one DEBUG ``[DBUS-PROP]`` line per attempt with
    the exact argv, tool, adapter, duration, raw output / failure
    reason -- the same full-fidelity convention as [SERVICES-POLL].

    ``runner`` and ``adapters`` are injection seams for tests; production
    callers leave them unset.
    """
    run = runner if runner is not None else _default_runner
    protocol = _PROTOCOL  # one protocol snapshot for the whole read
    paths = _PATHS  # and one path-cache/reader policy snapshot
    state = None
    tried_paths: list[str] = []
    if timeout is None:
        timeout = paths.prop_read_timeout

    if not isinstance(mac, str) or not _RE_MAC.match(mac):
        _log(logger, mac, prop, tool=None, adapter=None, cmd=None, dur=0.0,
             rc=None, state=None, raw="", reason="invalid MAC")
        return None

    forms = _ordered_forms()
    if not forms:
        reason = "no system-bus CLI available (busctl/dbus-send/gdbus)"
        _log(logger, mac, prop, tool=None, adapter=None, cmd=None, dur=0.0,
             rc=None, state=None, raw="", reason=reason)
        return None

    now = time.monotonic()
    with _sweep_lock:
        skip_until = _sweep_skip_until.get(mac.lower(), 0.0)
    sweep_skipped = now < skip_until

    candidates, cached_adapter, resolved_path = _build_candidates(
        mac, prop, timeout, logger, run, protocol, paths, adapters, now, sweep_skipped)

    used_adapter = None
    used_path = None

    for path in candidates:
        tried_paths.append(path)
        m_adapter = paths.adapter_regex.match(path)
        path_adapter = m_adapter.group(1) if m_adapter else None
        for tool, tag, builder in forms:
            cmd = builder(path, prop, protocol, paths)
            t0 = time.monotonic()
            try:
                proc = run(cmd, timeout)
            except subprocess.TimeoutExpired:
                _log(logger, mac, prop, tool=tool, adapter=path_adapter, cmd=cmd,
                     dur=time.monotonic() - t0, rc=None, state=None,
                     raw="", reason="timeout after %.1fs" % timeout)
                return None
            except FileNotFoundError:
                # Tool vanished between which() and exec: drop the whole
                # tool from the chain and keep going.
                _log(logger, mac, prop, tool=tool, adapter=path_adapter, cmd=cmd,
                     dur=time.monotonic() - t0, rc=None, state=None,
                     raw="", reason="tool not executable: %s" % tool)
                _drop_tool(tool)
                forms = _ordered_forms()
                continue
            except Exception as e:  # never raise out of an observer
                _log(logger, mac, prop, tool=tool, adapter=path_adapter, cmd=cmd,
                     dur=time.monotonic() - t0, rc=None, state=None,
                     raw="", reason="%s: %s" % (type(e).__name__, e))
                return None

            dur = time.monotonic() - t0
            parsed, out, rc, reason = _tool_result(tool, tag, proc, paths)
            if parsed is not None:
                state = parsed
                used_path = path
                m = paths.adapter_regex.match(path)
                used_adapter = m.group(1) if m else None
                with _winner_lock:
                    globals()["_winner"] = (tool, tag)
                _log(logger, mac, prop, tool=tool, adapter=used_adapter, cmd=cmd,
                     dur=dur, rc=rc, state=state, raw=out, reason="")
                break
            _log(logger, mac, prop, tool=tool, adapter=path_adapter, cmd=cmd,
                 dur=dur, rc=rc, state=None, raw=out, reason=reason)
        if state is not None:
            break

    # The last-known-good object path stopped answering (device removed
    # and re-paired under a different suffix): drop the cached
    # resolution so the self-heal below reads GetManagedObjects FRESH
    # instead of returning the same stale path from cache.
    if state is None and resolved_path is not None:
        with _path_lock:
            if _path_cache.get(mac.lower(), (None, None))[0] == resolved_path:
                _path_cache.pop(mac.lower(), None)
        resolved_path = None

    # Last resort: if nothing answered and no ObjectManager resolution
    # is available for this read yet, resolve once (Device1.Address
    # match) and retry against the authoritative path.
    if state is None and not sweep_skipped and resolved_path is None:
        state, used_path, used_adapter = _probe_resolved_path(
            mac, prop, timeout, logger, run, protocol, paths, forms, tried_paths)

    _record_outcome(mac, state, used_path, used_adapter, cached_adapter, sweep_skipped, paths)
    return state


def _drop_tool(tool: str) -> None:
    global _tools_available
    with _tool_lock:
        if _tools_available is not None:
            _tools_available = [(t, tag) for (t, tag) in _tools_available if t != tool]


def _log(logger, mac, prop, *, tool, adapter, cmd, dur, rc, state, raw, reason):
    if logger is None:
        return
    try:
        logger.debug(
            "[DBUS-PROP] mac=%s prop=%s tool=%s adapter=%s cmd=%s dur=%.3fs rc=%s "
            "state=%s raw=%r reason=%r",
            mac, prop, tool, adapter,
            " ".join(cmd) if isinstance(cmd, list) else cmd,
            dur, rc, state, raw, reason,
        )
    except Exception:
        pass
