#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The .pot extractor for ASHA Manager — no gettext tools needed.

Two catalogs, one script:

* `--gui`  → po/asha-manager-gui.pot : every `tr!("…")` literal in
  the GTK surface (asha-gui crate). The msgid is the literal itself;
  source references are `file:line`.
* `--logs` → po/asha-manager-logs.pot : every STATIC log line in the
  Rust workspace (logger.info/warn/error/debug("…") and
  tracing::info!/warn!/error!/debug!("…") with a plain string
  literal, plus the sink-app's eprintln "[LEVEL] literal" lines —
  whatever the log funnel can look up verbatim). Formatted lines
  (logger.info(&format!(…))) are NOT extracted: their runtime text
  carries device names, MACs and paths — the documented policy
  (po/README.md) keeps them English and untranslatable by design.
* `--all` (default) regenerates both, sorted and deduplicated.

The .pot shape is standard gettext: translators work in po/<lang>.po
copies and the release tooling compiles them (asha-i18n reads both).
Line-continuation strings ("..." backslash "..." ) are joined before extraction,
because the runtime line is the JOINED text — that is the lookup key.
"""
from __future__ import annotations

import argparse
import datetime
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent          # ASHA-manager-0.0.1/
CRATES = ROOT / "asha-rust" / "crates"
PO_DIR = ROOT / "po"

GUI_DIRS = [CRATES / "asha-gui" / "src"]
LOG_DIRS = [
    CRATES / "asha-app" / "src",
    CRATES / "asha-bluetooth" / "src",
    CRATES / "asha-core" / "src",
    CRATES / "asha-audio" / "src",
    CRATES / "asha-sink" / "src",
    CRATES / "asha-sink-app" / "src",
]

# ---------------------------------------------------------------------------
# extraction helpers
# ---------------------------------------------------------------------------

TR_CALL = re.compile(r'\btr!\s*\(\s*"')
LOGGER_CALL = re.compile(
    r'\.(?:info|warn|error|debug)\s*\(\s*"|'
    r'\btracing::(?:info|warn|error|debug)!\s*\(\s*"'
)
# The sink's own stderr lines: eprintln!("[INFO] literal …")
SINK_LINE = re.compile(r'\beprintln!\s*\(\s*"\[(?:INFO|WARNING|ERROR|DEBUG)\]\s')

MIN_LEN = 3  # "Id:" is the shortest meaningful GUI string


def rust_string_literals(src: str):
    """Yield (byte_offset, literal_text) for every NORMAL string
    literal in the source. Doc comments and char literals are
    ignored; raw strings are out of style policy (none in tree)."""
    i = 0
    n = len(src)
    while i < n:
        c = src[i]
        if c == '"':
            j = i + 1
            buf = []
            while j < n:
                ch = src[j]
                if ch == "\\" and j + 1 < n:
                    buf.append(src[j : j + 2])
                    j += 2
                    continue
                if ch == '"':
                    yield i, "".join(buf)
                    i = j + 1
                    break
                buf.append(ch)
                j += 1
            else:  # unterminated (shouldn't happen in valid code)
                break
            continue
        if c == "/" and src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j + 1
            continue
        if c == "/" and src.startswith("/*", i):
            j = src.find("*/", i)
            i = n if j < 0 else j + 2
            continue
        i += 1


def joined_literal_at(src: str, lit_off: int, lit: str) -> str:
    """Resolve a multi-line Rust string (a `\\` continuation) into the
    single runtime string: a backslash-newline-continuation joins into one line
    `head tail` (Rust strips the backslash-newline-indent run)."""
    if "\\\n" not in lit or lit_off + len(lit) + 1 >= len(src):
        return lit
    # Re-scan forward from lit_off for the full concatenation chain.
    out = lit
    pos = lit_off + len(lit) + 1
    ws = re.compile(r'\s*"')
    m = ws.match(src, pos)
    while m:
        q = src.find('"', m.end())
        if q < 0:
            break
        j = q + 1
        buf = []
        while j < len(src):
            if src[j] == "\\" and j + 1 < len(src):
                buf.append(src[j : j + 2])
                j += 2
                continue
            if src[j] == '"':
                break
            buf.append(src[j])
            j += 1
        out += "".join(buf)
        pos = j + 1
        m = ws.match(src, pos)
    # Rust's \<newline><indent> strips to nothing; the idiomatic tree
    # writes the continuation with a single leading space preserved
    # at the start of the tail — normalize the collapsed run to one
    # space, exactly what the compiler produces.
    out = re.sub(r"[ \t]+", lambda m2: m2.group(0) if m2.start() == 0 else " ", out)
    return out


def unescape(s: str) -> str:
    out = []
    i = 0
    while i < len(s):
        if s[i] == "\\" and i + 1 < len(s):
            two = s[i : i + 2]
            out.append(
                {"\\n": "\n", "\\t": "\t", "\\r": "\r", '\\"': '"', "\\\\": "\\"}.get(
                    two, two
                )
            )
            i += 2
            continue
        out.append(s[i])
        i += 1
    return "".join(out)


def scan(dirs, call_re, kind: str):
    """Collect {(msgid): [file:line refs]} for literal call sites."""
    found: dict[str, list[str]] = {}
    for d in dirs:
        if not d.is_dir():
            continue
        for rs in sorted(d.rglob("*.rs")):
            src = rs.read_text(encoding="utf-8")
            rel = rs.relative_to(ROOT).as_posix()
            for off, lit in rust_string_literals(src):
                head = src[max(0, off - 120) : off + 1]  # include the opening quote
                m = call_re.search(head)
                if m is None:
                    continue
                # The call must be THIS literal's call: nothing but
                # whitespace may sit between the call head and the
                # opening quote (a bare 120-char window otherwise
                # catches a NEIGHBORING call — non-message strings
                # like "/org/bluez/hci0" ride in that way).
                if head[m.end() :].strip():
                    continue
                text = unescape(joined_literal_at(src, off, lit))
                if len(text.strip()) < MIN_LEN:
                    continue
                # Dynamic lines ({} placeholders) are not translated:
                # the runtime text embeds device identities, counts and
                # paths — the documented policy (po/README.md) keeps
                # them English by design.
                if "{" in text and kind == "logs":
                    continue
                line = src.count("\n", 0, off) + 1
                found.setdefault(text, []).append(f"{rel}:{line}")
    found = {k: v for k, v in found.items() if k.strip()}
    for refs in found.values():
        refs.sort()
    return found


# ---------------------------------------------------------------------------
# .pot emission
# ---------------------------------------------------------------------------

def po_escape(s: str) -> str:
    return (
        s.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\t", "\\t")
    )


def wrap_po_line(s: str) -> list[str]:
    """Wrap at ~77 columns the way msgcat output does (a translator's
    diff-friendly layout; exact wrapping is cosmetic)."""
    if len(s) <= 77:
        return [s]
    words = s.split(" ")
    lines = [""]
    for w in words:
        cand = (lines[-1] + " " + w).strip()
        if len(cand) > 75:
            lines.append(w)
        else:
            lines[-1] = cand
    return lines


def write_pot(path: Path, domain: str, entries: dict[str, list[str]]):
    now = datetime.datetime.now().strftime("%Y-%m-%d %H:%M+0000")
    # standard empty-msgid header (a valid .pot starts msgid ""/msgstr "")
    header = f"""# ASHA Manager — {domain} translations.
