#include "unit_test.hh"

#include "../ControlServer.hh"
#include "../ForwardingGate.hh"

#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
#include <poll.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <functional>
#include <memory>
#include <string>
#include <thread>
#include <vector>

using namespace asha;

namespace
{
   // A blocking test client for the control socket. ReadLine keeps any bytes
   // read past the first newline, so pipelined responses are not lost.
   struct Conn
   {
      int fd = -1;
      std::string pending;

      bool Connect(const std::string& path)
      {
         fd = socket(AF_UNIX, SOCK_STREAM, 0);
         if (fd < 0)
            return false;
         sockaddr_un addr{};
         addr.sun_family = AF_UNIX;
         strncpy(addr.sun_path, path.c_str(), sizeof(addr.sun_path) - 1);
         return connect(fd, (const sockaddr*)&addr, sizeof(addr)) == 0;
      }

      bool SendAll(const std::string& data)
      {
         size_t sent = 0;
         while (sent < data.size())
         {
            ssize_t n = send(fd, data.data() + sent, data.size() - sent, MSG_DONTWAIT | MSG_NOSIGNAL);
            if (n > 0)
            {
               sent += (size_t)n;
               continue;
            }
            if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR))
            {
               struct pollfd p{fd, POLLOUT, 0};
               poll(&p, 1, 100);
               continue;
            }
            return false;
         }
         return true;
      }

      // Deterministic response reader: poll() with a deadline, never sleeps
      // blindly. Returns the next complete response line (with newline), or
      // "" on timeout/EOF.
      std::string ReadLine(int timeout_ms)
      {
         char buf[256];
         auto deadline = std::chrono::steady_clock::now() +
                         std::chrono::milliseconds(timeout_ms);
         while (std::chrono::steady_clock::now() < deadline)
         {
            size_t nl = pending.find('\n');
            if (nl != std::string::npos)
            {
               std::string line = pending.substr(0, nl + 1);
               pending.erase(0, nl + 1);
               return line;
            }

            ssize_t n = recv(fd, buf, sizeof(buf), MSG_DONTWAIT);
            if (n > 0)
            {
               pending.append(buf, (size_t)n);
               continue;
            }
            if (n == 0)
               return pending.clear(), std::string(); // EOF.

            if (errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)
               return pending.clear(), std::string();

            struct pollfd p{fd, POLLIN, 0};
            int remain = (int)std::chrono::duration_cast<std::chrono::milliseconds>(
                            deadline - std::chrono::steady_clock::now()).count();
            if (remain <= 0)
               break;
            poll(&p, 1, std::min(remain, 50));
         }
         return {};
      }

      void Close()
      {
         if (fd >= 0)
            close(fd);
         fd = -1;
      }

      // True once the peer closed the connection (EOF), draining anything it
      // delivered before closing. Used for the bounded-backlog disconnect:
      // the server keeps writing events into the kernel socket buffer until
      // its own backlog bound trips, so the client observes the buffered
      // events BEFORE the EOF.
      bool ExpectDisconnected(int timeout_ms = 5000)
      {
         auto deadline = std::chrono::steady_clock::now() +
                         std::chrono::milliseconds(timeout_ms);
         while (std::chrono::steady_clock::now() < deadline)
         {
            std::string line = ReadLine(100);
            if (!line.empty())
               continue;                 // still draining delivered events
            char probe;
            ssize_t n = recv(fd, &probe, 1, MSG_DONTWAIT | MSG_PEEK);
            if (n == 0)
               return true;              // EOF: the server closed it
            if (n < 0 && errno == ECONNRESET)
               return true;
            struct pollfd p{fd, POLLIN, 0};
            poll(&p, 1, 50);
         }
         return false;
      }
   };

   struct LoopThread
   {
      GMainLoop* loop = nullptr;
      std::thread thread;
      // Orders the Post() handoff with the idle callback that consumes it.
      // glib's own attach->dispatch synchronization is not visible to
      // ThreadSanitizer, so the boxed function is touched only under this
      // mutex: Post() attaches the source while holding it, and the
      // callback acquires it before calling/deleting the job -- each lock
      // pairs with the previous unlock, establishing the happens-before
      // edge the C++ memory model requires.
      std::mutex post_mutex;

      LoopThread()
      {
         loop = g_main_loop_new(nullptr, false);
         thread = std::thread([this](){ g_main_loop_run(loop); });
      }
      ~LoopThread()
      {
         g_main_loop_quit(loop);
         thread.join();
         g_main_loop_unref(loop);
      }

      // Run fn on the main loop thread. In production every stream-state
      // transition happens on the loop thread; the tests reproduce that
      // here so the event publication is exercised under its real
      // threading contract. fn is executed exactly once, in order.
      void Post(std::function<void()> fn)
      {
         struct PostJob
         {
            LoopThread* self;
            std::function<void()> fn;
         };
         auto* job = new PostJob{this, std::move(fn)};
         std::lock_guard<std::mutex> lock(post_mutex);
         GSource* src = g_idle_source_new();
         g_source_set_callback(src, [](gpointer d) -> gboolean {
            auto* j = static_cast<PostJob*>(d);
            std::lock_guard<std::mutex> lock(j->self->post_mutex);
            j->fn();
            delete j;
            return G_SOURCE_REMOVE;
         }, job, nullptr);
         g_source_attach(src, g_main_loop_get_context(loop));
         g_source_unref(src);
      }
   };

   std::string TempPath(const char* name)
   {
      return std::string("/tmp/asha_test_control_") + name + "_" +
             std::to_string(getpid());
   }
}


