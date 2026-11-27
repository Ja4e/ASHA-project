#!/usr/bin/env python3
"""Regression tests for APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT.

User-observed defect: after test_async_loop_shutdown_race.py, the run
printed

    Task was destroyed but it is pending!
    task: <Task cancelling name='Task-72' coro=<
    BluetoothConnector._connect_via_bluetoothctl.<locals>._guarded_attempt()
    >>

Root cause: run_forever() exits the instant loop.stop() fires.  A task
whose cancellation was only requested (begin_shutdown() cancelled the
concurrent future, which scheduled task.cancel() via call_soon_threadsafe)
can still be pending at teardown with its wakeup -- the __step that would
raise CancelledError inside the coroutine -- queued behind loop.stop in
the callback FIFO.  Closing the loop strands the task pending forever and
its later collection logs the warning from Task.__del__ at an
unpredictable GC point.

Fix: AsyncEventLoopManager._run() now drains the tasks run_forever() left
behind, bounded by APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT, before close():
pending tasks are cancelled, the loop is re-run so the queued cancellation
steps execute, tasks still pending after the bound are detached with their
destroy-pending log suppressed (once, logged with the count), and 0 skips
the drain entirely.

Pinned contracts:
* the setting is registered with default 0.5 and validated (finite
  nonnegative seconds up to threading.TIMEOUT_MAX);
* the profile validation carries the registered key in every rejection;
* the value reaches AsyncEventLoopManager through
  AsyncLoopSettings.from_config (JSON file, environment and CLI tiers) and
  through the manager's own constructor argument;
* teardown deterministically ends every cancellable straggler as
  cancelled, with no destroy-pending message reaching the loop's exception
  handler -- each scenario below is constructed so the pre-fix behaviour
  strands the task (and the warning) on every run;
* APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT is a CONSTRUCTION_KEYS
  classification (captured once at bootstrap construction, like its
  siblings APP.ASYNC_LOOP_JOIN_TIMEOUT and APP.ASYNC_EXECUTOR_JOIN_TIMEOUT).
"""
import asyncio
import gc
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

KEY = 'APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT'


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


class _DestroyWatcher:
    """Loop exception handler that records destroy-pending announcements.

    Task.__del__ dispatches 'Task was destroyed but it is pending!' through
    loop.call_exception_handler(), which still works after close(); the
    default handler prints to stderr, this one makes it assertable.
    """

    def __init__(self, loop):
        self.messages = []
        loop.set_exception_handler(self._handle)

    def _handle(self, loop, context):
        self.messages.append(str(context.get('message', '')))

    def destroy_count(self):
        return sum('destroyed' in m for m in self.messages)


async def _sleeper(started, seconds=30):
    started.set()
    await asyncio.sleep(seconds)


async def _stubborn(started):
    """Swallows CancelledError forever: unfinishable by cancellation."""
    started.set()
    while True:
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            continue


