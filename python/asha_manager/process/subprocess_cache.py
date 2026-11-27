import logging
import math
import os
import re
import subprocess
import threading
import time
import weakref
from collections import OrderedDict

# Compatibility import: existing direct callers keep the same class name/API.
from ..config.settings import CmdSettings
from . import helper_text


class _CacheState:
    def __init__(self):
        self.entries = OrderedDict()
        self.inflight = {}
        self.lock = threading.Lock()


# Identity-scoped ownership prevents policies/sessions from sharing results.
# Values deliberately do not retain their weak settings keys.
_CMD_CACHES = weakref.WeakKeyDictionary()
_CMD_LOCK = threading.Lock()
_DEFAULT_CMD_SETTINGS = CmdSettings()
logger = logging.getLogger(__name__)


def _seconds(value, name):
    try:
        valid = (not isinstance(value, bool) and isinstance(value, (int, float))
                 and math.isfinite(value) and value >= 0)
    except OverflowError:
        valid = False
    if not valid:
        raise ValueError(f'{name} requires finite nonnegative seconds')
    return value


def cached_cmd(
    cmd: list[str],
    ttl: float | None = None,
    timeout: float | None = None,
    cmd_settings: "CmdSettings" = None,
    *,
    require_success: bool = False,
) -> str | None:
    """Run at most once, or reuse a successful owner-scoped cached result.

    TTL is the caller's allowed result age. Zero bypasses reuse and storage.
    A fresh attempt invalidates that key's old result; only its latest-started
    in-flight attempt can publish. No lock is held across subprocess execution.
    Timeout/exception returns None without retry; nonzero exit output is returned
    for existing caller diagnostics, but never cached as success. With
    require_success=True a nonzero exit also returns None, for callers that must
    tell a failed command from its (possibly empty) output.
    """
    if type(require_success) is not bool:
        raise TypeError('require_success must be a boolean')
    settings = _DEFAULT_CMD_SETTINGS if cmd_settings is None else cmd_settings
    if not isinstance(settings, CmdSettings):
        raise TypeError('cmd_settings must be a validated CmdSettings snapshot')
    ttl = _seconds(settings.default_ttl if ttl is None else ttl, 'ttl')
    timeout = _seconds(settings.default_timeout if timeout is None else timeout, 'timeout')
    source = (cmd,) if isinstance(cmd, (str, bytes, os.PathLike)) else cmd
    argv = tuple(os.fsdecode(arg) for arg in source)
    if not argv or not argv[0] or any('\0' in arg for arg in argv):
        raise ValueError('command requires nonempty argv without NUL')
    with _CMD_LOCK:
        state = _CMD_CACHES.get(settings)
        if state is None:
            state = _CacheState()
            _CMD_CACHES[settings] = state
    with state.lock:
        entry = state.entries.get(argv)
        if ttl > 0 and entry is not None and time.monotonic() - entry[0] < ttl:
            state.entries.move_to_end(argv)
            return entry[1]
        state.entries.pop(argv, None)
        token = object()
        state.inflight[argv] = token
    successful = False
    out = None
    try:
        res = subprocess.run(argv, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT if settings.merge_stderr else subprocess.DEVNULL,
                             text=True, check=False, timeout=timeout,
                             **helper_text.current().popen_kwargs())
        out = res.stdout.strip()
        successful = res.returncode == 0
        if not successful:
            logger.warning("cmd '%s' failed with code %d: %s", " ".join(argv), res.returncode,
                           out[:settings.error_preview_chars])
            if require_success:
                return None
        return out
    except Exception as exc:
        logger.warning("cmd '%s' raised exception: %s", " ".join(argv), exc)
        return None
    finally:
        with state.lock:
            if state.inflight.get(argv) is token:
                del state.inflight[argv]
                if successful and ttl > 0:
                    state.entries[argv] = (time.monotonic(), out)
                    state.entries.move_to_end(argv)
                    while len(state.entries) > settings.cache_max_size:
                        state.entries.popitem(last=False)


_RE_PACTL_MODULE_ID = re.compile(r"^\d+$")


def parse_pactl_module_id(raw: str | None) -> str | None:
    if raw is None:
        return None
    candidate = raw.strip()
    if not _RE_PACTL_MODULE_ID.match(candidate):
        return None
    return candidate