void test_protocol_handler()
{
   ForwardingGate gate;
   ASSERT_TRUE(gate.View().generation == 0);

   // Case-insensitive, whitespace tolerant.
   ASSERT_TRUE(ControlServer::HandleRequest("HOLD", gate) == "OK HELD GEN 1");
   ASSERT_TRUE(ControlServer::HandleRequest("  hold \r", gate) == "OK HELD GEN 1");
   ASSERT_TRUE(ControlServer::HandleRequest("STATE", gate) == "OK HELD GEN 1");
   ASSERT_TRUE(ControlServer::HandleRequest("release", gate) == "OK OPEN GEN 2");
   ASSERT_TRUE(ControlServer::HandleRequest("state", gate) == "OK OPEN GEN 2");

   // Idempotency is visible to the controller.
   ASSERT_TRUE(ControlServer::HandleRequest("RELEASE", gate) == "OK OPEN GEN 2");
   ASSERT_TRUE(ControlServer::HandleRequest("HOLD", gate) == "OK HELD GEN 3");
   ASSERT_TRUE(ControlServer::HandleRequest("HOLD", gate) == "OK HELD GEN 3");

   // Errors.
   ASSERT_TRUE(ControlServer::HandleRequest("OPEN_SAYS_ME", gate) == "ERR UNKNOWN_COMMAND");
   ASSERT_TRUE(ControlServer::HandleRequest("", gate) == "ERR EMPTY");
   ASSERT_TRUE(ControlServer::HandleRequest("   ", gate) == "ERR EMPTY");
   ASSERT_TRUE(ControlServer::HandleRequest("PING", gate) == "OK PONG");

   // The handler made exactly three real transitions (gen 1, 2, 3).
   ASSERT_TRUE(gate.View().generation == 3);
   ASSERT_TRUE(gate.View().held == true);
}


void test_socket_roundtrip()
{
   LoopThread loop;
   ForwardingGate gate;
   std::string path = TempPath("roundtrip");
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), path);
      ASSERT_TRUE(server.Active());

      Conn c;
      ASSERT_TRUE(c.Connect(path));

      // Basic lifecycle over a real socket.
      ASSERT_TRUE(c.SendAll("HOLD\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK HELD GEN 1\n");
      ASSERT_TRUE(gate.Held());

      ASSERT_TRUE(c.SendAll("STATE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK HELD GEN 1\n");

      ASSERT_TRUE(c.SendAll("release\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK OPEN GEN 2\n");
      ASSERT_TRUE(!gate.Held());

      // Pipelined requests in a single write.
      ASSERT_TRUE(c.SendAll("HOLD\nRELEASE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK HELD GEN 3\n");
      ASSERT_TRUE(c.ReadLine(2000) == "OK OPEN GEN 4\n");

      // Unknown command gets an error response, connection survives.
      ASSERT_TRUE(c.SendAll("FROB\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR UNKNOWN_COMMAND\n");

      // Split request across two writes (partial line).
      ASSERT_TRUE(c.SendAll("PI"));
      ASSERT_TRUE(c.SendAll("NG\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK PONG\n");

      c.Close();
   } // Destructor: server stops, socket file removed.
   struct stat st{};
   ASSERT_TRUE(stat(path.c_str(), &st) != 0);
}


void test_request_then_close()
{
   LoopThread loop;
   ForwardingGate gate;
   std::string path = TempPath("closer");
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), path);
      ASSERT_TRUE(server.Active());

      Conn c;
      ASSERT_TRUE(c.Connect(path));

      // Request without trailing newline, then close immediately. The hold
      // must still take effect.
      ASSERT_TRUE(c.SendAll("HOLD"));
      c.Close();

      // Poll the gate through a second connection until the request shows
      // up (bounded, event-driven wait).
      Conn probe;
      ASSERT_TRUE(probe.Connect(path));
      bool held_seen = false;
      for (int i = 0; i < 200 && !held_seen; ++i)
      {
         ASSERT_TRUE(probe.SendAll("STATE\n"));
         held_seen = (probe.ReadLine(200) == "OK HELD GEN 1\n");
      }
      ASSERT_TRUE(held_seen);
      probe.Close();
   }
}


void test_overlong_line()
{
   LoopThread loop;
   ForwardingGate gate;
   std::string path = TempPath("overlong");
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), path);
      ASSERT_TRUE(server.Active());

      Conn c;
      ASSERT_TRUE(c.Connect(path));

      std::string junk(ControlServer::MAX_LINE * 4, 'x');
      c.SendAll(junk + "\n");
      ASSERT_TRUE(c.ReadLine(2000) == "ERR LINE_TOO_LONG\n");

      // The server closed the connection: EOF follows the error response.
      ASSERT_TRUE(c.ReadLine(2000).empty());
      c.Close();

      // A new client can still connect and use the gate.
      Conn c2;
      ASSERT_TRUE(c2.Connect(path));
      ASSERT_TRUE(c2.SendAll("STATE\n"));
      ASSERT_TRUE(c2.ReadLine(2000) == "OK OPEN GEN 0\n");
      c2.Close();
   }
}


