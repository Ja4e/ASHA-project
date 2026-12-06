"""Session-owned mutable configuration wrapper."""
from ..config.defaults import DEFAULTS
import copy
import json
import os
import threading
from typing import Any

from .loader import ConfigResolver, _COERCE_FAILED, _independent
from .catalog import configuration_source_keys
from .keymap import canonical_name, is_registered, registered_id, set_path, spellings, write_canonical


class SessionConfig:
    """Thread-safe mutable configuration for the application session.

    Reads delegate to the underlying ConfigResolver (env/CLI/file/default
    precedence).  Writes are stored in an in-memory overlay that takes
    precedence over all other sources.  The overlay is session-scoped:
    it is lost when the process exits unless explicitly saved to disk.
    """

    def __init__(self, resolver: ConfigResolver, logger=None):
        self._resolver = resolver
        self.logger = logger
        self._overlay: dict[str, Any] = {}
        self._lock = threading.RLock()

    # -- read delegation --

    def get(self, key: str, type_hint=str, default=None,
            cli_key: str | None = None, env_key: str | None = None):
        """Read a config value, respecting session overlay first."""
        key = registered_id(key)
        with self._lock:
            for source in configuration_source_keys(key):
                if source in self._overlay:
                    raw = self._overlay[source]
                    result = self._resolver._coerce_key(key, raw, type_hint)
                    if result is not _COERCE_FAILED:
                        return _independent(result)
                    return _independent(default)
        return self._resolver.get(key, type_hint, default,
                                  cli_key=cli_key, env_key=env_key)

    def get_raw(self, key: str, cli_key: str | None = None,
                env_key: str | None = None) -> Any:
        """Return raw resolved value before coercion, with overlay precedence."""
        key = registered_id(key)
        with self._lock:
            for source in configuration_source_keys(key):
                if source in self._overlay:
                    return self._overlay[source]
        return self._resolver.get_raw(key, cli_key=cli_key, env_key=env_key)

    def get_environment(self, name: str):
        return self._resolver.get_environment(name)

    def get_cv(self, key: str, type_hint=str, default=None,
               cli_key: str | None = None, env_key: str | None = None):
        """Return a ConfigValue wrapper for random:/static: syntax."""
        from .loader import ConfigValue
        return ConfigValue(self.get(key, type_hint, default,
                                    cli_key=cli_key, env_key=env_key))

    # -- write (session-scoped) --

    def _overlay_entry_problem(self, key: str, value: Any) -> str | None:
        """Return a human-readable reason when an overlay entry must not be
        persisted, or None when the entry is a valid write.

        MAINT-026: a value that cannot be coerced to the key's registered
        type -- or a key the registry does not know -- used to be stored
        and persisted silently; reads fell back to the caller default
        without any signal, and ``save()`` wrote the entry into the user's
        config.json (surfacing later as an unknown-key warning).  The
        write itself stays accepted (reads keep today's fallback
        semantics); the entry is merely barred from persistence.
        """
        default = self._resolver._nested_get(self._resolver._defaults, key)
        if default is None and self._resolver.get_raw(key) is None:
            return 'unregistered key'
        result = self._resolver._coerce_key(key, value, type(default))
        if result is _COERCE_FAILED:
            return f'value is not coercible to {type(default).__name__}'
        return None

    def set(self, key: str, value: Any) -> tuple[Any, Any]:
        """Set a session-scoped config value.  Returns (old_raw, new_value).

        The write is always accepted (historical contract: an invalid
        value stays inert because reads fall back to the caller default),
        but an invalid value or an unregistered key is logged here with
        the key and value, and ``save()`` refuses to persist it.
        """
        key = registered_id(key)   # either spelling addresses the same overlay entry
        with self._lock:
            old_raw = self.get_raw(key)
            self._overlay[key] = value
            problem = self._overlay_entry_problem(key, value)
            if problem and self.logger:
                self.logger.warning(
                    "Session config write %s=%r is invalid (%s); kept in the "
                    "session overlay, reads fall back to the configured "
                    "default, and it will not be persisted",
                    key, value, problem)
            return old_raw, value

    def is_set_in_session(self, key: str) -> bool:
        key = registered_id(key)
        with self._lock:
            return any(source in self._overlay for source in configuration_source_keys(key))

    def get_session_overlay(self) -> dict[str, Any]:
        with self._lock:
            return dict(self._overlay)

    # -- persistence (separate from runtime) --

    def save(self, config_path: str | None = None, tmp_suffix: str = ".tmp"):
        """Write session overlay merged with on-disk config to disk."""
        if config_path is None:
            config_path = os.path.expanduser(
                self.get("APP.CONFIG_PATH", str,
                         DEFAULTS['APP']['CONFIG_PATH'])
            )
        # APP.CONFIG_ENCODING, validated like the latency saver.
        from .settings import _check_text_codec
        encoding = _check_text_codec('APP.CONFIG_ENCODING', self.get(
            "APP.CONFIG_ENCODING", str, DEFAULTS['APP']['CONFIG_ENCODING']))
        config_dir = os.path.dirname(config_path)
        if config_dir:
            os.makedirs(config_dir, exist_ok=True)

        with self._lock:
            # Invalid or unregistered overlay entries stay in
            # the session overlay (reads keep their fallback semantics)
            # but must not silently contaminate the persisted config.
            overlay = {}
            skipped = []
            for key, value in self._overlay.items():
                problem = self._overlay_entry_problem(key, value)
                if problem:
                    skipped.append((key, problem))
                else:
                    overlay[key] = value
        if skipped and self.logger:
            self.logger.warning(
                "Session config save not persisting %d invalid overlay "
                "entr%s: %s",
                len(skipped), 'y' if len(skipped) == 1 else 'ies',
                ', '.join(f'{key} ({problem})' for key, problem in skipped))

        existing: dict = {}
        if os.path.isfile(config_path):
            # Never replace a config file that could not be read as a JSON
            # object: the merge below would write the session overlay over the
            # user's whole file.  (Same rule as the latency saver; an empty
            # file starts fresh, a read error propagates.)
            with open(config_path, "r", encoding=encoding) as f:
                raw = f.read()
            try:
                existing = json.loads(raw) if raw.strip() else {}
            except json.JSONDecodeError as exc:
                raise ValueError(
                    f"Config {config_path} is not valid JSON ({exc}); "
                    "not overwriting it") from exc
            if not isinstance(existing, dict):
                raise ValueError(
                    f"Config {config_path} is not a JSON object; not overwriting it")

        merged = copy.deepcopy(existing)
        written = set()
        for dotted_key, value in overlay.items():
            if is_registered(dotted_key):
                # One write per setting, with the value get() would return: among the overlay entries
                # that address the same setting (registered id and its alias ids) the first in source
                # order wins, whatever order they were set in. The canonical hierarchical path is written
                # and the older spellings are removed in the same write, so a saved value is never
                # shadowed by (or conflicting with) them.
                canonical = canonical_name(dotted_key)
                if canonical in written:
                    continue
                written.add(canonical)
                winner = next(name for name in spellings(dotted_key) if name in overlay)
                write_canonical(merged, dotted_key, overlay[winner])
            else:
                set_path(merged, dotted_key, value)

        tmp_path = config_path + tmp_suffix
        with open(tmp_path, "w", encoding=encoding) as f:
            json.dump(merged, f,
                      indent=self.get("APP.JSON_INDENT", int, DEFAULTS['APP']['JSON_INDENT']))
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_path, config_path)

        if self.logger:
            self.logger.config(
                "Persisted %d session config keys to %s",
                len(overlay), config_path)

    def validate_key(self, key: str) -> bool:
        key = registered_id(key)
        return (self._resolver.get_raw(key) is not None or
                self._resolver._nested_get(self._resolver._defaults, key)
                is not None)

    def __getattr__(self, name: str):
        return getattr(self._resolver, name)
