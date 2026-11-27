"""Parsing of BlueZ device state from `bluetoothctl` text output.

Added after a real-hardware run showed `wait_services_resolved()` polling
`bluetoothctl info <mac>` for 7.6 s without ever recognizing a
ServicesResolved state that BlueZ demonstrably reached (an earlier
interactive session on the same device had shown
`[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes`).

This module is the single authority for deciding, from raw bluetoothctl
text, whether BlueZ reports ServicesResolved for a given MAC.  It
deliberately recognizes BOTH shapes the property takes in the wild:

1. The `info <mac>` property dump (one line per property, tab-indented):

       Device 0A:0B:0C:0D:0E:10 (public)
           Name: My Hearing Device
           ...
           ServicesResolved: yes

2. The asynchronous property-change notification an interactive
   bluetoothctl session prints when the daemon changes the property
   between commands:

       [CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes

   This shape matters because a pooled interactive session emits it
   asynchronously -- including during the pre-send drain of the NEXT
   poll, where the previous implementation silently discarded it.

It also tolerates the formatting noise bluetoothctl can add without the
property changing meaning: ANSI escape sequences, trailing carriage
returns (PTY line discipline), and arbitrary leading/trailing
whitespace.

parse_services_resolved() never raises and never truncates: callers log
the raw output alongside the parsed result so a real-hardware run can
show exactly what `bluetoothctl info` returned during the wait.
"""

import re
from dataclasses import dataclass

# ANSI CSI sequences (bluetoothctl does not normally emit them on a
# pipe, but stripping is free and removes a whole class of false
# negatives from terminal-wrapped invocations).
_ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")

# The plain property line as it appears in an `info` dump, e.g.
# "ServicesResolved: yes".  Leading whitespace is allowed (real output
# uses a tab); the value is parsed rather than substring-matched so
# "no" and "yes" are distinguished and the parser can say WHY it did
# not match.
_RE_INFO_LINE = re.compile(
    r"^\s*ServicesResolved\s*:\s*(yes|no)\s*$", re.IGNORECASE)

# The asynchronous change-notification line, e.g.
# "[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes".
# The [CHG] prefix is optional so the parser also accepts the same
# shape with the prefix stripped by upstream line handling.
_RE_CHG_LINE = re.compile(
    r"^(?:\[(?:CHG|NEW)\]\s*)?Device\s+"
    r"(?P<mac>[0-9A-Fa-f]{2}(?::[0-9A-Fa-f]{2}){5})\s+"
    r"ServicesResolved\s*:\s*(?P<value>yes|no)\s*$",
    re.IGNORECASE,
)

# Bluetooth base UUID shared by every 16-bit (short) service UUID;
# normalizing "fdf0" to this base lets one substring search cover both
# the short and the 128-bit rendering bluetoothctl may print.
_UUID_BASE = "0000%s-0000-1000-8000-00805f9b34fb"


@dataclass(slots=True)
class ServicesResolvedResult:
    """Outcome of parsing one chunk of bluetoothctl output.

    present  -- the property was seen at all (True or False value).
    resolved -- the parsed boolean value (None when not present).
    source   -- which output shape produced the match.
    reason   -- when not matched, a short machine-readable explanation;
                always "" when matched.
    """

    present: bool
    resolved: bool | None
    source: str
    reason: str

    @property
    def matched(self) -> bool:
        """True only when ServicesResolved: yes was actually observed."""
        return bool(self.resolved)


def _normalize_mac(mac: str | None) -> str | None:
    if not isinstance(mac, str):
        return None
    mac = mac.strip().upper()
    if not re.fullmatch(r"[0-9A-F]{2}(?::[0-9A-F]{2}){5}", mac):
        return None
    return mac


def strip_ansi(text: str) -> str:
    return _ANSI_RE.sub("", text)


