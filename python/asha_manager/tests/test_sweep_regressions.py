"""Regression tests for defects found by the code sweep.

One behavior per test; each fails on the pre-fix code:

* lock release removes the state file and the lock file while the lock is still
  held (releasing first let a new instance have its fresh state file deleted),
* a persistently failing state write logs one ERROR and one recovery line
  instead of an ERROR on every flush retry,
* the GTK thread body cannot leave ``_running`` stuck True when building the
  Gtk.Application fails, and logs the failure,
* GATT readback bookkeeping after the read cannot vanish into the discarded
  future,
* the no-D-Bus ``DBusBackend`` stub has the real constructor signature,
* the audio combiner reports real booleans from ``is_running()``/``health()``,
* personal config variants (config1.json, ...) are git-ignored and the CI gate
  rejects them while allowing config.example.json.
"""
import fcntl
import os
import re
import subprocess
import sys
import textwrap
import threading
import types
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest
from test_configuration_rewiring import bootstrap_settings, config

from asha_manager.core import lock as lock_module

REPO = Path(__file__).resolve().parents[2]


# ------------------------------------------------------------------- lock

@pytest.fixture
def owner(tmp_path):
    settings = bootstrap_settings('lock_settings', config({'LOCK': {'FLUSH_DELAY': 0}}))
    with patch.dict('os.environ', {}, clear=True), patch.object(lock_module.atexit, 'register'):
        manager = lock_module.ProcessLockManager(str(tmp_path / 'asha.lock'),
                                                 str(tmp_path / 'asha.state'), settings, Mock())
    manager._held = True          # held, without a flush worker running
    return manager


