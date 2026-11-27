#!/usr/bin/env python3
"""Regression tests for the authoritative D-Bus CLI ServicesResolved observer.

Real-hardware ground truth (log at 01:08:33-41, device 0A:0B:0C:0D:0E:10):

* 12 consecutive raw ``bluetoothctl info`` dumps contained NO
  ``ServicesResolved`` line at all -- ``bluetoothctl info`` simply does
  not print that property.  The text poll was structurally blind, not a
  parser bug.
* The device was already connected when the app started
  (``PROCESS_RETURN delta=0.016 success-marker`` + repeated
  ``already connected`` redispatches), so the ``[CHG] Device ...
  ServicesResolved: yes`` notification could never be echoed again in
  that session -- the property had changed long before.
* The in-use deployment has no D-Bus backend (``D-Bus backend not
  available``), so the python-bindings fast path returned None.

Net effect: an unbounded-by-truth 7.9 s wait, then "proceeding anyway".

The fix pinned here: read ``org.bluez.Device1.ServicesResolved`` over
the system bus with a bounded subprocess against busctl / dbus-send /
gdbus (no Python bindings needed) -- BEFORE each `info` poll and as the
connector's fast path.  True ends the wait immediately; False is a real
"not resolved yet"; None falls back to the bluetoothctl text poll.
"""
import ast
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth import dbus_property
from asha_manager.bluetooth.dbus_property import (
    mac_to_object_path, parse_bool_output, parse_managed_objects_devices,
    read_device_property_bool, reset_cli_cache,
    _path_from_managed_objects,
)
from asha_manager.bluetooth.backend.bluetoothctl import BluetoothctlBackend
from asha_manager.bluetooth.bluetoothctl.pool import BluetoothctlPool

MAC = "0A:0B:0C:0D:0E:10"
PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec("debug", msg, *a)

    def info(self, msg, *a, **k):
        self._rec("info", msg, *a)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a)

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a)

    def find(self, needle):
        return [m for lvl, m in self.records if needle in m]

    def debug_text(self):
        return "\n".join(m for lvl, m in self.records if lvl == "debug")


# ---------------------------------------------------------------------
# 1. MAC -> object path
# ---------------------------------------------------------------------

class TestMacToObjectPath(unittest.TestCase):
    def test_real_device_path(self):
        self.assertEqual(mac_to_object_path(MAC, "hci0"), PATH)

    def test_mac_normalization_is_uppercase_underscores(self):
        self.assertEqual(
            mac_to_object_path("ab:cd:ef:01:02:03", "hci1"),
            "/org/bluez/hci1/dev_AB_CD_EF_01_02_03")

    def test_invalid_mac_raises(self):
        with self.assertRaises(ValueError):
            mac_to_object_path("not-a-mac")
        with self.assertRaises(ValueError):
            mac_to_object_path(None)

    def test_empty_adapter_defaults_to_hci0(self):
        self.assertEqual(mac_to_object_path(MAC, ""), PATH)
        self.assertEqual(mac_to_object_path(MAC, None), PATH)


# ---------------------------------------------------------------------
# 2. Tool output parsers
# ---------------------------------------------------------------------

class TestParseBoolOutput(unittest.TestCase):
    def test_busctl_true_false(self):
        self.assertIs(parse_bool_output("busctl", "b true\n"), True)
        self.assertIs(parse_bool_output("busctl", "b false\n"), False)

    def test_busctl_variant_shapes(self):
        # Explicit Properties.Get call renders the returned variant:
        # `v boolean true` (modern busctl) / `boolean true` (older),
        # and a bare value is the last-resort shape.
        self.assertIs(parse_bool_output("busctl", "v boolean true\n"), True)
        self.assertIs(parse_bool_output("busctl", "boolean false\n"), False)
        self.assertIs(parse_bool_output("busctl", "true\n"), True)
        self.assertIs(parse_bool_output("busctl", "false\n"), False)
        self.assertIsNone(parse_bool_output("busctl", "s \"hello\"\n"))
        self.assertIsNone(parse_bool_output("busctl", "u 7\n"))

    def test_dbus_send_true_false(self):
        out = ("method return time=1700000000.000000 sender=:1.5 "
               "-> destination=:1.99 serial=5 reply_serial=4\n"
               "   boolean true\n")
        self.assertIs(parse_bool_output("dbus-send", out), True)
        self.assertIs(parse_bool_output("dbus-send", "   boolean false\n"), False)

    def test_gdbus_true_false(self):
        self.assertIs(parse_bool_output("gdbus", "(<true>,)\n"), True)
        self.assertIs(parse_bool_output("gdbus", "(<false>,)\n"), False)

    def test_unknown_tool_and_garbage(self):
        self.assertIsNone(parse_bool_output("madeup", "b true"))
        self.assertIsNone(parse_bool_output("busctl", ""))
        self.assertIsNone(parse_bool_output("busctl", None))
        self.assertIsNone(parse_bool_output("busctl", "Object does not exist"))
        self.assertIsNone(parse_bool_output("gdbus", "error: ..."))


# ---------------------------------------------------------------------
# 3. read_device_property_bool: tool chain, errors, adapters, caching
# ---------------------------------------------------------------------

class _Result:
    def __init__(self, stdout="", stderr="", returncode=0):
        self.stdout = stdout
        self.stderr = stderr
        self.returncode = returncode


