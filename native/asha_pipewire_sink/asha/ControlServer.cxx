#include "ControlServer.hh"

#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <unistd.h>
#include <cerrno>
#include <thread>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include <glib.h>
#include <glib-unix.h>

using namespace asha;

namespace
{
   std::string Trim(const std::string& s)
   {
      size_t b = s.find_first_not_of(" \t\r\n");
      if (b == std::string::npos)
         return {};
      size_t e = s.find_last_not_of(" \t\r\n");
      return s.substr(b, e - b + 1);
   }

   std::string Upper(const std::string& s)
   {
      std::string ret(s);
      for (auto& c : ret)
         c = g_ascii_toupper(c);
      return ret;
   }

   // Create every missing directory component of path with 0700 perms.
   bool MakePrivateDirs(const std::string& path)
   {
      std::string dir = path;
      auto pos = dir.find_last_of('/');
      if (pos == std::string::npos)
         return true;
      dir.resize(pos);
      if (dir.empty())
         return true;
      std::string partial;
      size_t start = 0;
      while (start <= dir.size())
      {
         size_t slash = dir.find('/', start);
         partial = dir.substr(0, slash == std::string::npos ? dir.size() : slash);
         if (!partial.empty() && mkdir(partial.c_str(), 0700) != 0 && errno != EEXIST)
            return false;
         if (slash == std::string::npos)
            break;
         start = slash + 1;
      }
      struct stat st{};
      if (stat(dir.c_str(), &st) != 0 || !S_ISDIR(st.st_mode))
         return false;
      return true;
   }
}


std::string ControlServer::DefaultSocketPath()
{
   const char* xdg = getenv("XDG_RUNTIME_DIR");
   if (!xdg || !*xdg)
      return {};
   return std::string(xdg) + "/asha_pipewire_sink/control.sock";
}


std::string ControlServer::HandleRequest(const std::string& line, ForwardingGate& gate,
                                         StreamControl* streams)
{
   std::string req = Upper(Trim(line));
   if (req.empty())
      return "ERR EMPTY";

   if (req == "PING")
      return "OK PONG";

   if (req == "STATE")
   {
      GateView view = gate.View();
      g_debug("Control request STATE -> %s gen %lu",
              view.held ? "HELD" : "OPEN", (unsigned long)view.generation);
      return view.held ? "OK HELD GEN " + std::to_string(view.generation)
                       : "OK OPEN GEN " + std::to_string(view.generation);
   }

   if (req == "HOLD")
   {
      uint64_t gen = gate.Hold();
      g_info("Forwarding HELD (control request, generation %lu). The PipeWire sink stays "
             "active; audio is discarded instead of forwarded.", (unsigned long)gen);
      return "OK HELD GEN " + std::to_string(gen);
   }

   if (req == "RELEASE")
   {
      uint64_t gen = gate.Release();
      g_info("Forwarding RELEASED (control request, generation %lu). Fresh audio is "
             "forwarded; audio captured before or during the hold was discarded.",
             (unsigned long)gen);
      return "OK OPEN GEN " + std::to_string(gen);
   }

   if (req == "STREAM")
   {
      if (!streams)
         return "ERR NO_STREAM_CONTROL";
      StreamView view = streams->ViewStream();
      g_debug("Control request STREAM -> %s gen %lu devices %zu",
              StreamView::StateStr(view.state), (unsigned long)view.generation, view.devices);
      return std::string("OK STREAM ") + StreamView::StateStr(view.state)
             + " GEN " + std::to_string(view.generation)
             + " DEVICES " + std::to_string(view.devices);
   }

   if (req == "RESTART")
   {
      if (!streams)
         return "ERR NO_STREAM_CONTROL";
      RestartResult result = streams->RestartStream();
      const char* word = result == RestartResult::ACCEPTED ? "ACCEPTED"
                       : result == RestartResult::ALREADY ? "ALREADY" : "NONE";
      StreamView view = streams->ViewStream();
      g_info("ASHA stream restart (control request): %s (stream generation %lu)",
             word, (unsigned long)view.generation);
      return std::string("OK RESTART ") + word + " GEN " + std::to_string(view.generation);
   }

   g_warning("Control request rejected: unknown command '%s'", Trim(line).c_str());
   return "ERR UNKNOWN_COMMAND";
}


