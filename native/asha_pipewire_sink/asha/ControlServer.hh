#pragma once

#include "ForwardingGate.hh"
#include "StreamControl.hh"

#include <atomic>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include <glib.h>

namespace asha
{

// Local-only control interface for the audio forwarding gate.
//
// The server listens on a unix domain socket (never on TCP) and processes a
// tiny line-based protocol. It is wired into the glib main loop, so every
// request is serialized with the rest of the application's main-loop work:
// there are no locks between the control path and Hold()/Release(), and
// concurrent or interleaved requests cannot corrupt the gate state.
//
// Protocol (one request per line, UTF-8, case-insensitive, trailing newline
// optional):
//    HOLD     engage the forwarding hold
//    RELEASE  release the forwarding hold
//    STATE    query the current gate state
//    PING     liveness check
//    STREAM   query the ASHA stream lifecycle state
//    RESTART  restart the ASHA stream through the sink's own lifecycle
//    SUBSCRIBE / UNSUBSCRIBE
//             persistent stream-state events on THIS connection
//
// Responses (one line each):
//    OK HELD GEN <n>     gate is (now) held; n is the gate generation
//    OK OPEN GEN <n>     gate is (now) open; n is the gate generation
//    OK PONG             response to PING
//    OK STREAM <state> GEN <n> DEVICES <k>
//                        <state> is NONE, STOPPED, STARTING, STREAMING or
//                        MIXED (see StreamControl.hh); n is the stream
//                        generation, which increases every time a device
//                        completes a (re)start; k is the device count
//    OK RESTART <result> GEN <n>
//                        <result> is ACCEPTED (a stop/start sequence began),
//                        ALREADY (one is already in progress; nothing was
//                        done) or NONE (no device); n is the stream
//                        generation at the time of the reply. RESTART only
//                        INITIATES the sequence: readiness is observed with
//                        STREAM (state STREAMING and a generation greater
//                        than n).
//    OK SUBSCRIBED PROTO 1
//                        immediately followed by the snapshot EVENT line
//                        (see below); the pair is produced in one dispatch
//    OK UNSUBSCRIBED     subscription removed
//    ERR <REASON>        request rejected; see HandleRequest()
//                        (ERR NO_STREAM_CONTROL: STREAM/RESTART/SUBSCRIBE
//                        are not available on this server;
//                        ERR ALREADY_SUBSCRIBED / ERR NOT_SUBSCRIBED /
//                        ERR UNSUPPORTED_PROTO <v> for subscription misuse)
//
// Stream-state event subscription (protocol V1, dedicated connection):
//
// Events are delivered ONLY to connections that subscribed, so the command
// grammar above (strictly one request -> one response) is unchanged for
// every existing client. The subscription is meant for a dedicated
// connection: on it, the client sends SUBSCRIBE (and optionally
// UNSUBSCRIBE / PING) and then only reads, while a normal connection keeps
// issuing commands. EVENT lines can never be confused with command
// responses: they start with the literal token "EVENT ".
//
//    EVENT V1 SEQ <seq> STREAM <state> GEN <gen> DEVICES <k>
//                        the stream view changed to <state>/<gen>/<k>.
//                        <seq> is per-subscription, monotonically
//                        increasing with no gaps; the snapshot is seq 1.
//    EVENT V1 SEQ <seq> SHUTDOWN
//                        best-effort terminal event delivered while the
//                        server is being destroyed; the connection close
//                        (EOF) remains the authoritative shutdown signal.
//
// The snapshot is atomic with the subscription: OK SUBSCRIBED and the seq-1
// event are produced in the same main-loop dispatch in which the client is
// registered. Every later state change reaches publication through this
// server's own main-loop source (the state owners notify SchedulePublish(),
// the publish itself runs on the loop thread -- see "Threading" below), so
// no transition can be lost between registration and the snapshot, and a
// transition that lands after the snapshot always produces a later event
// with a greater sequence number. A subscriber must still evaluate every
// event (snapshot included) against its own baseline: a STREAMING event
// with a generation older than the caller's baseline is stale and never
// means readiness.
//
// Consecutive events with an identical (state, generation, devices) view
// are not re-emitted. Events are triggered by the stream state owners'
// transition notifications (Device state machine, device removal), never
// by a timer or a polling loop; each publish re-derives the current view
// via ViewStream() at publication time on the main loop thread.
//
// Slow subscribers: events append to the connection's output buffer, which
// is drained by the normal non-blocking write path. If a subscriber stops
// reading and its output buffer would grow past MAX_EVENT_BACKLOG bytes,
// the connection is closed: a client that fell behind cannot trust its
// event stream any more and must reconnect, resubscribe, and re-evaluate
// against a fresh snapshot. No subscriber can ever block or stall a state
// transition or the audio path (all writes are non-blocking).
//
// The generation changes on every open->held and held->open transition. A
// client can compare generations across STATE queries to detect state
// changes made by someone else.
//
// Security: the socket is created with 0600 permissions under the invoking
// user's runtime directory, so only processes of the same user can talk to
// it. No network listener is ever opened.
//
// Threading: requests are dispatched on the glib main loop that owns the
// default main context. The stream state owners notify this server from
// wherever a transition actually happens. In production that is the main
// loop thread: D-Bus/GATT callbacks and device-set changes run there, and
// the PipeWire thread's state_changed (pw/Stream.cxx -> BufferTimed::
// StreamStart/StreamStop -> Device::StreamStart/StreamStop) is marshalled
// onto the main loop by Device before any state changes (Device.hh,
// "Threading"), so Device::NotifyChanged fires on the loop thread. A
// notification therefore only SCHEDULES work: publication is marshalled
// onto the main loop (SchedulePublish()/OnPublishReady()), so ViewStream()
// and all client bookkeeping run on one thread. The notification slot is
// nevertheless safe for foreign threads (the unit tests exercise exactly
// that), and SchedulePublish() still derives foreign-thread views at
// publish time as defense in depth. Marshalling is also what
// keeps a control-socket RESTART alive: OnClientReady holds m_mutex while
// Device::Restart() notifies, so an inline publish would re-lock m_mutex
// on the same thread and deadlock the loop; the deferred publish instead
// goes out from a later dispatch, after the RESTART reply.
// The destructor may be called from any thread; it
// stops accepting requests, removes its main loop sources, closes every
// client connection, and unlinks the socket file without deadlocking (see
// m_mutex/m_stopped below).
class ControlServer
{
public:
   // Returns $XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock, or "" if
   // XDG_RUNTIME_DIR is not set.
   static std::string DefaultSocketPath();

