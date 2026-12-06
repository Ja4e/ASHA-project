"""Keep the catalog documentation in step with the annotated defaults.

The annotated comment above each registered setting in
asha_manager/config/defaults.py is the single source of truth:

    # [SECTION.KEY] Description sentence(s) ...
    # Values: domain text.
    # CLI: --flag | ENV: NAME
    "KEY": default,

Usage (from the project root):

    python validation/doc_sync.py --check   # report drift, exit 1 if any
    python validation/doc_sync.py --write   # rewrite the generated parts

Generated parts:
- validation/configurability_matrix.csv: the ``description``, ``default``,
  ``environment_default_name`` and ``cli_catalog_flag`` columns (other columns
  are evidence and are never touched).
- wiki/Configuration-<SECTION>.md: the description paragraph and the
  "Values / validation" line of every ``### `KEY``` entry. Everything else in
  an entry (Default block, curated paragraphs, bullets, notes) is
  kept; a curated narrative that is not a version of the description stays
  after the refreshed description.
- CONFIGURATION.md "Complete registered catalog" table and its count line.

Stdlib only; it imports the package to read the registry and catalog names.
"""
import argparse
import csv
import io
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]  # project root
sys.path.insert(0, str(ROOT))

from asha_manager.config.settings import configuration_options  # noqa: E402

DEFAULTS_PY = ROOT / 'asha_manager/config/defaults.py'
MATRIX = Path(__file__).resolve().parent / 'configurability_matrix.csv'
WIKI = ROOT / 'wiki'
CONFIGURATION = ROOT / 'CONFIGURATION.md'


def annotations():
    """{key: {'description', 'values', 'cli', 'env'}} parsed from defaults.py."""
    result, current, lines = {}, None, []
    header = re.compile(r'^\s*# \[([A-Z0-9_.]+)\]\s?(.*)$')
    comment = re.compile(r'^\s*#\s?(.*)$')

    def flush():
        if current is None:
            return
        text, values, cli, state = [], [], [], 'description'
        for line in lines:
            if line.startswith('Values:'):
                state, line = 'values', line[len('Values:'):]
            elif line.startswith('CLI:'):
                state = 'cli'
            {'description': text, 'values': values, 'cli': cli}[state].append(line.strip())
        m = re.match(r'CLI:\s*(\S+)\s*\|\s*ENV:\s*(\S+)', ' '.join(cli))
        result[current] = {'description': ' '.join(t for t in text if t),
                           'values': ' '.join(v for v in values if v),
                           'cli': m.group(1) if m else '', 'env': m.group(2) if m else ''}

    for raw in DEFAULTS_PY.read_text().splitlines():
        m = header.match(raw)
        if m:
            flush()
            current, lines = m.group(1), [m.group(2)]
            continue
        if current is not None:
            c = comment.match(raw)
            if c and raw.strip().startswith('#'):
                lines.append(c.group(1))
                continue
            flush()
            current, lines = None, []
    flush()
    return result


def default_json(value):
    return json.dumps(value, ensure_ascii=False)


def default_markdown(value):
    return json.dumps(value, ensure_ascii=False, indent=2)


# ---------------------------------------------------------------- matrix
def sync_matrix(notes, write):
    text = MATRIX.read_text()
    rows = list(csv.DictReader(io.StringIO(text)))
    fieldnames = list(rows[0].keys())
    options = {o.key: o.default for o in configuration_options()}
    drift = []
    for row in rows:
        key = row['key']
        note = notes.get(key)
        if note is None:
            drift.append(f'matrix: {key} has no annotated comment')
            continue
        expected = {'description': note['description'],
                    'default': default_json(options[key]),
                    'environment_default_name': note['env'] or row['environment_default_name'],
                    'cli_catalog_flag': note['cli'] or row['cli_catalog_flag']}
        for column, value in expected.items():
            if row[column] != value:
                drift.append(f'matrix: {key}.{column}')
                row[column] = value
    missing = sorted(set(options) - {r['key'] for r in rows})
    drift += [f'matrix: registered {key} has no row' for key in missing]
    if write and drift:
        out = io.StringIO()
        writer = csv.DictWriter(out, fieldnames=fieldnames, lineterminator='\n')
        writer.writeheader()
        writer.writerows(rows)
        MATRIX.write_text(out.getvalue())
    return drift


# ---------------------------------------------------------------- wiki
ENTRY = re.compile(r'^### `([A-Z0-9_.]+)`\n', re.M)