class TestAsyncTaskCancelDrainTimeoutSettings(unittest.TestCase):
    def test_registered_default(self):
        self.assertEqual(DEFAULTS['APP']['ASYNC_TASK_CANCEL_DRAIN_TIMEOUT'], 0.5)
        self.assertEqual(AsyncLoopSettings().task_cancel_drain_timeout, 0.5)
        keys = {o.key for o in configuration_options()}
        self.assertIn(KEY, keys)

    def test_validation_bounds_and_types(self):
        import threading
        self.assertEqual(AsyncLoopSettings(task_cancel_drain_timeout=0).task_cancel_drain_timeout, 0.0)
        self.assertEqual(AsyncLoopSettings(task_cancel_drain_timeout=threading.TIMEOUT_MAX).task_cancel_drain_timeout,
                         float(threading.TIMEOUT_MAX))
        cases = [
            dict(task_cancel_drain_timeout=-0.1),
            dict(task_cancel_drain_timeout='5'),
            dict(task_cancel_drain_timeout=True),
            dict(task_cancel_drain_timeout=float('inf')),
            dict(task_cancel_drain_timeout=float('nan')),
        ]
        for over in cases:
            with self.subTest(value=over.get('task_cancel_drain_timeout')):
                with self.assertRaises(ValueError) as ctx:
                    AsyncLoopSettings(**over)
                self.assertIn(KEY, str(ctx.exception))

    def test_from_config_reaches_the_field(self):
        cfg = config({'APP': {'ASYNC_TASK_CANCEL_DRAIN_TIMEOUT': 0.75}})
        self.assertEqual(AsyncLoopSettings.from_config(cfg).task_cancel_drain_timeout, 0.75)
        # The sibling keys stay readable through the same profile.
        self.assertEqual(AsyncLoopSettings.from_config(cfg).join_timeout,
                         DEFAULTS['APP']['ASYNC_LOOP_JOIN_TIMEOUT'])
        self.assertEqual(AsyncLoopSettings.from_config(cfg).executor_join_timeout,
                         DEFAULTS['APP']['ASYNC_EXECUTOR_JOIN_TIMEOUT'])

    def test_env_and_cli_precedence(self):
        cfg = config(argv=['--app-async-task-cancel-drain-timeout', '0.25'])
        self.assertEqual(AsyncLoopSettings.from_config(cfg).task_cancel_drain_timeout, 0.25)
        # ENV wins over the file tier (plain ENV > file).
        with patch.dict(os.environ, {'ASHA_APP_ASYNC_TASK_CANCEL_DRAIN_TIMEOUT': '0.9'}):
            cfg2 = config({'APP': {'ASYNC_TASK_CANCEL_DRAIN_TIMEOUT': 0.75}})
            self.assertEqual(AsyncLoopSettings.from_config(cfg2).task_cancel_drain_timeout, 0.9)

    def test_schema_preflight_covers_the_domain(self):
        import threading
        entry = CONFIG_SCHEMA[KEY]
        self.assertEqual(entry.get('type'), float)
        self.assertEqual(entry.get('min'), 0.0)
        self.assertEqual(entry.get('max'), threading.TIMEOUT_MAX)
        cfg = config({'APP': {'ASYNC_TASK_CANCEL_DRAIN_TIMEOUT': -1.0}})
        problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
        self.assertTrue(any(KEY in p for p in problems))
        cfg_ok = config({'APP': {'ASYNC_TASK_CANCEL_DRAIN_TIMEOUT': 30.0}})
        self.assertEqual(ConfigValidator.validate(cfg_ok, CONFIG_SCHEMA), [])

    def test_manager_captures_the_setting(self):
        # Default: the registered value.
        mgr = AsyncEventLoopManager(_Logger())
        self.assertEqual(mgr._settings.task_cancel_drain_timeout, 0.5)
        # Explicit constructor argument wins (test/diagnostic wiring).
        mgr = AsyncEventLoopManager(_Logger(), task_cancel_drain_timeout=0.2)
        self.assertEqual(mgr._settings.task_cancel_drain_timeout, 0.2)
        # The resolver path reaches the manager through bootstrap's config.get.
        cfg = config({'APP': {'ASYNC_TASK_CANCEL_DRAIN_TIMEOUT': 4.0}})
        value = cfg.get(KEY, float, None, cli_key="async_task_cancel_drain_timeout")
        self.assertEqual(value, 4.0)

    def test_classification_is_construction_like_its_siblings(self):
        self.assertIn(KEY, ConfigChangeHandler.CONSTRUCTION_KEYS)
        self.assertIn('APP.ASYNC_EXECUTOR_JOIN_TIMEOUT', ConfigChangeHandler.CONSTRUCTION_KEYS)
        self.assertNotIn(KEY, ConfigChangeHandler.LIVE_KEYS)


