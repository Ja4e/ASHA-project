#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Compile po/<lang>.po into the .mo layout the packaging installs.

Dependency-free: writes the same MO binary the asha-i18n runtime
reads (the format is GNU gettext's, hashless linear table —
msgfmt-compatible). Output layout:

    dist/locale/<lang>/LC_MESSAGES/asha-manager.mo

The packaging copies that tree to /usr/share/locale (deb/rpm), into
the AppDir and the Flatpak/snap trees at the same relative path —
exactly where `asha_i18n::install` looks.
"""
from __future__ import annotations

import argparse
import os
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PO = ROOT / "po"
OUT = Path(os.environ.get("DIST_DIR", ROOT / "dist")) / "locale"

MAGIC = 0x950412DE


def parse_po(text: str):
    """msgid → msgstr (the same lenient subset as the Rust parser)."""
    msgid = None
    plural = None
    strs = []
    out: dict[str, str] = {}

    def flush():
        nonlocal msgid, plural, strs
        if msgid and strs and strs[0]:
            out[msgid] = strs[0]
        msgid = None
        plural = None
        strs = []

    field = None  # None | "id" | "plural" | "str"
    buf = []

    def unq(s: str) -> str:
        r = ""
        i = 0
        while i < len(s):
            if s[i] == "\\" and i + 1 < len(s):
                r += {"n": "\n", "t": "\t", "r": "\r", '"': '"', "\\": "\\"}.get(
                    s[i + 1], s[i + 1]
                )
                i += 2
                continue
            r += s[i]
            i += 1
        return r

    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            if field:
                if field == "id" and msgid is None:
                    msgid = "".join(buf)
                elif field == "plural":
                    plural = "".join(buf)
                elif field == "str":
                    strs.append("".join(buf))
                buf = []
                field = None
            continue
        if line.startswith("msgid_plural "):
            if field == "id" and msgid is None:
                msgid = "".join(buf)
            buf = []
            field = "plural"
            line = line[len("msgid_plural ") :]
        elif line.startswith("msgid "):
            flush()
            field = "id"
            buf = []
            line = line[len("msgid ") :]
        elif line.startswith("msgstr"):
            if field == "id" and msgid is None:
                msgid = "".join(buf)
            buf = []
            field = "str"
            rest = line[len("msgstr") :].strip()
            line = rest.split("]", 1)[1].strip() if rest.startswith("[") else rest
        elif line.startswith('"'):
            pass  # continuation
        else:
            field = None
            continue
        if line.startswith('"'):
            body = line[1:-1] if line.endswith('"') else line[1:]
            buf.append(unq(body))
    if field == "id" and msgid is None:
        msgid = "".join(buf)
    elif field == "str":
        strs.append("".join(buf))
    flush()
    return out


def write_mo(pairs: dict[str, str], path: Path):
    items = sorted(pairs.items())
    n = len(items)
    keys = []
    vals = []
    blob = bytearray()
    for k, v in items:
        kb = k.encode() + b"\0"
        vb = v.encode() + b"\0"
        keys.append((len(kb) - 1, len(blob)))
        blob += kb
        vals.append((len(vb) - 1, len(blob)))
        blob += vb
    # The MO header is SEVEN u32s (magic, revision, n, orig_off,
    # trans_off, hash_size, hash_off) = 28 bytes; the tables start at
    # 28. (An eighth field would overlap the first table entry.)
    orig_off = 28
    trans_off = orig_off + n * 8
    blob_off = trans_off + n * 8
    out = bytearray()
    out += struct.pack("<IIIIIII", MAGIC, 0, n, orig_off, trans_off, 0, 0)
    for ln, off in keys:
        out += struct.pack("<II", ln, off + blob_off)
    for ln, off in vals:
        out += struct.pack("<II", ln, off + blob_off)
    out += blob
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(out)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--out",
        type=Path,
        default=OUT,
        help="output locale tree (default: DIST_DIR/locale or dist/locale)",
    )
    args = parser.parse_args(argv)
    linguas = [
        l.strip()
        for l in (PO / "LINGUAS").read_text().splitlines()
        if l.strip() and not l.startswith("#")
    ]
    if not linguas:
        print("po/LINGUAS lists no languages; nothing to compile", file=sys.stderr)
        return 1
    for lang in linguas:
        po = PO / f"{lang}.po"
        if not po.is_file():
            print(f"missing {po}", file=sys.stderr)
            return 1
        pairs = parse_po(po.read_text())
        dest = args.out / lang / "LC_MESSAGES" / "asha-manager.mo"
        write_mo(pairs, dest)
        try:
            shown = dest.relative_to(ROOT)
        except ValueError:
            shown = dest
        print(f"{shown}: {len(pairs)} entries")
    return 0


if __name__ == "__main__":
    sys.exit(main())