class TestReadDevicePropertyBool(unittest.TestCase):
    def setUp(self):
        reset_cli_cache()

    def tearDown(self):
        reset_cli_cache()

    @staticmethod
    def _path_of(cmd):
        """The /org/bluez/... object path inside an argv (form-agnostic)."""
        for part in cmd:
            if isinstance(part, str) and part.startswith("/org/bluez/"):
                return part
        return None

    def _patch_tool(self, tool):
        """Make exactly `tool`'s forms available (which() + chain)."""
        import shutil
        orig_which = shutil.which
        shutil.which = lambda name: name == tool
        self.addCleanup(setattr, shutil, "which", orig_which)
        orig_tools = dbus_property._tools_available
        dbus_property._tools_available = [
            (t, tag) for (t, tag, _b) in dbus_property._FORMS if t == tool]
        self.addCleanup(setattr, dbus_property, "_tools_available", orig_tools)
        reset_cli_cache()

    def _patch_which(self, available):
        """Make the given tool names visible to the chain discovery."""
        import shutil
        orig_which = shutil.which
        wanted = set(available)
        shutil.which = lambda name: name in wanted
        self.addCleanup(setattr, shutil, "which", orig_which)
        reset_cli_cache()

    def test_busctl_command_shape_and_true(self):
        self._patch_tool("busctl")
        cmds = []

        def runner(cmd, timeout):
            cmds.append((list(cmd), timeout))
            return _Result(stdout="b true\n", returncode=0)

        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner, adapters=["hci0"])
        self.assertIs(state, True)
        # --system is mandatory: without it busctl follows sd_bus_default
        # and can land on the caller's session bus (the real-hardware
        # 01:36:54 failure shape).
        self.assertEqual(cmds[0][0],
                         ["busctl", "--system", "get-property", "org.bluez",
                          PATH, "org.bluez.Device1", "ServicesResolved"])
        self.assertLessEqual(cmds[0][1], 1.5)
        # Winner cached: ONE subprocess, no fallback attempts.
        self.assertEqual(len(cmds), 1)

    def test_false_is_a_real_answer_not_unavailable(self):
        self._patch_tool("busctl")
        runner = lambda cmd, timeout: _Result(stdout="b false\n")
        self.assertIs(read_device_property_bool(MAC, "ServicesResolved",
                                                runner=runner,
                                                adapters=["hci0"]), False)

    def test_busctl_call_get_form_used_when_get_property_fails(self):
        """Form chain: get-property rc=1 -> the explicit Properties.Get
        call form is tried and its `boolean true` variant parses."""
        self._patch_tool("busctl")
        cmds = []

        def runner(cmd, timeout):
            cmds.append(list(cmd))
            if "get-property" in cmd:
                return _Result(returncode=1, stderr="Method \"Get\" ... doesn't exist")
            return _Result(stdout="boolean true\n", returncode=0)

        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner, adapters=["hci0"])
        self.assertIs(state, True)
        self.assertEqual(len(cmds), 2)
        self.assertIn("call", cmds[1])
        self.assertIn("Get", cmds[1])
        self.assertIn("--system", cmds[1])

    def test_tool_chain_falls_back_to_dbus_send_and_wins(self):
        """Tool chain: every busctl form fails -> dbus-send answers; the
        winner is cached so the NEXT read is a single dbus-send call."""
        self._patch_which(["busctl", "dbus-send", "gdbus"])

        def runner(cmd, timeout):
            if cmd[0] == "dbus-send":
                return _Result(stdout="   boolean true\n", returncode=0)
            return _Result(returncode=1, stderr="nope")

        self.assertIs(read_device_property_bool(
            MAC, "ServicesResolved", runner=runner, adapters=["hci0"]), True)

        calls = []

        def runner2(cmd, timeout):
            calls.append(cmd[0])
            return _Result(stdout="   boolean false\n", returncode=0)

        self.assertIs(read_device_property_bool(
            MAC, "ServicesResolved", runner=runner2, adapters=["hci0"]), False)
        self.assertEqual(calls, ["dbus-send"])

    def test_object_manager_path_self_heal(self):
        """Guessed path rejected by BlueZ -> the REAL device path is
        resolved once via GetManagedObjects (matched by Device1.Address),
        retried, and cached."""
        self._patch_tool("busctl")
        real_path = "/org/bluez/hci9/dev_0A_0B_0C_0D_0E_10"
        gmo = ('array [\n'
               '  dict entry(\n'
               '    object path "%s"\n'
               '          dict entry(\n'
               '            string "org.bluez.Device1"\n'
               '            array [\n'
               '              dict entry(\n'
               '                string "Address"\n'
               '                variant                         string "%s"\n'
               '              )\n'
               '            ]\n' % (real_path, MAC))
        cmds = []

        def runner(cmd, timeout):
            cmds.append(list(cmd))
            joined = " ".join(cmd)
            if "GetManagedObjects" in joined:
                return _Result(stdout=gmo, returncode=0)
            if self._path_of(cmd) == PATH:
                return _Result(returncode=1,
                               stderr='Method "Get" with signature "ss" on '
                                      'interface "org.freedesktop.DBus.Properties" doesn\'t exist')
            if self._path_of(cmd) == real_path:
                return _Result(stdout="b false\n", returncode=0)
            return _Result(returncode=1, stderr="?")

        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner, adapters=["hci0"])
        self.assertIs(state, False)
        self.assertIn(real_path, [self._path_of(c) for c in cmds])

        # The resolved path is cached: next read is ONE call, direct.
        calls2 = []

        def runner2(cmd, timeout):
            calls2.append(self._path_of(cmd))
            return _Result(stdout="b true\n", returncode=0)

        self.assertIs(read_device_property_bool(
            MAC, "ServicesResolved", runner=runner2), True)
        self.assertEqual(calls2, [real_path])

    def test_invalid_adapter_names_are_filtered(self):
        """Kernel sub-instances like hci0:2048 (real-hardware sysfs)
        can never be BlueZ D-Bus adapter paths -- never probed."""
        self._patch_tool("busctl")
        cmds = []

        def runner(cmd, timeout):
            cmds.append(list(cmd))
            return _Result(stdout="b true\n", returncode=0)

        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner,
                                          adapters=["hci0:2048", "hci0"])
        self.assertIs(state, True)
        for cmd in cmds:
            self.assertNotIn("hci0:2048", cmd)

    def test_invalid_mac_early_out(self):
        self._patch_tool("busctl")

        def runner(cmd, timeout):  # must never be reached
            raise AssertionError("runner called for invalid MAC")

        self.assertIsNone(read_device_property_bool(
            "bad-mac", "ServicesResolved", runner=runner, adapters=["hci0"]))

    def test_busctl_missing_falls_back_to_dbus_send(self):
        """Tool chain order: busctl absent -> dbus-send is selected."""
        self._patch_which(["dbus-send"])
        tools = dbus_property._resolve_tools()
        self.assertEqual([t for t, _tag in tools], ["dbus-send"])

    def test_all_tools_missing_returns_none(self):
        self._patch_which([])
        self.assertEqual(dbus_property._resolve_tools(), [])
        self.assertIsNone(read_device_property_bool(MAC, "ServicesResolved"))

    def test_rc_nonzero_is_none_with_reason(self):
        self._patch_tool("busctl")
        logger = _Logger()
        runner = lambda cmd, timeout: _Result(
            stdout="", stderr="Object does not exist\n", returncode=1)
        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner, adapters=["hci0"],
                                          logger=logger)
        self.assertIsNone(state)
        prop_lines = logger.find("[DBUS-PROP]")
        # Both busctl forms on the guessed path + the ObjectManager
        # self-heal query are logged with their exact commands.
        self.assertGreaterEqual(len(prop_lines), 3)
        self.assertTrue(any("rc=1" in ln for ln in prop_lines))
        self.assertTrue(any("does not exist" in ln for ln in prop_lines))
        self.assertTrue(any("GetManagedObjects" in ln for ln in prop_lines))

    def test_rc_zero_unparseable_is_none(self):
        self._patch_tool("busctl")
        runner = lambda cmd, timeout: _Result(stdout="garbage", returncode=0)
        self.assertIsNone(read_device_property_bool(MAC, "ServicesResolved",
                                                    runner=runner,
                                                    adapters=["hci0"]))

    def _self_heal_runner(self, real_path, answer, cmds):
        """GetManagedObjects resolves MAC to `real_path`; every property
        read (guessed PATH and resolved path alike) returns `answer`."""
        gmo = ('array [\n'
               '  dict entry(\n'
               '    object path "%s"\n'
               '          dict entry(\n'
               '            string "org.bluez.Device1"\n'
               '            array [\n'
               '              dict entry(\n'
               '                string "Address"\n'
               '                variant                         string "%s"\n'
               '              )\n'
               '            ]\n' % (real_path, MAC))

        def runner(cmd, timeout):
            cmds.append(list(cmd))
            if "GetManagedObjects" in " ".join(cmd):
                return _Result(stdout=gmo, returncode=0)
            return answer()
        return runner

    def test_nonzero_exit_output_is_never_parsed_on_either_path(self):
        """A parseable answer printed by a FAILED command is not a state,
        neither on the guessed path nor on the self-healed path."""
        self._patch_tool("busctl")
        real_path = "/org/bluez/hci9/dev_0A_0B_0C_0D_0E_10"
        cmds = []
        runner = self._self_heal_runner(
            real_path, lambda: _Result(stdout="b true\n", stderr="boom",
                                       returncode=1), cmds)
        self.assertIsNone(read_device_property_bool(
            MAC, "ServicesResolved", runner=runner, adapters=["hci0"]))
        probed = [self._path_of(c) for c in cmds]
        self.assertIn(PATH, probed)
        self.assertIn(real_path, probed)

    def test_unparseable_reason_names_tool_and_form_on_either_path(self):
        self._patch_tool("busctl")
        real_path = "/org/bluez/hci9/dev_0A_0B_0C_0D_0E_10"
        logger = _Logger()
        runner = self._self_heal_runner(
            real_path, lambda: _Result(stdout="garbage", returncode=0), [])
        self.assertIsNone(read_device_property_bool(
            MAC, "ServicesResolved", runner=runner, adapters=["hci0"],
            logger=logger))
        lines = logger.find("[DBUS-PROP]")
        for adapter, path in (("hci0", PATH), ("hci9", real_path)):
            for tag in ("get-property", "call-get"):
                self.assertTrue(any(
                    "adapter=%s " % adapter in ln and path in ln
                    and "rc=0 " in ln and "raw='garbage'" in ln
                    and "reason='unparseable output from busctl (%s)'" % tag in ln
                    for ln in lines), (adapter, tag, lines))

    def test_timeout_is_none_and_never_raises(self):
        self._patch_tool("busctl")

        def runner(cmd, timeout):
            raise subprocess.TimeoutExpired(cmd, timeout)

        self.assertIsNone(read_device_property_bool(MAC, "ServicesResolved",
                                                    runner=runner,
                                                    adapters=["hci0"]))

    def test_runner_crash_is_none_and_never_raises(self):
        self._patch_tool("busctl")

        def runner(cmd, timeout):
            raise RuntimeError("boom")

        self.assertIsNone(read_device_property_bool(MAC, "ServicesResolved",
                                                    runner=runner,
                                                    adapters=["hci0"]))

    def test_adapter_fallback_and_success(self):
        self._patch_tool("busctl")
        tried = []

        def runner(cmd, timeout):
            path = self._path_of(cmd)
            tried.append(path)
            if path == PATH:
                return _Result(returncode=1, stderr="no such object")
            return _Result(stdout="b true", returncode=0)

        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner,
                                          adapters=["hci0", "hci1"])
        self.assertIs(state, True)
        # Both busctl forms tried on hci0 before hci1 succeeds.
        self.assertEqual(tried, [PATH, PATH,
                                 "/org/bluez/hci1/dev_0A_0B_0C_0D_0E_10"])

    def test_invalid_mac_is_none(self):
        self._patch_tool("busctl")
        self.assertIsNone(read_device_property_bool("bad-mac", "ServicesResolved",
                                                    adapters=["hci0"]))

    def test_adapter_cache_short_circuits(self):
        self._patch_tool("busctl")
        calls = []

        def runner(cmd, timeout):
            calls.append(self._path_of(cmd))
            return _Result(stdout="b true", returncode=0)

        s1 = read_device_property_bool(MAC, "ServicesResolved",
                                       runner=runner, adapters=["hci0"])
        # Second read uses the production cache path (adapters=None):
        # the cached adapter answers and no enumeration is needed.
        s2 = read_device_property_bool(MAC, "ServicesResolved", runner=runner)
        self.assertIs(s1, True)
        self.assertIs(s2, True)
        self.assertEqual(calls, [PATH, PATH])

    def test_dbus_prop_debug_line_has_tool_adapter_raw(self):
        self._patch_tool("busctl")
        logger = _Logger()
        runner = lambda cmd, timeout: _Result(stdout="b true\n")
        read_device_property_bool(MAC, "ServicesResolved",
                                  runner=runner, adapters=["hci0"],
                                  logger=logger)
        lines = logger.find("[DBUS-PROP]")
        self.assertEqual(len(lines), 1)
        self.assertIn("tool=busctl", lines[0])
        self.assertIn("adapter=hci0", lines[0])
        self.assertIn("state=True", lines[0])
        self.assertIn("b true", lines[0])


