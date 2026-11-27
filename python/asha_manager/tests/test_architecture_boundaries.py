#!/usr/bin/env python3
"""Architecture dependency-boundary enforcement.

The remediation review verified three concrete layering violations and fixed
them; these tests make the rules durable.  They scan real source files with
the ast module (comments/strings excluded by construction), so they are
deterministic and independent of import timing.

Boundary definition (docs/architecture-dependency-report.md):

    application composition (app.wiring) -> subsystem services
        (bluetooth / audio / process / gui) -> stable contracts and
        infrastructure (core / config / logger)

May-depend-on matrix (what each layer may import, and where enforced):

    app        everything (composition root; intentionally unrestricted)
    core       config, logger, stdlib          [rule 1, module level]
    config     core.events/.state, stdlib      [rule 2, every level]
    audio      config, core, process           (documented; not banned)
    bluetooth  config, core, process           (documented; not banned)
    process    config, core                    [rule 3: bans bluetooth/gui/app,
                                                module level]
    gui        config, stdlib                  (documented; not banned)

Documented cross-subsystem edges that exist and are intentional:
audio.combiner -> process (sink command plumbing), bluetooth.* -> process
(subprocess cache / helper text).  They are listed in
docs/architecture-dependency-report.md and are deliberately NOT banned here;
the bans below cover the verified violations only.

Rules enforced here (both ``import X`` and ``from X import y`` statement
forms, absolute and relative spellings, aliases, multi-name statements and
package-level imports -- see TestImportFormDetection):

1. ``core`` must not import a concrete subsystem implementation.  The
   pre-remediation ``core/bootstrap.py`` eagerly imported bluetooth, audio,
   process and even the GUI manager; assembly now lives in
   ``app/wiring.py`` and ``core/bootstrap.py`` is a lazily-resolving
   compatibility re-export with no module-level subsystem import.
2. ``config`` must not import a subsystem module at ANY level (module or
   function).  The verified violation was ``config/settings.py`` importing
   ``_safe_compile`` from ``process/stream_parser.py``; the helper is owned
   by ``config/regex_safety.py`` now.
3. ``process`` must not import ``bluetooth``/``gui``/``app``; the
   bluetooth-facing direction is the other way (bluetooth imports the
   process subprocess cache and helper text).
4. The GATT volume-selection policy has exactly one definition, owned by
   ``bluetooth/volume_selection.py``; connector/gatt_manager/reconnect bind
   the same function object (consolidation pins live in
   test_effective_volume_consolidation.py -- here we assert the ownership
   edge: gatt_manager must not import from connector).
5. Application assembly has exactly one owner: ``app/wiring.py`` defines
   ``Bootstrap``; ``core/bootstrap.py`` defines no classes and resolves the
   same object lazily.

Import-time attribute access through the lazy package surfaces
(``asha_manager.bluetooth.connector`` resolved via module ``__getattr__``)
is the documented compatibility mechanism, not an import statement; it is
covered by the lazy-surface tests (test_xt_perf_regressions.py) and the
identity tests here, not by the statement scanners.
"""
import ast
import unittest
from pathlib import Path

import asha_manager
from settings_source import settings_package_source

ROOT = Path(asha_manager.__file__).parent

SUBSYSTEM_TOPS = ("bluetooth", "audio", "process", "gui", "app")


def _parse_source(source, filename="<source>"):
    """Parse Python source, turning syntax failures into useful diagnostics.

    A scan must never silently skip an unparseable file: the assertion text
    carries the filename, message, line and column so the offending file is
    immediately actionable.
    """
    try:
        return ast.parse(source, filename=filename)
    except SyntaxError as exc:
        raise AssertionError(
            f"architecture scan could not parse {filename}: "
            f"{exc.msg} (line {exc.lineno}, column {exc.offset}); "
            "fix or exclude the file explicitly"
        ) from None


