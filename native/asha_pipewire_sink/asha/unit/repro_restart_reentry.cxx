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
#include "MockSide.hh"
#include "../Device.hh"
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



namespace
{
   // The production wiring of Asha (Asha.cxx:267 + Asha.hh:70), reduced to one
   // real Device: the Device's state-changed callback feeds NotifyStreamChanged(),
   // ViewStream() derives the aggregate from the real Device, and RestartStream()
   // calls the real Device::Restart() -- exactly what Asha::RestartStream does.
   struct OneDeviceStreams: public StreamControl
   {
      std::shared_ptr<Device> d;
      explicit OneDeviceStreams(std::shared_ptr<Device> dev): d(std::move(dev))
      {
         d->SetStateChangedCallback([this](){ NotifyStreamChanged(); });
      }
      StreamView ViewStream() override
      {
         StreamView v; v.devices = 1; v.generation = d->StreamGeneration();
         switch (d->State())
         {
         case Device::STREAMING: v.state = StreamView::STREAMING; break;
         case Device::STOPPED:   v.state = StreamView::STOPPED;   break;
         default:                v.state = StreamView::STARTING;  break;
         }
         return v;
      }
      RestartResult RestartStream() override { return d->Restart(); }
   };
}

int main()
{
   setenv("G_MESSAGES_DEBUG", "all", false);
   LoopThread loop;
   auto gate = std::make_shared<ForwardingGate>();
   auto dev = std::make_shared<Device>("Repro", std::make_shared<ForwardingGate>());
   auto left = std::make_shared<MockSide>();
   left->SetProps(true, 1234);
   left->Reset();
   dev->AddSide("left", left);                       // -> STOPPED
   // Device::StreamStart() marshals when the caller does not own the default
   // main context (the loop below runs on another thread), so drive the
   // setup through the main-thread Restart() API instead: on a STOPPED
   // device it goes straight to StreamStartImpl() on this thread.
   ASSERT_TRUE(dev->Restart() == RestartResult::ACCEPTED);  // -> START_STREAMING
   left->FinishCall(MockSide::START, true);         // -> STREAMING (generation 1)
   ASSERT_TRUE(dev->State() == Device::STREAMING);

   auto streams = std::make_shared<OneDeviceStreams>(dev);
   std::string path = TempPath("reentry");
   {
      ControlServer server(gate, path, streams);
      ASSERT_TRUE(server.Active());
      Conn c;
      ASSERT_TRUE(c.Connect(path));
      ASSERT_TRUE(c.SendAll("STREAM\n"));
      std::string r = c.ReadLine(3000);
      printf("STREAM  -> '%s'\n", r.c_str());
      ASSERT_TRUE(r == "OK STREAM STREAMING GEN 1 DEVICES 1\n");
      printf("sending RESTART (production Device::Restart under the control-socket dispatch)...\n");
      fflush(stdout);
      ASSERT_TRUE(c.SendAll("RESTART\n"));
      r = c.ReadLine(5000);
      printf("RESTART -> '%s'\n", r.c_str());
      ASSERT_TRUE(r.rfind("OK RESTART ACCEPTED", 0) == 0) << "no reply within 5 s: control server main-loop dispatch is stuck";
      c.Close();
   }
   unlink(path.c_str());
   printf("PASS: RESTART answered\n");
   return 0;
}
