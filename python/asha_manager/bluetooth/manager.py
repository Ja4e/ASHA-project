from ..config.defaults import DEFAULTS
import time
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace

from ..config.settings import AudioSessionSettings, BluetoothConnectorSettings, BluetoothManagerCoreSettings, BluetoothManagerSettings, AdvertisementSettings, DiscoveryRegexSettings, DeviceNameSettings, DfuFilterSettings, ThreadSettings, ConnectionWorkerSettings, ConnectionTraceSettings, BluetoothCliAdapterSettings
from ..process import cached_cmd
# Retain the canonical helper import for legacy callers/characterization.
# DiscoveryRegexSettings.capture uses this same helper for the direct API;
# application preflight is strict instead of relying on syntax fallback.
from ..config.regex_safety import _safe_compile  # noqa: F401  (deliberate re-export)
from .advertisement import start_advertising, stop_advertising
from .asha_monitor import AshaMonitor
from .connect_trace import ConnectTracer
from .connection_monitor import ConnectionMonitor
from .connector import BluetoothConnector
from .gatt_manager import GattManager
from .scanner import BluetoothScanner


class BluetoothManager:
    def __init__(
        self,
        context,
        backend,
        device_manager,
        audio_combiner,
        packet_loss,
        asha_process,
        connection_delay,
        reconnect_manager,
        settings: BluetoothManagerSettings,
        ad_settings: AdvertisementSettings,
        # Direct embeddings get the registered defaults; bootstrap passes the
        # resolved APP.DISCONNECT_ON_EXIT / APP.RECONNECT values.
        disconnect_on_exit=DEFAULTS['APP']['DISCONNECT_ON_EXIT'],
        reconnect=DEFAULTS['APP']['RECONNECT'],
        monitor_settings=None,
        gatt_settings=None,
        scanner_settings=None,
        asha_monitor_settings=None,
        async_manager=None,
        connector_settings: BluetoothConnectorSettings = None,
        cmd_settings=None,
        thread_settings=None,
        session_modes=None,
        asha_control_settings=None,
        retry_settings=None,
        removal_policy=None,
        pair_gate=None,
        requested_volume=None,
        forwarding_gate=None,
    ):
        # SessionModeSettings snapshot; None keeps the
        # characterized minimal-wiring seed below.
        self._session_modes = session_modes
        # REMOVAL.* policy executor; None (minimal/test wiring) disables every
        # removal policy, preserving the existing behavior exactly.
        self.removal_policy = removal_policy
        self._trace_settings = ConnectionTraceSettings.capture(settings)
        self._worker_settings = ConnectionWorkerSettings.capture(settings)
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self._dfu_profile = DfuFilterSettings.capture(settings)
        self._name_profile = DeviceNameSettings.capture(settings)
        self._discovery_profile = DiscoveryRegexSettings.capture(settings, logger=context.logger)
        self._cli_adapter = BluetoothCliAdapterSettings.capture(settings)
        # Validated before any component exists.
        self._core_settings = BluetoothManagerCoreSettings.capture(settings)
        # Reconnect latency reset captured and validated once.
        if type(settings.reset_latency_on_reconnect) is not bool:
            raise ValueError('AUDIO.RESET_LATENCY_ON_RECONNECT requires boolean')
        self._reset_latency_on_connect = settings.reset_latency_on_reconnect
        self._latency_reset_values = (AudioSessionSettings.check_latency('AUDIO.LAT1', settings.lat1_default),
                                      AudioSessionSettings.check_latency('AUDIO.LAT2', settings.lat2_default))
        self.settings = settings
        self.logger = context.logger
        self.runtime = context.runtime
        self.event_bus = context.event_bus
        self.backend = backend
        self.device_manager = device_manager
        self.audio_combiner = audio_combiner
        self.packet_loss = packet_loss
        self._connection_delay = connection_delay
        self._reconnect_manager = reconnect_manager
        self._disconnect_on_exit = disconnect_on_exit
        self._reconnect_flag = reconnect
        self._async_manager = async_manager
        self._cmd_settings = cmd_settings
        self._ad_settings = ad_settings
        # bluetoothctl subcommand that dumps controller state (BT.SHOW_CMD),
        # validated nonblank by the captured CLI adapter profile.
        self._bt_show_cmd = self._cli_adapter.show_cmd
        self._audio_start_pool_size = self._worker_settings.audio_start_pool_size
        self._post_connect_pool_size = self._worker_settings.post_connect_pool_size
        self._audio_start_min_primary = self._worker_settings.audio_start_min_primary
        self._audio_start_min_secondary = self._worker_settings.audio_start_min_secondary

        from ..config.defaults import DEFAULTS

        # Cached, validated profile shared by scanner and connector contexts.
        re_new = self._discovery_profile.new_regex
        re_chg = self._discovery_profile.chg_regex
        re_mac = self._discovery_profile.mac_regex
        re_device = self._discovery_profile.device_regex

        primary_devices = self._name_profile.primary_devices
        secondary_devices = self._name_profile.secondary_devices

        self.scan_context = SimpleNamespace(event_bus=self.event_bus, re_new=re_new, re_chg=re_chg, re_device=re_device)
        self.connect_context = SimpleNamespace(
            runtime=self.runtime,
            event_bus=self.event_bus,
            mode_override=context.mode_override,
            re_mac=re_mac,
            volume_value=self._core_settings.volume_value,
            volume_sec_value=self._core_settings.volume_sec_value,
            # Loudness flag from APP.LOUDNESS, resolved once per session
            # (construction key: a change needs a session restart).
            loudness=(session_modes.loudness if session_modes is not None else bool(
                getattr(context, "config", None) is not None
                and context.config.get("APP.LOUDNESS", bool, DEFAULTS['APP']['LOUDNESS'])
            )),
            reconnect=reconnect,
            primary_devices=primary_devices,
            secondary_devices=secondary_devices,
            blacklist=self._name_profile.blacklist,
        )

        # Shared between scanner and connector: a single top-level
        # connection attempt's checkpoints span both classes (MATCH/
        # SUBMIT/WORKER_START are scanner-side, PROCESS_SPAWN/
        # PROCESS_RETURN/RESULT are connector-side), and both need to
        # write into the SAME per-mac timeline for the trace to be
        # meaningful.
        self.connect_tracer = ConnectTracer(self.logger, stale_after=self._trace_settings.trace_stale_after)

        self.scanner = BluetoothScanner(
            scanner_settings, self.scan_context, backend, primary_devices, secondary_devices, self.logger,
            tracer=self.connect_tracer, dfu_settings=self._dfu_profile,
            thread_settings=self._thread_settings,
            # Lets the scanner's dispatch gate consult the actual
            # connection state (device_manager) instead of relying solely
            # on the processed-set dedup -- see BluetoothScanner.
            is_connected=device_manager.is_connected,
        )

        self.gatt = GattManager(gatt_settings, self.logger, backend, device_manager, event_bus=self.event_bus)

        # Create asha_monitor BEFORE connector so it can be passed in.
        # gatt_settings is shared with the GattManager so the reader-thread
        # state-change GATT trigger (asha_monitor) and the manual/reconnect
        # volume paths see the SAME Allow/UUID/Value/Frequency/Modes values.
        self.asha_monitor = AshaMonitor(
            asha_monitor_settings, context, asha_process, packet_loss, backend, device_manager,
            self.logger, reconnect,
            gatt_settings=gatt_settings, thread_settings=self._thread_settings,
            retry_settings=retry_settings,
            requested_volume=requested_volume,
        )
        # Last GUI-requested volume holder (RequestedVolumeState): recorded
        # from the ManualGattTrigger event in register_events below, read by
        # the monitor's poke path and the sink launcher.  None (minimal/test
        # wiring) disables the tracking; every path guards with getattr.
        self.requested_volume = requested_volume

        # ASHA stream-control engine: PipeWire stream state -> AudioControlPoint
        # Start/Stop writes.  Built only when bootstrap supplied the two frozen
        # snapshots; minimal wiring (tests, embeddings without them) keeps the
        # feature entirely inert.  The engine reuses this manager's single
        # backend and device registry; it owns no transport of its own.
        self.stream_control = None
        if asha_control_settings is not None and retry_settings is not None:
            from .asha_control import AshaStreamControlEngine
            self.stream_control = AshaStreamControlEngine(
                asha_control_settings, retry_settings, backend, device_manager,
                self.event_bus, self.logger, thread_settings=self._thread_settings,
                forwarding_gate=forwarding_gate)
            self.asha_monitor.set_stream_control(self.stream_control)
            self.stream_control.start()
        # The forwarding-gate coordinator is owned by the engine lifecycle
        # (begin_shutdown/shutdown forwards above); the manager only exposes
        # the explicit request entry points and forwards teardown.
        self.forwarding_gate = forwarding_gate

        # Dedicated single-worker executor for audio-combiner start requests.
        #
        # Rationale: DeviceConnected is published synchronously from a
        # scanner connect_pool worker thread (see BluetoothConnector.
        # handle_device_found and SecondaryReconnectionManager._worker).
        # The _on_device_connected subscriber runs inline on that thread
        # and calls audio_combiner.start(), which can block for many
        # seconds waiting for pactl sinks to appear.  If it runs on the
        # connect_pool thread, it occupies one of the (by default, 4)
        # connection-attempt workers for the full duration, and under
        # rapid repeated restarts the pool can be exhausted, leaving
        # further connection attempts queued for an unpredictable time.
        #
        # Offloading start() to a dedicated executor (one worker by default):
        #   1. Frees the connect_pool worker immediately after the
        #      device is marked connected.
        #   2. The default single worker serializes these checks. A larger
        #      configured pool does not; the combiner retains its own
        #      start/starting-state guard.
        #   3. Never shares capacity with device-connection work.
        self._audio_start_executor = ThreadPoolExecutor(
            max_workers=self._audio_start_pool_size, thread_name_prefix="audio-start"
        )

        # Dedicated executor for the post-connect tail (trust/pair,
        # discoverable-disable, ASHA startup, secondary GATT volume,
        # connection-delay start).  These operations are all bound by
        # GATT timeouts (BTP.GATT_TIMEOUT defaults to random:6.0,10.0
        # and trust_and_pair makes two sequential calls, worst case
        # ~20s; disable_discoverable_pairable is similar), which is what
        # pinned connect_pool workers for the full ~24s observed on the
        # handle_device_found critical path.
        #
        # Moving the whole tail off the connect_pool worker means the
        # worker is freed as soon as the device is marked connected.
        # Max workers chosen to match the connect_pool default of 4, so
        # the tail can absorb one full cycle's worth of devices while
        # the next cycle's connections are still in flight.
        self._post_connect_executor = ThreadPoolExecutor(
            max_workers=self._post_connect_pool_size, thread_name_prefix="post-connect"
        )

        # Pass asha_monitor to connector for lifecycle coordination,
        # and supply the two executors so the connector's tail dispatch
        # and post-ASHA-start audio retry use the manager's lifecycle-
        # managed pools rather than connector-owned fallbacks.
        self.connector = BluetoothConnector(
            self.connect_context,
            backend,
            device_manager,
            self._connection_delay,
            asha_process,
            packet_loss,
            reconnect_manager,
            connector_settings,
            self.logger,
            async_manager=self._async_manager,
            asha_monitor=self.asha_monitor,
            cmd_settings=cmd_settings,
            audio_start_submitter=lambda: self._audio_start_executor.submit(self._maybe_start_audio),
            post_connect_executor=self._post_connect_executor,
            tracer=self.connect_tracer, dfu_settings=self._dfu_profile,
            removal_policy=removal_policy,
            pair_gate=pair_gate,
        )

        self.connection_monitor = ConnectionMonitor(
            monitor_settings, backend, device_manager, self.event_bus, self.logger,
            thread_settings=self._thread_settings,
        )

        self.scanner.set_device_callback(self.connector.handle_device_found)
        # Connect-failure cooldown dispatch gate: the scanner consults the
        # connector's per-mac failure bookkeeping (pure dict math) BEFORE
        # tracer.match()/processed-set/submit, so a mac whose recent
        # connect attempts failed repeatedly stops burning connect-pool
        # workers, device slots and BlueZ probes on instant re-dispatches
        # (the stale-RPA slot-starvation loop).  Expired cooldown -> the
        # next discovery dispatches normally; a definitive failure starts
        # the cooldown; success/adoption clears the history.
        self.scanner.set_cooldown_check(
            self.connector.connect_failure_cooldown_remaining)
        # PRIMARY_ONLY selected-primary gate: once a primary is in the
        # session, the scanner must not dispatch any other MAC.
        self.scanner.set_selected_primary_check(self._scanner_selected_primary)
        # Capacity gate: with every APP.MAX_DEVICES slot taken by a connected or
        # connecting application device, the scanner stops looking (and never
        # re-dispatches a connected device that changed its address).  Devices
        # outside the configuration are not in the device table, so they never
        # count towards the limit.
        self.scanner.set_capacity_check(self.device_manager.is_full)
        # ASHA-critical/timeout teardown must be able to release the
        # torn-down macs from the scanner's processed set -- otherwise a
        # torn-down primary is rejected from every future rediscovery
        # ("deduplicated: already in scanner processed set") and can
        # never reconnect, so ASHA can never be started again either.
        self.asha_monitor.set_scanner(self.scanner)

        self._pair_mode = False
        self._disable_advert = False
        self._use_dbus = self._core_settings.use_dbus
        # Store original context for live mode_override updates
        self._bt_context = context

        # Cache config values for initialize_bluetooth and stop
        # Immutable copies from the construction snapshot; later carrier or
        # source edits cannot change initialization or exit commands.
        adapter = self._cli_adapter
        self._bt_init_commands = adapter.init_commands
        self._bt_pair_init_commands = adapter.pair_init_commands
        self._bt_normal_agent_cmd = adapter.normal_agent_cmd
        self._bt_pairable_on_cmd = adapter.pairable_on_cmd
        self._bt_init_poll_interval = adapter.init_poll_interval
        self._bt_powered_on_marker = adapter.powered_on_marker
        self._bt_init_powered_timeout = adapter.init_powered_timeout
        self._btp_bluetoothctl_cmd = self._core_settings.bluetoothctl_cmd
        self._bt_agent_off_cmd = adapter.agent_off_cmd
        self._bt_power_off_cmd = adapter.power_off_cmd
        self._bt_pairable_off_cmd = adapter.pairable_off_cmd
        # Cache RECONN.SECONDARY_ENABLED for hot path
        self._reconn_secondary_enabled = self._core_settings.reconn_secondary_enabled

    # ------------------------------------------------------------------
    # Forwarding-hold integration: explicit stream-recovery entry points
    # (the manager-level API the GUI/console/tests call; the engine owns
    # the actual sequence)
    # ------------------------------------------------------------------
    def request_stream_recovery(self, source='manual') -> bool:
        """Ask the stream-control engine for a coordinated ASHA stream
        recovery: acknowledged forwarding hold, Stop, Start, release on
        confirmed readiness -- without any user-facing pause/resume.

        Returns False (never raises) when stream control is not wired or the
        request was rejected; see AshaStreamControlEngine.request_stream_recovery.
        """
        stream_control = getattr(self, "stream_control", None)
        if stream_control is None:
            self.logger.warning(
                '[ASHA-CONTROL] stream recovery requested from %s but the '
                'stream-control engine is not wired', source)
            return False
        return stream_control.request_stream_recovery(source=source)

    def request_asha_start(self, macs=None, source='manual') -> bool:
        """Ask the stream-control engine to dispatch the ASHA Start command
        now, without waiting for a PipeWire playback-state transition (the
        replacement for the manual STREAMING -> PAUSED -> STREAMING cycle)."""
        stream_control = getattr(self, "stream_control", None)
        if stream_control is None:
            self.logger.warning(
                '[ASHA-CONTROL] start requested from %s but the stream-control '
                'engine is not wired', source)
            return False
        return stream_control.request_start(macs=macs, source=source)

    @property
    def _in_partial_restart(self) -> bool:
        return self.asha_monitor._in_partial_restart

    @_in_partial_restart.setter
    def _in_partial_restart(self, value: bool):
        self.asha_monitor._in_partial_restart = value

    def set_loudness(self, loud):
        self.connect_context.loudness = loud
        self.gatt.set_loudness(loud)

    def set_clean_state(self, clean):
        self.asha_monitor.set_clean_state(clean)

    def set_disable_advertisement(self, disable):
        self._disable_advert = disable

    def set_primary_only(self, primary):
        if primary:
            self.connect_context.mode_override = "primary_only"
            self._bt_context.mode_override = "primary_only"

    def set_secondary_only(self, secondary):
        if secondary:
            self.connect_context.mode_override = "secondary_only"
            self._bt_context.mode_override = "secondary_only"

    def set_pair_mode(self, pair):
        self._pair_mode = pair

    def set_reset_on_failure(self, value):
        self.connector.set_reset_on_failure(value)

    def begin_shutdown(self):
        """Signal process-terminal shutdown to subsystems that need it.

        Idempotent forwards, all called once from Application.shutdown()
        BEFORE the service container stops services:

        * connector.begin_shutdown() -- aborts an in-flight post-connect
          tail (_run_post_connect_tail), whose trust_and_pair /
          disable_discoverable_pairable steps are each bound by
          BTP.GATT_TIMEOUT (default random:6.0,10.0), so a straggling
          tail could pin a post-connect worker past Application.
          shutdown() and, via the process-wide ThreadPoolExecutor atexit
          join, force the shutdown watchdog to os._exit(1).

        * reconnect_manager.begin_shutdown() -- sets every secondary
          reconnect worker's stop event and cancels its in-flight
          cross-thread futures while the shared loop can still deliver
          the cancellation.  Without this EARLY forward, a worker
          sitting between two attempts observed no stop signal until
          the container reached reconnect's own stop() -- AFTER this
          manager's stop() had closed the backend -- and could issue a
          fresh `bluetoothctl connect` (and on success a GATT volume
          write) during terminal teardown.  The current bounded attempt
          still finishes; no new attempt starts.

        * asha_monitor.begin_shutdown() -- marks the ASHA teardown as
          process-terminal, which is what selects the PERSIST_ON_EXIT
          mode in AshaMonitor.stop(): with ASHA.PERSIST_ON_EXIT=true the
          subprocess is intentionally left alive (reader still stopped
          and joined, Python fds released, session recorded as
          detached); with false the graceful signal/drain/reap sequence
          runs.  Partial restarts do not call begin_shutdown and keep
          the historical full-teardown stop().
        """
        recovery = getattr(self, "controller_recovery", None)
        if recovery is not None:
            recovery.begin_shutdown()
        reconnect = getattr(self, "_reconnect_manager", None)
        if reconnect is not None:
            try:
                reconnect.begin_shutdown()
            except Exception:
                # The forward must never break the connector/asha_monitor
                # teardown signals below; the manager's own stop() still
                # calls stop_all() later.
                self.logger.error(
                    "Reconnect begin_shutdown forward failed", exc_info=True)
        self.connector.begin_shutdown()
        self.asha_monitor.begin_shutdown()
        # REMOVAL policies: freeze failure-path removals past the shutdown
        # barrier (the ON_EXIT removal itself runs later in
        # Application.shutdown(), which is why this barrier does not lock the
        # exit path).  Idempotent; absent policy (minimal wiring) skipped.
        removal = getattr(self, "removal_policy", None)
        if removal is not None:
            removal.begin_shutdown()
        # Stream control: reject new Start/Stop work and invalidate pending
        # retries.  Idempotent, like the two forwards above.  Late-wired
        # collaborator: minimal wiring never has it.  The forwarding-gate
        # coordinator follows the engine's begin_shutdown.
        stream_control = getattr(self, "stream_control", None)
        if stream_control is not None:
            stream_control.begin_shutdown()

    def start(self):
        lifecycle = getattr(self, "dbus_lifecycle", None)
        if lifecycle is not None and lifecycle.agent and not lifecycle.started:
            raise RuntimeError("Agent1 startup must complete before BluetoothManager.start")
        manual = getattr(self, "manual_gatt", None)
        if manual is not None:
            manual.start()
        readback = getattr(self, "gatt_readback", None)
        if readback is not None:
            readback.start()
        self.scanner.start()
        self.connection_monitor.start()
        if hasattr(self.backend, "pool") and hasattr(self.backend.pool, "start"):
            self.backend.pool.start()
        if not self._disable_advert:
            self.start_advertising()
        self.asha_monitor.start()

    def stop(self):
        readback = getattr(self, "gatt_readback", None)
        if readback is not None:
            if self._in_partial_restart:
                readback.pause()
            else:
                readback.shutdown()
        manual = getattr(self, "manual_gatt", None)
        if manual is not None:
            # Drain only manual writes before teardown; partial restart reuses it.
            if self._in_partial_restart:
                manual.pause()
            else:
                manual.shutdown()
        self.stop_advertising()
        self.scanner.stop(permanent=not self._in_partial_restart)
        self.connection_monitor.stop()
        self.asha_monitor.stop()

        # Full shutdown also stops the stream-control worker; a partial
        # restart keeps it alive because bluetooth.start() runs again and
        # the next reader session re-baselines it.  Late-wired collaborator:
        # minimal wiring (tests, embeddings without bootstrap) never has it.
        stream_control = getattr(self, "stream_control", None)
        if stream_control is not None and not self._in_partial_restart:
            stream_control.shutdown()

        lifecycle = getattr(self, "dbus_lifecycle", None)
        optional_enabled = lifecycle is not None and lifecycle.enabled
        if optional_enabled and self._disconnect_on_exit and not self._in_partial_restart:
            # Additive path: each CLI action remains attempted even if another fails.
            for cmd in (self._bt_agent_off_cmd, self._bt_power_off_cmd):
                if cmd:
                    try:
                        cached_cmd(cmd, ttl=0, cmd_settings=self._cmd_settings)
                    except Exception as exc:
                        self.logger.warning("Bluetooth shutdown CLI %s failed: %s", cmd, exc)
            lifecycle.disconnect()
        if lifecycle is not None and not self._in_partial_restart:
            lifecycle.close()

        if self._in_partial_restart:
            # Keep the D-Bus proxy (worker thread, GLib mainloop thread
            # and the connection) alive -- a partial restart calls
            # bluetooth.start() again.  Only reopen the CLI pool.
            if hasattr(self.backend, "close_pool"):
                self.backend.close_pool(permanent=False)
        else:
            # Full shutdown: stop the backend completely (D-Bus proxy:
            # stop accepting calls, join the worker, quit the GLib
            # mainloop, close the connection; plus the CLI pool).
            if hasattr(self.backend, "stop"):
                self.backend.stop()
            elif hasattr(self.backend, "close_pool"):
                self.backend.close_pool(permanent=True)

        if not self._in_partial_restart:
            self.gatt.shutdown()

            # Tear down the audio-start and post-connect executors only on
            # full shutdown.  ThreadPoolExecutor cannot be restarted once
            # shut down, and partial restarts call bluetooth.start() again,
            # so these must survive partial restarts.
            #
            # cancel_futures was added in Python 3.9; the fallback for
            # older versions is unreachable under requires-python >= 3.10
            # and is kept as is.  Without cancel_futures, queued tasks would run
            # after shutdown completes and hit already-stopped services
            # (e.g. the async event loop), producing misleading errors
            # long after "Application shutdown complete" has logged.
            try:
                self._audio_start_executor.shutdown(wait=False, cancel_futures=True)
            except TypeError:
                self._audio_start_executor.shutdown(wait=False)

            try:
                self._post_connect_executor.shutdown(wait=False, cancel_futures=True)
            except TypeError:
                self._post_connect_executor.shutdown(wait=False)

            # Close the connector's owned fallback executor (no-op when
            # the manager supplied one, which is the production path --
            # but this makes the connector's lifecycle correct in
            # isolation too, e.g. in tests or minimal wiring).
            self.connector.close()

        if not self._use_dbus:
            if self._disconnect_on_exit and not self._in_partial_restart and not optional_enabled:
                if self._bt_agent_off_cmd:
                    cached_cmd(self._bt_agent_off_cmd, ttl=0, cmd_settings=self._cmd_settings)
                if self._bt_power_off_cmd:
                    cached_cmd(self._bt_power_off_cmd, ttl=0, cmd_settings=self._cmd_settings)
            if not self._in_partial_restart and self._bt_pairable_off_cmd:
                cached_cmd(self._bt_pairable_off_cmd, ttl=0, cmd_settings=self._cmd_settings)

    def shutdown(self):
        self.stop()

    def pause_controller_discovery(self):
        """Only the opt-in controller cycle; retain Agent1, pools and ASHA."""
        self.scanner.stop(permanent=False)
        self.stop_advertising()

    def resume_controller_discovery(self):
        if not self._disable_advert:
            self.start_advertising()
        self.scanner.start()

    def start_advertising(self):
        if self._disable_advert:
            return
        self._ad_obj, self._adv_loop, self._adv_thread = start_advertising(self._ad_settings, self.backend, disable=False)

    def stop_advertising(self):
        if getattr(self, "_ad_obj", None):
            stop_advertising(
                self._ad_obj,
                self._adv_loop,
                self._adv_thread,
                self.backend,
                # Adapter path, manager interface and join
                # budget come from the advertisement's own validated profile.
            )
            self._ad_obj = None
            self._adv_loop = None
            self._adv_thread = None

    def initialize_bluetooth(self):
        self.logger.info("Initializing Bluetooth...")
        lifecycle = getattr(self, "dbus_lifecycle", None)
        if lifecycle is not None:
            lifecycle.start()
        if self._use_dbus and hasattr(self.backend, "_proxy"):
            self.backend._proxy.start_transport()
            return
        for cmd in self._bt_init_commands:
            cached_cmd(cmd, ttl=0, cmd_settings=self._cmd_settings)
        if self._pair_mode:
            for cmd in self._bt_pair_init_commands:
                cached_cmd(cmd, ttl=0, cmd_settings=self._cmd_settings)
        else:
            if self._bt_normal_agent_cmd:
                cached_cmd(self._bt_normal_agent_cmd, ttl=0, cmd_settings=self._cmd_settings)
        if self._bt_pairable_on_cmd:
            cached_cmd(self._bt_pairable_on_cmd, ttl=0, cmd_settings=self._cmd_settings)

        interval = self._bt_init_poll_interval
        marker = self._bt_powered_on_marker
        deadline = time.monotonic() + self._bt_init_powered_timeout
        show = [*self._btp_bluetoothctl_cmd, self._bt_show_cmd]
        while True:
            out = cached_cmd(show, ttl=0, cmd_settings=self._cmd_settings)
            if marker in (out or ""):
                break
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                self.logger.warning("Adapter not powered on; continuing")
                break
            # The last sleep is clipped so the final check happens at the deadline.
            time.sleep(min(interval, remaining))
        self.logger.info("Bluetooth initialized")

    def clear_processed(self):
        self.scanner.clear_processed()

    def register_events(self):
        # NOTE: GattTrigger is intentionally NOT wired to
        # gatt.trigger_volume() anymore.  The state-change GATT trigger
        # is now the exact in-reader mechanism on AshaMonitor
        # (_handle_state_change_gatt -> fire_gatt_for_all_devices), with
        # the one-shot flag, the --clean-state and GATT.Allow gates and
        # per-device poke threads.  Wiring the batcher here as well would
        # double-write every state change.  GattTrigger remains published
        # as an observability event; ManualGattTrigger (GUI) and the
        # reconnect volume restore keep using GattManager.
        self.event_bus.subscribe("ManualGattTrigger", self._on_manual_gatt_trigger)
        self.event_bus.subscribe("AshaRestart", lambda e: self.asha_monitor.restart())
        # Start the output reader when ASHA comes up.  Without this the
        # reader only ever started if ASHA happened to be running when
        # BluetoothManager.start() ran (start() no-ops while asha_handle
        # is None), so after a normal connect-driven ASHA startup nothing
        # ever read the subprocess output: no [SINK-OUTPUT] logging, no
        # stats/packet-loss feed, and the timeout_qs watchdog never
        # armed.  asha_monitor.start() is idempotent (checks
        # asha_handle/_reader_thread under asha_lock), so a redundant
        # event is harmless.
        self.event_bus.subscribe("AshaStarted", lambda e: self.asha_monitor.start())
        self.event_bus.subscribe("DeviceConnected", self._on_device_connected)
        self.event_bus.subscribe("DeviceDisconnected", self._on_device_disconnected)
        # GATT trigger reliability: re-arm the ASHA monitor's
        # one-shot GATT trigger on every authoritative device loss.
        # The one-shot guards ONE poke sequence per device-connection
        # session; its only re-arm paths used to be two sink stdout
        # markers that the real sink does not print for every disconnect
        # shape, so a reconnect the sink survived never triggered again.
        # Runs on the publisher's thread (ConnectionMonitor); the flag
        # is lock-guarded inside the monitor.
        self.event_bus.subscribe(
            "DeviceDisconnected", self.asha_monitor.rearm_on_device_disconnected)
        # Stream control: a device loss ends that device's pending
        # Start/Stop attempts (the others are unaffected); a reconnected
        # device follows the configured re-trigger policy, which is
        # conservative (no command) by default.  Late-wired collaborator:
        # minimal wiring never has it.
        stream_control = getattr(self, "stream_control", None)
        if stream_control is not None:
            self.event_bus.subscribe(
                "DeviceDisconnected",
                lambda e: self.stream_control.on_device_disconnected(getattr(e, 'mac', '')))
            self.event_bus.subscribe(
                "DeviceConnected",
                lambda e: self.stream_control.on_device_connected(getattr(e, 'mac', '')))
        # Field direction (2026-10-16): a new ASHA connection invalidates the
        # outstanding volume-poke reattempts (remaining sequence repetitions
        # and pending RETRY.VOLUME_* attempts) of sequences started under the
        # previous connection set.  The stream-control engine's reattempt
        # invalidation runs in its own DeviceConnected subscriber above.
        # Cheap, lock-guarded inside the monitor, never raises.
        self.event_bus.subscribe(
            "DeviceConnected",
            lambda e: self.asha_monitor.on_device_connected(getattr(e, 'mac', '')))
        # Field direction (2026-10-16): record the last volume requested
        # through the GTK UI.  The REQUEST is the signal (not the write
        # outcome): the GATT trigger pokes this byte and the next sink
        # launch feeds it converted with hex_to_volume, so both automatic
        # paths stay consistent with the GTK request.  record() validates
        # and normalizes under its own lock and never raises; a malformed
        # event is ignored, never fatal.
        requested_volume = getattr(self, "requested_volume", None)
        if requested_volume is not None:
            def _record_requested_volume(event, _holder=requested_volume):
                _holder.record(getattr(event, 'volume', ''))
            self.event_bus.subscribe("ManualGattTrigger", _record_requested_volume)

    def _on_manual_gatt_trigger(self, event):
        manual = getattr(self, "manual_gatt", None)
        if manual is None:
            self.logger.warning("GTK GATT controller unavailable; request skipped")
            return
        manual.submit(getattr(event, "volume", ""), getattr(event, "request_id", 0))

    def _scanner_selected_primary(self):
        """MAC of the connected primary when PRIMARY_ONLY is on, else None.

        Wired into the scanner's dispatch gate so alternates are not
        submitted to the connect pool once a valid primary is in the
        session.  Returns None in every other mode so the gate is a
        no-op.
        """
        if self.connect_context.mode_override != "primary_only":
            return None
        try:
            for mac, _name, dtype in self.device_manager.list_connected():
                if dtype == "primary":
                    return mac
        except Exception:
            return None
        return None

    def _on_device_connected(self, event):
        # Hand off the audio-combiner start to the dedicated executor.
        # See __init__ for the rationale.  The check is deliberately
        # inside _maybe_start_audio so it runs on the executor thread
        # against current state, not state at submit time.
        try:
            self._audio_start_executor.submit(self._maybe_start_audio)
        except RuntimeError:
            # A DeviceConnected that arrives after terminal shutdown has
            # shut the executor down (stop()) is a shutdown race, not an
            # error.  Any other submit failure propagates unchanged.
            if not self.runtime.shutdown_event.is_set():
                raise
            self.logger.debug(
                "DeviceConnected %s during shutdown: audio-start executor "
                "already shut down; ignored", getattr(event, "mac", None))
            return

        mac = getattr(event, "mac", None)
        if (mac
                and self.connect_context.mode_override == "primary_only"
                and self.device_manager.get_device_type(mac) == "primary"):
            # Cancel queued alternate dispatches and mark any in-flight
            # alternate connect irrelevant.  Never cancels the primary.
            cancel = getattr(self.scanner, "cancel_pending_except", None)
            if callable(cancel):
                try:
                    cancel(mac)
                except Exception:
                    self.logger.debug(
                        "cancel_pending_except failed for primary %s", mac,
                        exc_info=True)
            suppress = getattr(self.connector, "suppress_obsolete_alternates", None)
            if callable(suppress):
                try:
                    suppress(mac)
                except Exception:
                    self.logger.debug(
                        "suppress_obsolete_alternates failed for primary %s",
                        mac, exc_info=True)

        if self._reset_latency_on_connect:
            default_lat1, default_lat2 = self._latency_reset_values
            if getattr(self.audio_combiner, "manages_runtime_latencies", None) is not True:
                self.runtime.set_latencies(default_lat1, default_lat2)
            self.audio_combiner.set_latencies(
                default_lat1, default_lat2, source="manual")

    def _maybe_start_audio(self):
        # Runs on the dedicated audio-start executor. Only its default
        # single-worker configuration serializes these readiness checks.
        try:
            if (self.device_manager.primary_count() >= self._audio_start_min_primary
                    and self.device_manager.secondary_count() >= self._audio_start_min_secondary):
                if not self.audio_combiner.is_running():
                    self.audio_combiner.start()
        except Exception:
            self.logger.error("Audio start task failed", exc_info=True)

    def _release_scanner_dedup(self, mac: str) -> bool:
        """Release one mac from the scanner's processed set.

        The Task-19 lever (Scanner.release_processed), now also driven
        by device loss.  Returns True when a wired scanner's
        release_processed actually ran; tolerates minimal/test wiring
        without a scanner (returns False) and never raises.
        """
        release = getattr(getattr(self, "scanner", None), "release_processed", None)
        if not callable(release):
            return False
        try:
            release(mac)
        except Exception:
            self.logger.debug(
                "Scanner processed-set release failed for %s", mac, exc_info=True)
            return False
        return True

    def release_lost_device(self, mac: str, name: str, dtype: str):
        """Device-loss cleanup shared by every path that ends a session.

        Runs for a monitor-detected loss (_on_device_disconnected) and
        for a device the ASHA sink removed (Application.
        _on_asha_remove_device).  That second path removes the device
        from the DeviceManager itself, so ConnectionMonitor never
        publishes DeviceDisconnected for it; without this call the mac
        stayed in the scanner processed set (APP.PROCESSED_TTL=0) and
        every rediscovery was rejected as "deduplicated" whenever no
        partial restart followed (secondary reconnect disabled or given
        up, primary with APP.RECONNECT=false).  Idempotent.
        """
        # FIX (real-hardware 2026-09-21 12:46:40-12:47:49, "no attempts
        # reconnecting back afterwards"): a device loss used to remove
        # the device from the session but left its mac in the scanner's
        # processed set forever (APP.PROCESSED_TTL=0, success never
        # releases), so every later rediscovery was rejected with
        # "deduplicated: already in scanner processed set" -- the aid
        # advertised every 2s for 70s+ while the system dispatched
        # nothing and ASHA sat unreachable.  Release the mac so the
        # next discovery re-dispatches a fresh connect.  Idempotent and
        # safe in every state: if the device is actually still
        # connected, the redispatch ends in the adopt probe (no connect
        # issued); if it is gone, this is the reconnect the user asked
        # for.  Released BEFORE the other reactions so the dispatch
        # gate is open as early as possible.
        if self._release_scanner_dedup(mac):
            self.logger.info(
                "[RECONNECT] %s (%s) lost: released from scanner dispatch "
                "dedup so rediscovery can reconnect it", name, mac)

        # Session end for this mac also ends its tracer state.  The
        # CONNECTED mark must stop gating the scanner's get_state dispatch
        # dedup once the device is gone -- get_state() returning None is
        # read by the scanner exactly like a fresh device (reconnect
        # eligible).  Without this forget, a disconnected mac's CONNECTED
        # state would survive indefinitely (it is deliberately never aged
        # out: a live session can outlast any retention window).  Same
        # defensive style as the connector hook below -- minimal/test
        # wiring without a tracer, or a NullConnectTracer (no forget),
        # is skipped.  Applies to every dtype: primary and secondary
        # sessions end the same way.  Idempotent; forget() cannot raise.
        tracer_forget = getattr(
            getattr(self, "connect_tracer", None), "forget", None)
        if callable(tracer_forget):
            tracer_forget(mac)

        # PRIMARY_ONLY episode end: when the primary that won the
        # PRIMARY_ONLY selection disconnects, the alternates it
        # suppressed are legitimate candidates again.  Without this
        # clear the per-mac obsolete marks would outlive the episode and
        # every later attempt for those MACs would be cancelled as
        # "obsolete alternate; primary already selected" even with no
        # primary connected (permanent liveness dead-end).  Idempotent;
        # no-op when nothing was marked.  Tolerates minimal/test wiring
        # without a connector (same contract as _release_scanner_dedup
        # above): never raises, nothing to clear anyway.
        clear_obsolete = getattr(
            getattr(self, "connector", None), "clear_obsolete_alternates", None)
        if dtype == "primary" and callable(clear_obsolete):
            clear_obsolete()

    def _on_device_disconnected(self, event):
        mac = event.mac
        name = event.device_name
        dtype = event.dtype

        self.release_lost_device(mac, name, dtype)

        # REMOVAL.ON_UNEXPECTED_DISCONNECT: an optional policy-driven BlueZ
        # removal for monitor-reported device loss while the application keeps
        # running. Runs on this (connection-monitor) thread through the
        # canonical backend.remove path; the intentionally-removed mark then
        # keeps the scanner from rediscovering the unpaired device into a
        # reconnect loop. Disabled by default; absent policy (minimal/test
        # wiring) changes nothing.
        removal = getattr(self, "removal_policy", None)
        if removal is not None:
            try:
                removal.remove_for_unexpected_disconnect(mac)
            except Exception:
                # A removal failure never changes the existing reconnect flow.
                self.logger.debug(
                    "Unexpected-disconnect removal for %s failed", mac,
                    exc_info=True)

        if self.audio_combiner.is_running() and (
            self.device_manager.primary_count() == 0 or self.device_manager.secondary_count() == 0
        ):
            if self.audio_combiner.is_running():
                self.audio_combiner.stop()

        self._connection_delay.handle_disconnect(dtype, self.device_manager)

        # Use cached instance variable instead of config.get() in hot path
        if dtype == "secondary" and self._reconn_secondary_enabled:
            # An intentionally removed device is not reconnected: the removal
            # policy decided, and a reconnect worker here would fight it into
            # a reconnect/pair/remove loop. Other devices are unaffected.
            if not (removal is not None and removal.is_intentionally_removed(mac)):
                self._reconnect_manager.start(mac, name)
            else:
                self.logger.info(
                    "[REMOVAL] %s intentionally removed; secondary reconnect "
                    "suppressed", mac)

        if dtype == "primary" and self._reconnect_flag:
            self.logger.info("Primary device lost, scheduling restart")
            self.runtime.request_restart()