class TestCachedAdapterSelection(unittest.TestCase):
    """Production candidate selection when an adapter answered before.

    Pins the documented policy in read_device_property_bool: the adapter
    that answered last time is tried alone first; if it fails, the read
    does NOT expand to every known adapter -- also not when the cached
    adapter is absent from /sys/class/bluetooth (stale after renumbering,
    or sysfs unreadable in a container, where the known list is only the
    default adapter).  GetManagedObjects fails in these tests, so only the
    adapter selection decides which device paths are probed.
    """

    OTHER = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"

    def setUp(self):
        reset_cli_cache()
        self.addCleanup(reset_cli_cache)
        import shutil
        orig_which = shutil.which
        shutil.which = lambda name: name == "busctl"
        self.addCleanup(setattr, shutil, "which", orig_which)
        orig_tools = dbus_property._tools_available
        dbus_property._tools_available = [
            (t, tag) for (t, tag, _b) in dbus_property._FORMS if t == "busctl"]
        self.addCleanup(setattr, dbus_property, "_tools_available", orig_tools)
        self.addCleanup(setattr, dbus_property, "_PATHS", dbus_property._PATHS)

    def _sysfs(self, *adapters):
        """Point adapter enumeration at a directory listing `adapters`."""
        from dataclasses import replace
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for name in adapters:
            os.mkdir(os.path.join(tmp.name, name))
        dbus_property._PATHS = replace(dbus_property._PATHS, sysfs_adapter_dir=tmp.name)

    def _sysfs_unreadable(self):
        from dataclasses import replace
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        dbus_property._PATHS = replace(dbus_property._PATHS,
                                       sysfs_adapter_dir=os.path.join(tmp.name, "missing"))

    def _read(self, cached=None, answers=()):
        """One production read; returns (state, device paths probed in order)."""
        if cached is not None:
            dbus_property._adapter_cache[MAC.lower()] = cached
        probed = []

        def runner(cmd, timeout):
            if "GetManagedObjects" in " ".join(cmd):
                return _Result(returncode=1, stderr="ObjectManager unavailable")
            path = next(p for p in cmd if isinstance(p, str) and p.startswith("/org/bluez/"))
            probed.append(path)
            if path in answers:
                return _Result(stdout="b true\n", returncode=0)
            return _Result(returncode=1, stderr="Object does not exist")

        state = read_device_property_bool(MAC, "ServicesResolved", runner=runner)
        return state, list(dict.fromkeys(probed))

    @staticmethod
    def _dev(adapter):
        return mac_to_object_path(MAC, adapter)

    def test_cached_known_adapter_is_tried_alone_first(self):
        self._sysfs("hci0", "hci1")
        state, probed = self._read(cached="hci1", answers={self._dev("hci1")})
        self.assertIs(state, True)
        self.assertEqual(probed, [self._dev("hci1")])

    def test_failing_cached_known_adapter_does_not_expand(self):
        self._sysfs("hci0", "hci1")
        state, probed = self._read(cached="hci1")
        self.assertIsNone(state)
        self.assertEqual(probed, [self._dev("hci1")])

    def test_stale_cached_adapter_is_still_tried_alone(self):
        # hci7 answered earlier but is no longer listed in sysfs.
        self._sysfs("hci0", "hci1")
        state, probed = self._read(cached="hci7", answers={self._dev("hci7")})
        self.assertIs(state, True)
        self.assertEqual(probed, [self._dev("hci7")])

    def test_failing_stale_cached_adapter_does_not_expand_to_known_adapters(self):
        self._sysfs("hci0", "hci1")
        state, probed = self._read(cached="hci7", answers={self._dev("hci0")})
        self.assertIsNone(state)
        self.assertEqual(probed, [self._dev("hci7")])

    def test_sysfs_unreadable_keeps_cached_adapter_instead_of_default(self):
        # Container case: enumeration fails, known list is only hci0.
        self._sysfs_unreadable()
        state, probed = self._read(cached="hci1", answers={self._dev("hci1"), self._dev("hci0")})
        self.assertIs(state, True)
        self.assertEqual(probed, [self._dev("hci1")])

    def test_sysfs_unreadable_without_cache_falls_back_to_default_adapter(self):
        self._sysfs_unreadable()
        state, probed = self._read(answers={self._dev("hci0")})
        self.assertIs(state, True)
        self.assertEqual(probed, [self._dev("hci0")])
        self.assertEqual(dbus_property._adapter_cache[MAC.lower()], "hci0")

    def test_reader_has_no_conditional_with_identical_branches(self):
        """Static check: `x if c else x` is dead code.  The previous
        cached-adapter line was one; a behavioural test cannot see it."""
        with open(dbus_property.__file__, encoding="utf-8") as source:
            tree = ast.parse(source.read())
        dead = [node.lineno for node in ast.walk(tree)
                if isinstance(node, ast.IfExp) and ast.dump(node.body) == ast.dump(node.orelse)]
        self.assertEqual(dead, [])


