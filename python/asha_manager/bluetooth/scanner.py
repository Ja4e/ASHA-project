import errno
import fcntl
import os
import select
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor

from ..config.settings import ScannerSettings, DfuFilterSettings, ThreadSettings
from .connect_trace import (
    CONNECTED, CONNECTING, FAILED, QUEUED, NullConnectTracer,
)


class BluetoothScanner:
        """Discovery front-end.

        Two independent triggers feed the same device callback, mirroring the
        monolithic implementation:

          1. Enumeration poll (``_enumerate_worker``).  Periodically asks the
             backend for the devices it already knows about
             (``bluetoothctl devices`` via BluetoothCache, or the D-Bus object
             tree) and dispatches any that match the configured name filters.
             This is the restored equivalent of the monolith's main-loop
             ``get_matching_devices()`` poll.  It is the ONLY trigger that can
             ever fire for a device that BlueZ already knows -- i.e. a paired,
             trusted hearing aid -- because such a device does not produce a
             fresh ``[NEW]`` line on ``scan on``.

          2. Scan-line parser (``_scan_worker_bluetoothctl``).  Parses the
             ``[NEW]`` / ``[CHG]`` stream of ``bluetoothctl scan on`` and picks
             up devices as they start advertising.  Equivalent to the
             monolith's ``start_continuous_scan()``.

        Trigger 1 runs for every backend; trigger 2 only when the text-parsing
        bluetoothctl path is in use.  Running only trigger 2 -- which is what
        this class did before -- leaves the application idle forever whenever
        the target devices are already known to BlueZ.
        """

        # Class-level default so `__new__`-built instances (test harnesses
        # that bypass __init__) and pre-wiring operation see NO gate
        # instead of an AttributeError; __init__/set_cooldown_check set
        # the instance attribute when the composition root wires it.
        # Canonical default for legacy constructor-bypassing/minimal instances.
        _automatic_discovery_enabled = ScannerSettings.__dataclass_fields__["poll_devices_enabled"].default
        _cooldown_check = None
        _selected_primary_check = None
        # mac -> key of the last logged "not dispatched" outcome (see _note_outcome).
        _last_outcome = None
        # callable() -> bool: every device slot is occupied (see set_capacity_check).
        _capacity_check = None
        _paused_for_capacity = False

        def __init__(self, settings: ScannerSettings, context, backend, primary_devices, secondary_devices, logger,
                     tracer=None, is_connected=None, cooldown_check=None, dfu_settings=None, thread_settings=None):
                # is_connected: callable(mac) -> bool supplied by the composition
                # root (BluetoothManager wires device_manager.is_connected).  It
                # confirms the shared ConnectTracer state machine's CONNECTED
                # state against the live session, so a stale CONNECTED state left
                # over from a disconnect or partial restart cannot suppress
                # legitimate reconnects.  None (tests, minimal wiring) disables
                # the connected-state gate and preserves the historical
                # processed-set-only behavior.
                settings = ScannerSettings.capture(settings)
                self._thread_settings = ThreadSettings.capture(thread_settings)
                self._dfu_profile = DfuFilterSettings.capture(dfu_settings)
                self.settings = settings
                self._reset_scan_parser()
                self._automatic_discovery_enabled = settings.poll_devices_enabled
                self.logger = logger
                self.tracer = tracer if tracer is not None else NullConnectTracer()
                self.event_bus = context.event_bus
                self.backend = backend
                self._primary_devices = tuple(primary_devices)
                self._secondary_devices = tuple(secondary_devices)
                self._re_new = context.re_new
                self._re_chg = context.re_chg
                self._re_device = getattr(context, "re_device", None)
                self._processed_ttl = settings.processed_ttl
                self._max_processed_size = settings.max_processed_size
                self._processed = {}
                self._processed_lock = threading.Lock()
                self._is_connected = is_connected
                # cooldown_check: optional callable(mac) -> float seconds remaining
                # in the mac's connect-failure cooldown (0.0 = clear), supplied by
                # the composition root (BluetoothManager wires
                # BluetoothConnector.connect_failure_cooldown_remaining).  While a
                # failed-repeatedly mac is cooling, rediscoveries are rejected HERE
                # -- before the processed-set bookkeeping, the tracer state reset,
                # and the connect-pool submit -- so the stale-RPA re-dispatch loop
                # cannot burn connect-pool workers, device slots, or BlueZ probes
                # on a mac whose recent attempts all failed.  None (tests, minimal
                # wiring) disables the gate and preserves the historical behavior
                # exactly (mirrors is_connected=None).
                self._cooldown_check = cooldown_check
                # selected_primary_check: optional callable() -> mac|None
                # wired by BluetoothManager.  When PRIMARY_ONLY is on and
                # a primary is already in the session, returns that MAC
                # so _maybe_dispatch can reject every other address
                # before the connect pool.  None disables the gate.
                self._selected_primary_check = None
                self._dispatch_futs = {}
                self._dispatch_futs_lock = threading.Lock()
                self._lifecycle_lock = threading.Lock()
                self._stop_in_progress = False
                self._permanent_stop = False
                self._pool_shutdown = False
                self._scan_stop = threading.Event()
                self._scan_thread = None
                self._enumerate_thread = None
                _pool_size = settings.connect_worker_pool_size
                self._connect_pool = ThreadPoolExecutor(max_workers=_pool_size, thread_name_prefix="connect_pool")
                self._use_dbus = settings.use_dbus
                self._bt_cmd = list(settings.bluetoothctl_cmd)
                self._join_timeout = settings.join_timeout
                self._select_timeout = settings.select_timeout
                self._read_buf_size = settings.read_buf_size
                self._proc_wait_timeout = settings.proc_wait_timeout
                self._poll_interval = settings.poll_interval
                # Line-buffering wrapper for the interactive `scan on` session.
                # bluetoothctl (like most glibc-stdio C programs) block-buffers
                # its own stdout when it is not a TTY, so a piped, indefinitely-
                # running `scan on` process can deliver ZERO output -- not
                # delayed, literally none -- until it exits, because the small,
                # sporadic writes a scan produces rarely fill the libc buffer.
                # `stdbuf -oL` forces line buffering via LD_PRELOAD before
                # exec'ing the real command; this mirrors the codebase's own
                # existing ASHA.WRAPPER_CMD pattern for the ASHA subprocess.
                # The enumeration poll (Trigger 1 above) is immune to this --
                # subprocess.run() waits for the process to exit, and process
                # exit always flushes stdio regardless of buffering mode -- so
                # it still finds devices BlueZ already knows even if this
                # wrapper is unavailable; only discovery of a genuinely NEW
                # device depends on this trigger actually receiving output.
                self._scan_wrapper_cmd = settings.scan_wrapper_cmd
                self._scan_wrapper_unavailable = not self._scan_wrapper_cmd

        def _uses_dbus_proxy(self) -> bool:
                return bool(self._use_dbus and hasattr(self.backend, "_proxy"))

        def _build_scan_cmd(self):
                if self._scan_wrapper_cmd and not self._scan_wrapper_unavailable:
                        return list(self._scan_wrapper_cmd) + list(self._bt_cmd)
                return list(self._bt_cmd)

        def start(self):
                if not self._automatic_discovery_enabled:
                        if self.logger:
                                self.logger.debug("Automatic scanner discovery disabled by APP.POLL_DEVICES_ENABLED")
                        return False
                with self._lifecycle_lock:
                        if self._permanent_stop or self._stop_in_progress:
                                if self.logger:
                                        self.logger.warning("Scanner start refused: terminal stop or stop in progress")
                                return False
                        if any(t is not None and t.is_alive() for t in
                               (self._scan_thread, self._enumerate_thread)):
                                if self.logger:
                                        self.logger.warning("Scanner start refused: previous producer worker is still alive")
                                return False
                        self._scan_thread = None
                        self._enumerate_thread = None
                        self._scan_stop.clear()
                        if self._uses_dbus_proxy():
                                try:
                                        self.backend._proxy.start_scan()
                                except Exception as exc:
                                        if self.logger:
                                                self.logger.error("D-Bus discovery start failed: %s", exc,
                                                                  exc_info=True)
                        # Publish each worker before starting it; on a later
                        # failure preserve any predecessor that did start.
                        try:
                                for attribute, target, name in (
                                        ('_enumerate_thread', self._enumerate_worker, 'scanner-enumerate'),
                                        ('_scan_thread', self._scan_worker_bluetoothctl, 'scanner-scanline')):
                                        if attribute == '_scan_thread' and self._uses_dbus_proxy():
                                                continue
                                        worker = threading.Thread(target=target, daemon=self._thread_settings.use_daemon_threads, name=name)
                                        setattr(self, attribute, worker)
                                        try:
                                                worker.start()
                                        except Exception:
                                                setattr(self, attribute, None)
                                                raise
                        except Exception:
                                self._scan_stop.set()
                                if self._uses_dbus_proxy():
                                        try:
                                                self.backend._proxy.stop_scan()
                                        except Exception as exc:
                                                if self.logger:
                                                        self.logger.warning("Discovery rollback after worker startup failure failed: %s", exc)
                                raise
                        return True

        def stop(self, permanent: bool = True):
                with self._lifecycle_lock:
                        self._permanent_stop = self._permanent_stop or permanent
                        self._scan_stop.set()
                        if self._stop_in_progress:
                                # The current stop owner observes permanent escalation
                                # before releasing its barrier; do not compete on joins.
                                return False
                        self._stop_in_progress = True
                        workers = (('_scan_thread', self._scan_thread),
                                   ('_enumerate_thread', self._enumerate_thread))
                complete = True
                try:
                        for attribute, worker in workers:
                                if worker is None:
                                        continue
                                if worker is threading.current_thread():
                                        complete = False
                                        continue
                                # No lifecycle lock during join: a worker callback
                                # may itself request stop. Keep timed-out ownership.
                                worker.join(timeout=self._join_timeout)
                                if worker.is_alive():
                                        complete = False
                                        if self.logger:
                                                self.logger.warning("Scanner worker %s did not stop within %.3fs; remains owned",
                                                                    attribute, self._join_timeout)
                                else:
                                        with self._lifecycle_lock:
                                                if getattr(self, attribute) is worker:
                                                        setattr(self, attribute, None)
                        if self._automatic_discovery_enabled and self._uses_dbus_proxy():
                                try:
                                        self.backend._proxy.stop_scan()
                                except Exception as exc:
                                        if self.logger:
                                                self.logger.warning("D-Bus discovery stop failed: %s", exc)
                finally:
                        with self._lifecycle_lock:
                                shutdown_pool = self._permanent_stop and not self._pool_shutdown
                                if not shutdown_pool:
                                        self._stop_in_progress = False
                        if shutdown_pool:
                                try:
                                        try:
                                                self._connect_pool.shutdown(wait=False, cancel_futures=True)
                                        except TypeError:
                                                self._connect_pool.shutdown(wait=False)
                                        with self._lifecycle_lock:
                                                self._pool_shutdown = True
                                finally:
                                        with self._lifecycle_lock:
                                                self._stop_in_progress = False
                return complete

        # ------------------------------------------------------------------
        # Trigger 1: enumeration poll over devices the backend already knows
        # ------------------------------------------------------------------
        def _enumerate_worker(self):
                if not self._automatic_discovery_enabled:
                        return
                while not self._scan_stop.is_set():
                        full = self._slots_full()
                        self._note_capacity(full)
                        if full:
                                # Nothing to find while every slot is taken: no
                                # BlueZ enumeration, no per-device evaluation, no log.
                                if self._scan_stop.wait(self._poll_interval):
                                        break
                                continue
                        try:
                                devices = self.backend.scan_devices() or {}
                                # One stable batch; priority affects submission order only.
                                # It neither reserves slots nor preempts executor work.
                                batch = tuple(devices.items())
                                if self.settings.priority_primary:
                                        primary = self._primary_devices
                                        batch = sorted(batch, key=lambda item: not (
                                                isinstance(item[1], str) and
                                                any(token in item[1] for token in primary)))
                                for mac, name in batch:
                                        if self._scan_stop.is_set():
                                                break
                                        self._maybe_dispatch(mac, name or "")
                                self._prune_outcomes({str(mac) for mac, _name in batch})
                        except Exception as e:
                                if self.logger:
                                        self.logger.error("Device enumeration error: %s", e, exc_info=True)
                        if self._scan_stop.wait(self._poll_interval):
                                break

        # ------------------------------------------------------------------
        # Trigger 2: bluetoothctl "scan on" line parser
        # ------------------------------------------------------------------
        def _reset_scan_parser(self):
                """Fresh stream state: never join bytes or overflow state across children."""
                self._scan_decoder = self.settings.decoder_factory(errors=self.settings.decode_errors)
                self._scan_discarding = False

        def consume_scan_chunk(self, line_buf: str, data: bytes) -> str:
                """Feed one stream, returning its pending text for the next call.

                Decoder and oversized-record state belong to the current child.
                Callers carry the returned text unchanged; worker startup resets
                the hidden state before each child. Unterminated EOF is discarded.
                The positive character limit bounds retained tail, not allocations
                for the current raw read/decoded chunk.
                """
                profile = self.settings
                delimiter = profile.line_delim
                limit = profile.max_line_chars
                text = line_buf + self._scan_decoder.decode(data)
                start = 0
                while True:
                        end = text.find(delimiter, start)
                        if end < 0:
                                break
                        line = text[start:end]
                        if not self._scan_discarding:
                                if limit and len(line) > limit:
                                        if self.logger:
                                                self.logger.warning("Scanner discarded oversized record (limit %s characters)", limit)
                                else:
                                        self._process_scan_line(line.strip())
                        self._scan_discarding = False
                        start = end + len(delimiter)
                tail = text[start:]
                # A delimiter prefix is not yet known to be record content.
                overlap = 0
                for size in range(min(len(tail), len(delimiter) - 1), 0, -1):
                        if tail.endswith(delimiter[:size]):
                                overlap = size
                                break
                if self._scan_discarding or (limit and len(tail) - overlap > limit):
                        if not self._scan_discarding and self.logger:
                                self.logger.warning("Scanner discarded oversized record (limit %s characters)", limit)
                        self._scan_discarding = True
                        return tail[-overlap:] if overlap else ""
                return tail

        def _scan_worker_bluetoothctl(self):
                if not self._automatic_discovery_enabled:
                        return
                scan_request = self.settings.scan_request
                restart = self.settings.restart_delay
                while not self._scan_stop.is_set():
                        proc = None
                        used_wrapper = bool(self._scan_wrapper_cmd) and not self._scan_wrapper_unavailable
                        cmd = self._build_scan_cmd()
                        line_buf = ""
                        self._reset_scan_parser()
                        try:
                                proc = subprocess.Popen(
                                        cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=False
                                )
                                proc.stdin.write(scan_request)
                                proc.stdin.flush()
                                fd = proc.stdout.fileno()
                                fcntl.fcntl(fd, fcntl.F_SETFL, os.O_NONBLOCK)
                                while not self._scan_stop.is_set():
                                        if proc.poll() is not None:
                                                break
                                        r, _, _ = select.select([fd], [], [], self._select_timeout)
                                        if r:
                                                data = os.read(fd, self._read_buf_size)
                                                if not data:
                                                        break
                                                line_buf = self.consume_scan_chunk(line_buf, data)
                        except OSError as e:
                                if used_wrapper and proc is None and e.errno == errno.ENOENT:
                                        # Only a missing wrapper executable at Popen time
                                        # justifies removing the configured prefix. A later
                                        # pipe/read/fcntl error says nothing about availability;
                                        # permission/resource failures must not bypass it.
                                        self._scan_wrapper_unavailable = True
                                        if self.logger:
                                                self.logger.warning(
                                                        "Scan wrapper %r unavailable (%s); falling back to "
                                                        "unwrapped bluetoothctl. Without a working line-"
                                                        "buffering wrapper, scan output may not reach this "
                                                        "process until bluetoothctl exits (see "
                                                        "BluetoothScanner class docstring).",
                                                        self._scan_wrapper_cmd, e)
                                        continue
                                if self.logger:
                                        self.logger.error("Scanner bluetoothctl startup/I/O error: %s", e)
                        except Exception as e:
                                if self.logger:
                                        self.logger.error("Scanner bluetoothctl error: %s", e, exc_info=True)
                        finally:
                                try:
                                        if proc and proc.poll() is None:
                                                try:
                                                        proc.terminate()
                                                        proc.wait(timeout=self._proc_wait_timeout)
                                                except subprocess.TimeoutExpired:
                                                        proc.kill()
                                                        try:
                                                                proc.wait(timeout=self._proc_wait_timeout)
                                                        except subprocess.TimeoutExpired:
                                                                if self.logger:
                                                                        self.logger.warning("Scanner subprocess did not exit after kill()")
                                finally:
                                        if proc is not None:
                                                try:
                                                        if proc.stdin is not None:
                                                                try:
                                                                        proc.stdin.close()
                                                                except BrokenPipeError:
                                                                        # The original write/flush failure is
                                                                        # already handled above. close still
                                                                        # closes the raw fd on failed flush.
                                                                        pass
                                                finally:
                                                        if proc.stdout is not None:
                                                                proc.stdout.close()
                        # Reap/close before waiting. Stop wakes the backoff instead
                        # of retaining the producer for the entire restart delay.
                        if self._scan_stop.wait(restart):
                                break

        def _process_scan_line(self, line: str):
                m_new = self._re_new.match(line)
                m_chg = self._re_chg.match(line)
                m_device = self._re_device.match(line) if self._re_device else None
                if not m_new and not m_chg and not m_device:
                        return
                mac = (m_new.group(1) if m_new else
                           m_chg.group(1) if m_chg else
                           m_device.group(1))
                name = (m_new.group(3) if m_new else
                                m_chg.group(3) if m_chg else
                                m_device.group(3)) or ""

                self.logger.debug("[SCANNER] line: mac=%s name=%r", mac, str(name))
                self._maybe_dispatch(mac, name)

        # ------------------------------------------------------------------
        # Shared filter + de-duplication + dispatch
        # ------------------------------------------------------------------
        def _matches_filters(self, name: str) -> bool:
                return any(f and f in name for f in (self._primary_devices + self._secondary_devices))

        def _prune_processed_locked(self):
                now = time.monotonic()
                if self._processed_ttl > 0:
                        expired = [m for m, ts in self._processed.items() if now - ts > self._processed_ttl]
                        for m in expired:
                                del self._processed[m]
                if len(self._processed) > self._max_processed_size:
                        self._processed.clear()

        def _note_outcome(self, mac, key):
                """True when ``key`` differs from the last outcome reported for ``mac``.

                The enumeration poll re-evaluates every known device each pass, so
                an unchanged outcome (an unrelated unnamed device, or a hearing
                aid that simply stays connected) would otherwise log the same
                lines every poll interval.  Only the first occurrence and later
                changes are reported; a real dispatch clears the entry so the
                next rejection is reported again.  Bounded like the processed set.
                """
                seen = self._last_outcome
                if seen is None:
                        seen = self._last_outcome = {}
                if seen.get(mac) == key:
                        return False
                # Same bound as the processed-set bookkeeping (APP.SCANNER_MAX_PROCESSED_SIZE).
                limit = getattr(self, "_max_processed_size", None)
                if limit and len(seen) >= limit:
                        seen.clear()
                seen[mac] = key
                return True

        def _maybe_dispatch(self, mac: str, name: str):
                """Submit a device to the connect pool at most once.

                The name filter is applied BEFORE the de-duplication bookkeeping.
                Marking a mac processed first -- which is what this class used to
                do -- permanently discards a device whose first observed line
                carries no resolved name (bluetoothctl commonly emits
                ``[NEW] Device AA:BB:.. AA-BB-..`` before
                ``[CHG] Device AA:BB:.. Name: <real name>``), because
                APP.PROCESSED_TTL defaults to 0, i.e. entries never expire.  The
                monolith filtered first and only then added to processed_devices;
                this restores that ordering.
                """
                # D-Bus hands back dbus.String; %r of that prints
                # dbus.String("...", variant_level=1).  Plain str everywhere.
                mac = str(mac)
                name = str(name) if name else ""
                if not self._automatic_discovery_enabled:
                        return
                if self._slots_full():
                        return
                stop = getattr(self, "_scan_stop", None)
                if stop is not None and stop.is_set():
                        return
                if self._dfu_profile.rejects(name):
                        if self.logger and self._note_outcome(mac, ("dfu", name)):
                                self.logger.debug("[SCANNER] DFU filter rejected %s (%r)", mac, name)
                        return
                if not self._matches_filters(name):
                        if self.logger and self._note_outcome(mac, ("nomatch", name)):
                                self.logger.debug(
                                        "[SCANNER] no match: %s %r (looking for %r)",
                                        mac, name, self._primary_devices + self._secondary_devices)
                        return

                # Connection-state gate, evaluated BEFORE the processed-set dedup.
                # The processed set is dispatch bookkeeping, not the owner of
                # connection state: a mac that connected successfully stays in it
                # by design (success never releases the entry, and
                # APP.PROCESSED_TTL defaults to 0), so relying on the set alone
                # meant every enumeration pass for an already-connected device
                # re-entered the dedup-reject path forever, reporting
                # "deduplicated: already in scanner processed set" instead of the
                # actual reason.  The shared ConnectTracer state machine tracks
                # the real per-mac state (QUEUED/CONNECTING/CONNECTED/FAILED);
                # the is_connected callable confirms a CONNECTED state against
                # the live session so a stale state from a disconnect or partial
                # restart cannot suppress a legitimate reconnect.
                state = self.tracer.get_state(mac)
                if state == CONNECTED and self._is_connected is not None and self._is_connected(mac):
                        # Steady state while the stream is up: report it once, not
                        # on every enumeration pass.
                        if self._note_outcome(mac, ("connected",)):
                                if self.logger:
                                        self.logger.debug(
                                                "[SCANNER] %s (%r): already CONNECTED, connection "
                                                "dispatch skipped", mac, name)
                                self.tracer.rejected(mac, "already connected")
                        return
                if state in (QUEUED, CONNECTING):
                        if self._note_outcome(mac, ("inflight", state)):
                                if self.logger:
                                        self.logger.debug(
                                                "[SCANNER] %s (%r): already %s, connection dispatch "
                                                "skipped", mac, name, state)
                                self.tracer.rejected(mac, f"already {state} (attempt in flight)")
                        return
                if state == CONNECTED:
                        # Stale CONNECTED state with no live session (disconnect
                        # detected, or partial restart cleared the device manager):
                        # reconnect-eligible.  Fall through; match() below resets
                        # the state machine to QUEUED.
                        if self.logger:
                                self.logger.debug(
                                        "[SCANNER] rediscovered %s (%r): prior session ended, "
                                        "reconnect eligible", mac, name)

                # PRIMARY_ONLY selected-primary gate.  Once a valid primary
                # is connected, other MACs are alternates: do not dispatch
                # them (no connect-pool worker, no "retry eligible" log).
                selected_check = getattr(self, "_selected_primary_check", None)
                if selected_check is not None:
                        try:
                                selected = selected_check()
                        except Exception:
                                selected = None
                        if selected and str(selected).lower() != str(mac).lower():
                                if self._note_outcome(mac, ("alternate", str(selected).lower())):
                                        if self.logger:
                                                self.logger.debug(
                                                        "[SCANNER] %s (%r): primary %s already connected, "
                                                        "alternate dispatch skipped", mac, name, selected)
                                        self.tracer.rejected(
                                                mac, "primary already connected; alternate suppressed")
                                return

                # Connect-failure cooldown gate.  Must run BEFORE tracer.match()
                # (which resets the state machine to QUEUED) and BEFORE the
                # processed-set add: rejecting here leaves the FAILED state and
                # no processed entry, so when the cooldown expires the very next
                # discovery flows through normally.  Pure dict math -- no BlueZ
                # traffic, safe to evaluate on every scan line.
                # Evaluated BEFORE the "retry eligible" log so a cooling mac
                # is not described as eligible -- that log was the 17:14:42
                # incident signature after the first 60:C0 timeout.
                if self._cooldown_check is not None:
                        cooldown_left = self._cooldown_check(mac)
                        if cooldown_left > 0:
                                if self._note_outcome(mac, ("cooldown",)):
                                        if self.logger:
                                                self.logger.debug(
                                                        "[SCANNER] %s (%r): connect failure cooldown active "
                                                        "(%.1fs remaining), dispatch deferred", mac, name,
                                                        cooldown_left)
                                        self.tracer.rejected(
                                                mac,
                                                "connect failure cooldown active (%.1fs remaining)" % cooldown_left)
                                return

                if state == FAILED:
                        # Prior attempt failed, cooldown is clear, and the mac
                        # was released from the processed set; a fresh discovery
                        # is a legitimate retry.
                        if self.logger:
                                self.logger.debug(
                                        "[SCANNER] rediscovered %s (%r): prior attempt failed, "
                                        "retry eligible", mac, name)

                with self._processed_lock:
                        self._prune_processed_locked()
                        if mac in self._processed:
                                # Already dispatched and not yet resolved (or resolved
                                # successfully and not yet released).  This is the
                                # scanner-level half of the duplicate-connect
                                # investigation: a rediscovery while the mac is still
                                # processed never reaches the connect pool at all.
                                self.tracer.rejected(mac, "deduplicated: already in scanner processed set")
                                return
                        self._processed[mac] = time.monotonic()

                if self.logger:
                        self.logger.debug("[SCANNER] MATCH: %s %r", mac, name)
                # A real dispatch: forget the last rejection so the next one is reported.
                if self._last_outcome is not None:
                        self._last_outcome.pop(mac, None)
                self.tracer.match(mac)
                # SUBMIT is recorded BEFORE the pool submit call, not after: an
                # already-idle worker thread can dequeue and start running
                # _on_device_found (recording WORKER_START) concurrently with
                # this thread's very next line, so recording SUBMIT afterwards
                # raced WORKER_START and occasionally logged them out of order.
                self.tracer.submit(mac)
                try:
                        fut = self._connect_pool.submit(self._on_device_found, mac, name)
                        if fut is not None:
                                futs = getattr(self, "_dispatch_futs", None)
                                lock = getattr(self, "_dispatch_futs_lock", None)
                                if futs is not None and lock is not None:
                                        with lock:
                                                # Bounded bookkeeping: drop entries whose
                                                # dispatch already completed before
                                                # recording this one.  Without any cleanup
                                                # the map grows without bound (every MAC ever
                                                # dispatched keeps its completed future
                                                # forever -- with rotating RPAs, unbounded).
                                                for done_mac in [
                                                        m for m, f in futs.items() if f.done()
                                                ]:
                                                        del futs[done_mac]
                                                futs[mac] = fut
                        if self.logger:
                                self.logger.debug(
                                        "[SCANNER] CONNECTION DISPATCHED: %s %r", mac, name)
                except RuntimeError:
                        # Pool already shut down (race with stop()).  Re-arm so a
                        # later start() can pick the device up again.
                        self._release_processed(mac)
                        # match()/submit() above left this mac QUEUED although no
                        # worker will ever start: clear that too, or the next
                        # scanner session rejects its rediscovery as "attempt in
                        # flight" until APP.TRACE_STALE_AFTER (300 s) sweeps it.
                        self.tracer.cancelled(mac, "connect pool shut down")

        def _release_processed(self, mac: str):
                with self._processed_lock:
                        self._processed.pop(mac, None)

        def release_processed(self, mac: str):
                """Public single-mac release for lifecycle owners (the
                ASHA monitor's critical/timeout teardown): drop one mac
                from the processed set so the next discovery can
                re-dispatch it.  Without this, a device torn down by an
                ASHA-critical teardown stays in the processed set
                effectively forever (APP.PROCESSED_TTL=0, success never
                releases) and is rejected from every rediscovery --
                silently locking the system out of reconnecting it."""
                self._release_processed(mac)

        def _on_device_found(self, mac, name):
                """Run the device callback and re-arm on failure.

                The callback returns True when the device ended up connected.  On
                anything else the mac is released from the processed set so the
                next enumeration pass can try again -- the monolith did exactly
                this via ``processed_devices.discard(mac)`` on every failure path
                of ``handle_new_device``.  Without it a single transient failure
                would silently retire the device for the lifetime of the process,
                since APP.PROCESSED_TTL defaults to 0 (no expiry).
                """
                # RESULT is traced inside handle_device_found itself, not here:
                # this method's boolean return conflates three different
                # outcomes ("actually connected", "deferred to an attempt
                # already in-flight elsewhere", "rejected before any connect was
                # attempted"), and only handle_device_found knows which one it
                # was.
                if not self._automatic_discovery_enabled or self._dfu_profile.rejects(name):
                        return False
                self.tracer.worker_start(mac)
                connected = False
                try:
                        connected = bool(self._device_callback(mac, name))
                except Exception:
                        self.logger.error(
                                "Unhandled error in device callback for %s (%s)", mac, name,
                                exc_info=True)
                finally:
                        if not connected:
                                self._release_processed(mac)
                        # Drop this mac's dispatch-future entry now that the
                        # recorded future is done, so _dispatch_futs stays
                        # bounded (its only consumer is cancel_pending_except,
                        # which has no use for completed futures).  Only pop a
                        # DONE entry: if a redispatch overwrote the entry with
                        # a newer, still-pending future while this worker was
                        # finishing, that newer dispatch must keep its entry.
                        futs = getattr(self, "_dispatch_futs", None)
                        lock = getattr(self, "_dispatch_futs_lock", None)
                        if futs is not None and lock is not None:
                                with lock:
                                        rec = futs.get(mac)
                                        if rec is not None and rec.done():
                                                del futs[mac]

        def set_device_callback(self, callback):
                self._device_callback = callback

        def set_cooldown_check(self, check):
                """Wire the connect-failure-cooldown dispatch gate (see __init__)."""
                self._cooldown_check = check

        def set_capacity_check(self, check):
                """Wire the capacity gate: ``check`` is a callable() -> bool that is
                True while every application device slot (APP.MAX_DEVICES) is
                occupied by a connected or connecting device.  While it is True
                the enumeration poll does nothing -- there is no slot a newly
                found device could take, and a connected device that changed its
                address must not be dispatched as a new one.  None disables the
                gate.
                """
                self._capacity_check = check

        def _slots_full(self) -> bool:
                check = self._capacity_check
                if check is None:
                        return False
                try:
                        # Strictly True: anything else (None, a stand-in object) is
                        # "not known to be full" and discovery carries on.
                        return check() is True
                except Exception:
                        # An unreadable capacity must never stop discovery.
                        return False

        def _note_capacity(self, full: bool):
                """Report capacity pause/resume once per transition."""
                if full == self._paused_for_capacity:
                        return
                self._paused_for_capacity = full
                if self.logger:
                        self.logger.debug(
                                "[SCANNER] all device slots occupied; enumeration paused until a device "
                                "disconnects" if full else
                                "[SCANNER] a device slot is free; enumeration resumed")

        def _prune_outcomes(self, live_macs):
                """Forget last-outcome entries for addresses BlueZ no longer lists, so a
                rotating address cannot leave one entry behind per rotation."""
                seen = self._last_outcome
                if not seen:
                        return
                for mac in [m for m in list(seen) if m not in live_macs]:
                        seen.pop(mac, None)

        def set_selected_primary_check(self, check):
                """Wire the PRIMARY_ONLY selected-primary dispatch gate.

                ``check`` is a callable() -> mac|None.  When it returns a
                MAC, _maybe_dispatch rejects every other address before
                the connect pool.  None disables the gate.
                """
                self._selected_primary_check = check

        def cancel_pending_except(self, keep_mac: str):
                """Cancel queued connect-pool futures for every MAC except
                ``keep_mac``.  Running workers are not forcibly stopped
                here; the connector's obsolete-attempt bookkeeping makes
                their results irrelevant.  Never cancels the kept MAC.
                """
                keep = (keep_mac or "").lower()
                futs = getattr(self, "_dispatch_futs", None)
                lock = getattr(self, "_dispatch_futs_lock", None)
                if not isinstance(futs, dict):
                        return
                if lock is not None:
                        with lock:
                                items = list(futs.items())
                else:
                        items = list(futs.items())
                for mac, fut in items:
                        if str(mac).lower() == keep:
                                continue
                        try:
                                fut.cancel()
                        except Exception:
                                pass
                        if lock is not None:
                                with lock:
                                        futs.pop(mac, None)
                        else:
                                futs.pop(mac, None)

        def clear_processed(self):
                with self._processed_lock:
                        self._processed.clear()
