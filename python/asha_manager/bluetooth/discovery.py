"""Worker-driven discovery ownership; signals only invalidate observations."""
import threading
from .startup import adapter_ready


class DiscoverySession:
    def __init__(self, read_properties, start, stop, logger, is_in_progress=None,
                 verify_stopped_signal=False):
        self.read_properties = read_properties
        self.start_method = start
        self.stop_method = stop
        self.logger = logger
        # Classifies a StartDiscovery failure as "BlueZ still holds a discovery
        # session for this client" (DBUS.DISCOVERY_IN_PROGRESS_ERRORS). BlueZ
        # allows one session per client and keeps it across adapter power-off,
        # so repeating StartDiscovery can never succeed until it is stopped.
        # Direct construction without a classifier never matches.
        self.is_in_progress = is_in_progress or (lambda exc: False)
        # DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL: see discovering_stopped().
        # Direct construction keeps the plain release.
        self.verify_stopped_signal = bool(verify_stopped_signal)
        self.lock = threading.Lock()
        self.wanted = False
        self.owned = False
        self.generation = 0
        self.needs_release = False
        self.last_note = None

    def _note(self, text):
        if text != self.last_note:
            self.logger.info("[BT-DISCOVERY] %s", text)
            self.last_note = text

    def invalidate(self, release=False):
        # Called on GLib, never perform a blocking D-Bus call here.
        with self.lock:
            self.needs_release = (self.needs_release or self.owned) if release else False
            self.owned = False
            self.generation += 1

    def discovering_stopped(self):
        # Called on GLib for Adapter1 Discovering=false (or invalidated);
        # never perform a blocking D-Bus call here.
        if not self.verify_stopped_signal:
            self.invalidate(release=True)
            return
        # BlueZ also emits Discovering=false for our own StopDiscovery during a
        # release, dispatched only after the following StartDiscovery already
        # succeeded; releasing on it would restart discovery on every poll.
        # Keep the state: ensure() reads Discovering on the next poll and
        # releases (StopDiscovery then StartDiscovery) only if it is still false.
        self.logger.debug("[BT-DISCOVERY] Discovering=false signal; next scanner poll "
                          "checks the adapter Discovering property before releasing")

    def request(self):
        with self.lock:
            self.wanted = True
        return self.ensure()

    def ensure(self):
        # Called only on the existing D-Bus worker. No new polling thread.
        with self.lock:
            if not self.wanted:
                return False
            generation = self.generation
        try:
            props = self.read_properties()
            if not adapter_ready(props):
                # Keep a pending release: BlueZ keeps this client's discovery
                # session while the adapter is off, so it must be stopped
                # before discovery is started again.
                self.invalidate(release=True)
                self._note("waiting for adapter: Powered=%s PowerState=%s; no discovery/Connect dispatch" %
                           (props.get("Powered", "unknown"), props.get("PowerState", "unknown")))
                return False
            with self.lock:
                if not self.wanted or generation != self.generation:
                    return False
                if self.owned and bool(props.get("Discovering", False)):
                    return True
                release = self.owned or self.needs_release
                self.owned = False
                self.needs_release = False
            if release:
                # Reset only our previously acquired session before reacquiring.
                # A transient global Discovering=false is not proof its client
                # record vanished; avoid an endless duplicate/InProgress loop.
                self.stop_method()
            # Global Discovering=true never establishes OUR ownership.
            self.start_method()
            with self.lock:
                abandoned = not self.wanted or generation != self.generation
                if not abandoned:
                    self.owned = True
            if abandoned:
                # We received success but the adapter generation changed in
                # flight. Release our possible session before retrying; never
                # let an orphaned successful request cause permanent InProgress.
                try:
                    self.stop_method()
                except Exception:
                    pass
                return False
            self._note("OWNED: StartDiscovery succeeded on manager connection")
            return True
        except Exception as exc:
            if self.is_in_progress(exc):
                # Our session is still registered in BlueZ although we no
                # longer track it: release it (StopDiscovery) and start again
                # on the next scanner poll.
                with self.lock:
                    self.owned = False
                    self.needs_release = True
                    self.generation += 1
                self._note("discovery session still registered in BlueZ; next scanner poll sends "
                           f"StopDiscovery then StartDiscovery: {exc}")
                return False
            self.invalidate()
            self._note(f"discovery unavailable; will retry on next scanner poll: {exc}")
            return False

    def stop(self):
        # Scanner stops/joins before this is queued on the same worker.
        with self.lock:
            owned = self.owned
            self.wanted = False
            owned = owned or self.needs_release
            self.owned = False
            self.needs_release = False
            self.generation += 1
        if owned:
            try:
                self.stop_method()
            except Exception as exc:
                self.logger.debug("Discovery release failed: %s", exc)
        self._note("STOPPED: manager discovery intent cleared")