def wiki_values(values):
    # The wiki links the shared numeric-wrapper explanation instead of "see header".
    return (values or 'see description.').replace(
        'numeric wrapper (see header)',
        'numeric wrapper (see [Numeric wrappers](Configuration-Reference#numeric-wrappers))')


def render_entry(key, note, default):
    """A complete new entry, used when a registered key has no wiki entry."""
    parts = [f'### `{key}`', '', note['description'], '', '**Default:**', '', '```json',
             default_markdown(default), '```', '',
             f"**Values / validation:** {wiki_values(note['values'])}", '']
    if note['cli']:
        parts.append(f"- **CLI:** `{note['cli']}`")
    if note['env']:
        parts.append(f"- **Environment:** `{note['env']}`")
    parts.append(canonical_bullet(key))
    return '\n'.join(parts) + '\n\n'


_MISSING = object()


def sync_default(lines, default):
    """Keep the entry's Default in step with DEFAULTS.

    A fenced ```json block or an inline `**Default:** `value`` is rewritten only
    when its parsed value differs, in its existing format. A Python-expression
    default (e.g. LOCK.DIR) is left alone. A missing Default gets a json block
    before the Values line.
    """
    if default is _MISSING:
        return
    for k, line in enumerate(lines):
        if line == '**Default:**':
            start = next((j for j in range(k + 1, len(lines)) if lines[j] == '```json'), None)
            end = next((j for j in range(start + 1, len(lines)) if lines[j] == '```'), None) if start is not None else None
            if end is None:
                return
            try:
                current = json.loads('\n'.join(lines[start + 1:end]))
            except ValueError:
                current = _MISSING
            if current is _MISSING or current != default:
                lines[start + 1:end] = default_markdown(default).split('\n')
            return
        if line.startswith('**Default:** `') and line.endswith('`'):
            try:
                current = json.loads(line[len('**Default:** `'):-1])
            except ValueError:
                current = _MISSING
            if current is _MISSING or current != default:
                lines[k] = f'**Default:** `{default_json(default)}`'
            return
        if line.startswith('**Default'):
            return  # expression or other curated form
    index = next((k for k, line in enumerate(lines) if line.startswith('**Values / validation:**')), None)
    if index is not None:
        lines[index:index] = ['**Default:**', '', '```json', *default_markdown(default).split('\n'), '```', '']


def canonical_bullet(key):
    """The canonical-name bullet of one entry (registered id above, canonical hierarchical name here)."""
    option = next(o for o in configuration_options() if o.key == key)
    return (f"- **Canonical name:** `{option.canonical_key}` "
            f"(CLI `{option.canonical_cli_flag}`, ENV `{option.canonical_env_name}`); "
            f"the registered name above and its own CLI/ENV names stay accepted")


def ensure_canonical_bullet(lines, key):
    bullet = canonical_bullet(key)
    existing = next((k for k, line in enumerate(lines) if line.startswith('- **Canonical name:**')), None)
    if existing is not None:
        lines[existing] = bullet
        return
    first = next((k for k, line in enumerate(lines) if line.startswith('- **')), None)
    if first is None:
        first = len(lines)
        while first > 0 and lines[first - 1] == '':
            first -= 1
        lines[first:first] = ['', bullet]
    else:
        lines[first:first] = [bullet]


