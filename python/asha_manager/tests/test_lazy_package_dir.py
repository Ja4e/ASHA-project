"""Truthful introspection and caching contracts of the lazy package surfaces.

The lazy ``__init__.py`` files (PEP 562) originally returned ``sorted(__all__)``
from ``__dir__``, which hid the public submodules their ``__getattr__``
resolves -- the eager packages used to bind every submodule as a package
attribute, so ``dir()`` listed them and tooling (completers, docs, debugging)
relies on that view.  These tests pin the fixed contract:

* ``dir(pkg)`` lists every public submodule without importing it,
* ``dir(pkg)`` includes every ``__all__`` export,
* every name ``dir(pkg)`` reports is actually resolvable (no misleading
  entries),
* repeated attribute access returns the identical cached object and stays
  backed by ``sys.modules`` (import caching), and
* the introspection never eagerly loads the application graph.

The pre-fix tree fails the dir tests (public submodules missing); the eager
pre-remediation tree fails the no-eager-load assertions.
"""
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]

LAZY_PACKAGES = ('config', 'core', 'bluetooth', 'audio', 'process', 'gui', 'app')


def _run(code):
    return subprocess.run([sys.executable, '-B', '-c', textwrap.dedent(code)], cwd=ROOT,
                          capture_output=True, text=True, timeout=120)


@pytest.mark.parametrize('package,submodule', [
    ('config', 'settings'),
    ('core', 'async_loop'),
    ('bluetooth', 'connector'),
    ('audio', 'combiner'),
    ('process', 'stream_parser'),
    ('gui', 'gtk_manager'),
    ('app', 'wiring'),
])
def test_dir_lists_public_submodules_without_loading_them(package, submodule):
    proc = _run(f'''
        import sys
        import asha_manager.{package} as pkg
        listing = dir(pkg)
        assert {submodule!r} in listing, "submodule missing from dir(): %r" % (listing,)
        mod = "asha_manager.{package}.{submodule}"
        assert mod not in sys.modules, "dir() eagerly imported %s" % mod
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


@pytest.mark.parametrize('package', LAZY_PACKAGES)
def test_dir_includes_every_exported_name(package):
    proc = _run(f'''
        import asha_manager.{package} as pkg
        listing = dir(pkg)
        missing = [name for name in pkg.__all__ if name not in listing]
        assert not missing, "__all__ names hidden from dir(): %r" % missing
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


@pytest.mark.parametrize('package', LAZY_PACKAGES)
def test_every_dir_entry_is_resolvable(package):
    # No misleading introspection: anything dir() reports must be obtainable
    # through normal attribute access (this resolves submodules lazily, so
    # the process imports them -- that is the point of the assertion).
    proc = _run(f'''
        import asha_manager.{package} as pkg
        unresolvable = [name for name in dir(pkg) if not hasattr(pkg, name)]
        assert not unresolvable, "dir() advertised unresolvable names: %r" % unresolvable
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


@pytest.mark.parametrize('package,export', [
    ('config', 'ConfigLoader'),
    ('core', 'EventBus'),
    ('bluetooth', 'BluetoothManager'),
    ('audio', 'Sink'),
    ('process', 'DeviceManager'),
    ('gui', 'GtkUIManager'),
    ('app', 'Application'),
])
def test_repeated_access_returns_the_identical_cached_object(package, export):
    proc = _run(f'''
        import importlib, sys
        import asha_manager.{package} as pkg
        first = getattr(pkg, {export!r})
        second = getattr(pkg, {export!r})          # cached in the module dict
        assert first is second
        # The PEP 562 resolver caches into globals(); a third lookup bypasses
        # __getattr__ entirely and still yields the same object.
        assert pkg.__dict__[{export!r}] is first
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


@pytest.mark.parametrize('package,submodule', [
    ('bluetooth', 'connector'),
    ('process', 'subprocess_cache'),
    ('audio', 'combiner'),
])
def test_submodule_access_is_backed_by_sys_modules(package, submodule):
    proc = _run(f'''
        import importlib, sys
        import asha_manager.{package} as pkg
        attr = getattr(pkg, {submodule!r})
        direct = importlib.import_module("asha_manager.{package}.{submodule}")
        assert attr is direct, "package attribute and imported module differ"
        assert "asha_manager.{package}.{submodule}" in sys.modules
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


def test_dir_introspection_never_loads_the_application_graph():
    proc = _run('''
        import sys
        import asha_manager.bluetooth, asha_manager.audio, asha_manager.process
        import asha_manager.gui, asha_manager.app, asha_manager.core, asha_manager.config
        for pkg in (asha_manager.bluetooth, asha_manager.audio, asha_manager.process,
                    asha_manager.gui, asha_manager.app, asha_manager.core,
                    asha_manager.config):
            dir(pkg)
        assert "asha_manager.app.wiring" not in sys.modules, \\
            "dir() eagerly imported the composition root"
        assert "asha_manager.app.application" not in sys.modules, \\
            "dir() eagerly imported the application"
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


def test_optional_dependency_submodule_stays_off_the_attribute_surface():
    # bluetooth.agent needs dbus-python; the pre-remediation eager surface
    # never bound it as a package attribute, so the lazy surface keeps it
    # off dir() and raises AttributeError on attribute access (the direct
    # submodule import remains the documented path on hosts with dbus).
    proc = _run('''
        import asha_manager.bluetooth as pkg
        assert "agent" not in dir(pkg), "agent must stay off dir()"
        try:
            pkg.agent
        except AttributeError as exc:
            assert "agent" in str(exc) and "directly" in str(exc)
        else:
            raise SystemExit("AttributeError expected for pkg.agent")
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]
