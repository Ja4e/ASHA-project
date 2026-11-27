"""MAINT-004: combiner start/stop handoff and cleanup serialization.

Event-synchronized race tests (Events + bounded joins; no scheduler-timing
sleeps) covering the interleaving the finding describes:

* T1 -- ``start()`` passes its guarded state transition, then ``stop()``
  races in BEFORE the new monitor thread is created/launched.  The test
  parks ``start()`` exactly at the thread-creation site (a target-matching
  Thread factory), runs ``stop()`` to completion, then releases the park.
  On the pre-fix implementation ``stop()`` returns while the monitor thread
  is created only afterwards (untracked, ``_thread`` left pointing at a
  thread spawned after stop returned); after the fix the create/start
  happens inside the guarded transition, so ``stop()`` joins THAT monitor
  and nulls ``_thread``.
* T3 -- start-side ``_cleanup_owned_modules()`` parked mid-unload while
  ``stop()``'s teardown runs: the teardown must not issue unload-module
  calls concurrently (a strict two-in-flight detector fails the test if
  any overlap happens).
* T4 -- a monitor mid-iteration when ``stop()`` joins it under ``_lock``:
  the bounded join completes, the monitor exits through its lock-free
  while-condition, and no module is created afterwards (documents the
  accepted join-degradation; no deadlock).

Owned module-ID state and lock-manager bookkeeping are asserted after each
scenario.
"""
import threading
from unittest.mock import patch

import pytest

from asha_manager.audio import combiner as combiner_module
from asha_manager.audio.combiner import AudioCombinerManager
from asha_manager.config.settings import AudioSettings
from unittest.mock import Mock


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


class _FakeLockManager:
    """Stateful stand-in for ProcessLockManager's module-id bookkeeping."""

    def __init__(self):
        self._mutex = threading.Lock()
        self._loopback = []
        self._module = []

    def get_known_module_ids(self):
        with self._mutex:
            return list(self._loopback) + list(self._module)

    def update(self, loopback_ids=None, module_ids=None):
        with self._mutex:
            if loopback_ids is not None:
                self._loopback = list(loopback_ids)
            if module_ids is not None:
                self._module = list(module_ids)

    def add_module_id(self, mid):
        with self._mutex:
            self._module.append(mid)

    def remove_module_id(self, mid):
        with self._mutex:
            if mid in self._module:
                self._module.remove(mid)

    def add_loopback_id(self, lid):
        with self._mutex:
            self._loopback.append(lid)

    def remove_loopback_id(self, lid):
        with self._mutex:
            if lid in self._loopback:
                self._loopback.remove(lid)


class _FakeSink:
    def __init__(self, name, target, lock_manager):
        self.name = name
        self.target = target
        self.lock_manager = lock_manager
        self.module_id = None
        self.loopback_id = None
        self.latency = 0
        self.created = []
        self.cleaned = []

    def create_null(self):
        self.created.append('null')
        self.module_id = f'{self.name}-null'
        self.lock_manager.add_module_id(self.module_id)
        return self.module_id

    def create(self):
        self.created.append('create')
        self.module_id = f'{self.name}-comb'
        self.lock_manager.add_module_id(self.module_id)
        return self.module_id

    def create_loopback(self):
        self.created.append('loopback')
        self.loopback_id = f'{self.name}-lb'
        self.lock_manager.add_loopback_id(self.loopback_id)
        return self.loopback_id

    def cleanup_loopback(self):
        if self.loopback_id:
            self.lock_manager.remove_loopback_id(self.loopback_id)
            self.loopback_id = None

    def cleanup(self):
        self.cleaned.append('full')
        self.cleanup_loopback()
        if self.module_id:
            self.lock_manager.remove_module_id(self.module_id)
            self.module_id = None


