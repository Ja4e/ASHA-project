
#!/usr/bin/env python3
"""Probe 2: the two-thread shared-connection experiment (case C
discriminator).  Replicates asha_manager's production topology WITHOUT
touching BlueZ or the hearing aid:

    production topology (from the 2026-09-22 incident):
      * ONE mainloop-less python-dbus connection, created on the
        DbusProxy worker thread;
      * the worker makes synchronous calls (is_connected, ...);
      * pair_device spawns a SECOND thread (_do_pair) that holds a
        long in-flight Pair() on the SAME connection;
      * afterwards every worker call times out at its caller budget
        while busctl (a separate process) succeeds in ms.

This probe replaces BlueZ with two tiny local services on the SESSION
bus (each with its own GLib mainloop thread, so the service side is
NEVER the bottleneck):
      org.asha_dbus_probe.Slow  -> Slow() : blocks 12 s, returns i
      org.asha_dbus_probe.Fast  -> Fast() : returns i immediately
and one client connection C1 WITHOUT a mainloop:
      T1 (separate thread)  -> Slow() on C1        (the in-flight call)
      main thread           -> Fast() x3 on C1     (the "worker" calls)

Phases:
  P1  control : Fast x3 on C1, nothing else in flight
  P2  shared  : Fast x3 on C1 WHILE T1's Slow() is in flight on C1
  P3  control : Fast x3 on a SECOND fresh connection C2 while T1 in
                flight (isolates per-connection behavior)
  P4  mainloop: Fast x3 on a THIRD connection C3 that HAS a GLib
                mainloop (run on a thread) while T1 is in flight

Expected verdicts:
  P1 ok, P2 STUCK, P3 ok, P4 ok  => CONFIRMED: a mainloop-less
        python-dbus connection is not safe for concurrent blocking
        calls from two threads (the in-flight call's dispatch eats /
        misroutes replies for the other thread).  The production
        worker + orphaned _do_pair thread is exactly this topology
        => case C; the fix is to give the connection a mainloop.
  P1 ok, P2 ok, P3 ok, P4 ok     => concurrent sharing is fine on this
        machine; the production hang is worker-lifecycle specific
        (case D) or BlueZ-side; rely on the [DBUS-TRACE] logs from
        the instrumented asha_manager run.
  P1 already slow                => case B: python-dbus itself is
        broken in this environment (not an asha_manager problem).

Run on the target machine:  python3 dbus_contention_probe.py
Requires python3-dbus and python3-gi (GLib).
"""
import sys
import threading
import time

try:
    import dbus
    import dbus.service
    import dbus.mainloop.glib
    from gi.repository import GLib
except ImportError as e:
    print(f"FATAL: missing dependency for this probe: {e}")
    print("  Debian/Ubuntu: apt install python3-dbus python3-gi")
    sys.exit(2)

SLOW_NAME = "org.asha_dbus_probe.Slow"
FAST_NAME = "org.asha_dbus_probe.Fast"
SLOW_SECONDS = 12
FAST_BUDGET = 10.0
N_FAST = 3
BLOCK_THRESHOLD = 3.0  # >3 s for an immediate service = effectively stuck


# ----------------------------------------------------------------------
# Local test services (each: own thread + own GLib mainloop + own
# connection, so the service side can never queue or contend).
# ----------------------------------------------------------------------
class _Service:
    def __init__(self, name, block_seconds=0.0):
        self.name = name
        self.block_seconds = block_seconds
        self.context = GLib.MainContext.new()
        self.mainloop = GLib.MainLoop(context=self.context)
        self.dbus_loop = dbus.mainloop.glib.DBusGMainLoop(
            main_context=self.context, set_as_default=False)
        self.bus = dbus.SessionBus(mainloop=self.dbus_loop)
        self.bus_name = dbus.service.BusName(self.name, self.bus)
        obj_path = "/probe"
        counter = [0]

        class SvcObj(dbus.service.Object):
            def __init__(self):
                super().__init__(self.bus_name, obj_path)

            @dbus.service.method("org.asha_dbus_probe.Svc",
                                 in_signature="", out_signature="i")
            def Call(self):
                if self.block_seconds:
                    time.sleep(self.block_seconds)
                counter[0] += 1
                return counter[0]

        self.obj = SvcObj()
        self.thread = threading.Thread(target=self.mainloop.run,
                                       daemon=True,
                                       name=f"svc-{name.split('.')[-1]}")
        self.thread.start()
        time.sleep(0.3)  # let the bus name come up

    def stop(self):
        try:
            self.bus_name.close()
        except Exception:
            pass
        try:
            self.mainloop.quit()
        except Exception:
            pass