ControlServer::ControlServer(const std::shared_ptr<ForwardingGate>& gate, const std::string& path,
                             const std::shared_ptr<StreamControl>& streams)
   :m_gate{gate}
   ,m_streams{streams}
   ,m_path{path}
{
   // Event publication: the state owners notify this server from wherever a
   // transition actually happens. In production that is the main loop
   // thread: D-Bus/GATT callbacks, device-set changes and the control-socket
   // dispatch itself (RESTART -> Device::Restart -> NotifyChanged while
   // OnClientReady holds m_mutex), and the PipeWire thread's state_changed
   // is marshalled onto the main loop by Device::StreamStart/StreamStop
   // before any state changes (Device.hh, "Threading"), so NotifyChanged
   // fires on the loop thread. The notification therefore only SCHEDULES a
   // publication: SchedulePublish() attaches a one-shot idle source and
   // OnPublishReady() publishes on the main loop thread. Publishing inline
   // from this callback had two defects, both fixed by the deferral:
   // - a control-socket RESTART holds m_mutex while Device::Restart()
   //   notifies; an inline publish re-locks m_mutex on the same thread and
   //   deadlocks the main loop (the deadlock this server shipped with),
   // - ViewStream() would run on the PipeWire thread, racing the main
   //   loop's device set changes (Asha::m_devices).
   // The callback is cleared again in CleanupLocked before this object is
   // destroyed, and any still-pending publish source is detached first (see
   // DetachSourcesLocked), so it can never fire on a dangling 'this'. (The
   // unit tests schedule their state changes onto the main loop -- and one
   // of them, onto a foreign thread -- for exactly the same reasons.)
   if (m_streams)
   {
      m_streams->SetStreamChangedCallback([this](){ SchedulePublish(); });
   }

   if (path.empty() || path == "none")
   {
      g_info("Control socket disabled by configuration; audio forwarding cannot be "
             "held at runtime.");
      return;
   }

   if (path.size() >= sizeof(sockaddr_un::sun_path))
   {
      g_warning("Control socket path too long (%zu bytes), control interface disabled: %s",
                path.size(), path.c_str());
      return;
   }

   if (!MakePrivateDirs(path))
   {
      g_warning("Unable to create directory for control socket %s: %s",
                path.c_str(), strerror(errno));
      return;
   }

   // If a socket file already exists, only take it over when it is stale.
   // A live socket means another sink instance owns it.
   struct stat st{};
   if (lstat(path.c_str(), &st) == 0)
   {
      int probe = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
      bool live = false;
      if (probe >= 0)
      {
         sockaddr_un paddr{};
         paddr.sun_family = AF_UNIX;
         strncpy(paddr.sun_path, path.c_str(), sizeof(paddr.sun_path) - 1);
         live = (connect(probe, (const sockaddr*)&paddr, sizeof(paddr)) == 0);
         close(probe);
      }
      if (live)
      {
         g_warning("Control socket %s is owned by another process; control interface "
                   "disabled for this instance.", path.c_str());
         return;
      }
      g_info("Removing stale control socket %s", path.c_str());
      unlink(path.c_str());
   }

   m_listen_fd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
   if (m_listen_fd < 0)
   {
      g_warning("socket(AF_UNIX) failed for control socket: %s", strerror(errno));
      return;
   }

   sockaddr_un addr{};
   addr.sun_family = AF_UNIX;
   strncpy(addr.sun_path, path.c_str(), sizeof(addr.sun_path) - 1);
   if (bind(m_listen_fd, (const sockaddr*)&addr, sizeof(addr)) != 0)
   {
      g_warning("bind(%s) failed for control socket: %s", path.c_str(), strerror(errno));
      CleanupLocked();
      return;
   }
   m_bound = true;

   // Only the owning user may talk to the gate.
   chmod(path.c_str(), 0600);

   if (listen(m_listen_fd, 8) != 0)
   {
      g_warning("listen(%s) failed for control socket: %s", path.c_str(), strerror(errno));
      CleanupLocked();
      return;
   }

   m_listen_watch = g_unix_fd_add(m_listen_fd, G_IO_IN, OnListenReady, this);
   g_info("Control socket listening at %s (commands: HOLD, RELEASE, STATE, PING, STREAM, RESTART)", path.c_str());
}


