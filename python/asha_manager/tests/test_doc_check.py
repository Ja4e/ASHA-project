"""wiki/doc_check.py keeps every Markdown file consistent with the code.

The project documentation must pass the quick check, and each check category
must catch a planted problem, pass correct text, and --fix must repair only
the mechanical cases.
"""
import importlib.util
import pathlib
import subprocess
import sys

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'wiki' / 'doc_check.py'
_spec = importlib.util.spec_from_file_location('wiki_doc_check', SCRIPT)
doc_check = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(doc_check)
REG = doc_check.Registry()


def categories(problems):
    return sorted({p.category for p in problems})


def check_line(tmp_path, line):
    (tmp_path / 'Configuration-PL.md').write_text('# PL\n')  # target of section links
    page = tmp_path / 'Page.md'
    page.write_text('# Heading One\n\n' + line + '\n')
    return doc_check.check_markdown(REG, page)


def test_project_documentation_is_current():
    problems = doc_check.collect(REG, doc_check.markdown_files(), quick=True)
    assert problems == []


def test_markdown_files_skips_generated_tool_directories(tmp_path, monkeypatch):
    """Generated tool directories are not project documentation: pytest's own
    .pytest_cache/README.md must never be discovered, so a second suite run
    (with the cache present) checks exactly the same files as the first."""
    cache = tmp_path / '.pytest_cache'
    cache.mkdir()
    (cache / 'README.md').write_text(
        'Use `--lf` to rerun the failures, or `--ff` to run failures first.\n')
    (tmp_path / '.git').mkdir()
    (tmp_path / '.git' / 'internal.md').write_text('not documentation either\n')
    (tmp_path / 'Page.md').write_text('# Page\n')
    # The cache README is genuinely poisonous: checked directly, pytest's
    # --lf/--ff prose is reported as unknown CLI options.
    assert categories(doc_check.check_markdown(REG, cache / 'README.md')) == ['cli-flags']
    # Discovery never offers it (or anything under .git) to the checker.
    monkeypatch.setattr(doc_check, 'ROOT', tmp_path)
    assert doc_check.markdown_files() == [tmp_path / 'Page.md']


def test_command_line_quick_check_passes():
    r = subprocess.run([sys.executable, '-B', str(SCRIPT), '--quick'], cwd=ROOT, capture_output=True, text=True)
    assert r.returncode == 0, r.stdout + r.stderr
    assert 'all documentation is current' in r.stdout


@pytest.mark.parametrize('line,category', [
    ('See `APP.NOT_A_SETTING` for details.', 'keys'),
    ('Pass `--gtk-enabledd` to show the window.', 'cli-flags'),
    ('Export ASHA_APP_NOT_A_SETTING=1 first.', 'env-names'),
    ('Edit `asha_manager/not_a_module.py` to change it.', 'paths'),
    ('Read [the page](Missing-Page) first.', 'links'),
    ('Read [below](#no-such-heading).', 'links'),
    ('This landed in checkpoint 12.', 'checkpoints'),
    ('`APP.PRIORITY_PRIMARY` remains pending.', 'status-prose'),
    ('`APP.DEFAULT_RETRY_INTERVAL` is now active.', 'status-prose'),
    ('`PL.ENABLED` is **enabled by default**.', 'default-claims'),
    ('[PL](Configuration-PL) adjustment is **enabled by default**.', 'default-claims'),
])
def test_each_category_catches_a_planted_problem(tmp_path, line, category):
    assert categories(check_line(tmp_path, line)) == [category]