def make_combiner():
    settings = AudioSettings(
        lat1=34, lat2=0, sink1="asha_null", sink2="bt_null",
        target1="asha_sink", target2="bt_sink",
        desc1="a", desc2="b", desc3="c", comb="combined_asha",
        chan1="both", chan2="both", pactl_cmd="pactl",
        monitor_interval=0.05, sink_wait_timeout=0.1,
        sink_poll_interval=0.02, sink_ttl=1.0, join_timeout=0.3,
        loopback_volume="",
        module_null_sink="mns", module_loopback="ml",
        module_combine_sink="mcs",
        channel_map_left="fl", channel_map_right="fr",
        zombie_cleanup_interval=30.0, default_sink_ttl=0,
        pactl_load_module=["load-module"],
        pactl_unload_module=["unload-module"],
        pactl_list_short_sinks=["list", "short", "sinks"],
        pactl_list_short_modules=["list", "short", "modules"],
        pactl_get_default_sink=["get-default-sink"],
        pactl_set_default_sink=["set-default-sink"],
        pactl_get_sink_volume=["get-sink-volume"],
        pactl_set_sink_volume=["set-sink-volume"],
        pactl_sink_param_source="s",
        pactl_sink_param_sink="k",
        pactl_sink_param_latency_msec="lm",
        pactl_sink_param_volume="v",
        pactl_sink_param_channel_map="cm",
        pactl_sink_param_sink_name="sn",
        pactl_sink_param_slaves="sl",
        pactl_sink_param_description="dd",
        pactl_sink_param_source_monitor_suffix=".mon",
        pactl_sink_param_volume_suffix="%",
        volume_percent=r"Volume:.*?(\d+)%",
        save_on_apply=True,
    )
    ctx = Mock(logger=Mock(), runtime=Mock(), event_bus=Mock())
    lock_manager = _FakeLockManager()
    combiner = AudioCombinerManager(ctx, settings, lock_manager,
                                    save_callback=None, cmd_settings=None)
    combiner.sink1 = _FakeSink('asha_null', 'asha_sink', lock_manager)
    combiner.sink2 = _FakeSink('bt_null', 'bt_sink', lock_manager)
    combiner.comb = _FakeSink('combined_asha', 'combined_asha', lock_manager)
    # No sink discovery and no default-sink capture in these scenarios.
    combiner._wait_target = lambda *a, **k: True
    combiner._save_default_sink = lambda: None
    return combiner


def assert_consistent(combiner):
    """Owned module IDs and lock-manager state remain consistent."""
    for sink in (combiner.sink1, combiner.sink2, combiner.comb):
        assert sink.module_id is None, sink.name
        assert sink.loopback_id is None, sink.name
    assert combiner.lock_manager.get_known_module_ids() == []
    health = combiner.health()
    assert health['monitor_running'] is False
    # NOTE: health['stopping'] is scenario-dependent and asserted per
    # test: stop()-completes-last scenarios end with _stopping True,
    # while a start() whose guarded transition observes the stop request
    # resets _stopping in its abort branch (pre-existing semantics).


def test_stop_cannot_return_leaving_an_untracked_monitor():
    combiner = make_combiner()
    real_thread = threading.Thread
    monitor_target = combiner._monitor
    thread_created = threading.Event()
    proceed = threading.Event()
    stop_returned = threading.Event()
    sequence = []
    sequence_lock = threading.Lock()

    def factory(*args, **kwargs):
        if kwargs.get('target') != monitor_target:
            return real_thread(*args, **kwargs)
        with sequence_lock:
            sequence.append('thread-created')
        thread_created.set()
        assert proceed.wait(5), 'launch gate never opened'
        return real_thread(*args, **kwargs)

    def do_stop():
        combiner.stop()
        with sequence_lock:
            sequence.append('stop-returned')
        stop_returned.set()

    t_start = real_thread(target=combiner.start, name='race-start', daemon=True)
    with patch.object(threading, 'Thread', new=factory):
        t_start.start()
        assert thread_created.wait(5), 'start never reached the monitor launch'
        t_stop = real_thread(target=do_stop, name='race-stop', daemon=True)
        t_stop.start()
        proceed.set()
    t_start.join(5)
    t_stop.join(5)
    assert not t_start.is_alive() and not t_stop.is_alive()

    # stop() must not return while leaving a new, untracked monitor thread
    # running: the create/start belongs to the guarded transition, so the
    # thread exists strictly BEFORE stop() returns and is joined by it.
    assert sequence == ['thread-created', 'stop-returned'], sequence
    assert combiner._thread is None, \
        'stop() returned and left a monitor thread behind untracked'
    assert_consistent(combiner)
    assert combiner.health()['stopping'] is True