ControlServer::~ControlServer()
{
   // Stop the dispatch callbacks first. Then serialize the teardown with
   // any main loop dispatch that may still be running or pending, so that
   // no callback can ever touch freed state:
   //
   // - If the default main context is not owned by another thread (the
   //   normal case: the application main loop has already been quit), the
   //   teardown runs inline.
   // - If the loop is running on another thread, the teardown is queued via
   //   g_main_context_invoke() and therefore runs between dispatches on
   //   that very thread. This waits until it has executed.
   m_stopped = true;
   GMainContext* ctx = g_main_context_default();
   if (g_main_context_acquire(ctx))
   {
      std::lock_guard<std::mutex> lock(m_mutex);
      DetachSourcesLocked();
      CleanupLocked();
      g_main_context_release(ctx);
      return;
   }

   // The context is owned by a running loop elsewhere. Queue the teardown
   // onto it and wait; dispatches are short (non-blocking I/O only), so
   // this completes promptly. Waiting is the safe choice: freeing while a
   // queued dispatch could still run would be a use-after-free.
   //
   // Handoff discipline (ThreadSanitizer-clean by construction): every word
   // of the handoff block is touched ONLY through release/acquire atomics,
   // so the happens-before edges live in the C++ memory model itself and
   // not in glib's internal callback delivery:
   // - the destructor stores the target pointer with release, then queues
   //   the invoke; the lambda loads it with acquire, so the destructor's
   //   prior writes (the target object's members) are visible to it;
   // - the lambda stores done with release as its VERY LAST touch of the
   //   block (in particular after releasing the object mutex: the waiter
   //   may destroy this object and even construct another ControlServer at
   //   the same address while the lambda is still finishing -- an unlock
   //   landing after that would race the next object's mutex, found by
   //   ThreadSanitizer);
   // - the waiter acquire-loads done before deleting the block, so the
   //   lambda has no access left when the memory is freed.
   struct Teardown
   {
      std::atomic<ControlServer*> self{nullptr};
      std::atomic<bool> done{false};
   };
   auto* td = new Teardown{};
   td->self.store(this, std::memory_order_release);
   g_main_context_invoke(ctx, [](gpointer d) -> gboolean {
      auto* t = (Teardown*)d;
      ControlServer* self = t->self.load(std::memory_order_acquire);
      {
         std::lock_guard<std::mutex> lock(self->m_mutex);
         self->DetachSourcesLocked();
         self->CleanupLocked();
      }
      t->done.store(true, std::memory_order_release);
      return G_SOURCE_REMOVE;
   }, td);

   while (!td->done.load(std::memory_order_acquire))
      std::this_thread::yield();
   delete td;
}


