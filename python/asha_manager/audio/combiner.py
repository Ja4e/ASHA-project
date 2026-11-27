from __future__ import annotations
from ..config.settings import (ThreadSettings, AudioTimingSettings, PactlProtocolSettings, AudioTopologySettings,
                               AudioSessionSettings, AudioCleanupSettings)

import logging
import re
import threading
import time
from typing import TYPE_CHECKING

from ..process import cached_cmd, parse_pactl_module_id


def description_property(key: str, description: str) -> str:
    """sink_properties argument carrying a description that may contain spaces.

    pactl joins module arguments with spaces and the server splits them again,
    so an unquoted "ASHA Null" failed on PulseAudio and was cut to "ASHA" on
    PipeWire. The outer double quotes survive the module-argument parser and
    the inner single quotes the property-list parser of both servers.
    AudioTopologySettings forbids quotes and backslashes in descriptions.
    """
    return f"sink_properties=\"{key}='{description}'\""


def short_sink_names(output) -> set:
    """Exact sink names (column 2) of a `pactl list short sinks` listing."""
    names = set()
    for line in (output or "").splitlines():
        parts = line.split("\t")
        if len(parts) >= 2:
            names.add(parts[1].strip())
    return names

if TYPE_CHECKING:
    from ..config.settings import AudioSettings
    from ..core.contexts import AudioContext