def test_release_removes_state_then_lock_file_before_unlocking(owner):
    fd = os.open(owner._lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    owner._lock_fd = fd
    Path(owner._state_path).write_text('{}', encoding='utf-8')
    events = []
    real_remove, real_flock, real_close = os.remove, fcntl.flock, os.close

    def remove(path, *a, **k):
        events.append(('remove', os.path.basename(path)))
        return real_remove(path, *a, **k)

    def flock(f, op):
        events.append(('flock', op))
        return real_flock(f, op)

    def close(f):
        events.append(('close', f))
        return real_close(f)

    with patch.object(lock_module.os, 'remove', remove), \
            patch.object(lock_module.fcntl, 'flock', flock), \
            patch.object(lock_module.os, 'close', close):
        owner.release(remove_state=True)
    assert events == [('remove', 'asha.state'), ('remove', 'asha.lock'),
                      ('flock', fcntl.LOCK_UN), ('close', fd)]
    assert not os.path.exists(owner._lock_path) and not os.path.exists(owner._state_path)
    assert owner._lock_fd is None and not owner._held


def test_release_keeping_state_still_removes_only_the_lock_file_before_unlocking(owner):
    fd = os.open(owner._lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    owner._lock_fd = fd
    Path(owner._state_path).write_text('{}', encoding='utf-8')
    events = []
    real_remove, real_flock = os.remove, fcntl.flock
    with patch.object(lock_module.os, 'remove',
                      lambda p, *a, **k: (events.append(('remove', os.path.basename(p))),
                                          real_remove(p, *a, **k))[1]), \
            patch.object(lock_module.fcntl, 'flock',
                         lambda f, op: (events.append(('flock', op)), real_flock(f, op))[1]):
        owner.release(remove_state=False)
    assert events == [('remove', 'asha.lock'), ('flock', fcntl.LOCK_UN)]
    assert os.path.exists(owner._state_path)


def test_persistent_state_write_failure_logs_one_error_then_recovery(owner):
    owner._schedule_write()
    with patch('builtins.open', side_effect=OSError('disk full')), \
            patch.object(lock_module.time, 'sleep'):
        for _ in range(5):
            owner._write_state()
            assert owner._dirty                      # still pending: it will be retried
    assert owner.logger.error.call_count == 1
    assert owner.logger.error.call_args.args[0] == 'State write failed: %s'
    assert owner.logger.debug.call_count == 4        # the four repeats
    owner.logger.info.assert_not_called()
    # the disk comes back: one recovery line, and the next failure streak is
    # reported at ERROR again
    owner._write_state()
    assert not owner._dirty and Path(owner._state_path).exists()
    assert owner.logger.info.call_count == 1
    assert owner._state_write_failing is False
    owner._schedule_write()
    with patch('builtins.open', side_effect=OSError('disk full again')), \
            patch.object(lock_module.time, 'sleep'):
        owner._write_state()
    assert owner.logger.error.call_count == 2


# -------------------------------------------------------------------- GTK

def _ui_without_construction():
    from asha_manager.gui import gtk_manager
    ui = gtk_manager.GtkUIManager.__new__(gtk_manager.GtkUIManager)
    ui.logger = Mock()
    ui._application_id = 'org.example.Test'
    ui.coordinates_dbus = False
    ui._context_ready = threading.Event()
    ui._window_ready = threading.Event()
    ui._running = False
    ui._stop_requested = False
    ui._window = object()
    ui._gtk_app = None
    return gtk_manager, ui


def test_gtk_thread_failure_while_building_the_application_is_logged_and_cleaned_up():
    gtk_manager, ui = _ui_without_construction()
    gtk = Mock()
    gtk.Application.side_effect = RuntimeError('no display')
    with patch.object(gtk_manager, 'Gtk', gtk, create=True):
        ui._gtk_main()                       # must not raise out of the thread body
    assert ui._running is False              # not stuck True with no thread behind it
    assert ui._window is None and ui._gtk_app is None
    assert ui._window_ready.is_set() and not ui._context_ready.is_set()
    ui.logger.exception.assert_called_once()


def test_gtk_thread_failure_in_run_is_logged_too():
    gtk_manager, ui = _ui_without_construction()
    gtk = Mock()
    gtk.Application.return_value.run.side_effect = RuntimeError('main loop died')
    with patch.object(gtk_manager, 'Gtk', gtk, create=True):
        ui._gtk_main()
    assert ui._running is False and ui._gtk_app is None
    ui.logger.exception.assert_called_once()


def test_gtk_latency_event_without_asha_latency_is_ignored():
    gtk_manager, ui = _ui_without_construction()
    ui.runtime = Mock()
    ui._on_latency_event(SimpleNamespace(asha_latency=None, bt_latency=5))
    ui.runtime.get_latencies.assert_not_called()


# ---------------------------------------------------------- GATT readback

def _readback(read=lambda mac, uuid, timeout: b'\x07'):
    from asha_manager.bluetooth.gatt_readback import GattReadbackController, ReadbackRow
    from asha_manager.config.defaults import DEFAULTS
    from asha_manager.config.loader import ConfigLoader, ConfigResolver
    from asha_manager.core.event_bus import EventBus
    cfg = ConfigResolver(ConfigLoader({}, file_data={}), DEFAULTS)
    backend = SimpleNamespace(read_characteristic=read)
    bus = EventBus()
    published = []
    bus.subscribe('GattReadbackUpdated', lambda e: published.append(e.rows))
    ctl = GattReadbackController(cfg, backend, SimpleNamespace(list_connected=lambda: []), bus, Mock())
    ctl._ready = ctl._visible = True
    ctl._seen['AA'] = 1
    row = ReadbackRow(1, 'AA', 'Aid', '1234', 'reading', backend='dbus')
    return ctl, row, published


def test_readback_still_publishes_the_row_when_the_outcome_report_fails():
    ctl, row, published = _readback()
    try:
        with patch('asha_manager.bluetooth.gatt_readback.report', side_effect=RuntimeError('bus down')):
            ctl._read(row)                   # must not raise into the discarded future
        assert published and published[-1][0].value == b'\x07' and published[-1][0].state == 'obtained'
        ctl.logger.exception.assert_called_once()
    finally:
        ctl.shutdown()


def test_readback_logs_a_publish_failure_instead_of_losing_it():
    ctl, row, _ = _readback()
    try:
        with patch.object(ctl, '_publish', side_effect=RuntimeError('subscriber exploded')):
            ctl._read(row)
        ctl.logger.exception.assert_called_once()
    finally:
        ctl.shutdown()


def test_readback_unaffected_when_nothing_fails():
    ctl, row, published = _readback()
    try:
        ctl._read(row)
        assert published[-1][0].value == b'\x07'
        ctl.logger.exception.assert_not_called()
    finally:
        ctl.shutdown()


# ----------------------------------------------------------------- D-Bus

def test_no_dbus_backend_stub_has_the_real_constructor_signature():
    """With the dbus module unavailable, constructing the stub with the real
    class's arguments must give the explicit RuntimeError, not a TypeError."""
    code = textwrap.dedent('''
        import sys
        sys.modules["dbus"] = None            # make "import dbus" raise ImportError
        for name in list(sys.modules):
            if name.startswith(("dbus.", "gi", "asha_manager")):
                del sys.modules[name]
        from asha_manager.bluetooth.backend import dbus as backend
        assert backend.HAS_DBUS is False, "dbus should be unavailable in this probe"
        try:
            backend.DBusBackend(object(), {}, object(), external_context=True, thread_settings=None)
        except RuntimeError as exc:
            print("RuntimeError:", exc)
        except TypeError as exc:
            print("TypeError:", exc)
            raise SystemExit(3)
        else:
            raise SystemExit(4)
    ''')
    proc = subprocess.run([sys.executable, '-B', '-c', code], cwd=REPO, capture_output=True,
                          text=True, timeout=60)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert 'RuntimeError: D-Bus backend not available' in proc.stdout


# -------------------------------------------------------- audio combiner

def _combiner(running, starting, thread):
    from asha_manager.audio.combiner import AudioCombinerManager
    c = AudioCombinerManager.__new__(AudioCombinerManager)
    c._lock = threading.Lock()
    c._running, c._starting, c._thread, c._stopping = running, starting, thread, False
    c.comb = types.SimpleNamespace(module_id=None)
    return c


@pytest.mark.parametrize('running,starting', [(False, False), (True, False), (False, True), (True, True)])
@pytest.mark.parametrize('thread', [None, 'dead', 'alive'])
def test_combiner_is_running_and_health_return_real_booleans(running, starting, thread):
    worker = None
    if thread == 'dead':
        worker = SimpleNamespace(is_alive=lambda: False)
    elif thread == 'alive':
        worker = SimpleNamespace(is_alive=lambda: True)
    c = _combiner(running, starting, worker)
    assert isinstance(c.is_running(), bool)
    assert c.is_running() is bool((running or starting) and thread == 'alive')
    health = c.health()
    assert isinstance(health['monitor_running'], bool)
    assert health['monitor_running'] is bool(running and thread == 'alive')


# --------------------------------------------- personal config file hygiene

def _require_repo_file(*parts):
    """Skip (not crash) when the repo metadata file is not part of this checkout.

    ``.gitignore`` and ``.github/`` are not shipped in source bundles or
    sdists, so a bundle-only tree legitimately lacks them.
    """
    path = REPO.joinpath(*parts)
    if not path.is_file():
        pytest.skip('%s is not present in this tree (repo metadata not shipped)' % '/'.join(parts))
    return path


def _git_check_ignore(name, tmp_path):
    _require_repo_file('.gitignore')
    subprocess.run(['git', 'init', '-q'], cwd=tmp_path, check=True)
    (tmp_path / '.gitignore').write_text((REPO / '.gitignore').read_text(encoding='utf-8'), encoding='utf-8')
    (tmp_path / name).write_text('{}', encoding='utf-8')
    return subprocess.run(['git', 'check-ignore', '-q', name], cwd=tmp_path).returncode == 0


@pytest.mark.skipif(subprocess.run(['git', '--version'], capture_output=True).returncode != 0,
                    reason='git not available')
@pytest.mark.parametrize('name,ignored', [('config.json', True), ('config1.json', True),
                                          ('config.local.json', True),
                                          ('config.example.json', False)])
def test_personal_config_variants_are_gitignored_but_the_example_is_not(name, ignored, tmp_path):
    assert _git_check_ignore(name, tmp_path) is ignored


def _ci_gate_pattern():
    text = _require_repo_file('.github', 'workflows', 'ci.yml').read_text(encoding='utf-8')
    match = re.search(r"git ls-files \| grep -E '([^']+)' \| grep -Ev '([^']+)' \| grep -q \.", text)
    assert match, 'CI gate for personal config files not found'
    return re.compile(match.group(1)), re.compile(match.group(2))


@pytest.mark.parametrize('path,rejected', [
    ('config.json', True), ('config1.json', True), ('sub/config.local.json', True),
    ('config.example.json', False), ('sub/config.example.json', False),
    ('asha_manager/config/defaults.py', False), ('wiki/config.md', False),
])
def test_ci_gate_rejects_personal_config_files_and_allows_the_example(path, rejected):
    candidate, allowed = _ci_gate_pattern()
    assert bool(candidate.search(path) and not allowed.search(path)) is rejected


# ------------------------------------------------- SessionConfig.save safety

def _session():
    from asha_manager.config.session_config import SessionConfig
    return SessionConfig(config())


@pytest.mark.parametrize('content', ['{"AUDIO": {', 'not json at all', '[1, 2, 3]', '"a string"', '5'])
def test_session_save_never_overwrites_a_config_it_could_not_read_as_an_object(tmp_path, content):
    path = tmp_path / 'config.json'
    path.write_text(content, encoding='utf-8')
    session = _session()
    session.set('AUDIO.LAT1', 99)
    with pytest.raises(ValueError, match='not overwriting'):
        session.save(str(path))
    assert path.read_text(encoding='utf-8') == content          # byte-identical
    assert not (tmp_path / 'config.json.tmp').exists()


def test_session_save_does_not_swallow_a_read_error(tmp_path):
    path = tmp_path / 'config.json'
    path.write_text('{"AUDIO": {"LAT2": 7}}', encoding='utf-8')
    session = _session()
    session.set('AUDIO.LAT1', 99)
    real_open = open

    def unreadable_config(file, mode='r', *args, **kwargs):
        # Only the READ of the existing config fails; a swallowed read error
        # would let the save carry on and replace the file.
        if str(file) == str(path) and 'r' in mode:
            raise PermissionError('unreadable')
        return real_open(file, mode, *args, **kwargs)

    with patch('builtins.open', unreadable_config), pytest.raises(PermissionError):
        session.save(str(path))
    assert not (tmp_path / 'config.json.tmp').exists()
    assert path.read_text(encoding='utf-8') == '{"AUDIO": {"LAT2": 7}}'


@pytest.mark.parametrize('content', ['', '  \n'])
def test_session_save_starts_fresh_from_an_empty_file(tmp_path, content):
    import json
    path = tmp_path / 'config.json'
    path.write_text(content, encoding='utf-8')
    session = _session()
    session.set('AUDIO.LAT1', 99)
    session.save(str(path))
    assert json.loads(path.read_text(encoding='utf-8')) == {'AUDIO': {'LATENCY': {'LAT1': 99}}}


def test_session_save_still_merges_into_a_valid_config(tmp_path):
    import json
    path = tmp_path / 'config.json'
    path.write_text('{"AUDIO": {"LAT1": 50, "LAT2": 7}, "APP": {"X": 1}}', encoding='utf-8')
    session = _session()
    session.set('AUDIO.LAT1', 99)
    session.save(str(path))
    assert json.loads(path.read_text(encoding='utf-8')) == {'AUDIO': {'LATENCY': {'LAT1': 99}, 'LAT2': 7}, 'APP': {'X': 1}}   # LAT1 moved to its canonical path; untouched LAT2 stays


# ------------------------------------------- state temp file is created private

def test_state_temp_file_is_not_written_through_a_planted_symlink(owner, tmp_path):
    victim = tmp_path / 'victim.txt'
    victim.write_text('precious', encoding='utf-8')
    os.symlink(victim, owner._state_path + owner._state_tmp_suffix)
    owner._schedule_write()
    owner._write_state()
    assert victim.read_text(encoding='utf-8') == 'precious'      # not truncated or overwritten
    assert owner._dirty and owner._state_write_failing           # refused, and reported
    owner.logger.error.assert_called_once()


def test_state_temp_file_is_created_with_the_configured_mode_not_the_umask_default(owner):
    owner._schedule_write()
    old_umask = os.umask(0)
    try:
        with patch.object(lock_module.os, 'chmod'):                # only the creation mode counts here
            owner._write_state()
    finally:
        os.umask(old_umask)
    assert not owner._dirty
    assert (os.stat(owner._state_path).st_mode & 0o777) == owner._perms_int


# ------------------------------------- state serialization failure back-off

def test_state_serialization_failure_backs_off_and_logs_once_instead_of_spinning(owner):
    """json.dumps failing used to return straight to the flush worker, which saw the
    state still dirty and retried at once: a hot loop logging a traceback each pass."""
    owner._data['bad'] = object()                       # not JSON serializable
    owner._schedule_write()
    sleeps, done = [], threading.Event()

    def sleep(seconds):
        sleeps.append(seconds)
        if len(sleeps) >= 3:
            owner._held = False                         # let the worker finish
            done.set()

    worker = threading.Thread(target=owner._flush_worker, daemon=True)
    with patch.object(lock_module.time, 'sleep', sleep):
        worker.start()
        done.wait(timeout=5)
        owner._held = False                             # old code never sleeps: stop it anyway
        with owner._lock_mutex:
            owner._cv.notify_all()
        worker.join(timeout=5)
    assert not worker.is_alive()
    assert len(sleeps) >= 3 and set(sleeps) == {owner._flush_delay}
    assert owner.logger.error.call_count == 1
    assert owner.logger.error.call_args.args[0] == 'State serialization failed: %s'
    assert owner._dirty and owner._state_write_failing


def test_state_serialization_recovers_once_the_data_is_valid_again(owner):
    owner._data['bad'] = object()
    owner._schedule_write()
    with patch.object(lock_module.time, 'sleep'):
        owner._write_state()
    assert owner._state_write_failing
    del owner._data['bad']
    owner._write_state()
    assert not owner._dirty and not owner._state_write_failing
    owner.logger.info.assert_called_once()


def test_state_write_failure_streak_is_instance_owned(tmp_path):
    """MAINT-005: one manager's write-failure streak must not alter another
    manager's failure state or logging.  The flag used to live as a class
    attribute (read via instance fallback); it is now initialized per
    instance in __init__, so no class-level default remains and two
    managers never share streak state."""
    settings = bootstrap_settings('lock_settings', config({'LOCK': {'FLUSH_DELAY': 0}}))

    def make_owner(name):
        with patch.dict('os.environ', {}, clear=True), patch.object(lock_module.atexit, 'register'):
            manager = lock_module.ProcessLockManager(str(tmp_path / f'{name}.lock'),
                                                     str(tmp_path / f'{name}.state'),
                                                     settings, Mock())
        manager._held = True
        return manager

    first, second = make_owner('a'), make_owner('b')
    assert '_state_write_failing' not in lock_module.ProcessLockManager.__dict__
    first._data['bad'] = object()
    first._schedule_write()
    with patch.object(lock_module.time, 'sleep'):
        first._write_state()
    assert first._state_write_failing
    # the other instance neither observes nor inherits the streak...
    assert second._state_write_failing is False
    second.logger.error.assert_not_called()
    # ...and its OWN first failure is still reported at ERROR, not demoted
    second._data['bad'] = object()
    second._schedule_write()
    with patch.object(lock_module.time, 'sleep'):
        second._write_state()
    second.logger.error.assert_called_once()
    assert second.logger.error.call_args.args[0] == 'State serialization failed: %s'


# ------------------------------------------ reconnect timeout cancels its future

def test_reconnect_timeout_cancels_the_cross_thread_future():
    from concurrent.futures import TimeoutError as FutTimeoutError

    from test_reconnect_operation_profile import make
    _, _settings, reconnect = make({'TOTAL_TIMEOUT': .8})
    reconnect._use_async = True
    reconnect._async_manager = Mock()
    future = Mock()
    future.result.side_effect = FutTimeoutError()

    def submit(coro):
        coro.close()                                    # never awaited by the fake loop
        return future

    reconnect._async_manager.run_coroutine_threadsafe.side_effect = submit
    assert reconnect._reconnect_via_bluetoothctl('AA:BB:CC:DD:EE:FF', 2) is False
    future.cancel.assert_called_once_with()
    assert reconnect._inflight_futs == {}


# ----------------------------- the production bluetoothctl-connect subprocess path

def _connector(argv, kill_wait=0.5):
    from asha_manager.bluetooth import connector as connector_module
    conn = object.__new__(connector_module.BluetoothConnector)
    conn.logger = Mock()
    conn._bt_cmd, conn._connect_cmd = list(argv), 'connect'
    conn._procs_lock = threading.Lock()
    conn._connect_procs = {}
    conn._connect_proc_kill_wait = kill_wait
    return connector_module, conn


class _RecordingPopen:
    def __init__(self, real):
        self.real, self.procs = real, []

    def __call__(self, *a, **k):
        proc = self.real(*a, **k)
        self.procs.append(proc)
        return proc


def test_popen_connect_returns_the_client_output_and_forgets_the_process():
    _module, conn = _connector(['sh', '-c', 'echo "$1 $2"', 'sh'])
    assert conn._popen_connect('AA:BB', timeout=10) == 'connect AA:BB\n'
    assert conn._connect_procs == {}


def test_popen_connect_missing_client_binary_returns_none():
    _module, conn = _connector(['/nonexistent/bluetoothctl'])
    assert conn._popen_connect('AA:BB', timeout=10) is None
    assert conn._connect_procs == {}


def test_popen_connect_timeout_kills_the_client_and_closes_its_pipe():
    module, conn = _connector(['sh', '-c', 'exec sleep 30', 'sh'])     # exec: no grandchild keeps the pipe open
    recorder = _RecordingPopen(module.subprocess.Popen)
    with patch.object(module.subprocess, 'Popen', recorder):
        assert conn._popen_connect('AA:BB', timeout=0.3) is None
    (proc,) = recorder.procs
    assert proc.returncode is not None                  # reaped, not left as a zombie
    assert proc.stdout.closed                           # pipe closed, not left to GC
    assert conn._connect_procs == {}


# ------------------------------- D-Bus backend: trust_and_pair reports the real outcome

@pytest.mark.parametrize('pair_result,expected', [(True, True), (None, True), (False, False)])
def test_dbus_backend_trust_and_pair_does_not_report_a_declined_pair_as_success(pair_result, expected):
    from asha_manager.bluetooth.backend import dbus as dbus_module
    if not dbus_module.HAS_DBUS:
        pytest.skip('python-dbus not available')
    backend = object.__new__(dbus_module.DBusBackend)
    backend.logger = Mock()
    backend._proxy = Mock()
    backend._proxy.pair_device.return_value = pair_result
    assert backend.trust_and_pair('AA:BB:CC:DD:EE:FF', timeout=3) is expected
    backend._proxy.trust_device.assert_called_once_with('AA:BB:CC:DD:EE:FF')
    backend._proxy.pair_device.assert_called_once_with('AA:BB:CC:DD:EE:FF', timeout=3)


def test_dbus_backend_trust_and_pair_failure_is_false_not_an_exception():
    from asha_manager.bluetooth.backend import dbus as dbus_module
    if not dbus_module.HAS_DBUS:
        pytest.skip('python-dbus not available')
    backend = object.__new__(dbus_module.DBusBackend)
    backend.logger = Mock()
    backend._proxy = Mock()
    backend._proxy.pair_device.side_effect = RuntimeError('no Device1 object')
    assert backend.trust_and_pair('AA:BB:CC:DD:EE:FF') is False
    backend.logger.warning.assert_called_once()


# ------------------------------- DeviceManager and runtime state change together

class _RecordingRuntime:
    def __init__(self, slow_remove=0.0):
        self.ops, self.slow_remove = [], slow_remove
        self._lock = threading.RLock()

    def upsert_device(self, mac, **kwargs):
        self.ops.append(('upsert', mac))

    def remove_device(self, mac):
        import time
        time.sleep(self.slow_remove)
        self.ops.append(('remove', mac))


def test_a_device_re_added_during_remove_is_not_erased_from_runtime_state():
    """remove() used to update the runtime AFTER releasing the table lock, so a
    reconnect of the same mac in between had its runtime entry deleted."""
    import time

    from asha_manager.process.device_manager import DeviceManager
    runtime = _RecordingRuntime(slow_remove=0.3)
    manager = DeviceManager(config(), Mock(), Mock(), runtime)
    manager.add('AA:BB:CC:DD:EE:FF', 'Aid', 'primary', '0x80')
    runtime.ops.clear()
    remover = threading.Thread(target=manager.remove, args=('AA:BB:CC:DD:EE:FF',))

    def reconnect():
        time.sleep(0.05)                     # lands while remove() is still working
        manager.add('AA:BB:CC:DD:EE:FF', 'Aid', 'primary', '0x80')

    adder = threading.Thread(target=reconnect)
    remover.start()
    adder.start()
    remover.join(10)
    adder.join(10)
    assert runtime.ops == [('remove', 'AA:BB:CC:DD:EE:FF'), ('upsert', 'AA:BB:CC:DD:EE:FF')]
    assert manager.is_connected('AA:BB:CC:DD:EE:FF') and manager.primary_count() == 1


def test_clear_all_removes_every_device_from_runtime_state():
    from asha_manager.core.state import RuntimeState
    from asha_manager.process.device_manager import DeviceManager
    runtime = RuntimeState()
    manager = DeviceManager(config(), Mock(), Mock(), runtime)
    manager.add('AA:00:00:00:00:01', 'Left', 'primary', '0x80')
    manager.add('AA:00:00:00:00:02', 'Right', 'secondary', '0x80')
    manager.clear_all()
    assert runtime.devices == {} and manager.total() == 0
    assert manager.primary_count() == 0 and manager.secondary_count() == 0


# --------------------------- the connector's attempt guard is not stolen on success

def test_success_path_does_not_release_the_attempt_guard_another_worker_took():
    """The success path releases the guard before publishing DeviceConnected (the
    publish can block for seconds).  If the device then dropped and a rediscovery
    took the guard for the same mac, this call's final release freed THAT guard,
    letting a third attempt run alongside it."""
    import unittest

    from test_connect_dedup_and_trace import (
        MAC, NAME, SUCCESS_OUTPUT, _make_connector, _ScriptedBackend)
    from test_connect_failure_cooldown import _hermetic_dbus_reader

    from asha_manager.bluetooth import connector as connector_mod
    from asha_manager.process import cached_cmd as real_cached_cmd
    case = unittest.TestCase()
    case.addCleanup(setattr, connector_mod, 'cached_cmd', real_cached_cmd)
    case.addCleanup(_hermetic_dbus_reader())
    backend = _ScriptedBackend(connect_script=[SUCCESS_OUTPUT], info_script=['Connected: yes'])
    conn, mgr, _logger = _make_connector(backend)
    case.addCleanup(mgr.stop)
    case.addCleanup(conn.close)
    taken_by_other = []

    def publish(event):
        # runs inside the success path, after its early release of the guard
        # (the post-connect tail publishes other events later; ignore those)
        if type(event).__name__ == 'DeviceConnected':
            taken_by_other.append(conn._try_acquire_attempt(MAC))

    conn.event_bus = SimpleNamespace(publish=publish)
    try:
        assert conn.handle_device_found(MAC, NAME) is True
        assert taken_by_other == [True]                 # the other worker did get the guard
        assert MAC in conn._connection_attempts         # ...and still holds it
    finally:
        case.doCleanups()


# --------------------------------- ASHA monitor start(): one critical section

def test_a_start_that_loses_the_race_leaves_the_wake_pipe_and_stop_flag_alone():
    """Two start() calls can both pass the cheap pre-check.  The loser used to
    recreate the wake pipe (closing the descriptors the winner's reader selects on,
    which kills that reader) and clear the stop flag before noticing it had lost."""
    from test_gatt_trigger_session import _make_monitor
    monitor, _logger = _make_monitor()
    runtime = monitor.runtime
    runtime.asha_handle = (4242, SimpleNamespace(), -1, False)
    live = threading.Thread(target=threading.Event().wait, daemon=True)
    live.start()
    reads = []

    class _Registered:
        """_reader_thread as seen by the two checks: empty at the cheap
        pre-check, already taken by the winner at the authoritative one."""

        def __get__(self, obj, objtype=None):
            reads.append(1)
            return None if len(reads) == 1 else live

        def __set__(self, obj, value):
            raise AssertionError('the losing start() must not register a reader')

    type(monitor)._reader_thread = _Registered()
    pipes = []
    monitor._create_wake_pipe = lambda: pipes.append(1)
    monitor._reader_stop.set()
    try:
        monitor.start()
    finally:
        del type(monitor)._reader_thread
    assert pipes == []                                   # the live reader's pipe was not replaced
    assert monitor._reader_stop.is_set()                 # nor its stop flag cleared


# ------------- enable_bluetooth: its private connection must never exit the process

def _fake_dbus_for_startup(bus):
    props = Mock()
    props.GetAll.return_value = {'Powered': True, 'PowerState': 'on'}
    return SimpleNamespace(SystemBus=Mock(return_value=bus), Interface=Mock(return_value=props), Boolean=bool)


def test_enable_bluetooth_disables_exit_on_disconnect_before_using_and_closing_its_private_bus():
    """A bus connection exits the process (libdbus _exit(1)) when its Disconnected
    message is dispatched, and closing the private connection queues exactly that
    message: if a GLib main loop in the same process dispatches it, the whole
    application dies silently with status 1 (seen as a flaky native runner)."""
    from asha_manager.bluetooth.startup import enable_bluetooth
    order = []
    bus = Mock()
    bus.set_exit_on_disconnect.side_effect = lambda value: order.append(('set_exit_on_disconnect', value))
    bus.get_object.side_effect = lambda *a, **k: order.append(('get_object',)) or Mock()
    bus.close.side_effect = lambda: order.append(('close',))
    cfg = SimpleNamespace(get=lambda key, typ, default: default)
    with patch.dict('sys.modules', {'dbus': _fake_dbus_for_startup(bus)}), \
            patch('asha_manager.bluetooth.startup.ensure_bluetooth_service'), \
            patch('asha_manager.bluetooth.startup.rfkill_state', return_value=[]), \
            patch('asha_manager.bluetooth.startup._setup_if_authorized'):
        enable_bluetooth(cfg, report=Mock())
    assert order[0] == ('set_exit_on_disconnect', False)
    assert order.index(('close',)) > order.index(('get_object',)) > 0


def test_enable_bluetooth_tolerates_a_python_dbus_without_set_exit_on_disconnect():
    from asha_manager.bluetooth.startup import enable_bluetooth

    class OldBus:
        closed = False

        def get_object(self, *a, **k):
            return Mock()

        def close(self):
            self.closed = True

    bus = OldBus()
    cfg = SimpleNamespace(get=lambda key, typ, default: default)
    with patch.dict('sys.modules', {'dbus': _fake_dbus_for_startup(bus)}), \
            patch('asha_manager.bluetooth.startup.ensure_bluetooth_service'), \
            patch('asha_manager.bluetooth.startup.rfkill_state', return_value=[]), \
            patch('asha_manager.bluetooth.startup._setup_if_authorized'):
        enable_bluetooth(cfg, report=Mock())
    assert bus.closed


# ------------- scanner: a dispatch that loses the race with stop() must not stay QUEUED

def test_dispatch_racing_a_pool_shutdown_leaves_the_mac_redispatchable():
    from test_scanner_dispatch_state import MAC, NAME, _FakePool, _make_scanner

    from asha_manager.bluetooth.connect_trace import CANCELLED, QUEUED, ConnectTracer
    tracer = ConnectTracer(Mock())
    scanner = _make_scanner(tracer, lambda mac: False)
    scanner._connect_pool = Mock()
    scanner._connect_pool.submit.side_effect = RuntimeError('cannot schedule new futures after shutdown')
    scanner._maybe_dispatch(MAC, NAME)
    assert tracer.get_state(MAC) == CANCELLED            # not stuck QUEUED
    assert MAC not in scanner._processed                 # and re-armed, as before
    # the next scanner session (new pool) takes the rediscovery straight away
    pool = _FakePool()
    scanner._connect_pool = pool
    scanner._maybe_dispatch(MAC, NAME)
    assert tracer.get_state(MAC) == QUEUED and MAC in scanner._processed
    assert len(pool.submitted) == 1


# ------------- reconnect: cancelling a worker interrupts the D-Bus retry wait

def test_cancelling_a_dbus_reconnect_does_not_wait_out_the_retry_delays():
    import time

    from test_reconnect_operation_profile import make
    _, _settings, reconnect = make({'TOTAL_TIMEOUT': .8})
    reconnect._use_dbus = True
    reconnect._retry_delay = 20.0                         # retries x delay = 60 s if not interrupted
    attempts = []
    reconnect.backend = SimpleNamespace(_proxy=object(), is_connected=lambda mac: False,
                                        connect=lambda mac: attempts.append(mac) or False)
    stop, result = threading.Event(), []

    def worker():
        reconnect._tls.stop = stop                        # what _worker publishes for its thread
        result.append(reconnect._reconnect_via_dbus('AA:BB:CC:DD:EE:FF', 3))

    thread = threading.Thread(target=worker, daemon=True)
    started = time.monotonic()
    thread.start()
    time.sleep(.2)
    assert thread.is_alive() and len(attempts) == 1       # inside the first retry wait
    stop.set()
    thread.join(5)
    assert not thread.is_alive() and result == [False]
    assert time.monotonic() - started < 5                 # not 40+ seconds
    assert len(attempts) == 1                             # and no further connect after the cancel


def test_dbus_reconnect_without_a_worker_keeps_its_plain_sleep_between_retries():
    from unittest.mock import call

    from test_reconnect_operation_profile import make
    _, _settings, reconnect = make({})
    reconnect._use_dbus = True
    reconnect._retry_delay = 7.0
    reconnect.backend = SimpleNamespace(_proxy=object(), connect=lambda mac: False, is_connected=lambda mac: False)
    with patch('asha_manager.bluetooth.reconnect.time.sleep') as sleep:
        assert reconnect._reconnect_via_dbus('AA:BB:CC:DD:EE:FF', 2) is False
    assert sleep.call_args_list == [call(7.0), call(7.0)]


# ---------- enable_bluetooth: its private connection is never attached to a main loop

def test_enable_bluetooth_private_bus_is_created_without_a_main_loop():
    """Attached to the process default GLib loop, the connection would be freed here
    while that loop's thread can still dispatch it (valgrind: use-after-free in
    libdbus, seen as a rare heap-corruption abort of the native runner)."""
    from asha_manager.bluetooth.startup import enable_bluetooth
    null_loop = object()
    bus = Mock()
    fake = _fake_dbus_for_startup(bus)
    fake.mainloop = SimpleNamespace(NULL_MAIN_LOOP=null_loop)
    cfg = SimpleNamespace(get=lambda key, typ, default: default)
    with patch.dict('sys.modules', {'dbus': fake}), \
            patch('asha_manager.bluetooth.startup.ensure_bluetooth_service'), \
            patch('asha_manager.bluetooth.startup.rfkill_state', return_value=[]), \
            patch('asha_manager.bluetooth.startup._setup_if_authorized'):
        enable_bluetooth(cfg, report=Mock())
    fake.SystemBus.assert_called_once_with(private=True, mainloop=null_loop)


def test_enable_bluetooth_without_a_null_main_loop_constant_keeps_the_plain_call():
    from asha_manager.bluetooth.startup import enable_bluetooth
    bus = Mock()
    fake = _fake_dbus_for_startup(bus)
    cfg = SimpleNamespace(get=lambda key, typ, default: default)
    with patch.dict('sys.modules', {'dbus': fake}), \
            patch('asha_manager.bluetooth.startup.ensure_bluetooth_service'), \
            patch('asha_manager.bluetooth.startup.rfkill_state', return_value=[]), \
            patch('asha_manager.bluetooth.startup._setup_if_authorized'):
        enable_bluetooth(cfg, report=Mock())
    fake.SystemBus.assert_called_once_with(private=True)


def test_the_real_python_dbus_exposes_the_null_main_loop_constant():
    dbus = pytest.importorskip('dbus')
    assert getattr(dbus.mainloop, 'NULL_MAIN_LOOP', None) is not None


# --------------------- GATT write: the options argument is a typed empty a{sv}

def test_python_dbus_cannot_marshal_a_bare_empty_dict_but_can_a_typed_one():
    """The root cause, without a bus: a bare {} has no guessable signature.
    Runs in a clean interpreter: other tests leave a fake ``dbus`` in sys.modules."""
    proc = subprocess.run([sys.executable, '-B', '-c', textwrap.dedent('''
        import sys
        try:
            import dbus, dbus.lowlevel
        except ImportError:
            raise SystemExit(77)
        message = dbus.lowlevel.MethodCallMessage("org.example", "/x", "org.example.I", "M")
        try:
            message.append({})
        except ValueError as exc:
            assert "empty dict" in str(exc), exc
        else:
            raise SystemExit("a bare {} was accepted")
        message.append(dbus.Dictionary({}, signature="sv"))
        assert message.get_signature() == "a{sv}", message.get_signature()
    ''')], cwd=REPO, capture_output=True, text=True, timeout=60)
    if proc.returncode == 77:
        pytest.skip('python-dbus not available')
    assert proc.returncode == 0, proc.stdout + proc.stderr


def test_gatt_write_passes_a_typed_empty_options_dictionary():
    """WriteValue(..., {}) failed with "Unable to guess signature from an empty
    dict" whenever python-dbus had no introspection data for the characteristic
    (native runner: ~3 in 10 runs), so the write was never sent."""
    from asha_manager.bluetooth.backend import dbus as backend
    if not backend.HAS_DBUS:
        pytest.skip('python-dbus not available')
    dbus = backend.dbus          # the module the backend itself uses (sys.modules may hold a fake)
    iface = Mock()
    real = object.__new__(backend.BluezDBusInterface)
    real.bus = Mock()
    real._trace_iface = lambda obj, name: iface
    real._iface = lambda key: 'org.bluez.GattCharacteristic1'
    real._write_gatt_value('/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0001/char0002', bytearray(b'\x07'))
    payload, options = iface.WriteValue.call_args.args
    assert isinstance(payload, dbus.Array) and payload.signature == 'y' and list(payload) == [7]
    assert isinstance(options, dbus.Dictionary) and options.signature == 'sv' and not options


# ------------ packet loss: the first adjustment is not suppressed shortly after boot

def test_first_packet_loss_adjustment_is_not_suppressed_shortly_after_boot():
    """time.monotonic() counts from boot.  With 0.0 as the "never adjusted" timestamp, an
    application started within PL.COOLDOWN seconds of boot had its first adjustment blocked."""
    from test_packet_loss_profiles import feed, make, sample
    _, adjuster = make({'COOLDOWN': 5.0})
    assert not feed(adjuster, sample(), now=1.0)         # baseline sample
    assert feed(adjuster, sample(1), now=2.0) is True    # 2 s after "boot": allowed
    assert not feed(adjuster, sample(2), now=3.0)        # inside the cooldown: still blocked
    assert feed(adjuster, sample(3), now=8.0) is True    # after the cooldown: allowed again