# ---------------------------------------------------------------------
# 3b. GetManagedObjects parsing: {device path: Device1.Address}
#     Real-hardware data: the hearing aid 0A:0B:0C:0D:0E:10 is exported
#     at /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98 -- the path suffix does
#     NOT equal the address.  An unrelated device (46:F5:...) and the
#     adapter complete the tree.
# ---------------------------------------------------------------------

REAL_OBJECT_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"
UNRELATED_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_D3"
UNRELATED_ADDR = "0A:0B:0C:0D:0E:D3"

GMO_BUSCTL_REAL = (
    "a{oa{sv}} 3\n"
    '"/org/bluez/hci0" 1\n'
    '  "org.bluez.Adapter1" 3\n'
    '    "Address" s "0A:0B:0C:0D:0E:01"\n'
    '    "AddressType" s "public"\n'
    '    "Name" s "host"\n'
    '"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_D3" 1\n'
    '  "org.bluez.Device1" 3\n'
    '    "Address" s "0A:0B:0C:0D:0E:D3"\n'
    '    "AddressType" s "public"\n'
    '    "Connected" b false\n'
    '"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98" 1\n'
    '  "org.bluez.Device1" 4\n'
    '    "Address" s "0A:0B:0C:0D:0E:10"\n'
    '    "AddressType" s "public"\n'
    '    "Connected" b true\n'
    '    "ServicesResolved" b true\n'
    '    "UUIDs" array [\n'
    '      "0000fdf0-0000-1000-8000-00805f9b34fb"\n'
    '    ]\n'
)

