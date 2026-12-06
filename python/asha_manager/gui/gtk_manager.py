"""GTK UI lifecycle manager - runs GTK in its own policy-controlled thread.

Closing the window does NOT terminate the ASHA session.
The UI can be reopened/recreated later in the same session.
"""
import threading
import time

try:
    import gi
    gi.require_version("Gtk", "4.0")
    from gi.repository import GLib, Gtk
    HAS_GTK = True
except (ImportError, ValueError):
    HAS_GTK = False


from ..config.defaults import DEFAULTS
from ..config.settings import GtkSettings, ThreadSettings


class GtkUIManager:
    """Manages the GTK UI lifecycle independently from the ASHA session."""

    def __init__(self, session_config, logger, runtime, device_manager,
                 event_bus, audio_combiner, change_handler=None,
                 save_callback=None, settings=None, show_latency_controls=True, readback=None, gatt_readiness=None, thread_settings=None,
                 latency_defaults=None):
        self._thread_settings = ThreadSettings.capture(thread_settings)
        # Configured (lat1, lat2) for Reset, from the bootstrap audio-session
        # snapshot. None keeps the resolver read for direct
        # embeddings.
        if latency_defaults is not None:
            from ..config.settings import AudioSessionSettings
            latency_defaults = tuple(latency_defaults)
            if len(latency_defaults) != 2:
                raise ValueError('latency_defaults requires (AUDIO.LAT1, AUDIO.LAT2)')
            latency_defaults = (AudioSessionSettings.check_latency('AUDIO.LAT1', latency_defaults[0]),
                                AudioSessionSettings.check_latency('AUDIO.LAT2', latency_defaults[1]))
        elif hasattr(session_config, '_resolver'):
            # Direct embeddings without the bootstrap snapshot: the configured
            # (not session-overlay) values are resolved once here, unvalidated.
            resolver = session_config._resolver
            latency_defaults = (resolver.get("AUDIO.LAT1", int, DEFAULTS["AUDIO"]["LAT1"], cli_key="lat1"),
                                resolver.get("AUDIO.LAT2", int, DEFAULTS["AUDIO"]["LAT2"], cli_key="lat2"))
        self._latency_defaults = latency_defaults
        # Configured automatic GATT.VOLUME_VALUE shown as the initial entry
        # text; resolved once per manager, not per window.
        self._configured_gatt_volume = self.configured_gatt_volume(session_config)
        if settings is None:
            settings = GtkSettings.from_config(session_config)
        settings = GtkSettings.capture(settings)
        self.settings = settings
        self._factory_window_title = DEFAULTS['GTK']['WINDOW_TITLE']
        self._gatt_row_max_width = settings.gatt_row_max_width
        self._gatt_only_title = settings.gatt_only_title
        self.gatt_readiness = gatt_readiness
        self._gatt_has_request = False
        self.readback = readback
        self._readback_label = None
        self.show_latency_controls = bool(show_latency_controls)
        self._gatt_request_seq = 0
        self.config = session_config
        self.logger = logger
        self.runtime = runtime
        self.device_manager = device_manager
        self.event_bus = event_bus
        self.audio_combiner = audio_combiner
        self.change_handler = change_handler
        self.save_callback = save_callback
        self._widget_create_timeout = settings.widget_create_timeout
        self._widget_poll_interval = settings.widget_poll_interval
        self._restart_close_timeout = settings.restart_close_timeout
        self._thread_join_timeout = settings.thread_join_timeout
        self._keep_on_reconnect = settings.keep_on_reconnect
        self._application_id = settings.application_id
        self._window_title = settings.window_title
        self._window_width = settings.window_width
        self._window_height = settings.window_height
        self._margin = settings.margin
        self._latency_min = settings.latency_min
        self._latency_max = settings.latency_max
        self._latency_step = settings.latency_step
        self._layout_spacing = settings.layout_spacing
        self._gatt_volume_entry_max_len = settings.gatt_volume_entry_max_len
        self._window_ready_poll_slice = settings.window_ready_poll_slice

        self.coordinates_dbus = False
        self._context_ready = threading.Event()
        self._gtk_thread: threading.Thread | None = None
        self._gtk_app = None
        self._window = None
        self._running = False
        self._stop_requested = False
        self._lock = threading.RLock()
        self._window_ready = threading.Event()

        self._spin1 = None
        self._spin2 = None
        self._device_list = None
        self._restarting = False

        self._sub_tokens = []
        self._subscribe_events()

    def _subscribe_events(self):
        self._sub_tokens.append(self.event_bus.subscribe("ManualGattResult", self._on_manual_gatt_result))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "DeviceConnected", lambda e: self._update_device_list()))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "DeviceDisconnected",
                lambda e: self._update_device_list()))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "LatencyAdjusted", self._on_latency_event))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "UserLatencyChange", self._on_latency_event))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "ConfigChanged", self._on_config_changed))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "AshaRestart", self._on_asha_restart))
        self._sub_tokens.append(
            self.event_bus.subscribe(
                "ManualLatencyChange", self._on_manual_latency_change))

    def _on_latency_event(self, event):
        if self._stop_requested:
            return
        if getattr(event, "asha_latency", None) is None:
            return
        if self._spin1 and self._spin2:
            def _apply():
                if self._stop_requested:
                    return False
                try:
                    current1, current2 = self.runtime.get_latencies()
                    self._spin1.set_value(current1)
                    self._spin2.set_value(current2)
                except Exception:
                    self.logger.exception(
                        "Failed to update GTK latency controls")
                return False
            GLib.idle_add(_apply)

    def _on_asha_restart(self, event):
        if self._stop_requested:
            return
        if self._window is None:
            return
        if self._keep_on_reconnect:
            return
        # Schedule the existing restart-driven close. This callback does not
        # reopen the window or create a new GLib dispatcher.
        win = self._window
        def _close():
            if self._stop_requested:
                return False
            try:
                if self._window is win:
                    self._window.close()
                    with self._lock:
                        self._window = None
                        self._spin1 = None
                        self._spin2 = None
                        self._device_list = None
                        self._gatt_volume_entry = None
                        self._gatt_status_label = None
                        self._window_ready.clear()
            except Exception:
                self.logger.exception("Failed to close GTK window")
            return False
        GLib.idle_add(_close)

    def _on_manual_latency_change(self, event):
        if self._stop_requested:
            return
        lat1 = getattr(event, "new_asha", None)
        lat2 = getattr(event, "new_bt", None)
        if lat1 is None or lat2 is None:
            return
        if self._spin1 and self._spin2:
            def _apply():
                if self._stop_requested:
                    return False
                try:
                    self._spin1.set_value(lat1)
                    self._spin2.set_value(lat2)
                except Exception:
                    self.logger.exception(
                        "Failed to update GTK latency controls")
                return False
            GLib.idle_add(_apply)

    def _on_config_changed(self, event):
        if self._stop_requested:
            return
        if event.key.startswith("GTK.") or event.key.startswith(
                "GTK_APP."):
            pass
        elif event.key in ("AUDIO.LAT1", "AUDIO.LAT2"):
            if self._spin1 and self._spin2:
                def _apply():
                    if self._stop_requested:
                        return False
                    try:
                        lat1, lat2 = self.runtime.get_latencies()
                        self._spin1.set_value(lat1)
                        self._spin2.set_value(lat2)
                    except Exception:
                        self.logger.exception(
                            "Failed to update GTK latency controls")
                    return False
                GLib.idle_add(_apply)

    def open_ui(self):
        """Create and show the GTK window.  Idempotent if already open."""
        if not HAS_GTK:
            self.logger.error("GTK not available")
            return False
        with self._lock:
            if self._running and self._window is not None:
                def _present():
                    try:
                        self._window.present()
                    except Exception:
                        pass
                    return False
                GLib.idle_add(_present)
                return True
            need_spawn = (self._gtk_thread is None or
                          not self._gtk_thread.is_alive() or
                          (not self.coordinates_dbus and self._gtk_app is None))
            if need_spawn:
                self._stop_requested = False
                self._window_ready.clear()
                self._gtk_thread = threading.Thread(
                    target=self._gtk_main, daemon=self._thread_settings.use_daemon_threads, name="gtk-ui")
                self._gtk_thread.start()
            else:
                GLib.idle_add(self._create_window)
        # Wait for window creation without holding the lock.
        # Use short Event timeouts so a concurrent destroy() (which sets
        # _stop_requested) doesn't stall us for the full duration.
        deadline = time.monotonic() + self._widget_create_timeout
        while time.monotonic() < deadline and not self._stop_requested:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            if self._window_ready.wait(timeout=min(remaining, self._window_ready_poll_slice)):
                break
        with self._lock:
            return self._window is not None and not self._stop_requested

    def close_ui(self):
        if self.readback is not None:
            self.readback.close_window()
        if not HAS_GTK:
            return
        with self._lock:
            win = self._window
            if win is None:
                return

        def _close():
            with self._lock:
                if self._window is not win:
                    return False
            try:
                win.close()
            except Exception:
                pass
            with self._lock:
                if self._window is win:
                    self._window = None
                    self._spin1 = None
                    self._spin2 = None
                    self._device_list = None
                    self._gatt_volume_entry = None
                    self._gatt_status_label = None
                    self._window_ready.clear()
            return False
        GLib.idle_add(_close)

    def restart_ui(self):
        """Restart the GTK UI: close and recreate the window.

        The ASHA session/backend is never affected.  Safe to call when
        the GUI is already closed.
        """
        if not HAS_GTK:
            return False
        with self._lock:
            if self._restarting:
                return False
            self._restarting = True
        try:
            self.close_ui()
            deadline = time.monotonic() + self._restart_close_timeout
            while self.is_open() and time.monotonic() < deadline:
                time.sleep(self._widget_poll_interval)
            return self.open_ui()
        except Exception as e:
            self.logger.error("GUI restart failed: %s", e, exc_info=True)
            return False
        finally:
            self._restarting = False

    def is_open(self) -> bool:
        with self._lock:
            return self._window is not None

    def destroy(self):
        if self.readback is not None:
            self.readback.close_window()
        self._stop_requested = True
        self._window_ready.set()  # Wake up any open_ui() waiters
        # Unsubscribe from all event-bus callbacks so nothing fires
        # after the UI is torn down.
        for unsub in self._sub_tokens:
            try:
                unsub()
            except Exception:
                pass
        self._sub_tokens.clear()
        if not HAS_GTK:
            return
        self.close_ui()
        if self._gtk_app:
            def _quit():
                try:
                    self._gtk_app.quit()
                except Exception:
                    pass
                return False
            GLib.idle_add(_quit)
        if self._gtk_thread:
            self._gtk_thread.join(timeout=self._thread_join_timeout)
            self._gtk_thread = None

    def is_ui_thread(self):
        return threading.current_thread() is self._gtk_thread

    def context_is_ready(self):
        """A dispatched GTK activation confirms ownership, not a startup sleep."""
        return (self._context_ready.is_set() and self._running
                and self._gtk_thread is not None and self._gtk_thread.is_alive())

    def _gtk_main(self):
        self._running = True
        try:
            self._gtk_app = Gtk.Application(application_id=self._application_id)
            if self.coordinates_dbus:
                # Closing/restarting the window must not stop D-Bus dispatch.
                self._gtk_app.connect("startup", lambda app: app.hold())
            self._gtk_app.connect("activate", self._on_activate)
            self._gtk_app.connect("shutdown", self._on_shutdown)
            self._gtk_app.run()
        except Exception:
            # A thread body must never die silently (and must never leave
            # _running stuck True with no thread behind it).
            self.logger.exception("GTK UI thread failed")
        finally:
            self._context_ready.clear()
            self._window_ready.set()
            self._running = False
            self._window = None
            self._gtk_app = None

    def _on_activate(self, gtk_app):
        self._context_ready.set()
        self._gtk_app = gtk_app
        self._create_window()

    def _on_shutdown(self, gtk_app):
        if self.readback is not None:
            self.readback.close_window()
        with self._lock:
            self._window = None
            self._spin1 = None
            self._spin2 = None
            self._device_list = None
            self._gatt_volume_entry = None
            self._gatt_status_label = None

    def _create_window(self):
        if self._gtk_app is None or self._stop_requested:
            return
        if self._window is not None:
            return
        window_title = self._window_title
        if not self.show_latency_controls and window_title == self._factory_window_title:
            window_title = self._gatt_only_title
        window_width = self._window_width
        window_height = self._window_height
        margin = self._margin
        lat_min = self._latency_min
        lat_max = self._latency_max
        lat_step = self._latency_step

        self._window = Gtk.ApplicationWindow(
            application=self._gtk_app)
        self._window.connect("close-request", self._on_window_close)
        self._window.set_title(window_title)
        self._window.set_default_size(window_width, window_height)

        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=self._layout_spacing)
        box.set_margin_top(margin)
        box.set_margin_bottom(margin)
        box.set_margin_start(margin)
        box.set_margin_end(margin)

        restart_btn = Gtk.Button(label=self._text('restart_button_label'))
        restart_btn.connect("clicked", self._on_restart_ui)

        self._device_list = Gtk.Label(label=self._text('devices_none_text'))
        self._update_device_list()

        if self.show_latency_controls:
            self._spin1 = Gtk.SpinButton.new_with_range(
                lat_min, lat_max, lat_step)
            self._spin2 = Gtk.SpinButton.new_with_range(
                lat_min, lat_max, lat_step)

            lat1, lat2 = self.runtime.get_latencies()
            self._spin1.set_value(lat1)
            self._spin2.set_value(lat2)

            apply_btn = Gtk.Button(label=self._text('apply_button_label'))
            apply_btn.connect("clicked", self._on_apply)

            reset_btn = Gtk.Button(label=self._text('reset_button_label'))
            reset_btn.set_tooltip_text(self._text('reset_button_tooltip'))
            reset_btn.connect("clicked", self._on_reset)

            box.append(Gtk.Label(label=self._text('latency_heading')))
            box.append(self._spin1)
            box.append(self._spin2)
            hbox = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL,
                           spacing=self._layout_spacing)
            hbox.append(apply_btn)
            hbox.append(reset_btn)
            box.append(hbox)
        box.append(restart_btn)
        box.append(self._device_list)

        # --- GATT Volume Control (works regardless of combiner state) ---
        box.append(Gtk.Label(label=self._text('gatt_volume_heading')))
        gatt_hbox = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=self._layout_spacing)
        self._gatt_volume_entry = Gtk.Entry()
        self._gatt_volume_entry.set_hexpand(True)
        self._gatt_entry_initialized = False
        self._gatt_entry_edited = False
        self._setting_readback = False
        self._gatt_volume_entry.set_text("")
        self._initialize_gatt_config_value()
        self._gatt_volume_entry.connect("changed", self._on_gatt_entry_changed)
        self._gatt_volume_entry.set_max_length(self._gatt_volume_entry_max_len)
        gatt_hbox.append(self._gatt_volume_entry)
        gatt_trigger_btn = Gtk.Button(label=self._text('gatt_trigger_label'))
        gatt_trigger_btn.connect("clicked", self._on_trigger_gatt)
        gatt_hbox.append(gatt_trigger_btn)
        # Fill narrow windows, but keep the input/button row centered and
        # capped at the cached configured width (default 480 logical pixels).
        gatt_container = Gtk.Box()
        gatt_layout = Gtk.ConstraintLayout()
        gatt_container.set_layout_manager(gatt_layout)
        gatt_container.append(gatt_hbox)
        attr = Gtk.ConstraintAttribute
        relation = Gtk.ConstraintRelation
        strength = Gtk.ConstraintStrength
        for target_attr, comparison, source_attr, multiplier, constant, priority in (
            (attr.CENTER_X, relation.EQ, attr.CENTER_X, 1.0, 0.0, strength.REQUIRED),
            (attr.TOP, relation.EQ, attr.TOP, 1.0, 0.0, strength.REQUIRED),
            (attr.BOTTOM, relation.EQ, attr.BOTTOM, 1.0, 0.0, strength.REQUIRED),
            (attr.WIDTH, relation.LE, attr.NONE, 0.0, float(self._gatt_row_max_width), strength.REQUIRED),
            (attr.WIDTH, relation.LE, attr.WIDTH, 1.0, 0.0, strength.REQUIRED),
            (attr.WIDTH, relation.EQ, attr.WIDTH, 1.0, 0.0, strength.STRONG),
        ):
            gatt_layout.add_constraint(Gtk.Constraint.new(
                gatt_hbox, target_attr, comparison, None, source_attr,
                multiplier, constant, priority))
        box.append(gatt_container)
        # Restore v11 request confirmation/counts; omit the separate readback line.
        self._gatt_has_request = False
        self._gatt_status_label = Gtk.Label(label=self._gatt_ready_text())
        box.append(self._gatt_status_label)
        self._readback_label = None

        self._window.set_child(box)
        # Gtk.Widget.show() is deprecated since GTK 4.10; set_visible(True)
        # is the replacement and has existed since GTK 1.2, so it is safe
        # for every GTK 4.x version this project can load (Gtk 4.0+).
        self._window.set_visible(True)
        self._window_ready.set()
        if self.readback is not None:
            self.readback.open_window()

    def _on_window_close(self, window):
        if self.readback is not None:
            self.readback.close_window()
        # A held Gtk.Application keeps dispatching after the last window closes.
        # Clear widgets on the UI thread so a later open_ui recreates the window.
        with self._lock:
            if self._window is window:
                self._window = None
                self._spin1 = self._spin2 = self._device_list = None
                self._gatt_volume_entry = self._gatt_status_label = None
                self._window_ready.clear()
        return False

    @staticmethod
    def configured_gatt_volume(config):
        """The configured automatic GATT.VOLUME_VALUE (ENV > CLI > file, nested JSON included)."""
        return config.get('GATT.VOLUME_VALUE', str, DEFAULTS['GATT']['VOLUME_VALUE'])

    def _initialize_gatt_config_value(self):
        """Prefill the intended automatic value; this is not write confirmation."""
        from ..bluetooth.manual_gatt import ManualGattController
        value = self._configured_gatt_volume
        value = value.strip() if isinstance(value, str) else ''
        self._gatt_entry_initialized = True
        self._setting_readback = True
        try:
            if ManualGattController.valid_volume(value):
                self._gatt_volume_entry.set_text(f'0x{int(value, 16):02X}')
                self._gatt_volume_entry.set_placeholder_text('')
            else:
                self._gatt_volume_entry.set_text('')
                self._gatt_volume_entry.set_placeholder_text(self._text('gatt_invalid_placeholder'))
            self._gatt_volume_entry.set_tooltip_text(self._text('gatt_volume_tooltip'))
        finally:
            self._setting_readback = False

    def _on_gatt_entry_changed(self, entry):
        if not self._setting_readback:
            self._gatt_entry_edited = True
            self._refresh_gatt_readiness()

    def _on_readback(self, event):
        if self._stop_requested:
            return
        entry = self._gatt_volume_entry
        rows = event.rows
        def apply():
            if (self._stop_requested or self._window is None
                    or self._gatt_volume_entry is not entry or entry is None
                    or self._gatt_entry_initialized or self._gatt_entry_edited):
                return False
            if not rows or any(row.state in ('reading', 'waiting') for row in rows):
                return False
            self._gatt_entry_initialized = True
            values = {row.value for row in rows}
            valid = all(row.state in ('obtained', 'applied') and row.value is not None
                        and len(row.value) == 1 for row in rows)
            if valid and len(values) == 1:
                self._setting_readback = True
                try:
                    entry.set_text('0x' + next(iter(values)).hex().upper())
                finally:
                    self._setting_readback = False
                entry.set_placeholder_text("")
            else:
                entry.set_placeholder_text(self._text('gatt_mixed_placeholder') if valid
                                           else self._text('gatt_unreadable_placeholder'))
            # Details are available on hover, not as bottom text or a default.
            entry.set_tooltip_text(self._text('gatt_applied_tooltip_header') + '\n' + '\n'.join(
                f"{row.name} [{row.mac}]: " +
                ('0x' + row.value.hex().upper() if row.value is not None else row.state)
                for row in rows))
            return False
        GLib.idle_add(apply)

    def _apply_latency_values(self, lat1, lat2):
        if not self.change_handler:
            # Legacy fire-and-forget embedding API has no application receipt.
            # Preserve it, but never commit an optimistic session overlay.
            self.event_bus.publish(self._make_user_latency_change(lat1, lat2))
            if self.save_callback:
                self.save_callback()
            return False
        apply_pair = getattr(self.change_handler, 'handle_latency_pair', None)
        try:
            applied = callable(apply_pair) and apply_pair(lat1, lat2, source="gtk") is True
        except Exception:
            self.logger.exception("Latency controls could not be applied")
            applied = False
        if applied:
            # Keep the previous overlay (including absent entries) untouched
            # until the entire consumer operation has succeeded.
            self.config.set("AUDIO.LAT1", lat1)
            self.config.set("AUDIO.LAT2", lat2)
        else:
            self.logger.error("Latency controls not applied; previous session configuration retained")
            current1, current2 = self.runtime.get_latencies()
            self._spin1.set_value(current1)
            self._spin2.set_value(current2)
        return applied

    def _on_apply(self, widget):
        return self._apply_latency_values(int(self._spin1.get_value()),
                                          int(self._spin2.get_value()))

    def _on_reset(self, widget):
        # Configured ENV/CLI/loaded-file/default values, not factory defaults
        # and not the session overlay written by Apply.
        # Captured at construction (bootstrap snapshot or the one-time
        # resolver read for direct embeddings); no config read here.
        default_lat1, default_lat2 = self._latency_defaults
        self._spin1.set_value(default_lat1)
        self._spin2.set_value(default_lat2)
        return self._apply_latency_values(default_lat1, default_lat2)

    def _on_restart_ui(self, widget):
        # Run restart in a background thread to avoid blocking the
        # GTK main thread while waiting for close/open to complete.
        threading.Thread(target=self.restart_ui, daemon=self._thread_settings.use_daemon_threads).start()

    def _on_trigger_gatt(self, widget):
        self._gatt_has_request = True
        vol = self._gatt_volume_entry.get_text().strip() if self._gatt_volume_entry else ""
        if not vol:
            self._set_gatt_status(self._text('gatt_empty_entry_status'))
            return
        from ..bluetooth.manual_gatt import ManualGattController
        if not ManualGattController.valid_volume(vol):
            self._set_gatt_status(self._text('gatt_invalid_entry_status'))
            self.logger.warning("Invalid GATT volume hex from GTK: %s", vol)
            return
        self._gatt_request_seq += 1
        self._set_gatt_status(self._text('gatt_queued_template').format(volume=vol), self._gatt_request_seq)
        self.event_bus.publish(self._make_manual_gatt_trigger(vol))
        self.logger.gatt("[MANUAL-GATT] request queued from GTK: %s", vol)

    def _text(self, name):
        """Configured visible text GTK.<NAME>; registry default
        for instances built without __init__."""
        settings = getattr(self, 'settings', None)
        value = getattr(settings, name, None) if isinstance(settings, GtkSettings) else None
        return DEFAULTS['GTK'][name.upper()] if value is None else value

    def _gatt_ready_text(self):
        provider = getattr(self, 'gatt_readiness', None)
        if provider is None:
            return self._text('gatt_unavailable_text')
        text = provider()
        entry = self._gatt_volume_entry
        # The controller's GattReadiness flag decides; the text is configurable.
        if getattr(text, 'ready', False) and entry is not None:
            from ..bluetooth.manual_gatt import ManualGattController
            if not ManualGattController.valid_volume(entry.get_text().strip()):
                return self._text('gatt_entry_invalid_text')
        return text

    def _refresh_gatt_readiness(self):
        label = getattr(self, '_gatt_status_label', None)
        if label is None or self._stop_requested:
            return
        def apply():
            if (not self._stop_requested and self._gatt_status_label is label
                    and not getattr(self, '_gatt_has_request', False)):
                label.set_text(self._gatt_ready_text())
            return False
        GLib.idle_add(apply)

    def _on_manual_gatt_result(self, event):
        if event.state == 'readiness':
            self._refresh_gatt_readiness()
            return
        if self._stop_requested:
            return
        self._set_gatt_status(event.message, event.request_id)

    def _set_gatt_status(self, text, request_id=None):
        if getattr(self, "_gatt_status_label", None):
            def _apply():
                if request_id is not None and request_id != self._gatt_request_seq:
                    return False
                try:
                    self._gatt_status_label.set_text(text)
                except Exception:
                    pass
                return False
            GLib.idle_add(_apply)

    def _make_manual_gatt_trigger(self, volume):
        from ..core.events import ManualGattTrigger
        return ManualGattTrigger(volume=volume, request_id=self._gatt_request_seq)

    def _make_user_latency_change(self, lat1, lat2):
        from ..core.events import UserLatencyChange
        return UserLatencyChange(asha_latency=lat1, bt_latency=lat2)

    def _update_device_list(self):
        if self._stop_requested:
            return
        self._refresh_gatt_readiness()
        devices = self.device_manager.list_connected()
        if devices:
            text = self._text('devices_prefix') + ", ".join(
                f"{name} ({dtype})"
                for _, name, dtype in devices)
        else:
            text = self._text('devices_none_text')
        if self._device_list:
            def _apply():
                if self._stop_requested:
                    return False
                try:
                    self._device_list.set_text(text)
                except Exception:
                    self.logger.exception(
                        "Failed to update GTK device list")
                return False
            GLib.idle_add(_apply)

    def update_device_list(self):
        self._update_device_list()
