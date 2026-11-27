#!/usr/bin/env python3
"""Regression tests for APP.ASYNC_EXECUTOR_JOIN_TIMEOUT.

Pinned contracts:
* the setting is registered with default 1.0 and validated
  (finite nonnegative seconds up to threading.TIMEOUT_MAX, 0 skips the
  default-executor drain entirely);
* the profile validation carries the registered key in every rejection;
* the value reaches AsyncEventLoopManager through AsyncLoopSettings.from_config
  (JSON file, environment and CLI tiers) and through the manager's own
  constructor argument;
* the bounded drain waits for a healthy executor job to finish, abandons a
  stuck one at the bound (logging the setting name) and closes the loop
  either way -- before this setting existed the drain was unbounded, so one
  cancelled-but-running asyncio.to_thread job deferred loop close for its
  whole duration and stop() reported "remains owned";
* APP.ASYNC_EXECUTOR_JOIN_TIMEOUT is a CONSTRUCTION_KEYS classification
  (captured once at bootstrap construction, like its sibling
  APP.ASYNC_LOOP_JOIN_TIMEOUT).
"""
import asyncio
import os
import sys
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.cli import build_cli_parser
from asha_manager.config.catalog import configuration_options
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import AsyncLoopSettings
from asha_manager.core.async_loop import AsyncEventLoopManager

HOLD = threading.Event()


def _hold_job(started):
    """Occupies the loop's default executor until HOLD is set."""
    started.set()
    HOLD.wait(timeout=30)


def _quick_job(done):
    done.set()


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

    def text(self, level):
        return " | ".join(m for lvl, m in self.records if lvl == level)


def _submit_executor_job(mgr, target, *args):
    """Run target in the manager loop's default executor; return the loop."""
    mgr.start()
    loop = mgr.loop
    asyncio.run_coroutine_threadsafe(
        asyncio.to_thread(target, *args), loop)
    return loop


class TestAsyncExecutorJoinTimeoutSettings(unittest.TestCase):
    def setUp(self):
        HOLD.clear()
        self.addCleanup(HOLD.set)

    def test_registered_default(self):
        self.assertEqual(DEFAULTS['APP']['ASYNC_EXECUTOR_JOIN_TIMEOUT'], 1.0)
        self.assertEqual(AsyncLoopSettings().executor_join_timeout, 1.0)
        keys = {o.key for o in configuration_options()}
        self.assertIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', keys)

    def test_validation_bounds_and_types(self):
        # Valid boundaries: 0 (skip the drain) and the platform maximum.
        import threading
        self.assertEqual(AsyncLoopSettings(executor_join_timeout=0).executor_join_timeout, 0.0)
        self.assertEqual(AsyncLoopSettings(executor_join_timeout=threading.TIMEOUT_MAX).executor_join_timeout,
                         float(threading.TIMEOUT_MAX))
        cases = [
            dict(executor_join_timeout=-0.1),
            dict(executor_join_timeout='5'),
            dict(executor_join_timeout=True),
            dict(executor_join_timeout=float('inf')),
            dict(executor_join_timeout=float('nan')),
        ]
        for over in cases:
            with self.subTest(value=over.get('executor_join_timeout')):
                with self.assertRaises(ValueError) as ctx:
                    AsyncLoopSettings(**over)
                self.assertIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', str(ctx.exception))

    def test_from_config_reaches_the_field(self):
        cfg = config({'APP': {'ASYNC_EXECUTOR_JOIN_TIMEOUT': 2.5}})
        self.assertEqual(AsyncLoopSettings.from_config(cfg).executor_join_timeout, 2.5)
        # The sibling key stays readable through the same profile.
        self.assertEqual(AsyncLoopSettings.from_config(cfg).join_timeout,
                         DEFAULTS['APP']['ASYNC_LOOP_JOIN_TIMEOUT'])

    def test_env_and_cli_precedence(self):
        cfg = config(argv=['--app-async-executor-join-timeout', '1.5'])
        self.assertEqual(AsyncLoopSettings.from_config(cfg).executor_join_timeout, 1.5)
        # ENV wins over the file tier (plain ENV > file).
        with patch.dict(os.environ, {'ASHA_APP_ASYNC_EXECUTOR_JOIN_TIMEOUT': '3.25'}):
            cfg2 = config({'APP': {'ASYNC_EXECUTOR_JOIN_TIMEOUT': 2.5}})
            self.assertEqual(AsyncLoopSettings.from_config(cfg2).executor_join_timeout, 3.25)

    def test_schema_preflight_covers_the_domain(self):
        import threading
        entry = CONFIG_SCHEMA['APP.ASYNC_EXECUTOR_JOIN_TIMEOUT']
        self.assertEqual(entry.get('type'), float)
        self.assertEqual(entry.get('min'), 0.0)
        self.assertEqual(entry.get('max'), threading.TIMEOUT_MAX)
        cfg = config({'APP': {'ASYNC_EXECUTOR_JOIN_TIMEOUT': -1.0}})
        problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
        self.assertTrue(any('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT' in p for p in problems))
        cfg_ok = config({'APP': {'ASYNC_EXECUTOR_JOIN_TIMEOUT': 30.0}})
        self.assertEqual(ConfigValidator.validate(cfg_ok, CONFIG_SCHEMA), [])

    def test_manager_captures_the_setting(self):
        # Default: the registered value.
        mgr = AsyncEventLoopManager(_Logger())
        self.assertEqual(mgr._settings.executor_join_timeout, 1.0)
        self.assertEqual(mgr._settings.join_timeout, DEFAULTS['APP']['ASYNC_LOOP_JOIN_TIMEOUT'])
        # Explicit constructor argument wins (test/diagnostic wiring).
        mgr = AsyncEventLoopManager(_Logger(), executor_join_timeout=0.25)
        self.assertEqual(mgr._settings.executor_join_timeout, 0.25)
        # The resolver path reaches the manager through bootstrap's config.get.
        cfg = config({'APP': {'ASYNC_EXECUTOR_JOIN_TIMEOUT': 4.0}})
        value = cfg.get("APP.ASYNC_EXECUTOR_JOIN_TIMEOUT", float, None,
                        cli_key="async_executor_join_timeout")
        self.assertEqual(value, 4.0)

    def test_classification_is_construction_like_its_sibling(self):
        self.assertIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', ConfigChangeHandler.CONSTRUCTION_KEYS)
        self.assertIn('APP.ASYNC_LOOP_JOIN_TIMEOUT', ConfigChangeHandler.CONSTRUCTION_KEYS)
        self.assertNotIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', ConfigChangeHandler.LIVE_KEYS)