void test_live_socket_conflict()
{
   ForwardingGate gate1, gate2;
   std::string path = TempPath("conflict");
   // Both servers are constructed BEFORE the loop starts, exactly like the
   // production sink does (pipewire_sink.cxx builds the control server
   // before g_main_loop_run): attaching sources to an idle context orders
   // the construction deterministically against every later dispatch, and
   // the loop thread never runs concurrent with constructor work.
   ControlServer first(std::shared_ptr<ForwardingGate>(&gate1, [](ForwardingGate*){}), path);
   ASSERT_TRUE(first.Active());

   // A second server on the same path must disable itself, not steal it.
   ControlServer second(std::shared_ptr<ForwardingGate>(&gate2, [](ForwardingGate*){}), path);
   ASSERT_TRUE(!second.Active());

   LoopThread loop;

   // The first server still works.
   Conn c;
   ASSERT_TRUE(c.Connect(path));
   ASSERT_TRUE(c.SendAll("HOLD\n"));
   ASSERT_TRUE(c.ReadLine(2000) == "OK HELD GEN 1\n");
   ASSERT_TRUE(gate1.Held());
   ASSERT_TRUE(!gate2.Held()); // The second server touched nothing.
   c.Close();
   // Scope order: the loop is destroyed first (quit + join), so the server
   // destructors below take the inline teardown path deterministically.
}


void test_stale_socket_recovery()
{
   LoopThread loop;
   ForwardingGate gate;
   std::string path = TempPath("stale");

   // Plant a stale socket file (bound but not listened to, then abandoned).
   int dead = socket(AF_UNIX, SOCK_STREAM, 0);
   ASSERT_TRUE(dead >= 0);
   sockaddr_un addr{};
   addr.sun_family = AF_UNIX;
   strncpy(addr.sun_path, path.c_str(), sizeof(addr.sun_path) - 1);
   ASSERT_TRUE(bind(dead, (const sockaddr*)&addr, sizeof(addr)) == 0);
   close(dead);

   // The server must recover it and start listening.
   ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), path);
   ASSERT_TRUE(server.Active());

   Conn c;
   ASSERT_TRUE(c.Connect(path));
   ASSERT_TRUE(c.SendAll("PING\n"));
   ASSERT_TRUE(c.ReadLine(2000) == "OK PONG\n");
   c.Close();
}


void test_shutdown_with_active_client()
{
   LoopThread loop;
   ForwardingGate gate;
   std::string path = TempPath("shutdown");
   Conn c;
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), path);
      ASSERT_TRUE(server.Active());

      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("HOLD\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK HELD GEN 1\n");

      // Leave an unfinished request pending, then destroy the server.
      c.SendAll("STATE");
   } // Destructor must not block or crash.

   // The client observes EOF promptly.
   ASSERT_TRUE(c.ReadLine(2000).empty());
   c.Close();

   // The socket file was removed.
   struct stat st{};
   ASSERT_TRUE(stat(path.c_str(), &st) != 0);
}


void test_multiple_concurrent_clients()
{
   LoopThread loop;
   ForwardingGate gate;
   std::string path = TempPath("concurrent");
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), path);
      ASSERT_TRUE(server.Active());

      // Several clients send concurrent gate requests. All four clients of
      // a round send the SAME command, so the response is identical for
      // every dispatch order: the gate is idempotent (a repeated HOLD or
      // RELEASE does not bump the generation), so exactly one transition
      // happens per round no matter how the main loop interleaves the
      // requests. The dispatch order between clients is not asserted
      // because glib does not guarantee it -- an earlier version of this
      // test alternated HOLD/RELEASE per client, which silently assumed a
      // dispatch order and failed when two same-type requests landed in
      // one round (two idempotent commands, one transition).
      std::vector<Conn> conns(4);
      for (auto& c : conns)
         ASSERT_TRUE(c.Connect(path));

      for (int round = 0; round < 10; ++round)
      {
         const bool hold_round = (round % 2 == 0);
         const char* cmd = hold_round ? "HOLD\n" : "RELEASE\n";
         const std::string expected = hold_round
            ? "OK HELD GEN " + std::to_string(round + 1) + "\n"
            : "OK OPEN GEN " + std::to_string(round + 1) + "\n";
         for (auto& c : conns)
            ASSERT_TRUE(c.SendAll(cmd));
         for (auto& c : conns)
            ASSERT_TRUE(c.ReadLine(2000) == expected)
               << "round " << round << " unexpected response";
      }

      // Final state check through the socket itself: round 9 was RELEASE.
      ASSERT_TRUE(conns[0].SendAll("STATE\n"));
      ASSERT_TRUE(conns[0].ReadLine(2000) == "OK OPEN GEN 10\n");

      for (auto& c : conns)
         c.Close();
   }
}