class Sink:
    def __init__(
        self,
        name: str,
        target: str,
        desc: str,
        channel: str,
        latency: int,
        settings: AudioSettings,
        logger,
        lock_manager,
        cmd_settings=None,
        protocol=None,
        topology=None,
        pactl_cmd=None,
    ):
        # pactl executable captured and validated once; the
        # manager passes its own.
        self._pactl_cmd = AudioCleanupSettings.check_pactl_cmd(
            pactl_cmd if pactl_cmd is not None else settings.pactl_cmd)
        # One validated pactl protocol snapshot; the manager
        # passes its own so every sink shares it.
        self._pactl = protocol if protocol is not None else PactlProtocolSettings.capture(settings)
        # Channel maps and loopback volume, same sharing.
        self._topology = topology if topology is not None else AudioTopologySettings.capture(settings)
        self.name = name
        self.target = target
        self.desc = desc
        self.channel = channel
        self.latency = latency
        self._settings = settings
        self.logger = logger
        self.lock_manager = lock_manager
        self._cmd_settings = cmd_settings
        self.loopback_id = None
        self.module_id = None
        self.orig_volume = None

    def _save_original_volume(self):
        if self.orig_volume is not None:
            return
        pactl = self._pactl_cmd
        try:
            out = cached_cmd(
                [pactl, *self._pactl.get_sink_volume, self.target],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            if out:
                vol_match = self._pactl.volume_percent.search(out)
                if vol_match:
                    self.orig_volume = vol_match.group(1)
        except Exception:
            self.logger.debug("Could not read original volume for sink %s", self.target, exc_info=True)

    def _restore_original_volume(self):
        if self.orig_volume:
            pactl = self._pactl_cmd
            vol_suffix = self._pactl.volume_suffix
            cached_cmd(
                [pactl, *self._pactl.set_sink_volume, self.target, f"{self.orig_volume}{vol_suffix}"],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )

    def create_null(self) -> str | None:
        if self.module_id:
            return self.module_id
        pactl = self._pactl_cmd
        mid = cached_cmd(
            [
                pactl,
                *self._pactl.load_module,
                self._pactl.module_null_sink,
                f"{self._pactl.param_sink_name}={self.name}",
                description_property(self._pactl.param_description, self.desc),
            ],
            ttl=0,
            cmd_settings=self._cmd_settings,
        )
        mid = parse_pactl_module_id(mid)
        if mid:
            self.module_id = mid
            self.lock_manager.add_module_id(mid)
        return mid

    def create_loopback(self) -> str | None:
        self._save_original_volume()
        pactl = self._pactl_cmd
        if self.loopback_id:
            self.lock_manager.remove_loopback_id(self.loopback_id)
            cached_cmd(
                [pactl, *self._pactl.unload_module, self.loopback_id],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
        mapping = ""
        if self.channel == "left":
            mapping = f"{self._pactl.param_channel_map}={self._topology.channel_map_left}"
        elif self.channel == "right":
            mapping = f"{self._pactl.param_channel_map}={self._topology.channel_map_right}"
        cmd = [
            pactl,
            *self._pactl.load_module,
            self._pactl.module_loopback,
            (
                f"{self._pactl.param_source}="
                f"{self.name}"
                f"{self._pactl.source_monitor_suffix}"
            ),
            f"{self._pactl.param_sink}={self.target}",
            f"{self._pactl.param_latency_msec}={self.latency}",
        ]
        # Empty LOOPBACK_VOLUME (the default) omits the argument: PulseAudio's
        # module-loopback and newer PipeWire reject an unknown 'volume' key.
        if self._topology.loopback_volume:
            cmd.append(f"{self._pactl.param_volume}={self._topology.loopback_volume}")
        if mapping:
            cmd.append(mapping)
        lid = parse_pactl_module_id(cached_cmd(cmd,
                ttl=0, cmd_settings=self._cmd_settings))
        if lid:
            self.loopback_id = lid
            self.lock_manager.add_loopback_id(lid)
        return lid

    def cleanup_loopback(self):
        if self.loopback_id:
            pactl = self._pactl_cmd
            self.lock_manager.remove_loopback_id(self.loopback_id)
            cached_cmd(
                [pactl, *self._pactl.unload_module, self.loopback_id],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            self.loopback_id = None

    def cleanup(self):
        self.cleanup_loopback()
        if self.module_id:
            pactl = self._pactl_cmd
            cached_cmd(
                [pactl, *self._pactl.unload_module, self.module_id],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            self.lock_manager.remove_module_id(self.module_id)
            self.module_id = None
        self._restore_original_volume()


class CombinedSink:
    def __init__(
        self,
        name: str,
        slaves: list[str],
        desc: str,
        settings: AudioSettings,
        logger,
        lock_manager,
        cmd_settings=None,
        protocol=None,
        pactl_cmd=None,
    ):
        self._pactl_cmd = AudioCleanupSettings.check_pactl_cmd(
            pactl_cmd if pactl_cmd is not None else settings.pactl_cmd)
        self._pactl = protocol if protocol is not None else PactlProtocolSettings.capture(settings)
        self.name = name
        self.slaves = list(slaves)
        self.desc = desc
        self._settings = settings
        self.logger = logger
        self.lock_manager = lock_manager
        self._cmd_settings = cmd_settings
        self.module_id = None

    def create(self) -> str | None:
        pactl = self._pactl_cmd
        mid = cached_cmd(
            [
                pactl,
                *self._pactl.load_module,
                self._pactl.module_combine_sink,
                f"{self._pactl.param_sink_name}={self.name}",
                f"{self._pactl.param_slaves}={','.join(self.slaves)}",
                description_property(self._pactl.param_description, self.desc),
            ],
            ttl=0,
            cmd_settings=self._cmd_settings,
        )
        mid = parse_pactl_module_id(mid)
        if mid:
            self.module_id = mid
            self.lock_manager.add_module_id(mid)
            cached_cmd(
                [pactl, *self._pactl.set_default_sink, self.name],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
        return mid

    def update_slaves(self, slaves: list[str]):
        self.slaves = list(slaves)
        if self.module_id:
            pactl = self._pactl_cmd
            cached_cmd(
                [pactl, *self._pactl.unload_module, self.module_id],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            self.lock_manager.remove_module_id(self.module_id)
            self.module_id = None
        self.create()

    def cleanup(self):
        if self.module_id:
            pactl = self._pactl_cmd
            cached_cmd(
                [pactl, *self._pactl.unload_module, self.module_id],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            self.lock_manager.remove_module_id(self.module_id)
            self.module_id = None


class AudioCombinerManager:
    # This consumer, not its caller, commits RuntimeState after application.
    manages_runtime_latencies = True
    supports_live_latencies = True

    def __init__(
        self, context: AudioContext, settings: AudioSettings, lock_manager, save_callback=None, cmd_settings=None, thread_settings=None
    ):
        self._timing_settings = AudioTimingSettings.capture(settings)
        self._pactl = PactlProtocolSettings.capture(settings)
        self._topology = AudioTopologySettings.capture(settings)
        # Configured latencies and the save switch, validated
        # and captured once.
        self._initial_latencies = (AudioSessionSettings.check_latency('AUDIO.LAT1', settings.lat1),
                                   AudioSessionSettings.check_latency('AUDIO.LAT2', settings.lat2))
        if type(settings.save_on_apply) is not bool:
            raise ValueError('AUDIO.SAVE_ON_APPLY requires boolean')
        self._save_on_apply = settings.save_on_apply
        self._pactl_cmd = AudioCleanupSettings.check_pactl_cmd(settings.pactl_cmd)
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self.logger = context.logger
        self.runtime = context.runtime
        self.lock_manager = lock_manager
        self._save_callback = save_callback
        self.event_bus = context.event_bus
        self._settings = settings
        self._cmd_settings = cmd_settings

        self._lat1, self._lat2 = self._initial_latencies
        self._sink_ttl = self._timing_settings.sink_ttl
        self._monitor_interval = self._timing_settings.monitor_interval
        self._join_timeout = self._timing_settings.join_timeout
        self._sink_wait_timeout = self._timing_settings.sink_wait_timeout
        self._sink_poll_interval = self._timing_settings.sink_poll_interval
        self._zombie_interval = self._timing_settings.zombie_cleanup_interval
        self._default_sink_ttl = self._timing_settings.default_sink_ttl
        self._last_zombie_cleanup = 0.0
        self._orig_default_sink = None
        self._stopping = False
        # Process-terminal shutdown signal.  Set by Application.shutdown()
        # (via begin_shutdown()) before the service container traverses
        # stop() calls.  Never cleared: once the process is shutting
        # down, no further start() may resurrect the combiner.
        #
        # Why this exists: AudioCombinerManager.start() unconditionally
        # cleared _start_abort at its top, so an audio-start task already
        # queued on BluetoothManager._audio_start_executor when
        # audio.stop() ran could still resurrect the combiner and poll
        # _wait_target for the full sink_wait_timeout (default
        # random:15.0,25.0).  That pinned an audio-start executor worker
        # past Application.shutdown() and, because concurrent.futures
        # registers a process-wide atexit hook that joins every worker
        # thread, forced the shutdown watchdog to os._exit(1).  The gate
        # below plus an unconditional _start_abort.set() in
        # begin_shutdown() closes that race.
        self._shutdown_pending = False

        topology = self._topology
        self.sink1 = Sink(
            topology.sink1,
            topology.target1,
            topology.desc1,
            topology.chan1,
            self._lat1,
            self._settings,
            self.logger,
            lock_manager,
            cmd_settings,
            protocol=self._pactl,
            pactl_cmd=self._pactl_cmd,
            topology=topology,
        )
        self.sink2 = Sink(
            topology.sink2,
            topology.target2,
            topology.desc2,
            topology.chan2,
            self._lat2,
            self._settings,
            self.logger,
            lock_manager,
            cmd_settings,
            protocol=self._pactl,
            pactl_cmd=self._pactl_cmd,
            topology=topology,
        )
        self.comb = CombinedSink(
            topology.comb,
            [self.sink1.name, self.sink2.name],
            topology.desc3,
            self._settings,
            self.logger,
            lock_manager,
            cmd_settings,
            protocol=self._pactl,
            pactl_cmd=self._pactl_cmd,
        )
        self._stop = threading.Event()
        # Abort signal for an in-flight start()'s sink-wait poll.  Cleared
        # at the top of every start() (unless a shutdown is pending); set
        # by stop() and by begin_shutdown() so a concurrent start()
        # returns promptly instead of polling for the full
        # sink_wait_timeout (default 15-25s).  Without this, stop()
        # during the initial sink-wait leaves the combiner-start task
        # running on its executor past shutdown, which pins the process
        # open via Python's process-wide ThreadPoolExecutor atexit join
        # and can force the shutdown watchdog to os._exit(1).
        self._start_abort = threading.Event()
        self._thread = None
        # Lock-usage note:
        #
        # _lock        guards the lifecycle flags (_running, _starting,
        #              _stopping) and the committed latencies (_lat1/_lat2,
        #              health()).  Short state transitions only.
        # _loopback_lock serializes every pactl module create/cleanup on
        #              sink1/sink2/comb, the module-ID fields
        #              (sink*.module_id / *.loopback_id, comb.module_id)
        #              and the lock-manager id bookkeeping.  It IS held
        #              across pactl subprocess calls by design (bounded by
        #              the AUDIO.* command timeouts) -- the same budget
        #              stop()'s teardown and the monitor's loopback
        #              creation always had.
        # Order        _loopback_lock -> _lock, never the reverse
        #              (documented at the guarded transition and in
        #              set_latencies).  Each lock is also used singly;
        #              no path acquires _lock first.
        # _thread      the monitor thread.  start() creates and starts it
        #              inside the guarded transition (under both locks);
        #              stop() reads, joins (bounded by AUDIO.JOIN_TIMEOUT)
        #              and nulls it under _lock.  The monitor never holds
        #              a lock to EXIT: its while-condition reads the
        #              lock-free _stop/_stopping signals, so a join under
        #              _lock cannot deadlock -- worst case the join
        #              consumes its timeout once when the monitor is
        #              parked acquiring _lock mid-iteration, after which
        #              the _stopping guards keep it from creating modules
        #              and it exits as soon as the lock is released.
        # _monitor     acquires each lock singly inside its loop
        #              (_lock for the need_create probe, _loopback_lock
        #              for loopback creation/update).
        self._lock = threading.Lock()
        self._loopback_lock = threading.Lock()
        self._running = False
        self._starting = False

    @property
    def lat1(self) -> int:
        with self._lock:
            return self._lat1

    @property
    def lat2(self) -> int:
        with self._lock:
            return self._lat2

    def is_running(self) -> bool:
        with self._lock:
            return bool((self._running or self._starting)
                        and self._thread is not None and self._thread.is_alive())

    def _save_default_sink(self):
        try:
            self._orig_default_sink = cached_cmd(
                [self._pactl_cmd, *self._pactl.get_default_sink],
                ttl=self._default_sink_ttl,
                cmd_settings=self._cmd_settings,
            )
            self.logger.audio("Saved original default sink: %s", self._orig_default_sink)
        except Exception:
            self.logger.debug("AudioCombinerManager: could not save default sink", exc_info=True)

    def _restore_default_sink(self):
        if self._orig_default_sink:
            cached_cmd(
                [self._pactl_cmd, *self._pactl.set_default_sink, self._orig_default_sink],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            self.logger.audio("Restored default sink to: %s", self._orig_default_sink)

    def begin_shutdown(self):
        """Signal that a full application shutdown is in progress.

        Called by Application.shutdown() before the service-container
        traversal, so that any queued or in-flight audio-start task
        (submitted by BluetoothManager._maybe_start_audio) refuses to
        (re)start the combiner.  Without this, a start() that runs during
        shutdown would clear _start_abort and poll _wait_target for the
        full sink_wait_timeout (15-25 s), pinning an audio-start executor
        worker past Application.shutdown() and forcing the shutdown
        watchdog to os._exit(1).

        Idempotent.  _shutdown_pending is never cleared: this is a
        process-terminal signal.  Partial restarts (Application._partial_restart)
        do not call this, so they still restart the combiner normally.
        """
        with self._lock:
            self._shutdown_pending = True
        # Set outside the lock as well so any in-flight _wait_target poll
        # sees it on its next iteration, regardless of lock ordering.
        self._start_abort.set()

    def start(self, sink_wait_timeout: float | None = None, sink_poll_interval: float | None = None) -> bool:
        with self._lock:
            if self._running or self._starting:
                # Routine, expected: the post-connect tail deliberately
                # submits a second audio-start check after ASHA comes up
                # in case the first (from DeviceConnected) ran too early
                # to see the sink -- "already running" on the second call
                # is the normal, successful case, not a milestone.
                self.logger.audio("Audio combiner already running, skipping start", level=logging.DEBUG)
                return True
            if self._shutdown_pending:
                self.logger.audio("Audio combiner start refused: shutdown in progress", level=logging.DEBUG)
                return False
            self._stopping = False
            self._start_abort.clear()
            self._starting = True

        # The try/finally ensures _starting is always cleared on any exit
        # path that does not transition to _running=True.  Previously,
        # each early-return failure path set _running = False but left
        # _starting = True, which caused every subsequent start() call to
        # short-circuit at the guard above and return True without doing
        # anything -- permanently disabling the combiner for the session.
        success = False
        try:
            # The start-side cleanup mutates the same module-ID
            # fields and lock-manager bookkeeping that stop()'s teardown
            # and the monitor mutate under _loopback_lock -- run it under
            # that lock so the three can never interleave.  The documented
            # _loopback_lock -> _lock order is respected; holding the lock
            # across the pactl calls extends its hold budget exactly like
            # stop()'s teardown, which always did this.
            with self._loopback_lock:
                self._cleanup_owned_modules()
            sink_wait_timeout = sink_wait_timeout or self._sink_wait_timeout
            sink_poll_interval = sink_poll_interval or self._sink_poll_interval

            if not self._wait_target(self.sink1.target, sink_wait_timeout, sink_poll_interval):
                self.logger.warning("ASHA sink %s not found", self.sink1.target)
                with self._lock:
                    self._running = False
                return False
            if not self._wait_target(self.sink2.target, sink_wait_timeout, sink_poll_interval):
                self.logger.warning("BT sink %s not found yet, proceeding anyway", self.sink2.target)

            self._save_default_sink()

            with self._loopback_lock:
                if not self.sink1.create_null():
                    self.logger.error("Failed to create null sink for %s", self.sink1.target)
                    with self._lock:
                        self._running = False
                    return False
                if not self.sink2.create_null():
                    self.logger.error("Failed to create null sink for %s", self.sink2.target)
                    self.sink1.cleanup()
                    with self._lock:
                        self._running = False
                    return False
                if not self.sink1.create_loopback():
                    self.logger.error("Failed to create loopback for %s", self.sink1.target)
                    self.sink1.cleanup()
                    self.sink2.cleanup()
                    with self._lock:
                        self._running = False
                    return False
                if not self.sink2.create_loopback():
                    self.logger.error("Failed to create loopback for %s", self.sink2.target)
                    self.sink1.cleanup()
                    self.sink2.cleanup()
                    with self._lock:
                        self._running = False
                    return False
                if not self.comb.create():
                    self.logger.error("Failed to create combined sink")
                    self.sink1.cleanup()
                    self.sink2.cleanup()
                    with self._lock:
                        self._running = False
                    return False

            with self._loopback_lock, self._lock:
                # Refuse to transition to running if a stop() or a
                # process-terminal shutdown began while we were creating
                # modules above.  The _shutdown_pending half of this
                # guard closes the race where an audio-start task that
                # passed the top-of-function gate later races with
                # Application.shutdown() -> begin_shutdown().
                if self._stopping or self._shutdown_pending:
                    self.logger.audio("Audio combiner stop requested during start, cleaning up", level=logging.DEBUG)
                    # Global nested order: _loopback_lock -> _lock, as in
                    # set_latencies and the startup failure paths above.
                    # Keep abort cleanup serialized with stop's teardown.
                    self._cleanup_owned_modules()
                    self._stopping = False
                    self._starting = False
                    self._running = False
                    return False
                # Clear _stop under _lock so that a concurrent stop()
                # (which sets _stopping under the same lock) cannot
                # observe _running=True while our newly-launched monitor
                # still sees a stale _stop set by an earlier stop().
                self._stop.clear()
                self._starting = False
                self._running = True
                # Create and start the monitor INSIDE the same
                # critical section as the state transition.  Previously a
                # stop() completing between the transition and the launch
                # joined the OLD/None thread and returned while the new
                # monitor still launched afterwards -- untracked by
                # _thread, invisible to a correct join, able to re-create
                # modules after teardown, and under-reporting health().
                # The monitor acquires no lock before its first loop
                # iteration, so starting it here cannot deadlock.
                self._thread = threading.Thread(target=self._monitor, daemon=self._thread_settings.use_daemon_threads)
                self._thread.start()
            success = True
            return True
        finally:
            if not success:
                with self._lock:
                    self._starting = False

    def _cleanup_owned_modules(self):
        known = self.lock_manager.get_known_module_ids()
        pactl = self._pactl_cmd
        for mid in known:
            cached_cmd(
                [pactl, *self._pactl.unload_module, str(mid)],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
        self.lock_manager.update(loopback_ids=[], module_ids=[])
        self.sink1.module_id = None
        self.sink1.loopback_id = None
        self.sink2.module_id = None
        self.sink2.loopback_id = None
        self.comb.module_id = None

    def _wait_target(self, target: str, timeout: float, poll_interval: float) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            # Abort promptly if a stop() or begin_shutdown() has been
            # requested.  Without this check, a stop() during the
            # initial sink-wait leaves this poll running for the full
            # timeout (default 15-25s), which pins the audio-start
            # executor worker past shutdown and can force the
            # process-wide ThreadPoolExecutor atexit join to keep the
            # process alive past the shutdown watchdog.
            if self._start_abort.is_set():
                return False
            out = cached_cmd(
                [self._pactl_cmd, *self._pactl.list_short_sinks],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            if target in short_sink_names(out):
                return True
            time.sleep(poll_interval)
        return False

    def _monitor(self):
        while not self._stop.is_set() and not self._stopping:
            try:
                sinks = cached_cmd(
                    [self._pactl_cmd, *self._pactl.list_short_sinks],
                    ttl=self._sink_ttl,
                    cmd_settings=self._cmd_settings,
                )
                # Exact names, not a substring test: a target that is part of
                # another sink name (e.g. our own null sink) is not present.
                sinks = short_sink_names(sinks)
                need_create_sink1 = False
                need_create_sink2 = False
                with self._lock:
                    if not self._stopping:
                        need_create_sink1 = self.sink1.target in sinks and not self.sink1.loopback_id
                        need_create_sink2 = self.sink2.target in sinks and not self.sink2.loopback_id

                if need_create_sink1 or need_create_sink2:
                    with self._loopback_lock:
                        if self._stopping:
                            continue
                        if need_create_sink1 and not self.sink1.loopback_id:
                            self.sink1.create_loopback()
                        if need_create_sink2 and not self.sink2.loopback_id:
                            self.sink2.create_loopback()

                        if not self._stopping:
                            if self.sink1.loopback_id and self.sink2.loopback_id:
                                self.comb.update_slaves([self.sink1.name, self.sink2.name])
                            elif self.sink1.loopback_id:
                                self.comb.update_slaves([self.sink1.name])
                            elif self.sink2.loopback_id:
                                self.comb.update_slaves([self.sink2.name])

                now = time.monotonic()
                if not self._stopping and now - self._last_zombie_cleanup > self._zombie_interval:
                    self.cleanup_zombie_modules()
                    self._last_zombie_cleanup = now
            except Exception as e:
                self.logger.error("Audio combiner monitor error: %s", e, exc_info=True)
            finally:
                time.sleep(self._monitor_interval)

    def set_latencies(self, lat1: int, lat2: int, source: str = "auto"):
        # Serialize application and authoritative publication. Do not publish
        # new runtime/persistent values if loopback application raises.
        with self._loopback_lock:
            with self._lock:
                old_lat1, old_lat2 = self._lat1, self._lat2
                unchanged = (old_lat1, old_lat2) == (lat1, lat2)
            sinks = (self.sink1, self.sink2)
            old = (old_lat1, old_lat2)
            pending = set(getattr(self, '_latency_reconcile_pending', ()))
            targets_match = all(sink.latency == value for sink, value in zip(sinks, old))
            if unchanged and not pending and targets_match:
                self.runtime.set_latencies(lat1, lat2)
                return  # preserve the no-op persistence gate
            attempted = set()
            try:
                for sink, value in zip(sinks, (lat1, lat2)):
                    sink.latency = value
                for index, sink in enumerate(sinks):
                    if sink.loopback_id or index in pending:
                        attempted.add(index)
                        sink.cleanup_loopback()
                        if not sink.create_loopback():
                            raise RuntimeError(f"Failed to apply latency loopback {index + 1}")
            except Exception:
                # Restore desired state BEFORE any recovery operation. Even if
                # the backend remains unavailable, the monitor can only recreate
                # authoritative OLD values, never the rejected request.
                for sink, value in zip(sinks, old):
                    sink.latency = value
                for index in sorted(attempted):
                    sink = sinks[index]
                    pending.add(index)
                    try:
                        sink.cleanup_loopback()
                        if not sink.create_loopback():
                            raise RuntimeError("authoritative loopback restoration failed")
                        pending.discard(index)
                    except Exception:
                        self.logger.exception(
                            "Latency application failed; sink %d restoration pending at %dms",
                            index + 1, old[index])
                self._latency_reconcile_pending = pending
                raise  # never turn a rejected application into success
            self._latency_reconcile_pending = set()
            if unchanged:
                self.runtime.set_latencies(*old)
                return  # reconciliation, not a new latency/persistence update
            with self._lock:
                self._lat1, self._lat2 = lat1, lat2
            self.runtime.set_latencies(lat1, lat2)
            self.lock_manager.set_latencies(lat1, lat2)
            if source == "manual":
                from ..core.events import ManualLatencyChange
                self.event_bus.publish(ManualLatencyChange(
                    old_asha=old_lat1, old_bt=old_lat2, new_asha=lat1, new_bt=lat2))
            self.logger.audio("Latencies adjusted: ASHA=%dms BT=%dms", lat1, lat2, level=logging.DEBUG)
            if self._save_callback and self._save_on_apply:
                flush = getattr(self._save_callback, 'flush', None)
                try:
                    if source == 'manual' and callable(flush):
                        flush()
                    else:
                        self._save_callback()
                except Exception:
                    # Audio is already committed. Report a persistence failure
                    # separately; never imply that the audio application failed.
                    self.logger.exception("Latencies applied, but config persistence failed")

    def force_reapply_latencies(self):
        with self._lock:
            lat1, lat2 = self._lat1, self._lat2
        with self._loopback_lock:
            self.sink1.latency = lat1
            self.sink2.latency = lat2
            if self.sink1.loopback_id:
                self.sink1.cleanup_loopback()
                self.sink1.create_loopback()
            if self.sink2.loopback_id:
                self.sink2.cleanup_loopback()
                self.sink2.create_loopback()
        self.logger.audio("Latencies forcibly re-applied: ASHA=%dms BT=%dms", lat1, lat2, level=logging.DEBUG)

    def cleanup_zombie_modules(self):
        pactl = self._pactl_cmd
        try:
            output = cached_cmd(
                [pactl, *self._pactl.list_short_modules],
                ttl=0,
                cmd_settings=self._cmd_settings,
            )
            if not output:
                return
            known_ids = set(self.lock_manager.get_known_module_ids())
            sink_names = {self.sink1.name, self.sink2.name, self.comb.name}
            for line in output.splitlines():
                parts = line.split("\t")
                if len(parts) >= 3:
                    mod_id = parts[0].strip()
                    mod_args = parts[2].strip() if len(parts) > 2 else ""
                    # Same argument name the sinks were created with
                    # (AUDIO.PACTL_SINK_PARAM_SINK_NAME), not a literal.
                    match = re.search(re.escape(self._pactl.param_sink_name)
                                      + r'\s*=\s*["\']?([^"\';\s,]+)', mod_args)
                    if match and match.group(1).strip("\"'") in sink_names and mod_id not in known_ids:
                        cached_cmd(
                            [pactl, *self._pactl.unload_module, mod_id],
                            ttl=0,
                            cmd_settings=self._cmd_settings,
                        )
                        self.logger.audio("Cleaned up zombie module %s", mod_id)
        except Exception as e:
            self.logger.error("Zombie module cleanup error: %s", e, exc_info=True)

    def stop(self, join_timeout: float | None = None):
        # Signal any in-flight start() to abort its sink-wait poll.
        # Set before the lock so it fires even when the guard below
        # would otherwise return early (e.g. during the _starting
        # window, when _running is still False).
        self._start_abort.set()
        with self._lock:
            if not self._running and not self._starting:
                return
            self._stopping = True
            self._running = False
            self._starting = False
        self._stop.set()
        with self._lock:
            # Read/join/null the monitor thread atomically with
            # start()'s create/start (same lock).  The monitor's exit path
            # is its lock-free while-condition (reads _stop/_stopping), so
            # this bounded join cannot deadlock; the accepted degradation
            # is that the join consumes its timeout once when the monitor
            # is parked acquiring _lock mid-iteration, after which the
            # _stopping guards keep it from creating modules and it exits
            # as soon as the lock is released.
            if self._thread:
                self._thread.join(timeout=join_timeout or self._join_timeout)
                self._thread = None
        with self._loopback_lock:
            self.comb.cleanup()
            self.sink1.cleanup()
            self.sink2.cleanup()
        self._restore_default_sink()

    def health(self) -> dict:
        with self._lock:
            return {
                "monitor_running": bool(self._running and self._thread is not None
                                        and self._thread.is_alive()),
                "stopping": self._stopping,
                "combined_sink_loaded": bool(self.comb.module_id),
            }

    def _on_automatic_latency(self, event):
        # The request event can reach GTK before this consumer. Publish a
        # receipt only AFTER authoritative application, using the existing
        # ConfigChanged notification mechanism (including successful no-ops).
        from ..core.events import ConfigChanged
        previous = self.runtime.get_latencies()
        self.set_latencies(event.asha_latency, event.bt_latency, source="auto")
        current = self.runtime.get_latencies()
        for key, old, new in zip(('AUDIO.LAT1', 'AUDIO.LAT2'), previous, current):
            self.event_bus.publish(ConfigChanged(
                key=key, old_value=old, new_value=new, source="auto",
                applied_live=True, restart_backend=False))

    def register_events(self):
        self.event_bus.subscribe(
            "LatencyAdjusted", self._on_automatic_latency
        )
        self.event_bus.subscribe(
            "UserLatencyChange", lambda e: self.set_latencies(e.asha_latency, e.bt_latency, source="manual")
        )
