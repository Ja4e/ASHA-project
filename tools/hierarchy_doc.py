# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Generate docs/config/HIERARCHY.md: the canonical hierarchy and its compatibility rules.

    python tools/hierarchy_doc.py --check   # exit 1 if stale
    python tools/hierarchy_doc.py --write   # regenerate

Everything is derived from the canonical registry (tools/registry_data.py:
asha-config's registry.json — canonical names, alias tables, statuses),
so the page cannot drift from the data.

Re-homed from the legacy Python tree's validation directory and
re-pointed at the registry; imports nothing from the retired package.
"""
import argparse
import collections
import sys
from pathlib import Path

import registry_data

TARGET = registry_data.ROOT / 'docs' / 'config' / 'HIERARCHY.md'

HEAD = '''# Configuration hierarchy

[Documentation index](../README.md) · [All sections](README.md) · [Recommendations](RECOMMENDATIONS.md)

Every setting has a **canonical hierarchical name** (for example `AUDIO.LATENCY.LAT1`) next to the
**registered name** it has always had (`AUDIO.LAT1`). Both spellings are accepted everywhere - JSON file,
command line, environment, session overlay - and always address the same setting. Nothing about a
setting changes except where it is filed: defaults, types, validation, precedence, restart behavior and
runtime effect are identical. The canonical names group settings by the component that owns them
(`BLUETOOTH.*`, `ASHA.*`, `AUDIO.*`, `TRANSPORT.*`, `PROTOCOL.*`, `RUNTIME.*`, `APP.*`, `UI.*`,
`PERSISTENCE.*`, `LOGGING.*`, `DIAGNOSTICS.*`).

## Naming and precedence

| Channel | Canonical spelling | Older spelling (still accepted) |
|---|---|---|
| JSON | nested path, `{"AUDIO": {"LATENCY": {"LAT1": 80}}}` | `{"AUDIO": {"LAT1": 80}}`, the historical GATT spellings, the pre-v1 layout |
| CLI | `--audio-latency-lat1` | `--audio-lat1`, `--lat1`, every other registered flag |
| ENV | `ASHA_AUDIO_LATENCY_LAT1` | `ASHA_AUDIO_LAT1` |

* **Across sources nothing changed:** ENV > CLI > JSON file > default; `ENV.CLI_OVER_ENV` swaps ENV and CLI only.
* **Within one source, the canonical name wins** over the registered name and its older aliases. When both
  spellings are present with different values a warning names both and the winner (JSON: at start-up
  validation; ENV and CLI: at bootstrap). Equal values are not a conflict.
* **Alias families keep their existing rules below the canonical name:** the historical GATT file
  spellings (`GATT.Volume.Value`) still beat the flat registered name; `DBUS.*` still beats its `BT.*`
  compatibility alias; `SCAN.COMMAND` still beats `SCAN.ON_CMD`.
* **A mixed CLI** (`--lat1 5 --audio-latency-lat1 6`) resolves to the canonical flag's value whatever the order.
* **Fixed names:** the environment prefix anchor is still only `ASHA_ENV_PREFIX`; the `ENV.*_KEY` names
  stay absolute (a custom `ENV.DELAY_SECONDS_KEY` still replaces the derived names of
  `DELAY.CONNECTION_SECONDS`).
* **Legacy-name notice:** a config file that uses registered names logs one consolidated warning listing
  the canonical names. It is informational; the file keeps working.

## Saving

GTK Apply/Reset, automatic latency saves and session saves write the **canonical path** and remove the
older spelling of the same setting in the same atomic write, so a saved value is never shadowed by an
older location. Everything else in the file is preserved. A file whose `AUDIO.LATENCY` is not an object
is left unchanged and reported.

## Restart behavior is pinned per setting

How a runtime edit takes effect (`live`, `backend_restart`, `session_restart`) is recorded per setting
(`config/hierarchy.py`, `PINNED_CHANGE_CLASS`) from the behavior before the hierarchy existed. It is
**not** derived from the canonical prefix: `AUDIO.PACKET_LOSS.*` is a session-restart group although
other `AUDIO.*` groups are backend-restart, and only `AUDIO.LATENCY.LAT1/LAT2` apply live.

## Error and warning messages

Validation messages name the canonical setting and keep the registered name in parentheses:
`AUDIO.LATENCY.LAT1 (legacy AUDIO.LAT1): 'x' (str); expected int; coercion failed`.

'''


def build():
    options = registry_data.configuration_options()
    alias_ids = set(registry_data.alias_ids())
    status_by_id = registry_data.status_by_id()
    canonical = lambda rid: registry_data.canonical_name(rid)  # noqa: E731
    by_group = collections.defaultdict(list)
    for o in options:
        if o.key in alias_ids:
            continue
        by_group[o.canonical_key.rsplit('.', 1)[0]].append(o)
    out = [HEAD.rstrip('\n'), '']
    out.append('## Settings that are not plain active settings\n')
    out.append('| Canonical name | Registered name | Status | Note |')
    out.append('|---|---|---|---|')
    notes = {'reserved': 'registered and validated, no effect; kept (not removed)',
             'accept-only-false': 'accepts only `false`; no feature exists behind it',
             'deprecated': 'only used by the legacy poll-mode readiness path'}
    for rid, status in sorted(status_by_id.items(), key=lambda kv: canonical(kv[0])):
        if status == 'compat-alias':
            continue
        out.append(f'| `{canonical(rid)}` | `{rid}` | {status} | {notes.get(status, "")} |')
    out += ['', '## Compatibility aliases (registered ids that resolve to another setting)\n',
            '| Alias | Resolves to | Canonical name |', '|---|---|---|']
    targets = dict(registry_data.compatibility_keys(), **{'SCAN.ON_CMD': 'SCAN.COMMAND'})
    for alias in sorted(targets):
        out.append(f'| `{alias}` | `{targets[alias]}` | `{canonical(alias)}` |')
    file_aliases = registry_data.file_aliases()
    out += ['', '## Historical file spellings\n', '| Registered name | Older nested JSON spelling |', '|---|---|']
    for rid in sorted(file_aliases):
        out.append(f'| `{rid}` | `{file_aliases[rid]}` |')
    out += ['', '## Canonical hierarchy', '',
            f'{sum(len(v) for v in by_group.values())} settings in {len(by_group)} groups. '
            'Each row lists the registered name; its CLI flag and ENV name follow the pattern above '
            '(canonical flag `--` + lower-case name with `.`/`_` as `-`; ENV `ASHA_` + name with `.` as `_`).', '']
    current = None
    for group in sorted(by_group):
        top = group.split('.')[0]
        if top != current:
            out += [f'### {top}', '']
            current = top
        out += [f'#### `{group}`', '', '| Canonical name | Registered name | Status |', '|---|---|---|']
        for o in sorted(by_group[group], key=lambda o: o.canonical_key):
            status = status_by_id.get(o.key, 'active')
            out.append(f'| `{o.canonical_key}` | `{o.key}` | {status} |')
        out.append('')
    return '\n'.join(out).rstrip('\n') + '\n'


def main(argv=None):
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--check', action='store_true')
    mode.add_argument('--write', action='store_true')
    args = parser.parse_args(argv)
    text = build()
    if args.write:
        TARGET.write_text(text, encoding='utf-8')
        print(f'{TARGET.name}: written')
        return 0
    if not TARGET.exists() or TARGET.read_text(encoding='utf-8') != text:
        print(f'{TARGET.name}: stale; run --write')
        return 1
    print(f'{TARGET.name}: up to date')
    return 0


if __name__ == '__main__':
    sys.exit(main())