void ControlServer::SchedulePublish()
{
   // Called from the stream state owners on any thread -- in production the
   // main loop thread (possibly from inside a dispatch that holds m_mutex:
   // RESTART -> Device::Restart -> NotifyChanged), and by the test fakes
   // from a foreign thread -- so this takes m_notify_mutex only, never
   // m_mutex. ViewStream() is likewise free of m_mutex, so reading it here
   // while m_mutex is held is safe.
   std::lock_guard<std::mutex> lock(m_notify_mutex);
   if (m_stopped || !m_streams)
      return;
   // One job per notification, in notification order. On the main loop
   // thread the view is snapshotted right here -- exactly what the inline
   // publication used to read, which preserves the old observable
   // granularity (every transition contributes its own event, in order,
   // even when several notifications land in one poll batch). From a
   // foreign thread -- possible for a state owner that notifies off the
   // loop (the unit tests exercise this; production marshals earlier, in
   // Device) -- ViewStream() must NOT run here: the device set it iterates
   // is owned by the main loop. Such a job is published by deriving the
   // view on the loop thread at publish time.
   PendingPublish job;
   job.has_view = g_main_context_is_owner(g_main_context_default());
   if (job.has_view)
      job.view = m_streams->ViewStream();
   m_pending_publishes.push_back(job);
   if (m_publish_scheduled)
      return;
   // G_PRIORITY_HIGH places the publish ahead of every other ready source
   // (I/O dispatches and default-priority idles alike), which is as close
   // to the old inline timing as a deferred source can get. Ordering and
   // granularity do not depend on it -- the job queue preserves both -- so
   // this is a latency choice, not a correctness one. The source is
   // one-shot, non-blocking and self-removing, so a high priority cannot
   // starve the loop.
   // g_idle_add_full attaches to the default main context and is
   // thread-safe; the source dispatches on the loop thread. 'this' stays
   // valid: the destructor sets m_stopped before detaching its sources, and
   // DetachSourcesLocked removes this source while it is still pending --
   // both under m_notify_mutex, so scheduling and teardown cannot
   // interleave.
   m_publish_watch = g_idle_add_full(G_PRIORITY_HIGH, OnPublishReady, this, nullptr);
   m_publish_scheduled = true;
}


gboolean ControlServer::OnPublishReady(gpointer data)
{
   auto* self = (ControlServer*)data;
   std::vector<PendingPublish> jobs;
   {
      // Consume the scheduling token and drain the queued jobs. If this
      // dispatch IS the pending source, clear the id so the teardown does
      // not g_source_remove() an already dispatched id (a stale id makes
      // glib report a critical).
      std::lock_guard<std::mutex> lock(self->m_notify_mutex);
      self->m_publish_scheduled = false;
      guint cur = g_source_get_id(g_main_current_source());
      if (cur != 0 && self->m_publish_watch == cur)
         self->m_publish_watch = 0;
      jobs.swap(self->m_pending_publishes);
   }
   // m_notify_mutex is released BEFORE m_mutex is taken: the teardown paths
   // hold m_mutex and then take m_notify_mutex, so nesting it the other way
   // round here could deadlock. Nothing beyond the token and the job queue
   // is touched under m_notify_mutex.
   //
   // 'this' cannot be freed between the two locks: a destructor can only
   // complete while no dispatch of the default context is in flight (either
   // it acquired the context itself, or it queued its teardown onto the
   // loop thread via g_main_context_invoke(), which runs after this
   // dispatch returns).
   std::lock_guard<std::mutex> lock(self->m_mutex);
   // No m_stopped early-return: the destructor is serialized against
   // dispatches (it either owns the context itself -- and then it already
   // detached this source -- or its teardown is queued behind this
   // dispatch), so 'this' and its clients are alive here and the drained
   // jobs must be published even when the destructor has already started.
   // Discarding them silently lost the last accepted notification's event
   // (its job was drained, then dropped, and the SHUTDOWN event took its
   // sequence number). CleanupLocked then drains the remaining queue.
   if (!self->m_streams)
      return G_SOURCE_REMOVE;
   for (auto& job : jobs)
   {
      // A foreign-thread job derives the view HERE, on the loop thread,
      // serialized with every device-set mutation; a loop-thread job uses
      // the snapshot taken at notification time. Either way the published
      // view is ordered with the other jobs and never derived off the
      // loop thread.
      StreamView view = job.has_view ? job.view : self->m_streams->ViewStream();
      self->PublishStreamEventLocked(view);
   }
   return G_SOURCE_REMOVE;
}