GMO_DBUS_SEND_REAL = (
    "method return time=1700000000.000000 sender=:1.3 -> destination=:1.99\n"
    "   array [\n"
    "      dict entry(\n"
    '         object path "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_D3"\n'
    "         array [\n"
    "            dict entry(\n"
    '               string "org.bluez.Device1"\n'
    "               array [\n"
    "                  dict entry(\n"
    '                     string "Address"\n'
    '                     variant                         string "0A:0B:0C:0D:0E:D3"\n'
    "                  )\n"
    "               ]\n"
    "            )\n"
    "         ]\n"
    "      )\n"
    "      dict entry(\n"
    '         object path "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"\n'
    "         array [\n"
    "            dict entry(\n"
    '               string "org.bluez.Device1"\n'
    "               array [\n"
    "                  dict entry(\n"
    '                     string "Address"\n'
    '                     variant                         string "0A:0B:0C:0D:0E:10"\n'
    "                  )\n"
    "               ]\n"
    "            )\n"
    "         ]\n"
    "      )\n"
    "   ]\n"
)

GMO_GDBUS_REAL = (
    "({'/org/bluez/hci0': {'org.bluez.Adapter1': "
    "{'Address': <'0A:0B:0C:0D:0E:01'>}}, "
    "'/org/bluez/hci0/dev_0A_0B_0C_0D_0E_D3': {'org.bluez.Device1': "
    "{'Address': <'0A:0B:0C:0D:0E:D3'>}}, "
    "'/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98': {'org.bluez.Device1': "
    "{'Address': <'0A:0B:0C:0D:0E:10'>}}},)"
)


class TestParseManagedObjectsDevices(unittest.TestCase):
    EXPECTED = {
        UNRELATED_PATH: UNRELATED_ADDR,
        REAL_OBJECT_PATH: MAC,
    }

    def test_busctl_shape(self):
        self.assertEqual(
            parse_managed_objects_devices(GMO_BUSCTL_REAL), self.EXPECTED)

    def test_dbus_send_shape(self):
        self.assertEqual(
            parse_managed_objects_devices(GMO_DBUS_SEND_REAL), self.EXPECTED)

    def test_gdbus_shape(self):
        self.assertEqual(
            parse_managed_objects_devices(GMO_GDBUS_REAL), self.EXPECTED)

    def test_adapter_and_gatt_hierarchy_paths_never_listed(self):
        """Adapter objects (3 segments) and the GATT hierarchy under the
        device (service0036...) must not appear as devices -- property
        values that are object paths (Device1.Services) cannot pollute
        the identity match."""
        text = (
            '"/org/bluez/hci0" 1\n'
            '  "org.bluez.Adapter1" 1\n'
            '    "Address" s "0A:0B:0C:0D:0E:01"\n'
            '"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98" 1\n'
            '  "org.bluez.Device1" 2\n'
            '    "Address" s "0A:0B:0C:0D:0E:10"\n'
            '    "Services" array [\n'
            '      object path "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98/service0036"\n'
            "    ]\n"
        )
        self.assertEqual(parse_managed_objects_devices(text),
                         {REAL_OBJECT_PATH: MAC})

    def test_device_without_address_is_skipped(self):
        """A Device1 without a readable Address can never be matched by
        identity -- and must never be matched by its path suffix."""
        text = (
            '"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98" 1\n'
            '  "org.bluez.Device1" 1\n'
            '    "Connected" b true\n'
        )
        self.assertEqual(parse_managed_objects_devices(text), {})
        self.assertIsNone(_path_from_managed_objects(MAC, text))

    def test_empty_garbage_and_non_string(self):
        self.assertEqual(parse_managed_objects_devices(""), {})
        self.assertEqual(parse_managed_objects_devices(None), {})
        self.assertEqual(parse_managed_objects_devices("total garbage"), {})


# ---------------------------------------------------------------------
# 3c. Device-path resolution by Device1.Address -- the real-hardware
#     regression (resolve 0A:0B:0C:0D:0E:10 -> dev_0A_0B_0C_0D_0E_98,
#     never dev_0A_0B_0C_0D_0E_10, without special-casing either)
# ---------------------------------------------------------------------