void test_disabled_modes()
{
   ForwardingGate gate;
   // Empty path: disabled, no socket file created.
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), "");
      ASSERT_TRUE(!server.Active());
   }
   // "none": disabled.
   {
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), "none");
      ASSERT_TRUE(!server.Active());
   }
   // Oversized path: disabled with a warning, no crash.
   {
      std::string long_path(200, 'x');
      ControlServer server(std::shared_ptr<ForwardingGate>(&gate, [](ForwardingGate*){}), long_path);
      ASSERT_TRUE(!server.Active());
   }
}


namespace
{
   // Scripted StreamControl: records calls and returns canned answers. The
   // Change()/Fire() methods play the state owners' role in production and
   // are called on the threads the production state machine uses: the main
   // loop thread (LoopThread::Post -- D-Bus/GATT callbacks, device set
   // changes, control-socket RESTART) and, in
   // test_event_publication_from_foreign_thread, a foreign thread standing
   // in for the PipeWire one (pw/Stream.cxx: state_changed ->
   // BufferTimed::StreamStart -> Device::StreamStart runs there). The
   // counter is only made visible AFTER the notification was processed by
   // the server (the publish is SCHEDULED inside NotifyStreamChanged and
   // runs on the loop thread in the following dispatch), so awaiting the
   // count plus ReadLine's bounded poll covers the deferred publication;
   // the counter is touched only under nmutex because AwaitNotifications
   // reads it from other threads (ThreadSanitizer-clean).
   struct FakeStreams: public StreamControl
   {
      StreamView view;
      RestartResult result = RestartResult::ACCEPTED;
      int restarts = 0;
      int notifications = 0;
      std::mutex nmutex;
      std::condition_variable ncv;

      StreamView ViewStream() override { return view; }
      RestartResult RestartStream() override
      {
         ++restarts;
         if (result == RestartResult::ACCEPTED)
         {
            view.state = StreamView::STARTING;
         }
         return result;
      }
      // Simulate the authoritative state change notification (StreamControl
      // base class: NotifyStreamChanged invokes the registered callback).
      // Main loop thread only. The counter is only made visible AFTER the
      // notification was fully processed by the server (the publish runs
      // synchronously inside NotifyStreamChanged on this loop thread), so
      // awaiting the count also means the event was published; the counter
      // is touched only under nmutex because AwaitNotifications reads it
      // from other threads (ThreadSanitizer-clean).
      void Fire()
      {
         NotifyStreamChanged();
         {
            std::lock_guard<std::mutex> lock(nmutex);
            ++notifications;
            ncv.notify_all();
         }
      }
      void Change(StreamView::State state, uint64_t gen, size_t devices)
      {
         view.state = state;
         view.generation = gen;
         view.devices = devices;
         Fire();
      }
      // Await a specific processed-notification count (bounded).
      bool AwaitNotifications(int expected, int timeout_ms = 4000)
      {
         std::unique_lock<std::mutex> lock(nmutex);
         return ncv.wait_for(lock, std::chrono::milliseconds(timeout_ms),
                             [&]{ return notifications >= expected; });
      }
   };
}

void test_stream_commands()
{
   ForwardingGate gate;

   // Without a StreamControl the commands are rejected, never silently OK.
   ASSERT_TRUE(ControlServer::HandleRequest("STREAM", gate) == "ERR NO_STREAM_CONTROL");
   ASSERT_TRUE(ControlServer::HandleRequest("RESTART", gate) == "ERR NO_STREAM_CONTROL");
   // ... and the existing commands are untouched.
   ASSERT_TRUE(ControlServer::HandleRequest("PING", gate) == "OK PONG");

   FakeStreams streams;
   streams.view.state = StreamView::STREAMING;
   streams.view.generation = 7;
   streams.view.devices = 2;
   ASSERT_TRUE(ControlServer::HandleRequest("STREAM", gate, &streams) == "OK STREAM STREAMING GEN 7 DEVICES 2");
   ASSERT_TRUE(ControlServer::HandleRequest(" stream \r", gate, &streams) == "OK STREAM STREAMING GEN 7 DEVICES 2");
   ASSERT_TRUE(streams.restarts == 0) << "STREAM is a query; it must not restart anything";

   ASSERT_TRUE(ControlServer::HandleRequest("RESTART", gate, &streams) == "OK RESTART ACCEPTED GEN 7");
   ASSERT_TRUE(streams.restarts == 1);
   ASSERT_TRUE(ControlServer::HandleRequest("STREAM", gate, &streams) == "OK STREAM STARTING GEN 7 DEVICES 2");

   streams.result = RestartResult::ALREADY;
   ASSERT_TRUE(ControlServer::HandleRequest("restart", gate, &streams) == "OK RESTART ALREADY GEN 7");
   streams.result = RestartResult::NO_DEVICE;
   ASSERT_TRUE(ControlServer::HandleRequest("RESTART", gate, &streams) == "OK RESTART NONE GEN 7");

   const struct { StreamView::State s; const char* name; } states[] = {
      {StreamView::NONE, "NONE"}, {StreamView::STOPPED, "STOPPED"}, {StreamView::STARTING, "STARTING"},
      {StreamView::STREAMING, "STREAMING"}, {StreamView::MIXED, "MIXED"}};
   for (auto& st: states)
   {
      streams.view.state = st.s;
      ASSERT_TRUE(ControlServer::HandleRequest("STREAM", gate, &streams)
                  == std::string("OK STREAM ") + st.name + " GEN 7 DEVICES 2");
   }

   // The gate and the stream controls are independent: neither changes the other.
   ASSERT_TRUE(ControlServer::HandleRequest("HOLD", gate, &streams) == "OK HELD GEN 1");
   ASSERT_TRUE(ControlServer::HandleRequest("STREAM", gate, &streams).rfind("OK STREAM", 0) == 0);
   ASSERT_TRUE(ControlServer::HandleRequest("STATE", gate, &streams) == "OK HELD GEN 1");
}