void ControlServer::DetachSourcesLocked()
{
   // Remove every main loop source so that no further dispatch can happen
   // for this object. Called with the context either owned by the calling
   // thread or from the loop thread itself.
   if (m_listen_watch)
   {
      g_source_remove(m_listen_watch);
      m_listen_watch = 0;
   }
   for (auto& kv : m_clients)
   {
      if (kv.second.watch)
      {
         g_source_remove(kv.second.watch);
         kv.second.watch = 0;
      }
   }
   // The deferred publish source, if one is still pending. m_notify_mutex
   // nests safely here (lock order m_mutex -> m_notify_mutex;
   // OnPublishReady never holds m_notify_mutex while taking m_mutex).
   {
      std::lock_guard<std::mutex> lock(m_notify_mutex);
      if (m_publish_watch)
      {
         g_source_remove(m_publish_watch);
         m_publish_watch = 0;
      }
      m_publish_scheduled = false;
   }
}


void ControlServer::CleanupLocked()
{
   // Detach the state owners' change callback FIRST: after this no state
   // transition can invoke this object, and the destructor cannot race a
   // publication (both teardown paths call CleanupLocked).
   if (m_streams)
      m_streams->SetStreamChangedCallback(nullptr);

   // A notification that was accepted but whose publish dispatch had not
   // run yet must not vanish silently: drain the queued jobs here and
   // publish them in order, BEFORE the SHUTDOWN event (which takes the
   // next sequence number). Both teardown paths have already detached the
   // publish source (DetachSourcesLocked) and are serialized against
   // dispatches, so publishing inline under m_mutex is safe and cannot
   // interleave with OnPublishReady.
   {
      std::vector<PendingPublish> jobs;
      {
         std::lock_guard<std::mutex> lock(m_notify_mutex);
         jobs.swap(m_pending_publishes);
         m_publish_scheduled = false;
         m_publish_watch = 0;
      }
      for (auto& job : jobs)
      {
         StreamView view = job.has_view ? job.view : m_streams->ViewStream();
         PublishStreamEventLocked(view);
      }
   }

   m_shutdown_events = true;
   // Best-effort terminal event for subscribers. EOF (which follows when the
   // sockets close below) remains the authoritative shutdown signal: a sink
   // killed outright cannot deliver anything, so consumers must treat EOF
   // and SHUTDOWN identically -- as unavailability, never as readiness.
   for (auto& kv : m_clients)
   {
      if (kv.second.subscribed)
      {
         QueueResponseLocked(kv.second,
            "EVENT V1 SEQ " + std::to_string(kv.second.event_seq + 1) + " SHUTDOWN");
      }
   }
   for (auto& kv : m_clients)
      FlushClientLocked(kv.second);

   if (m_listen_fd >= 0)
   {
      close(m_listen_fd);
      m_listen_fd = -1;
   }
   for (auto& kv : m_clients)
      close(kv.second.fd);
   m_clients.clear();
   // Only remove the socket file if we actually bound it. If we disabled
   // ourselves because another live instance owns the path, the file is
   // theirs and must survive our destructor.
   if (m_bound && !m_path.empty() && m_path != "none")
      unlink(m_path.c_str());
}


gboolean ControlServer::OnListenReady(int fd, GIOCondition cond, gpointer data)
{
   (void)fd;
   (void)cond;
   auto* self = (ControlServer*)data;
   std::lock_guard<std::mutex> lock(self->m_mutex);
   if (self->m_stopped)
   {
      // This G_SOURCE_REMOVE destroys the dispatching source; if it is the
      // stored listen watch, clear the id so the teardown does not remove
      // it a second time (a stale id makes glib report a critical).
      guint cur = g_source_get_id(g_main_current_source());
      if (cur != 0 && self->m_listen_watch == cur)
         self->m_listen_watch = 0;
      return G_SOURCE_REMOVE;
   }
   return self->AcceptClientsLocked() ? G_SOURCE_CONTINUE : G_SOURCE_REMOVE;
}


