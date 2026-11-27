"""MAINT-011 (part 1): the integer-coercion tiers are intentional and pinned.

The config loader coerces integer-typed settings in two tiers plus one
specially handled key (``loader.ConfigResolver._coerce_key``):

* **Strict tier** (56 keys, inline tuple literal): ``int(str(raw))`` -- a
  fractional or non-integer string such as ``"2.5"`` is REJECTED and the
  caller default is used instead of silently truncating.  These are counts,
  sizes and pool dimensions where a truncated value would be wrong.
* **Special case**: ``ASHA.READ_BUF_SIZE`` tries ``int(str(raw))`` first and
  falls back to the historical lenient truncation when that fails -- it
  keeps accepting pre-existing fractional payloads at the platform
  read-count boundary while new integral input is exact.
* **Lenient tier** (29 of the 85 schema ``type:int`` keys): the historical
  ``int(float(str(raw)))`` truncation.  Membership is deliberate: the two
  registered-coercion tests named below pin the truncation for
  representative keys, and promoting the rest to strict would change
  documented, user-visible coercion behaviour.

This test records the CURRENT intended classification as a golden list.  It
does NOT change the loader: adding a new ``type:int`` schema key without
choosing a tier fails here with an actionable diff, and silently promoting
or demoting any key fails the golden comparison.  Re-classification is a
separate, reviewed change (schema-flag work is Plan B2, out of scope here).

Pinned lenient-behaviour evidence in this suite:
* ``test_controller_settings_profile.py::
    test_registered_count_coercion_preserves_historical_truncation``
  (CONTROLLER.FAILURE_THRESHOLD 3.9 -> 3, MAX_RESTARTS 2.9 -> 2)
* ``test_gtk_layout_profile.py::
    test_latency_step_source_keeps_established_fractional_truncation``
  (GTK.LATENCY_STEP 2.9 -> 2)
"""
import ast
import re
from pathlib import Path

import pytest

from asha_manager.config.loader import ConfigResolver, _COERCE_FAILED
from asha_manager.config.schema import CONFIG_SCHEMA

# Resolve the loader relative to this file so the AST probe cannot read a
# foreign tree.
LOADER_PATH = Path(__file__).resolve().parents[1] / 'config' / 'loader.py'

STRICT_TIER_KEYS = frozenset({
    'APP.ASHA_MONITOR_READ_BUF_SIZE', 'APP.AUDIO_START_MIN_PRIMARY',
    'APP.AUDIO_START_MIN_SECONDARY', 'APP.AUDIO_START_POOL_SIZE',
    'APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD', 'APP.CONNECT_FAILURE_HISTORY_MAX',
    'APP.CONNECT_MAX_RETRIES', 'APP.CONNECT_RAW_SNIPPET_CHARS',
    'APP.CONNECT_WORKER_POOL_SIZE', 'APP.EXIT_CODE_FORCED_SHUTDOWN',
    'APP.EXIT_CODE_LOCK_FAILED', 'APP.EXIT_CODE_NO_DEVICES',
    'APP.EXIT_CODE_STARTUP_FAILED', 'APP.EXIT_CODE_SUCCESS',
    'APP.MAX_CONCURRENT_CONNECT_ATTEMPTS', 'APP.MAX_DEVICES',
    'APP.PARSER_MAX_BUF_SIZE', 'APP.POST_CONNECT_POOL_SIZE',
    'APP.RECONNECT_POOL_MAX_WORKERS', 'APP.SCANNER_MAX_PROCESSED_SIZE',
    'APP.SCANNER_READ_BUF_SIZE', 'APP.SECONDARY_MAX_CONNECTIONS',
    'APP.SECONDARY_SINGLE_DEVICE_MAX', 'ASHA.KILL_RETRY_COUNT',
    'ASHA.VOLUME_BYTE_BASE', 'ASHA.VOLUME_BYTE_SIGN_BOUNDARY',
    'ASHA.VOLUME_BYTE_MODULUS', 'ASHA_CONTROL.OPCODE_START',
    'ASHA_CONTROL.OPCODE_STOP', 'ASHA_CONTROL.VOLUME_BASE',
    'BTP.CIRCUIT_THRESHOLD', 'BTP.MAX_WORKERS', 'CMD.CACHE_MAX_SIZE',
    'FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS', 'GTK.GATT_VOLUME_ENTRY_MAX_LEN', 'GTK.LATENCY_MAX', 'GTK.LATENCY_MIN',
    'GTK.LAYOUT_SPACING', 'GTK.MARGIN', 'GTK.WINDOW_HEIGHT', 'GTK.WINDOW_WIDTH',
    'LOG.CMD_ERROR_PREVIEW_CHARS', 'MONITOR.LOSS_CONFIRMATION_CHECKS',
    'PL.HISTORY_SIZE', 'PL.MAX_LATENCY', 'PL.RECONNECT_LOSS_COUNT',
    'PL.SPIKE_COUNT', 'PL.STEP', 'PL.THRESHOLD', 'PP.BUF_SIZE',
    'PP.DRAIN_MAX_LINES', 'PP.MAX_LINES', 'PP.READ_BUF_SIZE',
    'RECONN.SECONDARY_MAX_ATTEMPTS', 'RECONN.SECONDARY_RETRY_ATTEMPTS',
    'SCAN.MAX_LINE_CHARS',
})

