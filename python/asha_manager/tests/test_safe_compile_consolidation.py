"""Characterization + consolidation tests for `_safe_compile` (B5).

Pre-refactor, `_safe_compile` existed twice in production with drifted
behavior:

- ``asha_manager/bluetooth/manager.py``     logged at ERROR, exited with the
  literal ``sys.exit(4)``.
- ``asha_manager/process/stream_parser.py`` logged at WARNING, exited with
  ``DEFAULTS["APP"]["EXIT_CODE_CONFIG_ERROR"]``.

Phase 1 of B5 pinned both variants' observable behavior against the unmodified
code (21/21 green, including the ERROR-level and stdlib-"ASHA"-fallback pins
for the manager variant).

Phase 2 consolidated the two definitions into the stream_parser variant as the
canonical one.  That determination was explicit, not silent: both variants
describe the same event with the same message text and the same consequence
(fallback to the configured default; service continues), both arrived already
divergent in the initial import commit with no later deliberate adjustment,
no test pinned either level, and the manager variant's two unique behaviors
were the exact deviations the audit flagged -- a duplicated literal exit code
and a fallback to a stdlib ``logging.getLogger("ASHA")`` that is an orphan
(the application logger is the custom ``LazyLogger("ASHA")`` instance passed
as ``context.logger``; the branch was unreachable in production because all
four manager call sites pass ``logger=self.logger``).

The consolidated contract pinned here:

- one production definition (in ``process.stream_parser``), imported by
  ``bluetooth.manager``;
- exit code always sourced from ``DEFAULTS["APP"]["EXIT_CODE_CONFIG_ERROR"]``
  (asserted dynamically, so any module reverting to a literal diverges as
  soon as the configured value changes);
- WARNING-level fallback logging with the shared message text; silent when
  no logger is supplied.
"""

import contextlib
import io
import re
import unittest
from pathlib import Path
from types import SimpleNamespace

import asha_manager.bluetooth.manager as manager_mod
import asha_manager.process.stream_parser as parser_mod
from asha_manager.config.defaults import DEFAULTS
from settings_source import settings_package_source


INVALID = "("  # invalid regex body: re.error: missing ), unterminated subpattern
FALLBACK_MSG_FRAGMENT = "Falling back to default"


class _FakeLogger:
    """Minimal logger double recording (level, rendered message) tuples."""

    def __init__(self):
        self.records = []

    def debug(self, msg, *args):
        self.records.append(("DEBUG", msg % args if args else msg))

    def info(self, msg, *args):
        self.records.append(("INFO", msg % args if args else msg))

    def warning(self, msg, *args):
        self.records.append(("WARNING", msg % args if args else msg))

    def error(self, msg, *args):
        self.records.append(("ERROR", msg % args if args else msg))

    def levels(self):
        return [lvl for lvl, _ in self.records]

    def messages(self):
        return [m for _, m in self.records]