   // Starts listening if path is a usable socket path. An empty path or the
   // special value "none" disables the server (the application keeps
   // running without remote control). If another live instance already owns
   // the socket path, this server disables itself with a warning rather
   // than stealing the socket.
   // streams may be null; STREAM, RESTART and SUBSCRIBE then answer
   // ERR NO_STREAM_CONTROL.
   ControlServer(const std::shared_ptr<ForwardingGate>& gate, const std::string& path,
                 const std::shared_ptr<StreamControl>& streams = nullptr);
   ~ControlServer();

   // True when the listening socket is up.
   bool Active() const { return m_listen_fd >= 0; }
   const std::string& Path() const { return m_path; }

   // Pure request handler shared by the socket server and the unit tests.
   // Takes one request line (without newline) and returns one response line
   // (without newline). Hold()/Release() happen synchronously inside this
   // call, so the returned ack reflects a completed state change.
   static std::string HandleRequest(const std::string& line, ForwardingGate& gate,
                                    StreamControl* streams = nullptr);

   static constexpr size_t MAX_LINE = 128;

   // Output-buffer bound for a subscribed client (bytes). Events are small
   // lines; a subscriber that does not read is disconnected once its buffer
   // would exceed this, instead of growing without bound or blocking the
   // state owners. ~180 events of headroom: a healthy client drains it in
   // one main-loop iteration.
   static constexpr size_t MAX_EVENT_BACKLOG = 8192;

private:
   struct Client
   {
      int fd = -1;
      guint watch = 0;
      std::string inbuf;
      std::string outbuf;
      // Stream-event subscription state (protocol V1).
      bool subscribed = false;
      uint64_t event_seq = 0;      // last event sequence sent on this subscription
      bool has_view = false;       // true once last_view holds a real published view
      StreamView last_view{};      // last (state, generation, devices) published here
   };

   static gboolean OnListenReady(int fd, GIOCondition cond, gpointer data);
   static gboolean OnClientReady(int fd, GIOCondition cond, gpointer data);

