"""Startup and ASHA-restart timing without hardware (see docs/PERF_STARTUP_RESTART_2026-10.md).

Builds a throw-away workspace with

* a fake ASHA sink (prints a line, then sleeps) so the real AshaProcessManager start()/terminate()
  can be timed against a real child process on a pty, and
* a stub ``bluetoothctl`` (prints a banner, keeps stdout open, logs every spawn) so the real service
  construction, bluetoothctl pool and single-instance lock can be exercised,

then prints what each step costs.  It measures the Python side only: the real sink's exit/init time and
BlueZ/PipeWire behaviour need the device.  Run from the project root:

    python asha_manager/tests/probes/startup_restart_timing.py
"""
import os
import shutil
import signal
import statistics
import sys
import tempfile
import time
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[3]
WORK = Path(tempfile.mkdtemp(prefix='asha-timing-'))
SPAWN_LOG = WORK / 'bluetoothctl_spawns.log'
(WORK / 'bin').mkdir()
(WORK / 'bin' / 'bluetoothctl').write_text(
    '#!/bin/sh\n'
    f'echo "$$" >> "{SPAWN_LOG}"\n'
    "printf 'Waiting to connect to bluetoothd...\\n[bluetooth]# [NEW] Controller 00:11:22:33:44:55 host\\n[bluetooth]# '\n"
    'exec sleep 600\n')
(WORK / 'fake_sink').write_text('#!/bin/sh\necho "Starting..."\nexec sleep 300\n')
for name in ('bin/bluetoothctl', 'fake_sink'):
    (WORK / name).chmod(0o755)
os.environ.update(PATH=f"{WORK / 'bin'}{os.pathsep}{os.environ['PATH']}", HOME=str(WORK),
                  XDG_RUNTIME_DIR=str(WORK / 'run'), XDG_CONFIG_HOME=str(WORK / 'cfg'),
                  XDG_DATA_HOME=str(WORK / 'data'), XDG_STATE_HOME=str(WORK / 'state'))
(WORK / 'run').mkdir()
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'asha_manager' / 'tests'))

from asha_manager.app.application import Application  # noqa: E402
from asha_manager.cli import build_cli_parser  # noqa: E402
from asha_manager.process import asha  # noqa: E402
from test_configuration_rewiring import bootstrap_settings, config  # noqa: E402


def stats(values):
    return f'median {statistics.median(values) * 1000:6.0f} ms  (min {min(values) * 1000:.0f}, max {max(values) * 1000:.0f})'


def spawned():
    return len(SPAWN_LOG.read_text().split()) if SPAWN_LOG.exists() else 0


def sink_manager(values=None):
    with patch.dict('os.environ', {}, clear=True):
        owner = asha.AshaProcessManager(bootstrap_settings('process_settings', config({'ASHA': values or {}})), Mock())
    owner._target_path = str(WORK / 'fake_sink')
    owner._auto_build = lambda: True
    return owner


def restart_cycle(label, values, runs=3):
    starts, stops = [], []
    for _ in range(runs):
        owner = sink_manager(values)
        t = time.perf_counter()
        handle = owner.start()
        starts.append(time.perf_counter() - t)
        assert handle, 'fake sink failed to start'
        t = time.perf_counter()
        owner.terminate(*handle)
        stops.append(time.perf_counter() - t)
    print(f'{label}\n    start()      {stats(starts)}\n    terminate()  {stats(stops)}\n'
          f'    restart      {stats([a + b for a, b in zip(starts, stops)])}')


def new_app():
    args = build_cli_parser().parse_args(['--no-gtk-ui', '--primary-device', 'Left', '--secondary-device', 'Right'])
    return Application(args)


def main():
    print('== ASHA sink: process-manager part of a restart (fake sink on a pty) ==')
    restart_cycle('default config (no ready marker: blind STARTUP_DELAY wait)', {})
    restart_cycle("ASHA.STARTUP_READY_MARKER='Starting' (event-driven wait)", {'STARTUP_READY_MARKER': 'Starting'})

    print('\n== Startup: Application() construction ==')
    first = spawned()
    times = []
    for _ in range(3):
        t = time.perf_counter()
        app = new_app()
        times.append(time.perf_counter() - t)
    print(f'Application()   {stats(times)}   bluetoothctl children spawned: {spawned() - first}')

    pool = app.services.get('bluetooth').backend.pool
    concurrent, serial = [], []
    for _ in range(5):
        t = time.perf_counter()
        pool.start()
        concurrent.append(time.perf_counter() - t)
        while pool._pool:
            pool._pool.popleft().close()
        t = time.perf_counter()
        for _ in range(pool._max):
            pool._pool.append(pool._new_process())
        serial.append(time.perf_counter() - t)
        while pool._pool:
            pool._pool.popleft().close()
    print(f'pool of {pool._max}, pool.start() (concurrent)   {stats(concurrent)}')
    print(f'pool of {pool._max}, one after another (old)     {stats(serial)}')

    print('\n== Second instance (single-instance lock already held) ==')
    assert app.services.get('lock').acquire()
    before = spawned()
    t = time.perf_counter()
    second = new_app()
    built = time.perf_counter() - t
    t = time.perf_counter()
    code = second.run()
    print(f'Application() {built * 1000:.0f} ms, run() -> exit code {code} after {(time.perf_counter() - t) * 1000:.0f} ms, '
          f'bluetoothctl children spawned: {spawned() - before}')
    app.services.get('lock').release()


if __name__ == '__main__':
    try:
        main()
    finally:
        if SPAWN_LOG.exists():
            for pid in SPAWN_LOG.read_text().split():
                try:
                    os.kill(int(pid), signal.SIGKILL)
                except (OSError, ValueError):
                    pass
        shutil.rmtree(WORK, ignore_errors=True)