class _SafeCompileContractMixin:
    """Behavior both variants must share before AND after the consolidation.

    Subclasses set ``safe_compile`` to the module-level helper under test and
    ``helper_name`` to the name reported in log/exit messages.
    """

    def test_valid_pattern_is_compiled_as_is(self):
        compiled = self.safe_compile(r"abc\d+", r"default\d+", self.helper_name, logger=_FakeLogger())
        self.assertIsInstance(compiled, re.Pattern)
        self.assertEqual(compiled.pattern, r"abc\d+")
        self.assertIsNotNone(compiled.match("abc123"))
        self.assertIsNone(compiled.match("abcxyz"))

    def test_empty_pattern_compiles_the_default_without_logging(self):
        logger = _FakeLogger()
        compiled = self.safe_compile("", r"default\d+", self.helper_name, logger=logger)
        self.assertIsInstance(compiled, re.Pattern)
        self.assertEqual(compiled.pattern, r"default\d+")
        self.assertEqual(logger.records, [])
        # None (unset) behaves like the empty string: default, silent.
        compiled_none = self.safe_compile(None, r"default\d+", self.helper_name, logger=logger)
        self.assertEqual(compiled_none.pattern, r"default\d+")
        self.assertEqual(logger.records, [])

    def test_invalid_pattern_returns_compiled_default(self):
        compiled = self.safe_compile(INVALID, r"default\d+", self.helper_name, logger=_FakeLogger())
        self.assertIsInstance(compiled, re.Pattern)
        self.assertEqual(compiled.pattern, r"default\d+")

    def test_invalid_pattern_logs_the_fallback_message(self):
        logger = _FakeLogger()
        self.safe_compile(INVALID, r"default\d+", self.helper_name, logger=logger)
        self.assertEqual(len(logger.records), 1)
        message = logger.messages()[0]
        self.assertIn("Invalid regex for %s" % self.helper_name, message)
        self.assertIn(FALLBACK_MSG_FRAGMENT, message)

    def test_cli_invalid_pattern_prints_fatal_and_exits_with_config_error_code(self):
        logger = _FakeLogger()
        stderr = io.StringIO()
        with self.assertRaises(SystemExit) as cm, contextlib.redirect_stderr(stderr):
            self.safe_compile(INVALID, r"default\d+", self.helper_name, logger=logger, from_cli=True)
        # The configured single-source exit code, not a duplicated literal.
        self.assertEqual(cm.exception.code, DEFAULTS["APP"]["EXIT_CODE_CONFIG_ERROR"])
        self.assertIn("FATAL: Invalid regex for %s" % self.helper_name, stderr.getvalue())
        self.assertEqual(logger.records, [])

    def test_cli_exit_code_is_owned_by_config_error_exit_code(self):
        # One owner for "config error exit status from whatever tier is
        # resolvable" (no resolver is in scope here, so its registry tier).
        # The helper is owned by config/regex_safety.py (architecture
        # remediation), so the config-owned exit-code policy is patched there.
        from unittest import mock
        from asha_manager.config import regex_safety
        with mock.patch.object(regex_safety, "config_error_exit_code", return_value=77) as owner, \
                self.assertRaises(SystemExit) as cm, contextlib.redirect_stderr(io.StringIO()):
            self.safe_compile(INVALID, r"default\d+", self.helper_name, logger=_FakeLogger(), from_cli=True)
        self.assertEqual(cm.exception.code, 77)
        owner.assert_called_once_with()

    def test_cli_valid_pattern_does_not_exit(self):
        logger = _FakeLogger()
        compiled = self.safe_compile(r"abc\d+", r"default\d+", self.helper_name, logger=logger, from_cli=True)
        self.assertEqual(compiled.pattern, r"abc\d+")
        self.assertEqual(logger.records, [])

    def test_cli_empty_pattern_compiles_default_without_exiting(self):
        logger = _FakeLogger()
        compiled = self.safe_compile("", r"default\d+", self.helper_name, logger=logger, from_cli=True)
        self.assertEqual(compiled.pattern, r"default\d+")
        self.assertEqual(logger.records, [])


class TestManagerSafeCompileCharacterization(_SafeCompileContractMixin, unittest.TestCase):
    """Pins the contract as consumed by bluetooth/manager.py's four call
    sites.  Since B5 Phase 2 these call sites go through the single canonical
    implementation imported from ``process.stream_parser``; the pre-B5
    manager-local variant (ERROR level, literal exit 4, stdlib-"ASHA" no-logger
    fallback) was removed together with its divergence pins -- see the module
    docstring for the explicit determination."""

    def setUp(self):
        self.safe_compile = manager_mod._safe_compile
        self.helper_name = "NEW_PATTERN"

    def test_invalid_pattern_logs_at_canonical_warning_level(self):
        # Pre-B5 the manager-local variant logged at ERROR; the consolidation
        # explicitly unified both call sites on the canonical WARNING level
        # (same message text, same logger object, same fallback-compiled return).
        logger = _FakeLogger()
        self.safe_compile(INVALID, r"default\d+", self.helper_name, logger=logger)
        self.assertEqual(logger.levels(), ["WARNING"])


class TestParserSafeCompileCharacterization(_SafeCompileContractMixin, unittest.TestCase):
    """Pins the contract as consumed by process/stream_parser.py's four call
    sites.  The stream_parser variant is the canonical implementation that B5
    kept (WARNING level, configured exit code, silent without a logger); its
    pins carry over to the manager call sites through the shared body."""

    def setUp(self):
        self.safe_compile = parser_mod._safe_compile
        self.helper_name = "RING_PATTERN"

    def test_invalid_pattern_without_logger_is_silent(self):
        compiled = self.safe_compile(INVALID, r"default\d+", self.helper_name, logger=None)
        self.assertEqual(compiled.pattern, r"default\d+")  # fallback still happens