def _escape_tops(node, depth):
    """Return the subsystem tops an import node binds across layers.

    ``depth`` is the number of package components below ``asha_manager``
    that contain the scanned file (``asha_manager/core/x.py`` -> 1,
    ``asha_manager/bluetooth/delay/y.py`` -> 2, ``asha_manager/cli.py`` ->
    0).  A relative import escapes the file's own subsystem exactly when it
    resolves to the ``asha_manager`` root package, i.e. ``level == depth+1``;
    shallower relative imports stay inside the owning subsystem, and deeper
    ones are import errors by construction.  Handles:

    - ``ast.Import`` statements (plain, aliased, multi-name, dotted)
    - ``ast.ImportFrom`` absolute (``from asha_manager.bluetooth import x``)
    - ``ast.ImportFrom`` package-level (``from asha_manager import bluetooth``)
    - ``ast.ImportFrom`` relative (``from ..bluetooth import x``,
      ``from .. import bluetooth``, ``from ...app import wiring`` at depth 2)
    """
    tops = set()
    if isinstance(node, ast.Import):
        for alias in node.names:
            parts = alias.name.split(".")
            if parts[0] == "asha_manager" and len(parts) >= 2 and parts[1] in SUBSYSTEM_TOPS:
                tops.add(parts[1])
        return tops
    if isinstance(node, ast.ImportFrom):
        if node.level == 0:
            parts = (node.module or "").split(".")
            if parts[0] != "asha_manager":
                return tops
            if len(parts) >= 2:
                if parts[1] in SUBSYSTEM_TOPS:
                    tops.add(parts[1])
            else:  # from asha_manager import bluetooth[, process]
                tops.update(a.name for a in node.names if a.name in SUBSYSTEM_TOPS)
            return tops
        if node.level == depth + 1:  # resolves to the asha_manager root
            if node.module:
                top = node.module.split(".")[0]
                if top in SUBSYSTEM_TOPS:
                    tops.add(top)
            else:  # from .. import bluetooth[, process]
                tops.update(a.name for a in node.names if a.name in SUBSYSTEM_TOPS)
        return tops
    return tops


def _scan(source, depth, banned, all_levels=False, filename="<source>"):
    """Return human-readable offenders for prohibited subsystem imports.

    Module-level scope by default (tree.body); ``all_levels=True`` walks the
    whole AST including function bodies (the config rule, whose verified
    violation was a function-level import).  Aliased names are reported by
    their bound module so the message stays actionable.
    """
    tree = _parse_source(source, filename=filename)
    nodes = ast.walk(tree) if all_levels else tree.body
    offenders = []
    for node in nodes:
        if not isinstance(node, (ast.Import, ast.ImportFrom)):
            continue
        hits = _escape_tops(node, depth) & set(banned)
        if hits:
            kind = "import" if isinstance(node, ast.Import) else "from-import"
            offenders.append(f"{filename}:{node.lineno} {kind} -> {sorted(hits)}")
    return offenders


class TestFoundationBoundaries(unittest.TestCase):
    """Foundational layers must not depend on concrete outer layers."""

    def _module_files(self, sub):
        return sorted((ROOT / sub).rglob("*.py"))

    def _assert_no_module_level_subsystem_imports(self, sub):
        """Module-level imports only: the import-graph cost the review
        measured comes from eager package/module imports.  Function-level
        lazy imports are the approved compatibility mechanism (the shim's
        ``__getattr__``) and are scanned by the all-levels config rule
        where the actual violation lived."""
        offenders = []
        for path in self._module_files(sub):
            if "__pycache__" in path.parts:
                continue
            rel = path.relative_to(ROOT).as_posix()
            depth = len(path.parent.relative_to(ROOT).parts)
            offenders += _scan(
                path.read_text(encoding="utf-8"), depth, SUBSYSTEM_TOPS, filename=rel
            )
        self.assertEqual(offenders, [],
                         f"{sub}/ must not import subsystem packages at "
                         f"module level (application composition belongs in "
                         f"app/wiring.py): {offenders}")

    def test_core_never_imports_subsystem_implementations(self):
        # core/bootstrap.py is the compatibility re-export shim; it resolves
        # names lazily on attribute access and must keep zero module-level
        # subsystem imports -- which this scan enforces for every core
        # module including the shim.
        self._assert_no_module_level_subsystem_imports("core")

    def test_config_never_imports_subsystems_at_any_level(self):
        # Function-level imports count: the verified violation was a lazy
        # import inside settings.py.  Scan every node, not just module level.
        offenders = []
        for path in self._module_files("config"):
            if "__pycache__" in path.parts:
                continue
            rel = path.relative_to(ROOT).as_posix()
            depth = len(path.parent.relative_to(ROOT).parts)
            offenders += _scan(
                path.read_text(encoding="utf-8"), depth, SUBSYSTEM_TOPS,
                all_levels=True, filename=rel,
            )
        self.assertEqual(offenders, [],
                         "config/ must not import subsystem packages at any "
                         f"level: {offenders}")

    def test_process_does_not_import_bluetooth_gui_or_app(self):
        offenders = []
        for path in self._module_files("process"):
            if "__pycache__" in path.parts:
                continue
            rel = path.relative_to(ROOT).as_posix()
            depth = len(path.parent.relative_to(ROOT).parts)
            offenders += _scan(
                path.read_text(encoding="utf-8"), depth,
                ("bluetooth", "gui", "app"), filename=rel,
            )
        self.assertEqual(offenders, [],
                         f"process/ must not import bluetooth/gui/app: {offenders}")


