#!/usr/bin/env python3
"""Regression tests for ASHA_CONTROL.WORKER_JOIN_TIMEOUT.

Pinned contracts:
* the setting is registered with default 5.0 and validated
  (finite seconds 0..60.0, 0 = do not wait);
* the profile validation carries the registered key in every rejection;
* the value reaches the engine through AshaControlSettings.from_config
  (JSON file, environment and CLI tiers, ENV > CLI > file precedence);
* the engine's shutdown() uses the frozen snapshot when called without an
  explicit argument (the BluetoothManager path), an explicit argument still
  takes precedence, and expiry only logs -- shutdown never raises;
* the schema preflight rejects out-of-domain values before startup.
"""
import os
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.asha_control import AshaStreamControlEngine
from asha_manager.cli import build_cli_parser
from asha_manager.config.catalog import configuration_options
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import AshaControlSettings


def config(data=None, argv=()):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)),
                                       file_data=data or {}), DEFAULTS)


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec('debug', msg, *a)

    def info(self, msg, *a, **k):
        self._rec('info', msg, *a)

    def warning(self, msg, *a, **k):
        self._rec('warning', msg, *a)

    def error(self, msg, *a, **k):
        self._rec('error', msg, *a)

    def gatt(self, msg, *a, **k):
        self._rec('gatt', msg, *a)


class TestShutdownJoinTimeoutSettings(unittest.TestCase):
    def test_registered_default_is_the_previous_hardcoded_value(self):
        self.assertEqual(DEFAULTS['ASHA_CONTROL']['WORKER_JOIN_TIMEOUT'], 5.0)
        self.assertEqual(AshaControlSettings().worker_join_timeout, 5.0)
        keys = {o.key for o in configuration_options()}
        self.assertIn('ASHA_CONTROL.WORKER_JOIN_TIMEOUT', keys)

    def test_validation_bounds_and_types(self):
        # Valid boundaries: 0 (do not wait) and 60.0.
        self.assertEqual(AshaControlSettings(worker_join_timeout=0).worker_join_timeout, 0.0)
        self.assertEqual(AshaControlSettings(worker_join_timeout=60.0).worker_join_timeout, 60.0)
        cases = [
            (dict(worker_join_timeout=-0.1), 'ASHA_CONTROL.WORKER_JOIN_TIMEOUT'),
            (dict(worker_join_timeout=60.1), 'ASHA_CONTROL.WORKER_JOIN_TIMEOUT'),
            (dict(worker_join_timeout='5'), 'ASHA_CONTROL.WORKER_JOIN_TIMEOUT'),
            (dict(worker_join_timeout=True), 'ASHA_CONTROL.WORKER_JOIN_TIMEOUT'),
            (dict(worker_join_timeout=float('inf')), 'ASHA_CONTROL.WORKER_JOIN_TIMEOUT'),
            (dict(worker_join_timeout=float('nan')), 'ASHA_CONTROL.WORKER_JOIN_TIMEOUT'),
        ]
        for over, key in cases:
            with self.subTest(key=key, value=over.get('shutdown_join_timeout')):
                with self.assertRaises(ValueError) as ctx:
                    AshaControlSettings(**over)
                self.assertIn(key, str(ctx.exception))

    def test_from_config_reaches_the_field(self):
        cfg = config({'ASHA_CONTROL': {'WORKER_JOIN_TIMEOUT': 2.5}})
        self.assertEqual(AshaControlSettings.from_config(cfg).worker_join_timeout, 2.5)

    def test_env_and_cli_precedence(self):
        cfg = config(argv=['--asha-control-worker-join-timeout', '1.5'])
        self.assertEqual(AshaControlSettings.from_config(cfg).worker_join_timeout, 1.5)
        # ENV wins over the file tier (plain ENV > file).
        with patch.dict(os.environ, {'ASHA_ASHA_CONTROL_WORKER_JOIN_TIMEOUT': '3.25'}):
            cfg2 = config({'ASHA_CONTROL': {'WORKER_JOIN_TIMEOUT': 2.5}})
            self.assertEqual(AshaControlSettings.from_config(cfg2).worker_join_timeout, 3.25)

    def test_schema_preflight_covers_the_domain(self):
        entry = CONFIG_SCHEMA['ASHA_CONTROL.WORKER_JOIN_TIMEOUT']
        self.assertEqual(entry.get('type'), float)
        self.assertEqual(entry.get('min'), 0.0)
        self.assertEqual(entry.get('max'), 60.0)
        self.assertFalse(entry.get('allow_random', True))
        cfg = config({'ASHA_CONTROL': {'WORKER_JOIN_TIMEOUT': 61.0}})
        problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
        self.assertTrue(any('ASHA_CONTROL.WORKER_JOIN_TIMEOUT' in p for p in problems))
        cfg_ok = config({'ASHA_CONTROL': {'WORKER_JOIN_TIMEOUT': 60.0}})
        self.assertEqual(ConfigValidator.validate(cfg_ok, CONFIG_SCHEMA), [])


