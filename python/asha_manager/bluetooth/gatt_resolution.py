"""GTK-only connection-scoped characteristic resolution.

No bus, worker, timer, configuration loader or write retry lives here. BlueZ
notifications drive this state machine; the backend injects its existing bounded
async snapshot transport and its existing characteristic ownership resolver.
"""
import threading


class ConnectionGattCache:
    def __init__(self, uuids, snapshot, resolve, device_iface, logger):
        self._uuids = tuple(dict.fromkeys(str(u).strip().lower() for u in uuids))
        self._snapshot = snapshot
        self._resolve = resolve
        self._device_iface = device_iface
        self._logger = logger
        self._lock = threading.RLock()
        self._serial = 0
        self._epoch = 0
        self._versions = {}
        self._devices = {}
        self._closed = False

    def _advance(self, path):
        self._serial += 1
        self._versions[path] = self._serial
        state = self._devices.get(path)
        if state is not None:
            state['generation'] = self._serial
            state['paths'] = {}
            state['pending'] = False
        return self._serial

    def reset(self, close=False):
        with self._lock:
            self._epoch += 1
            self._devices.clear()
            self._versions.clear()
            self._closed = close

    def prime(self):
        """Observe already-connected devices after subscription/reinitialization.

        Snapshot values for a device touched by a newer signal are ignored.
        Each accepted device then gets its own generation-checked resolution.
        """
        with self._lock:
            if self._closed:
                return
            epoch, versions = self._epoch, dict(self._versions)
        def done(objects=None, exc=None):
            if exc is not None or not isinstance(objects, dict):
                self._logger.debug('GTK GATT initial snapshot unavailable: %s', exc)
                return
            requests = []
            with self._lock:
                if self._closed or epoch != self._epoch:
                    return
                for path, interfaces in objects.items():
                    path = str(path)
                    props = interfaces.get(self._device_iface)
                    if props is None or self._versions.get(path) != versions.get(path):
                        continue
                    self._devices[path] = {'properties': dict(props), 'paths': {}, 'pending': False}
                    self._advance(path)
                    request = self._prepare(path)
                    if request:
                        requests.append(request)
            for request in requests:
                self._request(*request)
        self._submit(done)

    def _submit(self, done):
        try:
            self._snapshot(done)
        except Exception as exc:
            done(None, exc)

    def observe_device(self, path, changed, invalidated=(), added=False):
        """Connected alone does not authorize caching: the reply must be ready."""
        path = str(path)
        relevant = {'Address', 'Connected', 'ServicesResolved'}
        if not added and not (relevant.intersection(changed) or relevant.intersection(invalidated)):
            return
        with self._lock:
            if self._closed:
                return
            state = self._devices.get(path)
            if state is None or added:
                state = {'properties': {}, 'paths': {}, 'pending': False}
                self._devices[path] = state
            props = state['properties']
            # Every relevant transition invalidates older async observations.
            self._advance(path)
            for key in invalidated:
                props.pop(str(key), None)
            # A new connection cannot inherit the previous one's readiness.
            if 'Connected' in changed and bool(changed['Connected']) != bool(props.get('Connected')):
                props.pop('ServicesResolved', None)
            props.update(changed)
            if 'Connected' in changed and not changed['Connected']:
                props['ServicesResolved'] = False
            request = self._prepare(path)
        if request:
            self._request(*request)

    def _prepare(self, path):
        state = self._devices[path]
        props = state['properties']
        # Unknown properties can be observed by a bounded async snapshot, but
        # known disconnection/unready services cannot produce a cache entry.
        if (state['pending'] or props.get('Connected') == False
                or props.get('ServicesResolved') == False):
            return None
        state['pending'] = True
        return path, self._epoch, state['generation']

    def _request(self, path, epoch, generation):
        def done(objects=None, exc=None):
            # Compute outside the lock: a disconnect/reconnect may occur even
            # during resolution. Validate the token again before installation.
            with self._lock:
                if not self._current(path, epoch, generation):
                    return
            props = (objects.get(path, {}).get(self._device_iface, {})
                     if isinstance(objects, dict) else {})
            paths = {}
            if exc is None and props.get('Connected') and props.get('ServicesResolved') and props.get('Address'):
                try:
                    for uuid in self._uuids:
                        found = self._resolve(objects, path, uuid)
                        if found:
                            paths[uuid] = found
                except Exception as error:
                    exc = error
                    paths = {}
            with self._lock:
                if not self._current(path, epoch, generation):
                    return
                state = self._devices[path]
                state['pending'] = False
                state['paths'] = paths
                if exc is None:
                    state['properties'] = dict(props)
            if exc is not None:
                self._logger.debug('GTK GATT resolution failed for %s: %s', path, exc)
        self._submit(done)

    def _current(self, path, epoch, generation):
        state = self._devices.get(path)
        return (not self._closed and epoch == self._epoch and state is not None
                and state['generation'] == generation)

    def object_changed(self, path, removed=False, device=False):
        """Invalidate a device or its GATT subtree; additions permit resolution.

        Removal never falls back to an older path or starts a write. A later
        addition/readiness transition may schedule a new resolution.
        """
        path = str(path)
        requests = []
        with self._lock:
            if self._closed:
                return
            if device and removed:
                self._advance(path)  # tombstone rejects an older prime snapshot
                self._devices.pop(path, None)
                return
            for owner in tuple(self._devices):
                if path == owner or path.startswith(owner + '/'):
                    self._advance(owner)
                    if not removed:
                        request = self._prepare(owner)
                        if request:
                            requests.append(request)
        for request in requests:
            self._request(*request)

    def lookup(self, address, uuid, bound=None):
        """Admit a write using ready current state, never resolve on a miss.

        Return a lease (device, epoch, generation, characteristic) for immediate
        validation by the backend. An in-flight write cannot be remotely undone
        if a disconnect arrives after admission; it is never retried here.
        """
        key = str(address).strip().lower()
        uuid = str(uuid).strip().lower()
        with self._lock:
            if self._closed:
                return None
            owner = next((p for p, s in self._devices.items()
                          if str(s['properties'].get('Address', '')).strip().lower() == key), None)
            if owner is None:
                owner = bound
            state = self._devices.get(owner)
            if state is None:
                return None
            props = state['properties']
            char = state['paths'].get(uuid)
            if not char or not props.get('Connected') or not props.get('ServicesResolved'):
                return None
            return owner, self._epoch, state['generation'], char

    def valid(self, lease):
        path, epoch, generation, char = lease
        with self._lock:
            return (self._current(path, epoch, generation)
                    and char in self._devices[path]['paths'].values())

    def invalidate_lease(self, lease):
        path, epoch, generation, _ = lease
        with self._lock:
            if self._current(path, epoch, generation):
                self._advance(path)