gboolean ControlServer::OnClientReady(int fd, GIOCondition cond, gpointer data)
{
   auto* self = (ControlServer*)data;
   std::lock_guard<std::mutex> lock(self->m_mutex);
   if (self->m_stopped)
   {
      // This G_SOURCE_REMOVE destroys the dispatching source; if it is the
      // client's current watch, clear the id so the teardown does not
      // remove it a second time (a stale id makes glib report a critical).
      // Other clients' sources stay live and are removed by
      // DetachSourcesLocked().
      guint cur = g_source_get_id(g_main_current_source());
      auto stopped = self->m_clients.find(fd);
      if (cur != 0 && stopped != self->m_clients.end()
          && stopped->second.watch == cur)
         stopped->second.watch = 0;
      return G_SOURCE_REMOVE;
   }

   auto it = self->m_clients.find(fd);
   if (it == self->m_clients.end())
      return G_SOURCE_REMOVE;

   if (cond & (G_IO_HUP | G_IO_ERR | G_IO_NVAL))
   {
      // The peer hung up. Drain anything already readable so that requests
      // sent just before the close are still processed, including a final
      // line without a trailing newline. Responses are flushed on a
      // best-effort basis; if the peer is gone, the client sees EOF either
      // way.
      char buf[512];
      bool overlong = false;
      while (true)
      {
         ssize_t n = ::read(fd, buf, sizeof(buf));
         if (n <= 0)
            break;
         it->second.inbuf.append(buf, (size_t)n);
         if (it->second.inbuf.size() > MAX_LINE * 2)
         {
            overlong = true;
            break;
         }
      }
      if (overlong)
         self->QueueResponseLocked(it->second, "ERR LINE_TOO_LONG");
      else
         self->ProcessBufferedLinesLocked(it->second, true);
      self->FlushClientLocked(it->second);
      self->CloseClientLocked(fd);
      return G_SOURCE_REMOVE;
   }

   if (cond & G_IO_IN)
   {
      if (!self->HandleClientReadableLocked(it->second))
      {
         self->CloseClientLocked(fd);
         return G_SOURCE_REMOVE;
      }
   }

   if ((cond & G_IO_OUT) && !it->second.outbuf.empty())
      self->FlushClientLocked(it->second);

   // Re-arm with G_IO_OUT only while output is pending.
   self->RearmClientLocked(it->second);

   return G_SOURCE_CONTINUE;
}


gboolean ControlServer::AcceptClientsLocked()
{
   while (true)
   {
      int fd = accept4(m_listen_fd, nullptr, nullptr, SOCK_NONBLOCK | SOCK_CLOEXEC);
      if (fd < 0)
      {
         if (errno == EINTR)
            continue;
         if (errno != EAGAIN && errno != EWOULDBLOCK)
            g_warning("accept() failed on control socket: %s", strerror(errno));
         return true;
      }
      Client c;
      c.fd = fd;
      m_clients.emplace(fd, std::move(c));
      RearmClientLocked(m_clients[fd]);
      g_debug("Control client connected (fd %d)", fd);
   }
}


// Process every complete line in the client's input buffer. If final is
// set, a trailing fragment without a newline is processed too (EOF or
// hangup: no more data will arrive).
void ControlServer::ProcessBufferedLinesLocked(Client& c, bool final)
{
   size_t start = 0;
   while (true)
   {
      size_t nl = c.inbuf.find('\n', start);
      if (nl == std::string::npos)
         break;
      std::string line = c.inbuf.substr(start, nl - start);
      start = nl + 1;
      bool handled = false;
      HandleControlLineLocked(c, line, &handled);
      if (!handled)
         QueueResponseLocked(c, HandleRequest(line, *m_gate, m_streams.get()));
   }
   c.inbuf.erase(0, start);

   if (final && !c.inbuf.empty())
   {
      bool handled = false;
      HandleControlLineLocked(c, c.inbuf, &handled);
      if (!handled)
         QueueResponseLocked(c, HandleRequest(c.inbuf, *m_gate, m_streams.get()));
      c.inbuf.clear();
   }
}


