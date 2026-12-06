#!/usr/bin/env python3
"""Regression tests for the ForwardingGateCoordinator
(process/forwarding_gate.py) against a REAL AF_UNIX control socket.

A fake sink server implements the exact asha_pipewire_sink wire protocol
(HOLD/RELEASE/STATE/PING -> OK HELD|OPEN GEN n / OK PONG / ERR ...), so the
coordinator's acknowledgement parsing, knowledge tracking, unavailability
handling, reconnect cooldown and shutdown release are exercised end-to-end
over a real socket -- the same guarantees the native side enforces
(docs/forwarding_gate.md in the sink repository), tested on this side.

Explicitly outside these tests' claims: the sink process itself, real
PipeWire interplay, and hearing aids.  The engine-level sequencing around
the coordinator is covered by test_forwarding_hold_integration.py.
"""
import os
import socket
import socketserver
import sys
import tempfile
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.config.settings import ForwardingHoldSettings
from asha_manager.process.forwarding_gate import ForwardingGateCoordinator


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a, **k):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec('debug', msg, *a)

    def info(self, msg, *a, **k):
        self._rec('info', msg, *a)

    def warning(self, msg, *a, **k):
        self._rec('warning', msg, *a)

    def error(self, msg, *a, **k):
        self._rec('error', msg, *a)


class FakeSinkHandler(socketserver.StreamRequestHandler):
    def handle(self):
        self.server.connections.append(self.connection)
        self.server.client_connected.set()
        for raw in self.rfile:
            line = raw.decode('ascii', 'replace').strip()
            self.server.received.append(line)
            state = self.server.state
            with self.server.lock:
                gen = state['generation']
                held = state['held']
                if line == 'HOLD':
                    state['generation'] += 1
                    state['held'] = True
                elif line == 'RELEASE':
                    state['generation'] += 1
                    state['held'] = False
                gen = state['generation']
                held = state['held']
            if line == 'HOLD':
                self.wfile.write(f'OK HELD GEN {gen}\n'.encode())
            elif line == 'RELEASE':
                self.wfile.write(f'OK {"HELD" if held else "OPEN"} GEN {gen}\n'.encode())
            elif line == 'STATE':
                self.wfile.write(
                    f'OK {"HELD" if held else "OPEN"} GEN {gen}\n'.encode())
            elif line == 'PING':
                self.wfile.write(b'OK PONG\n')
            else:
                self.wfile.write(f'ERR unknown command: {line}\n'.encode())
            self.wfile.flush()


class FakeSinkServer:
    """ThreadingUnixStreamServer bound to one path, restartable."""

    def __init__(self, path):
        self.path = path
        self.lock = threading.Lock()
        # Shared mutable state: the handler threads mutate the SAME dict the
        # test inspects (attribute copies would fork the state per server).
        self.state = {'generation': 0, 'held': False}
        self.received = []
        self.connections = []
        self.client_connected = threading.Event()
        self._server = None
        self._thread = None

    def start(self):
        self.client_connected.clear()
        server = socketserver.ThreadingUnixStreamServer(
            self.path, FakeSinkHandler)
        # Teardown robustness: a lingering client socket must never hang the
        # test's server_close() (the coordinator closes its side in
        # shutdown(); this keeps the test independent of that guarantee).
        server.block_on_close = False
        server.lock = self.lock
        server.state = self.state
        server.received = self.received
        server.connections = self.connections
        server.client_connected = self.client_connected
        self._server = server
        self._thread = threading.Thread(
            target=server.serve_forever, kwargs={'poll_interval': 0.02},
            daemon=True)
        self._thread.start()
        # Deterministic wait for the listening socket instead of a sleep.
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                probe.settimeout(0.2)
                probe.connect(self.path)
                probe.close()
                return
            except OSError:
                time.sleep(0.01)
            finally:
                try:
                    probe.close()
                except OSError:
                    pass
        raise RuntimeError('fake sink server did not start listening')

    def stop(self):
        if self._server is not None:
            self._server.shutdown()
            # Emulate a real process death: the OS closes every open socket
            # of a dead process, so the client's established connection must
            # see EOF, not a lingering handler thread (block_on_close=False
            # would otherwise keep serving it).
            for conn in list(self.connections):
                try:
                    conn.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                try:
                    conn.close()
                except OSError:
                    pass
            self.connections.clear()
            self._server.server_close()
            self._thread.join(2)
            self._server = None
            self._thread = None
            # A dead process leaves no socket file behind; the replacement
            # server binds the same path.
            try:
                os.unlink(self.path)
            except OSError:
                pass

    def snapshot(self):
        with self.lock:
            return self.state['generation'], self.state['held']


def make_coordinator(path, **over):
    # These tests drive a gate-only fake sink (HOLD/RELEASE/STATE/PING), so they
    # run with RESTART_VIA=gatt: no STREAM probes on the wire.  The native
    # stream-control behaviour has its own tests (test_forwarding_native_recovery).
    settings_kwargs = dict(enabled=True, socket_path=path, restart_via='gatt',
                           request_timeout=1.0, reconnect_cooldown=0.0,
                           worker_join_timeout=2.0)
    settings_kwargs.update(over)
    settings = ForwardingHoldSettings(**settings_kwargs)
    logger = _Logger()
    coordinator = ForwardingGateCoordinator(settings, logger)
    return coordinator, logger


