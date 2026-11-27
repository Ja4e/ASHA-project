
#!/usr/bin/env python3
"""Probe 1: DIRECT python-dbus calls (no asha_manager, no proxy, no
extra threads).  This is case-A-vs-B discriminator #1.

Run on the target machine (same user as asha_manager):

    python3 dbus_probe.py

Interpretation:
  * fast here (ms)  + asha_manager D-Bus calls time out
        -> the problem is in asha_manager's proxy/worker/threading
           (cases A/C/D) -- continue with probe 2 + the instrumented
           asha_manager run.
  * slow/stuck here too
        -> python-dbus itself is broken in this environment
           (case B) -- inspect the bus (proxy? policy? daemon?);
           asha_manager code is not the cause.
"""
import dbus
import sys
import threading
import time

DEVICE_ADDRESS = "0A:0B:0C:0D:0E:10"

def main():
    print(f"thread={threading.current_thread().name!r} tid={threading.get_ident()}")
    t0 = time.monotonic()
    bus = dbus.SystemBus()
    print(f"SystemBus() in {time.monotonic() - t0:.6f}s; "
          f"connection mainloop: {getattr(bus, '_mainloop', '?')}")

    om = dbus.Interface(bus.get_object("org.bluez", "/"),
                        "org.freedesktop.DBus.ObjectManager")

    print("\n-- GetManagedObjects x5 (user's test) --")
    objects = None
    for i in range(5):
        t0 = time.monotonic()
        objects = om.GetManagedObjects()
        print(f"  run {i}: {time.monotonic() - t0:.6f}s "
              f"objects={len(objects)}")

    # Locate the real device by its CURRENT Address (the path suffix is
    # the ORIGINAL pairing's address and must NOT be assumed equal).
    device_path = None
    for path, ifaces in objects.items():
        dev = ifaces.get("org.bluez.Device1", {})
        if dev.get("Address") == DEVICE_ADDRESS:
            device_path = path
            break
    print(f"\ndevice {DEVICE_ADDRESS} -> object path: {device_path}")
    if device_path is None:
        print("DEVICE NOT FOUND -- is it connected? aborting property reads")
        return 1

    props = dbus.Interface(bus.get_object("org.bluez", device_path),
                           "org.freedesktop.DBus.Properties")
    print("\n-- Properties.Get x3 each --")
    for prop in ("Connected", "Paired", "Bonded", "ServicesResolved"):
        times = []
        for i in range(3):
            t0 = time.monotonic()
            value = props.Get("org.bluez.Device1", prop)
            times.append(time.monotonic() - t0)
        print(f"  {prop} = {value!r}   "
              f"runs: {', '.join(f'{t:.6f}s' for t in times)}")

    print("\nVERDICT: if all runs above are < 0.5s, python-dbus direct "
          "calls are HEALTHY in this environment.")
    return 0

if __name__ == "__main__":
    sys.exit(main())
