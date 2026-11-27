"""MAINT-003: superseded reconnect workers must not touch the newer
generation's outcome.

Two event-synchronized scenarios, each deterministic (Events + bounded
joins; no scheduler-timing sleeps):

* **Stale success** -- generation A is inside its attempt when generation B
  supersedes it (real ``start()`` bump + stop-event swap).  A's attempt then
  returns success: A must NOT register the device, write the GATT volume,
  publish reconnect events, mutate volume bookkeeping -- and, because its
  ``finally`` used to release the slot generation-blind, must NOT consume
  B's pending reservation.
* **Stale give-up** -- same supersession, but A exhausts its attempt
  (returns False, loop exits on the set stop event): A must NOT release
  B's reservation or corrupt capacity accounting while B is still in
  flight.

Both scenarios also assert the active generation still completes normally
after the stale worker is gone (registration, reservation consumption,
events), and the negative controls pin that a CURRENT generation's give-up
still releases its reservation and a current success still consumes it --
the fix must not change active-generation behaviour.

The stale-success test fails on the pre-fix implementation (the worker
registered the device and published events); the stale-give-up test fails
on both the pre-fix implementation AND on the naive "generation check on
the success path only" variant (whose generation-blind ``finally`` would
delete the newer reservation).  Workers are driven on test-owned threads
via ``_worker`` (the established convention in test_reconnect_backoff_profile),
with the supersession performed by the real ``start()``.
"""
import threading
from unittest.mock import Mock, patch

import pytest

from asha_manager.process.device_manager import DeviceManager
from test_configuration_rewiring import config
from test_reconnect_backoff_profile import make as make_manager

MAC = 'AA:BB:CC:DD:EE:01'


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def make_owned_manager():
    """Manager with fast backoff plus a REAL DeviceManager so capacity
    accounting (pending reservations, counts) is observable."""
    _cfg, settings, manager = make_manager({
        'SECONDARY_INITIAL_DELAY': 0.01,     # first attempt promptly
        'SECONDARY_MAX_ATTEMPTS': 5,
        'SECONDARY_RETRY_ATTEMPTS': 2,
    })
    lock_manager = Mock()
    lock_manager.get_volume.return_value = None
    dm = DeviceManager(config(), Mock(), lock_manager, Mock())
    manager.device_manager = dm
    manager.event_bus = Mock()
    manager.backend = Mock()
    return manager, dm


def spawn_worker(manager, mac, name, stop, gen):
    thread = threading.Thread(target=manager._worker, args=(mac, name, stop, gen),
                              name=f'reconnect-worker-gen{gen}', daemon=True)
    thread.start()
    return thread


def gate_attempt(manager, steps):
    """Replace _reconnect_attempt with an event-synchronized double.

    ``steps`` is a list of ``(entered, gate, outcome)`` consumed in call
    order; each call sets its ``entered`` event and blocks on its ``gate``.
    Call order is deterministic because the caller waits for each worker's
    ``entered`` event before creating the next.
    """
    lock = threading.Lock()
    order = [0]

    def attempt(mac, retries):
        with lock:
            entered, gate, outcome = steps[order[0]]
            order[0] += 1
        entered.set()
        assert gate.wait(5), 'test gate never opened'
        return outcome

    manager._reconnect_attempt = attempt


def wait_until(predicate, timeout=5.0):
    import time as _time
    end = _time.monotonic() + timeout
    while _time.monotonic() < end:
        if predicate():
            return True
        _time.sleep(0.005)
    return predicate()


