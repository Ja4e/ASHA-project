"""Inherited lock handoff: failure semantics of ProcessLockManager.acquire.

Ownership of an inherited descriptor is established only by taking the
exclusive lock on it (adoption). The contract under test:

* an adopted descriptor is either retained (acquire returns True with it) or,
  if any later adoption step fails, rolled back: a started flush worker is
  stopped and joined, ``_held``/``_lock_fd``/``_flush_thread`` are reset, the
  descriptor is unlocked and closed exactly once, and acquisition continues
  on the normal path, which is otherwise unchanged (including contention);
* a descriptor that was never adopted (unparsable, not open, another file) is
  never closed, because ownership was never established;
* ``release()`` tolerates a flush thread that was created but never started.

Everything runs against real descriptors, flocks and flush threads in a
temporary directory; only the failure itself is injected. Every thread the
lock manager creates is joined before the test ends.
"""
import fcntl
import os
import threading
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.settings import ThreadSettings
from asha_manager.core import lock as module
from test_configuration_rewiring import bootstrap_settings, config

REAL_THREAD = threading.Thread
REAL_FCNTL = fcntl.fcntl
REAL_CLOSE = os.close
REAL_OPEN = os.open
HANDOFF_WARNING = "Lock acquire: inherited lock handoff (fd %s) not adopted; acquiring normally"
FAILURES = ['cloexec', 'construct', 'start', 'announce']


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


class Harness:
    """A real lock manager plus spies on thread creation and descriptor closes."""

    def __init__(self, tmp_path, daemon, failure=None):
        # A long flush delay: a worker must be stopped by notification, never by
        # waiting out its poll interval (the join timeout stays at its default).
        cfg = config({'LOCK': {'DIR': str(tmp_path), 'FLUSH_DELAY': '30'}})
        location = bootstrap_settings('lock_location', cfg)
        self.lock_path = location.lock_path
        self.failure = failure
        self.threads = []
        self.closed = []  # (fd, inode) at close time; the inode tells lock descriptors apart
        self.logger = Mock()
        self.logger.info.side_effect = self._info
        with patch.object(module.atexit, 'register'):
            self.owner = module.ProcessLockManager(location.lock_path, location.state_path,
                                                   bootstrap_settings('lock_settings', cfg), self.logger,
                                                   ThreadSettings(use_daemon_threads=daemon))
        self.inherited = None

    # -- injected failures -------------------------------------------------
    def _info(self, msg, *args):
        if self.failure == 'announce' and msg.startswith('Lock reclaimed'):
            raise RuntimeError('log handler failed')

    def _fcntl(self, fd, cmd, arg=0):
        # One shot: after the rollback the fresh descriptor often reuses the number.
        if self.failure == 'cloexec' and fd == self.inherited and cmd == fcntl.F_SETFD:
            self.failure = 'cloexec-injected'
            raise OSError(5, 'Input/output error')
        return REAL_FCNTL(fd, cmd, arg)

    def _thread(self, *args, **kwargs):
        first = not self.threads
        if first and self.failure == 'construct':
            self.threads.append(None)
            raise RuntimeError("can't create thread object")
        thread = REAL_THREAD(*args, **kwargs)
        if first and self.failure in ('start', 'start-normal'):
            thread.start = Mock(side_effect=RuntimeError("can't start new thread"))
        self.threads.append(thread)
        return thread

    def _close(self, fd):
        try:
            inode = os.fstat(fd).st_ino
        except OSError:
            inode = None
        self.closed.append((fd, inode))
        return REAL_CLOSE(fd)

    # -- driving -------------------------------------------------------------
    def patches(self, extra_env=None):
        env = dict(extra_env or {})
        return (patch.dict('os.environ', env),
                patch.object(module.threading, 'Thread', self._thread),
                patch.object(module.fcntl, 'fcntl', self._fcntl),
                patch.object(module.os, 'close', self._close),
                patch.object(module.subprocess, 'run', side_effect=AssertionError('no cleanup expected')))

    def run(self, method, env=None):
        p = self.patches(env)
        with p[0], p[1], p[2], p[3], p[4]:
            return method()

    def acquire_with_handoff(self, fd):
        self.inherited = fd
        return self.run(self.owner.acquire, {self.owner._env_lock_fd_key: str(fd),
                                             self.owner._env_lock_path_key: self.lock_path})

    def lock_inode(self):
        return os.stat(self.lock_path).st_ino

    def lock_closes(self, inode, start=0):
        return [fd for fd, ino in self.closed[start:] if ino == inode]

    def live_threads(self):
        return [t for t in self.threads if t is not None and t.is_alive()]

    def handoff_warnings(self):
        return [c for c in self.logger.warning.call_args_list if c.args and c.args[0] == HANDOFF_WARNING]

    def shutdown_and_check(self, held):
        """Release (and the atexit hook) after any state: no error, lock free, no thread left."""
        inode = os.stat(self.lock_path).st_ino if os.path.exists(self.lock_path) else None
        start = len(self.closed)
        fd = self.owner._lock_fd
        self.run(self.owner.release)
        self.run(self.owner._atexit)
        assert not self.owner._held and self.owner._lock_fd is None
        assert self.lock_closes(inode, start) == ([fd] if held else [])
        assert self.live_threads() == []
        assert probe_can_lock(self.lock_path)


