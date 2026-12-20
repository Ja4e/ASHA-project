import sys
import threading
from collections import deque
from collections.abc import Callable

from .events import Event


class EventBus:
    """Thread-safe event bus with per-thread re-entrancy protection.

    Listeners are invoked synchronously in the publisher's thread.
    Re-entrant publishes (a listener calling publish from the SAME thread)
    are queued and dispatched after the current publish completes, preventing
    unbounded recursion. Cross-thread publishes remain fully synchronous
    and independent - each thread has its own queue.
    """

    def __init__(self, logger=None):
        self._listeners: dict[str, list[Callable]] = {}
        self._lock = threading.Lock()
        self._logger = logger
        # Per-thread state (depth + queue) instead of shared global state.
        # This prevents same-thread recursive re-entry without serializing
        # unrelated cross-thread publishes, and ensures each thread drains
        # only its own nested events.
        self._local = threading.local()

    def _get_depth(self) -> int:
        return getattr(self._local, "publish_depth", 0)

    def _set_depth(self, value: int):
        self._local.publish_depth = value

    def _get_queue(self):
        q = getattr(self._local, "pending_queue", None)
        if q is None:
            q = deque()
            self._local.pending_queue = q
        return q

    def subscribe(self, event: str, callback: Callable):
        """Subscribe to an event. Returns an unsubscribe function."""
        with self._lock:
            self._listeners.setdefault(event, []).append(callback)

        def _unsubscribe():
            self.unsubscribe(event, callback)

        return _unsubscribe

    def unsubscribe(self, event: str, callback: Callable):
        """Remove a specific callback from an event."""
        with self._lock:
            listeners = self._listeners.get(event, [])
            try:
                listeners.remove(callback)
            except ValueError:
                return
            if not listeners:
                self._listeners.pop(event, None)

    def publish(self, event, *args, **kwargs):
        # Accept both a string event name + args, or a typed Event instance
        if isinstance(event, Event):
            name = event.name
            payload = (event,)
        else:
            name = event
            payload = args

        with self._lock:
            listeners = self._listeners.get(name, [])[:]

        # Per-thread re-entrancy guard.
        # Only queue if THIS thread is already inside a publish().
        # Other threads calling publish() remain fully synchronous.
        if self._get_depth() > 0:
            self._get_queue().append((name, listeners, payload, kwargs))
            return
        self._set_depth(self._get_depth() + 1)

        try:
            self._dispatch(name, listeners, payload, kwargs)
            # Drain any queued publishes from nested listener calls in THIS thread
            while True:
                q = self._get_queue()
                if not q:
                    break
                queued = q.popleft()
                self._dispatch(*queued)
        finally:
            self._set_depth(self._get_depth() - 1)

    def _dispatch(self, name: str, listeners: list[Callable], payload: tuple, kwargs: dict):
        for cb in listeners:
            try:
                cb(*payload, **kwargs)
            except Exception as e:
                if self._logger:
                    self._logger.exception(f"Error handling event {name}")
                else:
                    print(f"Error handling event {name}: {e}", file=sys.stderr)
