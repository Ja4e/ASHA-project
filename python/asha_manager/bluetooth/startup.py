"""Explicit, one-shot Bluetooth enable preflight, before application workers.

Only --enable-bluetooth calls this module. It never pairs/removes devices,
starts discovery, or keeps turning the radio back on after startup.
"""
import os
from pathlib import Path
import subprocess
import time
from ..config.settings import StartupSettings
from ..process import helper_text


class BluetoothStartupError(RuntimeError):
    pass


def adapter_ready(properties):
    """PowerState is optional on older BlueZ; unknown/unreadable is not ready."""
    return bool(properties.get("Powered", False)) and str(
        properties.get("PowerState", "on")) == "on"


def rfkill_state(root=None):
    """Bluetooth rows of the kernel rfkill class (STARTUP.RFKILL_SYSFS_DIR)."""
    if root is None:
        root = StartupSettings().rfkill_sysfs_dir
    rows = []
    for entry in sorted(Path(root).glob("rfkill*")):
        if (entry / "type").read_text().strip() != "bluetooth":
            continue
        rows.append({"name": (entry / "name").read_text().strip(),
                     "soft": (entry / "soft").read_text().strip() == "1",
                     "hard": (entry / "hard").read_text().strip() == "1"})
    return rows


def _privileged(command, settings=None):
    settings = settings or StartupSettings()
    # Explicit CLI consent. Only the STARTUP.SERVICE_START_CMD and
    # STARTUP.RFKILL_UNBLOCK_CMD argv (the user's own resolved configuration)
    # reach here, and only after an unprivileged attempt reported a permission
    # error. The sudo prefix itself is fixed; no shell, no root application.
    prefix = [] if os.geteuid() == 0 else ["sudo", "--"]
    try:
        subprocess.run(prefix + list(command), check=True, timeout=settings.command_timeout)
    except (OSError, subprocess.SubprocessError) as exc:
        raise BluetoothStartupError(f"Bluetooth setup command failed: {command}: {exc}") from exc


def _run_setup(command, settings=None):
    """Noninteractive, unprivileged probe/action with stable diagnostics."""
    settings = settings or StartupSettings()
    try:
        return subprocess.run(list(command), capture_output=True, text=True,
                              timeout=settings.command_timeout, env=settings.helper_env(os.environ),
                              check=False, **helper_text.current().popen_kwargs())
    except (OSError, subprocess.SubprocessError) as exc:
        raise BluetoothStartupError(f"Bluetooth setup command failed: {command}: {exc}") from exc


def _setup_if_authorized(command, report=print, settings=None):
    result = _run_setup(command, settings=settings)
    if result.returncode == 0:
        return
    detail = (result.stderr or "").strip()
    # STARTUP.PERMISSION_ERROR_MARKERS (casefolded by StartupSettings).
    markers = (settings or StartupSettings()).permission_error_markers
    permission_error = any(marker in detail.casefold() for marker in markers)
    if permission_error and os.geteuid() != 0:
        report("[BT-STARTUP] setup action requires authorization: " + " ".join(command))
        _privileged(command, settings=settings)
        return
    raise BluetoothStartupError(
        f"Bluetooth setup failed (no automatic elevation): {command}: "
        f"exit={result.returncode}: {detail}")


def ensure_bluetooth_service(report=print, settings=None):
    """STARTUP.SERVICE_STATUS_CMD interpreted with the STARTUP.SERVICE_*_STATES /
    SERVICE_STARTABLE_EXIT_CODES vocabulary (`systemctl is-active` by default); an
    empty status command skips the service check and start entirely."""
    settings = settings or StartupSettings()
    if not settings.service_status_cmd:
        report("[BT-STARTUP] service check disabled (STARTUP.SERVICE_STATUS_CMD is empty); "
               "no service start")
        return
    result = _run_setup(list(settings.service_status_cmd), settings=settings)
    state = (result.stdout or "").strip()
    if result.returncode == 0 and state in settings.service_active_states:
        report("[BT-STARTUP] Bluetooth service already active; no service start or sudo needed")
        return
    if state in settings.service_transition_states:
        report("[BT-STARTUP] Bluetooth service transitioning; waiting for adapter readiness")
        return
    if (state not in settings.service_startable_states
            or result.returncode not in settings.service_startable_exit_codes):
        raise BluetoothStartupError(
            "Cannot establish the Bluetooth service state; refusing blind elevated start: "
            + str(result.stderr or state or result.returncode))
    report("[BT-STARTUP] Bluetooth service is " + state + "; requesting start")
    _setup_if_authorized(list(settings.service_start_cmd), report, settings=settings)