class TestImportFormDetection(unittest.TestCase):
    """Both import statement forms are detected; valid imports stay legal.

    These regression tests pin the scanner semantics on synthetic sources:
    the pre-strengthening detector only inspected ``ast.ImportFrom`` nodes
    with ``level == 2``, so a plain ``import asha_manager.bluetooth`` (or an
    absolute ``from asha_manager.bluetooth import ...``) bypassed every
    boundary rule.  Each case here fails against that old detector.
    """

    def _assert_flagged(self, source, expected, depth=1, all_levels=False):
        offenders = _scan(source, depth, SUBSYSTEM_TOPS, all_levels=all_levels,
                          filename="synthetic.py")
        self.assertEqual(len(offenders), len(expected),
                         f"expected {expected}, got {offenders}")
        for offender, want in zip(offenders, expected):
            self.assertIn(want, offender)

    def test_plain_import_statement_is_detected(self):
        self._assert_flagged("import asha_manager.bluetooth\n", ["bluetooth"])
        self._assert_flagged(
            "import asha_manager.process\n", ["process"])

    def test_aliased_import_statement_is_detected(self):
        self._assert_flagged(
            "import asha_manager.bluetooth as bt\n", ["bluetooth"])
        self._assert_flagged(
            "import asha_manager.gui.manager as gm\n", ["gui"])

    def test_multiple_modules_in_one_import_are_all_detected(self):
        # One statement binds both subsystems; the scanner reports one
        # offender node carrying every prohibited top it resolves.
        offenders = _scan(
            "import os, asha_manager.process, asha_manager.gui\n",
            1, SUBSYSTEM_TOPS, filename="synthetic.py")
        self.assertEqual(len(offenders), 1, offenders)
        self.assertIn("process", offenders[0])
        self.assertIn("gui", offenders[0])

    def test_multiple_names_in_one_from_import_are_detected(self):
        offenders = _scan(
            "from asha_manager import bluetooth, process\n",
            1, SUBSYSTEM_TOPS, filename="synthetic.py")
        self.assertEqual(len(offenders), 1, offenders)
        self.assertIn("bluetooth", offenders[0])
        self.assertIn("process", offenders[0])

    def test_absolute_from_import_is_detected(self):
        self._assert_flagged(
            "from asha_manager.bluetooth import BluetoothManager\n",
            ["bluetooth"])

    def test_package_level_absolute_from_import_is_detected(self):
        # `from asha_manager import bluetooth` binds the subsystem package.
        self._assert_flagged(
            "from asha_manager import bluetooth\n", ["bluetooth"])

    def test_package_level_relative_import_is_detected(self):
        self._assert_flagged("from .. import bluetooth\n", ["bluetooth"])

    def test_deeper_relative_escape_is_detected(self):
        # A module two packages down (e.g. bluetooth/delay/x.py) escaping
        # with a three-dot import.
        self._assert_flagged("from ...app import wiring\n", ["app"], depth=2)

    def test_function_level_import_is_caught_by_all_levels_rule(self):
        self._assert_flagged(
            "def helper():\n    import asha_manager.bluetooth\n",
            ["bluetooth"], all_levels=True)
        self._assert_flagged(
            "def helper():\n    from asha_manager.bluetooth import x\n",
            ["bluetooth"], all_levels=True)

    def test_module_level_scope_excludes_function_bodies(self):
        # The core/process rules are module-level by documented rationale;
        # function-level lazy imports are the approved shim mechanism.
        self.assertEqual(_scan(
            "def helper():\n    import asha_manager.bluetooth\n",
            1, SUBSYSTEM_TOPS), [])

    def test_valid_and_documented_imports_stay_permitted(self):
        # Scanner semantics for a depth-1 file under the core rule's banned
        # set (SUBSYSTEM_TOPS): core may import config/logger/stdlib and any
        # intra-package sibling.
        allowed = [
            "import os\n",
            "import asha_manager\n",                              # root only
            "from ..core.events import EventKind\n",              # foundation edge
            "from ..config.settings import Settings\n",           # foundation edge
            "from .connector import BluetoothConnector\n",        # intra
            "from . import sibling\n",                            # intra
            "from ..logger import get_logger\n",                  # foundation
            "import asha_manager.logger\n",                       # foundation
            "from asha_manager import logger\n",                  # foundation
        ]
        for source in allowed:
            self.assertEqual(_scan(source, 1, SUBSYSTEM_TOPS), [],
                             f"must not flag: {source!r}")
            self.assertEqual(_scan(source, 1, SUBSYSTEM_TOPS, all_levels=True),
                             [], f"must not flag: {source!r}")

    def test_documented_cross_subsystem_edges_are_not_banned(self):
        # bluetooth -> process is an intentional edge (subprocess cache,
        # helper text); only core/config/process are scanned for subsystem
        # imports, so a depth-1 file importing ..process violates nothing
        # under the process rule's banned set (bluetooth/gui/app).
        self.assertEqual(
            _scan("from ..process import cached_cmd\n", 1,
                  ("bluetooth", "gui", "app")),
            [])

    def test_unparseable_source_fails_with_actionable_diagnostic(self):
        with self.assertRaises(AssertionError) as ctx:
            _scan("def broken(:\n    pass\n", 1, SUBSYSTEM_TOPS,
                  filename="real_module.py")
        message = str(ctx.exception)
        for fragment in ("real_module.py", "line 1", "parse"):
            self.assertIn(fragment, message)