class TestDevicePathResolutionByAddress(unittest.TestCase):
    def setUp(self):
        reset_cli_cache()

    def tearDown(self):
        reset_cli_cache()

    @staticmethod
    def _path_of(cmd):
        for part in cmd:
            if isinstance(part, str) and part.startswith("/org/bluez/"):
                return part
        return None

    def _patch_tool(self, tool):
        import shutil
        orig_which = shutil.which
        shutil.which = lambda name: name == tool
        self.addCleanup(setattr, shutil, "which", orig_which)
        orig_tools = dbus_property._tools_available
        dbus_property._tools_available = [
            (t, tag) for (t, tag, _b) in dbus_property._FORMS if t == tool]
        self.addCleanup(setattr, dbus_property, "_tools_available", orig_tools)
        reset_cli_cache()

    def _runner(self, gmo, answers, probed):
        """busctl runner: GetManagedObjects -> gmo, object reads ->
        answers {path: stdout}, anything else rc=1 (object missing).
        Every probe is recorded."""
        def runner(cmd, timeout):
            joined = " ".join(cmd)
            path = self._path_of(cmd)
            if "GetManagedObjects" in joined:
                probed.append("GetManagedObjects")
                return _Result(stdout=gmo, returncode=0)
            probed.append(path)
            if path in answers:
                return _Result(stdout=answers[path], returncode=0)
            return _Result(returncode=1, stderr="Object does not exist")
        return runner

    def test_real_failure_resolves_object_path_that_differs_from_address(self):
        """THE regression: resolving 0A:0B:0C:0D:0E:10 must return
        /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98 (matched by Device1.Address
        over GetManagedObjects) and must NOT probe
        /org/bluez/hci0/dev_0A_0B_0C_0D_0E_10 as the primary path."""
        self._patch_tool("busctl")
        probed = []
        runner = self._runner(
            GMO_BUSCTL_REAL, {REAL_OBJECT_PATH: "b true\n"}, probed)
        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner)
        self.assertIs(state, True)
        self.assertIn("GetManagedObjects", probed)
        self.assertIn(REAL_OBJECT_PATH, probed)
        self.assertNotIn(
            PATH, probed,
            "the guessed dev_0A_0B_0C_0D_0E_10 path must not be the "
            "primary path when the ObjectManager resolves the device")
        self.assertNotIn(UNRELATED_PATH, probed)
        # The authoritative path is cached for subsequent reads.
        self.assertEqual(dbus_property._path_cache[MAC.lower()][0],
                         REAL_OBJECT_PATH)

    def test_multiple_devices_selects_only_the_address_match(self):
        """Adapter + unrelated 46:F5:... device + target: looking up
        0A:0B:0C:0D:0E:10 selects dev_0A_0B_0C_0D_0E_98 and never the
        unrelated device."""
        self._patch_tool("busctl")
        probed = []
        runner = self._runner(
            GMO_BUSCTL_REAL, {REAL_OBJECT_PATH: "b true\n"}, probed)
        self.assertIs(
            read_device_property_bool(MAC, "ServicesResolved",
                                      runner=runner), True)
        self.assertNotIn(UNRELATED_PATH, probed,
                         "the unrelated device must never be probed")

    def test_normal_path_still_resolves_without_special_casing(self):
        """The classic shape (path suffix == address) keeps working
        through the SAME Device1.Address matcher -- no suffix-specific
        code path anywhere."""
        self._patch_tool("busctl")
        probed = []
        gmo = GMO_BUSCTL_REAL.replace(
            '"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98" 1',
            '"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10" 1')
        runner = self._runner(gmo, {PATH: "b true\n"}, probed)
        state = read_device_property_bool(MAC, "ServicesResolved",
                                          runner=runner)
        self.assertIs(state, True)
        self.assertIn(PATH, probed)
        self.assertNotIn(REAL_OBJECT_PATH, probed)

    def test_unknown_address_returns_none(self):
        """An address absent from GetManagedObjects yields None (the
        project's 'unobservable' contract), never an object path, and
        never a match against an unrelated device."""
        self._patch_tool("busctl")
        probed = []
        runner = self._runner(GMO_BUSCTL_REAL, {}, probed)
        state = read_device_property_bool("AA:BB:CC:DD:EE:FF",
                                          "ServicesResolved", runner=runner)
        self.assertIsNone(state)
        self.assertNotIn(REAL_OBJECT_PATH, probed)
        self.assertNotIn(UNRELATED_PATH, probed)

    def test_lowercase_address_in_dump_matches(self):
        """0A:0B:0C:0D:0E:10 == 0A:0B:0C:0D:0E:10 (case-insensitive
        identity comparison; no other normalization added)."""
        self._patch_tool("busctl")
        probed = []
        gmo = GMO_BUSCTL_REAL.replace(
            '"Address" s "0A:0B:0C:0D:0E:10"',
            '"Address" s "0A:0B:0C:0D:0E:10"')
        runner = self._runner(gmo, {REAL_OBJECT_PATH: "b true\n"}, probed)
        self.assertIs(
            read_device_property_bool(MAC, "ServicesResolved",
                                      runner=runner), True)

    def test_stale_resolved_path_is_re_resolved_fresh(self):
        """After a re-pair the cached object path dies; the next read
        must query GetManagedObjects again and follow the device to its
        new path (one authoritative path per active device)."""
        self._patch_tool("busctl")
        probed1 = []
        runner1 = self._runner(
            GMO_BUSCTL_REAL, {REAL_OBJECT_PATH: "b true\n"}, probed1)
        self.assertIs(
            read_device_property_bool(MAC, "ServicesResolved",
                                      runner=runner1), True)

        new_path = "/org/bluez/hci0/dev_77_77_77_77_77_77"
        gmo2 = GMO_BUSCTL_REAL.replace(REAL_OBJECT_PATH, new_path)
        probed2 = []

        def runner2(cmd, timeout):
            joined = " ".join(cmd)
            path = self._path_of(cmd)
            if "GetManagedObjects" in joined:
                probed2.append("GetManagedObjects")
                return _Result(stdout=gmo2, returncode=0)
            probed2.append(path)
            if path == new_path:
                return _Result(stdout="b false\n", returncode=0)
            return _Result(returncode=1, stderr="Object does not exist")

        # The stale path is tried first (last-known-good), fails, and a
        # FRESH GetManagedObjects moves the device to its new path.
        self.assertIs(
            read_device_property_bool(MAC, "ServicesResolved",
                                      runner=runner2), False)
        self.assertIn(REAL_OBJECT_PATH, probed2)
        self.assertIn("GetManagedObjects", probed2)
        self.assertIn(new_path, probed2)
        self.assertEqual(dbus_property._path_cache[MAC.lower()][0], new_path)

    def test_dbus_path_logging_distinguishes_address_and_object_path(self):
        """Debug output must name the target ADDRESS and the resolved
        OBJECT PATH as two distinct things."""
        self._patch_tool("busctl")
        logger = _Logger()
        runner = self._runner(
            GMO_BUSCTL_REAL, {REAL_OBJECT_PATH: "b true\n"}, [])
        read_device_property_bool(MAC, "ServicesResolved",
                                  runner=runner, logger=logger)
        text = logger.debug_text()
        self.assertIn("[DBUS-PATH]", text)
        self.assertIn("target address=%s" % MAC, text)
        self.assertIn("resolved object path=%s" % REAL_OBJECT_PATH, text)

    def test_address_match_accepts_path_suffix_of_a_different_device(self):
        """Device1.Address 60:C0:... at path dev_0A_0B_0C_0D_0E_29."""
        path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_29"
        gmo = (
            'a{oa{sv}} 1\\n'
            '"%s" 1\\n'
            '  "org.bluez.Device1" 1\\n'
            '    "Address" s "%s"\\n' % (path, MAC)
        )
        self.assertEqual(_path_from_managed_objects(MAC, gmo), path)

    def test_suffix_without_address_match_is_rejected(self):
        path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41"
        gmo = (
            'a{oa{sv}} 1\\n'
            '"%s" 1\\n'
            '  "org.bluez.Device1" 1\\n'
            '    "Address" s "0A:0B:0C:0D:0E:41"\\n' % path
        )
        self.assertIsNone(_path_from_managed_objects(MAC, gmo))

    def test_no_match_logging_lists_seen_devices(self):
        self._patch_tool("busctl")
        logger = _Logger()
        runner = self._runner(GMO_BUSCTL_REAL, {}, [])
        read_device_property_bool("AA:BB:CC:DD:EE:FF", "ServicesResolved",
                                  runner=runner, logger=logger)
        text = logger.debug_text()
        self.assertIn("no Device1.Address match", text)
        self.assertIn(UNRELATED_PATH, text)


