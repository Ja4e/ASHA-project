#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Extract the asha_manager configuration registry into registry.json.

Three modes:

  extract_registry.py [OUT]           generate (OUT defaults to the tree's
                                      asha-config/src/registry.json)
  (The --check generator mode was retired together with the asha_manager
  package it imported; use --verify.)
                                      from the live Python modules and require
                                      the existing file to be byte-identical
                                      (drift in either direction fails)
  extract_registry.py --verify [PATH] B2 structural validation: validate the
                                      registry FILE alone against the pinned
                                      invariant list — the stdlib-JSON twin of
                                      the jq validator (asha-rust/scripts/
                                      registry_check.sh) and the asha-config
                                      integrity test. Imports NOTHING from
                                      asha_manager; this is the mode that
                                      survives the legacy package (plan C4).

The generator imports the REAL Python registry modules (defaults,
hierarchy, keymap, catalog, schema) from the audited source tree. This is
the compatibility guarantee while the package lives: the Rust registry is
checked (never silently assumed) to match the Python registry, so
defaults, canonical hierarchical names, aliases, CLI/ENV names and schema
constraints are identical by construction.
"""

import json
import os
import sys
from pathlib import Path

# The source tree to import the live Python registry from: defaults to
# the repository this script lives in (<repo>/asha-rust/scripts/...),
# overridable with the ASHA_REGISTRY_REPO environment variable. (The
# historical default was a hardcoded audit-phase path that no longer
# exists, and out-of-tree runs wrote their output relative to the
# caller's cwd — both fixed in .)
REPO = Path(
    os.environ.get(
        "ASHA_REGISTRY_REPO",
        str(Path(__file__).resolve().parents[2]),
    )
)

DEFAULT_OUT = (
    Path(__file__).resolve().parents[1]
    / "crates/asha-config/src/registry.json"
)


class _Encoder(json.JSONEncoder):
    """Schema rules embed Python classes for the `type` field; serialize
    them by name ('int', 'bool', ...). Everything else must be plain JSON."""

    def default(self, o):
        if isinstance(o, type):
            return o.__name__
        return super().default(o)


def _serialize(registry):
    return json.dumps(registry, indent=1, sort_keys=False, cls=_Encoder) + "\n"


def _summary(registry):
    return (
        f"{len(registry['options'])} options, {len(registry['schema'])} schema rules, "
        f"{len(registry['canonical'])} canonical mappings, "
        f"{len(registry['file_aliases'])} file aliases"
    )


def verify(path):
    """Structural validation of the registry file alone (B2).

    The same invariant list as the jq validator and the asha-config
    integrity test: pinned counts, keyset equalities, the canonical
    alias collapse, the status census, subset closure and CLI/ENV
    addressability. Stdlib json only.
    """
    checks = []

    def check(name, ok):
        checks.append((name, ok))

    try:
        data = json.loads(Path(path).read_text())
    except ValueError as e:
        print(f"verify: FAIL — {path} does not parse as JSON: {e}", file=sys.stderr)
        return 1

    options = data["options"]
    keys = [o["key"] for o in options]
    keyset = set(keys)
    check("options count = 683", len(options) == 683)
    check("option keys are unique", len(keys) == len(keyset))
    check("schema count = 683", len(data["schema"]) == 683)
    check("defaults sections = 36", len(data["defaults"]) == 36)
    leaves = sum(
        len(v) if isinstance(v, dict) else 1 for v in data["defaults"].values()
    )
    check("defaults leaves = 674", leaves == 674)
    check("alias_ids = 7", len(data["alias_ids"]) == 7)
    canonical = data["canonical"]
    check("canonical keyset == options keyset", set(canonical) == keyset)
    check(
        "canonical maps 683 names onto 676 distinct targets",
        len(canonical) == 683 and len(set(canonical.values())) == 676,
    )
    check(
        "schema keyset == options keyset",
        set(data["schema"]) == keyset,
    )
    check(
        "pinned_change_class keyset == options keyset",
        set(data["pinned_change_class"]) == keyset,
    )
    file_aliases = data["file_aliases"]
    check("file_aliases = 8, keys registered", len(file_aliases) == 8 and set(file_aliases) <= keyset)
    compat = data["compatibility_keys"]
    check(
        "compatibility_keys aliases and targets registered",
        set(compat) <= keyset and set(compat.values()) <= keyset,
    )
    status = data["status"]
    census = {}
    for value in status.values():
        census[value] = census.get(value, 0) + 1
    check(
        "status census 18 = 8 reserved + 7 compat-alias + 2 accept-only-false + 1 deprecated",
        census == {"reserved": 8, "compat-alias": 7, "accept-only-false": 2, "deprecated": 1},
    )
    check(
        "compat-alias statuses == alias_ids",
        {k for k, v in status.items() if v == "compat-alias"} == set(data["alias_ids"]),
    )
    check(
        "int_strict_keys (56) subset options",
        len(data["int_strict_keys"]) == 56 and set(data["int_strict_keys"]) <= keyset,
    )
    check(
        "profile_excluded (6) subset options",
        len(data["profile_excluded"]) == 6 and set(data["profile_excluded"]) <= keyset,
    )
    check(
        "every option carries cli_flag and env_name (registered + canonical)",
        all(
            o["cli_flag"] and o["env_name"] and o["canonical_cli_flag"] and o["canonical_env_name"]
            for o in options
        ),
    )
    check(
        "cli_aliases legacy spellings present (>150)",
        len(data["cli_aliases"]) > 150,
    )

    failed = [name for name, ok in checks if not ok]
    for name, ok in checks:
        print(f"{'PASS' if ok else 'FAIL'}  {name}")
    print(f"verify: {len(checks) - len(failed)} passed, {len(failed)} failed ({path})")
    return 1 if failed else 0


def main() -> None:
    argv = [a for a in sys.argv[1:] if a not in ("--check", "--verify")]
    verify_mode = "--verify" in sys.argv[1:]
    if not verify_mode:
        # The --check generator (and bare generation) was retired together
        # together with the asha_manager package it imported.
        print("extract_registry.py: generation was retired at "
              "together with the asha_manager package it imported; use --verify",
              file=sys.stderr)
        raise SystemExit(2)
    out = Path(argv[0] if argv else str(DEFAULT_OUT))
    raise SystemExit(verify(out))


if __name__ == "__main__":
    main()