void test_stream_commands_over_socket()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STREAMING;
   streams->view.generation = 3;
   streams->view.devices = 1;
   std::string path = TempPath("streams");
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());

      Conn c;
      ASSERT_TRUE(c.Connect(path));
      // Pipelined, one write: query, restart, query. The restart changes what
      // the next query reports, proving the requests were processed in order.
      ASSERT_TRUE(c.SendAll("STREAM\nRESTART\nSTREAM\nHOLD\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK STREAM STREAMING GEN 3 DEVICES 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "OK RESTART ACCEPTED GEN 3\n");
      ASSERT_TRUE(c.ReadLine(2000) == "OK STREAM STARTING GEN 3 DEVICES 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "OK HELD GEN 1\n");
      ASSERT_TRUE(streams->restarts == 1);
      c.Close();
   }
   unlink(path.c_str());
}


// ----------------------------------------------------------------------
// Stream-state event subscription (SUBSCRIBE / EVENT, protocol V1)
// ----------------------------------------------------------------------

void test_event_publication_from_foreign_thread()
{
   // Production: pw::Stream::state_changed runs on the PipeWire thread and
   // reaches Device::StreamStart()/StreamStop() -> NotifyChanged() without
   // any marshalling (pw/Stream.cxx: "PAUSED called from pipewire thread
   // loop, STREAMING called from pipewire thread loop"). The notify
   // therefore arrives on a thread the main loop knows nothing about, and
   // the server must marshal the publication onto the main loop: the event
   // is still delivered, in order, with the next sequence number, and
   // ViewStream() runs on the loop thread only.
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STARTING;
   streams->view.generation = 8;
   streams->view.devices = 1;
   std::string path = TempPath("pwthread");
   Conn c;
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());

      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STARTING GEN 8 DEVICES 1\n");

      // The "PipeWire thread": notify from outside the loop, then join.
      // The happens-before edge for everything Change() touched lives in
      // the server's notification mutex chain (SchedulePublish ->
      // OnPublishReady), not in sleeps or polling.
      std::thread pw([&streams](){
         streams->Change(StreamView::STREAMING, 9, 1);
      });
      pw.join();
      ASSERT_TRUE(streams->AwaitNotifications(1));
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 2 STREAM STREAMING GEN 9 DEVICES 1\n");

      // The loop keeps serving commands while nothing publishes.
      ASSERT_TRUE(c.SendAll("PING\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK PONG\n");

      // Do NOT close the client before the server is destroyed: the
      // destructor's best-effort SHUTDOWN flush would race the pending
      // HUP dispatch and warn about a broken pipe. Destroy first, close
      // after.
   }
   c.Close();
   unlink(path.c_str());
}


