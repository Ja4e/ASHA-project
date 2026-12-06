"""Regression tests for defects the performance overhaul introduced.

Each test fails on the overhauled tree before its fix:

* ANSI colour codes leaked into redirected (non-tty) log output,
* a float-typed key given an int beyond float range raised OverflowError,
* the ASHA ready marker was missed when one read was larger than the trimmed
  readiness buffer,
* the lazily loaded ``config`` / ``core`` packages no longer exposed their
  submodules as attributes,
* the lazily loaded subsystem packages (``bluetooth`` / ``audio`` /
  ``process`` / ``gui`` / ``app``) must keep every documented import path
  working and must not initialize unrelated subsystems from a leaf import.
"""
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest
from test_asha_startup_readiness_profile import make, start

from asha_manager.config.loader import ConfigResolver

ROOT = Path(__file__).resolve().parents[2]


def _run(code, **kwargs):
    return subprocess.run([sys.executable, '-B', '-c', textwrap.dedent(code)], cwd=ROOT,
                          capture_output=True, text=True, timeout=120, **kwargs)


# ------------------------------------------------------------------ logging

def test_colours_are_stripped_from_redirected_log_output():
    pytest.importorskip('colorama')
    proc = _run('''
        from asha_manager.config.defaults import DEFAULTS
        from asha_manager.config.loader import ConfigLoader, ConfigResolver
        import asha_manager.logger as L
        cfg = ConfigResolver(ConfigLoader({}, file_data={}), DEFAULTS)
        L.setup_logging(cfg)
        log = L.LazyLogger("probe", cfg)
        log.error("an error")
        log.warning("a warning")
        log.asha("an asha line")
    ''')
    assert proc.returncode == 0, proc.stderr
    assert proc.stderr.count('[') >= 3                  # the lines were written ...
    assert '\x1b[' not in proc.stderr                   # ... without escape sequences
    assert '[ERROR] an error' in proc.stderr and '[ASHA] an asha line' in proc.stderr
    assert '[ERROR] [ERR]' not in proc.stderr          # level printed once, not twice


def test_importing_the_logger_module_still_does_not_touch_stdio():
    pytest.importorskip('colorama')
    proc = _run('''
        import sys
        out, err = sys.stdout, sys.stderr
        import asha_manager.logger
        assert sys.stdout is out and sys.stderr is err, "import must not wrap stdio"
    ''')
    assert proc.returncode == 0, proc.stderr


# ------------------------------------------------------------- loader coerce

def test_an_int_beyond_float_range_is_inf_for_a_float_key_not_an_exception():
    assert ConfigResolver._coerce(10 ** 400, float) == float('inf')


@pytest.mark.parametrize('value,hint,expected', [
    (5, float, 5.0), (5.5, float, 5.5), ('2.5', float, 2.5), (7, int, 7), (7.0, int, 7), ('7', int, 7)])
def test_coerce_fast_paths_keep_their_results(value, hint, expected):
    result = ConfigResolver._coerce(value, hint)
    assert result == expected and type(result) is hint


# ------------------------------------------------------- ASHA readiness marker

def test_ready_marker_inside_a_read_larger_than_the_buffer_cap_is_still_found():
    marker = 'CUSTOM READY'
    big = 20000                                   # far above max(2 * len(marker), 4096)
    _cfg, _settings, owner = make({'STARTUP_READY_MARKER': marker, 'STARTUP_READY_TIMEOUT': 5,
                                   'SELECT_TIMEOUT': .05, 'READ_BUF_SIZE': 65536})
    payload = (b'x' * 100) + marker.encode() + (b'y' * big)     # marker NOT in the last 4096 characters
    result, proc, elapsed, _sleeps, _poll, _read = start(owner, [payload])
    assert result == (42, proc, 17, False)
    owner.terminate.assert_not_called()
    # A missed marker does not fail the start, it makes it wait out the whole
    # STARTUP_READY_TIMEOUT (5 s here) and then proceed with a warning.
    assert elapsed == pytest.approx(.05)
    owner.logger.asha.assert_any_call('ASHA ready marker detected')


def test_ready_marker_split_across_two_ordinary_reads_is_still_found():
    _cfg, _settings, owner = make({'STARTUP_READY_MARKER': 'CUSTOM READY', 'STARTUP_READY_TIMEOUT': 5,
                                   'SELECT_TIMEOUT': .05, 'READ_BUF_SIZE': 1024})
    result, proc, *_ = start(owner, [b'noise ' * 300 + b'CUSTOM ', b'READY' + b' tail'])
    assert result == (42, proc, 17, False)