# Keys handled by the dedicated ASHA.READ_BUF_SIZE branch: strict
# int(str(raw)) first, historical lenient truncation as fallback.
SPECIAL_CASE_KEYS = frozenset({'ASHA.READ_BUF_SIZE'})

# Intentional lenient-tier exceptions (historical int(float(...))
# truncation).  Sorted; every key must appear here or in the strict tier.
LENIENT_TIER_KEYS = frozenset({
    'APP.EXIT_CODE_CONFIG_ERROR', 'APP.JSON_INDENT', 'ASHA.SINK_VOLUME',
    'ASHA_BUILD.BUILD_LOCK_PERMS', 'ASHA_CONTROL.AUDIO_TYPE',
    'ASHA_CONTROL.CODEC', 'AUDIO.DEFAULT_SINK_TTL', 'AUDIO.LAT1',
    'AUDIO.LAT2', 'CONTROLLER.FAILURE_THRESHOLD', 'CONTROLLER.MAX_RESTARTS',
    'DBUS.ADDRESS_PARSE_WINDOW', 'DBUS.CACHE_MAX_SIZE',
    'DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS', 'DBUS.PATH_LOG_DEVICE_LIMIT',
    'DBUS.PROP_SNIPPET_CHARS', 'GATT.FAIL_LOG_EXCERPT_CHARS',
    'GATT.FREQUENCY_INT', 'GATT.MAX_CONCURRENT', 'GTK.GATT.FREQUENCY_INT',
    'GTK.GATT_ROW_MAX_WIDTH', 'GTK.LATENCY_STEP', 'LOCK.DIR_PERMS',
    'LOCK.FALLBACK_PERMS', 'PROCESS.REAP_MAX_ITER', 'RETRY.START_MAX_RETRIES',
    'RETRY.STOP_MAX_RETRIES', 'RETRY.VOLUME_MAX_RETRIES',
})


def _strict_tuple_from_loader_source():
    """Extract the strict-tier tuple literal directly from loader.py."""
    source = LOADER_PATH.read_text(encoding='utf-8')
    match = re.search(r"if type_hint is int and key in \((.*?)\):", source, re.S)
    assert match, 'strict-tier tuple literal not found in loader.py'
    tuple_node = ast.parse('(' + match.group(1) + ')').body[0].value
    return frozenset(ast.literal_eval(elt) for elt in tuple_node.elts)


def test_loader_strict_tuple_matches_the_golden_list():
    assert _strict_tuple_from_loader_source() == STRICT_TIER_KEYS


def test_every_schema_int_key_has_an_explicit_tier():
    """85 schema int keys = 56 strict + 1 special case + 28 lenient.

    A new ``type:int`` key missing from all three lists fails here; add it
    to exactly one tier (or, if it must behave differently, extend this
    test and the loader deliberately -- never by leaving it unclassified).
    """
    schema_int_keys = {key for key, rule in CONFIG_SCHEMA.items()
                       if rule.get('type') is int}
    classified = STRICT_TIER_KEYS | SPECIAL_CASE_KEYS | LENIENT_TIER_KEYS
    unclassified = schema_int_keys - classified
    extra = classified - schema_int_keys
    assert not unclassified, (
        'integer schema keys without a coercion tier (add them to the '
        'golden lists in this file with a deliberate choice): '
        + ', '.join(sorted(unclassified)))
    assert not extra, (
        'golden-list keys that are no longer int-typed in the schema: '
        + ', '.join(sorted(extra)))
    assert len(STRICT_TIER_KEYS) == 56
    assert len(SPECIAL_CASE_KEYS) == 1
    assert len(LENIENT_TIER_KEYS) == 28
    assert len(schema_int_keys) == 85


def test_strict_and_special_keys_are_int_typed_in_the_schema():
    for key in STRICT_TIER_KEYS | SPECIAL_CASE_KEYS:
        assert CONFIG_SCHEMA[key].get('type') is int, key


@pytest.mark.parametrize('key', sorted(STRICT_TIER_KEYS)[:1] + ['APP.MAX_DEVICES'])
def test_strict_tier_rejects_fractional_and_invalid_strings(key):
    assert ConfigResolver._coerce_key(key, '2.5', int) is _COERCE_FAILED
    assert ConfigResolver._coerce_key(key, 'not-a-number', int) is _COERCE_FAILED
    assert ConfigResolver._coerce_key(key, '42', int) == 42
    assert ConfigResolver._coerce_key(key, 42, int) == 42


def test_lenient_tier_preserves_historical_truncation():
    assert ConfigResolver._coerce_key('AUDIO.LAT1', '2.5', int) == 2
    assert ConfigResolver._coerce_key('RETRY.VOLUME_MAX_RETRIES', '3.9', int) == 3
    assert ConfigResolver._coerce_key('AUDIO.LAT1', 'not-a-number', int) is _COERCE_FAILED
    assert ConfigResolver._coerce_key('AUDIO.LAT1', 7, int) == 7


def test_read_buf_size_special_case_strict_first_lenient_fallback():
    # Exact integral input takes the strict int(str(raw)) path...
    assert ConfigResolver._coerce_key('ASHA.READ_BUF_SIZE', '4096', int) == 4096
    # ...and a fractional payload falls through to the historical
    # truncation instead of being rejected (the key's documented tolerance
    # at the platform read-count boundary).
    assert ConfigResolver._coerce_key('ASHA.READ_BUF_SIZE', '4096.7', int) == 4096
    assert ConfigResolver._coerce_key('ASHA.READ_BUF_SIZE', 'junk', int) is _COERCE_FAILED