def normalize_service_uuid(uuid: str | None) -> str | None:
    """Normalize a service-UUID hint to the canonical lowercase form.

    Accepts ``0000FDF0-0000-1000-8000-00805F9B34FB``,
    ``0000fdf0-0000-1000-8000-00805f9b34fb`` and the 16-bit short form
    ``fdf0`` / ``0xfdf0`` (expanded onto the Bluetooth base UUID).
    Returns None for empty/invalid input (proxy disabled).
    """
    if not isinstance(uuid, str):
        return None
    text = uuid.strip().lower().removeprefix("0x").strip()
    if not text:
        return None
    if re.fullmatch(r"[0-9a-f]{4}", text):
        text = _UUID_BASE % text
    if not re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", text):
        return None
    return text


def output_lists_service_uuid(uuid_hint: str | None, output: str | None) -> bool:
    """True when the hint service UUID appears in bluetoothctl output.

    Practical ServicesResolved proxy for systems where the authoritative
    D-Bus read is unavailable AND ``bluetoothctl info`` never prints the
    property (real-hardware ground truth, log at 01:36:55): BlueZ lists
    a service UUID on the Device1 interface once GATT discovery has
    produced it -- the ASHA service UUID (0000fdf0-...) was present in
    the VERY FIRST poll of the real 7.8 s blind wait.  Matching is a
    case-insensitive search on the ANSI-stripped text against the
    normalized (128-bit, lowercase) hint; for 16-bit UUIDs expanded onto
    the Bluetooth base, the bare short rendering (``0000fdf0``) is
    accepted too -- but only as a standalone token, never embedded in a
    longer hex string.
    """
    want = normalize_service_uuid(uuid_hint)
    if not want or not output:
        return False
    text = strip_ansi(output).lower()
    if want in text:
        return True
    # Accept the standalone 16-bit rendering ("0000fdf0") for base-UUID
    # hints only -- bluetoothctl prints short UUIDs WITH their 0000
    # prefix, i.e. the first 8 hex chars of the expanded form.
    if re.fullmatch(r"0000[0-9a-f]{4}-0000-1000-8000-00805f9b34fb", want):
        short = want[:8]
        if re.search(r"(?:^|[^0-9a-f])%s(?:[^0-9a-f]|$)" % short, text):
            return True
    return False


def parse_services_resolved(mac: str | None, output: str | None) -> ServicesResolvedResult:
    """Parse bluetoothctl output for the device's ServicesResolved state.

    Scan order: the FIRST decisive observation wins, line by line.  A
    `ServicesResolved: no` line does not permanently fail the scan --
    an interactive session can legitimately report `no` in an early
    async notification and `yes` in a later dump within the same
    output; the latest decisive line would then be `yes`.  To keep the
    result predictable, the scan returns the LAST decisive observation
    in the output, which for a poll's worth of text is the freshest.

    `mac` (when a valid device address) restricts CHG-notification
    matches to that device so another device's traffic cannot be
    mistaken for ours.
    """
    want_mac = _normalize_mac(mac)
    if not output:
        return ServicesResolvedResult(
            present=False, resolved=None, source="none",
            reason="empty output" if output == "" else "no output")

    present = False
    resolved = None
    source = "none"

    for raw_line in strip_ansi(output).splitlines():
        line = raw_line.rstrip("\r").rstrip()
        if not line:
            continue

        m_info = _RE_INFO_LINE.match(line)
        if m_info:
            # Info-dump line: unambiguous -- the dump describes the
            # queried device itself, so no MAC check is needed.
            present = True
            resolved = m_info.group(1).lower() == "yes"
            source = "info-dump"
            continue

        m_chg = _RE_CHG_LINE.match(line)
        if m_chg:
            if want_mac is not None and m_chg.group("mac").upper() != want_mac:
                # Another device's notification; never treat it as ours.
                continue
            present = True
            resolved = m_chg.group("value").lower() == "yes"
            source = "chg-notification"
            continue

    if not present:
        return ServicesResolvedResult(
            present=False, resolved=None, source="none",
            reason="ServicesResolved property not present in output")
    if not resolved:
        return ServicesResolvedResult(
            present=True, resolved=False, source=source,
            reason="ServicesResolved present but false (still unresolved)")
    return ServicesResolvedResult(
        present=True, resolved=True, source=source, reason="")
