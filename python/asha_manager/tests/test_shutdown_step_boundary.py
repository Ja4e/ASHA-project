"""A: a failing early shutdown step must not abort terminal shutdown.

``Application.shutdown()`` calls ``audio.begin_shutdown()``,
``bluetooth.begin_shutdown()`` and the GUI close before its protected
``services.shutdown()`` section.  An exception there used to propagate:
services were never shut down, the lock/state file was not released, the
"Application shutdown complete" line and the shutdown watchdog never ran,
and ``run()`` reported the exception as "Startup failed".

Now each of those steps has its own boundary: the real exception is logged
with its traceback and shutdown continues in the same order.  A normal
shutdown is unchanged.  Real Application with inert services (same harness
as test_application_runtime_settings).
"""
from unittest.mock import Mock, call, patch

import pytest
from test_application_runtime_settings import make

from asha_manager.app import application as module
from asha_manager.config.loader import ConfigResolver

STEP_LOG = "Shutdown step %s failed; continuing shutdown: %s"


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def _app(watchdog=0.25, gtk_coordinated=None):
    _cfg, app, objects = make({'APP': {'SHUTDOWN_WATCHDOG_TIMEOUT': watchdog}})
    order = []
    objects['audio'].begin_shutdown.side_effect = lambda: order.append('audio')
    objects['bluetooth'].begin_shutdown.side_effect = lambda: order.append('bluetooth')
    app.services.shutdown.side_effect = lambda **kw: order.append('services')
    objects['lock'].release.side_effect = lambda **kw: order.append('lock')
    if gtk_coordinated is not None:
        app.gtk_manager = Mock(coordinates_dbus=gtk_coordinated)
        app.gtk_manager.destroy.side_effect = lambda: order.append('gui')
    else:
        app.gtk_manager = None
    return app, objects, order


def _shutdown(app):
    with patch.object(module, 'save_latencies_to_config'), \
            patch.object(module, 'log_snapshot'), \
            patch.object(module.threading, 'Thread') as thread, \
            patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        app.shutdown()
    return thread


def _fail(mock_method, exc, order, label):
    def _raise(*a, **k):
        order.append(label + '!')
        raise exc
    mock_method.side_effect = _raise


def _assert_completed(test_app, objects, thread):
    test_app.services.shutdown.assert_called_once_with(logger=test_app.logger)
    objects['lock'].release.assert_called_once_with(remove_state=True)
    test_app.logger.info.assert_any_call("Application shutdown complete")
    assert thread.call_args.kwargs['name'] == 'shutdown-watchdog'
    thread.return_value.start.assert_called_once()


@pytest.mark.parametrize('failing,label,gtk,expected_order', [
    ('audio', 'audio.begin_shutdown', False,
     ['audio!', 'bluetooth', 'gui', 'services', 'lock']),
    ('bluetooth', 'bluetooth.begin_shutdown', False,
     ['audio', 'bluetooth!', 'gui', 'services', 'lock']),
    ('gui', 'GUI close', False,
     ['audio', 'bluetooth', 'gui!', 'services', 'lock']),
    # Coordinated GTK closes after services (dispatcher kept for replies).
    ('gui', 'GUI close', True,
     ['audio', 'bluetooth', 'services', 'gui!', 'lock']),
])
def test_failing_step_is_logged_and_shutdown_completes(failing, label, gtk, expected_order):
    app, objects, order = _app(gtk_coordinated=gtk)
    exc = RuntimeError('boom in ' + label)
    target = {'audio': objects['audio'].begin_shutdown,
              'bluetooth': objects['bluetooth'].begin_shutdown,
              'gui': app.gtk_manager.destroy}[failing]
    _fail(target, exc, order, failing)

    thread = _shutdown(app)

    assert order == expected_order
    app.logger.error.assert_called_once_with(STEP_LOG, label, exc, exc_info=True)
    _assert_completed(app, objects, thread)


def test_normal_shutdown_unchanged():
    app, objects, order = _app(gtk_coordinated=False)
    thread = _shutdown(app)
    assert order == ['audio', 'bluetooth', 'gui', 'services', 'lock']
    app.logger.error.assert_not_called()
    _assert_completed(app, objects, thread)


def test_shutdown_failure_after_normal_exit_is_not_reported_as_startup_failure():
    """run() -> _main_loop() -> finally shutdown(): a begin_shutdown error
    used to escape into run()'s startup handler."""
    _cfg, app, objects = make({'APP': {'EXIT_CODE_SUCCESS': 19, 'EXIT_CODE_STARTUP_FAILED': 27,
                                      'SHUTDOWN_WATCHDOG_TIMEOUT': 0.25}})
    objects['lock'].acquire.return_value = True
    objects['lock'].get_latencies.return_value = {}
    app.gtk_manager = None
    app._shutdown_requested = True  # main loop exits at once -> shutdown()
    exc = RuntimeError('begin_shutdown broke')
    objects['audio'].begin_shutdown.side_effect = exc
    with patch.object(module, 'load_latencies_from_config', return_value=(None, None)), \
            patch.object(module, 'save_latencies_to_config'), \
            patch.object(module, 'log_snapshot'), \
            patch.object(module.threading, 'Thread') as thread, \
            patch.object(ConfigResolver, 'get', side_effect=AssertionError('late lookup')):
        assert app.run() == 19
    assert call(STEP_LOG, 'audio.begin_shutdown', exc, exc_info=True) in app.logger.error.call_args_list
    assert not [c for c in app.logger.error.call_args_list if 'Startup failed' in str(c.args[0])]
    _assert_completed(app, objects, thread)