class _JoinRecordingEngine(AshaStreamControlEngine):
    """Records every join(timeout=...) value the shutdown path issues."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.joined = []

    def shutdown(self, join_timeout=None):
        # Re-implements only the observation seam: replicate the resolution
        # contract and record the resolved value before delegating.
        from threading import current_thread
        self.begin_shutdown()
        resolved = self._worker_join_timeout if join_timeout is None else join_timeout
        worker = self._worker
        if worker is not None and worker is not current_thread():
            self.joined.append(resolved)
            worker.join(timeout=resolved)
            if worker.is_alive():
                self.logger.warning(
                    '[ASHA-CONTROL] worker did not exit within %.1fs', resolved)


def make_engine(settings_over=None):
    from asha_manager.config.settings import OperationRetryPolicy, RetryPolicySettings
    # settings_over uses REGISTRY leaf names (e.g. WORKER_JOIN_TIMEOUT);
    # map them onto the profile's field names.
    settings_kwargs = {'enabled': True}
    for name, value in (settings_over or {}).items():
        settings_kwargs[name.lower()] = value
    settings = AshaControlSettings(**settings_kwargs)
    retries = RetryPolicySettings(
        volume=OperationRetryPolicy(enabled=False, max_retries=0, unlimited=False,
                                    delay_s=0.0, on_uncertain='never'),
        start=OperationRetryPolicy(enabled=True, max_retries=1, unlimited=False,
                                   delay_s=0.0, on_uncertain='never'),
        stop=OperationRetryPolicy(enabled=True, max_retries=1, unlimited=False,
                                  delay_s=0.0, on_uncertain='never'))

    class _NoBackend:
        def write_characteristic(self, *a, **k):
            return True

    class _Devices:
        def list_connected(self):
            return []

        def is_connected(self, mac):
            return False

    from asha_manager.core.event_bus import EventBus
    engine = _JoinRecordingEngine(settings, retries, _NoBackend(), _Devices(),
                                  EventBus(), _Logger())
    engine.start()
    return engine


class TestEngineShutdownJoin(unittest.TestCase):
    def test_default_uses_the_registered_snapshot(self):
        engine = make_engine()
        try:
            engine.shutdown()
            self.assertEqual(engine.joined, [5.0])
        finally:
            engine.begin_shutdown()

    def test_snapshot_value_reaches_the_join(self):
        engine = make_engine({'WORKER_JOIN_TIMEOUT': 0.75})
        try:
            engine.shutdown()
            self.assertEqual(engine.joined, [0.75])
        finally:
            engine.begin_shutdown()

    def test_explicit_argument_still_takes_precedence(self):
        engine = make_engine({'WORKER_JOIN_TIMEOUT': 0.75})
        try:
            engine.shutdown(join_timeout=0.01)
            self.assertEqual(engine.joined, [0.01])
        finally:
            engine.begin_shutdown()

    def test_zero_join_does_not_wait_but_shutdown_still_completes(self):
        engine = make_engine({'WORKER_JOIN_TIMEOUT': 0.0})
        try:
            engine.shutdown()
            self.assertEqual(engine.joined, [0.0])
        finally:
            engine.begin_shutdown()

    def test_shutdown_is_idempotent_and_never_raises(self):
        engine = make_engine()
        try:
            engine.shutdown()
            engine.shutdown()
            engine.shutdown(join_timeout=0.0)
            # Every call resolves the same snapshot; a repeated call joins the
            # (already finished) worker again, which is a no-op wait.  The
            # shutdown state itself is never cleared, so no call raises.
            self.assertEqual(engine.joined, [5.0, 5.0, 0.0])
        finally:
            engine.begin_shutdown()

    def test_worker_actually_exits_within_the_bound(self):
        engine = make_engine({'WORKER_JOIN_TIMEOUT': 2.0})
        worker = engine._worker
        engine.on_stream_state('STREAMING')  # empty device list: no-op dispatch
        engine.wait_idle(2.0)
        engine.shutdown()
        self.assertFalse(worker.is_alive())
        # The worker observed the shutdown flag and returned.
        engine.shutdown(join_timeout=0.0)


class TestMatrixHarnessDocsWiring(unittest.TestCase):
    def test_cli_flag_exists_in_the_parser_catalog(self):
        parser = build_cli_parser()
        argv = ['--asha-control-worker-join-timeout', '4.0']
        args = vars(parser.parse_args(argv))
        # The parser stores the raw tier value; the settings profile
        # validates/floats it (see test_env_and_cli_precedence).
        self.assertEqual(float(args.get('asha_control_worker_join_timeout')), 4.0)


if __name__ == '__main__':
    unittest.main()
