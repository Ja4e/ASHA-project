"""Shared python-dbus stub + fake bus-side objects for BlueZ backend tests.

The python `dbus` bindings are not installed in every environment (nor in
this sandbox).  Tests that exercise the REAL BluezDBusInterface install a
minimal `dbus` stub module and reload backend.dbus, so the production
class executes with only the bus mocked.  Kept in one place so the
device-path and GATT-fallback test files share identical fake semantics.
"""
import threading
import types


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec("debug", msg, *a)

    def info(self, msg, *a, **k):
        self._rec("info", msg, *a)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a)

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a)

    def find(self, needle):
        return [m for lvl, m in self.records if needle in m]

    def debug_text(self):
        return "\n".join(m for lvl, m in self.records if lvl == "debug")

    def all_text(self):
        return "\n".join(m for _lvl, m in self.records)


class _StubDBusException(Exception):
    def __init__(self, name="org.freedesktop.DBus.Errors.Failed", message=""):
        super().__init__(message or name)
        self._name = name

    def get_dbus_name(self):
        return self._name


class _StubObjectPath(str):
    pass


class _StubSystemBus:
    """Stands in for dbus.SystemBus: records the mainloop kwarg (if any)
    and fails adapter lookups so BluezDBusInterface.__init__ raises in a
    controlled way (tests then inspect the recorded constructor args)."""

    sysbus_calls = []  # list of _StubSystemBus instances, in creation order

    def __init__(self, mainloop=None):
        self.mainloop = mainloop
        self.closed = False
        self.creation_thread = threading.current_thread()
        _StubSystemBus.sysbus_calls.append(self)

    def get_object(self, bus_name, path):
        raise _StubDBusException(
            "org.freedesktop.DBus.Error.Failed",
            "stub SystemBus: no BlueZ adapter")

    def close(self):
        self.closed = True


class _StubDBusGMainLoop:
    """Stands in for dbus.mainloop.glib.DBusGMainLoop: records the
    set_as_default of every construction.

    Mirrors the REAL API (verified against the official dbus-python
    1.3.x docs): DBusGMainLoop accepts only set_as_default=... and
    always represents the DEFAULT GLib main context ("Non-default main
    contexts are not currently supported") -- there is no
    main_context= parameter."""

    instances = []

    def __init__(self, set_as_default=False):
        self.set_as_default = set_as_default
        _StubDBusGMainLoop.instances.append(self)

    def register(self, fd, callback, condition=0):
        return None

    def unregister(self, fd):
        return None

    def activate(self, fd, condition=0):
        return None


class _StubGLibMainLoop:
    """Stands in for GLib.MainLoop: run() blocks until quit()."""

    instances = []

    def __init__(self, context=None):
        self.context = context
        self._quit_evt = threading.Event()
        self.quit_called = False
        self.ran = False
        _StubGLibMainLoop.instances.append(self)

    def run(self):
        self.ran = True
        self._quit_evt.wait(timeout=30)

    def quit(self):
        self.quit_called = True
        self._quit_evt.set()


_MISSING_GI_MODULE = object()


class _GiStubSnapshot:
    def __init__(self, replacements):
        import sys
        self.previous = {name: sys.modules.get(name, _MISSING_GI_MODULE)
                         for name in replacements}
        self.restored = False

    def restore(self):
        import sys
        if self.restored:
            return
        for name, previous in self.previous.items():
            if previous is _MISSING_GI_MODULE:
                sys.modules.pop(name, None)
            else:
                sys.modules[name] = previous
        self.restored = True


def _install_gi_stub():
    """Install GLib doubles; return the exact prior state for scoped cleanup.

    Do not evict unrelated GI children or its gobject compatibility sentinel.
    Real Gtk/GObject references may already be held by collected test modules.
    """
    gi = types.ModuleType("gi")
    repository = types.ModuleType("gi.repository")
    glib = types.ModuleType("gi.repository.GLib")
    glib.MainLoop = _StubGLibMainLoop
    repository.GLib = glib
    gi.repository = repository
    import sys
    replacements = {"gi": gi, "gi.repository": repository,
                    "gi.repository.GLib": glib}
    snapshot = _GiStubSnapshot(replacements)
    try:
        sys.modules.update(replacements)
    except BaseException:
        snapshot.restore()
        raise
    return snapshot


def _remove_gi_stub(snapshot):
    snapshot.restore()


def _reset_stub_recorders():
    """Clear recorded construction state between tests."""
    _StubSystemBus.sysbus_calls.clear()
    _StubDBusGMainLoop.instances.clear()
    _StubGLibMainLoop.instances.clear()
    _StubServiceObject.exports.clear()


class _StubInterface:
    """Mirrors dbus.Interface: wraps a proxy object + interface name and
    turns attribute access into a method invocation on the object.

    A `timeout=` kwarg is a per-call option of the python-dbus CALL
    LAYER (dbus.Interface(...).Method(timeout=N)): it bounds the
    local reply wait (not the remote operation) and is never forwarded to the remote
    method.  This stub mirrors that: it strips `timeout` and exposes it
    to the fake object as `_call_timeout` so tests can assert on it."""

    def __init__(self, obj, iface):
        self._obj = obj
        self._iface = iface

    def __getattr__(self, item):
        def _invoke(*args, **kwargs):
            call_timeout = kwargs.pop("timeout", None)
            reply = kwargs.pop("reply_handler", None)
            error = kwargs.pop("error_handler", None)
            try:
                result = self._obj._call(self._iface, item, *args, **kwargs,
                                        _call_timeout=call_timeout)
            except Exception as exc:
                if error is None:
                    raise
                error(exc)
                return None
            if reply is not None:
                reply() if result is None else reply(result)
                return None
            return result
        return _invoke