def update_entry(body, note, default=_MISSING, key=None):
    """Refresh the description paragraph and the Values line of one entry in place.

    Everything else (Default block format, curated paragraphs, extra bullets,
    notes) is kept. An older version of the description (similar
    text) is replaced; a curated narrative that is not a version of it is kept
    after the refreshed description.
    """
    import difflib
    lines = body.split('\n')
    desc = note['description']
    # Plain paragraphs of the entry head, before the Default block.
    paragraphs, k = [], 1
    while k < len(lines):
        if lines[k] == '':
            k += 1
            continue
        j = k
        while j < len(lines) and lines[j] != '':
            j += 1
        text = ' '.join(line.strip() for line in lines[k:j])
        if text.startswith(('**Default', '- **', '**Values', '```')):
            break
        paragraphs.append((k, j, text))
        k = j
    def similarity(text):
        if text == desc or text in desc:
            return 1.0
        return difflib.SequenceMatcher(None, text, desc).ratio()
    scored = [(similarity(text), i, j) for i, j, text in paragraphs]
    best = max(scored, default=None)
    if best is not None and best[0] >= 0.5:
        # An older version of the description, wherever it sits in the head.
        _score, i, j = best
        if ' '.join(line.strip() for line in lines[i:j]) != desc:
            lines[i:j] = [desc]
    else:
        # Curated narrative only: the registered description goes first.
        i = paragraphs[0][0] if paragraphs else 1
        while i < len(lines) and lines[i] == '':
            i += 1
        lines[i:i] = [desc, '']
    values = f"**Values / validation:** {wiki_values(note['values'])}"
    index = next((k for k, line in enumerate(lines) if line.startswith('**Values / validation:**')), None)
    if index is not None:
        lines[index] = values
    else:
        bullet = next((k for k, line in enumerate(lines) if line.startswith('- **CLI:**')), None)
        # Insert before the whole bullet list (e.g. a leading "Cached field"
        # bullet), never inside it.
        while bullet is not None and bullet > 0 and lines[bullet - 1].startswith('- '):
            bullet -= 1
        if bullet is None:
            bullet = len(lines) - 1
            while bullet > 0 and lines[bullet - 1] == '':
                bullet -= 1
        lines[bullet:bullet] = [values, '']
    sync_default(lines, default)
    if key is not None:
        ensure_canonical_bullet(lines, key)
    return '\n'.join(lines)


def sync_wiki(notes, write):
    options = {o.key: o.default for o in configuration_options()}
    drift, seen = [], set()
    for page in sorted(WIKI.glob('Configuration-*.md')):
        text = page.read_text()
        matches = list(ENTRY.finditer(text))
        if not matches:
            continue
        pieces = [text[:matches[0].start()]]
        for i, m in enumerate(matches):
            end = matches[i + 1].start() if i + 1 < len(matches) else len(text)
            body = text[m.start():end]
            key = m.group(1)
            if key in options and key in notes:
                seen.add(key)
                new_body = update_entry(body, notes[key], options[key], key=key)
                if new_body != body:
                    drift.append(f'wiki: {page.name}: {key}')
                body = new_body
            pieces.append(body)
        new_text = ''.join(pieces)
        if write and new_text != text:
            page.write_text(new_text)
    drift += [f'wiki: registered {key} has no entry' for key in sorted(set(options) - seen)]
    return drift


# ---------------------------------------------------------------- CONFIGURATION.md catalog
def sync_catalog(notes, write):
    text = CONFIGURATION.read_text()
    start = text.index('## Complete registered catalog\n')
    table_start = text.index('| Setting |', start)
    end = table_start
    lines = text[table_start:].split('\n')
    count = 0
    for line in lines:
        if not line.startswith('|'):
            break
        count += 1
        end += len(line) + 1
    options = list(configuration_options())
    rows = ['| Setting | Canonical name | Default-namespace ENV | Registered-name CLI | Default |', '|---|---|---|---|---|']
    for option in options:
        note = notes.get(option.key, {})
        default = default_json(option.default).replace('|', '\\|')
        rows.append(f"| `{option.key}` | `{option.canonical_key}` | `{note.get('env', '')}` | `{note.get('cli', '')}` | `{default}` |")
    table = '\n'.join(rows) + '\n'
    intro_old = text[start:table_start]
    intro_new = re.sub(r'\d+ registered settings\.', f'{len(options)} registered settings.', intro_old)
    new_text = text[:start] + intro_new + table + text[end:]
    drift = [] if new_text == text else ['CONFIGURATION.md: catalog table']
    if write and drift:
        CONFIGURATION.write_text(new_text)
    return drift


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--check', action='store_true')
    mode.add_argument('--write', action='store_true')
    args = parser.parse_args()
    notes = annotations()
    registered = {o.key for o in configuration_options()}
    problems = [f'defaults.py: {key} has no annotated comment' for key in sorted(registered - set(notes))]
    problems += [f'defaults.py: {key} has no Values line' for key in sorted(registered)
                 if key in notes and not notes[key]['values']]
    drift = sync_matrix(notes, args.write) + sync_wiki(notes, args.write) + sync_catalog(notes, args.write)
    for line in problems + drift:
        print(line)
    print(f'{len(registered)} settings; {len(problems)} annotation problems; {len(drift)} drifted items'
          + (' (rewritten)' if args.write and drift else ''))
    return 1 if (problems or (drift and args.check)) else 0


if __name__ == '__main__':
    sys.exit(main())

