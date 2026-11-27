from ...config.defaults import DEFAULTS
from ...config.settings import AgentRegistrationSettings, BluetoothObjectSettings, ConnectorPreparationSettings, DBusDiscoverySettings, DBusErrorPolicySettings, DBusPairStateSettings, BluezProtocolSettings, DBusLifecycleSettings, DBusOperationSettings, DBusPathCacheSettings, DBusTraceSettings, StartupSettings, ManualGattSettings, ThreadSettings
import os
import queue
import re
import threading
import time

from .base import BluetoothBackend
from ..startup import adapter_ready
from ..discovery import DiscoverySession

# ---------------------------------------------------------------------
# [DBUS-TRACE] gating
#
# The env var named by ENV.DBUS_TRACE_KEY (default ASHA_DBUS_TRACE)
# controls detailed D-Bus trace logging:
#   unset / empty  -> default: trace lines are logged at DEBUG level
#                     (visible only when the app runs with debug
#                     logging enabled) -- the pre-existing behavior;
#   =1 (true/on)   -> trace lines are logged at INFO level, i.e. the
#                     detailed trace is explicitly enabled without
#                     turning on all application debug logging;
#   =0 (false/off) -> trace lines are suppressed entirely.
# The gate only chooses the log LEVEL of the trace lines; it never
# changes D-Bus execution semantics, and all stages remain
# request-id (rid) correlated.
# The env-key name and the truthy/falsy token sets come from the ENV
# config section: DbusProxy.__init__ captures one validated
# DBusTraceSettings and publishes it via configure_trace_gate.  Until then
# (direct module use) the gate reads the default variable once, lazily.
# ---------------------------------------------------------------------
_TRACE_ENV_MODE = None  # lazily read once: "default" | "on" | "off"
_TRACE_ENV_KEY = DEFAULTS['ENV']['DBUS_TRACE_KEY']
_TRACE_TRUTHY = tuple(str(t).strip().lower() for t in DEFAULTS['ENV']['TRUTHY_VALUES'])
_TRACE_FALSY = tuple(str(f).strip().lower() for f in DEFAULTS['ENV']['FALSY_VALUES'])


def configure_trace_gate(env_key: str, truthy, falsy, resolved_value=None) -> None:
    """Wire the trace gate's env-key name and truthy/falsy token sets
    from the ENV config section (called once by DbusProxy.__init__).
    Resets the cached mode so the next _trace() call re-reads os.environ
    with the new key."""
    global _TRACE_ENV_KEY, _TRACE_TRUTHY, _TRACE_FALSY, _TRACE_ENV_MODE
    if env_key:
        _TRACE_ENV_KEY = str(env_key)
    if truthy:
        _TRACE_TRUTHY = tuple(str(t).strip().lower() for t in truthy)
    if falsy:
        _TRACE_FALSY = tuple(str(f).strip().lower() for f in falsy)
    _TRACE_ENV_MODE = None
    if resolved_value is not None:
        raw = str(resolved_value).strip().lower()
        _TRACE_ENV_MODE = ('on' if raw in _TRACE_TRUTHY else
                           'off' if raw in _TRACE_FALSY else 'default')


def _trace_env_mode() -> str:
    global _TRACE_ENV_MODE
    if _TRACE_ENV_MODE is None:
        raw = os.environ.get(_TRACE_ENV_KEY, "").strip().lower()
        if raw in _TRACE_TRUTHY:
            _TRACE_ENV_MODE = "on"
        elif raw in _TRACE_FALSY:
            _TRACE_ENV_MODE = "off"
        else:
            _TRACE_ENV_MODE = "default"
    return _TRACE_ENV_MODE


def _trace(logger, fmt: str, *args) -> None:
    """Emit a [DBUS-TRACE] line at the level selected by ASHA_DBUS_TRACE
    (off = suppressed, on = INFO, default = DEBUG)."""
    mode = _trace_env_mode()
    if mode == "off":
        return
    if mode == "on":
        logger.info(fmt, *args)
    else:
        logger.debug(fmt, *args)

try:
    import dbus
    import dbus.exceptions
    import dbus.mainloop.glib
    import dbus.service

    HAS_DBUS = True
    try:
        from gi.repository import GLib

        HAS_GLIB_MAINLOOP = True
    except ImportError:
        # python-dbus without GLib: synchronous calls still work
        # (with per-call timeouts), but signal reception and object
        # export (advertising) do not.  The proxy degrades gracefully
        # and logs a warning once.
        GLib = None
        HAS_GLIB_MAINLOOP = False
except ImportError:
    HAS_DBUS = False