class TestCoordinatorProtocol(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, 'control.sock')
        self.server = FakeSinkServer(self.path)
        self.coordinator, self.logger = make_coordinator(self.path)

    def tearDown(self):
        self.coordinator.shutdown()
        self.server.stop()
        self.tmp.cleanup()

    def test_hold_release_state_acknowledged_over_real_socket(self):
        self.server.start()
        self.assertTrue(self.coordinator.hold('test'))
        self.assertTrue(self.coordinator.held_by_us())
        gen, held = self.server.snapshot()
        self.assertTrue(held)
        self.assertEqual(self.server.received, ['HOLD'])
        state = self.coordinator.query_state()
        self.assertEqual((state.held, state.generation), (True, gen))
        self.assertTrue(self.coordinator.release('test'))
        self.assertFalse(self.coordinator.held_by_us())
        _gen, held = self.server.snapshot()
        self.assertFalse(held)

    def test_hold_is_idempotent_at_the_protocol_level(self):
        self.server.start()
        self.assertTrue(self.coordinator.hold('test'))
        self.assertTrue(self.coordinator.hold('test'))
        self.assertEqual(self.server.received, ['HOLD', 'HOLD'])

    def test_unavailable_socket_reports_false_and_resets_knowledge(self):
        # No server at all: the connect fails under the request timeout.
        started = time.monotonic()
        self.assertFalse(self.coordinator.hold('test'))
        self.assertLess(time.monotonic() - started, 5.0)
        self.assertIsNone(self.coordinator.held_by_us())

    def test_reconnect_cooldown_paces_failures(self):
        coordinator, _logger = make_coordinator(self.path, reconnect_cooldown=30.0)
        try:
            self.assertFalse(coordinator.hold('first'))
            started = time.monotonic()
            self.assertFalse(coordinator.hold('second'))
            # The second attempt hit the cooldown instead of reconnecting.
            self.assertLess(time.monotonic() - started, 1.0)
            self.assertTrue(any('cooldown' in msg
                                for _lvl, msg in _logger.records))
        finally:
            coordinator.shutdown()

    def test_sink_process_restart_is_handled(self):
        self.server.start()
        self.assertTrue(self.coordinator.hold('test'))
        # The sink dies: its socket stops answering mid-connection.
        self.server.stop()
        # The next operation fails honestly and resets the knowledge...
        self.assertFalse(self.coordinator.hold('after-restart'))
        self.assertIsNone(self.coordinator.held_by_us())
        # ...and the replacement sink process (same path) is used again.
        self.server.start()
        self.assertTrue(self.coordinator.hold('after-restart'))
        self.assertTrue(self.coordinator.held_by_us())

    def test_unresponsive_sink_hits_the_bounded_timeout(self):
        class SilentHandler(socketserver.StreamRequestHandler):
            def handle(self):
                # Accept and never answer; bounded by the coordinator.
                self.request.recv(128)
                time.sleep(5)

        import socketserver as _ss
        silent = _ss.ThreadingUnixStreamServer(self.path + '.silent',
                                               SilentHandler)
        thread = threading.Thread(target=silent.serve_forever,
                                  kwargs={'poll_interval': 0.02}, daemon=True)
        thread.start()
        try:
            coordinator, _logger = make_coordinator(
                self.path + '.silent', request_timeout=0.3,
                reconnect_cooldown=0.0)
            started = time.monotonic()
            self.assertFalse(coordinator.hold('test'))
            elapsed = time.monotonic() - started
            self.assertLess(elapsed, 3.0)
            coordinator.shutdown()
        finally:
            silent.shutdown()
            silent.server_close()
            thread.join(2)

    def test_shutdown_releases_a_held_gate(self):
        self.server.start()
        self.assertTrue(self.coordinator.hold('test'))
        self.coordinator.shutdown()
        self.assertIn('RELEASE', self.server.received)
        _gen, held = self.server.snapshot()
        self.assertFalse(held)

    def test_shutdown_without_hold_never_touches_the_gate(self):
        self.server.start()
        self.coordinator.shutdown()
        self.assertEqual(self.server.received, [])
        # Idempotent: a second shutdown neither raises nor sends anything.
        self.coordinator.shutdown()
        self.assertEqual(self.server.received, [])

    def test_release_on_shutdown_disabled_keeps_the_gate(self):
        self.server.start()
        coordinator, _logger = make_coordinator(
            self.path, release_on_shutdown=False)
        self.assertTrue(coordinator.hold('test'))
        coordinator.shutdown()
        self.assertEqual(self.server.received, ['HOLD'])

    def test_requests_rejected_after_shutdown(self):
        self.server.start()
        self.coordinator.begin_shutdown()
        self.assertFalse(self.coordinator.hold('late'))
        self.assertFalse(self.coordinator.release('late'))
        self.assertIsNone(self.coordinator.query_state())
        self.assertEqual(self.server.received, [])

    def test_default_socket_path_resolution(self):
        coordinator, _logger = make_coordinator('')
        try:
            xdg = os.environ.get('XDG_RUNTIME_DIR')
            expected = os.path.join(xdg, 'asha_pipewire_sink', 'control.sock') \
                if xdg else ''
            self.assertEqual(coordinator.socket_path, expected)
        finally:
            coordinator.shutdown()

    def test_custom_socket_path_is_used_verbatim(self):
        coordinator, _logger = make_coordinator(self.path)
        self.assertEqual(coordinator.socket_path, self.path)
        coordinator.shutdown()


if __name__ == '__main__':
    unittest.main()
