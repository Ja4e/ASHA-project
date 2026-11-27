"""Safety net for splitting the asha_manager.config.settings module into domain modules.

Two jobs, both read-only with respect to the source tree:

1. Public-surface snapshot (``--check`` / ``--write``).  The snapshot
   ``settings_public_surface.csv`` lists every name that ``asha_manager.config.settings``
   must keep exposing: names some other module or test imports from it (or reads
   through a module alias) plus every public (non-underscore) class, function and
   constant.  ``--check`` imports the live module and fails when one of those names
   disappears or changes kind (class / function / value).  It does not care where a
   name is defined, so it keeps working after the file becomes a package whose
   ``__init__`` re-exports from domain modules.

2. Split plan (``--plan``).  Reads the single-file settings source (``settings.py``, or the package's ``__init__.py`` before any module is peeled out of it), assigns each class
   to a proposed domain module from the config section it mostly reads, assigns the
   shared helpers, builds the module-level dependency graph and reports import cycles
   (exit 1 when there are any).  Only meaningful before the split.

Usage (from the project root):

    python asha_manager/tests/validation/settings_surface.py --check   # exit 1 if stale
    python asha_manager/tests/validation/settings_surface.py --write   # regenerate
    python asha_manager/tests/validation/settings_surface.py --plan    # cycle report
"""
import argparse
import ast
import collections
import csv
import importlib
import inspect
import io
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))

MODULE = 'asha_manager.config.settings'
PACKAGE = ROOT / 'asha_manager' / 'config' / 'settings'
SETTINGS_PY = PACKAGE / '__init__.py' if (PACKAGE / '__init__.py').exists() \
    else ROOT / 'asha_manager' / 'config' / 'settings.py'
SURFACE = Path(__file__).with_name('settings_public_surface.csv')
FIELDS = ['name', 'kind', 'required']
TARGET_MODULE_LINES = 1200

# Proposed home of each config section's settings classes (see the split plan).
SECTION_MODULE = {
    'LOCK': 'lock',
    'DBUS': 'dbus',
    'AUDIO': 'audio', 'PL': 'audio', 'PP': 'audio',
    'GTK': 'gtk', 'GTK_APP': 'gtk',
    'BTP': 'bluetoothctl', 'BT': 'bluetoothctl', 'BT_CACHE': 'bluetoothctl', 'GATT': 'bluetoothctl',
    'ASHA': 'asha', 'ASHA_BUILD': 'asha', 'ASHA_CONTROL': 'asha', 'FORWARDING_HOLD': 'asha',
    'PARSER': 'asha', 'MONITOR': 'asha', 'CLEANUP': 'asha', 'PERSIST': 'asha',
    'SCAN': 'connect', 'RECONN': 'connect', 'RETRY': 'connect', 'DELAY': 'connect',
    'REMOVAL': 'connect', 'MANUAL_PAIR': 'connect', 'CONTROLLER': 'connect',
}
DEFAULT_MODULE = 'app'           # the APP section and anything not mapped above
COMMON = '_common'
# Process/launch-support sections kept apart from APP so no module exceeds the size target.
SECTION_MODULE.update({'ENV': 'runtime', 'CMD': 'runtime', 'STARTUP': 'runtime', 'LOG': 'runtime',
                       'REGEX': 'runtime', 'SNAP': 'runtime', 'PROCESS': 'runtime'})
# Classes that read no config section, or that other domains share: placed by hand.  The dependency
# graph showed these five are the only things any domain module needed from 'app'; in the shared
# leaf they stop every domain -> app edge.
OVERRIDES = {
    'PersistentTimingRecipe': COMMON, 'ConnectorDelaySettings': COMMON, 'OperationRetryPolicy': COMMON,
    'DeviceNameSettings': COMMON, '_ResolvedSettings': COMMON,
    'AudioSettings': 'audio', 'AudioTimingSettings': 'audio',
}


# ------------------------------------------------------------------ surface
def _kind(obj):
    if inspect.isclass(obj):
        return 'class'
    if callable(obj):
        return 'function'
    return 'value'


def live_surface():
    """{name: kind} for every project-owned name the live module exposes."""
    module = importlib.import_module(MODULE)
    result = {}
    for name, obj in vars(module).items():
        if name.startswith('__') or inspect.ismodule(obj):
            continue
        origin = getattr(obj, '__module__', None)
        if origin is not None and not str(origin).startswith('asha_manager'):
            continue                      # dataclass, lru_cache, Mapping ... (stdlib imports)
        result[name] = _kind(obj)
    return result


