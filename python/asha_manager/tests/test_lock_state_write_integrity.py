"""Lock state writer integrity: a change made while a write is in flight is not
lost, and state writers never overlap.

Real ProcessLockManager over real files in tmp_path. The flush worker is not
started; the "concurrent" change is made from inside the writer's fsync, which
is the deterministic form of an update landing mid-write. No sleeps.
"""
import json
import threading
from unittest.mock import Mock, patch

import pytest
from test_configuration_rewiring import bootstrap_settings, config

from asha_manager.core import lock as module


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


@pytest.fixture
def owner(tmp_path):
    settings = bootstrap_settings('lock_settings', config({'LOCK': {'FLUSH_DELAY': 0}}))
    with patch.object(module.atexit, 'register'):
        manager = module.ProcessLockManager(str(tmp_path / 'asha.lock'), str(tmp_path / 'asha.state'),
                                            settings, Mock())
    manager._held = True          # held, without a flush worker racing the test
    return manager


def on_disk(owner):
    with open(owner._state_path, encoding='utf-8') as f:
        return json.load(f)


def during_file_fsync(action):
    """Patch lock.os.fsync so `action` runs once, while the state tmp file is
    being fsynced (after the snapshot, before the write completes)."""
    real = module.os.fsync
    done = []

    def fsync(fd):
        if not done:
            done.append(True)
            action()
        return real(fd)
    return patch.object(module.os, 'fsync', fsync)


@pytest.mark.parametrize('change', [
    lambda o: o.add_module_id('LATE-UPDATE'),
    lambda o: o.add_loopback_id('LATE-UPDATE'),
    lambda o: o.update(module_ids=['LATE-UPDATE']),
    lambda o: o.set_latencies(77, 7),
])
def test_change_during_a_write_keeps_the_state_dirty(owner, change):
    owner._schedule_write()
    with during_file_fsync(lambda: change(owner)):
        owner._write_state()
    assert owner._dirty, 'a change made during the write must not be marked clean'
    owner._write_state()
    assert not owner._dirty
    with owner._lock_mutex:
        expected = json.loads(json.dumps(owner._data))
    assert on_disk(owner) == expected


def test_reported_repro_late_module_id_reaches_disk_and_survives_release(owner):
    owner._schedule_write()
    with during_file_fsync(lambda: owner.add_module_id('LATE-UPDATE')):
        owner._write_state()
    assert owner._data['module_ids'] == ['LATE-UPDATE']
    assert on_disk(owner)['module_ids'] == []            # the in-flight snapshot
    assert owner._dirty
    owner.release(remove_state=False)                     # release writes because the state is still dirty
    assert on_disk(owner)['module_ids'] == ['LATE-UPDATE']


def test_a_write_with_no_concurrent_change_clears_dirty(owner):
    owner.add_module_id('m1')
    owner._write_state()
    assert not owner._dirty
    assert on_disk(owner)['module_ids'] == ['m1']


def test_every_dirtying_path_advances_the_write_sequence(owner):
    assert owner._persistence_settings.mark_restart_flag      # LOCK.MARK_RESTART_FLAG default
    seq = owner._write_seq
    owner._schedule_write()
    assert owner._write_seq == seq + 1 and owner._dirty
    owner._write_state()
    owner.mark_restart()
    assert owner._write_seq == seq + 2
    assert on_disk(owner)['restarting'] is True and not owner._dirty


def test_acquire_marks_the_initial_state_through_the_sequence(tmp_path):
    settings = bootstrap_settings('lock_settings', config({'LOCK': {'FLUSH_DELAY': 0}}))
    with patch.object(module.atexit, 'register'):
        manager = module.ProcessLockManager(str(tmp_path / 'a.lock'), str(tmp_path / 'a.state'), settings, Mock())
    assert manager.acquire()
    try:
        assert manager._write_seq >= 1
        assert on_disk(manager)['pid'] == manager._data['pid']
    finally:
        manager.release()


def test_the_writer_holds_the_io_lock_across_tmp_write_and_replace(owner):
    seen = []
    real_replace = module.os.replace

    def replace(src, dst):
        seen.append(('replace', owner._io_lock.locked()))
        return real_replace(src, dst)
    owner._schedule_write()
    with during_file_fsync(lambda: seen.append(('fsync', not owner._io_lock.acquire(blocking=False)))), \
            patch.object(module.os, 'replace', replace):
        owner._write_state()
    assert seen == [('fsync', True), ('replace', True)]
    assert not owner._io_lock.locked()


def test_a_second_writer_waits_for_the_first_instead_of_sharing_the_tmp_file(owner):
    """Flush worker vs release()/mark_restart(): both use the same tmp path."""
    events, second_started = [], threading.Event()
    real_open, real_replace = open, module.os.replace

    def tracking_open(path, *args, **kwargs):
        if str(path) == owner._state_path + owner._state_tmp_suffix:
            events.append(('open', threading.current_thread().name))
        return real_open(path, *args, **kwargs)

    def tracking_replace(src, dst):
        events.append(('replace', threading.current_thread().name))
        return real_replace(src, dst)

    second = threading.Thread(target=owner._write_state, name='second')

    def start_second_writer():
        owner.add_module_id('from-second')
        second.start()
        second_started.set()
        # Bounded wait for the second writer to (wrongly) reach the tmp file.
        # With serialized writers it cannot, so this simply elapses.
        second.join(timeout=0.5)

    owner._schedule_write()
    with during_file_fsync(start_second_writer), patch('builtins.open', tracking_open), \
            patch.object(module.os, 'replace', tracking_replace):
        owner._write_state()
        assert second_started.is_set()
        second.join(timeout=10)
    assert not second.is_alive()
    main = threading.current_thread().name
    assert events == [('open', main), ('replace', main), ('open', 'second'), ('replace', 'second')]
    owner.logger.error.assert_not_called()
    assert on_disk(owner)['module_ids'] == ['from-second'] and not owner._dirty


def test_a_failed_write_backs_off_outside_the_io_lock_and_stays_dirty(owner):
    owner._schedule_write()
    sleeps = []
    with patch('builtins.open', side_effect=OSError('injected')), \
            patch.object(module.time, 'sleep', side_effect=lambda d: sleeps.append((d, owner._io_lock.locked()))):
        owner._write_state()
    assert sleeps == [(owner._flush_delay, False)]
    assert owner._dirty
    owner.logger.error.assert_called_once()
    assert owner.logger.error.call_args.args[0] == "State write failed: %s"