# ---------------------------------------------------------------------
# 4. Pool integration: wait_services_resolved consults the CLI property
# ---------------------------------------------------------------------

class _FakeProc:
    def __init__(self, responses=(), drained=(), default=""):
        self._responses = list(responses)
        self._drained = list(drained)
        self._default = default
        self.calls = []
        self.closed = False

    def send_quiet(self, cmd, settle, cap, drain_sink=None):
        self.calls.append(cmd)
        if drain_sink is not None and self._drained:
            drain_sink.append(self._drained.pop(0))
        if self._responses:
            return self._responses.pop(0)
        return self._default

    def close(self):
        self.closed = True


def _make_pool(fake, gatt_timeout=5.0):
    import collections
    pool = BluetoothctlPool.__new__(BluetoothctlPool)
    pool._lock = threading.Lock()
    pool._pool = collections.deque([fake])
    pool._max = 3
    pool._closing = False
    pool._bt_cmd = ["bluetoothctl"]
    pool.config = None
    pool.logger = _Logger()
    pool._stop_event = None
    pool._gatt_timeout = gatt_timeout
    pool._HK_SETTLE = 0.0
    # Mirrors production __init__: CLI observer attached by default.
    pool.dbus_property_reader = read_device_property_bool
    return pool


REAL_INFO_RESOLVED = (
    "Device 0A:0B:0C:0D:0E:10 (public)\n"
    "\tName: My Hearing Device\n"
    "\tConnected: yes\n"
    "\tServicesResolved: yes\n"
)
REAL_INFO_UNRESOLVED = (
    "Device 0A:0B:0C:0D:0E:10 (public)\n"
    "\tName: My Hearing Device\n"
    "\tConnected: yes\n"
    "\tServicesResolved: no\n"
)


class TestPoolWaitWithDBusCliObserver(unittest.TestCase):
    def test_true_ends_wait_with_zero_info_polls(self):
        """THE real-hardware scenario: already-connected restart, D-Bus
        property already true.  The wait must return immediately with
        NO `info` poll at all (previously 12 polls x ~0.48 s + 7.9 s
        blind expiry)."""
        fake = _FakeProc()
        pool = _make_pool(fake)
        pool.dbus_property_reader = lambda mac, prop, **kw: True
        t0 = time.monotonic()
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertLess(time.monotonic() - t0, 1.0)
        self.assertEqual(fake.calls, [], "no bluetoothctl poll may run")
        self.assertFalse(fake.closed,
                         "untouched pooled process must be reused, not closed")
        self.assertIn("source=dbus-cli", pool.logger.debug_text())
        self.assertNotIn("[SERVICES-POLL]", pool.logger.debug_text())

    def test_false_then_resolved_dump_uses_poll(self):
        """Cold-connect: property False at first (genuine 'not yet'),
        then the info dump reports yes -> wait ends via the poll."""
        fake = _FakeProc(responses=[REAL_INFO_UNRESOLVED, REAL_INFO_RESOLVED])
        pool = _make_pool(fake)
        states = iter([False, False])
        pool.dbus_property_reader = lambda mac, prop, **kw: next(states)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertEqual(fake.calls, ["info %s" % MAC] * 2)
        self.assertIn("ServicesResolved false for %s per D-Bus" % MAC,
                      pool.logger.debug_text())

    def test_none_falls_back_to_text_poll(self):
        """No CLI tooling -> legacy behavior exactly (bounded wait on
        the info dump, [SERVICES-POLL] lines present)."""
        fake = _FakeProc(responses=[REAL_INFO_RESOLVED])
        pool = _make_pool(fake)
        pool.dbus_property_reader = lambda mac, prop, **kw: None
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertEqual(fake.calls, ["info %s" % MAC])
        self.assertIn("[SERVICES-POLL]", pool.logger.debug_text())
        self.assertIn("D-Bus CLI property observer unavailable",
                      pool.logger.debug_text())

    def test_reader_none_attr_disables_observer(self):
        """Pools built without the attribute (older fakes/tests) must
        keep working unchanged."""
        fake = _FakeProc(responses=[REAL_INFO_RESOLVED])
        pool = _make_pool(fake)
        del pool.dbus_property_reader
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertEqual(fake.calls, ["info %s" % MAC])

    def test_unresolved_wait_stays_bounded_with_cli_false(self):
        """CLI keeps answering False and every dump stays unresolved:
        the wait stays bounded by the timeout cap and the warning keeps
        the explicit 'proceeding anyway' semantics."""
        fake = _FakeProc(default=REAL_INFO_UNRESOLVED)
        pool = _make_pool(fake, gatt_timeout=0.5)
        pool.dbus_property_reader = lambda mac, prop, **kw: False
        t0 = time.monotonic()
        self.assertFalse(pool.wait_services_resolved(MAC, timeout=0.5))
        self.assertLess(time.monotonic() - t0, 3.0)
        warns = pool.logger.find("not observed")
        self.assertEqual(len(warns), 1)
        # The dump DOES contain "ServicesResolved: no", so the warning
        # must show present=True value=False (distinct from the real
        # machine's property-absent case, present=False value=None).
        self.assertIn("present=True value=False", warns[0])


