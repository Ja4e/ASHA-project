#!/usr/bin/env python3
"""MAINT-036 regression tests: a raising shutdown() on run()'s failure
paths must be contained, reported, and must not change the shutdown
contract.

The 2026-10-15 audit (MAINT-036, refined by the second-pass validation)
established that ``run()``'s failure handler called ``self.shutdown()``
unguarded: per the documented shutdown contract a failing teardown
re-raises to its caller, so the SECONDARY exception replaced the primary
one, skipped the failure exit code, and left the lock/state files
untouched with a traceback exit.  The remediation implements Option A
(wrap-only) of the second-pass analysis:

* the secondary failure is logged with its traceback and the primary
  exit code is returned;
* a best-effort ``release(remove_state=False)`` keeps the state file as
  the next start's recovery input (same semantics the forced-exit
  watchdog uses) -- ``release()`` itself no-ops when the lock is no
  longer held, so a completed teardown is never double-released;
* the watchdog contract is UNCHANGED: it arms only as the last act of a
  completed sequence, so a failed teardown still exits without a
  watchdog (documented, survivable: the state file remains consumable);
* the misleading "Startup failed" label is corrected for failures that
  reach the handler after startup completed (terminal path);
* partial restart still never arms the watchdog.

Each test drives the real ``Application.run()`` / ``Application.shutdown()``
control flow with inert mock services (same harness as
test_application_runtime_settings / test_shutdown_step_boundary).
"""
from unittest.mock import patch

import pytest
from test_application_runtime_settings import make

from asha_manager.app import application as module
from asha_manager.config.loader import ConfigResolver

STARTUP_LOG = "Startup failed: %s"
TERMINAL_LOG = "Terminal failure after startup: %s"
SECONDARY_LOG = ("Teardown also failed while handling the %s failure "
                 "above; returning the failure exit code with teardown "
                 "incomplete (no watchdog armed; state preserved for the "
                 "next start)")


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def _runnable_app(objects, exit_codes=(7, 23)):
    """A real Application whose startup can proceed to _main_loop."""
    _cfg, app, objects = make({'APP': {'EXIT_CODE_SUCCESS': exit_codes[0],
                                       'EXIT_CODE_STARTUP_FAILED': exit_codes[1],
                                       'SHUTDOWN_WATCHDOG_TIMEOUT': 0.25}})
    objects['lock'].acquire.return_value = True
    objects['lock'].get_latencies.return_value = {}
    app.gtk_manager = None
    return app, objects


def _run(app):
    with patch.object(module, 'load_latencies_from_config', return_value=(None, None)), \
            patch.object(module, 'save_latencies_to_config'), \
            patch.object(module, 'log_snapshot'), \
            patch.object(module.threading, 'Thread') as thread, \
            patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        code = app.run()
    return code, thread


def _watchdog_threads(thread):
    return [c for c in thread.call_args_list
            if c.kwargs.get('name') == 'shutdown-watchdog']


def test_startup_failure_with_failing_teardown_is_contained():
    """THE defect: startup raises AND the handler's shutdown() raises.

    The secondary exception used to propagate out of main() as a
    traceback, replacing the startup exit code.  Now: the primary exit
    code is returned, both failures are logged, the lock gets a
    best-effort state-preserving release, and no watchdog is armed (the
    teardown sequence never completed -- unchanged contract)."""
    app, objects = _runnable_app({})
    objects['lock'].acquire.return_value = True
    objects['lock'].get_latencies.return_value = {}
    app.gtk_manager = None
    startup_exc = RuntimeError('initialize_bluetooth broke')
    app.bluetooth.initialize_bluetooth.side_effect = startup_exc
    teardown_exc = RuntimeError('services.shutdown broke')
    app.services.shutdown.side_effect = teardown_exc

    code, thread = _run(app)

    assert code == 23, "the STARTUP exit code must survive the secondary failure"
    app.logger.error.assert_any_call(STARTUP_LOG, startup_exc, exc_info=True)
    app.logger.error.assert_any_call(SECONDARY_LOG, "startup", exc_info=True)
    objects['lock'].release.assert_called_once_with(remove_state=False)
    assert _watchdog_threads(thread) == [], \
        "a failed teardown must not arm the process-exit watchdog"
    # Resumability is untouched: the election state was reset, so a later
    # caller retries the remaining sequence instead of a no-op.
    assert app._shutdown_done is False


def test_startup_failure_with_successful_teardown_unchanged():
    """Startup raises, the handler's shutdown() succeeds: the historical
    behavior (log + shutdown + startup exit code) is preserved, and the
    completed sequence still arms the watchdog."""
    app, objects = _runnable_app({})
    app.bluetooth.initialize_bluetooth.side_effect = RuntimeError('startup broke')

    code, thread = _run(app)

    assert code == 23
    assert [c for c in app.logger.error.call_args_list
            if 'Startup failed' in str(c.args[0])], \
        "the primary failure is still reported as a startup failure"
    assert not [c for c in app.logger.error.call_args_list
                if 'Teardown also failed' in str(c.args[0])], \
        "no secondary-failure log when the teardown succeeded"
    objects['lock'].release.assert_called_once_with(remove_state=True)
    assert len(_watchdog_threads(thread)) == 1, \
        "a COMPLETED teardown still arms the watchdog exactly once"
    assert app._shutdown_done is True
    # Repeated calls remain a no-op (documented contract).
    with patch.object(module, 'log_snapshot'), \
            patch.object(module, 'save_latencies_to_config'):
        app.shutdown()
    app.services.shutdown.assert_called_once()


