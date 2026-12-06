from ..config.settings import PersistentProcessSettings, PersistentTextSettings
import fcntl
import math
import os
import select
import subprocess
import threading
import time


class PersistentProcess:
    _default_text = PersistentTextSettings()
    __slots__ = (
        "_settings", "_text_settings", "_decoder", "_decoder_finalized", "_failed", "_argv",
        "_buf_size",
        "_close_fds",
        "_closed",
        "_drain_max_lines",
        "_drain_timeout",
        "_lock",
        "_max_lines",
        "_pre_send_drain",
        "_proc",
        "_read_buf",
        "_read_buf_size",
        "_read_timeout",
        "_select_timeout",
        "_send_sleep",
        "_stdout_fd",
        "_stop_event",
        "_terminate_wait",
        "config",
        "logger",
    )

    def __init__(self, cmd: list[str], config, logger, stop_event=None, *, settings=None):
        if settings is None:
            settings = PersistentProcessSettings.from_config(config)
        elif not isinstance(settings, PersistentProcessSettings):
            raise ValueError('PersistentProcess requires validated PersistentProcessSettings')
        self._settings = settings
        self.config = config
        self.logger = logger
        self._stop_event = stop_event
        self._lock = threading.Lock()
        self._closed = False
        self._text_settings = self._settings.text
        self._decoder = self._text_settings.decoder_factory(errors=self._text_settings.decode_errors)
        self._decoder_finalized = False
        self._failed = False
        if (not isinstance(cmd, (list, tuple)) or not cmd or not cmd[0]
                or any(not isinstance(arg, str) or "\0" in arg for arg in cmd)):
            raise ValueError('Persistent process command must be nonempty argv without NUL')
        self._argv = tuple(cmd)
        for name in ('buf_size', 'close_fds', 'drain_timeout', 'select_timeout',
                     'read_timeout', 'send_sleep', 'terminate_wait', 'max_lines',
                     'drain_max_lines', 'pre_send_drain', 'read_buf_size'):
            setattr(self, '_' + name, getattr(self._settings, name))
        self._read_buf = ""  # preserve trailing buffer across calls
        self._proc = subprocess.Popen(
            list(self._argv),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding=self._text_settings.encoding,
            errors='strict',  # never silently delete/replace input command bytes
            bufsize=self._buf_size,
            close_fds=self._close_fds,
        )
        try:
            self._stdout_fd = self._proc.stdout.fileno()
            flags = fcntl.fcntl(self._stdout_fd, fcntl.F_GETFL)
            fcntl.fcntl(self._stdout_fd, fcntl.F_SETFL, flags | os.O_NONBLOCK)
        except Exception:
            self._stdout_fd = -1
        self._drain(self._drain_timeout)
        if self._failed:
            self.close()

    def _text_profile(self):
        # Supports legacy __new__-constructed read-only fixtures without another
        # source lookup. Production always installs its own captured profile.
        return getattr(self, '_text_settings', self._default_text)

    @staticmethod
    def _seconds(value, label):
        try:
            valid = (not isinstance(value, bool) and isinstance(value, (int, float))
                     and math.isfinite(value) and value >= 0)
        except OverflowError:
            valid = False
        if not valid:
            raise ValueError(f'{label} must be finite nonnegative seconds')
        return value

    @staticmethod
    def _line_limit(value):
        if type(value) is not int or value < 0:
            raise ValueError('max_lines must be a nonnegative integer')
        return value

    @staticmethod
    def _collect_lines(buf, lines, limit, delimiter, marker=''):
        while delimiter in buf and len(lines) < limit:
            line, buf = buf.split(delimiter, 1)
            lines.append(line + delimiter)
            if marker and marker in line:
                return buf, True
        return buf, False

    def _discard_previous_reply(self, sink=None):
        # A completed/capped previous read may have prefetched notifications.
        # Expose them to the idle-output sink, never as this command's reply.
        if sink is not None and self._read_buf:
            sink.append(self._read_buf)
        self._read_buf = ''

    def _decode_output(self, data):
        if getattr(self, '_decoder_finalized', False):
            return ''
        if not hasattr(self, '_decoder'):
            text = self._text_profile()
            self._decoder = text.decoder_factory(errors=text.decode_errors)
        try:
            decoded = self._decoder.decode(data, final=not data)
            self._decoder_finalized = not data
            return decoded
        except UnicodeError:
            self._failed = True
            self._read_buf = ''
            logger = getattr(self, 'logger', None)
            if logger is not None:
                logger.warning('Persistent child decoding failed; response unconfirmed; transport disabled')
            raise

    def _drain(self, timeout, max_lines=None, sink: list | None = None):
        """Consume pending output for up to `timeout` seconds.

        `sink`, when given a list, receives successfully decoded text.
        Strict decoding failure disables the transport, not a success signal.
        The line threshold is checked between read chunks: the final chunk
        may cross it (historical behavior). A caller observing asynchronous
        notifications -- e.g. a `[CHG] Device <mac> ServicesResolved:
        yes` line arriving between polls -- can inspect the sink instead of
        discarding it. Callers that pass no sink keep the
        historical discard behavior unchanged.
        """
        if self._stdout_fd < 0 or getattr(self, '_failed', False):
            return
        max_lines = self._line_limit(self._drain_max_lines if max_lines is None else max_lines)
        timeout = self._seconds(timeout, 'drain timeout')
        deadline = time.monotonic() + timeout
        delimiter = self._text_profile().response_delimiter
        delimiter_tail = ''
        lines = 0
        while time.monotonic() < deadline and lines < max_lines:
            if self._stop_event and self._stop_event.is_set():
                break
            rem = deadline - time.monotonic()
            if rem <= 0:
                break
            r, _, _ = select.select([self._stdout_fd], [], [], min(self._select_timeout, rem))
            if self._stop_event and self._stop_event.is_set():
                break
            if r:
                try:
                    data = os.read(self._stdout_fd, self._read_buf_size)
                    text = self._decode_output(data)
                    if sink is not None and text:
                        sink.append(text)
                    framed = delimiter_tail + text
                    lines += framed.count(delimiter)
                    delimiter_tail = framed[-(len(delimiter) - 1):] if len(delimiter) > 1 else ''
                    if not data:
                        break
                except Exception:
                    break
            else:
                break

    def _read_until(self, marker="", timeout=None, max_lines=None):
        if self._stdout_fd < 0 or getattr(self, '_failed', False):
            return ""
        timeout = self._seconds(self._read_timeout if timeout is None else timeout, 'read timeout')
        max_lines = self._line_limit(self._max_lines if max_lines is None else max_lines)
        lines = []
        delimiter = self._text_profile().response_delimiter
        deadline = time.monotonic() + timeout
        buf = self._read_buf  # resume from leftover buffer
        while time.monotonic() < deadline and len(lines) < max_lines:
            if self._stop_event and self._stop_event.is_set():
                break
            buf, found = self._collect_lines(buf, lines, max_lines, delimiter, marker)
            if found or len(lines) >= max_lines:
                break
            rem = deadline - time.monotonic()
            if rem <= 0:
                break
            r, _, _ = select.select([self._stdout_fd], [], [], min(self._select_timeout, rem))
            if self._stop_event and self._stop_event.is_set():
                break
            if not r:
                continue
            try:
                data = os.read(self._stdout_fd, self._read_buf_size)
                buf += self._decode_output(data)
                buf, found = self._collect_lines(buf, lines, max_lines, delimiter, marker)
                if found or not data:
                    break
            except UnicodeError:
                return ""
            except Exception:
                break
        self._read_buf = buf  # save remainder on timeout/exit
        return "".join(lines)

    def _read_until_quiet(self, settle: float, cap: float, max_lines=None) -> str:
        """Read until the child has been silent for `settle` seconds,
        capped overall by `cap` seconds.

        Unlike `_read_until(marker=...)`, this does not need a known
        marker string: collection stops after no new bytes have arrived for
        `settle` seconds, subject to the overall response-collection cap.
        Quiescence alone does not confirm completion or remote device state.
        These are read-loop budgets, not total write/drain/scheduling bounds.
        """
        if self._stdout_fd < 0 or getattr(self, '_failed', False):
            return ""
        max_lines = self._line_limit(self._max_lines if max_lines is None else max_lines)
        settle = self._seconds(settle, 'settle')
        cap = self._seconds(cap, 'cap')
        deadline = time.monotonic() + cap
        quiet_deadline = time.monotonic() + settle
        lines = []
        delimiter = self._text_profile().response_delimiter
        buf = self._read_buf  # resume from leftover buffer
        while time.monotonic() < deadline and len(lines) < max_lines:
            if self._stop_event and self._stop_event.is_set():
                break
            buf, _ = self._collect_lines(buf, lines, max_lines, delimiter)
            if len(lines) >= max_lines:
                break
            rem = deadline - time.monotonic()
            qrem = quiet_deadline - time.monotonic()
            if rem <= 0 or qrem <= 0:
                break
            r, _, _ = select.select([self._stdout_fd], [], [], min(self._select_timeout, rem, qrem))
            if self._stop_event and self._stop_event.is_set():
                break
            if not r:
                continue
            try:
                data = os.read(self._stdout_fd, self._read_buf_size)
                quiet_deadline = time.monotonic() + settle  # output arrived: reset quiescence
                buf += self._decode_output(data)
                buf, _ = self._collect_lines(buf, lines, max_lines, delimiter)
                if not data:
                    break
            except UnicodeError:
                return ""
            except Exception:
                break
        self._read_buf = buf  # save remainder on exit
        return "".join(lines)

    def send_quiet(self, cmd: str, settle: float, cap: float, drain_sink: list | None = None) -> str:
        """Write `cmd` and read its reply with early-return-on-quiescence.

        Same locking/drain/lifetime contract as `send()`; only the
        completion semantics differ (see `_read_until_quiet`).  An
        exception or closed process yields "" exactly like `send()`, so
        "no output" keeps meaning "unresponsive" -- a timeout here is
        never converted into success by the caller.

        `drain_sink`, when given a list, receives the text drained
        BEFORE the command was written (asynchronous notifications that
        arrived while the session was idle).  See `_drain`.
        """
        if self._closed or self._stdout_fd < 0 or getattr(self, '_failed', False):
            return ""
        settle = self._seconds(settle, 'settle')
        cap = self._seconds(cap, 'cap')
        with self._lock:
            if self._closed or getattr(self, '_failed', False):
                return ""
            # Pool-closure contract: once the owning pool declared closing
            # (close_all set the shared stop event), no further command is
            # WRITTEN to the child.  Without this gate a straggler holding
            # a child (or a replacement child spawned by an empty pool)
            # would still emit one command per send() -- the read loops
            # below abort on the stop event, but the write itself, and the
            # remote action bluetoothctl performs for it, would already
            # have happened.  Refusing under the lock closes that gap.
            if self._stop_event is not None and self._stop_event.is_set():
                return ""
            self._discard_previous_reply(drain_sink)
            self._drain(self._pre_send_drain, sink=drain_sink)
            if getattr(self, '_failed', False):
                return ""
            try:
                self._proc.stdin.write(cmd + self._text_profile().command_terminator)
                self._proc.stdin.flush()
                return self._read_until_quiet(settle=settle, cap=cap)
            except Exception:
                # Failed I/O forbids another command, but is not proof that the
                # owned streams/child have been closed. close() must still run.
                self._failed = True
                return ""

    def send(self, cmd: str, wait_for="", timeout=None) -> str:
        if self._closed or self._stdout_fd < 0 or getattr(self, '_failed', False):
            return ""
        timeout = self._seconds(self._read_timeout if timeout is None else timeout, 'read timeout')
        with self._lock:
            if self._closed or getattr(self, '_failed', False):
                return ""
            # Same pool-closure contract as send_quiet(): after close_all()
            # declared closing, commands are refused before the stdin write.
            if self._stop_event is not None and self._stop_event.is_set():
                return ""
            self._discard_previous_reply()
            self._drain(self._pre_send_drain)
            if getattr(self, '_failed', False):
                return ""
            try:
                self._proc.stdin.write(cmd + self._text_profile().command_terminator)
                self._proc.stdin.flush()
                if wait_for:
                    time.sleep(self._send_sleep)
                    return self._read_until(marker=wait_for, timeout=timeout)
                # Respect the caller's overall timeout instead of clamping to select_timeout.
                return self._read_until(marker="", timeout=timeout)
            except Exception:
                # Failed I/O forbids another command, but is not proof that the
                # owned streams/child have been closed. close() must still run.
                self._failed = True
                return ""

    def close(self):
        with self._lock:
            if self._closed:
                return
            self._closed = True
            try:
                if getattr(self, '_failed', False):
                    # Abort the raw pipe before closing a buffered wrapper so a
                    # failed flush cannot be replayed by wrapper.close().
                    buffer = getattr(self._proc.stdin, 'buffer', None)
                    if buffer is not None:
                        getattr(buffer, 'raw', buffer).close()
                self._proc.stdin.close()
            except Exception:
                pass
            try:
                if self._proc.stdout is not None:
                    self._proc.stdout.close()
                self._stdout_fd = -1
            except Exception:
                pass
            try:
                self._proc.terminate()
                self._proc.wait(timeout=self._terminate_wait)
            except subprocess.TimeoutExpired:
                try:
                    self._proc.kill()
                    self._proc.wait(timeout=self._terminate_wait)
                except Exception:
                    pass
            except Exception:
                pass