class TestCrossLayerPolicyOwnership(unittest.TestCase):
    """The verified cross-layer couplings stay fixed."""

    def test_gatt_manager_does_not_import_connector(self):
        # Verified violation: gatt_manager imported _effective_volume from
        # the heavyweight connector.  The policy is owned by
        # volume_selection.py; gatt_manager must bind it from there.
        src = (ROOT / "bluetooth" / "gatt_manager.py").read_text(encoding="utf-8")
        self.assertNotIn("from .connector import", src,
                         "gatt_manager must not import the connector module")
        self.assertIn("from .volume_selection import _effective_volume", src)

    def test_settings_does_not_import_process(self):
        # Verified violation: settings imported _safe_compile from
        # process/stream_parser.py.  Enforced at every level by
        # TestFoundationBoundaries; this pin documents the exact fix.
        src = settings_package_source()
        self.assertNotIn("process.stream_parser", src)
        self.assertIn("from ..regex_safety import _safe_compile", src)


class TestCompositionOwnership(unittest.TestCase):
    """Application assembly has exactly one owner."""

    def test_bootstrap_class_is_defined_only_in_app_wiring(self):
        wiring_src = (ROOT / "app" / "wiring.py").read_text(encoding="utf-8")
        self.assertIn("class Bootstrap", wiring_src)
        shim_src = (ROOT / "core" / "bootstrap.py").read_text(encoding="utf-8")
        self.assertNotIn("class Bootstrap", shim_src,
                         "core/bootstrap.py must stay a re-export shim")

    def test_shim_resolves_the_same_bootstrap_object_lazily(self):
        # Identity: both import paths hand out the same class object, and
        # importing the shim does not execute the application graph.
        import subprocess
        import sys
        proc = subprocess.run(
            [sys.executable, "-B", "-c", '''
import sys
import asha_manager.core.bootstrap as shim
assert "asha_manager.app.wiring" not in sys.modules, "shim imported the graph eagerly"
from asha_manager.core.bootstrap import Bootstrap
import asha_manager.app.wiring as wiring
assert Bootstrap is wiring.Bootstrap
assert "asha_manager.app.wiring" in sys.modules
'''],
            cwd=str(ROOT.parent), capture_output=True, text=True, timeout=120)
        self.assertEqual(proc.returncode, 0, proc.stderr[-400:])

    def test_core_bootstrap_shim_has_no_module_level_subsystem_import(self):
        # Belt and braces for rule 1 at the exact file the review flagged;
        # same scanner semantics as the core rule (both statement forms).
        path = ROOT / "core" / "bootstrap.py"
        offenders = _scan(
            path.read_text(encoding="utf-8"), 1, SUBSYSTEM_TOPS,
            filename="core/bootstrap.py")
        self.assertEqual(offenders, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
