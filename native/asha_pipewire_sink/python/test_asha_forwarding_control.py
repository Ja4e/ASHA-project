"""Tests for the asha_forwarding_control client module.

These are unit tests against a fake control server that implements the same
line protocol as the native sink's ControlServer. They exercise the client's
handling of acks, errors, timeouts, disconnects, and concurrency.

The fake server runs in the same process over a real unix socket, so IPC
behavior (framing, EOF, refusal) is real; only the native sink itself is
mocked. Tests that need a real, running asha_pipewire_sink are integration
tests and live in example_hold.py's documented workflow instead (they
require actual hardware or a bluetooth stack and are not runnable here).
"""

import asyncio
import os
import tempfile
import unittest

from asha_forwarding_control import (
    AshaForwardingController,
    ControlError,
    ControlUnavailableError,
    ProtocolError,
    RestartOutcome,
    StreamControlUnsupportedError,
    StreamState,
)


class FakeSink:
    """Minimal stand-in for the native ControlServer over a real AF_UNIX
    socket. Faithfully implements: HOLD, RELEASE, STATE, PING, and unknown
    command handling. Requests are serialized with a lock, like the native
    main loop serializes them."""

    def __init__(self, path):
        self.path = path
        self.generation = 0
        self.held = False
        self.lock = asyncio.Lock()
        self.server = None
        self.silence_clients = False   # Accept connections, never answer.
        self.garbage_clients = False   # Answer with malformed junk.
        self.drop_after_read = False   # Close the connection after one read.
        self.closing = asyncio.Event()
        # Stream control (STREAM / RESTART). A sink built before stream control
        # existed answers ERR UNKNOWN_COMMAND; set stream_supported=False for it.
        self.stream_supported = True
        self.stream_state = "STREAMING"
        self.stream_generation = 1
        self.stream_devices = 1
        self.restart_requests = 0
        self.restart_result = "ACCEPTED"

    async def start(self):
        self.server = await asyncio.start_unix_server(self._handle, path=self.path)

    async def stop(self):
        if self.server:
            self.closing.set()
            self.server.close()
            await self.server.wait_closed()

    async def _handle(self, reader, writer):
        try:
            while True:
                line = await reader.readline()
                if not line:
                    return
                cmd = line.decode("ascii", "replace").strip().upper()
                if self.drop_after_read:
                    writer.close()
                    return
                if self.silence_clients:
                    # Simulate a wedged native side: request received, no
                    # response, ever (until the test tears the server down).
                    await self.closing.wait()
                    return
                if self.garbage_clients:
                    resp = "WHATEVER"
                else:
                    async with self.lock:
                        if cmd == "PING":
                            resp = "OK PONG"
                        elif cmd == "STATE":
                            resp = (f"OK {'HELD' if self.held else 'OPEN'} "
                                    f"GEN {self.generation}")
                        elif cmd == "HOLD":
                            if not self.held:
                                self.generation += 1
                                self.held = True
                            resp = f"OK HELD GEN {self.generation}"
                        elif cmd == "RELEASE":
                            if self.held:
                                self.generation += 1
                                self.held = False
                            resp = f"OK OPEN GEN {self.generation}"
                        elif cmd == "STREAM" and self.stream_supported:
                            resp = (f"OK STREAM {self.stream_state} GEN {self.stream_generation} "
                                    f"DEVICES {self.stream_devices}")
                        elif cmd == "RESTART" and self.stream_supported:
                            self.restart_requests += 1
                            if self.restart_result == "ACCEPTED":
                                self.stream_state = "STARTING"
                            resp = f"OK RESTART {self.restart_result} GEN {self.stream_generation}"
                        elif not cmd:
                            resp = "ERR EMPTY"
                        else:
                            resp = "ERR UNKNOWN_COMMAND"
                writer.write((resp + "\n").encode("ascii"))
                await writer.drain()
        except (ConnectionResetError, BrokenPipeError):
            pass
        finally:
            writer.close()


class FakeListener:
    """Accepts connections and immediately drops them (simulates a native
    process that died while requests were pending)."""

    def __init__(self, path):
        self.path = path
        self.server = None

    async def start(self):
        async def handle(reader, writer):
            writer.close()
        self.server = await asyncio.start_unix_server(handle, path=self.path)

    async def stop(self):
        if self.server:
            self.server.close()
            await self.server.wait_closed()