def probe_can_lock(path):
    """True if a separate open file description can take the exclusive lock."""
    probe = REAL_OPEN(path, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False
    finally:
        REAL_CLOSE(probe)


def inherited_lock(path):
    """What a restarting launcher hands over: a descriptor holding the lock."""
    fd = REAL_OPEN(path, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        REAL_CLOSE(fd)
        raise
    return fd


def fd_is_open(fd):
    try:
        os.fstat(fd)
        return True
    except OSError:
        return False


# ------------------------------------------------------------ (1) adoption
@pytest.mark.parametrize('daemon', [True, False])
def test_successful_adoption_retains_the_inherited_descriptor(tmp_path, daemon):
    h = Harness(tmp_path, daemon)
    fd = inherited_lock(h.lock_path)
    assert h.acquire_with_handoff(fd) is True
    assert h.owner._held and h.owner._lock_fd == fd
    assert REAL_FCNTL(fd, fcntl.F_GETFD) & fcntl.FD_CLOEXEC
    assert h.closed == [] or h.lock_closes(h.lock_inode()) == []
    assert [t.daemon for t in h.live_threads()] == [daemon] and h.owner._flush_thread.is_alive()
    assert h.handoff_warnings() == []
    assert any(c.args[0].startswith('Lock reclaimed') for c in h.logger.info.call_args_list)
    assert not probe_can_lock(h.lock_path)
    h.shutdown_and_check(held=True)


# ------------------------------------------- (2)-(4) failures after adoption
@pytest.mark.parametrize('daemon', [True, False])
@pytest.mark.parametrize('failure', FAILURES)
def test_failed_adoption_is_rolled_back_then_acquired_normally(tmp_path, daemon, failure):
    """cloexec: before thread creation; construct: Thread() fails; start: created,
    never started; announce: fails after the flush worker started."""
    h = Harness(tmp_path, daemon, failure)
    fd = inherited_lock(h.lock_path)
    inode = h.lock_inode()
    assert h.acquire_with_handoff(fd) is True
    # The inherited descriptor was closed exactly once, by the rollback ...
    assert h.lock_closes(inode) == [fd]
    assert len(h.handoff_warnings()) == 1 and h.handoff_warnings()[0].kwargs == {'exc_info': True}
    # ... and the normal path now owns a fresh description holding the lock.
    assert h.owner._held and h.owner._lock_fd is not None
    assert os.fstat(h.owner._lock_fd).st_ino == inode
    assert not probe_can_lock(h.lock_path)
    # Exactly one flush worker is alive: the normal path's; the adoption's is gone.
    assert h.live_threads() == [h.owner._flush_thread]
    assert h.owner._flush_thread.daemon is daemon
    if failure in ('start', 'announce'):
        assert h.threads[0] is not h.owner._flush_thread and not h.threads[0].is_alive()
    assert any(c.args[0].startswith('Lock acquired') for c in h.logger.info.call_args_list)
    h.shutdown_and_check(held=True)


@pytest.mark.parametrize('daemon', [True, False])
@pytest.mark.parametrize('failure', FAILURES)
def test_rollback_then_contention_leaves_a_consistent_unowned_manager(tmp_path, daemon, failure):
    """(7)/(8) Another instance takes the lock between rollback and normal acquisition."""
    h = Harness(tmp_path, daemon, failure)
    fd = inherited_lock(h.lock_path)
    inode = h.lock_inode()
    competitor = []
    def open_after_competitor(path, flags, mode=0o777):
        if path == h.lock_path and not competitor:
            competitor.append(inherited_lock(path))
        return REAL_OPEN(path, flags, mode)

    with patch.object(module.os, 'open', open_after_competitor):
        assert h.acquire_with_handoff(fd) is False
    try:
        assert not h.owner._held and h.owner._lock_fd is None
        assert h.lock_closes(inode)[0] == fd and len(h.lock_closes(inode)) == 2  # inherited, then fresh
        assert h.live_threads() == []
        assert not probe_can_lock(h.lock_path)  # the competitor is the only owner
        h.run(h.owner.release)
        h.run(h.owner._atexit)
        assert not probe_can_lock(h.lock_path) and os.path.exists(h.lock_path)
    finally:
        for held_by_competitor in competitor:
            REAL_CLOSE(held_by_competitor)
    assert probe_can_lock(h.lock_path)


@pytest.mark.parametrize('daemon', [True, False])
@pytest.mark.parametrize('failure', FAILURES)
def test_normal_open_failure_after_rollback_closes_the_descriptor_only_once(tmp_path, daemon, failure):
    """(7)/(8) The rollback leaves no stale ``_lock_fd`` for the normal path's cleanup to close again."""
    h = Harness(tmp_path, daemon, failure)
    fd = inherited_lock(h.lock_path)

    def refuse(path, flags, mode=0o777):
        raise PermissionError(13, 'Permission denied', path)

    with patch.object(module.os, 'open', refuse):
        assert h.acquire_with_handoff(fd) is False
    assert [closed for closed, _ in h.closed if closed == fd] == [fd]
    assert not h.owner._held and h.owner._lock_fd is None and h.live_threads() == []
    h.shutdown_and_check(held=False)


@pytest.mark.parametrize('daemon', [True, False])
@pytest.mark.parametrize('failure', FAILURES)
def test_rollback_releases_a_description_shared_with_the_launcher(tmp_path, daemon, failure):
    """Closing alone would not drop a lock whose description has another reference
    (a launcher that kept its copy); the normal path would then contend with it."""
    h = Harness(tmp_path, daemon, failure)
    fd = inherited_lock(h.lock_path)
    launcher_copy = os.dup(fd)
    try:
        assert h.acquire_with_handoff(fd) is True
        assert h.lock_closes(h.lock_inode()) == [fd]
        assert fd_is_open(launcher_copy)  # not ours: left open
        assert h.owner._held and not probe_can_lock(h.lock_path)
        h.shutdown_and_check(held=True)
    finally:
        REAL_CLOSE(launcher_copy)


# ------------------------------------------ (5)/(6) never-adopted descriptors
@pytest.mark.parametrize('daemon', [True, False])
@pytest.mark.parametrize('kind', ['unparsable', 'not-open', 'other-file'])
def test_descriptor_that_is_never_adopted_is_left_alone(tmp_path, daemon, kind):
    h = Harness(tmp_path, daemon)
    REAL_CLOSE(os.open(h.lock_path, os.O_CREAT | os.O_RDWR, 0o600))  # a handoff always has a lock file
    other = None
    if kind == 'unparsable':
        value = 'not-a-descriptor'
    elif kind == 'not-open':
        value = os.open(tmp_path / 'scratch', os.O_CREAT | os.O_RDWR, 0o600)
        REAL_CLOSE(value)
    else:
        other = value = os.open(tmp_path / 'unrelated', os.O_CREAT | os.O_RDWR, 0o600)
    try:
        h.inherited = value
        assert h.run(h.owner.acquire, {h.owner._env_lock_fd_key: str(value),
                                       h.owner._env_lock_path_key: h.lock_path}) is True
        assert h.closed == [] or all(fd != value for fd, _ in h.closed)
        assert h.owner._held and os.fstat(h.owner._lock_fd).st_ino == h.lock_inode()
        assert len(h.handoff_warnings()) == (0 if kind == 'other-file' else 1)
        if other is not None:
            assert fd_is_open(other)
        assert h.live_threads() == [h.owner._flush_thread]
        h.shutdown_and_check(held=True)
    finally:
        if other is not None:
            REAL_CLOSE(other)


# ---------------------------------------------- normal path, unstarted worker
@pytest.mark.parametrize('daemon', [True, False])
def test_release_after_a_normal_acquire_whose_worker_never_started(tmp_path, daemon):
    """Normal acquisition is unchanged (the start failure still propagates); the
    shutdown that follows no longer fails joining the never-started thread."""
    h = Harness(tmp_path, daemon, 'start-normal')
    with pytest.raises(RuntimeError, match="can't start new thread"):
        h.run(h.owner.acquire)
    assert h.owner._held and h.owner._lock_fd is not None
    assert not h.threads[0].is_alive()
    h.shutdown_and_check(held=True)

