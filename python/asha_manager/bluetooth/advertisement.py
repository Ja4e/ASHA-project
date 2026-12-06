try:
    import dbus
    import dbus.exceptions
    import dbus.service

    HAS_DBUS = True
except ImportError:
    HAS_DBUS = False

import logging
import hashlib
import threading
import weakref
from dataclasses import replace

from ..config.settings import AdvertisementSettings

_DEFAULT_PROFILE = AdvertisementSettings()

logger = logging.getLogger(__name__)

if HAS_DBUS:

    _export_classes = weakref.WeakValueDictionary()
    _export_class_lock = threading.Lock()

    def _export_class(ad_iface, properties_iface):
        """Share compiled classes while in use, without retaining unused types.

        Fresh wrapper functions prevent one profile's decorator metadata from
        mutating another. Distinct class names also isolate dbus-python's class
        metadata tables. Signatures are fixed by the supported Properties/LE ABI.
        """
        key = (ad_iface, properties_iface)
        with _export_class_lock:
            cached = _export_classes.get(key)
            if cached is not None:
                return cached

            def GetAll(self, interface):
                return self._get_all(interface)

            def Release(self):
                logger.info("Advertisement released")

            digest = hashlib.sha256((ad_iface + "\0" + properties_iface).encode()).hexdigest()
            exported = type('Advertisement_' + digest, (Advertisement,), {
                '__module__': __name__,
                'GetAll': dbus.service.method(properties_iface, in_signature='s',
                                             out_signature='a{sv}')(GetAll),
                'Release': dbus.service.method(ad_iface, in_signature='',
                                              out_signature='')(Release),
            })
            _export_classes[key] = exported
            return exported

    class Advertisement(dbus.service.Object):
        """Export one immutable profile on the supplied, already-owned bus."""

        def __new__(cls, bus, index, settings):
            profile = AdvertisementSettings.capture(settings)
            if type(index) is not int or index < 0:
                raise ValueError('Advertisement index must be a nonnegative integer')
            export_type = _export_class(profile.ad_iface, profile.properties_iface) if cls is Advertisement else cls
            instance = object.__new__(export_type)
            instance._settings = profile
            return instance

        def __init__(self, bus, index, settings):
            profile = self._settings
            self.path = profile.ad_path_base + str(index)
            self.bus = bus
            # NOTE (2026-10 audit, revalidated 2026-10-22): the former
            # write-only attribute copies of the frozen profile (_ad_iface,
            # ad_type, service_uuids, local_name, includes) were removed;
            # get_properties and _get_all read self._settings directly.
            super().__init__(bus, self.path)

        def get_properties(self):
            profile = self._settings
            return {
                profile.ad_iface: {
                    "Type": dbus.String(profile.ad_type),
                    "ServiceUUIDs": dbus.Array((profile.volume_id,), signature="s"),
                    "Includes": dbus.Array(profile.ad_includes, signature="s"),
                    "LocalName": dbus.String(profile.ad_local_name),
                    "LegacyAdvertising": dbus.Boolean(profile.legacy_advertising),
                }
            }

        def _get_all(self, interface):
            if interface != self._settings.ad_iface:
                raise dbus.exceptions.DBusException(
                    "Unknown advertisement interface: %s" % interface,
                    name="org.freedesktop.DBus.Error.InvalidArgs")
            return self.get_properties()[self._settings.ad_iface]

        def get_path(self):
            return dbus.ObjectPath(self.path)

    def start_advertising(settings, dbus_backend, disable=False):
        """Export on the backend's mainloop-backed connection.

        Registration is initiated by the worker using native asynchronous
        D-Bus callbacks. BlueZ can call Properties.GetAll while registration
        is pending, and ordinary device enumeration can continue.
        The proxy owns the GLib loop/thread; this function returns
        (ad_obj, None, None) or (None, None, None) on failure.
        """
        if disable:
            return None, None, None
        try:
            settings = AdvertisementSettings.capture(settings)
        except (TypeError, ValueError) as exc:
            logger.error("Invalid advertisement profile; no export attempted: %s", exc)
            return None, None, None
        if not hasattr(dbus_backend, "_proxy") or dbus_backend._proxy is None:
            logger.warning("D-Bus backend not available; advertising disabled")
            return None, None, None
        proxy = dbus_backend._proxy
        try:
            if not getattr(proxy, "glib_mainloop_available", True):
                logger.error(
                    "D-Bus proxy has no GLib mainloop (python-dbus "
                    "without gi); the advertisement export could not be "
                    "dispatched -- advertising disabled")
                return None, None, None
            real = proxy.wait_for_interface(timeout=settings.interface_wait_timeout)
            if real is None:
                logger.error("D-Bus backend interface not initialized; advertising disabled")
                return None, None, None
            ad_obj = Advertisement(real.bus, 0, settings)
            # Initiate on the backend worker; await completion here,
            # NOT on the worker or the GLib dispatcher.
            try:
                proxy.register_advertisement(ad_obj)
            except Exception:
                # Roll back the local export so a failed registration
                # does not leave the advertisement object exported on
                # the backend connection until process restart.
                #
                # remove_from_connection() is a LOCAL deregistration on
                # the backend connection: it issues no new D-Bus call,
                # creates no connection, and touches neither the
                # proxy-owned GLib mainloop nor the worker.  It is safe
                # to call once per attempt; if it itself fails (e.g.
                # registration failed halfway), the cleanup failure is
                # swallowed -- the ORIGINAL registration exception is
                # re-raised and reported below, never replaced.
                #
                # If the failure was a caller-side proxy timeout, the
                # worker's RegisterAdvertisement may still be in flight;
                # removing the local export is still the correct action
                # (BlueZ tolerates the export disappearing and releases
                # the advertisement on its side).
                try:
                    ad_obj.remove_from_connection()
                except Exception:
                    pass
                raise
            logger.info("LE advertisement registered")
            return ad_obj, None, None
        except Exception as e:
            logger.error("Failed to start advertising: %s", e, exc_info=True)
            return None, None, None

    def stop_advertising(ad_obj, loop, thread, dbus_backend, adapter_path=None, ad_manager_iface=None, join_timeout=None):
        """Unregister advertisement and stop the GLib main loop."""
        if ad_obj is None:
            return
        # "Advertisement stopped" only after every step is confirmed;
        # each failure is logged with its own error below.
        stopped = True
        try:
            proxy = getattr(dbus_backend, '_proxy', None)
            if proxy is not None:
                proxy.unregister_advertisement(ad_obj)
            else:
                # Useful direct-construction cleanup retains the export's bus
                # and captured profile. Never open a second connection or reread
                # configuration during teardown.
                profile = getattr(ad_obj, '_settings', None)
                if not isinstance(profile, AdvertisementSettings):
                    raise RuntimeError('No owned advertisement profile for direct unregister')
                profile = replace(profile,
                    adapter_path=profile.adapter_path if adapter_path is None else adapter_path,
                    ad_manager_iface=profile.ad_manager_iface if ad_manager_iface is None else ad_manager_iface)
                adapter = ad_obj.bus.get_object(profile.service_name, profile.adapter_path, introspect=False)
                ad_manager = dbus.Interface(adapter, profile.ad_manager_iface)
                ad_manager.UnregisterAdvertisement(ad_obj.get_path(), timeout=profile.unregister_timeout)
        except Exception as e:
            stopped = False
            logger.warning("Failed to unregister advertisement: %s", e)
        try:
            ad_obj.remove_from_connection()
        except Exception as e:
            stopped = False
            logger.warning("Failed to remove advertisement from D-Bus connection: %s", e)
        if loop:
            loop.quit()
        if thread and thread.is_alive():
            profile = getattr(ad_obj, '_settings', _DEFAULT_PROFILE)
            timeout = profile.stop_join_timeout if join_timeout is None else join_timeout
            thread.join(timeout=timeout)
            if thread.is_alive():
                stopped = False
                logger.warning("Advertisement main-loop thread still running after %ss join", timeout)
        if stopped:
            logger.info("Advertisement stopped")
        else:
            logger.warning("Advertisement stop incomplete; see the failure above")

else:
    # No D-Bus - provide no-op stubs so the callers don't need to check HAS_DBUS
    def start_advertising(settings, dbus_backend, disable=False):
        return None, None, None

    def stop_advertising(ad_obj, loop, thread, dbus_backend, adapter_path=None, ad_manager_iface=None, join_timeout=None):
        pass
