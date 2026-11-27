# E2E reconnect smoke: private dbus daemon + fake org.bluez + the REAL
# reader (subprocess busctl/dbus-send against a REAL D-Bus daemon).
#
# Proves the reconnect invariant the unit tests cannot fully demonstrate:
# after the OLD BlueZ device object disappears and the SAME address is
# re-exported under a NEW object path, read_device_property_bool() must
# resolve, use and cache the NEW path -- never reuse the stale one -- and
# the [DBUS-PATH] log must say so.
#
# Scenario (mirrors the real-hardware shape):
#   Phase A  device at the CURRENT real path dev_0A_0B_0C_0D_0E_98
#            (suffix != address); resolve -> OLD path cached.
#   Phase B  RECONNECT: old object removed (fake killed), BlueZ "recreates"
#            the device at dev_AA_BB_CC_DD_EE_FF (the user's example).
#            With a WARM STALE cache, the read must: try the stale path,
#            fail, drop it, re-resolve via GetManagedObjects, answer from
#            the NEW path, and cache the NEW path.
#   Phase C  steady state after reconnect: fast path, no ObjectManager
#            query, no re-resolution ([DBUS-PATH] must stay silent).
#   Phase D  device disappears entirely -> None (unobservable), positive
#            cache dropped.
#   Phase E  device comes back at yet another path after the negative-TTL
#            window -> resolves AGAIN_PATH, never the older ones.
import logging
import os
import subprocess
import sys
import time

SMOKE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SMOKE)))  # project root
BUS_DIR = "/tmp/dbus-smoke"
BUS_ADDR = "unix:path=" + BUS_DIR + "/bus"

MAC = "0A:0B:0C:0D:0E:10"
OLD_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"    # today's real path
NEW_PATH = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"    # post-reconnect path
AGAIN_PATH = "/org/bluez/hci0/dev_10_11_12_13_14_15"  # a second recreation
GUESS_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"  # forbidden construction

sys.path.insert(0, ROOT)
from asha_manager.bluetooth import dbus_property as dp  # noqa: E402


class _Capture(logging.Handler):
    def __init__(self):
        super().__init__(level=logging.DEBUG)
        self.records = []

    def emit(self, record):
        self.records.append(record)

    def text(self):
        return "\n".join(r.getMessage() for r in self.records)

    def path_lines(self):
        return [r.getMessage() for r in self.records
                if "[DBUS-PATH]" in r.getMessage()]


def sh(cmd, env):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True,
                          env=env)


def start_fake(path, value, address, env):
    argv = [sys.executable, os.path.join(SMOKE, "fake_bluez.py"), path, value,
            address]
    p = subprocess.Popen(argv, env=env, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, text=True)
    line = p.stdout.readline().strip()
    if line != "READY":
        p.kill()
        raise RuntimeError("fake_bluez not READY: " + line)
    return p


def kill(p):
    if p is not None:
        try:
            p.kill()
        except Exception:
            pass


def cached_path():
    with dp._path_lock:
        entry = dp._path_cache.get(MAC.lower())
    return entry[0] if entry else None


def read(capture, timeout=3.0):
    n0 = len(capture.records)
    out = dp.read_device_property_bool(MAC, "ServicesResolved", logger=log,
                                       timeout=timeout)
    return out, capture.records[n0:]


