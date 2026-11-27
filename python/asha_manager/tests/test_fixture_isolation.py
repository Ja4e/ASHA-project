"""Regressions for scoped connector dependencies and GI module restoration."""
import sys
import types
import unittest
from unittest.mock import patch

import pytest

import test_spawn_gap_timing as spawn_gap
from _bluez_stub import _install_gi_stub, _remove_gi_stub

GI_NAMES = ("gi", "gi.repository", "gi.repository.GLib")
MISSING = object()


def gi_state():
    return {name: sys.modules.get(name, MISSING) for name in GI_NAMES}


def assert_gi_state(expected):
    for name, value in expected.items():
        assert sys.modules.get(name, MISSING) is value, name


@pytest.mark.parametrize("delay", [0.0, 0.4])
def test_spawn_fixture_uses_unobservable_property_and_restores_boundaries(delay):
    original_probe = spawn_gap.connector_mod.read_device_property_bool
    original_command = spawn_gap.connector_mod.cached_cmd
    case = spawn_gap.TestSpawnGapTiming()
    try:
        case.setUp()
        assert case.property_probe.return_value is None
        result, logger, _ = case._run_attempt(delay)
        assert result is True
        case.property_probe.assert_called()
        assert len(logger.find("[PRE-CONNECT-TIMING]")) == 1
        assert f"pre_connect_delay configured={delay:.3f}s" in logger.find("[PRE-CONNECT-TIMING]")[0]
    finally:
        case.doCleanups()
    assert spawn_gap.connector_mod.read_device_property_bool is original_probe
    assert spawn_gap.connector_mod.cached_cmd is original_command


def test_spawn_fixture_allows_authoritative_false_override():
    case = spawn_gap.TestSpawnGapTiming()
    try:
        case.setUp()
        case.property_probe.return_value = False
        result, logger, _ = case._run_attempt(0.0)
        assert result is False  # Production authority semantics remain intact.
        assert len(logger.find("[PRE-CONNECT-TIMING]")) == 1
    finally:
        case.doCleanups()


def test_spawn_fixture_restores_after_setup_failure():
    original_probe = spawn_gap.connector_mod.read_device_property_bool
    original_command = spawn_gap.connector_mod.cached_cmd
    case = spawn_gap.TestSpawnGapTiming()
    try:
        case.setUp()
        with patch.object(spawn_gap, "_make_connector", side_effect=RuntimeError("controlled setup failure")):
            with pytest.raises(RuntimeError, match="controlled setup failure"):
                case._run_attempt(0.0)
    finally:
        case.doCleanups()
    assert spawn_gap.connector_mod.read_device_property_bool is original_probe
    assert spawn_gap.connector_mod.cached_cmd is original_command


def test_gi_stub_restores_exact_existing_modules_and_leaves_siblings(monkeypatch):
    originals = {name: types.ModuleType(name) for name in GI_NAMES}
    for name, value in originals.items():
        monkeypatch.setitem(sys.modules, name, value)
    sibling = types.ModuleType("gi.repository.GObject")
    monkeypatch.setitem(sys.modules, "gi.repository.GObject", sibling)
    state = _install_gi_stub()
    try:
        for name, original in originals.items():
            assert sys.modules[name] is not original
    finally:
        _remove_gi_stub(state)
    assert_gi_state(originals)
    assert sys.modules["gi.repository.GObject"] is sibling
    _remove_gi_stub(state)  # Idempotent; must not delete restored modules.
    assert_gi_state(originals)


def test_gi_stub_removes_only_entries_that_were_absent(monkeypatch):
    for name in GI_NAMES:
        monkeypatch.delitem(sys.modules, name, raising=False)
    expected = gi_state()
    state = _install_gi_stub()
    try:
        assert all(name in sys.modules for name in GI_NAMES)
    finally:
        _remove_gi_stub(state)
    assert_gi_state(expected)


def test_gi_stub_preserves_none_entries_and_nested_scopes(monkeypatch):
    monkeypatch.setitem(sys.modules, "gi", None)
    expected = gi_state()
    outer = _install_gi_stub()
    try:
        outer_state = gi_state()
        inner = _install_gi_stub()
        try:
            assert sys.modules["gi"] is not outer_state["gi"]
        finally:
            _remove_gi_stub(inner)
        assert_gi_state(outer_state)
    finally:
        _remove_gi_stub(outer)
    assert_gi_state(expected)


def test_gi_class_cleanup_runs_even_when_setup_class_fails():
    from test_dbus_proxy_architecture import _GLibTestBase
    expected = gi_state()

    class FailingSetup(_GLibTestBase):
        @classmethod
        def setUpClass(cls):
            super().setUpClass()
            raise RuntimeError("controlled class setup failure")

        def test_body(self):
            raise AssertionError("must not execute")

    result = unittest.TestResult()
    unittest.TestSuite([FailingSetup("test_body")]).run(result)
    assert len(result.errors) == 1
    assert "controlled class setup failure" in result.errors[0][1]
    assert result.testsRun == 0
    assert_gi_state(expected)