def _is_settings_import(node, path):
    if not node.module or node.module.split('.')[-1] != 'settings':
        return False
    if node.module == MODULE:
        return True
    parts = node.module.split('.')
    return 'config' in parts or (node.level == 1 and path.parent.name == 'config')


def required_names():
    """Names other modules import from settings, or read through a module alias."""
    names = set()
    skip = {SETTINGS_PY.resolve(), (ROOT / 'asha_manager' / 'config' / 'settings').resolve()}
    files = list((ROOT / 'asha_manager').rglob('*.py')) + list((ROOT / 'wiki').rglob('*.py'))
    for path in files:
        resolved = path.resolve()
        if resolved in skip or (ROOT / 'asha_manager' / 'config' / 'settings').resolve() in resolved.parents:
            continue
        try:
            tree = ast.parse(path.read_text(encoding='utf-8'))
        except (SyntaxError, UnicodeDecodeError):
            continue
        aliases = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom):
                if _is_settings_import(node, path):
                    names.update(a.name for a in node.names if a.name != '*')
                elif any(a.name == 'settings' for a in node.names) and (
                        (node.module or '').split('.')[-1:] == ['config'] or
                        (node.level >= 1 and not node.module and path.parent.name == 'config')):
                    aliases.update(a.asname or a.name for a in node.names if a.name == 'settings')
            elif isinstance(node, ast.Import):
                for a in node.names:
                    if a.name == MODULE and a.asname:
                        aliases.add(a.asname)
        for node in ast.walk(tree):
            if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id in aliases:
                names.add(node.attr)
    return {n for n in names if not (n.startswith('__') and n.endswith('__'))}


def build_surface():
    live = live_surface()
    required = required_names()
    rows = []
    for name in sorted(live):
        if name in required or not name.startswith('_'):
            rows.append({'name': name, 'kind': live[name], 'required': 'y' if name in required else 'n'})
    return rows


def _render(rows):
    out = io.StringIO()
    writer = csv.DictWriter(out, fieldnames=FIELDS, lineterminator='\n')
    writer.writeheader()
    writer.writerows(rows)
    return out.getvalue()


def check():
    """Problems list (empty when the snapshot matches the live module)."""
    problems = []
    golden = {r['name']: r for r in csv.DictReader(io.StringIO(SURFACE.read_text(encoding='utf-8')))} \
        if SURFACE.exists() else None
    if golden is None:
        return [f'{SURFACE.name} is missing; run --write']
    live = live_surface()
    current = {r['name']: r for r in build_surface()}
    for name, row in golden.items():
        if name not in live:
            problems.append(f'missing from {MODULE}: {name} ({row["kind"]}, required={row["required"]})')
        elif live[name] != row['kind']:
            problems.append(f'kind changed for {name}: {row["kind"]} -> {live[name]}')
    for name in sorted(set(current) - set(golden)):
        problems.append(f'not in snapshot: {name}; run --write')
    return problems


# --------------------------------------------------------------------- plan
def _scc(graph):
    """Tarjan strongly connected components; graph is {node: set(node)}."""
    index, low, stack, on, out = {}, {}, [], set(), []
    counter = [0]

    def visit(v):
        index[v] = low[v] = counter[0]
        counter[0] += 1
        stack.append(v)
        on.add(v)
        for w in graph.get(v, ()):
            if w not in index:
                visit(w)
                low[v] = min(low[v], low[w])
            elif w in on:
                low[v] = min(low[v], index[w])
        if low[v] == index[v]:
            comp = []
            while True:
                w = stack.pop()
                on.discard(w)
                comp.append(w)
                if w == v:
                    break
            out.append(comp)

    for v in list(graph):
        if v not in index:
            visit(v)
    return out


def package_files():
    """The settings source files: the single file, or the package's __init__ plus its modules."""
    if SETTINGS_PY.name == '__init__.py':
        return [SETTINGS_PY] + sorted(p for p in SETTINGS_PY.parent.glob('*.py') if p != SETTINGS_PY)
    return [SETTINGS_PY]


def defined_in():
    """{top-level definition name: module stem ('__init__' or a sibling) that currently defines it}."""
    result = {}
    for path in package_files():
        for node in ast.parse(path.read_text(encoding='utf-8')).body:
            if isinstance(node, (ast.ClassDef, ast.FunctionDef)):
                result[node.name] = path.stem
            elif isinstance(node, ast.Assign):
                for target in node.targets:
                    if isinstance(target, ast.Name):
                        result[target.id] = path.stem
    return result


