# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Generate config.example.json: every registered setting at its default.

The file sits next to config.json in the project root. JSON has no comments,
so it contains values only; descriptions live in the docs/config/ section pages and
the configurability matrix.

Usage (from the project root):

    python tools/example_config.py --check   # exit 1 if stale
    python tools/example_config.py --write   # regenerate

Re-homed from the legacy Python tree's validation directory and
re-pointed at the canonical registry (tools/registry_data.py reads
asha-config's registry.json); imports nothing from the retired package. The
key set is the settings registry, written in the CANONICAL hierarchical
layout: AUDIO.LAT1 is {"AUDIO": {"LATENCY": {"LAT1": ...}}}. Order
follows the canonical names. The older flat layout (e.g. {"AUDIO":
{"LAT1": ...}}) is still accepted by the loader.

The compatibility alias ids (registry alias_ids, for example
PROCESS.SCAN_WAIT_TIMEOUT for APP.SCANNER_PROC_WAIT_TIMEOUT) are left
out: their setting is already present under its canonical name, the
canonical name wins when both are in one file, and
PROCESS.SCAN_WAIT_TIMEOUT's catalog value differs from the canonical
default, which would warn at every start.
"""
import argparse
import json
import sys
from pathlib import Path

import registry_data

TARGET = registry_data.ROOT / 'config.example.json'
INDENT = 8          # the layout of the repository config.json


def build():
    options = sorted(
        (o for o in registry_data.configuration_options() if o.key not in registry_data.alias_ids()),
        key=lambda o: o.canonical_key.split('.'))
    data = {}
    for option in options:
        *parents, leaf = option.canonical_key.split('.')
        node = data
        for part in parents:
            node = node.setdefault(part, {})
        node[leaf] = option.default
    return data


def render():
    return json.dumps(build(), indent=INDENT, ensure_ascii=False, allow_nan=False) + '\n'


def leaves(data, prefix=''):
    """Dotted leaf keys of a config mapping, as the registry names them."""
    out = {}
    for key, value in data.items():
        dotted = f'{prefix}.{key}' if prefix else key
        if isinstance(value, dict) and dotted in NESTED_SECTIONS:
            out.update(leaves(value, dotted))
        else:
            out[dotted] = value
    return out


# Mappings that hold settings (every canonical group); every other dict value,
# such as the thread-role map, is itself one setting.
NESTED_SECTIONS = {'.'.join(o.canonical_key.split('.')[:i])
                   for o in registry_data.configuration_options()
                   for i in range(1, len(o.canonical_key.split('.')))}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--check', action='store_true')
    mode.add_argument('--write', action='store_true')
    args = parser.parse_args(argv)
    text = render()
    count = len(leaves(build()))
    if args.write:
        TARGET.write_text(text, encoding='utf-8')
        print(f'{TARGET.name}: {count} settings written')
        return 0
    current = TARGET.read_text(encoding='utf-8') if TARGET.exists() else None
    if current != text:
        print(f'{TARGET.name} is stale or missing; run --write')
        return 1
    print(f'{TARGET.name}: {count} settings; up to date')
    return 0


if __name__ == '__main__':
    sys.exit(main())