class TestBoundedDrainBehavior(unittest.TestCase):
    def setUp(self):
        HOLD.clear()
        self.addCleanup(HOLD.set)

    def test_drain_waits_for_a_healthy_job(self):
        """With a generous bound, stop() returns only after the job finished."""
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=5.0)
        self.addCleanup(mgr.stop)
        done = threading.Event()
        loop = _submit_executor_job(mgr, _quick_job, done)
        self.assertTrue(done.wait(timeout=5), "job never ran")
        # Drain sees an idle executor: stop succeeds promptly and the loop closes.
        self.assertTrue(mgr.stop())
        self.assertTrue(loop.is_closed())

    def test_drain_abandons_a_stuck_job_at_the_bound(self):
        """A running to_thread job outlives cancellation; the drain gives up.

        The abandoned thread keeps running (it is released in cleanup);
        the loop must still close and stop() must still succeed.
        """
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0.5)
        self.addCleanup(mgr.stop)
        started = threading.Event()
        loop = _submit_executor_job(mgr, _hold_job, started)
        self.assertTrue(started.wait(timeout=5), "executor job never started")

        t0 = time.monotonic()
        self.assertTrue(mgr.stop(), "bounded drain must not outlive stop()'s join")
        elapsed = time.monotonic() - t0
        self.assertGreaterEqual(elapsed, 0.4, "drain did not wait out its bound")
        self.assertLess(elapsed, 4.0, "stop() waited far beyond the 0.5 s bound")
        self.assertTrue(loop.is_closed(), "loop must close after abandoning the drain")
        self.assertIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', logger.text('warning'),
                      "the abandoned drain must be logged with its setting name")

    def test_zero_skips_the_drain(self):
        """0 means: do not wait for the executor at all (close never waits)."""
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0)
        self.addCleanup(mgr.stop)
        started = threading.Event()
        loop = _submit_executor_job(mgr, _hold_job, started)
        self.assertTrue(started.wait(timeout=5), "executor job never started")

        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        elapsed = time.monotonic() - t0
        self.assertLess(elapsed, 2.0,
                        "0 must skip the drain instead of waiting for the straggler")
        self.assertTrue(loop.is_closed())
        self.assertNotIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', logger.text('warning'),
                         "a skipped drain is not an abandoned one")

    def test_empty_executor_stops_promptly(self):
        """The common case: nothing in flight, teardown stays fast."""
        mgr = AsyncEventLoopManager(_Logger(), join_timeout=5.0, executor_join_timeout=1.0)
        self.addCleanup(mgr.stop)
        mgr.start()
        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        self.assertLess(time.monotonic() - t0, 1.0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