class _StubBusName:
    def __init__(self, name, bus):
        self.name = name
        self.bus = bus

    def close(self):
        pass


class _StubServiceObject:
    """Minimal dbus.service.Object: records the export (connection, path)."""

    exports = []

    def __init__(self, connection, object_path, bus_name=None,
                 do_not_autowire=False):
        self._connection = connection
        self._object_path = object_path
        self._bus_name = bus_name
        _StubServiceObject.exports.append((connection, object_path))

    def remove_from_connection(self):
        _StubServiceObject.exports[:] = [
            (c, p) for (c, p) in _StubServiceObject.exports
            if not (p == self._object_path)]


def _stub_method_decorator(iface_name, *args, **kwargs):
    def wrap(fn):
        return fn
    return wrap


def _install_dbus_stub():
    dbus = types.ModuleType("dbus")
    dbus.DBusException = _StubDBusException
    dbus.ObjectPath = _StubObjectPath
    dbus.Boolean = bool
    dbus.String = str
    dbus.Array = lambda seq, signature=None: list(seq)
    # Production register_advertisement passes an explicitly typed empty
    # options dict; the stub flattens it like real dbus-python would.
    dbus.Dictionary = lambda seq, signature=None: dict(seq)
    dbus.Interface = _StubInterface
    # Records the mainloop kwarg; tests build interfaces via __new__ and
    # swap in their own fake bus, so this is only exercised when a test
    # actually constructs a BluezDBusInterface.
    dbus.SystemBus = lambda mainloop=None: _StubSystemBus(mainloop)

    exceptions = types.ModuleType("dbus.exceptions")
    exceptions.DBusException = _StubDBusException
    mainloop = types.ModuleType("dbus.mainloop")
    glib = types.ModuleType("dbus.mainloop.glib")
    glib.DBusGMainLoop = _StubDBusGMainLoop
    mainloop.glib = glib
    service = types.ModuleType("dbus.service")
    service.Object = _StubServiceObject
    service.BusName = _StubBusName
    service.method = _stub_method_decorator

    dbus.exceptions = exceptions
    dbus.mainloop = mainloop
    dbus.service = service
    import sys
    sys.modules.update({
        "dbus": dbus,
        "dbus.exceptions": exceptions,
        "dbus.mainloop": mainloop,
        "dbus.mainloop.glib": glib,
        "dbus.service": service,
    })
    return ("dbus", "dbus.exceptions", "dbus.mainloop",
            "dbus.mainloop.glib", "dbus.service")


class _MissingObject:
    """Proxy for an object path that does not exist: every call raises
    UnknownObject, like python-dbus does on method invocation."""

    def __init__(self, path):
        self._path = path

    def _call(self, iface, method, *args, **kwargs):
        raise _StubDBusException(
            "org.freedesktop.DBus.Errors.UnknownObject",
            "UnknownObject: %s" % self._path)


class _DeviceObject:
    """Fake BlueZ export: records (iface, method) calls and dispatches to
    a handler table {(iface, method): result | callable | exception}.

    `call_timeouts` records the per-call D-Bus `timeout=` consumed by the
    call layer for each (iface, method) -- e.g. that Pair was issued
    WITH a per-call timeout."""

    def __init__(self, handlers, calls):
        self._handlers = handlers
        self._calls = calls
        self.call_timeouts = {}

    def _call(self, iface, method, *args, **kwargs):
        call_timeout = kwargs.pop("_call_timeout", None)
        if call_timeout is not None:
            self.call_timeouts[(iface, method)] = call_timeout
        self._calls.append((iface, method, args))
        handler = self._handlers.get((iface, method))
        if handler is None:
            raise AssertionError("unexpected call %s.%s" % (iface, method))
        if callable(handler):
            handler = handler(*args, **kwargs)
        if isinstance(handler, Exception):
            raise handler
        return handler


class _AdapterObject:
    def __init__(self, calls):
        self._calls = calls
        self.threads = []  # current thread name of every dispatched call

    def _call(self, iface, method, *args, **kwargs):
        kwargs.pop("_call_timeout", None)
        self.threads.append(threading.current_thread().name)
        self._calls.append((iface, method, args))
        if iface == "org.freedesktop.DBus.Properties" and method == "GetAll":
            return {"Powered": True, "PowerState": "on", "Discovering": False}
        return None


class _FakeBus:
    def __init__(self, objects):
        self._objects = objects
        self.closed = False

    def get_object(self, bus_name, path):
        return self._objects.get(path, _MissingObject(path))

    def close(self):
        self.closed = True


class _FakeObjectManager:
    """org.freedesktop.DBus.ObjectManager on '/'."""

    def __init__(self, tree):
        self.tree = tree
        self.calls = 0

    def GetManagedObjects(self):
        self.calls += 1
        return self.tree
