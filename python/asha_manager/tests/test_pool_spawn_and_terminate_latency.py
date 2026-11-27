"""Startup/restart latency fixes (see docs/PERF_STARTUP_RESTART_2026-10.md).

* ASHA terminate(): the sink is an unreaped direct child, so ``kill(pid, 0)`` kept succeeding on the
  zombie and the probe loop always burned its whole window (2 s by default).  It now waits on the child.
* bluetoothctl pool: children are no longer spawned (and drained) in the constructor, which runs before
  the single-instance lock; ``start()`` creates them concurrently.
"""
import os
import pty
import subprocess
import threading
import time
from unittest.mock import Mock, patch

import psutil
import pytest

from asha_manager.bluetooth.bluetoothctl import pool as pool_module
from asha_manager.process import asha
from test_configuration_rewiring import bootstrap_settings, config


# ----------------------------------------------------------------- terminate()
def _manager(values=None):
    with patch.dict('os.environ', {}, clear=True):
        cfg = config({'ASHA': values or {}})
        return asha.AshaProcessManager(bootstrap_settings('process_settings', cfg), Mock())


def _spawn(owner, argv):
    master, slave = pty.openpty()
    proc = subprocess.Popen(argv, start_new_session=True, stdin=slave, stdout=slave, stderr=slave, close_fds=True)
    os.close(slave)
    with owner._terminate_lock:
        owner._owned_groups.add(proc.pid)
    time.sleep(0.05)
    return proc, master


def _live_group_members(pgid):
    """Processes still alive in the group (a killed-but-unreaped zombie does not count)."""
    live = []
    for p in psutil.process_iter():
        try:
            if os.getpgid(p.pid) == pgid and p.status() != psutil.STATUS_ZOMBIE:
                live.append(p.pid)
        except (OSError, psutil.Error):
            continue
    return live


def _wait_until(predicate, timeout=2.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.02)
    return predicate()


def test_terminate_returns_when_the_child_exits_instead_of_waiting_out_the_probe_window():
    owner = _manager()                                   # default window: 10 x 0.2 s
    proc, master = _spawn(owner, ['sleep', '300'])
    started = time.perf_counter()
    owner.terminate(proc.pid, proc, master, True)
    elapsed = time.perf_counter() - started
    assert proc.returncode is not None                   # reaped, not left as a zombie
    assert elapsed < 0.8, f'terminate() took {elapsed:.2f}s for a child that exits on SIGTERM'
    assert proc.pid not in owner._owned_groups and not owner._terminate_events


def test_terminate_still_escalates_to_sigkill_for_a_group_member_that_ignores_sigterm():
    owner = _manager({'KILL_RETRY_COUNT': 3, 'KILL_POLL_INTERVAL': 0.05})
    # Leader exits on SIGTERM; its child ignores it and keeps the process group alive.
    proc, master = _spawn(owner, ['sh', '-c', '(trap "" TERM; exec sleep 300) & wait'])
    time.sleep(0.2)                                      # let the grandchild install its trap
    started = time.perf_counter()
    owner.terminate(proc.pid, proc, master, True)
    elapsed = time.perf_counter() - started
    assert _wait_until(lambda: not _live_group_members(proc.pid)), 'the SIGKILL escalation must reach the group'
    assert 0.1 <= elapsed < 1.5, 'must wait out the probe budget (not spin) and then escalate'


def test_pause_or_reap_is_a_plain_sleep_for_an_already_reaped_or_non_popen_child():
    with patch.object(asha.time, 'sleep') as sleep:
        asha.AshaProcessManager._pause_or_reap(Mock(returncode=0), 0.07)
        asha.AshaProcessManager._pause_or_reap(Mock(), 0.07)
    assert [c.args[0] for c in sleep.call_args_list] == [0.07, 0.07]


# ------------------------------------------------------------------------ pool
def _pool(max_workers):
    cfg = config({'BTP': {'MAX_WORKERS': max_workers}, 'DBUS': {'AGENT': False}})
    settings = bootstrap_settings('pool_settings', cfg)
    with patch.object(pool_module, 'PersistentProcess') as spawn:
        pool = pool_module.BluetoothctlPool(settings, cfg, Mock())
    return pool, spawn


def test_construction_spawns_nothing_even_without_the_agent():
    pool, spawn = _pool(3)
    spawn.assert_not_called()
    assert len(pool._pool) == 0


def test_start_creates_the_children_concurrently():
    pool, _ = _pool(4)
    inside, peak, lock = [0], [0], threading.Lock()
    barrier = threading.Barrier(4, timeout=5)             # only passes if all four run at the same time

    def slow_child(*args, **kwargs):
        with lock:
            inside[0] += 1
            peak[0] = max(peak[0], inside[0])
        barrier.wait()
        with lock:
            inside[0] -= 1
        return Mock()

    with patch.object(pool_module, 'PersistentProcess', side_effect=slow_child):
        pool.start()
    assert peak[0] == 4 and len(pool._pool) == 4


def test_start_fills_only_the_missing_children():
    pool, _ = _pool(3)
    pool._pool.append(Mock())
    with patch.object(pool_module, 'PersistentProcess', side_effect=lambda *a, **k: Mock()) as spawn:
        pool.start()
    assert spawn.call_count == 2 and len(pool._pool) == 3


def test_start_closes_already_created_children_and_raises_when_one_fails():
    pool, _ = _pool(3)
    made = []

    def child(*args, **kwargs):
        if len(made) == 1:
            raise OSError('bluetoothctl missing')
        made.append(Mock())
        return made[-1]

    with patch.object(pool_module, 'PersistentProcess', side_effect=child):
        with pytest.raises(OSError):
            pool.start()
    assert made and all(m.close.called for m in made)
    assert len(pool._pool) == 0


def test_spawn_parallelism_is_bounded():
    pool, _ = _pool(20)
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
    assert len(pool._pool) == 20 and peak[0] <= pool_module.BluetoothctlPool._SPAWN_PARALLELISM