// Per-connection commands: SUBSCRIBE / UNSUBSCRIBE. Everything else falls
// through to the pure HandleRequest (HOLD/RELEASE/STATE/PING/STREAM/RESTART
// and the error paths), so the existing protocol is untouched.
void ControlServer::HandleControlLineLocked(Client& c, const std::string& line, bool* handled)
{
   const std::string req = Upper(Trim(line));
   if (req == "SUBSCRIBE" || req.rfind("SUBSCRIBE ", 0) == 0)
   {
      *handled = true;
      SubscribeClientLocked(c, req.size() > 9 ? req.substr(10) : std::string());
   }
   else if (req == "UNSUBSCRIBE")
   {
      *handled = true;
      UnsubscribeClientLocked(c);
   }
}


void ControlServer::SubscribeClientLocked(Client& c, const std::string& args)
{
   if (!m_streams)
   {
      QueueResponseLocked(c, "ERR NO_STREAM_CONTROL");
      return;
   }
   // Protocol negotiation: only V1 exists. A bare SUBSCRIBE means V1.
   std::string version = Upper(Trim(args));
   if (!version.empty() && version != "V1" && version != "1")
   {
      QueueResponseLocked(c, "ERR UNSUPPORTED_PROTO " + version);
      return;
   }
   if (c.subscribed)
   {
      QueueResponseLocked(c, "ERR ALREADY_SUBSCRIBED");
      return;
   }

   // Atomic subscribe-and-snapshot: registration and the snapshot happen in
   // this one dispatch. The state owners run on the same main loop, so any
   // transition is either already inside the snapshot or produces a later
   // event with a greater sequence number. No lost wakeup is possible, and
   // a successful subscription is NOT readiness: the consumer evaluates the
   // snapshot against its own baseline.
   c.subscribed = true;
   c.event_seq = 0;
   c.has_view = false;
   c.last_view = {};
   StreamView view = m_streams->ViewStream();
   g_debug("Control client (fd %d) subscribed (proto 1): snapshot %s gen %lu devices %zu",
           c.fd, StreamView::StateStr(view.state), (unsigned long)view.generation, view.devices);
   QueueResponseLocked(c, "OK SUBSCRIBED PROTO 1");
   QueueEventLocked(c, view);
   FlushClientLocked(c);
}


void ControlServer::UnsubscribeClientLocked(Client& c)
{
   if (!c.subscribed)
   {
      QueueResponseLocked(c, "ERR NOT_SUBSCRIBED");
      return;
   }
   c.subscribed = false;
   c.has_view = false;
   QueueResponseLocked(c, "OK UNSUBSCRIBED");
}


void ControlServer::QueueEventLocked(Client& c, const StreamView& view)
{
   ++c.event_seq;
   c.last_view = view;
   c.has_view = true;
   QueueResponseLocked(c, std::string("EVENT V1 SEQ ") + std::to_string(c.event_seq)
                          + " STREAM " + StreamView::StateStr(view.state)
                          + " GEN " + std::to_string(view.generation)
                          + " DEVICES " + std::to_string(view.devices));
}


