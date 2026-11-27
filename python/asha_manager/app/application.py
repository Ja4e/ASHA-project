import os
import signal
import sys
import threading
import time

from ..config.config_save import load_latencies_from_config, save_latencies_to_config
from ..config.defaults import DEFAULTS
from ..config.settings import ApplicationRuntimeSettings, AudioSessionSettings, GuiReopenSettings, LatencyPersistenceSettings, ReconnectOperationSettings
from .wiring import Bootstrap
from ..core.snapshot import log_snapshot

# Bounded budget the forced-exit watchdog grants its stderr diagnostic
# before proceeding to os._exit() (finding SD-1 of the 2026-10-15 shutdown
# review): a stream whose write() blocks forever (full pipe, stalled
# collector) neither returns nor raises, so the S1 try/except cannot fire
# on it.  The diagnostic therefore runs in a helper daemon thread that is
# joined only for this budget: a stalled stream delays the forced exit by
# at most these many seconds (or half the configured watchdog timeout,
# whichever is smaller) instead of indefinitely.  Internal implementation
# constant, not user policy: the diagnostic is best-effort and a healthy
# stderr completes it in microseconds.
_WATCHDOG_DIAGNOSTIC_JOIN_TIMEOUT = 2.0


class Application:
    def __init__(self, args):
        self.args = args
        self.services = Bootstrap.create(args)

        self.bluetooth = self.services.get("bluetooth")
        self.audio = self.services.get("audio")
        self.runtime = self.services.get("runtime")
        self.event_bus = self.services.get("event_bus")
        self.logger = self.services.get("logger")
        self.config = self.services.get("config")

        self._reconnect_operation_settings = ReconnectOperationSettings.from_config(self.config)
        self._latency_config_settings = LatencyPersistenceSettings.from_config(self.config)
        self._gui_reopen_settings = GuiReopenSettings.from_config(self.config)
        self._gui_reopen_signal = self._gui_reopen_settings.signal_name
        self._runtime_settings = ApplicationRuntimeSettings.from_config(self.config)
        for field in self._runtime_settings.CONFIG_KEYS:
            setattr(self, '_' + field, getattr(self._runtime_settings, field))
        # Still pending: no application-owned join has been defined for this value.
        self._shutdown_join_timeout = self.config.get("APP.SHUTDOWN_JOIN_TIMEOUT", float, DEFAULTS['APP']['SHUTDOWN_JOIN_TIMEOUT'])
        # Default BT latency for partially-missing persisted state
        # (AUDIO.LAT2). The bootstrap audio-session snapshot
        # when registered; minimal embeddings resolve it here.
        audio_session = self.services.get("audio_session") if self.services.has("audio_session") else None
        if isinstance(audio_session, AudioSessionSettings):
            self._default_lat2 = audio_session.lat2
        else:
            self._default_lat2 = self.config.get("AUDIO.LAT2", int, DEFAULTS['AUDIO']['LAT2'])

        self.device_manager = self.services.get("device_manager")
        self.connection_delay = self.services.get("connection_delay")
        self.reconnect_manager = self.services.get("reconnect")

        # GtkUIManager is independent from session lifecycle
        self.gtk_manager = self.services.get("gtk_manager") if self.services.has("gtk_manager") else None

        self._wire_events()
        self._shutdown_requested = False
        self._shutdown_done = False
        # False until run() has finished the startup phase.  It
        # selects the accurate failure label in run()'s exception handler
        # ("Startup failed" vs the terminal path) and the wording of the
        # secondary-failure log.  Only the main thread touches it, between
        # the lock handshake and _main_loop().
        self._startup_completed = False
        # shutdown() is a check-then-act teardown: without a lock, two
        # concurrent callers (terminal event on an event-bus thread racing
        # the main loop's finally, or a signal-path restart colliding with a
        # failure path) could both pass the _shutdown_done guard and run the
        # full teardown concurrently.  Every component step is individually
        # idempotent, but the per-step bookkeeping (latency persistence,
        # order-sensitive forwards, watchdog arming) is only correct when a
        # single caller executes the sequence.
        #
        # The election lock is an RLock and is HELD for the whole teardown
        # (not just the election): a concurrent caller therefore blocks
        # until the elected owner has finished, and a caller that returns
        # from shutdown() knows the sequence is over -- an early return can
        # no longer be mistaken for completed teardown.  RLock (not Lock)
        # so a hypothetical same-thread re-entry from inside a teardown
        # step can acquire the lock recursively, observe _shutdown_owner
        # and return instead of deadlocking; no production path nests
        # shutdown() today.
        self._shutdown_lock = threading.RLock()
        # Thread identity of the elected owner while it is inside the
        # teardown body; None before the first and after every completed or
        # failed attempt.  Read under the lock.
        self._shutdown_owner = None

        # GUI reopen signal handler (LOCK.GUI_REOPEN_SIGNAL; the same
        # key lock.request_gui_reopen() uses on the sending side).
        self._setup_signal_handlers()

    def _setup_signal_handlers(self):
        def signal_handler(sig, frame):
            self._shutdown_requested = True
            self.runtime.shutdown_event.set()

        def reopen_handler(sig, frame):
            if self.gtk_manager:
                self.logger.info("%s received - reopening GUI", self._gui_reopen_signal)
                self.gtk_manager.open_ui()

        signal.signal(signal.SIGINT, signal_handler)
        signal.signal(signal.SIGTERM, signal_handler)
        if hasattr(signal, "SIGHUP"):
            signal.signal(signal.SIGHUP, signal_handler)
        # Same validated contract used by the lock-manager sender. No config read
        # or name lookup while installing handlers; shutdown signals stay reserved.
        signal.signal(self._gui_reopen_settings.signal_number, reopen_handler)

    def _wire_events(self):
        for svc in self.services.iterate_services():
            if hasattr(svc, "register_events"):
                svc.register_events()

        self.event_bus.subscribe("AshaCritical", self._on_asha_critical)
        self.event_bus.subscribe("AshaDied", self._on_asha_died)
        self.event_bus.subscribe("AshaRemoveDevice", self._on_asha_remove_device)
        self.event_bus.subscribe("BackendRestartRequired", self._on_backend_restart_required)

    def _on_asha_critical(self, event=None):
        # REMOVAL.ON_ASHA_FAILURE (optional, default-disabled): remove the
        # session's devices from BlueZ when an unrecoverable ASHA session
        # failure is declared, BEFORE the existing restart request. The
        # policy runs on this publisher thread through the canonical backend
        # remove path (bounded by the backend's own timeouts), marks the
        # devices intentionally removed so the post-restart scanner cannot
        # rebuild the same failure loop, and never raises past the existing
        # restart behavior. With the policy disabled (default) this is
        # exactly the previous lambda: request_restart().
        removal = getattr(self.bluetooth, "removal_policy", None)
        if removal is not None:
            try:
                removal.remove_for_asha_failure()
            except Exception:
                self.logger.error(
                    "ASHA-failure removal failed; continuing with restart",
                    exc_info=True)
        self.runtime.request_restart()

    def _on_asha_died(self, event=None):
        if self._reconnect_enabled:
            self.logger.warning("ASHA process died - reconnect enabled, scheduling restart")
            self.runtime.request_restart()
        else:
            self.logger.error("ASHA process died unexpectedly. Reconnect is disabled - exiting.")
            self.runtime.shutdown_event.set()
            self._shutdown_requested = True

    def _on_asha_remove_device(self, event):
        name = event.device_name if hasattr(event, "device_name") else event
        dev = None
        for mac, dname, dtype in self.device_manager.list_connected():
            if dname == name:
                dev = (mac, dtype)
                break
        if not dev:
            return
        mac, dtype = dev
        if not self.device_manager.is_connected(mac):
            return
        self.device_manager.remove(mac)
        # Same loss cleanup as a monitor-detected disconnect (#21): the
        # monitor never reports this device, it is already removed.
        self.bluetooth.release_lost_device(mac, name, dtype)
        if self.audio.is_running() and (
            self.device_manager.primary_count() == 0 or self.device_manager.secondary_count() == 0
        ):
            self.audio.stop()
        self.connection_delay.handle_disconnect(dtype, self.device_manager)
        if dtype == "secondary" and self._reconn_secondary_enabled:
            self.reconnect_manager.start(mac, name)
        if dtype == "primary" and self._reconnect_enabled:
            self.logger.info("Primary device removed by ASHA, scheduling restart")
            self.runtime.request_restart()

    def _on_backend_restart_required(self, event):
        """Restart only the ASHA backend, preserving the session."""
        self.logger.info("Backend restart required: %s", event.reason)
        # Publish AshaRestart; BluetoothManager's subscriber runs AshaMonitor.restart()
        from ..core.events import AshaRestart
        self.event_bus.publish(AshaRestart())

    def run(self) -> int:
        lock = self.services.get("lock")

        if not lock.acquire():
            # Lock held - if GTK enabled, signal reopen and exit
            if self.gtk_manager or self._gtk_enabled:
                if lock.request_gui_reopen():
                    self.logger.info("Existing instance signaled to reopen GUI. Exiting.")
                    return self._exit_code_success
            self.logger.error("Another instance is already running.")
            return self._exit_code_lock_failed

        try:
            saved = lock.get_latencies()
            if saved.get("lat1") is not None:
                if getattr(self.audio, "manages_runtime_latencies", None) is not True:
                    self.runtime.set_latencies(saved["lat1"], saved.get("lat2", self._default_lat2))
                self.audio.set_latencies(saved["lat1"], saved.get("lat2", self._default_lat2))
                cfg_lat1 = cfg_lat2 = None
            else:
                # Lock state has no latencies: only then does the config-file
                # read pay off.
                cfg_lat1, cfg_lat2 = load_latencies_from_config(self._latency_config_settings, self.logger)
            # Raw JSON values: the same 0..500 integer rule as lock-state
            # restoration, otherwise they are ignored. With the
            # standard lock manager this branch is not reached: the lock state
            # is always seeded with the configured latencies.
            if not (AudioSessionSettings.valid_latency(cfg_lat1) and AudioSessionSettings.valid_latency(cfg_lat2)):
                if cfg_lat1 is not None or cfg_lat2 is not None:
                    self.logger.warning("Saved config latencies %r/%r are invalid; expected integers %d..%d; ignored",
                                        cfg_lat1, cfg_lat2,
                                        AudioSessionSettings.LATENCY_MIN, AudioSessionSettings.LATENCY_MAX)
                cfg_lat1 = cfg_lat2 = None
            if cfg_lat1 is not None and saved.get("lat1") is None:
                lat2_safe = cfg_lat2 if cfg_lat2 is not None else self._default_lat2
                if getattr(self.audio, "manages_runtime_latencies", None) is not True:
                    self.runtime.set_latencies(cfg_lat1, lat2_safe)
                self.audio.set_latencies(cfg_lat1, lat2_safe)

            if self.gtk_manager and getattr(self.gtk_manager, "coordinates_dbus", False):
                if not self.gtk_manager.open_ui():
                    raise RuntimeError("GTK context/window startup failed; Bluetooth startup stopped")
            self.bluetooth.initialize_bluetooth()
            async_manager = self.services.get("async_manager")
            # APP.ENABLE_ASYNC_LOOP only selects which connection paths use the
            # shared loop; its documented contract is that False does NOT
            # disable service creation/startup, so the loop is always started.
            if async_manager:
                async_manager.start()
            log_snapshot(
                self.logger, "before connection",
                async_manager=async_manager, runtime=self.runtime,
                executors={
                    "connect_pool": getattr(self.bluetooth.scanner, "_connect_pool", None),
                    "post_connect_executor": getattr(self.bluetooth, "_post_connect_executor", None),
                    "audio_start_executor": getattr(self.bluetooth, "_audio_start_executor", None),
                },
                asha_monitor=getattr(self.bluetooth, "asha_monitor", None),
            )
            self.bluetooth.start()
            if self.audio.is_running() or (
                self.device_manager.primary_count() >= 1 and self.device_manager.secondary_count() >= 1
            ):
                self.audio.start()
            self.services.get("health").start()

            # Start GTK manager in its own thread if enabled
            if self.gtk_manager and not getattr(self.gtk_manager, "coordinates_dbus", False):
                self.gtk_manager.open_ui()

            # Startup phase is complete: from here on, run()'s exception
            # handler is on the terminal path (main loop or its
            # finally-shutdown), not the startup path.
            self._startup_completed = True
            self._main_loop()
            return self._exit_code_success
        except Exception as e:
            # This handler previously called self.shutdown()
            # unguarded.  Per the documented shutdown contract, a failing
            # teardown re-raises to its caller -- so a secondary teardown
            # failure used to propagate uncaught out of main(): the
            # secondary exception replaced the primary one, the failure
            # exit code was skipped, and the process died on a traceback
            # with the lock/state files left to the next start's recovery
            # path and no watchdog (the watchdog arms only after a
            # COMPLETED sequence -- unchanged; see below).
            if self._startup_completed:
                # Terminal path: the failure escaped from the main loop or
                # from _main_loop's finally-shutdown.  "Startup failed"
                # here was the audit's misleading-message finding.
                self.logger.error("Terminal failure after startup: %s", e,
                                  exc_info=True)
            else:
                self.logger.error("Startup failed: %s", e, exc_info=True)
            try:
                # Resumability contract (unchanged): a failed shutdown()
                # stays resumable, so this retry is what completes the
                # teardown when the first attempt failed mid-sequence.
                self.shutdown()
            except Exception:
                self.logger.error(
                    "Teardown also failed while handling the %s failure "
                    "above; returning the failure exit code with teardown "
                    "incomplete (no watchdog armed; state preserved for the "
                    "next start)",
                    "startup" if not self._startup_completed else "shutdown",
                    exc_info=True)
                try:
                    # Best-effort, state-PRESERVING release: after an
                    # incomplete teardown the state file is the next
                    # start's recovery input, so remove_state=False -- the
                    # same semantics the forced-exit watchdog uses.  The
                    # lock was acquired before this try block (the
                    # acquire-failure paths return earlier), and release()
                    # no-ops when the lock is no longer held, so a
                    # teardown that got as far as its own release is not
                    # double-released.
                    self.services.get("lock").release(remove_state=False)
                except Exception:
                    pass
            return self._exit_code_startup_failed

    def _main_loop(self):
        try:
            while not self._shutdown_requested:
                recovery = getattr(self.bluetooth, "controller_recovery", None)
                if recovery is not None:
                    recovery.poll()
                if self.runtime.restart_requested.is_set():
                    self.runtime.restart_requested.clear()
                    self._handle_restart()

                if self.runtime.shutdown_event.wait(self._main_loop_tick):
                    break
        finally:
            self.shutdown()

    def _handle_restart(self):
        try:
            self._partial_restart()
        except Exception as e:
            self.logger.error("Partial restart failed: %s", e, exc_info=True)

    def _partial_restart(self):
        self.logger.info("Performing partial restart")
        self.bluetooth._in_partial_restart = True
        try:
            self.bluetooth.stop()
            self.reconnect_manager.stop_all()
            self.connection_delay.reset()
            if self._reconnect_operation_settings.partial_restart_clear_devices:
                self.device_manager.clear_all()
            if self._reconnect_operation_settings.partial_restart_clear_processed:
                self.bluetooth.clear_processed()
            if self.audio.is_running():
                self.audio.stop()
            self.bluetooth.initialize_bluetooth()
            self.bluetooth.start()
            self.audio.force_reapply_latencies()
            self.logger.info("Partial restart completed")
        finally:
            self.bluetooth._in_partial_restart = False

    def shutdown(self, keep_state: bool = False, release_lock: bool = True):
        """Run the process-terminal teardown exactly once.

        Contract (shutdown-contract challenge audit): the FIRST caller
        executes the whole sequence while holding the election lock; every
        concurrent caller blocks until that sequence is complete and then
        returns without re-running anything.  A caller that returns from
        shutdown() therefore always observes completed teardown -- either
        it ran the sequence, or another caller finished it before this one
        was admitted.  The keep_state/release_lock arguments of a caller
        that lost the election are not consulted; the elected owner's
        arguments decide.

        If a step raises, the exception propagates to the winning caller
        and _shutdown_done stays False: because every component step is
        individually idempotent (see __init__), a later caller retries the
        remaining sequence instead of silently skipping it.  _shutdown_done
        latches only when the full sequence -- watchdog arming included --
        has completed.
        """
        # Single-winner election held through the whole teardown; see
        # __init__ for the contract and the RLock rationale.  A concurrent
        # cross-thread caller blocks HERE until the sequence is over, then
        # observes _shutdown_done and returns.
        with self._shutdown_lock:
            if self._shutdown_done:
                return
            if self._shutdown_owner is threading.current_thread():
                # Same-thread re-entry from inside the teardown: waiting
                # for itself would deadlock, and the remaining steps are
                # still owned by the outer frame.
                return
            self._shutdown_owner = threading.current_thread()
            try:
                self._shutdown_sequence(keep_state, release_lock)
            except BaseException:
                # A failed teardown stays resumable: every component step is
                # individually idempotent (see __init__), so a later caller
                # retries the remaining sequence instead of silently
                # skipping it.  _shutdown_done latches only on completion.
                self._shutdown_owner = None
                raise
            self._shutdown_owner = None
            self._shutdown_done = True

    def _shutdown_sequence(self, keep_state: bool, release_lock: bool):
        log_snapshot(
            self.logger, "before final shutdown",
            async_manager=self.services.get("async_manager"), runtime=self.runtime,
            executors={
                "connect_pool": getattr(self.bluetooth.scanner, "_connect_pool", None),
                "post_connect_executor": getattr(self.bluetooth, "_post_connect_executor", None),
                "audio_start_executor": getattr(self.bluetooth, "_audio_start_executor", None),
            },
            asha_monitor=getattr(self.bluetooth, "asha_monitor", None),
        )
        lat1, lat2 = self.runtime.get_latencies()
        save_latencies_to_config(self._latency_config_settings, self.logger, lat1, lat2)

        self.runtime.shutdown_event.set()

        # Signal process-terminal shutdown to subsystems whose in-flight
        # work would otherwise keep a non-daemon thread alive past
        # Application.shutdown() and trip the process-wide
        # ThreadPoolExecutor atexit join (which registers a hook that
        # joins every ThreadPoolExecutor worker thread ever created):
        #
        #   * audio.begin_shutdown() aborts an in-flight
        #     AudioCombinerManager.start() -- see combiner._wait_target,
        #     which polls up to sink_wait_timeout (default
        #     random:15.0,25.0).  Without this, a start() already queued
        #     on the audio-start executor when audio.stop() ran could
        #     resurrect the combiner and poll for the full timeout.
        #
        #   * bluetooth.begin_shutdown() aborts an in-flight
        #     post-connect tail -- see BluetoothConnector.
        #     _run_post_connect_tail, whose trust_and_pair /
        #     disable_discoverable_pairable steps are each bound by
        #     BTP.GATT_TIMEOUT (default random:6.0,10.0), so a
        #     straggling tail could occupy a post-connect worker for
        #     ~20 s before returning.
        #
        # Both are idempotent and their flags are never cleared: this
        # is the process-terminal path.  Partial restarts do not call
        # them, so both the combiner and the post-connect tail continue
        # to run normally during a partial restart.
        #
        # Each step runs behind its own boundary: a failure is logged with
        # its traceback and shutdown continues, so services.shutdown(), the
        # lock/state write, the completion log and the watchdog still run.
        try:
            self.audio.begin_shutdown()
        except Exception as exc:
            self.logger.error("Shutdown step %s failed; continuing shutdown: %s",
                              "audio.begin_shutdown", exc, exc_info=True)
        try:
            self.bluetooth.begin_shutdown()
        except Exception as exc:
            self.logger.error("Shutdown step %s failed; continuing shutdown: %s",
                              "bluetooth.begin_shutdown", exc, exc_info=True)

        # REMOVAL.ON_EXIT (optional, default-disabled): remove every connected
        # hearing device from BlueZ during terminal shutdown. Runs here, after
        # sessions/GATT work are cancelled (begin_shutdown) and before the
        # backend teardown in services.shutdown(), so the canonical remove
        # path is still available. One bounded call per device; a failure is
        # logged and shutdown continues regardless (the exit policy must never
        # prevent shutdown). Partial restarts never reach this code: they do
        # not call Application.shutdown().
        removal = getattr(self.bluetooth, "removal_policy", None)
        if removal is not None:
            try:
                removal.remove_for_exit()
            except Exception as exc:
                self.logger.error("Shutdown step %s failed; continuing shutdown: %s",
                                  "removal.on_exit", exc, exc_info=True)

        # Shut down GTK manager cleanly
        coordinated = self.gtk_manager and getattr(self.gtk_manager, "coordinates_dbus", False)
        if self.gtk_manager and not coordinated:
            try:
                self.gtk_manager.destroy()
            except Exception as exc:
                self.logger.error("Shutdown step %s failed; continuing shutdown: %s",
                                  "GUI close", exc, exc_info=True)

        # Keep the GTK dispatcher alive for Agent1/advertisement teardown replies.
        try:
            self.services.shutdown(logger=self.logger)
        finally:
            try:
                # Independent from ASHA persistence / disconnect flags; never
                # executed by _partial_restart(), only terminal shutdown.
                recovery = getattr(self.bluetooth, "controller_recovery", None)
                if recovery is not None:
                    recovery.shutdown()
            finally:
                if coordinated:
                    try:
                        self.gtk_manager.destroy()
                    except Exception as exc:
                        self.logger.error("Shutdown step %s failed; continuing shutdown: %s",
                                          "GUI close", exc, exc_info=True)

        if release_lock:
            self.services.get("lock").release(remove_state=not keep_state)
        self.logger.info("Application shutdown complete")

        watchdog_timeout = self._shutdown_watchdog_timeout
        if watchdog_timeout > 0:

            def _write_diagnostic():
                # Runs in a dedicated daemon thread (see the budget comment
                # in _force_exit_watchdog): a RAISING stream is handled
                # here (finding S1 of the shutdown-concurrency audit), and
                # a BLOCKING stream can only stall this helper -- never the
                # watchdog thread, which joins with a bounded budget and
                # proceeds to os._exit() regardless (finding SD-1).
                try:
                    sys.stderr.write(
                        f"Process did not exit within {watchdog_timeout}s of shutdown "
                        "(likely a worker thread blocked) - forcing exit.\n"
                    )
                    sys.stderr.flush()
                except Exception:
                    # The diagnostic is best-effort: a closed, redirected or
                    # otherwise failed stderr must not bypass the forced exit
                    # itself, which is the watchdog's entire purpose.
                    pass

            def _force_exit_watchdog():
                time.sleep(watchdog_timeout)
                # Finding SD-1: os._exit() must not depend on the diagnostic
                # completing.  The helper thread keeps a healthy stderr
                # informed while a stalled one can no longer hold the
                # forced exit hostage; thread-creation failure (e.g. "can't
                # start new thread") skips the diagnostic entirely.
                diagnostic_budget = min(_WATCHDOG_DIAGNOSTIC_JOIN_TIMEOUT,
                                        watchdog_timeout / 2)
                try:
                    helper = threading.Thread(
                        target=_write_diagnostic, daemon=True,
                        name="shutdown-watchdog-diagnostic")
                    helper.start()
                except Exception:
                    helper = None
                if helper is not None:
                    # Bounded wait: join() returns after the budget even if
                    # the helper is parked inside a write that never
                    # returns.  On a healthy stderr the helper finishes in
                    # microseconds and the join returns immediately, so the
                    # observed forced-exit time is unchanged.
                    helper.join(diagnostic_budget)
                try:
                    self.services.get("lock").release(remove_state=False)
                except Exception:
                    pass
                os._exit(self._exit_code_forced_shutdown)

            threading.Thread(target=_force_exit_watchdog, daemon=True, name="shutdown-watchdog").start()