# ---------------------------------------------------------------------
# 5. Backend: BluetoothctlBackend.services_resolved delegates
# ---------------------------------------------------------------------

class TestBackendServicesResolved(unittest.TestCase):
    def _backend(self, logger):
        backend = BluetoothctlBackend.__new__(BluetoothctlBackend)
        backend.logger = logger
        return backend

    def test_delegates_to_cli_reader(self):
        """The backend method must forward to the module-level CLI
        reader and pass its logger through (True/False/None)."""
        import asha_manager.bluetooth.backend.bluetoothctl as mod
        logger = _Logger()
        for expected in (True, False, None):
            orig = mod.read_device_property_bool
            captured = {}

            def stub(mac, prop, **kw):
                captured.update(mac=mac, prop=prop, logger=kw.get("logger"))
                return expected

            mod.read_device_property_bool = stub
            try:
                backend = self._backend(logger)
                self.assertIs(backend.services_resolved(MAC), expected)
            finally:
                mod.read_device_property_bool = orig
            self.assertEqual(captured["mac"], MAC)
            self.assertEqual(captured["prop"], "ServicesResolved")
            self.assertIs(captured["logger"], logger)

    def test_real_backend_has_services_resolved_for_connector_probe(self):
        """The connector's phase-1 probe is hasattr-based; the real
        bluetoothctl backend must now expose the authoritative reader
        so bluetoothctl-only deployments get the fast path too."""
        self.assertTrue(hasattr(BluetoothctlBackend, "services_resolved"))


# ---------------------------------------------------------------------
# 6. Connector tail: phase-1 fast path works with a CLI-capable backend
# ---------------------------------------------------------------------

import re as _re


class _CliCapableBackend:
    """Backend answering services_resolved() like the real
    BluetoothctlBackend now does (system-bus CLI reader)."""

    def __init__(self, state=True):
        self._state = state
        self.calls = []
        self.pool = None

    def services_resolved(self, mac):
        self.calls.append(mac)
        return self._state

    def remove(self, mac):
        pass

    def disconnect(self, mac):
        pass


class _PoolStub:
    def __init__(self):
        self.wait_calls = []

    def wait_services_resolved(self, mac, timeout=None):
        self.wait_calls.append(mac)
        return False


def _connector_settings(**over):
    from asha_manager.config.settings import BluetoothConnectorSettings
    base = dict(
        allow_mac_replacement=False,
        max_concurrent_connect_attempts=4,
        connect_max_retries=2,
        retry_delay=0.01,
        connect_attempt_timeout=2.0,
        use_dbus=False,
        enable_async_loop=False,
        bt_cmd=["bluetoothctl"],
        remove_on_timeout=False,
        pair_trust_all=False,
        disable_discoverable_mode="none",
        pre_connect_delay=0.0,
        reconnect_secondary_enabled=False,
        gatt_volume_sec_id="0000",
        bt_connect_marker="Connection successful",
        bt_already_connected_marker="already connected",
        bt_verify_cmd="info",
        bt_connected_marker="Connected: yes",
        semaphore_timeout=2.0,
        async_timeout_buffer=0.5,
    )
    base.update(over)
    return BluetoothConnectorSettings(**base)


class _FakeDeviceManager:
    def __init__(self):
        self.connected = set()

    def is_connected(self, mac):
        return mac in self.connected

    def mark_connected(self, mac):
        self.connected.add(mac)

    def mark_disconnected(self, mac):
        self.connected.discard(mac)

    def find_device_by_name(self, name):
        return None

    def get_vol(self, mac, default):
        return default


def _make_connector(backend, pool=None, logger=None):
    """Minimal connector wiring for _run_post_connect_tail tests
    (same shape as test_services_resolved.py's harness)."""
    from asha_manager.bluetooth.connector import BluetoothConnector
    logger = logger or _Logger()
    runtime = SimpleNamespace(
        asha_started=False, asha_handle=None, asha_lock=threading.RLock(),
        request_restart=lambda: None)
    context = SimpleNamespace(
        runtime=runtime,
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
        re_mac=_re.compile(r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"),
        volume_value="0xff", volume_sec_value="0xff", loudness=False,
        reconnect=False, primary_devices=["My Hearing Device"],
        secondary_devices=[], blacklist=[],
    )
    asha_proc = SimpleNamespace(start=lambda: (12345, None, -1, False))
    conn = BluetoothConnector(
        context,
        backend=backend,
        device_manager=_FakeDeviceManager(),
        connection_delay=SimpleNamespace(is_active=lambda: False,
                                         start=lambda dtype, dm: None),
        asha_process=asha_proc,
        packet_loss=SimpleNamespace(should_reset_on_reconnect=lambda: False),
        reconnect_manager=SimpleNamespace(),
        settings=_connector_settings(),
        logger=logger,
        async_manager=None,
        post_connect_executor=None,
    )
    if pool is not None:
        backend.pool = pool
    return conn, logger


class TestConnectorFastPathWithCliBackend(unittest.TestCase):
    def test_cli_true_skips_pool_poll_entirely(self):
        """bluetoothctl-backend deployment + D-Bus CLI says True
        (already-connected restart): the pool poll never runs."""
        pool = _PoolStub()
        backend = _CliCapableBackend(state=True)
        conn, logger = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, "My Hearing Device", "primary")

        self.assertEqual(len(backend.calls), 1)
        self.assertEqual(pool.wait_calls, [],
                         "a True CLI answer must skip the bluetoothctl poll")
        self.assertTrue(logger.find("skipping bluetoothctl poll"))

    def test_cli_none_falls_back_to_pool_poll(self):
        pool = _PoolStub()
        backend = _CliCapableBackend(state=None)
        conn, _ = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, "My Hearing Device", "primary")

        self.assertEqual(pool.wait_calls, [MAC])

    def test_cli_false_falls_back_to_pool_poll(self):
        pool = _PoolStub()
        backend = _CliCapableBackend(state=False)
        conn, _ = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, "My Hearing Device", "primary")

        self.assertEqual(pool.wait_calls, [MAC])


if __name__ == "__main__":
    unittest.main()