def main():
    global log
    os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = BUS_ADDR
    env = dict(os.environ, FAKE_BUS_ADDRESS=BUS_ADDR)

    log = logging.getLogger("reconnect-smoke")
    log.setLevel(logging.DEBUG)
    log.propagate = False
    capture = _Capture()
    log.addHandler(capture)

    results = []
    ok = True

    def check(name, cond, detail=""):
        nonlocal ok
        results.append((name, bool(cond), detail))
        ok = ok and bool(cond)

    # --- private daemon -------------------------------------------------
    # The bus config is created when missing, so a fresh checkout works.
    os.makedirs(BUS_DIR, exist_ok=True)
    if not os.path.exists(BUS_DIR + "/system.conf"):
        with open(BUS_DIR + "/system.conf", "w") as conf:
            conf.write('<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">\n<busconfig>\n  <type>session</type>\n  <listen>unix:path=/tmp/dbus-smoke/bus</listen>\n  <auth>EXTERNAL</auth>\n  <policy context="default">\n    <allow send_destination="*" eavesdrop="true"/>\n    <allow eavesdrop="true"/>\n    <allow own="*"/>\n  </policy>\n</busconfig>\n')

    # system.conf writes its pid to <BUS_DIR>/pid; run_smoke.py historically
    # used that file, so kill both names for a clean slate.
    sh("kill $(cat " + BUS_DIR + "/pid " + BUS_DIR + "/daemon.pid) 2>/dev/null; "
       "rm -f " + BUS_DIR + "/bus " + BUS_DIR + "/pid " + BUS_DIR + "/daemon.pid",
       env)
    daemon = subprocess.Popen(
        ["dbus-daemon", "--config-file=" + BUS_DIR + "/system.conf",
         "--nofork"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1.0)

    fake = None
    try:
        # ---- Phase A: today's real shape --------------------------------
        fake = start_fake(OLD_PATH, "true", MAC, env)
        dp.reset_cli_cache()
        val, recs = read(capture)
        check("A.read_true", val is True, "val=%r" % (val,))
        plines = [r for r in recs if "[DBUS-PATH]" in r.getMessage()]
        check("A.resolved_old_path",
              bool(plines) and OLD_PATH in plines[-1].getMessage()
              and MAC in plines[-1].getMessage(),
              plines[-1].getMessage() if plines else "(no [DBUS-PATH] line)")
        check("A.cache_holds_old", cached_path() == OLD_PATH,
              "cache=%r" % (cached_path(),))
        print("== Phase A (initial resolve, real-world shape)")
        for r in recs:
            if "[DBUS-PATH]" in r.getMessage() or "[DBUS-PROP]" in r.getMessage():
                print("   " + r.getMessage()[:160])

        # ---- Phase B: THE RECONNECT --------------------------------------
        # Old object disappears; BlueZ re-exports the same address under a
        # new object path.  The cache stays WARM on purpose: the reader
        # must self-heal instead of reusing the stale path.
        kill(fake)
        time.sleep(0.3)
        fake = start_fake(NEW_PATH, "true", MAC, env)
        val, recs = read(capture)
        plines = [r for r in recs if "[DBUS-PATH]" in r.getMessage()]
        print("== Phase B (old object removed, device back at NEW path)")
        for r in recs:
            if "[DBUS-PATH]" in r.getMessage() or "[DBUS-PROP]" in r.getMessage():
                print("   " + r.getMessage()[:160])
        check("B.read_true", val is True, "val=%r" % (val,))
        check("B.resolved_new_path",
              bool(plines) and NEW_PATH in plines[-1].getMessage(),
              plines[-1].getMessage() if plines else "(no [DBUS-PATH] line)")
        check("B.stale_path_not_reused",
              not any(OLD_PATH in p.getMessage() and "resolved object path="
                      + OLD_PATH in p.getMessage() for p in plines),
              "old path must not be the final resolution")
        check("B.cache_updated", cached_path() == NEW_PATH,
              "cache=%r" % (cached_path(),))
        # The stale path must have been attempted and rejected first
        # (evidence the self-heal really went through the failure path).
        check("B.stale_path_attempted_then_rejected",
              any(OLD_PATH in r.getMessage() and "state=None" in r.getMessage()
                  for r in recs),
              "[DBUS-PROP] must show the old path failing before re-resolve")

        # ---- Phase C: steady state on the new path -----------------------
        n_gmo = len(capture.path_lines())
        val, recs = read(capture)
        print("== Phase C (steady state after reconnect)")
        for r in recs:
            if "[DBUS-PATH]" in r.getMessage() or "[DBUS-PROP]" in r.getMessage():
                print("   " + r.getMessage()[:160])
        check("C.read_true", val is True, "val=%r" % (val,))
        check("C.no_fresh_resolution",
              len(capture.path_lines()) == n_gmo,
              "steady state must reuse the NEW path without re-resolving")
        check("C.cache_stable", cached_path() == NEW_PATH,
              "cache=%r" % (cached_path(),))

        # ---- Phase D: device gone -----------------------------------------
        kill(fake)
        fake = None
        time.sleep(0.3)
        val, recs = read(capture)
        print("== Phase D (device object gone)")
        check("D.read_none_unobservable", val is None, "val=%r" % (val,))
        check("D.cache_dropped", cached_path() is None,
              "cache=%r (positive entry must be dropped)" % (cached_path(),))

        # Negative TTL on the absent-device resolution is 10s; wait it out
        # so Phase E exercises a FRESH resolution.
        time.sleep(10.5)
        fake = start_fake(AGAIN_PATH, "true", MAC, env)
        val, recs = read(capture)
        plines = [r for r in recs if "[DBUS-PATH]" in r.getMessage()]
        print("== Phase E (device returns at yet another path)")
        for r in recs:
            if "[DBUS-PATH]" in r.getMessage() or "[DBUS-PROP]" in r.getMessage():
                print("   " + r.getMessage()[:160])
        check("E.read_true", val is True, "val=%r" % (val,))
        check("E.resolved_again_path",
              bool(plines) and AGAIN_PATH in plines[-1].getMessage(),
              plines[-1].getMessage() if plines else "(no [DBUS-PATH] line)")
        check("E.cache_updated", cached_path() == AGAIN_PATH,
              "cache=%r" % (cached_path(),))

        # ---- Forbidden construction sanity -------------------------------
        val2 = dp.read_device_property_bool(
            "AA:BB:CC:DD:EE:FF", "ServicesResolved", logger=log, timeout=2.0)
        check("F.unknown_address_none", val2 is None, "val=%r" % (val2,))
    finally:
        kill(fake)
        try:
            daemon.kill()
        except Exception:
            pass

    print("\n===== RESULTS =====")
    for name, passed, detail in results:
        print(("PASS  " if passed else "FAIL  ") + name +
              ("  -- " + detail if detail and not passed else ""))
    print("SMOKE:", "PASS" if ok else "FAIL")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