# ----------------------------------------------------------------------
# Client-side phases
# ----------------------------------------------------------------------
def _fast_proxy(conn):
    return dbus.Interface(conn.get_object(FAST_NAME, "/probe"),
                          "org.asha_dbus_probe.Svc")

def _phase(conn, label):
    fast = _fast_proxy(conn)
    results = []
    stuck = 0
    for i in range(N_FAST):
        t0 = time.monotonic()
        try:
            fast.Call(timeout=FAST_BUDGET)
            dt = time.monotonic() - t0
            stuck += dt > BLOCK_THRESHOLD
            results.append((dt, "OK" if dt <= BLOCK_THRESHOLD else "SLOW"))
            print(f"  {label} fast[{i}]: {dt:8.3f}s  {results[-1][1]}")
        except Exception as e:
            dt = time.monotonic() - t0
            stuck += 1
            results.append((dt, f"TIMEOUT/ERR {type(e).__name__}"))
            print(f"  {label} fast[{i}]: {dt:8.3f}s  TIMEOUT/ERR {type(e).__name__}")
        if stuck >= 2:
            print(f"  {label}: 2 stuck calls -- stopping phase early")
            break
    return results

def _verdict(res):
    if any(dt > BLOCK_THRESHOLD for dt, _tag in res):
        return "STUCK"
    return "OK"

def main():
    # Construct for the side effect (services are registered on the bus).
    _Service(SLOW_NAME, block_seconds=SLOW_SECONDS)
    _Service(FAST_NAME)
    print(f"services up (slow blocks {SLOW_SECONDS}s, fast immediate)")

    conn1 = dbus.SessionBus()  # NO mainloop -- like the production worker
    print(f"client connection C1 created on "
          f"{threading.current_thread().name!r}, mainloop: "
          f"{getattr(conn1, '_mainloop', '?')}")

    p1 = _phase(conn1, "P1")
    print(f"  P1 verdict: {_verdict(p1)}\n")

    # Start the long in-flight call on C1 from a SEPARATE thread
    # (mirror of the orphaned _do_pair thread).
    slow_iface = dbus.Interface(conn1.get_object(SLOW_NAME, "/probe"),
                                "org.asha_dbus_probe.Svc")
    t1 = threading.Thread(target=lambda: slow_iface.Call(timeout=30.0),
                          name="T1-slow")
    t1.start()
    time.sleep(1.0)  # ensure in flight

    p2 = _phase(conn1, "P2")
    print(f"  P2 verdict: {_verdict(p2)}\n")

    conn2 = dbus.SessionBus()  # fresh mainloop-less connection
    p3 = _phase(conn2, "P3")
    print(f"  P3 verdict: {_verdict(p3)}\n")

    # Mainlooped client connection (the intended FIX topology).
    ctx = GLib.MainContext.new()
    loop = GLib.MainLoop(context=ctx)
    dm = dbus.mainloop.glib.DBusGMainLoop(main_context=ctx,
                                          set_as_default=False)
    mt = threading.Thread(target=loop.run, daemon=True, name="C3-mainloop")
    mt.start()
    time.sleep(0.3)
    conn3 = dbus.SessionBus(mainloop=dm)
    p4 = _phase(conn3, "P4")
    print(f"  P4 verdict: {_verdict(p4)}\n")

    t1.join(timeout=SLOW_SECONDS + 15)
    loop.quit()

    v = {label: _verdict(r) for label, r in
         (("P1", p1), ("P2", p2), ("P3", p3), ("P4", p4))}
    print("=" * 62)
    print("SUMMARY:", "  ".join(f"{k}={val}" for k, val in v.items()))
    if v["P1"] != "OK":
        print("=> CASE B: python-dbus direct calls are unhealthy in this")
        print("   environment -- the problem is NOT asha_manager. Inspect")
        print("   the bus/daemon/policy/proxies before touching app code.")
    elif v["P2"] != "OK" and v["P3"] == "OK" and v["P4"] == "OK":
        print("=> CASE C CONFIRMED: two threads sharing ONE mainloop-less")
        print("   python-dbus connection lose/misroute replies while a")
        print("   long call is in flight. Production topology (worker +")
        print("   orphaned _do_pair thread on the shared connection) is")
        print("   exactly this. Fix: attach a GLib mainloop to the")
        print("   DbusProxy connection (and stop orphaning Pair threads).")
    elif v["P2"] == "OK":
        print("=> Concurrent sharing is fine on this machine. The")
        print("   production hang is worker-lifecycle specific (case D)")
        print("   or BlueZ-side: run the instrumented asha_manager and")
        print("   read the [DBUS-TRACE] stage log to localize.")
    else:
        print("=> UNEXPECTED pattern -- capture the full output for")
        print("   analysis.")
    print("=" * 62)
    return 0

if __name__ == "__main__":
    try:
        sys.exit(main())
    finally:
        pass