# ------------------------------------------------- lazy package attribute access

@pytest.mark.parametrize('package,names', [
    ('config', ['config_save', 'loader', 'defaults', 'schema', 'settings', 'catalog', 'session_config',
                'change_handler', 'migration']),
    ('core', ['lock', 'state', 'event_bus', 'health', 'snapshot', 'events', 'async_loop']),
    ('bluetooth', ['backend', 'bluetoothctl', 'cache', 'manager', 'connector', 'asha_monitor']),
    ('audio', ['combiner', 'packet_loss']),
    ('process', ['asha', 'device_manager', 'persistent', 'stream_parser', 'subprocess_cache', 'helper_text']),
    ('gui', ['gtk_manager', 'gtk_ui']),
    ('app', ['application', 'wiring']),
])
def test_submodules_are_reachable_as_attributes_of_the_lazy_packages(package, names):
    for name in names:                            # fresh interpreter per name: nothing imported beforehand
        proc = _run(f'''
            import importlib
            import asha_manager.{package} as pkg
            value = getattr(pkg, {name!r})
            assert getattr(value, "__name__", "") == "asha_manager.{package}.{name}", value
            assert importlib.import_module("asha_manager.{package}.{name}") is value
        ''')
        assert proc.returncode == 0, f'{package}.{name}: {proc.stderr[-300:]}'


@pytest.mark.parametrize('package', ['config', 'core', 'bluetooth', 'audio', 'process', 'gui', 'app'])
def test_unknown_names_on_the_lazy_packages_still_raise_attribute_error(package):
    proc = _run(f'''
        import asha_manager.{package} as pkg
        for name in ("no_such_thing", "_private", "a.b", "__wrapped__"):
            assert not hasattr(pkg, name), name
        try:
            pkg.no_such_thing
        except AttributeError as exc:
            assert "no attribute" in str(exc)
        else:
            raise SystemExit("AttributeError expected")
        from asha_manager.{package} import *            # __all__ resolves lazily
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


# ------------------------------------------------- leaf-import isolation

@pytest.mark.parametrize('leaf,forbidden', [
    # Importing a small bluetooth leaf must not execute the application
    # composition graph, the GTK UI, the ASHA process manager or the
    # monitor.  (The package __init__ files are lazy; the graph only loads
    # when app.wiring / application is actually imported.)
    ('asha_manager.bluetooth.cache',
     ['asha_manager.app.application', 'asha_manager.app.wiring',
      'asha_manager.gui.gtk_manager', 'asha_manager.process.asha',
      'asha_manager.bluetooth.manager', 'asha_manager.bluetooth.asha_monitor']),
    ('asha_manager.process.stream_parser',
     ['asha_manager.app.wiring', 'asha_manager.gui.gtk_manager',
      'asha_manager.process.asha', 'asha_manager.process.device_manager',
      'asha_manager.bluetooth.manager']),
    ('asha_manager.audio.packet_loss',
     ['asha_manager.app.wiring', 'asha_manager.gui.gtk_manager',
      'asha_manager.process.asha', 'asha_manager.bluetooth.manager']),
])
def test_leaf_imports_do_not_initialize_unrelated_subsystems(leaf, forbidden):
    proc = _run(f'''\
        import importlib, sys
        importlib.import_module({leaf!r})
        loaded = [name for name in {forbidden!r} if name in sys.modules]
        assert not loaded, "leaf import initialized unrelated subsystems: %r" % loaded
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]


def test_documented_star_imports_still_resolve_on_the_lazy_subsystem_packages():
    proc = _run('''
        from asha_manager.bluetooth import *      # noqa: F401,F403
        from asha_manager.audio import *          # noqa: F401,F403
        from asha_manager.process import *        # noqa: F401,F403
        from asha_manager.gui import *            # noqa: F401,F403
        from asha_manager.app import *            # noqa: F401,F403
        import asha_manager.bluetooth as b
        assert b.HAS_DBUS in (True, False)
        import asha_manager.gui as g
        assert isinstance(g.HAS_GTK, bool)
    ''')
    assert proc.returncode == 0, proc.stderr[-400:]
