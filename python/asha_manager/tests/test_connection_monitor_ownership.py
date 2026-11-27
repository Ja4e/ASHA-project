"""Owned-worker interleavings with fake workers and controlled cancellation."""
import threading
from unittest.mock import Mock,patch
import pytest
from asha_manager.bluetooth import connection_monitor as module
from test_connection_monitor_profiles import make, MAC

class Worker:
    def __init__(self, target=None, args=(), daemon=True):
        self.target=target;self.args=args;self.daemon=daemon
        self.alive=False;self.joins=[];self.on_join=None
    def start(self):self.alive=True
    def is_alive(self):return self.alive
    def join(self,timeout=None):
        self.joins.append(timeout)
        if self.on_join:self.on_join()


def test_duplicate_start_does_not_clear_stop_or_create_another_worker():
    _,m=make()
    with patch.object(module.threading,'Thread',side_effect=Worker) as factory:
        assert m.start() is True
        worker=m._thread;event=m._stop;event.set()
        assert m.start() is False
        assert m._thread is worker and m._stop is event and event.is_set()
    assert factory.call_count==1 and worker.args==(event,) and worker.daemon is True


@pytest.mark.parametrize('budget',[0.,.17])
def test_timeout_retains_worker_and_captured_join_budget_then_allows_restart(budget):
    cfg,m=make({'JOIN_TIMEOUT':budget})
    cfg._loader._file_data['MONITOR']['JOIN_TIMEOUT']=99.
    with patch.object(module.threading,'Thread',side_effect=Worker):
        assert m.start() is True
        old=m._thread;event=m._stop
        assert m.stop() is False and m._thread is old
        assert old.joins==[budget] and event.is_set()
        m.logger.warning.assert_called_once()
        assert m.start() is False
        old.alive=False
        assert m.stop() is True and m._thread is None
        assert m.start() is True
        assert m._thread is not old and m._stop is not event
        assert not m._stop.is_set() and event.is_set()


def test_stop_before_start_and_repeated_finished_stop_are_idempotent():
    _,m=make()
    assert m.stop() is True and m.stop() is True
    with patch.object(module.threading,'Thread',side_effect=Worker):
        assert m.start() is True
        m._thread.alive=False
        assert m.stop() is True and m._thread is None
        assert m.stop() is True


def test_self_stop_never_joins_and_keeps_owned_registration():
    _,m=make();worker=Worker();worker.alive=True;m._thread=worker
    with patch.object(module.threading,'current_thread',return_value=worker):
        assert m.stop() is False
    assert m._stop.is_set() and m._thread is worker and worker.joins==[]


def test_join_outside_lock_and_old_stop_cannot_erase_replacement():
    _,m=make()
    with patch.object(module.threading,'Thread',side_effect=Worker):
        m.start();old=m._thread;old_event=m._stop
        def during_join():
            assert m._lifecycle_lock.acquire(blocking=False)
            m._lifecycle_lock.release()
            old.alive=False
            assert m.start() is True
        old.on_join=during_join
        assert m.stop() is True  # status applies to captured worker only
        assert m._thread is not old and m._thread.is_alive()
        assert old_event.is_set() and not m._stop.is_set()


@pytest.mark.parametrize('alive_after_failure',[False,True])
def test_start_failure_cancels_and_retains_only_live_worker(alive_after_failure):
    _,m=make();worker=Worker()
    def fail():worker.alive=alive_after_failure;raise RuntimeError('start failed')
    worker.start=fail
    with patch.object(module.threading,'Thread',return_value=worker):
        with pytest.raises(RuntimeError,match='start failed'):m.start()
    assert m._stop.is_set()
    assert m._thread is (worker if alive_after_failure else None)
    with patch.object(module.threading,'Thread',side_effect=Worker):
        assert m.start() is (not alive_after_failure)


def test_thread_constructor_failure_does_not_replace_existing_event():
    _,m=make();old=m._stop
    with patch.object(module.threading,'Thread',side_effect=RuntimeError('allocation')):
        with pytest.raises(RuntimeError):m.start()
    assert m._stop is old and m._thread is None


def test_join_failure_keeps_cancelled_worker_owned_and_propagates():
    _,m=make();worker=Worker();worker.alive=True;m._thread=worker
    worker.join=Mock(side_effect=RuntimeError('join failed'))
    with pytest.raises(RuntimeError,match='join failed'):m.stop()
    assert m._thread is worker and m._stop.is_set()


def test_old_loop_never_uses_replacement_event():
    _,m=make();old=threading.Event();old.set();m._stop=threading.Event()
    m._loop(old)
    m.backend.is_connected.assert_not_called();m.device_manager.list_connected.assert_not_called()
    assert not m._stop.is_set()


@pytest.mark.parametrize('result',[False,True])
def test_stop_from_status_callback_is_self_safe_and_prevents_removal_publication(result):
    _,m=make({'LOSS_CONFIRMATION_CHECKS':4});worker=Worker();worker.alive=True;m._thread=worker
    old=m._stop
    def read(mac):
        assert m.stop() is False
        return result
    m.backend.is_connected.side_effect=read
    with patch.object(module.threading,'current_thread',return_value=worker):m._loop(old)
    assert worker.joins==[] and old.is_set()
    m.backend.is_connected.assert_called_once_with(MAC)
    m.device_manager.remove.assert_not_called();m.event_bus.publish.assert_not_called()
    assert not m._last_check


@pytest.mark.parametrize('active,timeout',[(True,.13),(False,.27)])
def test_explicit_worker_event_receives_captured_wait_and_owns_cancellation(active,timeout):
    cfg,m=make({'ACTIVE_SLEEP':.13,'IDLE_SLEEP':.27},active=active)
    old=threading.Event();replacement=threading.Event();m._stop=replacement
    m.backend.is_connected.return_value=True
    cfg._loader._file_data['MONITOR'].update(ACTIVE_SLEEP=7.,IDLE_SLEEP=8.)
    def finish(seconds):old.set();return True
    with patch.object(old,'wait',side_effect=finish) as wait,patch.object(replacement,'wait') as wrong_wait:
        m._loop(old)
    wait.assert_called_once_with(timeout);wrong_wait.assert_not_called()
    assert old.is_set() and not replacement.is_set()

