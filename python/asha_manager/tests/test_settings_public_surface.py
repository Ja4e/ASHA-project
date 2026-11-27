"""Public-surface guard for asha_manager.config.settings (split safety net).

The snapshot validation/settings_public_surface.csv lists every name other code
imports from the settings module plus its public classes, functions and constants.
Whatever the module's internal layout becomes (single file, or a package whose
``__init__`` re-exports domain modules), these names must keep resolving with the
same kind.  Regenerate deliberately with
``python asha_manager/tests/validation/settings_surface.py --write``.
"""
import sys

from test_configuration_rewiring import ROOT

sys.path.insert(0, str(ROOT / 'tests' / 'validation'))
import settings_surface  # noqa: E402


def test_snapshot_matches_the_live_module():
    assert settings_surface.check() == []


def test_names_imported_elsewhere_are_in_the_snapshot():
    snapshot = {row['name'] for row in settings_surface.build_surface()}
    assert {'DEFAULTS', 'configuration_options', '_check_text_codec'} <= snapshot
    assert settings_surface.required_names() <= set(settings_surface.live_surface())


def test_tarjan_finds_a_cycle_and_ignores_a_dag():
    assert settings_surface._scc({'a': {'b'}, 'b': {'c'}, 'c': set()}) \
        and all(len(c) == 1 for c in settings_surface._scc({'a': {'b'}, 'b': {'c'}, 'c': set()}))
    cyc = [c for c in settings_surface._scc({'a': {'b'}, 'b': {'a'}, 'c': {'a'}}) if len(c) > 1]
    assert cyc and sorted(cyc[0]) == ['a', 'b']


def test_proposed_split_has_no_import_cycles_and_fits_the_size_target():
    """The plan is derived from every definition in the package, wherever it now lives."""
    assert settings_surface.plan(out=lambda *_: None) == []
    top, deps, span, primary, module = settings_surface._plan_data()
    sizes = {}
    for name, mod in module.items():
        sizes[mod] = sizes.get(mod, 0) + span[name]
    assert max(sizes.values()) <= settings_surface.TARGET_MODULE_LINES


def _peeled():
    """{sibling module stem: [definition names]} for modules already split out of __init__."""
    out = {}
    for name, stem in settings_surface.defined_in().items():
        if stem != '__init__':
            out.setdefault(stem, []).append(name)
    return out


def test_every_peeled_module_holds_exactly_what_the_plan_assigns():
    module = settings_surface._plan_data()[4]
    for stem, names in _peeled().items():
        wrong = sorted(n for n in names if module[n] != stem)
        assert wrong == [], f'{stem} defines names the plan assigns elsewhere: {wrong}'


def test_peeled_modules_import_only_downwards_and_never_cyclically():
    import ast
    graph = {}
    for path in settings_surface.package_files()[1:]:
        edges = set()
        for node in ast.parse(path.read_text(encoding='utf-8')).body:
            if isinstance(node, ast.ImportFrom) and node.level == 1 and node.module and '.' not in node.module:
                edges.add(node.module)
        graph[path.stem] = edges
    assert not graph.get('_common'), '_common must be a leaf'
    for comp in settings_surface._scc({k: set(v) for k, v in graph.items()}):
        assert len(comp) == 1, f'import cycle among {comp}'


def test_the_facade_exposes_the_very_same_objects_as_the_defining_modules():
    import importlib
    facade = importlib.import_module(settings_surface.MODULE)
    surface = {row['name'] for row in settings_surface.build_surface()}
    for stem, names in _peeled().items():
        defining = importlib.import_module(f'{settings_surface.MODULE}.{stem}')
        for name in names:
            if name in surface:
                assert getattr(facade, name) is getattr(defining, name), f'{name}: facade != {stem}'