if HAS_DBUS:

    class DbusProxy:
        _op_settings = DBusOperationSettings()
        def __init__(self, config, logger, external_context=False, thread_settings=None):
            self._thread_settings = ThreadSettings.capture(thread_settings)
            self.external_context = external_context
            self.context_owner = None
            self.config = config
            self._op_settings = DBusOperationSettings.from_config(config)
            self._startup_settings = StartupSettings.from_config(config)
            self._trace_settings = DBusTraceSettings.from_config(config)
            self._lifecycle_settings = DBusLifecycleSettings.from_config(config)
            # Default manual read budget, captured once.
            self._manual_read_timeout = ManualGattSettings.from_config(config).read_timeout
            self.logger = logger
            self._req_queue = queue.Queue()
            self._result_queues = {}
            self._lock = threading.Lock()
            self._healthy = threading.Event()
            self._init_failed = threading.Event()
            self._stopped = False
            # The worker thread assigns _real only after it has tried to
            # build BluezDBusInterface (None on failure).  Initialize it
            # HERE, before the worker even starts: wait_for_interface()
            # and stop() read self._real unconditionally, so any of
            # those racing a slow construction (slow bus, blocked
            # SystemBus, immediate teardown) used to raise AttributeError
            # instead of seeing "not initialized yet" (None).
            self._real = None
            # Budgets come from the one validated operation snapshot above.
            self._op_settings.check_startup_budget(self._startup_settings.startup_timeout)
            self._call_timeout = self._op_settings.call_timeout
            self._worker_join_timeout = self._op_settings.worker_join_timeout
            self._pair_timeout = self._op_settings.pair_timeout
            # Publish the validated [DBUS-TRACE] gate (env-key name, token
            # sets and the resolved DBUS.TRACE value) to the module.
            trace = self._trace_settings
            configure_trace_gate(trace.env_key, trace.truthy, trace.falsy, resolved_value=trace.value)
            # Settle delay after starting the proxy-owned GLib mainloop
            # (DBUS.MAINLOOP_START_DELAY) and the wait_for_interface budget
            # (DBUS.INTERFACE_WAIT_TIMEOUT / _POLL_INTERVAL).
            self._mainloop_start_delay = self._op_settings.mainloop_start_delay
            self._interface_wait_timeout = self._op_settings.interface_wait_timeout
            self._interface_wait_poll_interval = self._op_settings.interface_wait_poll_interval
            self._agent_required = self._lifecycle_settings.agent
            self._startup_ready = not self._agent_required
            self._transport_lock = threading.Lock()
            self._worker = None
            self._dbus_mainloop = None
            self._glib_loop = None
            self._glib_loop_thread = None
            self.glib_mainloop_available = HAS_GLIB_MAINLOOP
            # With Agent1 enabled, bootstrap constructs only an inert facade.
            # Bluetooth initialization explicitly opens its existing transport.
            if not self._agent_required and not self.external_context:
                self.start_transport()

        def start_transport(self):
            with self._transport_lock:
                if self._stopped:
                    raise RuntimeError("D-Bus proxy is stopped")
                if self._worker is None:
                    self._start_transport()

        def _start_transport(self):
            if HAS_GLIB_MAINLOOP:
                self._dbus_mainloop = dbus.mainloop.glib.DBusGMainLoop(
                    set_as_default=True)
                if self.external_context:
                    if self.context_owner is None or not self.context_owner.context_is_ready():
                        raise RuntimeError("GTK must own the default GLib context before D-Bus startup")
                    self.logger.info("[DBUS-CONTEXT] using GTK-owned default context; no proxy GLib loop/thread")
                else:
                    # Default context: the one DBusGMainLoop dispatches.
                    self._glib_loop = GLib.MainLoop()
                    self._glib_loop_thread = threading.Thread(
                        target=self._glib_loop.run, daemon=self._thread_settings.use_daemon_threads,
                        name="dbus-mainloop")
                    self._glib_loop_thread.start()
                    time.sleep(self._mainloop_start_delay)  # let the loop come up
                    _trace(self.logger, "[DBUS-TRACE] stage=MAINLOOP_STARTED thread=%s "
                        "tid=%s t=%.6f loop_thread=%s "
                        "note=proxy-owned DBusGMainLoop (default context, "
                        "set as default BEFORE the connection exists); "
                        "backend connection will be created with this "
                        "mainloop",
                        threading.current_thread().name, threading.get_ident(),
                        time.monotonic(), self._glib_loop_thread.name)
            else:
                self.logger.warning(
                    "D-Bus proxy: GLib mainloop unavailable "
                    "(python-dbus without gi) -- backend connection will "
                    "be mainloop-less; synchronous calls still work with "
                    "per-call timeouts, but signal reception and "
                    "advertising export are unavailable")
            self._worker = threading.Thread(target=self._run, daemon=self._thread_settings.use_daemon_threads)
            self._worker.start()

        def _run(self):
            # [DBUS-TRACE] instrumentation (investigation 2026-09-22):
            # make the full request lifecycle visible per call:
            #   CALL_ENTER -> REQUEST_QUEUED (caller thread)
            #   WORKER_DEQUEUED -> METHOD_ENTERED -> DBUS_METHOD_*
            #   (python-dbus, see _trace_iface) -> METHOD_RETURNED
            #   -> RESULT_QUEUED -> CALLER_RECEIVED (caller thread)
            # Every stage logs: method, thread name, thread id,
            # monotonic timestamp and elapsed time, correlated by rid.
            _trace(self.logger, "[DBUS-TRACE] stage=WORKER_STARTED thread=%s tid=%s t=%.6f",
                threading.current_thread().name, threading.get_ident(),
                time.monotonic())
            t_conn = time.monotonic()
            try:
                self._real = BluezDBusInterface(
                    self.config, self.logger, mainloop=self._dbus_mainloop)
                self._healthy.set()
                _trace(self.logger, "[DBUS-TRACE] stage=CONNECTION_CREATED thread=%s tid=%s "
                    "t=%.6f dt_since_worker_start=%.6f mainloop=%s "
                    "(backend connection created explicitly with the "
                    "proxy-owned GLib mainloop)",
                    threading.current_thread().name, threading.get_ident(),
                    time.monotonic(), time.monotonic() - t_conn,
                    "GLIB" if self._dbus_mainloop is not None else "NONE")
            except Exception as e:
                self.logger.error("DbusProxy: failed to create BluezDBusInterface: %s", e, exc_info=True)
                _trace(self.logger, "[DBUS-TRACE] stage=CONNECTION_FAILED thread=%s tid=%s "
                    "t=%.6f dt_since_worker_start=%.6f exc=%r",
                    threading.current_thread().name, threading.get_ident(),
                    time.monotonic(), time.monotonic() - t_conn, e)
                self._real = None
                self._init_failed.set()
            while True:
                req = self._req_queue.get()
                if req is None:
                    break
                id_, method, args, kwargs = req
                # An abandoned queued request must not execute later.
                with self._lock:
                    if id_ not in self._result_queues:
                        continue
                rid = id(id_)
                t_deq = time.monotonic()
                _trace(self.logger, "[DBUS-TRACE] rid=%s stage=WORKER_DEQUEUED method=%s "
                    "thread=%s tid=%s t=%.6f n_args=%d",
                    rid, method, threading.current_thread().name,
                    threading.get_ident(), t_deq, len(args))
                t_enter = time.monotonic()
                _trace(self.logger, "[DBUS-TRACE] rid=%s stage=METHOD_ENTERED method=%s "
                    "thread=%s tid=%s t=%.6f dt_since_dequeue=%.6f",
                    rid, method, threading.current_thread().name,
                    threading.get_ident(), t_enter, t_enter - t_deq)
                try:
                    if self._real is None:
                        raise RuntimeError("D-Bus interface not initialized")
                    begin = getattr(self._real, "begin_" + method, None)
                    if (method in ("unregister_lifecycle_agent", "register_lifecycle_agent", "manual_pair_device", "connect_device", "register_advertisement",
                                   "unregister_advertisement", "gatt_read")
                            and self.glib_mainloop_available and callable(begin)):
                        # Initiate on the worker, receive completion on GLib.
                        # Never wait here: BlueZ can call our exported object
                        # while registration is pending; reads must keep moving.
                        def done(result=None, exc=None, request=id_, operation=method):
                            self._complete_async(request, operation, result, exc)
                        begin(*args, done=done, **kwargs)
                        continue
                    fn = getattr(self._real, method)
                    result = fn(*args, **kwargs)
                    exc = None
                except Exception as e:
                    # Log BEFORE the result goes to the queue: a lost or
                    # delayed result is only diagnosable with this line.
                    _trace(self.logger, "[DBUS-TRACE] rid=%s stage=METHOD_RAISED method=%s "
                        "thread=%s tid=%s t=%.6f dt_since_enter=%.6f exc=%r",
                        rid, method, threading.current_thread().name,
                        threading.get_ident(), time.monotonic(),
                        time.monotonic() - t_enter, e)
                    result = None
                    exc = e
                t_ret = time.monotonic()
                _trace(self.logger, "[DBUS-TRACE] rid=%s stage=METHOD_RETURNED method=%s "
                    "thread=%s tid=%s t=%.6f dt_since_enter=%.6f",
                    rid, method, threading.current_thread().name,
                    threading.get_ident(), t_ret, t_ret - t_enter)
                with self._lock:
                    q = self._result_queues.pop(id_, None)
                if q:
                    q.put((result, exc))
                    _trace(self.logger, "[DBUS-TRACE] rid=%s stage=RESULT_QUEUED method=%s "
                        "thread=%s tid=%s t=%.6f dt_since_dequeue=%.6f",
                        rid, method, threading.current_thread().name,
                        threading.get_ident(), time.monotonic(),
                        time.monotonic() - t_deq)
                else:
                    # The worker produced a result, but the caller has
                    # already abandoned it (its result queue was removed
                    # on its timeout): the result is discarded.  This is
                    # the worker-side counterpart of CALLER_TIMEOUT
                    # (the caller-side event); both lines carry the same
                    # rid.
                    _trace(self.logger, "[DBUS-TRACE] rid=%s stage=result-dropped "
                        "(caller already timed out; no waiting caller for "
                        "this result) method=%s thread=%s "
                        "tid=%s t=%.6f dt_since_dequeue=%.6f",
                        rid, method, threading.current_thread().name,
                        threading.get_ident(), time.monotonic(),
                        time.monotonic() - t_deq)

        def _complete_async(self, request, method, result, exc):
            with self._lock:
                q = self._result_queues.pop(request, None)
            if q is not None:
                q.put((result, exc))
            _trace(self.logger,
                   "[DBUS-TRACE] rid=%s stage=%s method=%s exc=%r",
                   id(request), "ASYNC_RESULT_QUEUED" if q is not None
                   else "result-dropped", method, exc)

        def _call(self, method, *args, timeout: float | None = None, **kwargs):
            if (getattr(self, "_agent_required", False)
                    and not self._startup_ready
                    and method not in ("register_lifecycle_agent", "unregister_lifecycle_agent",
                                       "complete_agent_startup", "continue_without_agent", "power_off_lifecycle")):
                raise RuntimeError("Agent1 startup barrier is not complete")
            if self._worker is None:
                raise RuntimeError("D-Bus transport has not been initialized")
            if self._init_failed.is_set():
                raise RuntimeError("D-Bus interface not initialized")
            if self._stopped:
                raise RuntimeError("D-Bus proxy is stopped")
            id_ = object()
            rid = id(id_)
            t_entry = time.monotonic()
            _trace(self.logger, "[DBUS-TRACE] rid=%s stage=CALL_ENTER method=%s thread=%s "
                "tid=%s t=%.6f timeout=%s n_args=%d",
                rid, method, threading.current_thread().name,
                threading.get_ident(), t_entry,
                "default" if timeout is None else timeout, len(args))
            q = queue.Queue(maxsize=1)
            with self._lock:
                if self._stopped:
                    raise RuntimeError("D-Bus proxy is stopped")
                self._result_queues[id_] = q
                self._req_queue.put((id_, method, args, kwargs))
            t_queued = time.monotonic()
            _trace(self.logger, "[DBUS-TRACE] rid=%s stage=REQUEST_QUEUED method=%s "
                "thread=%s tid=%s t=%.6f dt_since_entry=%.6f",
                rid, method, threading.current_thread().name,
                threading.get_ident(), t_queued, t_queued - t_entry)
            call_timeout = timeout if timeout is not None else self._call_timeout
            try:
                result, exc = q.get(timeout=call_timeout)
            except queue.Empty:
                with self._lock:
                    self._result_queues.pop(id_, None)
                _trace(self.logger, "[DBUS-TRACE] rid=%s stage=CALLER_TIMEOUT method=%s "
                    "thread=%s tid=%s t=%.6f total=%.6f budget=%.3fs "
                    "note=worker result not yet delivered (worker still "
                    "processing, or lost the result)",
                    rid, method, threading.current_thread().name,
                    threading.get_ident(), time.monotonic(),
                    time.monotonic() - t_entry, call_timeout)
                raise TimeoutError(f"D-Bus call {method!r} timed out after {call_timeout}s") from None
            t_recv = time.monotonic()
            _trace(self.logger, "[DBUS-TRACE] rid=%s stage=CALLER_RECEIVED method=%s "
                "thread=%s tid=%s t=%.6f total=%.6f exc=%s",
                rid, method, threading.current_thread().name,
                threading.get_ident(), t_recv, t_recv - t_entry,
                "none" if exc is None else repr(exc))
            if exc:
                raise exc
            return result

        def health(self) -> dict:
            return {"healthy": self._healthy.is_set(), "init_failed": self._init_failed.is_set()}

        def wait_for_interface(self, timeout: float = None):
            """Return the BluezDBusInterface once the worker has created
            it, or None when it failed / did not appear within `timeout`.
            Used by advertising to obtain the proxy-owned (mainlooped)
            connection for object export.  None -> DBUS.INTERFACE_WAIT_TIMEOUT."""
            if timeout is None:
                timeout = getattr(self, "_interface_wait_timeout", self._op_settings.interface_wait_timeout)
            poll = getattr(self, "_interface_wait_poll_interval", self._op_settings.interface_wait_poll_interval)
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                if self._init_failed.is_set() or self._stopped:
                    return None
                real = self._real
                if real is not None:
                    return real
                time.sleep(poll)
            real = self._real
            return real if real is not None and not self._init_failed.is_set() else None

        def stop(self):
            """Idempotent teardown, in strict order:
            1. stop accepting new calls,
            2. signal + join the worker (it finishes the in-flight
               request, then exits on the sentinel -- no queued work is
               lost, nothing new is accepted),
            3. quit the proxy-owned GLib mainloop and join its thread
               (no more dispatching on the connection),
            4. close the D-Bus connection.
            Leaves no worker thread, no mainloop thread and no
            pairing thread behind (Pair runs on the worker with a
            per-call timeout -- there is no helper thread to leave)."""
            with self._lock:
                if self._stopped:
                    return
                self._stopped = True
            self._req_queue.put(None)
            if self._worker is not None:
                self._worker.join(timeout=self._worker_join_timeout)
            if self._worker is not None and self._worker.is_alive():
                self.logger.warning("D-Bus worker thread did not stop within %s seconds", self._worker_join_timeout)
            else:
                _trace(self.logger, "[DBUS-TRACE] stage=WORKER_STOPPED t=%.6f", time.monotonic())
            # Synchronous work has drained; asynchronous replies must not
            # leave callers waiting after the dispatcher is stopped.
            with self._lock:
                abandoned = list(self._result_queues.values())
                self._result_queues.clear()
            for q in abandoned:
                q.put((None, RuntimeError("D-Bus proxy stopped")))
            if self._glib_loop is not None:
                try:
                    self._glib_loop.quit()
                except Exception as e:
                    # A failed mainloop quit means the
                    # dispatcher thread's exit now depends solely on the
                    # bounded join and its liveness warning below -- the
                    # failure itself must be visible.
                    self.logger.warning(
                        "GLib mainloop quit failed during proxy stop; "
                        "relying on the bounded thread join: %s", e)
                if self._glib_loop_thread.is_alive():
                    self._glib_loop_thread.join(timeout=self._worker_join_timeout)
                if self._glib_loop_thread.is_alive():
                    self.logger.warning("D-Bus GLib mainloop thread did not stop within %s seconds", self._worker_join_timeout)
                else:
                    _trace(self.logger, "[DBUS-TRACE] stage=MAINLOOP_STOPPED t=%.6f", time.monotonic())
            real = self._real
            if real is not None:
                try:
                    real.close()
                    _trace(self.logger, "[DBUS-TRACE] stage=CONNECTION_CLOSED t=%.6f", time.monotonic())
                except Exception as e:
                    self.logger.debug("D-Bus connection close failed: %s", e)

        def get_devices(self):
            return self._call("get_devices")

        def get_scan_devices(self):
            return self._call("get_scan_devices")

        def connect_device(self, mac):
            # A genuine LE connect may outlast ordinary property reads.
            # Its asynchronous wire deadline fits inside its caller budget.
            wire = self._op_settings.connect_timeout
            return self._call("connect_device", mac,
                              timeout=max(self._call_timeout, wire + self._op_settings.connect_proxy_margin))

        def disconnect_device(self, mac):
            return self._call("disconnect_device", mac)

        def remove_device(self, mac):
            return self._call("remove_device", mac)

        def is_connected(self, mac):
            return self._call("is_connected", mac)

        def services_resolved(self, mac):
            return self._call("services_resolved", mac)

        def gatt_read(self, mac, uuid, timeout=None):
            if timeout is None:
                timeout = self._manual_read_timeout
            return self._call("gatt_read", mac, uuid, timeout, timeout=timeout)

        def gatt_write(self, mac, uuid, value, timeout=None):
            # `timeout` bounds the whole proxied call (write +, in the
            # fallback case, the GetManagedObjects re-resolution); it is
            # consumed here, NOT forwarded to the interface method.
            if timeout is not None:
                return self._call("gatt_write", mac, uuid, value, timeout=timeout)
            return self._call("gatt_write", mac, uuid, value)

        def gatt_write_manual(self, mac, uuid, value, timeout=None):
            # Same worker/GLib transport and caller budget; no new bus or retry.
            if timeout is not None:
                return self._call("gatt_write_manual", mac, uuid, value, timeout=timeout)
            return self._call("gatt_write_manual", mac, uuid, value)

        def start_scan(self):
            return self._call("start_scan")

        def stop_scan(self):
            return self._call("stop_scan")

        def register_advertisement(self, ad_obj):
            return self._call("register_advertisement", ad_obj)

        def unregister_advertisement(self, ad_obj):
            return self._call("unregister_advertisement", ad_obj)

        def trust_device(self, mac):
            return self._call("trust_device", mac)

        def complete_agent_startup(self, enable_power=False):
            result = self._call("complete_agent_startup", enable_power,
                timeout=self._startup_settings.startup_timeout + self._op_settings.startup_proxy_margin)
            self._startup_ready = True
            return result

        def continue_without_agent(self, enable_power=False):
            raise RuntimeError("Agent1 registration is mandatory when enabled; fallback is disabled")

        def register_lifecycle_agent(self):
            return self._call("register_lifecycle_agent", timeout=self._op_settings.agent_proxy_timeout)

        def unregister_lifecycle_agent(self):
            return self._call("unregister_lifecycle_agent", timeout=self._op_settings.agent_proxy_timeout)

        def power_off_lifecycle(self):
            return self._call("power_off_lifecycle")

        def manual_pair_device(self, mac):
            return self._call("manual_pair_device", mac, timeout=self._op_settings.manual_pair_proxy_timeout)

        def pair_device(self, mac, timeout=None):
            # Like Connect, automatic Pair has its own caller budget: the
            # caller outlasts the Pair reply deadline instead of giving up at
            # CALL_TIMEOUT while the worker still waits for BlueZ.
            timeout = timeout if timeout is not None else self._pair_timeout
            return self._call("pair_device", mac, timeout,
                              timeout=self._op_settings.pair_caller_wait(timeout))

    class BluezDBusInterface:
        _op_settings = DBusOperationSettings()
        # APP.PAIR_TRUST_ALL / APP.PAIR_TRUST_MACS gate the --manual-pairing Pair
        # submission with the connector's pair_trust_allowed rule (registry defaults
        # for __new__-built instances; __init__ captures the configuration).
        _pair_trust = ConnectorPreparationSettings()
        # DBUS.AGENT_PATH / AGENT_CAPABILITY / AGENT_MANAGER_PATH / AGENT_IFACE
        # (registry defaults for __new__-built instances; __init__ captures
        # the validated configuration).
        _agent_settings = AgentRegistrationSettings()
        # DBUS.*_ERRORS / *_ERROR_MARKERS / *_ERROR_SUFFIXES.
        _error_policy = DBusErrorPolicySettings()
        # DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL (registry default for __new__
        # instances; __init__ captures the validated configuration).
        _discovery_settings = DBusDiscoverySettings()
        # DBUS.PAIR_UNKNOWN_STATE_POLICY for pair_device (registry default for
        # __new__ instances; __init__ captures the validated configuration).
        _pair_state_settings = DBusPairStateSettings()
        # Class-level defaults double as safe fallbacks when a test builds
        # an instance via __new__ (bypassing __init__); the live values
        # come from the DBUS config section via __init__.
        _SERVICE_NAME_DEFAULT = DEFAULTS['DBUS']['SERVICE_NAME']
        # Log a "no Device1 with this Address" miss at most this often
        # per address (polling callers must not spam the debug log;
        # DBUS.PATH_MISS_LOG_INTERVAL), and the shared bound for the
        # device-path / characteristic-path caches (DBUS.CACHE_MAX_SIZE).
        # Registry defaults for __new__ instances; __init__ captures both
        # from one DBusPathCacheSettings snapshot.
        _PATH_MISS_LOG_INTERVAL = DEFAULTS['DBUS']['PATH_MISS_LOG_INTERVAL']
        _CACHE_MAX_SIZE = DEFAULTS['DBUS']['CACHE_MAX_SIZE']
        # Seconds between repeated "GetManagedObjects failed"
        # warnings for the same address while resolving its Device1 path
        # (polling callers during a D-Bus outage must not spam the log).
        # Deliberately a fixed bound, not a new configuration knob: it
        # only paces one diagnostic's cadence, it does not gate any
        # behavior (every call still attempts GetManagedObjects).
        _RESOLVE_FAIL_LOG_INTERVAL = 30.0
        # Connect attempts after a missing-object reply inside one Connect
        # call (DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS); registry default for
        # __new__ instances, captured by __init__.
        _CONNECT_RESOLVE_ATTEMPTS = DEFAULTS['DBUS']['CONNECT_PATH_RESOLVE_ATTEMPTS']
        # -------------------------------------------------------------
        # BlueZ / D-Bus protocol interface names (DBUS.DEVICE_IFACE etc.).
        # __init__ captures one validated BluezProtocolSettings into
        # self._protocol and self._*_iface; the class-level *_DEFAULT
        # values (the registry defaults, not second copies) keep
        # __new__-constructed test instances working through the getattr seam.
        # -------------------------------------------------------------
        _DEVICE_IFACE_DEFAULT = DEFAULTS['DBUS']['DEVICE_IFACE']
        _ADAPTER_IFACE_DEFAULT = DEFAULTS['DBUS']['ADAPTER_IFACE']
        _GATT_SERVICE_IFACE_DEFAULT = DEFAULTS['DBUS']['GATT_SERVICE_IFACE']
        _GATT_CHAR_IFACE_DEFAULT = DEFAULTS['DBUS']['GATT_CHAR_IFACE']
        _OBJECT_MANAGER_IFACE_DEFAULT = DEFAULTS['DBUS']['OBJECT_MANAGER_IFACE']
        _PROPERTIES_IFACE_DEFAULT = DEFAULTS['DBUS']['PROPERTIES_IFACE']
        _AGENT_MANAGER_IFACE_DEFAULT = DEFAULTS['DBUS']['AGENT_MANAGER_IFACE']

        def _iface(self, short):
            """Live protocol-interface name for *short* (e.g. "device"),
            falling back to the matching class-level *_IFACE_DEFAULT
            constant when the instance attribute is absent
            (__new__-constructed test objects)."""
            return getattr(self, "_" + short + "_iface", None) or getattr(
                self, "_" + short.upper() + "_IFACE_DEFAULT")

        def _trace_iface(self, obj, iface_name):
            """Wrap dbus.Interface so every python-dbus method invocation
            logs DBUS_METHOD_INVOKED / DBUS_METHOD_RETURNED /
            DBUS_METHOD_RAISED (stages 5/6 of the [DBUS-TRACE] sequence,
            including which THREAD made the call).  Pure logging:
            arguments, return values and exceptions pass through
            untouched."""
            inner = dbus.Interface(obj, iface_name)
            logger = self.logger

            class _Traced:
                def __getattr__(self, name):
                    target = getattr(inner, name)

                    def _invoke(*a, **kw):
                        t0 = time.monotonic()
                        _trace(logger, "[DBUS-TRACE] stage=DBUS_METHOD_INVOKED "
                            "iface=%s member=%s thread=%s tid=%s t=%.6f "
                            "n_args=%d",
                            iface_name, name,
                            threading.current_thread().name,
                            threading.get_ident(), t0, len(a))
                        try:
                            result = target(*a, **kw)
                        except Exception as e:
                            _trace(logger, "[DBUS-TRACE] stage=DBUS_METHOD_RAISED "
                                "iface=%s member=%s thread=%s tid=%s "
                                "t=%.6f dur=%.6f exc=%r",
                                iface_name, name,
                                threading.current_thread().name,
                                threading.get_ident(), time.monotonic(),
                                time.monotonic() - t0, e)
                            raise
                        _trace(logger, "[DBUS-TRACE] stage=DBUS_METHOD_RETURNED "
                            "iface=%s member=%s thread=%s tid=%s t=%.6f "
                            "dur=%.6f",
                            iface_name, name,
                            threading.current_thread().name,
                            threading.get_ident(), time.monotonic(),
                            time.monotonic() - t0)
                        return result
                    return _invoke
            return _Traced()

        def __init__(self, config, logger, mainloop=None):
            self._object_settings = BluetoothObjectSettings.from_config(config)
            # One validated protocol snapshot before any bus effect.
            self._protocol = BluezProtocolSettings.from_config(config)
            self._agent_settings = AgentRegistrationSettings.from_config(config)
            self._error_policy = DBusErrorPolicySettings.from_config(config)
            self._discovery_settings = DBusDiscoverySettings.from_config(config)
            self._pair_state_settings = DBusPairStateSettings.from_config(config)
            self._path_settings = DBusPathCacheSettings.from_config(config)
            self._lifecycle_settings = DBusLifecycleSettings.from_config(config)
            self._op_settings = DBusOperationSettings.from_config(config)
            # Only the two Pair/Trust gate fields are captured here; the other
            # preparation fields keep registry defaults and are not used by this worker.
            self._pair_trust = ConnectorPreparationSettings(
                pair_trust_all=config.get('APP.PAIR_TRUST_ALL', bool, DEFAULTS['APP']['PAIR_TRUST_ALL']),
                pair_trust_macs=config.get('APP.PAIR_TRUST_MACS', list, DEFAULTS['APP']['PAIR_TRUST_MACS']))
            self._async_lock = threading.Lock()
            self._pending_async = {}
            self._connect_timeout = self._op_settings.connect_timeout
            self.config = config
            self._startup_settings = StartupSettings.from_config(config)
            self.logger = logger
            # Bus service name (DBUS.SERVICE_NAME), from the protocol snapshot.
            self._service_name = self._protocol.service_name
            # Per-address rate limit for "no Device1" debug misses
            # (DBUS.PATH_MISS_LOG_INTERVAL) and the shared bound for the
            # device-path / characteristic-path caches (DBUS.CACHE_MAX_SIZE).
            self._path_miss_log_interval = self._path_settings.path_miss_log_interval
            self._cache_max_size = self._path_settings.cache_max_size
            # Connect attempts after a missing-object reply inside one Connect
            # call (DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS, validated 1..10).
            self._connect_resolve_attempts = self._path_settings.connect_path_resolve_attempts
            # Pair reply deadline when the caller gives none (DBUS.PAIR_TIMEOUT).
            self._pair_timeout_default = self._op_settings.pair_timeout
            t_bus = time.monotonic()
            try:
                self.bus = dbus.SystemBus(mainloop=mainloop)
            except TypeError:
                # Very old python-dbus without the mainloop= kwarg.
                if mainloop is not None:
                    try:
                        dbus.set_default_main_loop(mainloop)
                        self.bus = dbus.SystemBus()
                    except Exception:
                        self.bus = dbus.SystemBus()
                else:
                    self.bus = dbus.SystemBus()
            # GTK keeps dispatching during/after proxy teardown. Do not let
            # libdbus terminate the process on the intentional disconnect.
            if hasattr(self.bus, "set_exit_on_disconnect"):
                self.bus.set_exit_on_disconnect(False)
            _trace(self.logger, "[DBUS-TRACE] stage=SYSTEM_BUS_CREATED thread=%s tid=%s "
                "t=%.6f dt=%.6f mainloop=%s "
                "(connection created explicitly with the proxy-owned "
                "GLib mainloop; the proxy installed it as default "
                "BEFORE this point)",
                threading.current_thread().name, threading.get_ident(),
                time.monotonic(), time.monotonic() - t_bus,
                "GLIB" if mainloop is not None else "NONE")
            self._adapter_path = self._object_settings.adapter_path
            self.adapter = None
            self.device_manager = None
            self._bluez_initialized = False
            self._mainloop = mainloop
            self._scanning = False
            # Cache AD_MANAGER_IFACE once during construction
            self._ad_manager_iface = self._object_settings.ad_manager_iface
            # BlueZ / D-Bus protocol interface names and UUID expansion
            # (DBUS.DEVICE_IFACE etc.), all from the one protocol snapshot.
            protocol = self._protocol
            self._device_iface = protocol.device_iface
            self._adapter_iface = protocol.adapter_iface
            self._gatt_service_iface = protocol.gatt_service_iface
            self._gatt_char_iface = protocol.gatt_char_iface
            self._object_manager_iface = protocol.object_manager_iface
            self._properties_iface = protocol.properties_iface
            self._agent_manager_iface = protocol.agent_manager_iface
            self._short_uuid_pattern = protocol.short_uuid_regex
            self._uuid_base_fmt = protocol.uuid_base_fmt
            # Resolved Device1 object paths: address(lower) -> object path.
            # A Device1 object path is NOT derivable from the Bluetooth
            # address: BlueZ exports the object under the suffix of the
            # ORIGINAL pairing, while Device1.Address carries the current
            # address (real-hardware evidence: Address 0A:0B:0C:0D:0E:10
            # at /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98).  The address is
            # the identity; the object path is discovered from BlueZ.
            self._device_paths = {}
            self._device_paths_lock = threading.Lock()
            self._path_miss_log = {}
            # Resolved GattCharacteristic1 object paths, keyed by
            # (address(lower), uuid(lower)).  The GATT identity is
            # MAC + UUID; the characteristic object path is ephemeral
            # BlueZ state (a reconnect can move the whole
            # dev_<X>/serviceNN/charNN hierarchy).  Only paths BlueZ
            # itself reported are cached; stale entries are invalidated
            # on missing-object errors and re-resolved (see gatt_write /
            # resolve_characteristic_path).
            self._char_paths = {}
            self._char_paths_lock = threading.Lock()
            manual_settings = ManualGattSettings.from_config(config)
            self._gtk_gatt_strategy = manual_settings.resolution_strategy
            self._manual_gatt_cache = None
            if self._gtk_gatt_strategy == "connection_scoped_cache":
                from ..gatt_resolution import ConnectionGattCache
                self._manual_gatt_cache = ConnectionGattCache(
                    (manual_settings.volume_id, manual_settings.volume_sec_id),
                    self._manual_gatt_snapshot, self._find_characteristic_path,
                    self._iface("device"), self.logger)
            self._adapter_refresh_needed = False
            self._signal_matches = []
            self._discovery_session()
            # With Agent1 required, BlueZ work waits for the registration barrier.
            if not self._lifecycle_settings.agent:
                self.initialize_bluez()

        def initialize_bluez(self):
            if self._bluez_initialized:
                return True
            cache = getattr(self, "_manual_gatt_cache", None)
            if cache is not None:
                cache.reset()
            self.adapter = self._get_adapter()
            self.device_manager = self._trace_iface(
                self.bus.get_object(self._service_name, "/"), self._iface("object_manager"))
            self._bluez_initialized = True
            if self._mainloop is not None:
                self._signal_matches.append(self.bus.add_signal_receiver(
                    self._adapter_changed, signal_name="PropertiesChanged",
                    dbus_interface=self._iface("properties"),
                    bus_name=self._service_name, path=self._adapter_path))
                self._signal_matches.append(self.bus.add_signal_receiver(
                    self._gatt_device_removed, signal_name="InterfacesRemoved",
                    dbus_interface=self._iface("object_manager"),
                    bus_name=self._service_name))
                self._signal_matches.append(self.bus.add_signal_receiver(
                    self._bluez_owner_changed, signal_name="NameOwnerChanged",
                    dbus_interface="org.freedesktop.DBus",
                    bus_name="org.freedesktop.DBus", arg0=self._service_name))
                cache = getattr(self, "_manual_gatt_cache", None)
                if cache is not None:
                    self._signal_matches.append(self.bus.add_signal_receiver(
                        self._manual_gatt_properties, signal_name="PropertiesChanged",
                        dbus_interface=self._iface("properties"),
                        bus_name=self._service_name, path_keyword="path"))
                    self._signal_matches.append(self.bus.add_signal_receiver(
                        self._manual_gatt_added, signal_name="InterfacesAdded",
                        dbus_interface=self._iface("object_manager"),
                        bus_name=self._service_name))
                    cache.prime()
            return True

        def _manual_gatt_snapshot(self, done):
            # Reuse the owned connection and bounded native async-call helper.
            # Never block the GTK/GLib context or create a second bus/thread.
            obj = self.bus.get_object(self._service_name, "/", introspect=False)
            self._begin_call(obj, self._iface("object_manager"), "GetManagedObjects",
                             (), done, reply_transform=lambda objects: objects)

        def _manual_gatt_properties(self, interface, changed, invalidated, path=None):
            cache = getattr(self, "_manual_gatt_cache", None)
            if cache is None or path is None:
                return
            if str(interface) == self._iface("device"):
                cache.observe_device(path, changed, invalidated)
            elif str(interface) in (self._iface("gatt_char"), self._iface("gatt_service")):
                if set(changed).intersection(('UUID', 'Service', 'Device')) or set(invalidated).intersection(('UUID', 'Service', 'Device')):
                    cache.object_changed(path)

        def _manual_gatt_added(self, path, interfaces):
            cache = getattr(self, "_manual_gatt_cache", None)
            if cache is None:
                return
            if self._iface("device") in interfaces:
                cache.observe_device(path, interfaces[self._iface("device")], added=True)
            elif any(i in interfaces for i in (self._iface("gatt_char"), self._iface("gatt_service"))):
                cache.object_changed(path)

        def _adapter_changed(self, interface, changed, invalidated):
            if str(interface) != self._iface("adapter"):
                return
            if (("Powered" in changed and not changed["Powered"])
                    or ("PowerState" in changed and str(changed["PowerState"]) != "on")
                    or any(str(key) in ("Powered", "PowerState") for key in invalidated)):
                # BlueZ keeps this client's discovery session across power-off:
                # release it (StopDiscovery) before the next StartDiscovery.
                self._discovery_session().invalidate(release=True)
                cache = getattr(self, "_manual_gatt_cache", None)
                if cache is not None:
                    cache.reset()
            elif (("Discovering" in changed and not changed["Discovering"])
                    or "Discovering" in invalidated):
                # Released outright, or verified on the next scanner poll
                # (DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL).
                self._discovery_session().discovering_stopped()
            if changed.get("Powered") or str(changed.get("PowerState", "")) == "on":
                cache = getattr(self, "_manual_gatt_cache", None)
                if cache is not None:
                    cache.prime()

        def _gatt_device_removed(self, path, interfaces):
            # A removed object must not remain an address-rotation binding.
            cache = getattr(self, "_manual_gatt_cache", None)
            if cache is not None and any(i in interfaces for i in (
                    self._iface("device"), self._iface("gatt_char"), self._iface("gatt_service"))):
                cache.object_changed(path, removed=True,
                                     device=self._iface("device") in interfaces)
            if self._iface("device") not in interfaces:
                return
            path = str(path)
            with self._device_paths_lock:
                for address, bound in list(self._device_paths.items()):
                    if bound == path:
                        self._device_paths.pop(address, None)
            with self._char_paths_lock:
                for key, characteristic in list(self._char_paths.items()):
                    if characteristic.startswith(path + "/"):
                        self._char_paths.pop(key, None)

        def _bluez_owner_changed(self, name, old, new):
            self._adapter_refresh_needed = True
            self._discovery_session().invalidate()
            with self._device_paths_lock:
                self._device_paths.clear()
            with self._char_paths_lock:
                self._char_paths.clear()
            cache = getattr(self, "_manual_gatt_cache", None)
            if cache is not None:
                cache.reset()
                if new:
                    cache.prime()

        def _adapter_properties(self):
            if getattr(self, "_adapter_refresh_needed", False):
                # Clear before refresh so a concurrent owner change is retained.
                self._adapter_refresh_needed = False
                try:
                    self.adapter = self._get_adapter()
                    self.device_manager = self._trace_iface(
                        self.bus.get_object(self._service_name, "/"), self._iface("object_manager"))
                except Exception:
                    self._adapter_refresh_needed = True
                    raise
            props = self._trace_iface(self.adapter, self._iface("properties"))
            return props.GetAll(self._iface("adapter"), timeout=self._op_settings.adapter_property_timeout)

        def _adapter_is_ready(self):
            try:
                return adapter_ready(self._adapter_properties())
            except Exception as exc:
                self.logger.warning("Adapter state unreadable; Connect suppressed: %s", exc)
                return False

        def _discovery_session(self):
            session = getattr(self, "_discovery", None)
            if session is None:
                session = DiscoverySession(
                    self._adapter_properties,
                    lambda: self._trace_iface(self.adapter, self._iface("adapter")).StartDiscovery(timeout=self._op_settings.discovery_timeout),
                    lambda: self._trace_iface(self.adapter, self._iface("adapter")).StopDiscovery(timeout=self._op_settings.discovery_timeout),
                    self.logger,
                    is_in_progress=lambda exc: (
                        self._dbus_error_name(exc) in self._error_policy.discovery_in_progress_errors),
                    verify_stopped_signal=self._discovery_settings.discovery_verify_stopped_signal)
                self._discovery = session
            return session

        def get_scan_devices(self):
            # Do not submit stale cached devices when the radio/session is down.
            if not self._discovery_session().ensure():
                return {}
            return self.get_devices()

        def _get_adapter(self):
            obj_manager = self._trace_iface(self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), "/"), self._iface("object_manager"))
            objects = obj_manager.GetManagedObjects()
            selected = self._adapter_path
            if self._iface("adapter") in objects.get(selected, {}):
                self._adapter_path = selected
                return self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), selected)
            raise RuntimeError("Configured Bluetooth adapter not found: %s" % selected)

        def close(self):
            """Cancel local pending-call watches, then close the owned bus."""
            cache = getattr(self, "_manual_gatt_cache", None)
            if cache is not None:
                cache.reset(close=True)
            for match in getattr(self, "_signal_matches", []):
                match.remove()
            self._signal_matches = []
            with getattr(self, "_async_lock", threading.Lock()):
                pending = list(getattr(self, "_pending_async", {}).values())
                getattr(self, "_pending_async", {}).clear()
            for call in pending:
                if call is not None:
                    try:
                        call.cancel()
                    except Exception:
                        pass
            try:
                self.bus.close()
            except Exception:
                pass

        # -----------------------------------------------------------------
        # Address -> Device1 object path resolution (the ONLY authority)
        # -----------------------------------------------------------------

        def resolve_device_path(self, mac: str):
            """Return the real ``org.bluez.Device1`` object path for ``mac``.

            Enumerates ``org.freedesktop.DBus.ObjectManager
            .GetManagedObjects`` and returns the object path whose
            ``org.bluez.Device1.Address`` property equals ``mac``
            (compared case-insensitively).  Never reconstructs the path
            from the address: the suffix can legitimately differ from
            the address.  Positive resolutions are cached for the
            interface lifetime (see ``_forget_device_path``); misses are
            re-resolved on every call so a re-pair is picked up
            immediately.  Returns None when no Device1 object matches.
            """
            if not isinstance(mac, str) or not mac.strip():
                return None
            key = mac.strip().lower()
            with self._device_paths_lock:
                cached = self._device_paths.get(key)
            if cached:
                return cached
            try:
                objects = self.device_manager.GetManagedObjects()
            except Exception as e:
                # This failure is THE "D-Bus outage vs device
                # absent" discriminator and was invisible at DEBUG (the
                # default level is INFO) -- exactly the evidence the two
                # most common field reports need.  Warn at most once per
                # address per interval; the map is pruned on the log path
                # exactly like _log_path_miss so it stays bounded.  The
                # rate limit paces LOGGING only -- every call below still
                # attempts GetManagedObjects and returns None, so the
                # retry semantics callers see are unchanged.
                now = time.monotonic()
                key = mac.strip().lower()
                interval = getattr(
                    self, "_resolve_fail_log_interval",
                    self._RESOLVE_FAIL_LOG_INTERVAL)
                fail_log = getattr(self, "_resolve_fail_log", None)
                if fail_log is None:
                    fail_log = self._resolve_fail_log = {}
                if now - fail_log.get(key, 0.0) >= interval:
                    expired = [k for k, t in fail_log.items()
                               if now - t >= interval]
                    for k in expired:
                        del fail_log[k]
                    fail_log[key] = now
                    self.logger.warning(
                        "GetManagedObjects failed while resolving %s; the "
                        "D-Bus object manager is unreachable and device "
                        "operations will treat the device as not "
                        "available: %s", mac, e)
                return None
            resolved = self._match_device_path(
                objects, mac, self._iface("device"))
            if resolved:
                self.logger.debug("Resolved Device1 %s -> %s", mac, resolved)
                with self._device_paths_lock:
                    if len(self._device_paths) > getattr(self, "_cache_max_size", self._CACHE_MAX_SIZE):
                        self._device_paths.clear()
                    self._device_paths[key] = resolved
                return resolved
            self._log_path_miss(mac)
            return None

        @staticmethod
        def _match_device_path(objects, mac: str, device_iface: str = DEFAULTS['DBUS']['DEVICE_IFACE']):
            """THE single Device1.Address -> object-path matcher.

            Device operations (resolve_device_path) and the GATT
            fallback (resolve_characteristic_path) MUST both go through
            this matcher: the Bluetooth address is the identity, the
            object path is whatever BlueZ reports in GetManagedObjects,
            and the two are never assumed to be related (the target
            device's Address lives at a path suffix that is NOT derived
            from it).  Compared case-insensitively; never raises.

            ``device_iface`` carries the configured interface name
            (DBUS.DEVICE_IFACE); the default keeps direct/static calls
            working."""
            if not isinstance(mac, str) or not mac.strip():
                return None
            target = mac.strip().upper()
            for path, ifaces in objects.items():
                if not ifaces or device_iface not in ifaces:
                    continue
                props = ifaces.get(device_iface) or {}
                addr = props.get("Address")
                if addr is None:
                    continue
                try:
                    if str(addr).strip().upper() == target:
                        return str(path)
                except Exception:
                    continue
            return None

        def _forget_device_path(self, mac: str):
            """Drop the cached resolution (device removed / re-paired)."""
            with self._device_paths_lock:
                self._device_paths.pop((mac or "").lower(), None)

        def _log_path_miss(self, mac: str):
            now = time.monotonic()
            key = mac.lower()
            interval = getattr(
                self, "_path_miss_log_interval", self._PATH_MISS_LOG_INTERVAL)
            if now - self._path_miss_log.get(key, 0.0) < interval:
                return
            # Bound the miss map without any new knob.  An entry
            # with age >= interval is behaviorally identical to absence
            # for the rate-limit gate above (absent: now - 0.0 >= interval
            # -> log; expired: now - last >= interval -> log), so pruning
            # exactly those entries cannot change when any line is logged
            # -- the next miss for the same mac logs exactly as it would
            # have.  Pruning runs only on the log path (past the
            # fresh-entry early-return), so its cost is naturally
            # rate-limited, and the map stays bounded by the number of
            # distinct macs that missed within one interval window
            # (rotating RPAs age out instead of accumulating forever).
            # Same single-worker-thread ownership as before; no new
            # synchronization.
            expired = [k for k, t in self._path_miss_log.items()
                       if now - t >= interval]
            for k in expired:
                del self._path_miss_log[k]
            self._path_miss_log[key] = now
            self.logger.debug(
                "No org.bluez.Device1 with Address %s in GetManagedObjects", mac)

        @staticmethod
        def _dbus_error_name(exc) -> str:
            try:
                return exc.get_dbus_name() or ""
            except Exception:
                return ""

        def _error_is_missing_object(self, exc) -> bool:
            # DBUS.MISSING_OBJECT_ERROR_MARKERS in the error name or message.
            return self._error_policy.is_missing_object(self._dbus_error_name(exc), str(exc))

        def _drop_resolved_path_if_missing(self, mac: str, path: str, exc) -> bool:
            """Forget a cached resolution when BlueZ reports the object
            gone (device removed / re-paired under another suffix), so
            the next operation re-resolves fresh.  True when dropped."""
            if not self._error_is_missing_object(exc):
                return False
            with self._device_paths_lock:
                if self._device_paths.get(mac.lower()) == path:
                    self._device_paths.pop(mac.lower(), None)
            return True

        def get_devices(self):
            objects = self.device_manager.GetManagedObjects()
            devices = {}
            device_iface = self._iface("device")
            for ifaces in objects.values():
                if device_iface in ifaces:
                    props = ifaces[device_iface]
                    mac = props.get("Address")
                    name = props.get("Name", "")
                    if mac:
                        devices[mac] = name
            return devices

        def _begin_call(self, obj, iface_name, member, args, done,
                        success=None, failure=None, wire_timeout_override=None, reply_transform=None):
            """Submit a bounded native asynchronous D-Bus call.

            No helper thread waits on the connection. GLib delivers replies.
            Timeout only ends the D-Bus wait, NOT a remote Bluetooth operation.
            """
            budgets = self._op_settings  # captured once; no per-call configuration read
            wire_timeout = (budgets.connect_timeout if member == "Connect"
                            else min(budgets.async_wire_timeout_cap,
                                     budgets.call_timeout * budgets.async_wire_budget_fraction))
            if wire_timeout_override is not None:
                wire_timeout = wire_timeout_override
            token = object()
            with self._async_lock:
                self._pending_async[token] = None

            def finish(result=None, exc=None):
                with self._async_lock:
                    if token not in self._pending_async:
                        return
                    self._pending_async.pop(token)
                done(result, exc)

            def reply(*values):
                _trace(self.logger, "[DBUS-TRACE] stage=DBUS_METHOD_RETURNED "
                       "iface=%s member=%s async=True", iface_name, member)
                try:
                    result = reply_transform(*values) if reply_transform is not None else success
                except Exception as exc:
                    finish(None, exc)
                else:
                    finish(result)

            def error(exc):
                _trace(self.logger, "[DBUS-TRACE] stage=DBUS_METHOD_RAISED "
                       "iface=%s member=%s async=True exc=%r", iface_name, member, exc)
                if failure is not None:
                    result, exc = failure(exc)
                    finish(result, exc)
                else:
                    finish(None, exc)

            try:
                _trace(self.logger, "[DBUS-TRACE] stage=DBUS_METHOD_INVOKED "
                       "iface=%s member=%s async=True timeout=%.3f",
                       iface_name, member, wire_timeout)
                pending = getattr(dbus.Interface(obj, iface_name), member)(
                    *args, reply_handler=reply, error_handler=error,
                    timeout=wire_timeout)
                with self._async_lock:
                    if token in self._pending_async:
                        self._pending_async[token] = pending
            except Exception as exc:
                error(exc)

        def complete_agent_startup(self, enable_power=False):
            if not getattr(self, "_agent_registered", False):
                raise RuntimeError("Agent1 registration has not completed successfully")
            return self._finish_startup(enable_power)

        def continue_without_agent(self, enable_power=False):
            raise RuntimeError("Agent1 registration is mandatory when enabled; fallback is disabled")

        def _finish_startup(self, enable_power=False):
            if enable_power:
                from ..startup import wait_until_ready
                obj = self.bus.get_object(self._service_name, self._adapter_path, introspect=False)
                props = dbus.Interface(obj, self._iface("properties"))
                wait_until_ready(
                    lambda budget: props.GetAll(self._iface("adapter"), timeout=budget),
                    lambda budget: props.Set(self._iface("adapter"), "Powered",
                        dbus.Boolean(True, variant_level=1), timeout=budget),
                    timeout=self._startup_settings.startup_timeout,
                    poll_interval=self._startup_settings.startup_poll_interval,
                    report=self.logger.info,
                    property_call_timeout=self._startup_settings.property_call_timeout)
            self.initialize_bluez()
            return True

        def begin_register_lifecycle_agent(self, done):
            from ..agent import LifecycleAgent
            agent = self._agent_settings
            path = agent.agent_path
            capability = agent.agent_capability
            owner = self.bus.get_name_owner(self._service_name)
            if getattr(self, "_agent_registered", False) and getattr(self, "_agent_owner", None) == owner:
                done(True, None)
                return
            self._agent_registered = False
            if getattr(self, "_lifecycle_agent", None) is None:
                agent_type = LifecycleAgent
                # The module class exports the registry-default interface.
                if getattr(agent_type, "INTERFACE", agent.agent_iface) != agent.agent_iface:
                    agent_type = agent_type.for_interface(agent.agent_iface)
                # DBUS.AGENT_CANCEL_ERROR; injected agent factories keep their
                # historical signature while the registry default is in use.
                extra = ({} if agent.agent_cancel_error == DEFAULTS['DBUS']['AGENT_CANCEL_ERROR']
                         else {'cancel_error': agent.agent_cancel_error})
                self._lifecycle_agent = agent_type(
                    self.bus, path, self.logger,
                    lambda: setattr(self, "_agent_registered", False), **extra)
            self.logger.info("[DBUS-AGENT] RegisterAgent adapter=%s path=%s capability=%s", self._adapter_path, path, capability)
            def completed(result, exc):
                if exc is None:
                    self._agent_owner = owner
                    self._agent_registered = True
                    if getattr(self, "_agent_abandoned", False):
                        self.logger.warning("[DBUS-AGENT] late registration success after fallback; local export remains withdrawn; ownership retained for shutdown cleanup")
                    else:
                        self.logger.info("[DBUS-AGENT] RegisterAgent success path=%s", path)
                else:
                    self.logger.warning("[DBUS-AGENT] RegisterAgent failed adapter=%s path=%s: %s", self._adapter_path, path, exc)
                done(result, exc)
            obj = self.bus.get_object(self._service_name, self._agent_settings.agent_manager_path, introspect=False)
            self._begin_call(obj, self._iface("agent_manager"), "RegisterAgent",
                             (dbus.ObjectPath(path), capability), completed,
                             success=True, wire_timeout_override=self._op_settings.agent_wire_timeout)

        def begin_unregister_lifecycle_agent(self, done):
            path = self._agent_settings.agent_path
            if not getattr(self, "_agent_registered", False):
                self.logger.info("[DBUS-AGENT] UnregisterAgent skipped; no owned registration path=%s", path)
                done(False, None)
                return
            if self.bus.get_name_owner(self._service_name) != self._agent_owner:
                self._agent_registered = False
                self.logger.info("[DBUS-AGENT] UnregisterAgent skipped; BlueZ owner changed path=%s", path)
                done(False, None)
                return
            self.logger.info("[DBUS-AGENT] UnregisterAgent adapter=%s path=%s", self._adapter_path, path)
            def completed(result, exc):
                if exc is None:
                    self._agent_registered = False
                    self.logger.info("[DBUS-AGENT] UnregisterAgent success path=%s", path)
                else:
                    self.logger.warning("[DBUS-AGENT] UnregisterAgent failed adapter=%s path=%s: %s", self._adapter_path, path, exc)
                done(result, exc)
            obj = self.bus.get_object(self._service_name, self._agent_settings.agent_manager_path, introspect=False)
            self._begin_call(obj, self._iface("agent_manager"), "UnregisterAgent",
                             (dbus.ObjectPath(path),), completed, success=True, wire_timeout_override=self._op_settings.agent_wire_timeout)

        def power_off_lifecycle(self):
            # Same configured-adapter discovery as the rest of this backend.
            path = self._adapter_path
            self.logger.info("[DBUS-POWER] Set Powered=false adapter=%s", path)
            try:
                adapter = self._get_adapter()
                dbus.Interface(adapter, self._iface("properties")).Set(
                    self._iface("adapter"), "Powered", dbus.Boolean(False, variant_level=1), timeout=self._op_settings.power_off_timeout)
                self.logger.info("[DBUS-POWER] Set Powered=false success adapter=%s", self._adapter_path)
            except Exception as exc:
                self.logger.warning("[DBUS-POWER] Set Powered=false failed adapter=%s: %s", path, exc)
                raise

        def begin_manual_pair_device(self, mac, done):
            if not self._adapter_is_ready():
                done('not-ready', None)
                return
            # Re-enumerate after the settling delay: never use a cached path.
            # A same-name object is not an identity match.
            path = None
            try:
                self._forget_device_path(mac)
                path = self.resolve_device_path(mac)
                if not path:
                    self.logger.info('[MANUAL-PAIR] %s target absent before submission; skipped', mac)
                    done('missing', None)
                    return
                device = self.bus.get_object(self._service_name, path)
                props = self._trace_iface(device, self._iface("properties")).GetAll(
                    self._iface("device"), timeout=self._op_settings.default_reply_deadline())
            except Exception as exc:
                if path:
                    self._drop_resolved_path_if_missing(mac, path, exc)
                self.logger.warning('[MANUAL-PAIR] %s pre-submission target check failed; no Pair/Connect submitted: %s', mac, exc)
                done('unreadable-state', None)
                return
            # Fail closed: unreadable pairing state must not authorize Pair.
            if "Paired" not in props:
                done('unreadable-state', None)
                return
            bonded = bool(props.get("Paired") or props.get("Bonded"))
            # APP.PAIR_TRUST_ALL=false, or a non-empty APP.PAIR_TRUST_MACS without
            # this MAC: never pair automatically; Connect only.
            auto_pair = self._pair_trust.pair_trust_allowed(mac)
            member = "Pair" if auto_pair and not bonded else "Connect"
            if not auto_pair and not bonded:
                if not self._pair_trust.pair_trust_all:
                    self.logger.info('[MANUAL-PAIR] %s not bonded; APP.PAIR_TRUST_ALL=false: Connect, no Pair', mac)
                else:
                    self.logger.info('[MANUAL-PAIR] %s not bonded; not listed in APP.PAIR_TRUST_MACS: Connect, no Pair', mac)
            self.logger.info('[MANUAL-PAIR] mac=%s path=%s member=%s bonded=%s', mac, path, member, bonded)
            def failed(exc):
                name = self._dbus_error_name(exc)
                self.logger.warning('[MANUAL-PAIR] %s %s: %s', member, mac, exc)
                # DBUS.MANUAL_PAIR_ABORT_ERROR/_DETAIL, _RETRYABLE_ERRORS, _REJECTED_ERRORS.
                outcome = self._error_policy.manual_pair_outcome(name, str(exc))
                if outcome is not None:
                    return outcome, None
                return None, TimeoutError('Manual pairing outcome unresolved for %s: %s; further submissions suspended' % (mac, exc))
            self._begin_call(device, self._iface("device"), member, (), done,
                             success='success', failure=failed, wire_timeout_override=self._op_settings.manual_pair_wire_timeout)

        def begin_connect_device(self, mac, done):
            if not self._adapter_is_ready():
                self.logger.warning("Connect suppressed for %s: adapter not ready", mac)
                done(False, None)
                return
            path = self.resolve_device_path(mac)
            if not path:
                self.logger.warning("D-Bus connect: no Device1 object for %s", mac)
                done(False, None)
                return
            device = self.bus.get_object(self._service_name, path)

            def failed(exc):
                self._drop_resolved_path_if_missing(mac, path, exc)
                self.logger.error("D-Bus connect failed for %s: %s", mac, exc)
                name = self._dbus_error_name(exc)
                if name in self._error_policy.connect_unknown_outcome_errors:
                    # Outcome unknown / another connect still pending: do not
                    # immediately retry as if BlueZ definitively rejected it.
                    return None, TimeoutError(
                        "BlueZ Connect outcome unknown for %s: %s" % (mac, exc))
                return False, None

            self._begin_call(device, self._iface("device"), "Connect", (),
                             done, success=True, failure=failed)

        def begin_register_advertisement(self, ad_obj, done):
            self._begin_call(self.adapter, self._ad_manager_iface,
                             "RegisterAdvertisement",
                             (ad_obj.get_path(), dbus.Dictionary({}, signature="sv")),
                             done)

        def begin_unregister_advertisement(self, ad_obj, done):
            self._begin_call(self.adapter, self._ad_manager_iface,
                             "UnregisterAdvertisement", (ad_obj.get_path(),), done)

        def connect_device(self, mac: str) -> bool:
            if not self._adapter_is_ready():
                self.logger.warning("Connect suppressed for %s: adapter not ready", mac)
                return False
            # Connect failures can trigger upper-layer side effects
            # (retry loops, remove-on-timeout), so when BlueZ reports the
            # resolved object missing (UnknownObject) the path is dropped,
            # re-resolved and Connect repeated, up to
            # DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS attempts in total.  Success,
            # any other error, a timeout or an unresolvable device ends the
            # operation; each attempt keeps the same Connect reply deadline.
            attempts = getattr(self, "_connect_resolve_attempts", self._CONNECT_RESOLVE_ATTEMPTS)
            for attempt in range(1, attempts + 1):
                device_path = self.resolve_device_path(mac)
                if not device_path:
                    self.logger.warning("D-Bus connect: no Device1 object for %s", mac)
                    return False
                try:
                    device = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path)
                    dev_iface = self._trace_iface(device, self._iface("device"))
                    dev_iface.Connect(timeout=getattr(self, "_connect_timeout", self._op_settings.connect_timeout))
                    return True
                except dbus.exceptions.DBusException as e:
                    # A missing object always drops its stale cached path.
                    missing = self._drop_resolved_path_if_missing(mac, device_path, e)
                    if missing and attempt < attempts:
                        # The cached object moved (device removed and
                        # re-paired under a different suffix): re-resolve
                        # and retry immediately with the fresh path.
                        self.logger.debug(
                            "D-Bus connect %s: object %s missing; re-resolving (attempt %d of %d)",
                            mac, device_path, attempt + 1, attempts)
                        continue
                    self.logger.error("D-Bus connect failed for %s: %s", mac, e)
                    return False
            return False

        def disconnect_device(self, mac: str):
            device_path = self.resolve_device_path(mac)
            if not device_path:
                self.logger.warning("D-Bus disconnect: no Device1 object for %s", mac)
                return
            try:
                device = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path)
                dev_iface = self._trace_iface(device, self._iface("device"))
                dev_iface.Disconnect()
            except dbus.exceptions.DBusException as e:
                self._drop_resolved_path_if_missing(mac, device_path, e)
                self.logger.warning("D-Bus disconnect failed for %s: %s", mac, e)

        def remove_device(self, mac: str):
            device_path = self.resolve_device_path(mac)
            if not device_path:
                # Nothing exported under this address any more -- the
                # removal goal is already met.
                self.logger.warning(
                    "D-Bus remove_device: no Device1 object for %s (already gone?)", mac)
                return
            try:
                adapter_iface = self._trace_iface(self.adapter, self._iface("adapter"))
                adapter_iface.RemoveDevice(dbus.ObjectPath(device_path))
                # The object is gone: forget the cached resolution so a
                # later re-pair (possibly under a new suffix) re-resolves.
                self._forget_device_path(mac)
            except dbus.exceptions.DBusException as e:
                self._drop_resolved_path_if_missing(mac, device_path, e)
                self.logger.warning("D-Bus remove_device failed for %s: %s", mac, e)

        def is_connected(self, mac: str) -> bool:
            device_path = self.resolve_device_path(mac)
            if not device_path:
                return False
            try:
                device = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path)
                props_iface = self._trace_iface(device, self._iface("properties"))
                connected = props_iface.Get(self._iface("device"), "Connected",
                                            timeout=self._op_settings.default_reply_deadline())
                return bool(connected)
            except dbus.exceptions.DBusException as e:
                self._drop_resolved_path_if_missing(mac, device_path, e)
                return False

        def get_device_property(self, mac: str, prop: str):
            """Read one org.bluez.Device1 property; None when unreadable.

            This is the authoritative observation channel for daemon-side
            device state: unlike parsing `bluetoothctl info`, there is no
            text-shape dependency and no drain window in which an async
            notification can be lost.

            The property is read against the RESOLVED Device1 object path
            (Device1.Address identity via GetManagedObjects), never
            against a path reconstructed from the address.
            """
            device_path = self.resolve_device_path(mac)
            if not device_path:
                self.logger.debug(
                    "D-Bus get_device_property(%s, %s): no Device1 object", mac, prop)
                return None
            try:
                device = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path)
                props_iface = self._trace_iface(device, self._iface("properties"))
                return props_iface.Get(self._iface("device"), prop,
                                      timeout=self._op_settings.default_reply_deadline())
            except dbus.exceptions.DBusException as e:
                self._drop_resolved_path_if_missing(mac, device_path, e)
                self.logger.debug("D-Bus get_device_property(%s, %s) failed: %s", mac, prop, e)
                return None
            except Exception as e:
                self.logger.debug("D-Bus get_device_property(%s, %s) failed: %s", mac, prop, e)
                return None

        def services_resolved(self, mac: str) -> bool | None:
            """True/False when the daemon answered; None when unobservable."""
            value = self.get_device_property(mac, "ServicesResolved")
            if value is None:
                return None
            return bool(value)

        # -----------------------------------------------------------------
        # MAC-based GATT write fallback
        #
        # GATT identity = (Bluetooth MAC, characteristic UUID).  The
        # GattCharacteristic1 object path is ephemeral BlueZ state: the
        # whole /org/bluez/<hci>/dev_<X>/serviceNN/charNN hierarchy can
        # move to a new suffix after a reconnect (the device itself
        # already lives at a suffix != its Address on the target system).
        # Paths are only ever DISCOVERED from GetManagedObjects -- never
        # constructed from the address.
        # -----------------------------------------------------------------

        # Registry defaults for direct classmethod calls; instances use
        # their captured protocol snapshot.
        _UUID_BASE_FMT = DEFAULTS['DBUS']['UUID_BASE_FMT']
        _RE_SHORT_UUID = re.compile(DEFAULTS['DBUS']['SHORT_UUID_PATTERN'])

        @classmethod
        def _uuid_variants(cls, uuid: str, base_fmt: str = None, short_pattern=None) -> tuple:
            """Lower-case forms a configured UUID may compare equal to.

            Config accepts the short 16-bit form ("fdf0") while BlueZ
            always reports the full 128-bit form
            ("0000fdf0-0000-1000-8000-00805f9b34fb"); both must match.

            ``base_fmt`` carries the configured expansion format
            (DBUS.UUID_BASE_FMT); the class-level default keeps direct
            classmethod calls working."""
            u = str(uuid or "").strip().lower()
            if not u:
                return ()
            base = base_fmt or cls._UUID_BASE_FMT
            if (short_pattern if short_pattern is not None else cls._RE_SHORT_UUID).match(u):
                return (u, base % u)
            return (u,)

        @staticmethod
        def _characteristic_belongs_to_device(objects, char_path: str,
                                              char_props, device_path: str,
                                              service_iface: str = DEFAULTS['DBUS']['GATT_SERVICE_IFACE']) -> bool:
            """Ownership check: a matching UUID on ANOTHER device must
            never be selected.

            Base requirement: BlueZ nests GATT objects under their
            device (/org/bluez/<hci>/dev_<X>/serviceNN/charNN); the
            trailing slash keeps the prefix check exact (no partial-
            suffix collisions).  When the dump also carries the parent
            service, the GattCharacteristic1.Service -> GattService1.Device
            property chain must confirm the same device -- the stronger
            BlueZ-native relationship, used instead of trusting path
            string shapes alone."""
            if not char_path.startswith(device_path + "/"):
                return False
            service_path = char_props.get("Service")
            if isinstance(service_path, str):
                service_ifaces = objects.get(service_path)
                if isinstance(service_ifaces, dict):
                    service = service_ifaces.get(service_iface)
                    if isinstance(service, dict):
                        device_prop = service.get("Device")
                        if isinstance(device_prop, str):
                            return str(device_prop) == device_path
            return True

        def _note_address_binding(self, requested: str, current: str, path: str):
            """Report, once per (requested, current) pair, that a GATT target was
            reached through its observed device binding because the device now
            reports a different address than the caller holds."""
            seen = getattr(self, "_address_binding_logged", None)
            if seen is None:
                seen = self._address_binding_logged = set()
            pair = (requested.lower(), current.lower())
            if pair in seen:
                return
            if len(seen) >= getattr(self, "_cache_max_size", self._CACHE_MAX_SIZE):
                seen.clear()
            seen.add(pair)
            self.logger.info(
                "GATT device binding: caller address %s, device now reports %s "
                "(path %s); the address changed while connected", requested, current, path)

        def resolve_characteristic_path(self, mac: str, uuid: str, *, manual=False):
            """Return the CURRENT org.bluez.GattCharacteristic1 path for
            (address, UUID), or None when unresolvable.

            ONE GetManagedObjects round-trip resolves BOTH hops:

                Bluetooth MAC
                    -> org.bluez.Device1 whose Address matches
                       (the same _match_device_path the device ops use)
                    -> org.bluez.GattCharacteristic1 under that device
                       whose UUID matches (+ parent-service ownership)

            The tree read here is the fresh BlueZ state, so a reconnect
            that moved the whole hierarchy is picked up by the very next
            resolution. No path is constructed from the MAC. When no Device1
            carries the address any more (the device changed its address while
            staying connected), BOTH the automatic writers and the GTK manual
            route fall back to the previously observed device binding, which
            must still be exported connected and service-ready."""
            if (not isinstance(mac, str) or not mac.strip()
                    or not isinstance(uuid, str) or not uuid.strip()):
                return None
            try:
                objects = self.device_manager.GetManagedObjects()
            except Exception as e:
                self.logger.debug(
                    "GetManagedObjects failed while resolving GATT %s/%s: %s",
                    mac, uuid, e)
                return None
            device_path = self._match_device_path(
                objects, mac, self._iface("device"))
            if not device_path:
                # A device may change its address while it stays connected (a
                # resolvable private address resolved to the identity address,
                # or the reverse).  The address this caller holds then matches
                # no Device1, yet the connect/property operations resolved it
                # from BlueZ earlier.  Reuse that *observed device binding* --
                # for the automatic writers (ASHA-CONTROL Start/Stop, GATT
                # triggers) as well as the GTK manual route -- never a guessed
                # dev_<MAC> path or a display-name match.  The snapshot must
                # still export this connected, service-ready Device1.
                with self._device_paths_lock:
                    bound = self._device_paths.get(mac.strip().lower())
                props = (objects.get(bound) or {}).get(self._iface("device")) or {}
                if (bound and props.get("Address") and props.get("Connected")
                        and props.get("ServicesResolved")):
                    device_path = bound
                    self._note_address_binding(mac, str(props.get("Address")), bound)
                elif bound and (manual or not props):
                    # Gone from the tree (or, for the manual route, not ready):
                    # drop the binding.  An automatic write that merely finds the
                    # device not service-ready yet keeps it, so the device
                    # operations that share the binding do not flip to "absent".
                    self._forget_device_path(mac)
            if manual and device_path:
                props = (objects.get(device_path) or {}).get(self._iface("device")) or {}
                if not props.get("Connected") or not props.get("ServicesResolved"):
                    return None
            if not device_path:
                self.logger.debug(
                    "GATT resolution: no org.bluez.Device1 with Address %s "
                    "in GetManagedObjects", mac)
                return None
            return self._find_characteristic_path(objects, device_path, uuid)

        def _find_characteristic_path(self, objects, device_path, uuid):
            """Shared UUID + service/device ownership selector for both modes."""
            variants = self._uuid_variants(
                uuid, getattr(self, "_uuid_base_fmt", None) or self._UUID_BASE_FMT,
                getattr(self, "_short_uuid_pattern", None))
            char_iface = self._iface("gatt_char")
            for path, ifaces in objects.items():
                if not ifaces:
                    continue
                char = ifaces.get(char_iface)
                if not isinstance(char, dict):
                    continue
                cuuid = char.get("UUID")
                if (not isinstance(cuuid, str)
                        or cuuid.strip().lower() not in variants):
                    continue
                if not self._characteristic_belongs_to_device(
                        objects, str(path), char, device_path,
                        self._iface("gatt_service")):
                    continue
                resolved = str(path)
                self.logger.debug(
                    "Resolved GattCharacteristic1 %s/%s -> %s",
                    device_path, uuid, resolved)
                return resolved
            self.logger.debug(
                "GATT resolution: no org.bluez.GattCharacteristic1 with "
                "UUID %s under %s", uuid, device_path)
            return None

        @staticmethod
        def _gatt_value_to_bytes(value) -> bytearray:
            """Config GATT values are hex strings ("0xff", "ff01") -- the
            exact shapes bluetoothctl's gatt.write accepts.  bytes /
            bytearray / int / int-list pass through for programmatic
            callers."""
            if isinstance(value, (bytes, bytearray)):
                return bytearray(value)
            if isinstance(value, bool):
                raise ValueError("bool is not a GATT value")
            if isinstance(value, int):
                if not 0 <= value <= 0xFF:
                    raise ValueError("int GATT value out of range: %r" % (value,))
                return bytearray([value])
            if isinstance(value, str):
                text = value.strip()
                if text[:2].lower() == "0x":
                    text = text[2:]
                if not text or len(text) % 2:
                    raise ValueError("odd/empty hex GATT value: %r" % (value,))
                return bytearray.fromhex(text)
            if isinstance(value, (list, tuple)):
                if value and all(isinstance(b, int) and not isinstance(b, bool)
                                 and 0 <= b <= 0xFF for b in value):
                    return bytearray(value)
                raise ValueError("unsupported GATT value: %r" % (value,))
            raise ValueError("unsupported GATT value: %r" % (value,))

        def _gatt_error_is_stale(self, exc) -> bool:
            """True ONLY when the error means the addressed D-Bus object
            is GONE (stale cached characteristic after a reconnect):
            DBUS.MISSING_OBJECT_ERROR_MARKERS or STALE_OBJECT_ERROR_MARKERS.
            Real failures on a live object (org.bluez.Error.Failed /
            NotConnected / InProgress) are NOT stale and must not
            trigger the re-resolution fallback."""
            return self._error_policy.is_stale_object(self._dbus_error_name(exc), str(exc))

        def gatt_read(self, mac, uuid, timeout):
            raise NotImplementedError("GATT readback requires the existing GLib async transport")

        def begin_gatt_read(self, mac, uuid, timeout, done):
            # Resolve by actual Device1.Address + UUID. No guessed object path,
            # cached-value substitution, stale-object retry or new bus.
            path = self.resolve_characteristic_path(mac, uuid)
            if not path:
                done(None, LookupError("Configured characteristic unavailable"))
                return
            obj = self.bus.get_object(self._service_name, path, introspect=False)
            policy = self._error_policy

            def failure(exc):
                name = self._dbus_error_name(exc)
                # DBUS.GATT_READ_UNSUPPORTED/TIMEOUT_ERROR_SUFFIXES; endswith(()) is False.
                if name.endswith(policy.gatt_read_unsupported_error_suffixes):
                    return None, NotImplementedError(str(exc))
                if name.endswith(policy.gatt_read_timeout_error_suffixes):
                    return None, TimeoutError(str(exc))
                return None, exc
            self._begin_call(obj, self._iface('gatt_char'), 'ReadValue',
                (dbus.Dictionary({}, signature='sv'),), done,
                wire_timeout_override=timeout, failure=failure,
                reply_transform=lambda value: bytes(value))

        def _write_gatt_value(self, char_path: str, payload: bytearray):
            obj = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), char_path)
            iface = self._trace_iface(obj, self._iface("gatt_char"))
            # An explicit a{sv}: python-dbus cannot guess a signature from a bare {} and
            # raises "Unable to guess signature from an empty dict" whenever it has no
            # introspection data for the characteristic (ReadValue and the
            # advertisement calls already pass a typed empty dictionary).
            iface.WriteValue(dbus.Array(payload, signature="y"), dbus.Dictionary({}, signature="sv"))

        def _forget_char_path(self, key, expected=None):
            with self._char_paths_lock:
                if expected is None or self._char_paths.get(key) == expected:
                    self._char_paths.pop(key, None)

        def gatt_write_manual(self, mac: str, uuid: str, value) -> bool:
            """GTK: configured fresh resolution or a generation-checked lease.

            Neither mode consumes the automatic writer's characteristic cache.
            Both modes submit at most one WriteValue, never an uncertain retry.
            """
            try:
                payload = self._gatt_value_to_bytes(value)
            except (TypeError, ValueError):
                return False
            cache = getattr(self, "_manual_gatt_cache", None)
            strategy = getattr(self, "_gtk_gatt_strategy", DEFAULTS['GTK']['GATT']['RESOLUTION_STRATEGY'])
            if strategy == "connection_scoped_cache":
                with self._device_paths_lock:
                    bound = self._device_paths.get((mac or "").strip().lower())
                lease = cache.lookup(mac, uuid, bound) if cache is not None else None
                if lease is None or not cache.valid(lease):
                    self.logger.warning("GTK GATT connection cache unavailable for %s/%s; no write sent", mac, uuid)
                    return False
                try:
                    self._write_gatt_value(lease[3], payload)
                except Exception:
                    # Invalidate conservatively, including uncertain responses.
                    # Do not resolve or repeat the write here. A subsequent
                    # readiness/GATT lifecycle event can populate a new entry.
                    cache.invalidate_lease(lease)
                    raise
                return True
            # Fresh mode never looks up, populates or consumes a manual cache.
            path = self.resolve_characteristic_path(mac, uuid, manual=True)
            if not path:
                self.logger.warning("GTK GATT target unavailable for %s/%s", mac, uuid)
                return False
            # Exceptions propagate to the existing manual outcome classifier.
            self._write_gatt_value(path, payload)
            return True

        def gatt_write(self, mac: str, uuid: str, value) -> bool:
            """MAC-based GATT write; the application never supplies or
            knows object paths.

            Preferred (fast) path: a cached characteristic object that
            still answers -> WriteValue, no GetManagedObjects at all.

            Fallback: the cached path is missing or BlueZ reports the
            object gone -> resolve
                MAC -> Device1.Address match
                    -> GattCharacteristic1.UUID match under that device
                    -> CURRENT characteristic path
            -> update the cache -> retry the write ONCE.  A failure of
            the retry is propagated (False); there is no loop."""
            try:
                payload = self._gatt_value_to_bytes(value)
            except (TypeError, ValueError) as e:
                self.logger.error("Rejected GATT write for %s: %s", mac, e)
                return False
            key = ((mac or "").strip().lower(), str(uuid or "").strip().lower())

            with self._char_paths_lock:
                cached = self._char_paths.get(key)
            if cached:
                try:
                    self._write_gatt_value(cached, payload)
                    return True
                except dbus.exceptions.DBusException as e:
                    if self._gatt_error_is_stale(e):
                        self._forget_char_path(key, cached)
                        self.logger.debug(
                            "Cached characteristic %s for %s is gone (%s); "
                            "re-resolving by MAC + UUID", cached, mac, e)
                        # fall through to the resolution fallback
                    else:
                        self.logger.warning(
                            "GATT write to %s/%s failed: %s", mac, uuid, e)
                        return False
                except Exception as e:
                    self.logger.warning(
                        "GATT write to %s/%s failed: %s", mac, uuid, e)
                    return False

            char_path = self.resolve_characteristic_path(mac, uuid)
            if not char_path:
                self.logger.error(
                    "GATT fallback: no characteristic for %s (uuid %s); "
                    "no object path was constructed from the address",
                    mac, uuid)
                return False
            with self._char_paths_lock:
                if len(self._char_paths) > getattr(self, "_cache_max_size", self._CACHE_MAX_SIZE):
                    self._char_paths.clear()
                self._char_paths[key] = char_path
            try:
                self._write_gatt_value(char_path, payload)
                return True
            except dbus.exceptions.DBusException as e:
                # Exactly ONE write after ONE re-resolution; propagate.
                # The freshly resolved path stays cached: it came from a
                # fresh GetManagedObjects moments ago, so it remains the
                # best current knowledge -- a live-object error
                # (NotConnected/Failed) does not make it stale, and a
                # genuinely vanished object 404s again on the next
                # cache-hit write, which re-resolves then.
                self.logger.warning(
                    "GATT write to freshly resolved %s failed: %s",
                    char_path, e)
                return False
            except Exception as e:
                self.logger.warning(
                    "GATT write to freshly resolved %s failed: %s",
                    char_path, e)
                return False

        def start_scan(self):
            return self._discovery_session().request()

        def stop_scan(self):
            self._discovery_session().stop()

        def register_advertisement(self, ad_obj):
            ad_manager = self._trace_iface(self.adapter, self._ad_manager_iface)
            # The options dict needs an explicit signature: a bare {} is
            # only marshalable when introspection supplied the method
            # signature, and dbus-python refuses to GUESS an empty dict
            # ("Unable to guess signature from an empty dict").
            ad_manager.RegisterAdvertisement(
                ad_obj.get_path(), dbus.Dictionary({}, signature="sv"), timeout=self._op_settings.advertisement_timeout)

        def unregister_advertisement(self, ad_obj):
            ad_manager = self._trace_iface(self.adapter, self._ad_manager_iface)
            ad_manager.UnregisterAdvertisement(ad_obj.get_path(), timeout=self._op_settings.advertisement_timeout)

        def trust_device(self, mac: str):
            device_path = self.resolve_device_path(mac)
            if not device_path:
                raise RuntimeError("no Device1 object for %s" % mac)
            device = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path)
            props_iface = self._trace_iface(device, self._iface("properties"))
            try:
                props_iface.Set(self._iface("device"), "Trusted", dbus.Boolean(True))
            except dbus.exceptions.DBusException as e:
                self._drop_resolved_path_if_missing(mac, device_path, e)
                raise

        def pair_device(self, mac: str, timeout: float = None):
            if timeout is None:
                timeout = getattr(self, "_pair_timeout_default", self._op_settings.pair_timeout)
            device_path = self.resolve_device_path(mac)
            if not device_path:
                raise RuntimeError("no Device1 object for %s" % mac)
            # DO NOT re-pair an already paired/bonded device.  The
            # post-connect flow runs this immediately after a CONFIRMED
            # connection; on an already-bonded aid BlueZ's Pair()
            # (a) removes and recreates the bonding, (b) blocks in the
            # daemon well past any sane timeout, and (c) leaves an
            # orphaned thread sharing this mainloop-less connection
            # (real-hardware evidence 2026-09-22: 10 s Pair stall, then
            # is_connected/get_devices/services_resolved all timed out
            # while busctl succeeded in ms).  Mirrors the bluetoothctl
            # pool's Paired/Bonded check (pool.trust_and_pair).
            #
            # A pairing state that cannot be determined is NOT "unpaired":
            # with DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_closed (the default) a
            # failed or timed-out read never leads to Pair().  fail_open is the
            # explicit opt-in to the earlier rule: an unknown state is paired
            # as if unpaired.  Each read has its own reply deadline (the
            # ordinary default, never the ~25 s libdbus default).  The one
            # determinate non-value is a Device1 without a Bonded property
            # (BlueZ answers InvalidArgs "No such property"; Bonded exists
            # since BlueZ 5.65): then the successfully read Paired alone
            # decides, under either policy.
            read_timeout = self._op_settings.default_reply_deadline()
            fail_open = (self._pair_state_settings.pair_unknown_state_policy
                         == DBusPairStateSettings.FAIL_OPEN)
            try:
                props_iface = self._trace_iface(
                    self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path),
                    self._iface("properties"))
                paired = bool(props_iface.Get(self._iface("device"), "Paired", timeout=read_timeout))
            except Exception as e:
                if not fail_open:
                    self.logger.warning(
                        "D-Bus pair %s: Paired unreadable (%s); pairing state unknown, "
                        "Pair not attempted", mac, e)
                    return False
                self.logger.warning(
                    "D-Bus pair %s: Paired unreadable (%s); pairing state unknown, "
                    "attempting Pair (DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_open)", mac, e)
                paired = bonded = False
            else:
                try:
                    bonded = bool(props_iface.Get(self._iface("device"), "Bonded", timeout=read_timeout))
                except Exception as e:
                    bonded = False  # Paired=True alone still skips Pair below.
                    name_of = getattr(e, "get_dbus_name", None)
                    bonded_absent = (callable(name_of)
                                     and name_of() == "org.freedesktop.DBus.Error.InvalidArgs"
                                     and "No such property" in str(e))
                    if bonded_absent:
                        self.logger.debug(
                            "D-Bus pair %s: Device1 has no Bonded property; Paired=%s decides",
                            mac, paired)
                    elif fail_open:
                        paired = False  # unknown state: Pair even when Paired read True
                        self.logger.warning(
                            "D-Bus pair %s: Bonded unreadable (%s); pairing state unknown, "
                            "attempting Pair (DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_open)", mac, e)
                    elif not paired:
                        self.logger.warning(
                            "D-Bus pair %s: Bonded unreadable (%s); pairing state unknown, "
                            "Pair not attempted", mac, e)
                        return False
            if paired or bonded:
                _trace(self.logger, "[DBUS-TRACE] stage=PAIR_SKIPPED_ALREADY_PAIRED mac=%s "
                    "thread=%s tid=%s t=%.6f paired=%s bonded=%s "
                    "(no Pair() issued -- device already connected and "
                    "verified)",
                    mac, threading.current_thread().name,
                    threading.get_ident(), time.monotonic(), paired, bonded)
                return True
            device = self.bus.get_object(getattr(self, "_service_name", self._SERVICE_NAME_DEFAULT), device_path)
            dev_iface = self._trace_iface(device, self._iface("device"))
            # BlueZ's Device1.Pair() takes no timeout argument, and a
            # blocking call with no per-call timeout can wait indefinitely
            # (agent confirmation, daemon back-off).  The previous
            # implementation "solved" that by spawning a helper thread and
            # join(timeout=...) -- but join() only detaches the WAITER: on
            # timeout the helper was left blocked inside Pair() on the SAME
            # connection while the worker kept using it (the 2026-09-22
            # production incident: orphaned _do_pair + starved
            # is_connected/get_devices while busctl succeeded in ms).
            #
            # dbus-python's synchronous call API has a per-call timeout:
            # call(..., timeout=N).  On expiry the pending conversation is
            # cancelled and DBusException
            # (org.freedesktop.DBus.Error.NoReply) is raised, unblocking
            # THIS thread -- no helper thread exists, nothing is orphaned,
            # and the connection is back under a single thread (the
            # worker).  A late reply, if one ever arrives, is unmatched
            # and ignored by the connection.
            t_pair = time.monotonic()
            _trace(self.logger, "[DBUS-TRACE] stage=PAIR_STARTED mac=%s thread=%s "
                "tid=%s t=%.6f timeout=%.3fs "
                "note=per-call D-Bus timeout on the worker connection; "
                "no helper thread spawned",
                mac, threading.current_thread().name,
                threading.get_ident(), t_pair, timeout)
            try:
                dev_iface.Pair(timeout=timeout)
            except dbus.exceptions.DBusException as e:
                name = e.get_dbus_name() or ""
                if self._error_policy.is_pair_timeout(name, str(e)):
                    _trace(self.logger, "[DBUS-TRACE] stage=PAIR_TIMEOUT mac=%s "
                        "thread=%s tid=%s t=%.6f dur=%.6f "
                        "note=per-call D-Bus timeout cancelled the "
                        "conversation; worker thread unblocked in place, "
                        "no orphaned thread, connection back to its "
                        "single owner",
                        mac, threading.current_thread().name,
                        threading.get_ident(), time.monotonic(),
                        time.monotonic() - t_pair)
                    raise TimeoutError(
                        f"Pair {mac} timed out after {timeout}s") from None
                raise
            _trace(self.logger, "[DBUS-TRACE] stage=PAIR_DONE mac=%s thread=%s tid=%s "
                "t=%.6f dur=%.6f",
                mac, threading.current_thread().name,
                threading.get_ident(), time.monotonic(),
                time.monotonic() - t_pair)
            return True

    class DBusBackend(BluetoothBackend):
        supports_gatt_read = True
        # Composite transport (bluetoothctl pool primary, D-Bus fallback):
        # accepts the fallback-boundary authorization callback so an
        # operation invalidated while the primary attempt was in flight
        # never begins a write through the fallback transport.
        supports_write_authorization = True
        def __init__(self, pool, config, logger, external_context=False, thread_settings=None):
            self.config = config
            self._op_settings = DBusOperationSettings.from_config(config)
            self.logger = logger
            self._proxy = DbusProxy(config, logger, external_context=external_context,
                                    thread_settings=(ThreadSettings.from_config(config) if thread_settings is None
                                                     else ThreadSettings.capture(thread_settings)))
            self._pool = pool

        def connect(self, mac: str) -> bool:
            return bool(self._proxy.connect_device(mac))

        def disconnect(self, mac: str) -> None:
            self._proxy.disconnect_device(mac)

        def remove(self, mac: str) -> None:
            self._proxy.remove_device(mac)

        def is_connected(self, mac: str) -> bool:
            return bool(self._proxy.is_connected(mac))

        def services_resolved(self, mac: str) -> bool | None:
            """Authoritative ServicesResolved via D-Bus properties.

            Returns True/False when the daemon answered and None when the
            property could not be read (device object missing, D-Bus
            unavailable) -- callers must treat None as "fall back to the
            bluetoothctl text poll", never as success or failure.
            """
            try:
                return self._proxy.services_resolved(mac)
            except Exception as e:
                self.logger.debug("D-Bus services_resolved(%s) failed: %s", mac, e)
                return None

        def scan_devices(self):
            return self._proxy.get_scan_devices() or {}

        def read_characteristic(self, mac, uuid, timeout=None):
            return self._proxy.gatt_read(mac, uuid, timeout=timeout)

        def write_manual_characteristic(self, mac, uuid, value, timeout=None):
            """GTK-only route: direct existing D-Bus proxy, no CLI-first wait/retry."""
            return bool(self._proxy.gatt_write_manual(mac, uuid, value, timeout=timeout))

        def write_characteristic(self, mac, uuid, value, timeout=None, authorize=None):
            """MAC-based GATT write with a D-Bus fallback.

            Primary (pre-existing, unchanged): the shared bluetoothctl
            pool -- MAC-address based, no object paths involved.

            Fallback (invoked when the pool is absent, its write fails,
            or it raises): BluezDBusInterface.gatt_write -- cached
            characteristic object -> WriteValue; on a stale/missing
            object the characteristic is re-resolved by (MAC, UUID) over
            GetManagedObjects and the write is retried once.  Object
            paths stay an internal detail of this backend; no path is
            ever constructed from the address.

            ``authorize`` (optional): the caller's fallback-boundary
            authorization callback (see
            BluetoothBackend.supports_write_authorization).  A primary
            attempt can block for a long time (pool timeouts) while the
            authorizing operation (e.g. an ASHA-CONTROL Stop) is
            invalidated by a lifecycle transition (sink restart,
            reader-session replacement, shutdown, a newer desired
            state); the fallback revalidation refuses such an operation
            so the stale command never lands through the other
            transport."""
            if self._pool is not None:
                try:
                    if self._pool.execute(mac, uuid, value, timeout):
                        return True
                    if authorize is not None and not authorize():
                        self.logger.info(
                            "bluetoothctl pool GATT write failed for %s (uuid %s); "
                            "fallback write not authorized (operation invalidated); "
                            "D-Bus fallback skipped", mac, uuid)
                        return False
                    self.logger.debug(
                        "bluetoothctl pool GATT write failed for %s (uuid %s); "
                        "trying the D-Bus fallback", mac, uuid)
                except Exception as e:
                    if authorize is not None and not authorize():
                        self.logger.info(
                            "bluetoothctl pool GATT write raised for %s (uuid %s): %s; "
                            "fallback write not authorized (operation invalidated); "
                            "D-Bus fallback skipped", mac, uuid, e)
                        return False
                    self.logger.debug(
                        "bluetoothctl pool GATT write raised for %s (uuid %s): %s; "
                        "trying the D-Bus fallback", mac, uuid, e)
            else:
                self.logger.debug(
                    "DBusBackend: no BluetoothctlPool; using the D-Bus GATT "
                    "fallback for %s (uuid %s)", mac, uuid)
                if authorize is not None and not authorize():
                    self.logger.info(
                        "D-Bus GATT write for %s (uuid %s) not authorized "
                        "(operation invalidated); write skipped", mac, uuid)
                    return False
            try:
                return bool(self._proxy.gatt_write(mac, uuid, value, timeout=timeout))
            except Exception as e:
                self.logger.error(
                    "D-Bus GATT fallback write failed for %s (uuid %s): %s",
                    mac, uuid, e, exc_info=True)
                return False

        def trust_and_pair(self, mac: str, timeout: float | None = None):
            try:
                self._proxy.trust_device(mac)
                # pair_device() answers False when it deliberately did not pair (the
                # pairing state could not be read); that is not a success.
                return self._proxy.pair_device(mac, timeout=timeout) is not False
            except Exception as e:
                self.logger.warning("D-Bus trust/pair failed for %s: %s", mac, e)
                return False

        def close_pool(self, permanent: bool = True):
            """Close the shared bluetoothctl pool, if present."""
            if self._pool:
                self._pool.close_all(permanent=permanent)

        def stop(self):
            """Service shutdown hook."""
            self._proxy.stop()
            self.close_pool()

        def health(self):
            return {"backend": "dbus", "proxy_alive": self._proxy is not None}

else:

    class DBusBackend(BluetoothBackend):
        def __init__(self, pool, config, logger, external_context=False, thread_settings=None):
            # Same signature as the real backend, so a wrongly-selected stub
            # fails with this explicit error rather than a TypeError.
            raise RuntimeError("D-Bus backend not available")

        def connect(self, mac):
            return False

        def disconnect(self, mac):
            pass

        def remove(self, mac):
            pass

        def is_connected(self, mac):
            return False

        def services_resolved(self, mac):
            return None

        def scan_devices(self):
            return {}

        def write_characteristic(self, mac, uuid, value, timeout=None, authorize=None):
            return False

        def close_pool(self, permanent: bool = True):
            pass

        def health(self):
            return {"backend": "dbus", "error": "D-Bus not available"}
