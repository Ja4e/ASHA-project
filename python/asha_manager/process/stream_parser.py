from ..config.settings import AshaParserSettings

# Stats column order for the 8-capture ring/adapt/silence line. Module-level
# so the per-stats-line dict() doesn't rebuild the literal zip lists.
_STATS_KEYS = ("occ", "high", "ring_drop", "ring_tot", "adapt_drop", "adapt_tot", "silence", "silence_tot")


# Owned by config/regex_safety.py since the architecture remediation: the
# helper is shared with config.settings and exits through the config-owned
# fatal-exit policy, so the process layer imports it instead of defining it.
# This re-export keeps every historical import path working.
from ..config.regex_safety import _safe_compile  # noqa: F402  (deliberate re-export)


class AshaStreamParser:
    def __init__(
        self,
        line_delim: str | None = None,
        decode_errors: str | None = None,
        remove_marker: str | None = None,
        ring_marker: str | None = None,
        ready_marker: str | None = None,
        state_marker: str | None = None,
        paused_marker: str | None = None,
        streaming_marker: str | None = None,
        re_ring_pattern: str | None = None,
        re_remove_pattern: str | None = None,
        re_crit_pattern: str | None = None,
        re_ready_pattern: str | None = None,
        max_buf_size: int | None = None,
        logger=None,
        connected_false_marker: str | None = None,
        state_new_prefix: str | None = None,
        encoding: str | None = None,
    ):
        values = AshaParserSettings.defaults()
        supplied = locals().copy()
        for name in values:
            if supplied.get(name) is not None:
                values[name] = supplied[name]
        self._initialize(values, logger)

    def _initialize(self, values, logger):
        # Keep the established direct-construction invalid-syntax fallback and
        # warning. Application preflight is strict. Valid but unusable capture
        # layouts are rejected by the typed profile, not silently substituted.
        defaults = AshaParserSettings.defaults()
        for role in ('ring', 'remove', 'crit', 'ready'):
            name = 're_' + role + '_pattern'
            values[name] = _safe_compile(values[name], defaults[name], role.upper() + '_PATTERN', logger=logger).pattern
        self._settings = AshaParserSettings(**values)
        profile = self._settings
        self._logger = logger
        self._buf = bytearray()
        self._delim = profile.delimiter
        self._encoding = profile.encoding
        self._decode_errors = profile.decode_errors
        for name in ('remove_marker', 'ring_marker', 'ready_marker', 'state_marker',
                     'paused_marker', 'streaming_marker', 'connected_false_marker', 'max_buf_size'):
            setattr(self, '_' + name, getattr(profile, name))
        self._new_paused_token = profile.state_new_prefix + profile.paused_marker
        self._new_streaming_token = profile.state_new_prefix + profile.streaming_marker
        for role in ('ring', 'remove', 'crit', 'ready'):
            setattr(self, '_re_' + role, getattr(profile, role + '_regex'))
        self._state_pending = None

    @classmethod
    def from_settings(cls, settings, logger=None):
        """Capture resolved monitor values; only legacy optional fields default."""
        values = {}
        for name, default in AshaParserSettings.defaults().items():
            attribute = name if name.startswith('re_') else 'parser_' + name
            if name in ('encoding', 'connected_false_marker', 'state_new_prefix', 'raw_mirror_decode_errors'):
                values[name] = getattr(settings, attribute, default)
            else:
                values[name] = getattr(settings, attribute)
        parser = cls.__new__(cls)
        parser._initialize(values, logger)
        return parser

    def feed(self, data: bytes) -> list[dict]:
        self._buf.extend(data)
        if len(self._buf) > self._max_buf_size:
            self._buf = self._buf[-self._settings.retain_size:]
            self._state_pending = None  # never bridge a state fallback across lost data
        events = []
        delim = self._delim
        idx = self._buf.find(delim)
        while idx != -1:
            line = bytes(self._buf[:idx])
            self._buf = self._buf[idx + len(delim):]
            decoded = line.decode(self._encoding, errors=self._decode_errors)
            evt = self._parse_line(decoded)
            if evt:
                events.append(evt)
            idx = self._buf.find(delim)
        return events

    def _parse_line(self, line: str) -> dict | None:
        # Order matters: state changes, props_read, ready, and stats take precedence
        # over critical to avoid false positives.
        if self._state_marker in line:
            # Single-line combined form (the real sink's format):
            #   on_change_state old: CONNECTING  new: PAUSED
            # Trigger condition per spec: the line contains BOTH the
            # state marker AND "new: PAUSED" / "new: STREAMING".
            if self._new_paused_token in line or self._new_streaming_token in line:
                self._state_pending = None
                new_state = (
                    "PAUSED" if self._new_paused_token in line
                    else "STREAMING"
                )
                return {"type": "state_change", "new_state": new_state}
            # Bare state marker (e.g. "on_change_state old: UNCONNECTED
            # new: CONNECTING"): arm the two-line fallback for shapes
            # that print the state on the following line.
            self._state_pending = "state_seen"
            return None
        if self._state_pending == "state_seen":
            if self._paused_marker in line:
                self._state_pending = None
                return {"type": "state_change", "new_state": "PAUSED"}
            if self._streaming_marker in line:
                self._state_pending = None
                return {"type": "state_change", "new_state": "STREAMING"}
        # Re-arm line (spec): "Connected: false" flips the GATT one-shot
        # back to armed in the monitor.
        if self._connected_false_marker and self._connected_false_marker in line:
            return {"type": "connected_false"}
        if self._ready_marker in line:
            return {"type": "props_read"}
        if self._re_ready.search(line):
            return {"type": "ready"}

        # Check stats before critical to avoid false positives on stats lines
        if self._ring_marker in line:
            m = self._re_ring.search(line)
            if m:
                try:
                    vals = [int(v) for v in m.groups()[:8]]
                except (TypeError, ValueError):
                    if self._logger is not None:
                        self._logger.warning('Malformed ASHA statistics captures; frame ignored')
                    return None  # never reinterpret malformed stats as critical

                stats = dict(zip(_STATS_KEYS, vals))
                return {"type": "stats", "data": stats}

        if self._remove_marker in line:
            m = self._re_remove.search(line)
            return {"type": "remove", "name": m.group(1).strip() if m and m.group(1) is not None else ""}

        # Critical is checked last to avoid shadowing more specific patterns
        if self._re_crit.search(line):
            return {"type": "critical"}

        return None
