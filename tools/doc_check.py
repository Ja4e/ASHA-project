#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Keep every Markdown file in this project consistent with the code.

One command checks all documentation: README.md, CONFIGURATION.md and
every page in the docs/ folder.

Usage (from the project root, or from anywhere):

    python3 tools/doc_check.py                 # check everything; exit 1 if anything is stale
    python3 tools/doc_check.py --fix           # apply the safe automatic fixes, then check
    python3 tools/doc_check.py --run-tests --fix
                                              # run the full test suite and record its result
    python3 tools/doc_check.py --tests-result "8251 passed, 2 skipped" --fix
                                              # record a result without running the suite
    python3 tools/doc_check.py --quick         # skip the subprocess steps (validators, doc tests)

What is checked
  validators     tools/example_config.py (registry-based).  doc_sync.py and
                 literal_audit.py were retired at stage C4 with the Python package
                 that was their input; the wiki doc-tests (test_wiki_currency.py,
                 test_example_config.py) were deleted with the test tree.
  keys           every SECTION.KEY named in any Markdown file is registered (or is a
                 documented compatibility name / nested JSON spelling)
  cli-flags      every --flag named is accepted by the CLI parser
  env-names      every ASHA_* name is one the loader actually reads
  paths          every project file path mentioned exists
  links          every relative link and #anchor resolves
  checkpoints    the documentation never mentions checkpoints
  status-labels  wired settings carry no RESERVED/UNWIRED label; inactive ones do
  status-prose   prose never calls a wired setting pending/unwired (or an inactive one active)
  default-claims "enabled/disabled by default" statements match the real default
  counts         "N registered settings" statements match the registry
  test-results   every recorded test result agrees (and matches a run, if one is given)

What --fix changes (mechanical only; everything else is reported with file:line)
  - removes a RESERVED/UNWIRED/STORED ONLY label paragraph from a wiki entry whose
    setting the configurability matrix records as wired;
  - rewrites every recorded test result to the given or freshly measured one
    (only when the run had no failures or errors).