@pytest.mark.parametrize('line', [
    '`PL.ENABLED` is disabled by default.',
    '[PL](Configuration-PL) adjustment is **disabled by default**.',
    '`APP.PRIORITY_PRIMARY` is active; `APP.DEFAULT_RETRY_INTERVAL` remains pending.',
    'Booleans use `--gtk-enabled` / `--no-gtk-enabled`, or ASHA_GTK_ENABLED=true.',
    'Nested JSON `GATT.Volume.Value` and the compatibility name `BT.ADAPTER_PATH` still work.',
    'Every ASHA_GTK_* name follows the same rule; see [the heading](#heading-one).',
    'Edit `asha_manager/config/defaults.py` and run `wiki/doc_check.py`.',
    'External tools: `dbus-send --system --print-reply` and `--section-key` syntax.',
])
def test_correct_text_passes(tmp_path, line):
    assert check_line(tmp_path, line) == []


def test_registered_count_statements(tmp_path):
    page = tmp_path / 'Notes.md'
    total = len(REG.keys)
    page.write_text(f'All {total} registered settings.\n')
    assert doc_check.check_counts(REG, page) == []
    page.write_text(f'All {total - 1} registered settings.\n')
    assert categories(doc_check.check_counts(REG, page)) == ['counts']


WIRED_WITH_STALE_LABEL = """### `ASHA.USE_PROCESS_GROUP`

True launches an owned process group.

RESERVED/STORED ONLY: current launch/kill code does not consult this flag.

**Default:**

```json
true
```
"""


def test_stale_label_on_wired_setting_is_caught_and_fixed(tmp_path):
    page = tmp_path / 'Configuration-ASHA.md'
    problems = doc_check.check_status_labels(REG, page, WIRED_WITH_STALE_LABEL)
    assert categories(problems) == ['status-labels'] and all(p.fixable for p in problems)
    fixed = doc_check.fix_status_labels(REG, WIRED_WITH_STALE_LABEL)
    assert 'RESERVED/STORED ONLY' not in fixed
    assert 'True launches an owned process group.\n\n**Default:**' in fixed
    assert doc_check.check_status_labels(REG, page, fixed) == []


@pytest.mark.parametrize('key,body,ok', [
    ('APP.JOIN_TIMEOUT', 'Seconds to wait.', False),
    ('APP.JOIN_TIMEOUT', 'RESERVED/UNWIRED: no consumer.', True),
    ('APP.SEPARATE_BOOLEAN', 'A policy switch.', False),
    ('APP.SEPARATE_BOOLEAN', 'Unsupported historical policy; True is explicitly rejected.', True),
])
def test_inactive_setting_must_be_labelled(tmp_path, key, body, ok):
    text = f'### `{key}`\n\n{body}\n\n**Default:**\n'
    problems = doc_check.check_status_labels(REG, tmp_path / 'Configuration-APP.md', text)
    assert (problems == []) is ok
    assert all(not p.fixable for p in problems)  # an inactive setting needs a human-written label
    assert doc_check.fix_status_labels(REG, text) == text


def test_recorded_test_results_agree_and_are_rewritten(tmp_path):
    a, b = tmp_path / 'a.md', tmp_path / 'b.md'
    a.write_text('The latest full run had **8,176 passed and 2 skipped**.\n')
    b.write_text('| Full test suite | mocked | 8,176 passed, 2 skipped |\n')
    assert doc_check.check_test_results([a, b]) == []
    assert categories(doc_check.check_test_results([a, b], expected=(8251, 2))) == ['test-results']
    b.write_text('| Full test suite | mocked | 8,000 passed, 2 skipped |\n')
    assert categories(doc_check.check_test_results([a, b])) == ['test-results']
    assert doc_check.fix_test_results(a.read_text(), 8251, 3) == 'The latest full run had **8,251 passed and 3 skipped**.\n'
    assert doc_check.fix_test_results(b.read_text(), 8251, 2) == '| Full test suite | mocked | 8,251 passed, 2 skipped |\n'


def test_result_parsing():
    assert doc_check.parse_result('8251 passed, 2 skipped, 5 warnings') == (8251, 2)
    assert doc_check.parse_result('8,251 passed') == (8251, 0)
    with pytest.raises(SystemExit):
        doc_check.parse_result('all good')