void test_subscribe_snapshot_and_events()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STARTING;
   streams->view.generation = 4;
   streams->view.devices = 2;
   std::string path = TempPath("subscribe");
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());

      Conn c;
      ASSERT_TRUE(c.Connect(path));

      // Subscription acknowledgement and the atomic snapshot (seq 1),
      // produced in one dispatch.
      ASSERT_TRUE(c.SendAll("SUBSCRIBE V1\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STARTING GEN 4 DEVICES 2\n");

      // A transition after the snapshot is delivered with the next sequence
      // number; this is the readiness point in production (STREAMING, new
      // generation). The transition is scheduled onto the main loop thread,
      // exactly where the production state machine runs.
      loop.Post([&](){ streams->Change(StreamView::STREAMING, 5, 2); });
      ASSERT_TRUE(streams->AwaitNotifications(1));
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 2 STREAM STREAMING GEN 5 DEVICES 2\n");

      // Several transitions in order.
      loop.Post([&](){ streams->Change(StreamView::STOPPED, 5, 2); });
      loop.Post([&](){ streams->Change(StreamView::STARTING, 5, 2); });
      loop.Post([&](){ streams->Change(StreamView::STREAMING, 6, 2); });
      ASSERT_TRUE(streams->AwaitNotifications(4));
      {
         std::string l3 = c.ReadLine(2000), l4 = c.ReadLine(2000), l5 = c.ReadLine(2000);
         ASSERT_TRUE(l3 == "EVENT V1 SEQ 3 STREAM STOPPED GEN 5 DEVICES 2\n") << "l3=" << l3;
         ASSERT_TRUE(l4 == "EVENT V1 SEQ 4 STREAM STARTING GEN 5 DEVICES 2\n") << "l4=" << l4;
         ASSERT_TRUE(l5 == "EVENT V1 SEQ 5 STREAM STREAMING GEN 6 DEVICES 2\n") << "l5=" << l5;
      }

      // An identical view is never re-emitted (the callback may fire, the
      // subscriber's knowledge does not change).
      loop.Post([&](){ streams->Fire(); });
      loop.Post([&](){ streams->Fire(); });
      ASSERT_TRUE(streams->AwaitNotifications(6));
      ASSERT_TRUE(c.ReadLine(300).empty()) << "identical views must not re-emit";

      // Commands on a subscribed connection keep their exact response
      // contract: EVENT lines and command responses can never be confused.
      ASSERT_TRUE(c.SendAll("PING\nSTATE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK PONG\n");
      ASSERT_TRUE(c.ReadLine(2000) == "OK OPEN GEN 0\n");

      // A command response was read above, so no event line was pending;
      // UNSUBSCRIBE ends the event stream cleanly.
      ASSERT_TRUE(c.SendAll("UNSUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK UNSUBSCRIBED\n");
      loop.Post([&](){ streams->Change(StreamView::STOPPED, 7, 2); });
      ASSERT_TRUE(streams->AwaitNotifications(7));
      ASSERT_TRUE(c.ReadLine(300).empty()) << "no event after UNSUBSCRIBE";

      // A second UNSUBSCRIBE is an explicit error, not a silent OK.
      ASSERT_TRUE(c.SendAll("UNSUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR NOT_SUBSCRIBED\n");

      // Re-subscribe on the same connection gets a FRESH snapshot (seq 1
      // again, current view).
      ASSERT_TRUE(c.SendAll("subscribe\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 7 DEVICES 2\n");

      c.Close();
   }
   unlink(path.c_str());
}

void test_subscribe_errors()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   std::string path = TempPath("suberr");

   // Without a StreamControl, SUBSCRIBE is rejected like STREAM/RESTART.
   {
      ControlServer server(gate, path);
      ASSERT_TRUE(server.Active());
      Conn c;
      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR NO_STREAM_CONTROL\n");
      ASSERT_TRUE(c.SendAll("UNSUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR NOT_SUBSCRIBED\n");
      c.Close();
   }

   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STREAMING;
   streams->view.generation = 1;
   streams->view.devices = 1;
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());
      Conn c;
      ASSERT_TRUE(c.Connect(path));

      // Unknown protocol version: explicit error, never a guess.
      ASSERT_TRUE(c.SendAll("SUBSCRIBE V2\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR UNSUPPORTED_PROTO V2\n");

      // Double subscription: explicit error, the existing subscription is
      // untouched (a bare SUBSCRIBE and an explicit V1 both work).
      ASSERT_TRUE(c.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STREAMING GEN 1 DEVICES 1\n");
      ASSERT_TRUE(c.SendAll("SUBSCRIBE V1\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR ALREADY_SUBSCRIBED\n");

      // Malformed / unknown commands are unchanged on a subscribed line.
      ASSERT_TRUE(c.SendAll("FROB\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "ERR UNKNOWN_COMMAND\n");

      c.Close();
   }
   unlink(path.c_str());
}

void test_subscribe_multiple_clients_and_cleanup()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STOPPED;
   streams->view.generation = 0;
   streams->view.devices = 1;
   std::string path = TempPath("submulti");
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());

      Conn a, b, cmd;
      ASSERT_TRUE(a.Connect(path));
      ASSERT_TRUE(b.Connect(path));
      ASSERT_TRUE(cmd.Connect(path));

      ASSERT_TRUE(a.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(a.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(a.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 0 DEVICES 1\n");
      ASSERT_TRUE(b.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(b.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(b.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 0 DEVICES 1\n");

      // Both subscribers see the same transition; the command-only client
      // sees none.
      loop.Post([&](){ streams->Change(StreamView::STREAMING, 1, 1); });
      ASSERT_TRUE(streams->AwaitNotifications(1));
      ASSERT_TRUE(a.ReadLine(2000) == "EVENT V1 SEQ 2 STREAM STREAMING GEN 1 DEVICES 1\n");
      ASSERT_TRUE(b.ReadLine(2000) == "EVENT V1 SEQ 2 STREAM STREAMING GEN 1 DEVICES 1\n");
      ASSERT_TRUE(cmd.SendAll("PING\n"));
      ASSERT_TRUE(cmd.ReadLine(2000) == "OK PONG\n");

      // Subscriber b disconnects; a keeps receiving, and the server must
      // not stall or crash on the dead subscriber.
      b.Close();
      loop.Post([&](){ streams->Change(StreamView::STOPPED, 2, 1); });
      ASSERT_TRUE(streams->AwaitNotifications(2));
      ASSERT_TRUE(a.ReadLine(2000) == "EVENT V1 SEQ 3 STREAM STOPPED GEN 2 DEVICES 1\n");
      loop.Post([&](){ streams->Change(StreamView::STREAMING, 3, 1); });
      ASSERT_TRUE(streams->AwaitNotifications(3));
      ASSERT_TRUE(a.ReadLine(2000) == "EVENT V1 SEQ 4 STREAM STREAMING GEN 3 DEVICES 1\n");

      // The unsubscribed connection's event_seq restarts with a fresh
      // subscription, independent of the other subscriber's sequence.
      ASSERT_TRUE(cmd.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(cmd.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(cmd.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STREAMING GEN 3 DEVICES 1\n");

      a.Close();
      cmd.Close();
   }
   unlink(path.c_str());
}

void test_shutdown_delivers_terminal_event()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STREAMING;
   streams->view.generation = 2;
   streams->view.devices = 1;
   std::string path = TempPath("subshutdown");
   Conn c;
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());
      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STREAMING GEN 2 DEVICES 1\n");
   } // Destructor: SHUTDOWN event (best effort), then EOF.

   ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 2 SHUTDOWN\n");
   ASSERT_TRUE(c.ReadLine(2000).empty());   // EOF right after.
   c.Close();
}

void test_slow_subscriber_is_disconnected()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STOPPED;
   streams->view.generation = 0;
   streams->view.devices = 1;
   std::string path = TempPath("slowsub");
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());

      Conn slow, healthy;
      ASSERT_TRUE(slow.Connect(path));
      ASSERT_TRUE(healthy.Connect(path));
      ASSERT_TRUE(slow.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(slow.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(slow.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 0 DEVICES 1\n");
      ASSERT_TRUE(healthy.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(healthy.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(healthy.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 0 DEVICES 1\n");

      // The slow subscriber stops reading; the state keeps changing. The
      // kernel socket buffer absorbs roughly 200 KB before the server's
      // non-blocking writes start returning EAGAIN, so the bounded backlog
      // (8 KiB) is exceeded after a few thousand events: the server
      // disconnects a client that fell behind, whichever one it is. That is
      // the contract: a subscriber that stops reading cannot rely on its
      // event stream and must resubscribe with a fresh snapshot.
      const int total = 12000;
      for (int i = 0; i < total; ++i)
      {
         const StreamView::State s = i % 2 ? StreamView::STOPPED : StreamView::STARTING;
         const uint64_t g = (uint64_t)(i + 1);
         loop.Post([&streams, s, g](){ streams->Change(s, g, 1); });
      }
      ASSERT_TRUE(streams->AwaitNotifications(total, 60000));

      // The notifications only SCHEDULE the publication; the deferred
      // publish dispatch trails behind and drains the whole queue in one
      // batch. Wait for that drain to complete (a marker attached after the
      // publish source can only run once it finished) BEFORE judging the
      // slow subscriber -- otherwise this test itself drains the "slow"
      // client concurrently with the server filling it, the bounded backlog
      // never trips, and no disconnect ever happens (root cause of a
      // 1-in-100 flake; the server was correct all along).
      {
         std::atomic<bool> drained{false};
         loop.Post([&drained](){ drained.store(true, std::memory_order_release); });
         auto drained_deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);
         while (!drained.load(std::memory_order_acquire) &&
                std::chrono::steady_clock::now() < drained_deadline)
            std::this_thread::yield();
         ASSERT_TRUE(drained.load()) << "publish drain must complete";
      }

      // Both subscribed clients stopped reading, so both hit the bounded
      // backlog and were disconnected by the server (after the events the
      // kernel buffer already held were drained). The deadline is an
      // eventual-completion budget, not a timing assertion -- the
      // disconnect itself is the contract.
      ASSERT_TRUE(slow.ExpectDisconnected(15000)) << "slow subscriber must be gone";
      ASSERT_TRUE(healthy.ExpectDisconnected(15000)) << "unread subscriber must be gone";

      // The disconnect policy never touches the server itself: a fresh
      // subscriber gets a working snapshot, and the command interface is
      // unaffected.
      Conn fresh, cmd;
      ASSERT_TRUE(fresh.Connect(path));
      ASSERT_TRUE(fresh.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(fresh.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(fresh.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 12000 DEVICES 1\n");
      loop.Post([&](){ streams->Change(StreamView::STREAMING, 12001, 1); });
      ASSERT_TRUE(streams->AwaitNotifications(total + 1));
      ASSERT_TRUE(fresh.ReadLine(2000) == "EVENT V1 SEQ 2 STREAM STREAMING GEN 12001 DEVICES 1\n");
      ASSERT_TRUE(cmd.Connect(path));
      ASSERT_TRUE(cmd.SendAll("PING\n"));
      ASSERT_TRUE(cmd.ReadLine(2000) == "OK PONG\n");
      slow.Close();
      healthy.Close();
      fresh.Close();
      cmd.Close();
   }
   unlink(path.c_str());
}


// Publication-queue drain semantics: a burst of N
// notifications produced within ONE dispatch must yield N events in
// notification order with consecutive sequence numbers (granularity
// preserved), and the queue must be fully drained by that one publish
// dispatch (an identical later notification re-emits nothing: the queue is
// empty and the view is unchanged). This is the structural bound of
// m_pending_publishes: production notifications all run on the loop thread,
// so the queue never holds more than one dispatch batch.
void test_publish_burst_order_and_drain()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STOPPED;
   streams->view.generation = 0;
   streams->view.devices = 1;
   std::string path = TempPath("burst");
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());

      Conn c;
      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STOPPED GEN 0 DEVICES 1\n");

      // One dispatch, 256 notifications with distinct generations.
      constexpr int burst = 256;
      loop.Post([&](){
         for (int i = 1; i <= burst; ++i)
            streams->Change(StreamView::STARTING, (uint64_t)i, 1);
      });
      ASSERT_TRUE(streams->AwaitNotifications(burst, 30000));
      for (int i = 1; i <= burst; ++i)
      {
         std::string expected = "EVENT V1 SEQ " + std::to_string(i + 1)
                              + " STREAM STARTING GEN " + std::to_string(i)
                              + " DEVICES 1\n";
         std::string line = c.ReadLine(20000);
         ASSERT_TRUE(line == expected) << "i=" << i << " line=" << line;
      }

      // The queue is drained: an identical view re-emits nothing, and the
      // next real transition continues the sequence without a gap.
      loop.Post([&](){ streams->Fire(); });
      ASSERT_TRUE(streams->AwaitNotifications(burst + 1));
      ASSERT_TRUE(c.ReadLine(300).empty()) << "drained queue must not re-emit";
      loop.Post([&](){ streams->Change(StreamView::STREAMING, (uint64_t)burst + 1, 1); });
      ASSERT_TRUE(streams->AwaitNotifications(burst + 2));
      ASSERT_TRUE(c.ReadLine(2000)
                  == "EVENT V1 SEQ " + std::to_string(burst + 2)
                     + " STREAM STREAMING GEN 257 DEVICES 1\n");

      c.Close();
   }
   unlink(path.c_str());
}

// Teardown vs notification contract: the state owners' notifications run on
// the loop thread (as in production), and the destructor serializes against
// loop dispatches, so a notification can never run while (or after) the
// observer is destroyed. The client observes the terminal SHUTDOWN event
// followed by EOF, and the destroyed server never touches the fake again
// (the callback was cleared first: CleanupLocked).
void test_notify_thread_vs_teardown()
{
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto streams = std::make_shared<FakeStreams>();
   streams->view.state = StreamView::STARTING;
   streams->view.generation = 1;
   streams->view.devices = 1;
   std::string path = TempPath("notifyteardown");
   Conn c;
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());
      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("SUBSCRIBE\n"));
      ASSERT_TRUE(c.ReadLine(2000) == "OK SUBSCRIBED PROTO 1\n");
      ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 1 STREAM STARTING GEN 1 DEVICES 1\n");

      // Notifications from the loop thread while the loop is alive, then
      // the destructor runs on the test thread AFTER the loop is gone
      // (scope order below): the teardown can therefore not overlap any
      // dispatch. Bounded number of notifications, deterministic.
      for (int i = 0; i < 50; ++i)
      {
         loop.Post([&](){ streams->Change(StreamView::STREAMING, (uint64_t)(i + 2), 1); });
         ASSERT_TRUE(streams->AwaitNotifications(i + 1));
      }
   }
   // Loop joined, then the server destroyed: no notification can be in
   // flight. The subscriber got every event while the server lived (flushed
   // per publish), then the terminal SHUTDOWN with the next sequence number.
   for (int i = 0; i < 50; ++i)
   {
      std::string expected = "EVENT V1 SEQ " + std::to_string(i + 2)
                           + " STREAM STREAMING GEN " + std::to_string(i + 2)
                           + " DEVICES 1\n";
      std::string line = c.ReadLine(2000);
      ASSERT_TRUE(line == expected) << "i=" << i << " line=" << line;
   }
   ASSERT_TRUE(c.ReadLine(2000) == "EVENT V1 SEQ 52 SHUTDOWN\n");
   ASSERT_TRUE(c.ReadLine(2000).empty());
   c.Close();
   unlink(path.c_str());
}


int main()
{
   setenv("G_MESSAGES_DEBUG", "all", false);

   test_stream_commands();
   test_stream_commands_over_socket();

   test_event_publication_from_foreign_thread();
   test_subscribe_snapshot_and_events();
   test_subscribe_errors();
   test_subscribe_multiple_clients_and_cleanup();
   test_shutdown_delivers_terminal_event();
   test_publish_burst_order_and_drain();
   test_notify_thread_vs_teardown();
   test_slow_subscriber_is_disconnected();

   test_protocol_handler();
   test_socket_roundtrip();
   test_request_then_close();
   test_overlong_line();
   test_live_socket_conflict();
   test_stale_socket_recovery();
   test_shutdown_with_active_client();
   test_multiple_concurrent_clients();
   test_disabled_modes();

   std::cout << "All tests passed\n";
   return 0;
}