   // All of the following expect m_mutex to be held. They are only called
   // from main loop dispatch, or from the destructor after the main loop
   // sources have been detached.
   gboolean AcceptClientsLocked();
   // Processes complete lines in the input buffer; with final=true a
   // trailing fragment without newline is processed as well.
   void ProcessBufferedLinesLocked(Client& c, bool final);
   // SUBSCRIBE / UNSUBSCRIBE: per-connection operations handled by the
   // server itself (HandleRequest stays a pure per-line function without
   // connection context). Command lines keep going through HandleRequest.
   void HandleControlLineLocked(Client& c, const std::string& line, bool* handled);
   void SubscribeClientLocked(Client& c, const std::string& args);
   void UnsubscribeClientLocked(Client& c);
   // Appends one event line (V1) for view with the next sequence number.
   void QueueEventLocked(Client& c, const StreamView& view);
   // Re-derives nothing: publishes the given view to every subscriber.
   // Called from OnPublishReady (main loop thread) with m_mutex held, once
   // per queued publish job. Non-blocking throughout.
   void PublishStreamEventLocked(const StreamView& view);
   // The stream state owners' change callback: queue one publish job and
   // schedule the deferred publication on the default main context. Runs on
   // whatever thread made the transition -- possibly holding m_mutex
   // (control-socket RESTART) -- so it takes m_notify_mutex only, never
   // m_mutex. On the main loop thread the job carries a snapshot of the
   // view taken right here (as the old inline publication read it); from a
   // foreign thread the job defers the ViewStream() call to the publish.
   void SchedulePublish();
   // The deferred publication: consumes the scheduling token, drains the
   // queued jobs and publishes their views. Main loop thread, one-shot per
   // schedule.
   static gboolean OnPublishReady(gpointer data);
   // Returns false when the connection should be closed.
   bool HandleClientReadableLocked(Client& c);
   void QueueResponseLocked(Client& c, const std::string& line);
   void FlushClientLocked(Client& c);
   void CloseClientLocked(int fd);
   void RearmClientLocked(Client& c);
   // Removes all main loop sources. Context must be owned by the caller.
   void DetachSourcesLocked();
   void CleanupLocked();

   std::shared_ptr<ForwardingGate> m_gate;
   std::shared_ptr<StreamControl> m_streams;
   std::string m_path;
   int m_listen_fd = -1;
   bool m_bound = false;
   guint m_listen_watch = 0;
   // True while the destructor is publishing the best-effort SHUTDOWN
   // events; the change callback must not publish during teardown. The
   // pending-publish drain in CleanupLocked runs BEFORE this flag is set,
   // so accepted notifications are published before shutdown, not dropped.
   bool m_shutdown_events = false;

   // Guards m_clients and the watch bookkeeping. Contention is negligible
   // (control requests are rare); it exists so that a destructor running on
   // a foreign thread cannot race an in-flight dispatch.
   std::mutex m_mutex;
   // Set before any teardown. Dispatch callbacks check it first and detach
   // themselves without touching the client map.
   std::atomic<bool> m_stopped{false};
   std::map<int, Client> m_clients;

   // Guards ONLY the deferred-publication scheduling state below. It is
   // deliberately separate from m_mutex: SchedulePublish() runs on the
   // state owners' threads -- in production the main loop thread, possibly
   // from inside a control-socket dispatch that already holds m_mutex
   // (RESTART -> Device::Restart -> NotifyChanged), and by test fakes from
   // a foreign thread. Lock order is m_mutex -> m_notify_mutex (teardown);
   // no path holds m_notify_mutex and then acquires m_mutex, so a
   // notification issued while m_mutex is held can never self-deadlock.
   std::mutex m_notify_mutex;
   // One publish job per notification, in notification order (guarded by
   // m_notify_mutex). A job made on the main loop thread carries the view
   // snapshot taken at notification time; a job made on a foreign thread
   // (possible for a state owner that notifies off the loop -- the unit
   // tests exercise this; production marshals earlier, in Device) has
   // has_view == false and is derived via ViewStream() at publish time on
   // the loop thread -- never on the notifier's thread.
   //
   // The queue is structurally bounded: production notifications all run
   // on the loop thread, and every publish dispatch drains the whole
   // queue, so the queue only ever holds the transitions triggered within
   // one main-loop dispatch batch (bounded by the state machine -- a few
   // per device, see Device::ProcessDeferred) and is empty again before
   // the next batch. A foreign-thread producer cannot outrun the drain
   // either: every SchedulePublish that finds no publish source attached
   // attaches one, so the queue drains at the next loop iteration.
   struct PendingPublish
   {
      bool has_view = false;
      StreamView view{};
   };
   std::vector<PendingPublish> m_pending_publishes;
   // True while the one-shot publish source is attached (m_notify_mutex).
   bool m_publish_scheduled = false;
   // The attached publish source's id, or 0 (m_notify_mutex). Tracked so
   // the teardown can detach a still-pending publish instead of leaving a
   // source that would fire on a freed object.
   guint m_publish_watch = 0;
};

}
