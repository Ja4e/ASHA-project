# One-shot sandbox E2E: private dbus daemon + fake org.bluez + our reader.
import os, subprocess, sys, time

SMOKE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SMOKE)))  # project root
ADDR = "unix:path=/tmp/dbus-smoke/bus"
os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = ADDR  # inherited by reader subprocesses
env = dict(os.environ, FAKE_BUS_ADDRESS=ADDR)

def sh(cmd, **kw):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True, **kw)

def start_fake(path, value, address=None):
    argv = [sys.executable, f"{SMOKE}/fake_bluez.py", path, value]
    if address:
        argv.append(address)
    p = subprocess.Popen(
        argv, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    line = p.stdout.readline().strip()  # READY or traceback first line
    return p, line

def cleanup(*procs):
    for p in procs:
        try: p.kill()
        except Exception: pass

# --- private bus config (created when missing, so a fresh checkout works) ---
SMOKE_CONF = "/tmp/dbus-smoke/system.conf"
os.makedirs("/tmp/dbus-smoke", exist_ok=True)
if not os.path.exists(SMOKE_CONF):
    with open(SMOKE_CONF, "w") as _conf:
        _conf.write('<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">\n<busconfig>\n  <type>session</type>\n  <listen>unix:path=/tmp/dbus-smoke/bus</listen>\n  <auth>EXTERNAL</auth>\n  <policy context="default">\n    <allow send_destination="*" eavesdrop="true"/>\n    <allow eavesdrop="true"/>\n    <allow own="*"/>\n  </policy>\n</busconfig>\n')

# --- ensure a clean daemon ---
sh("kill $(cat /tmp/dbus-smoke/pid) 2>/dev/null; rm -f /tmp/dbus-smoke/bus /tmp/dbus-smoke/pid")
daemon = subprocess.Popen(
    ["dbus-daemon", "--config-file=/tmp/dbus-smoke/system.conf", "--nofork"],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
time.sleep(1.0)

sys.path.insert(0, ROOT)
from asha_manager.bluetooth.dbus_property import read_device_property_bool, reset_cli_cache
import logging
logging.basicConfig(level=logging.DEBUG, stream=sys.stdout, format="  %(message)s")
log = logging.getLogger("smoke")
log.setLevel(logging.DEBUG)

results = {}

# --- case 1: device at standard hci0 path, ServicesResolved=true ---
fake1, line1 = start_fake("/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10", "true")
print("fake1:", line1)
reset_cli_cache()
t0 = time.monotonic()
results["case1_true"] = read_device_property_bool("0A:0B:0C:0D:0E:10", "ServicesResolved", logger=log, timeout=3.0)
results["case1_dur"] = time.monotonic() - t0

# --- case 2: same fake, value false -> must read False (authoritative) ---
fake1.kill()
fake2, line2 = start_fake("/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10", "false")
print("fake2:", line2)
results["case2_false"] = read_device_property_bool("0A:0B:0C:0D:0E:10", "ServicesResolved", logger=log, timeout=3.0)
fake2.kill()

# --- case 3: device ONLY at a nonstandard path (hci9) -> path self-heal ---
fake3, line3 = start_fake("/org/bluez/hci9/dev_0A_0B_0C_0D_0E_10", "true")
print("fake3:", line3)
reset_cli_cache()
results["case3_selfheal"] = read_device_property_bool("0A:0B:0C:0D:0E:10", "ServicesResolved", logger=log, timeout=3.0)
fake3.kill()

# --- case 4: THE real-hardware failure shape: the device address
#     0A:0B:0C:0D:0E:10 is exported at dev_0A_0B_0C_0D_0E_98 (path
#     suffix != address).  The resolver must find it via
#     GetManagedObjects/Device1.Address, not dev_0A_0B_0C_0D_0E_10.
real_addr = "0A:0B:0C:0D:0E:10"
real_path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"
fake5, line5 = start_fake(real_path, "true", real_addr)
print("fake5:", line5)
reset_cli_cache()
t0 = time.monotonic()
results["case4_suffix_differs_from_address"] = read_device_property_bool(
    real_addr, "ServicesResolved", logger=log, timeout=3.0)
results["case4_dur"] = time.monotonic() - t0

# --- case 5: negative -- the tree exists but the target address does
#     not -> None (never a guessed path, never the unrelated device)
results["case5_unknown_address"] = read_device_property_bool(
    "AA:BB:CC:DD:EE:FF", "ServicesResolved", logger=log, timeout=3.0)
fake5.kill()

# --- raw busctl output shapes against the REAL busctl client ---
fake4, _ = start_fake("/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10", "true")
time.sleep(0.5)
gp = sh("busctl --system get-property org.bluez /org/bluez/hci0/dev_0A_0B_0C_0D_0E_10 org.bluez.Device1 ServicesResolved", env=env)
results["raw_get_property"] = (gp.returncode, gp.stdout.strip(), gp.stderr.strip()[:120])
cl = sh("busctl --system call org.bluez /org/bluez/hci0/dev_0A_0B_0C_0D_0E_10 org.freedesktop.DBus.Properties Get ss org.bluez.Device1 ServicesResolved", env=env)
results["raw_call_get"] = (cl.returncode, cl.stdout.strip(), cl.stderr.strip()[:120])
# ...and the raw GetManagedObjects rendering our parser must digest:
gm = sh("busctl --system call org.bluez / org.freedesktop.DBus.ObjectManager GetManagedObjects", env=env)
results["raw_get_managed_objects"] = (gm.returncode, gm.stdout.strip()[:200], gm.stderr.strip()[:120])
fake4.kill()

cleanup(daemon, fake1, fake2, fake3, fake4, fake5)

print("\n===== RESULTS =====")
for k, v in results.items():
    print(f"{k}: {v}")

ok = (results["case1_true"] is True and results["case2_false"] is False
      and results["case3_selfheal"] is True
      and results["case4_suffix_differs_from_address"] is True
      and results["case5_unknown_address"] is None)
print("SMOKE:", "PASS" if ok else "FAIL")