class ClientTestCase(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="asha_ctrl_test_")
        self.path = os.path.join(self.tmpdir, "control.sock")

    async def asyncTearDown(self):
        for name in os.listdir(self.tmpdir):
            os.unlink(os.path.join(self.tmpdir, name))
        os.rmdir(self.tmpdir)

    async def test_hold_release_roundtrip(self):
        sink = FakeSink(self.path)
        await sink.start()
        try:
            c = AshaForwardingController(self.path, timeout=2.0)
            state = await c.hold_forwarding(True)
            self.assertEqual((state.held, state.generation), (True, 1))
            state = await c.query_state()
            self.assertEqual((state.held, state.generation), (True, 1))
            state = await c.hold_forwarding(False)
            self.assertEqual((state.held, state.generation), (False, 2))
            await c.close()
        finally:
            await sink.stop()

    async def test_idempotent_requests(self):
        sink = FakeSink(self.path)
        await sink.start()
        try:
            c = AshaForwardingController(self.path, timeout=2.0)
            s1 = await c.hold_forwarding(True)
            s2 = await c.hold_forwarding(True)   # Already held: unchanged.
            s3 = await c.hold_forwarding(False)
            s4 = await c.hold_forwarding(False)  # Already open: unchanged.
            self.assertEqual((s1.held, s1.generation), (True, 1))
            self.assertEqual((s2.held, s2.generation), (True, 1))
            self.assertEqual((s3.held, s3.generation), (False, 2))
            self.assertEqual((s4.held, s4.generation), (False, 2))
            await c.close()
        finally:
            await sink.stop()

    async def test_ping(self):
        sink = FakeSink(self.path)
        await sink.start()
        try:
            c = AshaForwardingController(self.path, timeout=2.0)
            await c.ping()  # Must not raise.
            await c.close()
        finally:
            await sink.stop()

    async def test_error_response(self):
        sink = FakeSink(self.path)
        await sink.start()
        try:
            c = AshaForwardingController(self.path, timeout=2.0)
            # Poke the protocol with an unknown command via the public API
            # is impossible; use STATE against a server in garbage mode.
            sink.garbage_clients = True
            with self.assertRaises(ProtocolError):
                await c.query_state()
            await c.close()
        finally:
            await sink.stop()

    async def test_connection_refused(self):
        # No server at all: connecting must raise the "unavailable" error.
        c = AshaForwardingController(self.path, timeout=2.0)
        with self.assertRaises(ControlUnavailableError):
            await c.hold_forwarding(True)

    async def test_request_timeout(self):
        sink = FakeSink(self.path)
        sink.silence_clients = True
        await sink.start()
        try:
            c = AshaForwardingController(self.path, timeout=0.2)
            with self.assertRaises(ControlError) as ctx:
                await c.hold_forwarding(True)
            self.assertIn("timed out", str(ctx.exception))
            await c.close()
        finally:
            await sink.stop()

    async def test_native_exit_mid_request(self):
        listener = FakeListener(self.path)  # Drops every connection: EOF.
        await listener.start()
        try:
            c = AshaForwardingController(self.path, timeout=2.0)
            with self.assertRaises(ControlError) as ctx:
                await c.hold_forwarding(True)
            # A dropped connection can surface as clean EOF ("closed") or as
            # ECONNRESET ("dropped"); both mean the native side is gone.
            self.assertTrue(
                "closed" in str(ctx.exception) or "dropped" in str(ctx.exception),
                f"unexpected error: {ctx.exception}",
            )
            await c.close()
        finally:
            await listener.stop()

    async def test_reconnect_after_drop(self):
        # First the sink dies mid-request; then a fresh sink appears. The
        # client must recover on the next request.
        listener = FakeListener(self.path)
        await listener.start()
        c = AshaForwardingController(self.path, timeout=2.0)
        with self.assertRaises(ControlError):
            await c.hold_forwarding(True)
        await listener.stop()

        sink = FakeSink(self.path)
        await sink.start()
        try:
            state = await c.hold_forwarding(True)
            self.assertEqual((state.held, state.generation), (True, 1))
            await c.close()
        finally:
            await sink.stop()

    async def test_concurrent_requests(self):
        sink = FakeSink(self.path)
        await sink.start()
        try:
            c = AshaForwardingController(self.path, timeout=5.0)

            async def toggle(i):
                if i % 2 == 0:
                    return await c.hold_forwarding(True)
                return await c.hold_forwarding(False)

            results = await asyncio.gather(*(toggle(i) for i in range(20)))

            # The requests are serialized (client lock + server lock), so
            # the generations must form a strictly ordered sequence and the
            # final state must be consistent with the last request.
            gens = [s.generation for s in results]
            self.assertEqual(gens, sorted(gens))
            self.assertEqual(gens, list(range(1, 21)))
            final = await c.query_state()
            self.assertEqual((final.held, final.generation), (False, 20))
            await c.close()
        finally:
            await sink.stop()

    async def test_default_path_helper(self):
        old = os.environ.get("XDG_RUNTIME_DIR")
        try:
            os.environ.pop("XDG_RUNTIME_DIR", None)
            with self.assertRaises(ControlUnavailableError):
                AshaForwardingController.default_path()
            os.environ["XDG_RUNTIME_DIR"] = "/run/user/1234"
            c = AshaForwardingController.default_path()
            self.assertEqual(c.socket_path, "/run/user/1234/asha_pipewire_sink/control.sock")
        finally:
            if old is None:
                os.environ.pop("XDG_RUNTIME_DIR", None)
            else:
                os.environ["XDG_RUNTIME_DIR"] = old

    async def test_socket_file_stale(self):
        # A leftover file at the path that is not a listening socket must
        # surface as "unavailable", not as a crash.
        with open(self.path, "w") as f:
            f.write("not a socket")
        c = AshaForwardingController(self.path, timeout=2.0)
        with self.assertRaises(ControlUnavailableError):
            await c.hold_forwarding(True)


class StreamControlTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, "control.sock")
        self.sink = FakeSink(self.path)
        await self.sink.start()
        self.c = AshaForwardingController(self.path, timeout=2.0)

    async def asyncTearDown(self):
        await self.c.close()
        await self.sink.stop()
        self.tmp.cleanup()

    async def test_query_stream_parses_state_generation_and_devices(self):
        st = await self.c.query_stream()
        self.assertEqual(st, StreamState(state="STREAMING", generation=1, devices=1))
        self.assertTrue(st.ready)
        self.sink.stream_state = "STARTING"
        self.assertFalse((await self.c.query_stream()).ready)
        for state in ("NONE", "STOPPED", "MIXED"):
            self.sink.stream_state = state
            self.assertEqual((await self.c.query_stream()).state, state)
            self.assertFalse((await self.c.query_stream()).ready)

    async def test_query_stream_is_a_pure_query(self):
        await self.c.query_stream()
        await self.c.query_stream()
        self.assertEqual(self.sink.restart_requests, 0)

    async def test_restart_reports_the_sinks_result(self):
        out = await self.c.restart_stream()
        self.assertEqual(out, RestartOutcome(result="ACCEPTED", generation=1))
        self.assertTrue(out.accepted)
        self.sink.restart_result = "ALREADY"
        out = await self.c.restart_stream()
        self.assertEqual(out.result, "ALREADY")
        self.assertFalse(out.accepted)
        self.sink.restart_result = "NONE"
        self.assertEqual((await self.c.restart_stream()).result, "NONE")
        self.assertEqual(self.sink.restart_requests, 3)

    async def test_unsupported_sink_is_a_distinct_error(self):
        self.sink.stream_supported = False
        with self.assertRaises(StreamControlUnsupportedError):
            await self.c.query_stream()
        with self.assertRaises(StreamControlUnsupportedError):
            await self.c.restart_stream()
        # still a ControlError for callers that only catch the base class,
        self.assertTrue(issubclass(StreamControlUnsupportedError, ControlError))
        # and the gate commands keep working on that sink.
        self.assertTrue((await self.c.hold_forwarding(True)).held)

    async def test_gate_and_stream_requests_interleave_on_one_connection(self):
        results = await asyncio.gather(
            self.c.hold_forwarding(True), self.c.query_stream(), self.c.restart_stream(),
            self.c.query_state())
        self.assertTrue(results[0].held)
        self.assertIsInstance(results[1], StreamState)
        self.assertIsInstance(results[2], RestartOutcome)
        self.assertTrue(results[3].held)

    async def test_malformed_stream_responses_are_protocol_errors(self):
        for bad in ("OK STREAM STREAMING", "OK STREAM BOGUS GEN 1 DEVICES 1",
                    "OK STREAM STREAMING GEN x DEVICES 1", "OK HELD GEN 1"):
            self.assertRaises(ProtocolError, AshaForwardingController._parse_response, "STREAM", bad)
        for bad in ("OK RESTART", "OK RESTART MAYBE GEN 1", "OK RESTART ACCEPTED GEN x", "OK OPEN GEN 1"):
            self.assertRaises(ProtocolError, AshaForwardingController._parse_response, "RESTART", bad)
        # Other rejections are plain ControlErrors, not "unsupported".
        with self.assertRaises(ControlError) as ctx:
            AshaForwardingController._parse_response("STREAM", "ERR LINE_TOO_LONG")
        self.assertNotIsInstance(ctx.exception, StreamControlUnsupportedError)
        # The stream grammar does not leak into the gate commands.
        self.assertRaises(ProtocolError, AshaForwardingController._parse_response, "HOLD",
                          "OK STREAM STREAMING GEN 1 DEVICES 1")


if __name__ == "__main__":
    unittest.main(verbosity=2)
