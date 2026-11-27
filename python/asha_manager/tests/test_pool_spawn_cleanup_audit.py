"""Concurrency and cleanup audit of BluetoothctlPool.start() (sandbox, test doubles).

Every spawned child must end up either in the pool or closed exactly once.  The children here are
doubles that count close() calls; no real bluetoothctl is involved, so this audits the pool's own
bookkeeping, not BlueZ behaviour.  See docs/PERF_STARTUP_RESTART_2026-10.md.
"""
import threading
import time
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.bluetoothctl import pool as pool_module
from test_configuration_rewiring import bootstrap_settings, config


def build(max_workers, extra=None):
    values = {'BTP': {'MAX_WORKERS': max_workers}, 'DBUS': {'AGENT': False}}
    values.update(extra or {})
    cfg = config(values)
    with patch.object(pool_module, 'PersistentProcess'):
        return pool_module.BluetoothctlPool(bootstrap_settings('pool_settings', cfg), cfg, Mock())


class Children:
    """Factory for counted child doubles, optionally failing on chosen creation numbers."""

    def __init__(self, fail_on=(), exc=OSError('bluetoothctl missing'), delay=0.0):
        self.fail_on, self.exc, self.delay = set(fail_on), exc, delay
        self.made, self.lock, self.count = [], threading.Lock(), 0

    def __call__(self, *args, **kwargs):
        with self.lock:
            self.count += 1
            number = self.count
        if self.delay:
            time.sleep(self.delay)
        if number in self.fail_on:
            raise self.exc
        child = Mock(name=f'child{number}')
        with self.lock:
            self.made.append(child)
        return child

    def closed_once(self, child):
        return child.close.call_count == 1


def test_a_failure_in_a_later_wave_closes_every_child_from_the_earlier_waves():
    pool = build(20)
    children = Children(fail_on={13})                       # waves are 8 + 8 + 4: the second wave fails
    with patch.object(pool_module, 'PersistentProcess', side_effect=children):
        with pytest.raises(OSError):
            pool.start()
    assert children.made and all(children.closed_once(c) for c in children.made)
    assert len(pool._pool) == 0


def test_base_exceptions_are_cleaned_up_and_propagate():
    for exc in (KeyboardInterrupt(), SystemExit(3)):
        pool = build(4)
        children = Children(fail_on={2}, exc=exc)
        with patch.object(pool_module, 'PersistentProcess', side_effect=children):
            with pytest.raises(type(exc)):
                pool.start()
        assert all(children.closed_once(c) for c in children.made), type(exc).__name__
        assert len(pool._pool) == 0


def test_a_successful_start_leaves_every_child_in_the_pool_and_none_closed():
    pool = build(5)
    children = Children()
    with patch.object(pool_module, 'PersistentProcess', side_effect=children):
        pool.start()
    assert sorted(id(c) for c in pool._pool) == sorted(id(c) for c in children.made)
    assert not any(c.close.called for c in children.made)


def test_close_all_issued_during_a_running_start_waits_and_then_closes_everything():
    pool = build(4)
    children = Children(delay=0.1)
    with patch.object(pool_module, 'PersistentProcess', side_effect=children):
        starter = threading.Thread(target=pool.start)
        starter.start()
        time.sleep(0.03)                                    # start() is inside its spawn wave, holding the lock
        pool.close_all(permanent=True)
        starter.join(5)
    assert len(children.made) == 4
    assert all(children.closed_once(c) for c in children.made) and len(pool._pool) == 0


def test_start_after_a_permanent_close_spawns_nothing():
    """A shutdown that wins the race against the startup start() must not leave children in a closed pool."""
    pool = build(3)
    pool.close_all(permanent=True)
    children = Children()
    with patch.object(pool_module, 'PersistentProcess', side_effect=children):
        pool.start()
    assert children.made == [] and len(pool._pool) == 0


def test_start_after_a_partial_close_still_refills_the_pool():
    """close_all(permanent=False) is the partial-restart path: the pool must be refillable afterwards."""
    pool = build(3)
    first = Children()
    with patch.object(pool_module, 'PersistentProcess', side_effect=first):
        pool.start()
    pool.close_all(permanent=False)
    assert all(first.closed_once(c) for c in first.made) and len(pool._pool) == 0
    second = Children()
    with patch.object(pool_module, 'PersistentProcess', side_effect=second):
        pool.start()
    assert len(second.made) == 3 and len(pool._pool) == 3


def test_a_close_that_wins_the_race_against_a_concurrent_start_leaves_no_open_child():
    """Both interleavings of close_all(permanent=True) and start() end with every spawned child closed."""
    for close_first in (True, False):
        pool = build(4)
        children = Children(delay=0.05)
        with patch.object(pool_module, 'PersistentProcess', side_effect=children):
            starter = threading.Thread(target=pool.start)
            if close_first:
                pool.close_all(permanent=True)
                starter.start()
            else:
                starter.start()
                time.sleep(0.02)                            # start() is inside its spawn wave
                pool.close_all(permanent=True)
            starter.join(5)
        assert all(children.closed_once(c) for c in children.made), f'close_first={close_first}'
        assert len(pool._pool) == 0, f'close_first={close_first}'


@pytest.mark.parametrize('daemon', [True, False])
def test_spawn_helper_threads_follow_the_configured_daemon_policy(daemon):
    pool = build(3, {'APP': {'USE_DAEMON_THREADS': daemon}})
    seen, real = [], threading.Thread

    def factory(*args, **kwargs):
        seen.append(kwargs.get('daemon'))
        return real(*args, **kwargs)

    with patch.object(pool_module.threading, 'Thread', side_effect=factory):
        with patch.object(pool_module, 'PersistentProcess', side_effect=Children()):
            pool.start()
    assert seen == [daemon, daemon]                         # 3 children: the caller builds one, 2 helpers


def test_each_wave_never_exceeds_the_cap_and_all_children_are_created():
    pool = build(19)
    inside, peak, lock = [0], [0], threading.Lock()

    def child(*args, **kwargs):
        with lock:
            inside[0] += 1
            peak[0] = max(peak[0], inside[0])
        time.sleep(0.02)
        with lock:
            inside[0] -= 1
        return Mock()

    with patch.object(pool_module, 'PersistentProcess', side_effect=child):
        pool.start()
    assert len(pool._pool) == 19 and peak[0] == pool_module.BluetoothctlPool._SPAWN_PARALLELISM
