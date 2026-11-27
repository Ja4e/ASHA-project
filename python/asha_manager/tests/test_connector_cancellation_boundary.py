"""Barrier-controlled real async submission/registration race; no sleep ordering."""
import threading
from unittest.mock import patch
import pytest
from asha_manager.bluetooth import connector as mod
from test_connect_dedup_and_trace import _make_connector, _ScriptedBackend, MAC
from test_connect_outcome_matrix import _SessionBackend

@pytest.mark.parametrize('shutdown', [True, False])
def test_shutdown_in_submission_registration_gap(shutdown):
    submitted=threading.Event(); release=threading.Event(); finished=threading.Event()
    old_cmd=mod.cached_cmd; old_reader=mod.read_device_property_bool
    conn,mgr,_=_make_connector(_ScriptedBackend(connect_script=['failure'],info_script=[]),
                               connect_max_retries=1, remove_on_timeout=True, retry_delay=.001)
    backend=_SessionBackend();conn.backend=backend;results=[];futures=[]
    original=mgr.run_coroutine_threadsafe
    def submit(self, coro):
        future=original(coro); futures.append(future)
        future.add_done_callback(lambda f:finished.set())
        submitted.set()
        assert release.wait(5)
        return future
    thread=threading.Thread(target=lambda:results.append(conn._connect_via_bluetoothctl(MAC)))
    try:
        with patch.object(type(mgr),'run_coroutine_threadsafe',submit):
            thread.start();assert submitted.wait(5)
            assert not conn._inflight_futures # shutdown cannot see this future yet
            if shutdown:conn.begin_shutdown()
            assert finished.wait(5) # False completion, not CancelledError
            assert futures[0].result() is False
            release.set();thread.join(5);assert not thread.is_alive()
        assert results==[False]
        assert backend.removed == ([] if shutdown else [MAC])
    finally:
        release.set()
        if thread.ident is not None: thread.join(5)
        conn.close();mgr.stop()
        mod.cached_cmd=old_cmd;mod.read_device_property_bool=old_reader

@pytest.mark.parametrize('reason', ['shutdown', 'obsolete', 'cancelled', 'normal'])
def test_failure_cleanup_guard_keeps_normal_removal(reason):
    from concurrent.futures import Future
    old_cmd=mod.cached_cmd;old_reader=mod.read_device_property_bool
    conn,mgr,_=_make_connector(_ScriptedBackend(connect_script=[], info_script=[]),remove_on_timeout=True)
    backend=_SessionBackend();conn.backend=backend;future=Future()
    try:
        if reason=='shutdown':conn.begin_shutdown()
        if reason=='obsolete':conn._obsolete_attempts.add(MAC.lower())
        if reason=='cancelled':future.cancel()
        conn._remove_failed_connection(MAC,future)
        assert backend.removed==([MAC] if reason=='normal' else [])
    finally:
        conn.close();mgr.stop();mod.cached_cmd=old_cmd;mod.read_device_property_bool=old_reader


# ---------------------------------------------------------------------
# In-flight registry around one async attempt, driven deterministically
# through _connect_via_bluetoothctl with a fake loop manager that hands
# back a controlled concurrent.futures.Future (the coroutine is closed,
# never run).
# ---------------------------------------------------------------------
from concurrent.futures import Future
from unittest.mock import Mock


class _HookedFuture(Future):
    """result() runs `hook` (while the attempt is registered) first."""
    def __init__(self, hook=None):
        super().__init__(); self.hook = hook; self.result_timeouts = []

    def result(self, timeout=None):
        self.result_timeouts.append(timeout)
        if self.hook: self.hook(self)
        return super().result(timeout)


class _FakeLoopManager:
    def __init__(self, future, on_submit=None):
        self.future = future; self.on_submit = on_submit

    def run_coroutine_threadsafe(self, coro):
        coro.close()
        if self.on_submit: self.on_submit()
        return self.future


def _async_connector(future, on_submit=None):
    old_cmd = mod.cached_cmd; old_reader = mod.read_device_property_bool
    conn, mgr, _ = _make_connector(_ScriptedBackend(connect_script=[], info_script=[]))
    mgr.stop()
    mod.cached_cmd = old_cmd; mod.read_device_property_bool = old_reader
    conn._async_manager = _FakeLoopManager(future, on_submit)
    conn.logger = Mock(); conn._remove_failed_connection = Mock()
    return conn


@pytest.mark.parametrize('outcome', [True, False])
def test_attempt_is_registered_by_mac_while_waiting_and_deregistered_after(outcome):
    seen = []
    def hook(fut):
        seen.append((conn._inflight_by_mac.get(MAC.lower()) is fut, fut in conn._inflight_futures))
        fut.set_result(outcome)
    future = _HookedFuture(hook); conn = _async_connector(future)
    try:
        assert conn._connect_via_bluetoothctl(MAC) is outcome
        assert seen == [(True, True)]
        assert conn._inflight_by_mac == {} and not conn._inflight_futures
        assert future.result_timeouts == [conn._connect_attempt_timeout + conn._async_timeout_buffer]
        assert conn._remove_failed_connection.call_args_list == ([] if outcome else [((MAC, future),)])
    finally:
        conn.close()


def test_deregistration_keeps_a_newer_attempt_for_the_same_mac():
    newer = Future()
    def hook(fut):
        conn._inflight_by_mac[MAC.lower()] = newer  # a later attempt took the slot
        fut.set_result(True)
    conn = _async_connector(_HookedFuture(hook))
    try:
        assert conn._connect_via_bluetoothctl(MAC) is True
        assert conn._inflight_by_mac == {MAC.lower(): newer}
    finally:
        conn.close()


def test_shutdown_between_submission_and_registration_cancels_the_future():
    future = _HookedFuture(); conn = None
    def shutdown_now(): conn.begin_shutdown()  # sees no registered future yet
    conn = _async_connector(future, on_submit=shutdown_now)
    conn._connect_attempt_timeout = 0.01; conn._async_timeout_buffer = 0.0
    try:
        assert conn._connect_via_bluetoothctl(MAC) is False
        assert future.cancelled()
        conn.logger.error.assert_not_called()
        conn._remove_failed_connection.assert_not_called()
        assert conn._inflight_by_mac == {} and not conn._inflight_futures
    finally:
        conn.close()


def test_cancelled_attempt_is_not_a_failure():
    # begin_shutdown() / suppress_obsolete_alternates() cancel the future.
    conn = _async_connector(_HookedFuture(lambda fut: fut.cancel()))
    try:
        assert conn._connect_via_bluetoothctl(MAC) is False
        conn.logger.error.assert_not_called()
        conn._remove_failed_connection.assert_not_called()
        assert any('cancelled by shutdown' in c.args[0] for c in conn.logger.debug.call_args_list)
    finally:
        conn.close()


def test_timed_out_attempt_is_removed_as_a_failure():
    future = _HookedFuture(); conn = _async_connector(future)
    conn._connect_attempt_timeout = 0.01; conn._async_timeout_buffer = 0.0
    try:
        assert conn._connect_via_bluetoothctl(MAC) is False
        conn._remove_failed_connection.assert_called_once_with(MAC, future)
        assert 'timed out after' in conn.logger.error.call_args.args[0]
        assert conn._inflight_by_mac == {} and not conn._inflight_futures
    finally:
        conn.close()

