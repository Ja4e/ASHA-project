from ...config.defaults import DEFAULTS
from ...process import helper_text
import functools
import re
import subprocess
import threading
import time
from collections import deque

from ...bluetooth.bluez_state import parse_services_resolved, output_lists_service_uuid
from ...bluetooth.dbus_property import read_device_property_bool
from ...config.settings import BluetoothctlPoolSettings, BluetoothctlConnectProfile, BluetoothctlPoolPolicy, PersistentProcessTemplate, BluetoothctlCommandProfile, BluetoothctlHousekeepingSettings, BluetoothctlTransactionTiming, BluetoothctlWriteProtocolSettings, DBusLifecycleSettings, DBusPairStateSettings, ThreadSettings
from ...process import PersistentProcess


class BluetoothctlPool:
    def __init__(self, settings: BluetoothctlPoolSettings, config, logger):
        self._transaction_timing = BluetoothctlTransactionTiming.capture(settings)
        self._housekeeping = BluetoothctlHousekeepingSettings.capture(settings)
        self._command_profile = BluetoothctlCommandProfile.capture(settings)
        self._pool_policy = BluetoothctlPoolPolicy.capture(settings)
        self._write_protocol = BluetoothctlWriteProtocolSettings.capture(settings)
        self._child_template = PersistentProcessTemplate.from_config(config)
        self._lifecycle_settings = DBusLifecycleSettings.from_config(config)
        self._thread_settings = ThreadSettings.from_config(config)
        # BT.PAIR_BEFORE_CONNECT gate: the unknown-pairing-state policy is the
        # existing DBUS.PAIR_UNKNOWN_STATE_POLICY (fail_closed default); the
        # pool never grows a second policy key for the same concept.
        self._pair_state_policy = DBusPairStateSettings.from_config(config)
        # argv and connect markers validated with their owners'
        # rules; after this line the carrier is not read again.
        self._connect_profile = BluetoothctlConnectProfile.capture(settings)
        self._bt_cmd = self._connect_profile.bluetoothctl_cmd
        self.config = config
        self.logger = logger
        self._max = self._pool_policy.max_workers
        self._lock = threading.Lock()
        self._pool: deque[PersistentProcess] = deque()
        self._stop_event = threading.Event()
        self._gatt_timeout = self._transaction_timing.gatt_timeout
        self._connect_marker = self._connect_profile.connect_marker
        self._already_connected_marker = self._connect_profile.already_connected_marker
        self._gatt_select_timeout = self._transaction_timing.gatt_select_timeout
        self._gatt_write_timeout = self._transaction_timing.gatt_write_timeout
        self._echo_timeout = self._transaction_timing.echo_timeout
        self._marker_prefix = self._write_protocol.marker_prefix
        self._gatt_method = self._write_protocol.gatt_method
        self._seq = 0
        self._write_delay = self._transaction_timing.write_delay
        self._write_success_marker = self._write_protocol.write_success_marker
        # ServicesResolved wait tuning (BTP.SERVICES_RESOLVED_TIMEOUT /
        # BTP.SERVICES_RESOLVED_UUID_HINT).  Empty timeout -> fall back
        # to the GATT_TIMEOUT cap (unchanged legacy behavior); an empty
        # UUID hint disables the uuid-present proxy (an invalid one is
        # rejected by the captured profile).
        self._srv_timeout = self._transaction_timing.services_resolved_timeout
        from ...bluetooth.bluez_state import normalize_service_uuid
        self._srv_uuid_hint = normalize_service_uuid(self._write_protocol.services_resolved_uuid_hint)
        # Authoritative D-Bus Device1 property observer used by the
        # ServicesResolved wait BEFORE each `info` poll.  Injectable for
        # tests; set to None to disable the CLI observer entirely.
        self.dbus_property_reader = read_device_property_bool
        # bluetoothctl contacts BlueZ at process launch, even without commands, and each child's
        # constructor waits out a startup drain.  The pool is therefore NOT filled here: construction
        # happens before the single-instance lock, so a rejected second launch used to spawn and drain
        # every child for nothing.  BluetoothManager.start() calls start() (which fills the pool
        # concurrently) and _pop() creates a child on demand, exactly as the agent-enabled path
        # always did.
        self._consecutive_failures = 0
        self._circuit_open = False
        self._circuit_open_since = None
        self._circuit_cooldown = self._pool_policy.circuit_cooldown
        self._circuit_threshold = self._pool_policy.circuit_threshold
        self._closing = False
        for name in self._housekeeping.CONFIG_KEYS:
            setattr(self, '_' + name, getattr(self._housekeeping, name))
        self._srv_poll_interval = self._housekeeping.services_resolved_poll_interval
        # -------------------------------------------------------------
        # bluetoothctl command verbs, one-shot script template, and
        # input-validation regex strings (BTP.*_CMD, GATT.SCRIPT_TEMPLATE, REGEX.*).
        # Capture validated every field before resources; bind immutable values
        # and compiled expressions to the established consumer attributes.
        # -------------------------------------------------------------
        profile = self._command_profile
        for name in profile.CONFIG_KEYS:
            if not name.startswith('re_'):
                setattr(self, '_' + name, getattr(profile, name))
        self._re_mac = profile.regexes['re_mac_pattern']
        self._re_gatt_uuid_short = profile.regexes['re_gatt_uuid_short_pattern']
        self._re_gatt_uuid_long = profile.regexes['re_gatt_uuid_long_pattern']
        self._re_gatt_value = profile.regexes['re_gatt_value_pattern']

    # Class-level defaults double as safe fallbacks when a test builds a
    # pool via __new__ (bypassing __init__) and pokes the old class-attr
    # seam (e.g. pool._HK_SETTLE = 0.0); the live values come from the
    # BTP config section via __init__.
    _KILL_WAIT_TIMEOUT = DEFAULTS['BTP']['KILL_WAIT_TIMEOUT']
    _PAIRED_MARKER = DEFAULTS['BTP']['PAIRED_MARKER']
    _BONDED_MARKER = DEFAULTS['BTP']['BONDED_MARKER']
    _TRUSTED_MARKER = DEFAULTS['BTP']['TRUSTED_MARKER']
    _DISCOVERABLE_OFF_MARKER = DEFAULTS['BTP']['DISCOVERABLE_OFF_MARKER']
    _PAIRABLE_OFF_MARKER = DEFAULTS['BTP']['PAIRABLE_OFF_MARKER']
    _SERVICES_RESOLVED_POLL_INTERVAL = DEFAULTS['BTP']['SERVICES_RESOLVED_POLL_INTERVAL']

    # bluetoothctl command verbs (BTP.*_CMD via BluetoothctlPoolSettings;
    # these class attributes are the registry defaults behind the same
    # getattr seam).
    _CONNECT_CMD = DEFAULTS['BTP']['CONNECT_CMD']
    _INFO_CMD = DEFAULTS['BTP']['INFO_CMD']
    _SHOW_CMD = DEFAULTS['BTP']['SHOW_CMD']
    _PAIR_CMD = DEFAULTS['BTP']['PAIR_CMD']
    _TRUST_CMD = DEFAULTS['BTP']['TRUST_CMD']
    _DISCOVERABLE_OFF_CMD = DEFAULTS['BTP']['DISCOVERABLE_OFF_CMD']
    _PAIRABLE_OFF_CMD = DEFAULTS['BTP']['PAIRABLE_OFF_CMD']
    _GATT_SELECT_ATTR_CMD = DEFAULTS['BTP']['GATT_SELECT_ATTR_CMD']
    _GATT_WRITE_CMD = DEFAULTS['BTP']['GATT_WRITE_CMD']
    _ECHO_CMD = DEFAULTS['BTP']['ECHO_CMD']

    # Validation-regex sources (REGEX.MAC_PATTERN /
    # GATT_UUID_SHORT_PATTERN / GATT_UUID_LONG_PATTERN /
    # GATT_VALUE_PATTERN).  The live compiled forms are instance
    # attributes (self._re_mac etc.) wired in __init__; the class-level
    # compiled fallbacks below keep __new__-constructed test objects
    # working through the getattr seam.
    _RE_MAC_SOURCE = DEFAULTS['REGEX']['MAC_PATTERN']
    _RE_GATT_UUID_SHORT_SOURCE = DEFAULTS['REGEX']['GATT_UUID_SHORT_PATTERN']
    _RE_GATT_UUID_LONG_SOURCE = DEFAULTS['REGEX']['GATT_UUID_LONG_PATTERN']
    _RE_GATT_VALUE_SOURCE = DEFAULTS['REGEX']['GATT_VALUE_PATTERN']

    _RE_GATT_UUID_SHORT = re.compile(_RE_GATT_UUID_SHORT_SOURCE)
    _RE_GATT_UUID_LONG = re.compile(_RE_GATT_UUID_LONG_SOURCE)
    _RE_GATT_VALUE = re.compile(_RE_GATT_VALUE_SOURCE)
    _RE_MAC = re.compile(_RE_MAC_SOURCE)

    def _mac_re(self):
        return getattr(self, "_re_mac", None) or self._RE_MAC

    def _uuid_short_re(self):
        return getattr(self, "_re_gatt_uuid_short", None) or self._RE_GATT_UUID_SHORT

    def _uuid_long_re(self):
        return getattr(self, "_re_gatt_uuid_long", None) or self._RE_GATT_UUID_LONG

    def _gatt_value_re(self):
        return getattr(self, "_re_gatt_value", None) or self._RE_GATT_VALUE

    @staticmethod
    def _single_line_arg(value):
        return isinstance(value, str) and not any(c in value for c in ('\0', '\r', '\n'))

    def _validate_gatt_args(self, mac: str, uuid: str, value: str) -> bool:
        # A configurable regex cannot authorize injecting another CLI line.
        if not all(self._single_line_arg(arg) for arg in (mac, uuid, value)):
            self.logger.error("Rejected GATT operation: arguments must be single-line strings")
            return False
        if not self._single_line_arg(mac) or not self._mac_re().match(mac):
            self.logger.error("Rejected GATT operation: invalid MAC %r", mac)
            return False
        if not isinstance(uuid, str):
            self.logger.error("Rejected GATT write: uuid is not a string (%r)", uuid)
            return False
        if not (self._uuid_short_re().match(uuid) or self._uuid_long_re().match(uuid)):
            self.logger.error(
                "Rejected GATT write: uuid %r is not a valid 16-bit (XXXX) or "
                "128-bit (XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX) UUID",
                uuid,
            )
            return False
        if not isinstance(value, str) or not self._gatt_value_re().match(value):
            self.logger.error("Rejected GATT write: value %r is not hex", value)
            return False
        return True

    def execute(self, mac: str, uuid: str, value: str, timeout: float | None = None) -> bool:
        if timeout is not None:
            BluetoothctlTransactionTiming.validate_value('gatt_timeout', timeout)
        with self._lock:
            if self._circuit_open:
                if (
                    self._circuit_open_since is not None
                    and time.monotonic() - self._circuit_open_since < self._circuit_cooldown
                ):
                    self.logger.warning("Bluetoothctl pool circuit breaker is open; skipping GATT execute")
                    return False
                self.logger.info("Circuit breaker cooldown elapsed; allowing a trial GATT attempt")
                self._circuit_open = False
        if not self._validate_gatt_args(mac, uuid, value):
            return False
        if self._gatt_method == "returncode":
            result = self._execute_returncode(mac, uuid, value, timeout)
        else:
            result = self._execute_echo(mac, uuid, value, timeout)
        with self._lock:
            if not result:
                self._consecutive_failures += 1
                if self._consecutive_failures >= self._circuit_threshold:
                    self._circuit_open = True
                    self._circuit_open_since = time.monotonic()
                    self.logger.error("GATT circuit breaker opened after %d consecutive failures", self._circuit_threshold)
            else:
                self._consecutive_failures = 0
        return result

    def _execute_echo(self, mac: str, uuid: str, value: str, timeout: float | None = None) -> bool:
        to = timeout if timeout is not None else self._gatt_timeout
        with self._lock:
            proc = self._pool.popleft() if self._pool else self._new_process()
            self._seq += 1
            marker = f"{self._marker_prefix}{self._seq}"
        healthy = False
        try:
            out = proc.send(
                f"{getattr(self, '_connect_cmd', self._CONNECT_CMD)} {mac}", wait_for=self._connect_marker, timeout=to)
            # Same rule as the connector (_classify_connect_outcome): an empty
            # marker never matches, so it cannot accept arbitrary output
            # (previously '' in out made the step always pass).
            if not ((self._connect_marker and self._connect_marker in out)
                    or (self._already_connected_marker and self._already_connected_marker in out)):
                return False
            proc.send(f"{getattr(self, '_gatt_select_attr_cmd', self._GATT_SELECT_ATTR_CMD)} {uuid}", timeout=self._gatt_select_timeout)
            write_out = proc.send(
                f"{getattr(self, '_gatt_write_cmd', self._GATT_WRITE_CMD)} {value}", wait_for=self._write_success_marker, timeout=self._gatt_write_timeout
            )
            if self._write_success_marker not in write_out:
                return False
            if self._write_delay > 0:
                time.sleep(self._write_delay)
            out = proc.send(f"{getattr(self, '_echo_cmd', self._ECHO_CMD)} {marker}", wait_for=marker, timeout=self._echo_timeout)
            ok = marker in out
            if ok:
                healthy = True
            return ok
        except Exception:
            self.logger.error("GATT echo execution failed", exc_info=True)
            return False
        finally:
            with self._lock:
                if healthy and not self._closing and len(self._pool) < self._max:
                    self._pool.append(proc)
                else:
                    proc.close()

    def _execute_returncode(self, mac: str, uuid: str, value: str, timeout: float | None = None) -> bool:
        to = timeout if timeout is not None else self._gatt_timeout
        proc = None
        try:
            commands = self._command_profile.render_script(mac, uuid, value)
            proc = subprocess.Popen(
                list(self._bt_cmd), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                **helper_text.current().popen_kwargs()
            )
            _stdout, _stderr = proc.communicate(commands, timeout=to)
            return proc.returncode == 0
        except subprocess.TimeoutExpired:
            if proc:
                proc.kill()
                proc.communicate()
            return False
        except Exception:
            self.logger.error("GATT returncode execution failed", exc_info=True)
            return False
        finally:
            if proc and proc.poll() is None:
                try:
                    proc.kill()
                    proc.wait(timeout=getattr(self, "_kill_wait_timeout", self._KILL_WAIT_TIMEOUT))
                except Exception:
                    pass

    # Children created at once; each constructor blocks on its startup drain, so they overlap.
    _SPAWN_PARALLELISM = 8

    def _spawn_wave(self, wave):
        """Run ``wave`` child constructors concurrently; returns (children created, errors raised)."""
        results, errors = [None] * wave, []

        def make(index):
            try:
                results[index] = self._new_process()
            except BaseException as exc:        # reported to the caller, which cleans up and re-raises
                errors.append(exc)

        helpers = []
        for index in range(1, wave):
            name = f'btctl-spawn-{index}'
            target = functools.partial(make, index)
            helpers.append(threading.Thread(target=target, daemon=self._thread_settings.use_daemon_threads, name=name))
        for helper in helpers:
            helper.start()
        make(0)
        for helper in helpers:
            helper.join()
        return [child for child in results if child is not None], errors

    def _spawn_children(self, count):
        """Create ``count`` children, running their constructors (and startup drains) concurrently.

        On any failure the children already created are closed and the first error is raised.
        """
        created = []
        try:
            for start in range(0, count, self._SPAWN_PARALLELISM):
                children, errors = self._spawn_wave(min(self._SPAWN_PARALLELISM, count - start))
                created.extend(children)
                if errors:
                    raise errors[0]
        except BaseException:
            for child in created:
                try:
                    child.close()
                except Exception as exc:
                    self.logger.debug("bluetoothctl pool: closing a partially spawned child failed: %s", exc)
            raise
        return created

    def start(self):
        """Fill the process pool (at startup, and after a partial restart drained it)."""
        with self._lock:
            if self._closing:
                # close_all(permanent=True) already ran (a shutdown that won the race against startup).
                # Children created now would sit in a closed pool and never be closed.
                self.logger.debug("bluetoothctl pool: start() ignored, the pool is closing")
                return
            missing = self._max - len(self._pool)
            if missing > 0:
                self._pool.extend(self._spawn_children(missing))
            self._consecutive_failures = 0
            self._circuit_open = False
            self._circuit_open_since = None

    def close_all(self, permanent: bool = True):
        with self._lock:
            self._closing = True
            self._stop_event.set()
            for p in self._pool:
                p.close()
            self._pool.clear()
            if not permanent:
                self._closing = False
                self._stop_event.clear()
                self._consecutive_failures = 0
                self._circuit_open = False
                self._circuit_open_since = None

    # Output quiescence (seconds of silence from bluetoothctl) that ends
    # a housekeeping read early.  Housekeeping commands answer in a few
    # milliseconds when the state transition (or skip) resolves; waiting
    # for this much silence is what lets an already-satisfied operation
    # complete in well under a second instead of burning the full
    # GATT_TIMEOUT cap the way a marker-less PersistentProcess.send()
    # used to (that was the source of the observed ~19 s per phase).
    # Configurable via BTP.HK_SETTLE -> settings.hk_settle (self._hk_settle,
    # set in __init__); the class attribute remains only as the documented
    # default for minimal wiring.
    _HK_SETTLE = DEFAULTS['BTP']['HK_SETTLE']

    def _hk(self, proc, cmd: str, op: str):
        """Run one housekeeping command on a pooled process, with the
        exact per-command trace the real-hardware investigation needed:
        operation name, exact command, monotonic start/end, duration,
        response size, the timeout cap, whether a subprocess was spawned
        (never here -- the persistent pool process is reused), and
        whether the command completed normally (any response at all).

        Returns (output, completed).  `completed=False` means the process
        gave no response within the cap -- i.e. genuinely unresponsive,
        NOT a silently-swallowed timeout; callers treat that as failure
        and retire the process, exactly as before.
        """
        t0 = time.monotonic()
        out = proc.send_quiet(
            cmd, settle=getattr(self, "_hk_settle", self._HK_SETTLE), cap=self._gatt_timeout)
        end = time.monotonic()
        completed = bool(out)
        self.logger.debug(
            "[BTCTL-TIMING] op=%s cmd=%r start=%.6f end=%.6f dur=%.3fs bytes=%d "
            "timeout_cap=%.3f spawned_subprocess=False completed=%s",
            op, cmd, t0, end, end - t0, len(out),
            float(self._gatt_timeout), completed,
        )
        return out, completed

    def _new_process(self):
        # Child creation uses a stable source snapshot, not operational config reads.
        return PersistentProcess(list(self._bt_cmd), None, self.logger,
            stop_event=self._stop_event, settings=self._child_template.sample())

    def _pop(self):
        with self._lock:
            return self._pool.popleft() if self._pool else self._new_process()

    def _release(self, proc, healthy: bool):
        with self._lock:
            if healthy and not self._closing and len(self._pool) < self._max:
                self._pool.append(proc)
            else:
                proc.close()

    def ensure_paired(self, mac: str) -> bool:
        """BT.PAIR_BEFORE_CONNECT gate for the bluetoothctl backend.

        Gate-grade contract (unlike the post-connect trust_and_pair, which
        never fails its caller): read the authoritative Paired/Bonded state
        from `info`, skip Pair entirely for an already paired/bonded device,
        and after an issued Pair re-read the state so only a CONFIRMED
        paired/bonded device returns True.  An unreadable `info` is an
        UNKNOWN state, never "unpaired": under
        DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_closed (the default) no Pair and
        no connect happens; fail_open is the explicit opt-in to pairing as if
        unpaired.  Every command is bounded by the existing housekeeping
        timeouts; the pool process health is maintained exactly as for the
        other housekeeping operations.
        """
        if not self._single_line_arg(mac) or not self._mac_re().match(mac):
            self.logger.error("Rejected pair gate: invalid MAC %r", mac)
            return False
        fail_open = (self._pair_state_policy.pair_unknown_state_policy
                     == self._pair_state_policy.FAIL_OPEN)
        proc = self._pop()
        healthy = False
        try:
            info_out, info_ok = self._hk(
                proc, f"{getattr(self, '_info_cmd', self._INFO_CMD)} {mac}",
                "pair_gate_query_device_state")
            healthy = info_ok
            paired = getattr(self, "_paired_marker", self._PAIRED_MARKER) in info_out
            bonded = getattr(self, "_bonded_marker", self._BONDED_MARKER) in info_out
            if info_ok and (paired or bonded):
                self.logger.debug(
                    "[PAIR-GATE] %s already paired/bonded; Pair skipped", mac)
                return True
            if not info_ok:
                # Unknown pairing state.  fail_closed (default): no Pair, the
                # caller must not connect.  fail_open: the explicit opt-in.
                if not fail_open:
                    self.logger.warning(
                        "[PAIR-GATE] %s: device state unreadable; pairing state "
                        "unknown, no Pair issued (fail_closed)", mac)
                    return False
                self.logger.warning(
                    "[PAIR-GATE] %s: device state unreadable; pairing as if "
                    "unpaired (DBUS.PAIR_UNKNOWN_STATE_POLICY=fail_open)", mac)
            _, ok = self._hk(
                proc, f"{getattr(self, '_pair_cmd', self._PAIR_CMD)} {mac}", "pair_gate_pair")
            healthy = healthy and ok
            if not ok:
                self.logger.warning(
                    "[PAIR-GATE] pair %s produced no response; Connect not "
                    "issued", mac)
                return False
            # Definitive outcome: re-read the state instead of trusting the
            # pair command's free-form output.
            verify_out, verify_ok = self._hk(
                proc, f"{getattr(self, '_info_cmd', self._INFO_CMD)} {mac}",
                "pair_gate_verify_device_state")
            healthy = verify_ok
            paired = getattr(self, "_paired_marker", self._PAIRED_MARKER) in verify_out
            bonded = getattr(self, "_bonded_marker", self._BONDED_MARKER) in verify_out
            if not verify_ok or not (paired or bonded):
                self.logger.warning(
                    "[PAIR-GATE] %s: Pair did not produce a confirmed "
                    "paired/bonded state; Connect not issued", mac)
                return False
            self.logger.info(
                "[PAIR-GATE] %s paired and verified; proceeding to connect", mac)
            return True
        except Exception as e:
            self.logger.warning("[PAIR-GATE] %s failed: %s", mac, e)
            return False
        finally:
            self._release(proc, healthy)

    def trust_and_pair(self, mac: str) -> None:
        if not self._single_line_arg(mac) or not self._mac_re().match(mac):
            self.logger.error("Rejected trust/pair: invalid MAC %r", mac)
            return
        proc = self._pop()
        healthy = False
        try:
            # Inspect current BlueZ Device1 state BEFORE issuing anything:
            # `pair` on an already-paired device removes and recreates the
            # bonding, so it must be skipped when Paired/Bonded already
            # hold.  This mirrors the successful manual bluetoothctl flow.
            info_out, info_ok = self._hk(
                proc, f"{getattr(self, '_info_cmd', self._INFO_CMD)} {mac}",
                "query_device_state")
            healthy = info_ok
            paired = getattr(self, "_paired_marker", self._PAIRED_MARKER) in info_out
            bonded = getattr(self, "_bonded_marker", self._BONDED_MARKER) in info_out
            trusted = getattr(self, "_trusted_marker", self._TRUSTED_MARKER) in info_out
            self.logger.debug(
                "[PRE-CONNECT] device %s paired=%s bonded=%s trusted=%s",
                mac, paired, bonded, trusted,
            )
            if paired or bonded:
                # bluetoothctl pair on a bonded device first REMOVES the
                # existing pairing; re-pairing an already-bonded hearing
                # aid on every reconnect is incorrect.
                self.logger.debug(
                    "[PRE-CONNECT] pair skipped: already paired/bonded")
            else:
                _, ok = self._hk(
                    proc, f"{getattr(self, '_pair_cmd', self._PAIR_CMD)} {mac}", "pair")
                healthy = healthy and ok
                if not ok:
                    self.logger.warning(
                        "[PRE-CONNECT] pair %s produced no response", mac)
            if trusted:
                self.logger.debug(
                    "[PRE-CONNECT] trust skipped: already trusted")
            else:
                _, ok = self._hk(
                    proc, f"{getattr(self, '_trust_cmd', self._TRUST_CMD)} {mac}", "trust")
                healthy = healthy and ok
                if not ok:
                    self.logger.warning(
                        "[PRE-CONNECT] trust %s produced no response", mac)
            if not healthy:
                self.logger.warning(
                    "Trust/pair failed for %s: process unresponsive", mac)
        except Exception as e:
            self.logger.warning("Trust/pair failed for %s: %s", mac, e)
        finally:
            self._release(proc, healthy)

    def disable_discoverable_pairable(self):
        proc = self._pop()
        healthy = False
        try:
            # Inspect the controller state first: when it is already
            # non-discoverable/non-pairable there is nothing to toggle
            # and no reason to touch it -- the phase completes with a
            # single cheap query instead of two state-change commands.
            show_out, show_ok = self._hk(proc, getattr(self, "_show_cmd", self._SHOW_CMD), "query_controller_state")
            healthy = show_ok
            disc_off = getattr(self, "_discoverable_off_marker", self._DISCOVERABLE_OFF_MARKER) in show_out
            pair_off = getattr(self, "_pairable_off_marker", self._PAIRABLE_OFF_MARKER) in show_out
            self.logger.debug(
                "[PRE-CONNECT] controller discoverable_off=%s pairable_off=%s",
                disc_off, pair_off,
            )
            if disc_off:
                self.logger.debug(
                    "[PRE-CONNECT] discoverable off skipped: already off")
            else:
                _, ok = self._hk(
                    proc, getattr(self, "_discoverable_off_cmd", self._DISCOVERABLE_OFF_CMD),
                    "discoverable_off")
                healthy = healthy and ok
                if not ok:
                    self.logger.warning(
                        "[PRE-CONNECT] discoverable off produced no response")
            if pair_off:
                self.logger.debug(
                    "[PRE-CONNECT] pairable off skipped: already off")
            else:
                _, ok = self._hk(
                    proc, getattr(self, "_pairable_off_cmd", self._PAIRABLE_OFF_CMD),
                    "pairable_off")
                healthy = healthy and ok
                if not ok:
                    self.logger.warning(
                        "[PRE-CONNECT] pairable off produced no response")
            if not healthy:
                self.logger.warning(
                    "Disabling discoverable/pairable failed: process unresponsive")
        except Exception as e:
            self.logger.warning("Disabling discoverable/pairable failed: %s", e)
        finally:
            self._release(proc, healthy)

    def wait_services_resolved(self, mac: str, timeout: float | None = None) -> bool:
        """Poll `info mac` until BlueZ reports ServicesResolved: yes.

        Runs before ASHA startup on the primary path: ASHA audio cannot
        flow until GATT service discovery has finished, and the earlier
        `Connected: yes` verify does not guarantee that.  Bounded by
        `timeout` (default: the GATT timeout cap, unchanged); on expiry
        logs a warning and returns False -- a bounded wait that never
        silently converts into success, and never blocks ASHA forever.

        Returns True only when ServicesResolved: yes was actually
        observed.

        Observation details (added after the 7.6 s real-hardware wait
        that never saw a state BlueZ had demonstrably reached):

        * Parsing is delegated to bluetooth.bluez_state.
          parse_services_resolved(), which recognizes BOTH the
          `info <mac>` property dump AND the asynchronous
          `[CHG] Device <mac> ServicesResolved: yes` notification an
          interactive session prints between commands.  It also
          distinguishes "property absent" from "property present but
          no", so the DEBUG trace shows WHY a poll did not match.
        * Asynchronous output drained before each poll (previously
          discarded unconditionally) is captured and parsed too: the
          `[CHG] ... ServicesResolved: yes` line frequently arrives in
          exactly that window, and discarding it was a plausible root
          cause of the 7.6 s blind wait.
        * EVERY poll logs a [SERVICES-POLL] DEBUG line: the exact command,
          the full raw stdout (repr, untruncated -- the property lines
          are never cut), a note that stderr is merged into stdout by
          PersistentProcess, the parsed value, the source shape, and
          the parser's reason when it did not match.
        * BEFORE each `info` poll, the authoritative D-Bus property
          ``org.bluez.Device1.ServicesResolved`` is read via the
          system-bus CLI (busctl/dbus-send/gdbus -- [DBUS-PROP] DEBUG
          lines).  Ground truth from the real machine (12 consecutive
          raw dumps) proved `bluetoothctl info` NEVER prints
          ServicesResolved, and an already-connected restart can never
          re-echo the [CHG] notification -- so this property read is
          the only observation that works in BOTH scenarios.  True
          ends the wait immediately (source=dbus-cli); False is a real
          "not resolved yet" and keeps waiting; None (no CLI tool,
          object missing) falls through to the text poll below.
        """
        if not self._single_line_arg(mac) or not self._mac_re().match(mac):
            self.logger.error("Rejected services-resolved wait: invalid MAC %r", mac)
            return False
        inherited = getattr(self, "_srv_timeout", None)
        cap = timeout if timeout is not None else (self._gatt_timeout if inherited is None else inherited)
        BluetoothctlTransactionTiming.validate_value('services_resolved_timeout', cap)
        if cap == 0:
            # A zero readiness budget means "skip the wait": no child
            # checkout, no status probe.  The caller ignores the result.
            self.logger.debug(
                "services-resolved wait for %s skipped: readiness budget is 0 "
                "(BTP.SERVICES_RESOLVED_TIMEOUT, or BTP.GATT_TIMEOUT when that is empty)", mac)
            return False
        proc = self._pop()
        healthy = False
        resolved = False
        try:
            t0 = time.monotonic()
            deadline = t0 + cap
            poll_no = 0
            dbus_cli_unavailable = False
            dbus_cli_false_logged = False
            uuid_hint_seen = False
            while True:
                poll_no += 1
                cli_state = None
                # 1) Authoritative D-Bus property read (fast, bounded;
                #    ~10-50 ms when the CLI exists).  True ends the wait
                #    with zero `info` polls -- this is what kills the
                #    observed 8 s blind wait on already-connected
                #    restarts.  False is a REAL observation (device has
                #    not resolved yet) and keeps waiting.  None means
                #    unobservable -> fall through to the text poll.
                reader = getattr(self, "dbus_property_reader", None)
                if reader is not None:
                    cli_state = reader(mac, "ServicesResolved", logger=self.logger)
                    if cli_state is True:
                        resolved = True
                        # The pooled process was never touched on this
                        # path -- return it to the pool, don't close it
                        # (repeated dbus-true waits must not drain the
                        # pool and force fresh bluetoothctl spawns).
                        healthy = True
                        self.logger.debug(
                            "[PRE-CONNECT] ServicesResolved: yes for %s after %.3fs "
                            "(source=dbus-cli, poll_no=%d -- authoritative D-Bus "
                            "property; no bluetoothctl poll needed)",
                            mac, time.monotonic() - t0, poll_no)
                        break
                    if cli_state is False and not dbus_cli_false_logged:
                        dbus_cli_false_logged = True
                        self.logger.debug(
                            "[PRE-CONNECT] ServicesResolved false for %s per D-Bus "
                            "property (authoritative); continuing bounded wait",
                            mac)
                    if cli_state is None and not dbus_cli_unavailable:
                        dbus_cli_unavailable = True
                        self.logger.debug(
                            "[PRE-CONNECT] D-Bus CLI property observer unavailable "
                            "for %s (see [DBUS-PROP] reason); relying on the "
                            "bluetoothctl poll", mac)
                # 2) bluetoothctl text poll (info dump + drained [CHG]
                #    notifications) -- unchanged fallback path.
                drained: list[str] = []
                out, ok, poll_dur = self._poll_services_resolved(proc, mac, drained)
                healthy = ok
                # Parse BOTH the reply and everything drained before it
                # (asynchronous [CHG] notifications that arrived while
                # the session was idle).  The reply is checked first so
                # a fresh dump always wins over older drained text.
                result = parse_services_resolved(mac, out)
                if not result.matched and drained:
                    drained_result = parse_services_resolved(mac, "".join(drained))
                    if drained_result.matched:
                        result = drained_result
                self.logger.debug(
                    "[SERVICES-POLL] mac=%s poll_no=%d cmd='info %s' dur=%.3fs completed=%s "
                    "stdout=%r stderr_note='merged into stdout by PersistentProcess "
                    "(stderr=STDOUT)' parsed_ServicesResolved=%s present=%s source=%s "
                    "parser_matched=%s reason=%r drained_chunks=%d drained=%r",
                    mac, poll_no, mac, poll_dur, ok,
                    out, result.resolved, result.present, result.source,
                    result.matched, result.reason, len(drained), "".join(drained),
                )
                if result.matched:
                    resolved = True
                    self.logger.debug(
                        "[PRE-CONNECT] ServicesResolved: yes for %s after %.3fs "
                        "(source=%s, poll_no=%d)",
                        mac, time.monotonic() - t0, result.source, poll_no)
                    break
                # 3) uuid-present proxy (real-hardware evidence, log at
                #    01:36:55): when the authoritative D-Bus read is
                #    unavailable AND this system's `info` dump never
                #    prints ServicesResolved, the target service UUID in
                #    the Device1 UUID list is the strongest observable
                #    evidence that GATT discovery has completed for the
                #    service we actually care about.  ASHA's service UUID
                #    (0000fdf0-...) was present in the VERY FIRST poll of
                #    the real 7.8 s blind wait -- this proxy turns that
                #    wait into a single poll.  Deliberately gated on
                #    cli_state is None: a False from the authoritative
                #    read always wins over the proxy.
                if (not result.matched and cli_state is None
                        and getattr(self, "_srv_uuid_hint", None)):
                    if output_lists_service_uuid(self._srv_uuid_hint, out):
                        uuid_hint_seen = True
                    elif drained and output_lists_service_uuid(
                            self._srv_uuid_hint, "".join(drained)):
                        uuid_hint_seen = True
                    if uuid_hint_seen:
                        resolved = True
                        self.logger.debug(
                            "[PRE-CONNECT] ServicesResolved: yes for %s after %.3fs "
                            "(source=uuid-present, poll_no=%d -- hint service UUID %s "
                            "present in the Device1 UUID list; authoritative D-Bus "
                            "read unavailable on this system)",
                            mac, time.monotonic() - t0, poll_no, self._srv_uuid_hint)
                        break
                if not ok:
                    self.logger.warning(
                        "[PRE-CONNECT] waiting for ServicesResolved: "
                        "no response from bluetoothctl for %s", mac)
                    break
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    self.logger.warning(
                        "[PRE-CONNECT] ServicesResolved not observed for %s "
                        "within %.3fs; proceeding to ASHA anyway "
                        "(last poll: present=%s value=%s source=%s reason=%r; "
                        "dbus-cli=%s; uuid_hint=%s; "
                        "see [SERVICES-POLL] lines for the full raw output)",
                        mac, cap, result.present, result.resolved,
                        result.source, result.reason,
                        "unavailable" if cli_state is None else str(cli_state),
                        "disabled" if not getattr(self, "_srv_uuid_hint", None)
                        else ("seen" if uuid_hint_seen else "not-seen"))
                    break
                time.sleep(min(getattr(self, "_srv_poll_interval", self._SERVICES_RESOLVED_POLL_INTERVAL), remaining))
        except Exception as e:
            self.logger.warning("ServicesResolved wait failed for %s: %s", mac, e)
        finally:
            self._release(proc, healthy)
        return resolved

    def _poll_services_resolved(self, proc, mac: str, drained: list[str]):
        """One ServicesResolved observation against a pooled process.

        Sends `info <mac>` with quiescence reads, capturing the
        pre-send drain into `drained`.  Returns (output, completed,
        duration_seconds) so the caller's [SERVICES-POLL] line can carry the
        real elapsed time alongside the parsed result.
        """
        t0 = time.monotonic()
        try:
            out = proc.send_quiet(
                f"{getattr(self, '_info_cmd', self._INFO_CMD)} {mac}", settle=getattr(self, "_hk_settle", self._HK_SETTLE),
                cap=self._gatt_timeout, drain_sink=drained)
        except TypeError:
            # Duck-typed proc without drain_sink support (older fakes,
            # minimal wiring): keep working, without drain capture.
            drained.clear()
            out = proc.send_quiet(
                f"{getattr(self, '_info_cmd', self._INFO_CMD)} {mac}", settle=getattr(self, "_hk_settle", self._HK_SETTLE),
                cap=self._gatt_timeout)
        dur = time.monotonic() - t0
        completed = bool(out)
        self.logger.debug(
            "[BTCTL-TIMING] op=services_resolved_poll cmd='info %s' start=%.6f dur=%.3fs bytes=%d "
            "timeout_cap=%.3f spawned_subprocess=False completed=%s",
            mac, t0, dur, len(out), float(self._gatt_timeout), completed,
        )
        return out, completed, dur

    def health(self) -> dict:
        with self._lock:
            pooled = len(self._pool)
        return {"pooled_processes": pooled, "max_pool_size": self._max}
