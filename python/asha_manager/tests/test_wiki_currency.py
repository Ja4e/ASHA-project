"""The wiki's per-key entries and page-level counts match the
registry.  doc_sync.py --check already covers each entry's description and
"Values / validation" line; this covers the parts doc_sync does not touch:
the Default block, the CLI/Environment bullets, entry presence, page header
counts, the Reference section index, the sidebar, and the totals on Home and
README.  PENDING matrix keys must be labelled as not operational.
"""
import csv
import json
import pathlib
import re

import pytest

from asha_manager.config.settings import configuration_options

ROOT = pathlib.Path(__file__).resolve().parents[2]
WIKI = ROOT / 'wiki'
OPTIONS = {o.key: o for o in configuration_options()}
with open(ROOT / 'asha_manager' / 'tests' / 'validation' / 'configurability_matrix.csv', newline='') as _matrix_file:
    MATRIX = {r['key']: r for r in csv.DictReader(_matrix_file)}
PAGES = sorted(p for p in WIKI.glob('Configuration-*.md') if p.name != 'Configuration-Reference.md')
# Defaults computed at import time are documented as a Python expression.
EXPRESSION_DEFAULTS = {'LOCK.DIR'}


def _entries():
    found = {}
    for page in PAGES:
        parts = re.split(r'^### `([^`]+)`\s*$', page.read_text(), flags=re.M)
        for i in range(1, len(parts), 2):
            found.setdefault(parts[i], []).append((page, parts[i + 1]))
    return found


ENTRIES = _entries()


def test_every_registered_key_has_exactly_one_entry():
    assert set(ENTRIES) == set(OPTIONS)
    assert [k for k, v in ENTRIES.items() if len(v) != 1] == []


@pytest.mark.parametrize('key', sorted(OPTIONS))
def test_entry_default_cli_and_environment_match_the_registry(key):
    option = OPTIONS[key]
    _, body = ENTRIES[key][0]
    body = body.split('\n## ')[0]
    block = (re.search(r'\*\*Default[^*]*:\*\*\s*```(?:json|python)?\s*\n(.*?)\n```', body, re.S)
             or re.search(r'\*\*Default:\*\*\s*`([^`]*)`', body))
    assert block, f'{key}: no Default block'
    if key not in EXPRESSION_DEFAULTS:
        assert json.loads(block.group(1)) == json.loads(json.dumps(option.default)), key
    cli = re.search(r'\*\*CLI:\*\*\s*`([^`]+)`', body)
    env = re.search(r'\*\*(?:Default environment name|Environment):\*\*\s*`([^`]+)`', body)
    assert cli and cli.group(1) == option.cli_flag, key
    assert env and env.group(1) == option.env_name, key


@pytest.mark.parametrize('page', PAGES, ids=lambda p: p.stem)
def test_page_header_count_matches_its_entries(page):
    text = page.read_text()
    header = re.search(r'\*\*(\d+) registered settings?\.?\*\*', text)
    assert header and int(header.group(1)) == len(re.findall(r'^### `', text, flags=re.M))


def test_reference_index_sidebar_and_totals():
    reference = (WIKI / 'Configuration-Reference.md').read_text()
    rows = re.findall(r'^\| \[([A-Z_]+)\]\(Configuration-\1\) \|[^|]*\| (\d+) \|$', reference, flags=re.M)
    counts = {}
    for key in OPTIONS:
        counts[key.split('.')[0]] = counts.get(key.split('.')[0], 0) + 1
    assert dict((s, int(n)) for s, n in rows) == counts
    total, sections = len(OPTIONS), len(PAGES)
    assert f'**{total} registered settings across {sections} section pages**' in reference
    home = (WIKI / 'Home.md').read_text()
    assert f'**{total} settings**' in home and f'**{sections} individual configuration sections**' in home
    assert f'all {total} registered settings' in (WIKI / 'README.md').read_text()
    sidebar = (WIKI / '_Sidebar.md').read_text()
    assert all(f'({p.stem})' in sidebar for p in PAGES)


@pytest.mark.parametrize('key', sorted(k for k, r in MATRIX.items() if r['status'].startswith('PENDING')))
def test_pending_keys_are_labelled_not_operational(key):
    _, body = ENTRIES[key][0]
    assert re.search(r'RESERVED/(UNWIRED|STORED ONLY)|USER-DEFERRED/UNWIRED|stored-only', body), key


# Readers of each pending key outside the configuration registry (defaults,
# schema, catalogs, classification). Each value is stored and never used, as the
# documentation says; any new reader must update the docs and this contract.
PENDING_STORED_ONLY = {
    'APP.SHUTDOWN_JOIN_TIMEOUT': {'app/application.py'},  # Application._shutdown_join_timeout
    'ASHA.TERMINATE_GRACE': {'app/wiring.py'},  # ProcessSettings.terminate_grace
    'ASHA.TERMINATE_POLL': {'app/wiring.py'},  # ProcessSettings.terminate_poll
}
STORED_ONLY_ATTRIBUTES = ('_shutdown_join_timeout', 'terminate_grace', 'terminate_poll')


def _production_sources():
    package = ROOT / 'asha_manager'
    for path in sorted(package.rglob('*.py')):
        rel = path.relative_to(package).as_posix()
        if not rel.startswith(('tests/', 'config/')):
            yield rel, path.read_text()


def test_pending_keys_have_no_runtime_consumer():
    pending = sorted(k for k, r in MATRIX.items() if r['status'].startswith('PENDING'))
    assert len(pending) == 8 and set(PENDING_STORED_ONLY) <= set(pending)
    sources = dict(_production_sources())
    for key in pending:
        readers = {rel for rel, text in sources.items() if re.search(rf"['\"]{re.escape(key)}['\"]", text)}
        assert readers == PENDING_STORED_ONLY.get(key, set()), key
    for attribute in STORED_ONLY_ATTRIBUTES:
        reads = [(rel, line.strip()) for rel, text in sources.items() for line in text.splitlines()
                 if re.search(rf'\.{attribute}\b', line) and not line.strip().startswith(f'self.{attribute} =')]
        assert reads == [], attribute