def test_terminal_shutdown_failure_retry_succeeds_is_not_reported_as_startup():
    """_main_loop's finally-shutdown raises once (the unwrapped latency
    save): run()'s handler retries it (documented resumability).  The
    retry completes, so the watchdog arms, and the primary failure is
    NOT reported as "Startup failed" -- that label was the audit's
    misleading-message finding."""
    app, objects = _runnable_app({})
    app._shutdown_requested = True  # main loop exits at once -> finally shutdown()
    app.services.shutdown.side_effect = lambda **kw: None

    # First save_latencies_to_config call (inside the finally-shutdown)
    # raises; the retry's call succeeds.
    with patch.object(module, 'load_latencies_from_config', return_value=(None, None)), \
            patch.object(module, 'save_latencies_to_config',
                         side_effect=[RuntimeError('torn write'), None]), \
            patch.object(module, 'log_snapshot'), \
            patch.object(module.threading, 'Thread') as thread, \
            patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        code = app.run()

    assert code == 23, ("the historical exit code of this path is preserved "
                        "(documented: the message fix does not change the code)")
    assert not [c for c in app.logger.error.call_args_list
                if 'Startup failed' in str(c.args[0])], \
        "a terminal-path failure must not be labelled 'Startup failed'"
    assert [c for c in app.logger.error.call_args_list
            if 'Terminal failure after startup' in str(c.args[0])]
    assert not [c for c in app.logger.error.call_args_list
                if 'Teardown also failed' in str(c.args[0])], \
        "the retry succeeded; no secondary-failure log"
    assert len(_watchdog_threads(thread)) == 1, \
        "the completed RETRY arms the watchdog (resumability contract)"
    assert app._shutdown_done is True


def test_terminal_shutdown_failure_with_failed_retry_is_contained():
    """Both the finally-shutdown and the retry fail: the secondary
    exception used to propagate as a traceback out of main().  Now it is
    logged, the state-preserving release runs, and the failure exit code
    is returned."""
    app, objects = _runnable_app({})
    app._shutdown_requested = True
    torn = RuntimeError('torn write')
    with patch.object(module, 'load_latencies_from_config', return_value=(None, None)), \
            patch.object(module, 'save_latencies_to_config', side_effect=torn), \
            patch.object(module, 'log_snapshot'), \
            patch.object(module.threading, 'Thread') as thread, \
            patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        code = app.run()

    assert code == 23, "the failure exit code must survive the secondary failure"
    assert not [c for c in app.logger.error.call_args_list
                if 'Startup failed' in str(c.args[0])]
    assert [c for c in app.logger.error.call_args_list
            if 'Terminal failure after startup' in str(c.args[0])]
    app.logger.error.assert_any_call(SECONDARY_LOG, "shutdown", exc_info=True)
    objects['lock'].release.assert_called_once_with(remove_state=False)
    assert _watchdog_threads(thread) == []
    assert app._shutdown_done is False


def test_failed_sequence_never_arms_watchdog_sequence_level():
    """Sequence-level pin of the Option-A contract: shutdown() raising
    (via the unwrapped latency save) must not create the watchdog thread;
    a completed shutdown must.  Complements the run()-level tests."""
    _cfg, app, objects = make({'APP': {'SHUTDOWN_WATCHDOG_TIMEOUT': 0.25}})
    app.gtk_manager = None
    with patch.object(module, 'log_snapshot'), \
            patch.object(module, 'save_latencies_to_config',
                         side_effect=RuntimeError('torn write')), \
            patch.object(module.threading, 'Thread') as thread:
        with pytest.raises(RuntimeError, match='torn write'):
            app.shutdown()
    assert _watchdog_threads(thread) == []
    assert app._shutdown_done is False

    with patch.object(module, 'log_snapshot'), \
            patch.object(module, 'save_latencies_to_config'), \
            patch.object(module.threading, 'Thread') as thread:
        app.shutdown()  # resumable retry completes and arms
    assert len(_watchdog_threads(thread)) == 1
    assert app._shutdown_done is True


def test_partial_restart_never_arms_watchdog():
    """Partial restart must never run the terminal sequence or arm the
    final-shutdown watchdog (second-pass invariant 4)."""
    _cfg, app, objects = make({'APP': {'SHUTDOWN_WATCHDOG_TIMEOUT': 0.25}})
    app.gtk_manager = None
    with patch.object(module, 'log_snapshot'), \
            patch.object(module.threading, 'Thread') as thread:
        app._handle_restart()
    assert _watchdog_threads(thread) == []
    assert app._shutdown_done is False
    app.bluetooth.stop.assert_called_once()
    app.bluetooth.start.assert_called_once()
