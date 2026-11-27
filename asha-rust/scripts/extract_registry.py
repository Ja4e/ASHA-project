#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Registry consistency checks for asha-config's registry.json.

The Rust configuration registry (crates/asha-config/src/registry.json)
is the single source of truth for the option surface (defaults, CLI
flags, env names, schema, canonical map, pinned change classes). This
script verifies its STRUCTURE invariants so a malformed edit cannot
land silently:

    python -B asha-rust/scripts/extract_registry.py --verify

Checks (each PASS/FAIL, exit 1 on any FAIL):

* options count, uniqueness and the matching schema keyset;
* the defaults tree's section and leaf counts;
* alias_ids membership;
* the canonical map: keyset == options keyset, and the collapsed
  target count;
* pinned_change_class covers exactly the options.

Run from the repository root (or asha-rust/); the registry path
resolves relative to this file either way.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

# The registry, resolved relative to this script (asha-rust/scripts/):
# works from the repository root and from asha-rust/ itself.
REGISTRY = Path(__file__).resolve().parent.parent / "crates" / "asha-config" / "src" / "registry.json"

FAILURES = 0


def check(label: str, ok: bool) -> None:
    global FAILURES
    print(("PASS  " if ok else "FAIL  ") + label)
    if not ok:
        FAILURES += 1


def load(path: Path) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as e:
        print(f"verify: FAIL — {path} does not parse as JSON: {e}", file=sys.stderr)
        raise SystemExit(1)


def verify(path: Path) -> int:
    data = load(path)

    options = data["options"]
    keys = [o["key"] for o in options]
    keyset = set(keys)
    check("options count = 708", len(options) == 708)
    check("option keys are unique", len(keys) == len(keyset))
    check("schema count = 708", len(data["schema"]) == 708)
    check("defaults sections = 37", len(data["defaults"]) == 37)
    leaves = sum(
        len(v) if isinstance(v, dict) else 1 for v in data["defaults"].values()
    )
    check("defaults leaves = 700", leaves == 700)
    check("alias_ids = 7", len(data["alias_ids"]) == 7)
    canonical = data["canonical"]
    # The canonical keyset is exactly the registered options.
    check(
        "canonical keyset == options keyset",
        set(canonical.keys()) == keyset,
    )
    check(
        "canonical maps 708 names onto 701 distinct targets",
        len(canonical) == 708 and len(set(canonical.values())) == 701,
    )
    check("schema keyset == options keyset", set(data["schema"].keys()) == keyset)
    check(
        "pinned_change_class keyset == options keyset",
        set(data["pinned_change_class"].keys()) == keyset,
    )
    return 1 if FAILURES else 0


def main() -> int:
    if "--verify" not in sys.argv[1:]:
        print(__doc__)
        print("usage: extract_registry.py --verify", file=sys.stderr)
        return 2
    if not REGISTRY.is_file():
        print(f"verify: FAIL — {REGISTRY} is missing", file=sys.stderr)
        return 1
    return verify(REGISTRY)


if __name__ == "__main__":
    raise SystemExit(main())
