from .settings import LatencyPersistenceSettings
import fcntl
import json
import os
import stat
import threading
import time


def save_latencies_to_config(config, logger, lat1, lat2):
    settings = LatencyPersistenceSettings.from_config(config)
    if not settings.enabled:
        return False
    # Write THROUGH a symlinked config (dotfile-managed setups): os.replace()
    # on the link itself would swap the link for a regular file and leave the
    # real file stale.  Temp file and lock sit beside the real file so the
    # replace stays atomic and every path to the file shares one lock.
    config_path = os.path.realpath(settings.config_path)
    tmp_path = config_path + settings.tmp_suffix
    lock_path = config_path + ".lock"
    # Ensure config directory exists (fresh install)
    config_dir = os.path.dirname(config_path)
    if config_dir:
        try:
            os.makedirs(config_dir, exist_ok=True)
        except Exception:
            pass
    lf = None
    try:
        use_lock = settings.config_lock
        if use_lock:
            lf = open(lock_path, "w", encoding=settings.config_encoding)
        try:
            if lf is not None:
                fcntl.flock(lf, fcntl.LOCK_EX)
            # Only a missing or empty file starts fresh. Content that is not a
            # JSON object (with an object AUDIO section) is left untouched.
            try:
                with open(config_path, "r", encoding=settings.config_encoding) as f:
                    raw = f.read()
                cfg = json.loads(raw) if raw.strip() else {}
            except FileNotFoundError:
                cfg = {}
            except json.JSONDecodeError as exc:
                logger.error("Config %s is not valid JSON (%s); latencies not saved, file left unchanged",
                             config_path, exc)
                return False
            if not isinstance(cfg, dict) or not isinstance(cfg.get("AUDIO", {}), dict):
                logger.error("Config %s is not an object / AUDIO is not an object; file left unchanged",
                             config_path)
                return False
            if not isinstance(cfg.get("AUDIO", {}).get("LATENCY", {}), dict):
                logger.error("Config %s: AUDIO.LATENCY is not an object; file left unchanged", config_path)
                return False
            # Persist at the canonical hierarchical path; the older AUDIO.LAT1/LAT2 location is removed
            # in the same atomic write so the saved value can never be shadowed by or conflict with it.
            from .keymap import write_canonical
            write_canonical(cfg, "AUDIO.LAT1", lat1)
            write_canonical(cfg, "AUDIO.LAT2", lat2)
            # The replacement keeps the user's file mode (and owner, when the
            # process may chown): a 0600 config must not silently become
            # world-readable, nor a root-run save leave a user-owned file
            # root-owned.
            try:
                existing = os.stat(config_path)
            except OSError:
                existing = None
            with open(tmp_path, "w", encoding=settings.config_encoding) as f:
                if existing is not None:
                    os.fchmod(f.fileno(), stat.S_IMODE(existing.st_mode))
                    try:
                        os.fchown(f.fileno(), existing.st_uid, existing.st_gid)
                    except OSError:
                        pass
                json.dump(cfg, f, indent=settings.json_indent)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp_path, config_path)
            # fsync directory to ensure durability
            try:
                dir_name = os.path.dirname(config_path)
                if dir_name:
                    dir_fd = os.open(dir_name, os.O_DIRECTORY)
                    try:
                        os.fsync(dir_fd)
                    finally:
                        os.close(dir_fd)
            except Exception:
                pass
            logger.config("Config saved: lat1=%d, lat2=%d", lat1, lat2)
            return True
        finally:
            try:
                if lf is not None:
                    fcntl.flock(lf, fcntl.LOCK_UN)
            except Exception:
                pass
            try:
                if lf is not None:
                    lf.close()
            except Exception:
                pass
    except Exception as e:
        logger.error("Failed to save config: %s", e, exc_info=True)
        return False


def load_latencies_from_config(config, logger):
    settings = LatencyPersistenceSettings.from_config(config)
    if not settings.enabled:
        return None, None
    config_path = settings.config_path
    try:
        with open(config_path, "r", encoding=settings.config_encoding) as f:
            cfg = json.load(f)
        from .keymap import canonical_name
        def _stored(setting):
            # canonical hierarchical path first (it wins), then the older AUDIO.LATn location
            node = cfg
            for part in canonical_name(setting).split("."):
                node = node.get(part) if isinstance(node, dict) else None
            if node is not None:
                return node
            return cfg.get("AUDIO", {}).get(setting.split(".")[1])
        lat1 = _stored("AUDIO.LAT1")
        lat2 = _stored("AUDIO.LAT2")
        if lat1 is not None and lat2 is not None:
            return lat1, lat2
    except Exception as e:
        logger.debug("Could not load config: %s", e)
    return None, None

class LatencyConfigSaver:
    """Session-local throttle for recurring automatic JSON saves only.

    No timer, no extra persistence channel. Shutdown's direct final save is
    intentionally unthrottled. Failed/disabled saves never consume cooldown.
    Lock-state/volume writes and ASHA process persistence are unaffected.
    """
    def __init__(self, config, logger, runtime):
        self._settings = LatencyPersistenceSettings.from_config(config)
        self.config, self.logger, self.runtime = config, logger, runtime
        self._last_saved = None
        self._lock = threading.Lock()

    def flush(self):
        """Explicit user save: never suppress Apply/Reset behind cooldown."""
        return self(force=True)

    def __call__(self, force=False):
        with self._lock:
            now = time.monotonic()
            cooldown = self._settings.cooldown
            if not force and self._last_saved is not None and now - self._last_saved < cooldown:
                return False
            if save_latencies_to_config(self._settings, self.logger, *self.runtime.get_latencies()):
                self._last_saved = time.monotonic()
                return True
            return False