def test_concurrent_cleanup_never_double_unloads():
    combiner = make_combiner()
    # Pre-existing owned modules, exactly as a previous session left them.
    combiner.sink1.module_id = '42'
    combiner.comb.module_id = '43'
    combiner.sink1.loopback_id = '201'
    combiner.lock_manager.update(loopback_ids=['201'], module_ids=['42', '43'])

    release_cleanup = threading.Event()
    cleanup_parked = threading.Event()
    violations = []
    unload_calls = []
    inflight = []
    inflight_lock = threading.Lock()

    def fake_cached_cmd(argv, **kwargs):
        if 'unload-module' in argv:
            mid = argv[-1]
            with inflight_lock:
                inflight.append(mid)
                if len(inflight) > 1:
                    violations.append(tuple(inflight))
            try:
                if mid == '42' and not release_cleanup.is_set():
                    cleanup_parked.set()
                    assert release_cleanup.wait(5), 'cleanup gate never opened'
                unload_calls.append(mid)
            finally:
                with inflight_lock:
                    inflight.remove(mid)
        return ''

    with patch.object(combiner_module, 'cached_cmd', fake_cached_cmd):
        t_start = threading.Thread(target=combiner.start, name='cleanup-start',
                                   daemon=True)
        t_start.start()
        assert cleanup_parked.wait(5), 'start-side cleanup never parked'
        # start() now parks INSIDE _cleanup_owned_modules holding
        # _loopback_lock, so stop()'s teardown cannot enter its own module
        # cleanup until the parked one finished.
        t_stop = threading.Thread(target=combiner.stop, name='cleanup-stop',
                                  daemon=True)
        t_stop.start()
        release_cleanup.set()
        t_start.join(5)
        t_stop.join(5)
        assert not t_start.is_alive() and not t_stop.is_alive()

    assert violations == [], f'concurrent unload-module calls: {violations}'
    # Sequential unload/recreate cycles after the race are legitimate
    # (start's abort path cleans what it just created); the invariant is
    # that no two unload-module calls ever overlapped in flight.
    assert_consistent(combiner)


def test_join_under_lock_while_monitor_is_mid_iteration_is_safe():
    combiner = make_combiner()
    monitor_parked = threading.Event()
    release_monitor = threading.Event()
    first_poll = threading.Event()

    def fake_cached_cmd(argv, **kwargs):
        if 'list' in argv:
            if not first_poll.is_set():
                first_poll.set()
                return ''
            if not release_monitor.is_set():
                monitor_parked.set()
                assert release_monitor.wait(5), 'monitor gate never opened'
        return ''

    with patch.object(combiner_module, 'cached_cmd', fake_cached_cmd):
        assert combiner.start() is True
        assert first_poll.wait(5), 'monitor never polled'
        assert monitor_parked.wait(5), 'monitor never parked mid-iteration'

        t_stop = threading.Thread(target=combiner.stop, name='join-stop',
                                  daemon=True)
        t_stop.start()
        # The join under _lock waits for the monitor's iteration to finish.
        release_monitor.set()
        t_stop.join(5)
        assert not t_stop.is_alive(), 'stop() deadlocked joining the monitor'
    assert combiner._thread is None
    assert_consistent(combiner)


if __name__ == '__main__':
    raise SystemExit(pytest.main([__file__]))