class TestParserCallerCharacterization(unittest.TestCase):
    """Caller-level pins: AshaStreamParser consumes _safe_compile at
    construction for its four configured regexes."""

    def _parser(self, re_ring_pattern, logger):
        return parser_mod.AshaStreamParser(
            re_ring_pattern=re_ring_pattern,
            re_remove_pattern=DEFAULTS["REGEX"]["REMOVE_PATTERN"],
            re_crit_pattern=DEFAULTS["REGEX"]["CRIT_PATTERN"],
            re_ready_pattern=DEFAULTS["REGEX"]["READY_PATTERN"],
            logger=logger,
        )

    def test_invalid_configured_ring_regex_falls_back_to_default_and_warns(self):
        logger = _FakeLogger()
        parser = self._parser(INVALID, logger)
        self.assertEqual(parser._re_ring.pattern, DEFAULTS["REGEX"]["RING_PATTERN"])
        self.assertEqual(logger.levels(), ["WARNING"])
        self.assertIn("RING_PATTERN", logger.messages()[0])
        # The fallback regex is functional, not just textually present.
        line = ("Ring Occupancy: 1 High: 2 Ring Dropped: 3 Total: 4 "
                "Adapter Dropped: 5 Total: 6 Silence: 7 Total: 8")
        events = parser.feed(line.encode() + b"\n")
        self.assertEqual(events, [{"type": "stats",
                                   "data": {"occ": 1, "high": 2, "ring_drop": 3, "ring_tot": 4,
                                            "adapt_drop": 5, "adapt_tot": 6, "silence": 7,
                                            "silence_tot": 8}}])

    def test_valid_configured_regex_is_used_verbatim(self):
        custom = r"Ring Occupancy:\s*(\d+)"
        parser = self._parser(custom, _FakeLogger())
        self.assertEqual(parser._re_ring.pattern, custom)
        self.assertEqual(parser._re_remove.pattern, DEFAULTS["REGEX"]["REMOVE_PATTERN"])
        self.assertEqual(parser._re_crit.pattern, DEFAULTS["REGEX"]["CRIT_PATTERN"])
        self.assertEqual(parser._re_ready.pattern, DEFAULTS["REGEX"]["READY_PATTERN"])

    def test_from_settings_invalid_regex_falls_back_to_default(self):
        settings = SimpleNamespace(
            parser_line_delim="\n",
            parser_decode_errors="ignore",
            parser_remove_marker="Removing bluetooth device",
            parser_ring_marker="Ring Occupancy:",
            parser_ready_marker="Properties read callback",
            parser_state_marker="on_change_state",
            parser_paused_marker="PAUSED",
            parser_streaming_marker="STREAMING",
            re_ring_pattern=INVALID,
            re_remove_pattern=DEFAULTS["REGEX"]["REMOVE_PATTERN"],
            re_crit_pattern=DEFAULTS["REGEX"]["CRIT_PATTERN"],
            re_ready_pattern=DEFAULTS["REGEX"]["READY_PATTERN"],
            parser_max_buf_size=65536,
        )
        logger = _FakeLogger()
        parser = parser_mod.AshaStreamParser.from_settings(settings, logger=logger)
        self.assertEqual(parser._re_ring.pattern, DEFAULTS["REGEX"]["RING_PATTERN"])
        self.assertEqual(logger.levels(), ["WARNING"])
        self.assertIn("RING_PATTERN", logger.messages()[0])


class TestConsolidationWiring(unittest.TestCase):
    """B5 Phase 2 regression pins: exactly one production definition, all
    production consumers on it, and the exit code sourced from the single
    configured value."""

    def test_exactly_one_production_safe_compile_definition(self):
        pkg_dir = Path(manager_mod.__file__).resolve().parent.parent
        definitions = []
        for path in pkg_dir.rglob("*.py"):
            if "tests" in path.parts or "__pycache__" in path.parts:
                continue
            for line in path.read_text(encoding="utf-8").splitlines():
                if line.startswith("def _safe_compile("):
                    definitions.append(path)
        self.assertEqual(len(definitions), 1)
        # Owned by config/regex_safety.py since the architecture remediation
        # moved it out of process/stream_parser.py: config.settings must not
        # import a process module, and the fatal-exit policy is config-owned.
        self.assertEqual(definitions[0].name, "regex_safety.py")

    def test_manager_module_imports_the_canonical_implementation(self):
        src = Path(manager_mod.__file__).read_text(encoding="utf-8")
        self.assertIn("from ..config.regex_safety import _safe_compile", src)
        self.assertNotIn("def _safe_compile(", src)

    def test_settings_module_imports_the_canonical_implementation(self):
        # The original layering violation: config.settings imported the
        # process-layer parser for this helper.  It must use the config-owned
        # module now.
        src = settings_package_source()
        self.assertIn("from ..regex_safety import _safe_compile", src)
        self.assertNotIn("process.stream_parser import _safe_compile", src)

    def test_parser_module_reexports_the_canonical_implementation(self):
        # stream_parser keeps the historical import path alive for its own
        # consumers and the identity pins.
        src = Path(parser_mod.__file__).read_text(encoding="utf-8")
        self.assertIn("from ..config.regex_safety import _safe_compile", src)
        self.assertNotIn("def _safe_compile(", src)

    def test_manager_and_parser_share_one_function_object(self):
        import asha_manager.config.regex_safety as owner_mod
        self.assertIs(manager_mod._safe_compile, owner_mod._safe_compile)
        self.assertIs(parser_mod._safe_compile, owner_mod._safe_compile)

    def test_default_exit_code_config_error_is_4(self):
        # Pins the configured exit-code source value itself: if the default
        # changes (or the constant is removed), this canary fails loudly
        # instead of the divergence the audit flagged recurring silently.
        self.assertEqual(DEFAULTS["APP"]["EXIT_CODE_CONFIG_ERROR"], 4)


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
