"""Optional lifecycle D-Bus operations, independent of connection backend."""
from ..config.settings import DBusLifecycleSettings
class BluetoothDBusLifecycle:
    def __init__(self, config, backend, logger, enable_power=False):
        self._settings = DBusLifecycleSettings.from_config(config)
        self.agent = self._settings.agent
        self.proceed_on_failure = self._settings.agent_proceed_on_failure
        self.context_owner = None
        self.agent_fallback = False
        self.power = self._settings.power_control
        self.enabled = self.agent or self.power
        self.config, self.backend, self.logger = config, backend, logger
        self.proxy = None
        self.owns_proxy = False
        self.started = False
        self.enable_power = enable_power
        self.startup_error = None

    def start(self):
        if self.startup_error is not None:
            raise RuntimeError("Agent1 startup previously failed") from self.startup_error
        if not self.enabled or self.started:
            return
        try:
            self.proxy = getattr(self.backend, '_proxy', None)
            if self.proxy is None:
                from .backend.dbus import DbusProxy
                self.proxy = DbusProxy(self.config, self.logger, external_context=True) if self.context_owner is not None else DbusProxy(self.config, self.logger)
                self.proxy.context_owner = self.context_owner
                self.owns_proxy = True
            if not self.proxy.glib_mainloop_available:
                self.close()
                self.proxy = None
                raise RuntimeError('GLib-backed D-Bus unavailable')
            self.proxy.start_transport()
            if self.agent:
                if self.proceed_on_failure:
                    self.logger.warning("[DBUS-AGENT] AGENT_PROCEED_ON_FAILURE is obsolete and ignored; registration must succeed")
                # GTK dispatches callbacks while the startup thread awaits this.
                self.proxy.register_lifecycle_agent()
                self.proxy.complete_agent_startup(self.enable_power)
            self.started = True
        except Exception as exc:
            self.logger.warning('[DBUS-LIFECYCLE] startup failed adapter=%s agent=/org/asha_manager/agent: %s', self._settings.adapter_path, exc)
            if self.agent:
                self.startup_error = exc
                raise RuntimeError("Agent1 startup failed; Bluetooth startup stopped") from exc

    def disconnect(self):
        if self.proxy is None:
            return
        for enabled, method in ((self.agent, 'unregister_lifecycle_agent'),
                                (self.power, 'power_off_lifecycle')):
            if enabled:
                try:
                    getattr(self.proxy, method)()
                except Exception as exc:
                    self.logger.warning('[DBUS-LIFECYCLE] %s failed; shutdown continuing: %s', method, exc)

    def close(self):
        if self.owns_proxy and self.proxy is not None:
            try:
                self.proxy.stop()
            except Exception as exc:
                self.logger.warning('[DBUS-LIFECYCLE] proxy close failed: %s', exc)