# Package: asha-manager
#
msgid ""
msgstr ""
"Project-Id-Version: ASHA Manager 0.0.1\\n"
"Report-Msgid-Bugs-To: https://github.com/ja4e/asha-manager/issues\\n"
"POT-Creation-Date: {now}\\n"
"PO-Revision-Date: YEAR-MO-DA HO:MI+ZONE\\n"
"Last-Translator: FULL NAME <EMAIL@ADDRESS>\\n"
"Language-Team: LANGUAGE <LL@li.org>\\n"
"Language: \\n"
"MIME-Version: 1.0\\n"
"Content-Type: text/plain; charset=UTF-8\\n"
"Content-Transfer-Encoding: 8bit\\n"
"""

    parts = [header.rstrip("\n")]
    for msgid in sorted(entries):
        refs = entries[msgid]
        parts.append("")
        parts.append(f"#: {' '.join(refs[:3])}" + (" …" if len(refs) > 3 else ""))
        esc = po_escape(msgid)
        if "\n" in esc or len(esc) > 77:
            body = wrap_po_line(esc)
            parts.append('msgid ""')
            for i, seg in enumerate(body):
                tail = "\\n" if i == len(body) - 1 and "\n" in esc else ""
                parts.append(f'"{seg}{tail}"')
        else:
            parts.append(f'msgid "{esc}"')
        parts.append('msgstr ""')
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(parts) + "\n", encoding="utf-8")
    print(f"{path.relative_to(ROOT)}: {len(entries)} msgids")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--gui", action="store_true")
    ap.add_argument("--logs", action="store_true")
    ap.add_argument("--all", action="store_true")
    args = ap.parse_args()
    if not (args.gui or args.logs):
        args.all = True
    if args.gui or args.all:
        gui = scan(GUI_DIRS, TR_CALL, "gui")
        write_pot(PO_DIR / "asha-manager-gui.pot", "GUI", gui)
    if args.logs or args.all:
        logs = scan(LOG_DIRS, LOGGER_CALL, "logs")
        sink = scan([CRATES / "asha-sink-app" / "src"], SINK_LINE, "sink-lines")
        for k, v in sink.items():
            logs.setdefault(k, []).extend(v)
        write_pot(PO_DIR / "asha-manager-logs.pot", "logs", logs)
    # LINGUAS + stats for the summary
    return 0


if __name__ == "__main__":
    sys.exit(main())