void ControlServer::PublishStreamEventLocked(const StreamView& view)
{
   if (m_shutdown_events)
      return;
   std::vector<int> drop;
   for (auto& kv : m_clients)
   {
      Client& c = kv.second;
      if (!c.subscribed)
         continue;
      if (c.has_view && c.last_view.state == view.state
          && c.last_view.generation == view.generation
          && c.last_view.devices == view.devices)
         continue;   // no information change: never re-emit an identical view
      QueueEventLocked(c, view);
      if (c.outbuf.size() > MAX_EVENT_BACKLOG)
      {
         // The subscriber stopped reading. Its event stream can no longer be
         // trusted, so it is disconnected and must resubscribe with a fresh
         // snapshot. Non-blocking by construction: this only drops a buffer.
         g_warning("Control client (fd %d) fell behind (%zu bytes of events); "
                   "disconnecting. It must reconnect, resubscribe and re-read "
                   "the state.", c.fd, c.outbuf.size());
         drop.push_back(kv.first);
      }
   }
   for (int fd : drop)
   {
      FlushClientLocked(m_clients[fd]);
      CloseClientLocked(fd);
   }
   if (drop.empty())
   {
      for (auto& kv : m_clients)
      {
         if (kv.second.subscribed && !kv.second.outbuf.empty())
            FlushClientLocked(kv.second);
      }
   }
   // Note: FlushClientLocked is best-effort and non-blocking; whatever does
   // not fit the socket now drains via the client's G_IO_OUT watch.
}


bool ControlServer::HandleClientReadableLocked(Client& c)
{
   char buf[512];
   while (true)
   {
      ssize_t n = ::read(c.fd, buf, sizeof(buf));
      if (n > 0)
      {
         c.inbuf.append(buf, (size_t)n);
         if (c.inbuf.size() > MAX_LINE * 2)
         {
            g_warning("Control client sent an overlong line; closing connection.");
            QueueResponseLocked(c, "ERR LINE_TOO_LONG");
            FlushClientLocked(c);
            return false;
         }
         continue;
      }
      if (n == 0)
      {
         // EOF. Process any final line that lacks a newline so that a
         // request followed by an immediate close still takes effect.
         ProcessBufferedLinesLocked(c, true);
         FlushClientLocked(c);
         return false;
      }
      if (errno == EINTR)
         continue;
      if (errno == EAGAIN || errno == EWOULDBLOCK)
         break;
      g_warning("Control client read failed: %s", strerror(errno));
      return false;
   }

   ProcessBufferedLinesLocked(c, false);
   FlushClientLocked(c);
   return true;
}


void ControlServer::QueueResponseLocked(Client& c, const std::string& line)
{
   c.outbuf.append(line);
   c.outbuf.push_back('\n');
}


void ControlServer::FlushClientLocked(Client& c)
{
   while (!c.outbuf.empty())
   {
      // MSG_NOSIGNAL: a client that already closed must not kill the whole
      // sink with SIGPIPE; the failed write is handled below instead.
      ssize_t n = ::send(c.fd, c.outbuf.data(), c.outbuf.size(), MSG_NOSIGNAL);
      if (n > 0)
      {
         c.outbuf.erase(0, (size_t)n);
         continue;
      }
      if (n < 0 && errno == EINTR)
         continue;
      if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
         return; // Remaining bytes drain via the G_IO_OUT watch.
      if (n < 0)
         g_warning("Control client write failed: %s", strerror(errno));
      return;
   }
}


void ControlServer::CloseClientLocked(int fd)
{
   auto it = m_clients.find(fd);
   if (it == m_clients.end())
      return;
   if (it->second.watch)
   {
      g_source_remove(it->second.watch);
      it->second.watch = 0;
   }
   close(it->second.fd);
   g_debug("Control client disconnected (fd %d)", fd);
   m_clients.erase(it);
}


void ControlServer::RearmClientLocked(Client& c)
{
   GIOCondition wanted = (GIOCondition)(G_IO_IN | G_IO_HUP | G_IO_ERR);
   if (!c.outbuf.empty())
      wanted = (GIOCondition)(wanted | G_IO_OUT);
   if (c.watch)
   {
      g_source_remove(c.watch);
      c.watch = 0;
   }
   c.watch = g_unix_fd_add(c.fd, wanted, OnClientReady, this);
}