def _plan_data():
    top, node_lines = {}, {}
    for path in package_files():
        source = path.read_text(encoding='utf-8')
        lines = source.splitlines()
        for node in ast.parse(source).body:
            names = []
            if isinstance(node, (ast.ClassDef, ast.FunctionDef)):
                names = [node.name]
            elif isinstance(node, ast.Assign):
                names = [t.id for t in node.targets if isinstance(t, ast.Name)]
            for name in names:
                top[name], node_lines[name] = node, lines
    section_re = re.compile(r"DEFAULTS\[['\"]([A-Z_]+)['\"]\]")
    key_re = re.compile(r"['\"]([A-Z][A-Z0-9_]+)\.[A-Z][A-Z0-9_]+['\"]")
    deps, span, primary = {}, {}, {}
    for name, node in top.items():
        deps[name] = {n.id for n in ast.walk(node) if isinstance(n, ast.Name) and n.id in top and n.id != name}
        span[name] = node.end_lineno - node.lineno + 1
        if isinstance(node, ast.ClassDef):
            text = '\n'.join(node_lines[name][node.lineno - 1:node.end_lineno])
            counts = collections.Counter(section_re.findall(text) + key_re.findall(text))
            primary[name] = counts.most_common(1)[0][0] if counts else None
    module = {}
    for name, node in top.items():
        if isinstance(node, ast.ClassDef):
            module[name] = SECTION_MODULE.get(primary[name], DEFAULT_MODULE) if primary[name] else None
    module.update({k: v for k, v in OVERRIDES.items() if k in module})
    # classes that read no section follow the single module of their class dependencies
    for name in [n for n, m in module.items() if m is None]:
        targets = {module[d] for d in deps[name] if module.get(d)}
        module[name] = targets.pop() if len(targets) == 1 else DEFAULT_MODULE
    # helpers/constants: single user domain -> that domain, otherwise the shared leaf
    users = collections.defaultdict(set)
    for name, ds in deps.items():
        for d in ds:
            users[d].add(name)
    helpers = [n for n, node in top.items() if not isinstance(node, ast.ClassDef)]
    for name in helpers:
        module[name] = None
    for _ in range(len(helpers) + 1):
        changed = False
        for name in helpers:
            domains = {module[u] for u in users[name] if module.get(u)}
            if any(module[u] is None for u in users[name]):
                continue
            new = domains.pop() if len(domains) == 1 else COMMON
            if module[name] != new:
                module[name], changed = new, True
        if not changed:
            break
    for name in helpers:
        module.setdefault(name, COMMON)
        if module[name] is None:
            module[name] = COMMON
    return top, deps, span, primary, module


def plan(out=print):
    top, deps, span, primary, module = _plan_data()
    sizes = collections.Counter()
    counts = collections.Counter()
    for name, mod in module.items():
        sizes[mod] += span[name]
        counts[mod] += 1
    edges = collections.defaultdict(list)
    for name, ds in deps.items():
        for d in ds:
            if module[name] != module[d]:
                edges[(module[name], module[d])].append((name, d))
    graph = collections.defaultdict(set)
    for (a, b) in edges:
        graph[a].add(b)
        graph.setdefault(b, set())
    cycles = [sorted(c) for c in _scc(dict(graph)) if len(c) > 1]
    out('Proposed modules (top-level definitions only; imports/headers not counted):')
    for mod in sorted(sizes, key=lambda m: -sizes[m]):
        flag = '  <-- over target' if sizes[mod] > TARGET_MODULE_LINES else ''
        out(f'  {mod:14s} {counts[mod]:4d} definitions {sizes[mod]:5d} lines{flag}')
    out('Module dependencies (importer -> imported, count):')
    for (a, b), items in sorted(edges.items()):
        out(f'  {a} -> {b}: {len(items)}')
    if cycles:
        out(f'IMPORT CYCLES: {len(cycles)}')
        for comp in cycles:
            out('  cycle among: ' + ', '.join(comp))
            for (a, b), items in sorted(edges.items()):
                if a in comp and b in comp:
                    out(f'    {a} -> {b}: ' + ', '.join(f'{x}->{y}' for x, y in items[:6]))
    else:
        out('No import cycles in the proposed module graph.')
    return cycles


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--check', action='store_true')
    mode.add_argument('--write', action='store_true')
    mode.add_argument('--plan', action='store_true')
    args = parser.parse_args(argv)
    if args.plan:
        return 1 if plan() else 0
    if args.write:
        SURFACE.write_text(_render(build_surface()), encoding='utf-8')
        print(f'wrote {SURFACE.name}')
        return 0
    problems = check()
    for p in problems:
        print('PROBLEM:', p)
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