def test_stale_success_registers_nothing_and_keeps_newer_reservation():
    manager, dm = make_owned_manager()
    entered_a, gate_a = threading.Event(), threading.Event()
    entered_b, gate_b = threading.Event(), threading.Event()
    gate_attempt(manager, [(entered_a, gate_a, True), (entered_b, gate_b, True)])
    published = threading.Event()
    manager.event_bus.publish.side_effect = lambda event: published.set()

    # Generation A: bookkeeping exactly as start() installs it.
    stop_a = threading.Event()
    with manager._lock:
        manager._worker_gens[MAC] = 1
        manager._stop_events[MAC] = stop_a
    thread_a = spawn_worker(manager, MAC, 'Dev', stop_a, 1)
    assert dm._pending_macs == {MAC: 'secondary'}, 'A owns the reservation'
    assert entered_a.wait(5), 'A never reached its attempt'

    # Supersession through the REAL start(): bumps the generation, sets
    # A's stop event, installs B's.
    manager.start(MAC, 'Dev')
    gen_b = manager._worker_gens[MAC]
    assert gen_b == 2 and stop_a.is_set()
    stop_b = manager._stop_events[MAC]
    thread_b = spawn_worker(manager, MAC, 'Dev', stop_b, gen_b)
    assert entered_b.wait(5), 'B never reached its attempt'
    assert dm._pending_macs == {MAC: 'secondary'}, 'idempotent re-reserve'

    # A's attempt returns success AFTER it has become stale.
    gate_a.set()
    thread_a.join(5)
    assert not thread_a.is_alive(), 'stale worker did not exit'

    # A must not register the device, write GATT volume, publish events,
    # or touch volume bookkeeping...
    assert not dm.is_connected(MAC), 'stale worker registered the device'
    manager.backend.write_characteristic.assert_not_called()
    manager.event_bus.publish.assert_not_called()
    assert dm._volumes == {}
    # ...and must not release the newer generation's reservation.
    assert dm._pending_macs == {MAC: 'secondary'}, 'B lost its reservation'

    # The active generation completes normally.
    gate_b.set()
    assert published.wait(5), 'current worker never published'
    assert dm.is_connected(MAC)
    assert dm._pending_macs == {}, 'success consumes the reservation'
    thread_b.join(5)
    assert not thread_b.is_alive()


def test_stale_give_up_does_not_release_the_newer_reservation():
    manager, dm = make_owned_manager()
    entered_a, gate_a = threading.Event(), threading.Event()
    entered_b, gate_b = threading.Event(), threading.Event()
    # A's attempt fails; B's succeeds.
    gate_attempt(manager, [(entered_a, gate_a, False), (entered_b, gate_b, True)])

    stop_a = threading.Event()
    with manager._lock:
        manager._worker_gens[MAC] = 1
        manager._stop_events[MAC] = stop_a
    thread_a = spawn_worker(manager, MAC, 'Dev', stop_a, 1)
    assert dm._pending_macs == {MAC: 'secondary'}
    assert entered_a.wait(5)

    manager.start(MAC, 'Dev')
    gen_b = manager._worker_gens[MAC]
    stop_b = manager._stop_events[MAC]
    thread_b = spawn_worker(manager, MAC, 'Dev', stop_b, gen_b)
    assert entered_b.wait(5), 'B never reached its attempt'

    # A exhausts its attempt and gives up while B is still in flight.
    gate_a.set()
    thread_a.join(5)
    assert not thread_a.is_alive()

    # B's reservation must survive A's exit; capacity accounting intact.
    assert dm._pending_macs == {MAC: 'secondary'}, \
        'stale give-up deleted the newer generation reservation'
    assert dm.total() == 0 and dm.secondary_count() == 0

    # B still completes and consumes the reservation.
    gate_b.set()
    assert wait_until(lambda: dm.is_connected(MAC))
    assert dm._pending_macs == {}
    assert dm.secondary_count() == 1
    thread_b.join(5)
    assert not thread_b.is_alive()


def test_current_generation_give_up_still_releases_reservation():
    manager, dm = make_owned_manager()
    entered, gate = threading.Event(), threading.Event()
    gate_attempt(manager, [(entered, gate, False)])

    stop = threading.Event()
    with manager._lock:
        manager._worker_gens[MAC] = 1
        manager._stop_events[MAC] = stop
    thread = spawn_worker(manager, MAC, 'Dev', stop, 1)
    assert entered.wait(5)
    gate.set()
    thread.join(5)
    assert not thread.is_alive()
    # One attempt with the loop cap reached: give-up, current generation,
    # releases its own reservation as before the fix.
    assert dm._pending_macs == {}


def test_current_generation_success_consumes_reservation_and_publishes():
    manager, dm = make_owned_manager()
    entered, gate = threading.Event(), threading.Event()
    gate_attempt(manager, [(entered, gate, True)])
    published = threading.Event()
    manager.event_bus.publish.side_effect = lambda event: published.set()

    stop = threading.Event()
    with manager._lock:
        manager._worker_gens[MAC] = 1
        manager._stop_events[MAC] = stop
    thread = spawn_worker(manager, MAC, 'Dev', stop, 1)
    assert entered.wait(5)
    gate.set()
    assert published.wait(5)
    thread.join(5)
    assert not thread.is_alive()
    assert dm.is_connected(MAC)
    assert dm._pending_macs == {}
    assert manager.event_bus.publish.call_count == 2  # Reconnected + Connected