class TestTeardownTaskDrainBehavior(unittest.TestCase):
    """Every scenario here strands a task at teardown on the pre-fix code."""

    def test_stop_drains_pending_tasks_without_destroy_warning(self):
        """A task never cancelled before stop() must not survive the close.

        Pre-fix: run_forever exits with the sleeper pending, close() strands
        it and the later collection logs 'Task was destroyed but it is
        pending!'.  Post-fix: the drain cancels it and the concurrent
        future ends cancelled.
        """
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0)
        self.addCleanup(mgr.stop)
        mgr.start()
        loop = mgr.loop
        watcher = _DestroyWatcher(loop)

        started = threading.Event()
        fut = mgr.run_coroutine_threadsafe(_sleeper(started))
        self.assertTrue(started.wait(timeout=5), "task never started")

        self.assertTrue(mgr.stop())
        self.assertTrue(loop.is_closed(), "loop must close after the drain")
        self.assertTrue(fut.cancelled(),
                        "the drain must cancel the straggler deterministically")
        # Release the future's strong reference to the task and force the
        # collection Task.__del__ would announce on.
        del fut
        for _ in range(3):
            gc.collect()
        self.assertEqual(watcher.destroy_count(), 0,
                         "destroyed-pending task reached the exception handler: %r"
                         % (watcher.messages,))
        self.assertNotIn(KEY, logger.text('warning'),
                         "a drained teardown is not a detached one")

    def test_stranded_cancellation_after_stop_is_finished(self):
        """The user's FIFO race, forced deterministically.

        task.cancel() is scheduled on the loop; stop() queues loop.stop
        right behind it; the task's wakeup (__step) then lands behind
        loop.stop and never runs.  Pre-fix the loop closed with the task in
        the 'cancelling' state -- exactly the reported
        _guarded_attempt warning.  Post-fix the drain completes it.
        """
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0)
        self.addCleanup(mgr.stop)
        mgr.start()
        loop = mgr.loop
        watcher = _DestroyWatcher(loop)

        started = threading.Event()
        fut = mgr.run_coroutine_threadsafe(_sleeper(started))
        self.assertTrue(started.wait(timeout=5), "task never started")

        def cancel_pending():
            # Runs on the loop thread BEFORE the stop callback mgr.stop()
            # queued (FIFO): the __step it schedules lands behind loop.stop.
            for task in (t for t in asyncio.all_tasks(loop) if not t.done()):
                task.cancel()
        loop.call_soon_threadsafe(cancel_pending)

        self.assertTrue(mgr.stop())
        self.assertTrue(loop.is_closed())
        del fut
        for _ in range(3):
            gc.collect()
        self.assertEqual(watcher.destroy_count(), 0,
                         "stranded cancellation reached Task.__del__: %r"
                         % (watcher.messages,))

    def test_stuck_task_is_detached_with_suppressed_destroy_log(self):
        """An unfinishable task must not spray destroy-pending noise.

        The stubborn task swallows CancelledError, so the drain times out;
        the manager logs the detachment once with the setting name, the
        destroy-pending log is suppressed and stop() stays bounded.
        """
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0,
                                    task_cancel_drain_timeout=0.2)
        self.addCleanup(mgr.stop)
        mgr.start()
        loop = mgr.loop
        watcher = _DestroyWatcher(loop)

        started = threading.Event()
        fut = mgr.run_coroutine_threadsafe(_stubborn(started))
        self.assertTrue(started.wait(timeout=5), "task never started")

        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        elapsed = time.monotonic() - t0
        self.assertTrue(loop.is_closed())
        self.assertLess(elapsed, 2.0, "the drain must stay bounded")
        self.assertFalse(fut.cancelled(),
                         "a task that swallows cancellation cannot be marked cancelled")
        self.assertIn(KEY, logger.text('warning'),
                      "the detachment must be logged with the setting name")
        del fut
        for _ in range(3):
            gc.collect()
        self.assertEqual(watcher.destroy_count(), 0,
                         "suppression failed: %r" % (watcher.messages,))

    def test_zero_disables_the_drain_and_restores_the_warning(self):
        """0 means: skip the drain (documented opt-out, executor-drain parity).

        The task stays pending across close(), its destroy-pending message
        IS delivered to the exception handler, and stop() is immediate.
        """
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0,
                                    task_cancel_drain_timeout=0)
        self.addCleanup(mgr.stop)
        mgr.start()
        loop = mgr.loop
        watcher = _DestroyWatcher(loop)

        started = threading.Event()
        fut = mgr.run_coroutine_threadsafe(_sleeper(started))
        self.assertTrue(started.wait(timeout=5), "task never started")

        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        self.assertLess(time.monotonic() - t0, 2.0)
        self.assertTrue(loop.is_closed())
        self.assertFalse(fut.cancelled(), "0 must skip the drain entirely")
        del fut
        for _ in range(3):
            gc.collect()
        self.assertEqual(watcher.destroy_count(), 1,
                         "0 skips the drain: the warning must not be silenced")

    def test_idle_teardown_adds_no_delay(self):
        """The common path: no tasks, the drain returns without running."""
        logger = _Logger()
        mgr = AsyncEventLoopManager(logger, join_timeout=5.0, executor_join_timeout=0)
        self.addCleanup(mgr.stop)
        mgr.start()
        t0 = time.monotonic()
        self.assertTrue(mgr.stop())
        self.assertLess(time.monotonic() - t0, 0.5,
                        "an idle teardown must not wait out the drain bound")
        self.assertNotIn(KEY, logger.text('warning'))


if __name__ == "__main__":
    unittest.main(verbosity=2)