def wait_until_ready(read_properties, set_powered, timeout=None,
                     poll_interval=None, report=print, clock=time.monotonic,
                     sleep=time.sleep, property_call_timeout=None):
    """At most one Set; a failed/Busy Set does not override observed state.

    read_properties/set_powered receive the remaining bounded call budget.
    An already off-enabling controller is observed, not powered repeatedly.
    """
    defaults = StartupSettings()
    timeout = defaults.startup_timeout if timeout is None else timeout
    poll_interval = defaults.startup_poll_interval if poll_interval is None else poll_interval
    property_call_timeout = (defaults.property_call_timeout
                             if property_call_timeout is None else property_call_timeout)
    deadline = clock() + timeout
    requested = False
    last_state = None
    last_error = None
    while clock() < deadline:
        budget = min(property_call_timeout, deadline - clock())
        try:
            props = read_properties(budget)
            state = (bool(props.get("Powered", False)),
                     str(props.get("PowerState", "unknown")))
            if state != last_state:
                report(f"[BT-STARTUP] Powered={state[0]} PowerState={state[1]}")
                last_state = state
            if adapter_ready(props):
                report("[BT-STARTUP] READY: adapter power confirmed; starting application")
                return
            # off-blocked: wait for our one-shot rfkill action to settle.
            # off-disabling: don't fight an explicit concurrent OFF action.
            if (not requested and not props.get("Powered", False)
                    and state[1] in ("off", "unknown")):
                requested = True
                report("[BT-STARTUP] requesting Powered=true once")
                remaining = deadline - clock()
                if remaining > 0:
                    # Read and Set share the resolved per-property call policy.
                    # Recompute remaining time after GetAll: that read may have
                    # consumed most of the total startup deadline.
                    set_powered(min(property_call_timeout, remaining))
        except Exception as exc:
            last_error = str(exc)
            report(f"[BT-STARTUP] waiting for authoritative state: {exc}")
        remaining = deadline - clock()
        if remaining > 0:
            sleep(min(poll_interval, remaining))
    raise BluetoothStartupError(
        f"Adapter not ready after {timeout:g}s; last state={last_state}; "
        f"last error={last_error}. Check rfkill and bluetooth.service logs. "
        "Discovery/Connect have NOT been started.")


def prepare_bluetooth_os(report=print, settings=None):
    """OS-only prerequisites; no BlueZ bus, adapter queries or power Set."""
    settings = settings or StartupSettings()
    try:
        rows = rfkill_state(settings.rfkill_sysfs_dir)
    except OSError as exc:
        raise BluetoothStartupError(f"Cannot inspect rfkill: {exc}") from exc
    for row in rows:
        report(f"[BT-STARTUP] rfkill {row}")
    if any(row["hard"] for row in rows):
        raise BluetoothStartupError("Bluetooth is hardware-blocked; clear the hardware switch first")
    ensure_bluetooth_service(report, settings=settings)
    if any(row["soft"] for row in rows):
        _setup_if_authorized(list(settings.rfkill_unblock_cmd), report, settings=settings)


def enable_bluetooth(config, report=print):
    """User-requested enable, with a private temporary D-Bus connection."""
    try:
        import dbus
    except ImportError as exc:
        raise BluetoothStartupError("--enable-bluetooth requires python-dbus") from exc
    settings = StartupSettings.from_config(config)
    path, service = settings.adapter_path, settings.service_name
    timeout, poll = settings.startup_timeout, settings.startup_poll_interval
    report(f"[BT-STARTUP] explicit enable requested for {path}")
    prepare_bluetooth_os(report, settings=settings)
    bus = None
    try:
        # Synchronous calls only, so this private connection must not be attached
        # to any main loop.  Without an explicit "no main loop" it joins the
        # process-wide default loop when one exists (the backend's, owned by
        # another thread): the connection is then freed on this thread while that
        # loop's thread can still dispatch it, a use-after-free in libdbus (found
        # with valgrind) that corrupts the heap or exits the process.
        bus_options = {"private": True}
        null_loop = getattr(getattr(dbus, "mainloop", None), "NULL_MAIN_LOOP", None)
        if null_loop is not None:
            bus_options["mainloop"] = null_loop
        bus = dbus.SystemBus(**bus_options)
        # Bus connections default to exit-on-disconnect: once this private
        # connection is closed below, a GLib main loop that dispatches its
        # Disconnected message (the backend's loop, in the same process) would
        # make libdbus _exit(1) the whole application.  Same guard the backend
        # applies to its own connection.
        try:
            bus.set_exit_on_disconnect(False)
        except AttributeError:      # very old python-dbus
            pass
        def properties():
            obj = bus.get_object(service, path, introspect=False)
            return dbus.Interface(obj, settings.properties_iface)
        wait_until_ready(
            lambda budget: properties().GetAll(settings.adapter_iface, timeout=budget),
            lambda budget: properties().Set(settings.adapter_iface, "Powered",
                                            dbus.Boolean(True, variant_level=1), timeout=budget),
            timeout=timeout, poll_interval=poll, report=report,
            property_call_timeout=settings.property_call_timeout)
    except BluetoothStartupError:
        raise
    except Exception as exc:
        raise BluetoothStartupError(f"Bluetooth preflight failed: {exc}") from exc
    finally:
        if bus is not None:
            bus.close()