Stdlib only. Writes nothing except the Markdown files it fixes; no bytecode cache.
"""
import argparse
import csv
import os
import re
import subprocess
import sys
from collections import namedtuple
from pathlib import Path

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parent.parent
# Importable both as a script (tools/ is sys.path[0]) and via importlib
# from a wrapper (which does not put tools/ on sys.path).
_WIKI = str(Path(__file__).resolve().parent)
if _WIKI not in sys.path:
    sys.path.insert(0, _WIKI)

# Registry-based. Everything this checker needs comes
# from the CANONICAL registry (asha-config's registry.json), the frozen
# CLI surface (cli_surface.json) and the configurability matrix — nothing
# is imported from asha_manager (retained developer tooling must outlive
# the legacy package).
import json  # noqa: E402

import registry_data  # noqa: E402  (tools/, this directory)

MATRIX = ROOT / 'tools' / 'configurability_matrix.csv'
# example_config is the registry-based validator that survives C4;
# doc_sync (its description source was the legacy defaults.py) and
# literal_audit (it audited the deleted Python sources) were retired
# at stage C4 together with the package.  The Python doc-tests were
# deleted with the test tree; doc_check itself is the wiki gate now.
VALIDATORS = {
    'example_config': ROOT / 'tools' / 'example_config.py',
}
DOC_TESTS = ()

# Flags that appear in the docs but are not ours: syntax placeholders and
# options of other programs (asha_pipewire_sink arguments, dbus-send,
# systemctl/pkexec) plus the validators' own options. --control_socket belongs
# to the vendored sink binary documented by the vendored tree's own docs
# (native/asha_pipewire_sink), not to this application's CLI.
FOREIGN_FLAGS = frozenset({
    '--verify',   # asha-rust/scripts/extract_registry.py's structural-verify mode
    '--section-key', '--no-section-key', '--section-option', '--no-section-option',
    '--option', '--example', '--flag', '--no-flag',
    '--buffer', '--buffer_algorithm', '--phy2m', '--timeout', '--volume',
    '--silence_hold',  # the ASHA sink process's own argument
    '--user',          # systemctl --user (the pipewire restart procedure)
    '--bins',          # cargo build --bins (the build commands in the reports)
    '--system', '--print-reply', '--no-ask-password',
    '--short', '--stat', '--oneline', '--hard',   # git, quoted in AGENTS.md and docs/
    '--delete', '--exclude',   # rsync, quoted in docs/vendored_sink_source.md
    '--workspace', '--release', '--features', '--all-targets', '--all-features',
    '--no-default-features', '--key',   # cargo / config-matrix notation, quoted in phase reports
    '--no', '--all', '--test', '--no-fail-fast',  # doc-text fragments (cargo notation)
    # cargo, quoted in the Rust migration/recovery docs
    '--check', '--write', '--fix', '--quick', '--run-tests', '--tests-result',
    # tools/release.py options quoted in docs/DEVELOPMENT.md
    '--notes-file', '--build-only', '--skip-tests', '--artifacts-dir',
    '--dry-run', '--update-existing', '--tag', '--title', '--repo',
    '--skip-build', '--allow-dirty', '--allow-unpushed', '--draft', '--prerelease',
    '--control_socket',   # vendored asha_pipewire_sink argument
    # cmake / ctest / cargo-test-runner options quoted in the phase reports
    '--build', '--target', '--test-dir', '--output-on-failure',
    '--test-threads', '--ignored', '--version',
    '--locked', '--lib', '--modversion',   # cargo / pkg-config, quoted in docs/BUILDING.md and docs/TESTING.md
    '--nocapture',   # libtest runner flag (see the self-skip disclosure in docs/TESTING.md)
    '--force-clean', '--use-lxd',   # flatpak-builder / snapcraft commands in packaging/README.md and CHANGELOG.md
    # coverage tooling documented in docs/COVERAGE.md (cargo / llvm-cov)
    '--no-run', '--instr-profile', '--include-filename-regex', '--object',
})
ENV_PLACEHOLDERS = frozenset({'ASHA_SECTION_KEY', 'ASHA_SECTION_OPTION'})
# Config keys that code READS but that are deliberately NOT registered
# settings (the launcher's legacy-executable override, read by
# asha-app/src/sink.rs; unregistered by design, documented in
# retired known-limitations pages). Prose may name them; every OTHER
# ASHA.*-looking token in the docs must still be a registered key.
KEY_NON_REGISTRY_NAMES = frozenset({'ASHA.TARGET_NAME'})
# ASHA_* names that are NOT loader environment variables. ASHA_DBUS_ADDRESS
# is read directly by asha-app/src/coordinator.rs's manager_settings() (the
# documented private-bus integration-test hook); ASHA_REQUIRE_LIVE_PW is the
# live-graph verification switch read by the test harness
# (asha-rust/crates/asha-sink/tests/common/live_graph.rs), documented in
# docs/TESTING.md. ASHA_REQUIRE_DISPLAY is the display-gated GUI test
# harness switch documented in docs/TESTING.md and read by the GUI test
# suites. ASHA_LANGUAGE and ASHA_LOCALE_DIR are read directly by the
# asha-i18n crate (locale override and bundled-catalog directory), not by
# the settings loader. None is a settings-loader variable.
# ASHA_SOAK_SECONDS scales the #[ignore]d live soak (a test-harness knob,
# same class as ASHA_REQUIRE_LIVE_PW).
ENV_NON_LOADER_NAMES = frozenset({
    'ASHA_DBUS_ADDRESS',
    'ASHA_REQUIRE_LIVE_PW',
    'ASHA_REQUIRE_DISPLAY',
    'ASHA_SOAK_SECONDS',
    'ASHA_LANGUAGE',
    'ASHA_LOCALE_DIR',
})
# Rust constant identifiers (not environment variables) that happen to
# start with ASHA_ and are quoted by name in the changelog.
CODE_IDENTIFIER_NAMES = frozenset({
    'ASHA_EXTERNAL_VOLUME_UUID',
    'ASHA_REQUIRED_UUIDS',
})
INACTIVE_STATUS = ('PENDING', 'UNSUPPORTED')
LABEL_PARAGRAPH = re.compile(r'^\**(?:RESERVED|USER-DEFERRED|UNWIRED|STORED ONLY)\b[/A-Z -]*:')
INACTIVE_WORDING = re.compile(r'RESERVED/(?:UNWIRED|STORED ONLY)|USER-DEFERRED/UNWIRED|stored-only')
UNSUPPORTED_WORDING = re.compile(r'unsupported|IGNORED COMPATIBILITY KEY|explicitly rejected', re.I)
TEST_RESULT = re.compile(r'(\d{1,3}(?:,\d{3})+|\d+) passed(,| and) (\d+) skipped')

Problem = namedtuple('Problem', 'category location message fixable')


class Registry:
    """What the code says: keys, defaults, statuses, CLI flags and ENV names."""

    def __init__(self):
        data = registry_data.load_data()
        options = data['options']
        self.keys = [o['key'] for o in options]
        self.keyset = set(self.keys)
        self.defaults = {o['key']: o['default'] for o in options}
        self.sections = list(data['defaults'])
        self.compat = set(data['compatibility_keys'])
        self.file_spellings = set(data['file_aliases'].values())
        # The frozen CLI surface (tools/cli_surface.json): the argparse flag
        # list whose parse-equivalence with the Rust manager is
        # differential-tested (ASHA_CLI_DUMP).
        self.flags = set(registry_data.cli_surface())
        env_names = {o['env_name'] for o in options}
        # canonical hierarchical names (the registry's canonical map) are accepted by every channel
        self.canonical = {o['canonical_key'] for o in options}
        env_names |= {o['canonical_env_name'] for o in options if o['canonical_env_name']}
        prefix = data['defaults']['ENV']['PREFIX']
        env_names |= {prefix + k.replace('.', '_') for k in self.compat}
        env_names |= {v for v in data['defaults']['ENV'].values()
                      if isinstance(v, str) and v.startswith(('ASHA_', '_ASHA_'))}
        self.env_names = env_names
        with open(MATRIX, newline='') as handle:
            self.status = {r['key']: r['status'] for r in csv.DictReader(handle)}
        self.inactive = {k for k, s in self.status.items() if s.startswith(INACTIVE_STATUS)}
        tops = {k.split('.')[0] for k in self.canonical}
        names = '|'.join(sorted(set(self.sections) | tops, key=len, reverse=True))
        self.key_rx = re.compile(r'(?<![\w./-])((?:%s)\.[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_]+)*)' % names)
        self.section_link_rx = re.compile(r'\[(%s)\]\(Configuration-\1\)' % names)

    def is_known_key(self, name):
        if name in self.keyset or name in self.compat or name in self.file_spellings or name in self.canonical:
            return True
        return any(k.startswith(name + '.') for k in self.keyset | self.canonical)  # a group such as GTK.GATT


# Generated/tool directories that are never project documentation:
# .pytest_cache holds pytest's own README.md (with its --lf/--ff prose),
# which must not be checked as if it were ours. The *-verify-logs
# directories are FROZEN session evidence (verbatim working notes and
# logs copied in at delivery time); they record history and are never
# edited to satisfy the live-documentation rules.
# docs/archive/ is the frozen historical engineering record (phase
# reports, verification logs, internal notes): not maintained
# documentation, never validated against the current code.
EXCLUDED_DIRS = {'.git', '.pytest_cache', 'archive'}
EXCLUDED_DIR_SUFFIXES = ('-verify-logs',)


def markdown_files():
    return sorted(p for p in ROOT.rglob('*.md')
                  if not any(part in EXCLUDED_DIRS for part in p.parts)
                  and not any(part.endswith(EXCLUDED_DIR_SUFFIXES) for part in p.parts))


def rel(path):
    try:
        return path.relative_to(ROOT).as_posix()
    except ValueError:
        return str(path)


def github_anchor(heading):
    text = re.sub(r'[`*_]', lambda m: '_' if m.group(0) == '_' else '', heading.strip().lower())
    return re.sub(r'[^\w\- ]', '', text).replace(' ', '-')


def anchors_of(path):
    seen, result = {}, set()
    for heading in re.findall(r'^#+\s+(.*?)\s*#*\s*$', path.read_text(), re.M):
        base = github_anchor(heading)
        n = seen.get(base, 0)
        result.add(base if n == 0 else f'{base}-{n}')
        seen[base] = n + 1
    return result


# ------------------------------------------------------------------ per-file prose checks
FLAG_RX = re.compile(r'(?<![\w-])(--[a-z][a-z0-9_-]*[a-z0-9])')
ENV_RX = re.compile(r'(?<![\w.$])(_?ASHA_[A-Z0-9_]*[A-Z0-9])(?![A-Za-z0-9_])')
# The historical phase-report files this used to skip were removed
# in the documentation consolidation; the patterns stay harmless for
# any straggler. Current documentation (README, docs/, tools/, crate
# docs) is fully checked.
ARCHIVE_RX = re.compile(r'(PHASE\d.*\.md|worklog\.md|PERF_.*_\d{4}-\d{2}\.md|architecture-dependency-report\.md|MIGRATION_REPORT\.md)$')
def _is_archive(path):
    parts = path.parts
    return (bool(ARCHIVE_RX.search(path.name))
            or any('verify-logs' in x or x == 'audits' for x in parts))

PATH_RX = re.compile(r'`((?:asha_manager|wiki|tests|validation)/[\w./()-]+?)`|(?<![\w/])(asha_manager/[\w/]+\.py)\b')
LINK_RX = re.compile(r'\[[^\]]*\]\(([^)\s]+)\)')
NEGATIVE_CLAIM = re.compile(
    r'^[`*]*\s*(?:remains|stays|is still|still|is)\s+(?:pending|unwired|reserved|inactive|stored[- ]only|not (?:yet )?wired)', re.I)
POSITIVE_CLAIM = re.compile(r'^[`*]*\s*(?:is|are)\s+(?:now\s+)?(?:active|wired|consumed)\b', re.I)
DEFAULT_CLAIM = re.compile(r'^[`*]*[^.]{0,40}?\b(?:is|are)\s+\**(enabled|disabled|on|off)\**\s+by default', re.I)


def check_markdown(reg, path, text=None):
    """Prose checks for one Markdown file. Returns a list of Problems."""
    text = path.read_text() if text is None else text
    where = rel(path)
    found = []
    archive = _is_archive(path)
    in_fence = False
    for lineno, line in enumerate(text.splitlines(), 1):
        loc = f'{where}:{lineno}'
        if line.lstrip().startswith('```'):
            in_fence = not in_fence
        if re.search(r'checkpoint|\bCP ?\d{2,3}\b', line, re.I):
            found.append(Problem('checkpoints', loc, 'mentions a checkpoint', False))
        for m in reg.key_rx.finditer(line):
            name, after = m.group(1), line[m.end():]
            if (name not in KEY_NON_REGISTRY_NAMES
                    and not reg.is_known_key(name)
                    and not after.startswith(('*', '_*', '…'))):
                found.append(Problem('keys', loc, f'{name} is not a registered setting', False))
                continue
            if name in reg.keyset and name not in reg.inactive and NEGATIVE_CLAIM.search(after):
                found.append(Problem('status-prose', loc,
                                     f'{name} is described as inactive but is wired ({reg.status.get(name)})', False))
            if name in reg.inactive and POSITIVE_CLAIM.search(after):
                found.append(Problem('status-prose', loc,
                                     f'{name} is described as active but is {reg.status[name]}', False))
            claim = DEFAULT_CLAIM.search(after)
            if claim and isinstance(reg.defaults.get(name), bool):
                said = claim.group(1).lower() in ('enabled', 'on')
                if said != reg.defaults[name]:
                    found.append(Problem('default-claims', loc,
                                         f'says {name} is {claim.group(1)} by default; real default is '
                                         f'{reg.defaults[name]}', False))
        for m in reg.section_link_rx.finditer(line):
            claim = DEFAULT_CLAIM.search(line[m.end():])
            enabled = reg.defaults.get(f'{m.group(1)}.ENABLED')
            if claim and isinstance(enabled, bool) and (claim.group(1).lower() in ('enabled', 'on')) != enabled:
                found.append(Problem('default-claims', loc, f'says {m.group(1)} is {claim.group(1)} by default; '
                                     f'real {m.group(1)}.ENABLED default is {enabled}', False))
        for m in FLAG_RX.finditer(line):
            flag = m.group(1)
            if flag in reg.flags or flag in FOREIGN_FLAGS:
                continue
            if flag.startswith('--no-') and '--' + flag[5:] in reg.flags:
                continue
            found.append(Problem('cli-flags', loc, f'{flag} is not a CLI option', False))
        for m in (ENV_RX.finditer(line) if not archive else []):
            name, after = m.group(1), line[m.end():]
            if (name in reg.env_names or name in ENV_PLACEHOLDERS
                    or name in ENV_NON_LOADER_NAMES or name in CODE_IDENTIFIER_NAMES
                    or name in reg.sections
                    or after.startswith(('_*', '*', '_…', '_<'))):
                continue
            found.append(Problem('env-names', loc, f'{name} is not an environment name the loader reads', False))
        for m in (PATH_RX.finditer(line) if not archive else []):
            target = (m.group(1) or m.group(2)).rstrip('.,:;')
            if '*' in target or '<' in target:
                continue
            candidates = (ROOT / target, ROOT / 'asha_manager' / target, ROOT / 'asha_manager' / 'tests' / target)
            if not any(c.exists() for c in candidates):
                found.append(Problem('paths', loc, f'{target} does not exist', False))
        if in_fence:
            continue
        for m in LINK_RX.finditer(line):
            target = m.group(1)
            if re.match(r'[a-z][a-z0-9+.-]*:', target):
                continue
            file_part, _, fragment = target.partition('#')
            if file_part:
                base = path.parent / file_part
                resolved = next((c for c in (base, base.with_name(base.name + '.md')) if c.is_file()), None)
                if resolved is None:
                    found.append(Problem('links', loc, f'link target {target} does not exist', False))
                    continue
            else:
                resolved = path
            if fragment and resolved.suffix == '.md' and fragment.lower() not in anchors_of(resolved):
                found.append(Problem('links', loc, f'anchor #{fragment} not found in {rel(resolved)}', False))
    return found


# ------------------------------------------------------------------ registered-setting counts
def check_counts(reg, path, text=None):
    text = path.read_text() if text is None else text
    if path.parent.name == 'config' and path.name != 'README.md' and path.name.isupper():
        return []  # a section page states its own count (checked separately)
    found = []
    for lineno, line in enumerate(text.splitlines(), 1):
        for m in re.finditer(r'\b(\d{3})\*{0,2} registered (?:settings|keys|options)\b', line):
            if int(m.group(1)) != len(reg.keys):
                found.append(Problem('counts', f'{rel(path)}:{lineno}',
                                     f'says {m.group(1)} registered; the registry has {len(reg.keys)}', False))
    return found


# ------------------------------------------------------------------ wiki entry status labels
ENTRY_RX = re.compile(r'^### `([^`]+)`[ \t]*\n(.*?)(?=^### |\Z)', re.S | re.M)


def _label_paragraphs(body):
    head = body.split('**Default')[0]
    return [p for p in re.split(r'\n\s*\n', head) if LABEL_PARAGRAPH.match(p.strip())]


def check_status_labels(reg, path, text=None):
    text = path.read_text() if text is None else text
    found = []
    for m in ENTRY_RX.finditer(text):
        key, body = m.group(1), m.group(2)
        if key not in reg.status:
            continue
        loc = f'{rel(path)}:{text[:m.start()].count(chr(10)) + 1}'
        if key in reg.inactive:
            wording = UNSUPPORTED_WORDING if reg.status[key].startswith('UNSUPPORTED') else INACTIVE_WORDING
            if not wording.search(body):
                found.append(Problem('status-labels', loc, f'{key} is {reg.status[key]} but its entry does not say so',
                                     False))
        else:
            for paragraph in _label_paragraphs(body):
                found.append(Problem('status-labels', loc, f'{key} is wired ({reg.status[key]}) but its entry still '
                                     f'says: {paragraph.strip()[:90]}…', True))
    return found


def fix_status_labels(reg, text):
    def repair(m):
        key, body = m.group(1), m.group(2)
        if key not in reg.status or key in reg.inactive:
            return m.group(0)
        for paragraph in _label_paragraphs(body):
            body = re.sub(r'\n?' + re.escape(paragraph) + r'[ \t]*\n(?:[ \t]*\n)?', '\n', body, count=1)
        return m.group(0)[:m.start(2) - m.start(0)] + body
    return ENTRY_RX.sub(repair, text)


# ------------------------------------------------------------------ recorded test results
def test_results(text):
    return [(m, int(m.group(1).replace(',', '')), int(m.group(3))) for m in TEST_RESULT.finditer(text)]


def check_test_results(files, expected=None):
    found, seen = [], {}
    for path in files:
        text = path.read_text()
        for m, passed, skipped in test_results(text):
            loc = f'{rel(path)}:{text[:m.start()].count(chr(10)) + 1}'
            seen.setdefault((passed, skipped), []).append(loc)
            if expected and (passed, skipped) != expected:
                found.append(Problem('test-results', loc, f'records {passed} passed / {skipped} skipped; the suite '
                                     f'result is {expected[0]} passed / {expected[1]} skipped', True))
    if not expected and len(seen) > 1:
        detail = '; '.join(f'{p} passed/{s} skipped at {", ".join(locs)}' for (p, s), locs in sorted(seen.items()))
        found.append(Problem('test-results', 'docs', f'recorded test results disagree: {detail}', False))
    return found


def fix_test_results(text, passed, skipped):
    return TEST_RESULT.sub(lambda m: f'{passed:,} passed{m.group(2)} {skipped} skipped', text)


# ------------------------------------------------------------------ subprocess steps
def _env():
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1')
    return {k: v for k, v in env.items() if not k.startswith('ASHA_')}


def run_validators():
    found = []
    for name, script in VALIDATORS.items():
        r = subprocess.run([sys.executable, '-B', str(script), '--check'], cwd=ROOT, env=_env(),
                           capture_output=True, text=True)
        if r.returncode:
            tail = ' | '.join((r.stdout + r.stderr).strip().splitlines()[-4:])
            found.append(Problem('validators', f'{name}.py', f'--check failed: {tail[:300]}', False))
    return found


def run_pytest(targets):
    cmd = [sys.executable, '-B', '-m', 'pytest', *targets, '-q', '-p', 'no:cacheprovider', '-W', 'default']
    r = subprocess.run(cmd, cwd=ROOT, env=_env(), capture_output=True, text=True)
    summary = next((line for line in reversed(r.stdout.splitlines()) if re.search(r'\d+ (passed|failed|error)', line)), '')
    counts = {word: int(n) for n, word in re.findall(r'(\d+) (passed|skipped|failed|errors?)\b', summary)
              if not re.search(rf'{n} subtests? {word}', summary)}
    return r.returncode, summary, counts


def run_doc_tests():
    # The wiki doc-tests were retired at stage C4 (DOC_TESTS is empty);
    # with no targets there is nothing to run. Invoking pytest bare
    # would (a) fail spuriously under a build environment whose
    # `python3` is a prefix interpreter without pytest and (b)
    # accidentally collect the vendored C++ tree's own client tests,
    # which are not this gate's scope.
    if not DOC_TESTS:
        return []
    targets = [str(ROOT / 'asha_manager' / 'tests' / name) for name in DOC_TESTS]
    code, summary, _ = run_pytest(targets)
    return [] if code == 0 else [Problem('doc-tests', ', '.join(DOC_TESTS), summary or 'pytest failed', False)]


# ------------------------------------------------------------------ driver
def collect(reg, files, expected=None, quick=False):
    problems = []
    if not quick:
        problems += run_validators()
        problems += run_doc_tests()
    for path in files:
        text = path.read_text()
        problems += check_markdown(reg, path, text)
        problems += check_counts(reg, path, text)
        if path.parent == ROOT / 'docs' / 'config':
            problems += check_status_labels(reg, path, text)
    problems += check_test_results(files, expected)
    return problems


def apply_fixes(reg, files, expected=None):
    changed = []
    for path in files:
        text = path.read_text()
        new = fix_status_labels(reg, text) if path.parent == ROOT / 'wiki' else text
        if expected:
            new = fix_test_results(new, *expected)
        if new != text:
            path.write_text(new)
            changed.append(rel(path))
    return changed


def parse_result(text):
    passed = re.search(r'(\d[\d,]*) passed', text)
    skipped = re.search(r'(\d+) skipped', text)
    if not passed:
        raise SystemExit(f'--tests-result needs "N passed[, M skipped]": {text!r}')
    return int(passed.group(1).replace(',', '')), int(skipped.group(1)) if skipped else 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--fix', action='store_true', help='apply the safe automatic fixes, then check')
    parser.add_argument('--quick', action='store_true', help='skip validators and doc tests (subprocess steps)')
    parser.add_argument('--run-tests', action='store_true', help='run the full test suite and compare its result')
    parser.add_argument('--tests-result', help='a suite result such as "8251 passed, 2 skipped"')
    args = parser.parse_args(argv)

    expected = parse_result(args.tests_result) if args.tests_result else None
    if args.run_tests:
        print('running the full test suite (this takes a while)…', flush=True)
        code, summary, counts = run_pytest([str(ROOT / 'asha_manager' / 'tests')])
        print(f'suite: {summary or "no summary"}')
        if code != 0 or counts.get('failed') or counts.get('errors') or counts.get('error'):
            print('the suite did not pass; recorded results are left unchanged')
            return 1
        expected = (counts.get('passed', 0), counts.get('skipped', 0))

    reg = Registry()
    files = markdown_files()
    if args.fix:
        changed = apply_fixes(reg, files, expected)
        print('fixed: ' + (', '.join(changed) if changed else 'nothing needed fixing'))

    problems = collect(reg, files, expected, quick=args.quick)
    print(f'checked {len(files)} Markdown files against {len(reg.keys)} registered settings')
    if not problems:
        print('all documentation is current')
        return 0
    by_category = {}
    for p in problems:
        by_category.setdefault(p.category, []).append(p)
    for category, items in by_category.items():
        print(f'\n{category}: {len(items)}')
        for p in items:
            print(f'  {p.location}: {p.message}{"  [--fix]" if p.fixable else ""}')
    fixable = sum(p.fixable for p in problems)
    print(f'\n{len(problems)} problem(s); {fixable} fixable with --fix, {len(problems) - fixable} need a manual edit')
    return 1


if __name__ == '__main__':
    sys.exit(main())

