#include "Device.hh"

#include "Buffer.hh"
#include "Buffer.hh"
#include "ForwardingGate.hh"
#include "Side.hh"

#include <cassert>
#include <poll.h>
#include <glib.h>

using namespace asha;

namespace
{
   // A marshalled Start/Stop request from the PipeWire thread. It holds only
   // a weak reference: if the device is destroyed before the main loop
   // dispatches, the request is dropped instead of touching freed state
   // (Device.hh, "Threading").
   struct PwStreamRequest
   {
      std::weak_ptr<Device> self;
      bool start;
   };

   gboolean DispatchPwStreamRequest(gpointer data)
   {
      auto* req = static_cast<PwStreamRequest*>(data);
      if (auto device = req->self.lock())
      {
         if (req->start)
            device->StreamStartMain();
         else
            device->StreamStopMain();
      }
      else
      {
         g_info("Dropping marshalled stream %s request: device is gone",
                req->start ? "start" : "stop");
      }
      delete req;
      return G_SOURCE_REMOVE;   // exactly once, by construction
   }

   // Attaches the request as a same-priority idle source on the default
   // main context. g_main_context_invoke is deliberately NOT used: it calls
   // the function INLINE when the context is not owned by any thread (no
   // loop running yet or anymore), which would execute the state machine on
   // the caller's thread -- exactly what the single-owner model forbids. An
   // explicitly attached source stays queued until a loop dispatches it:
   // while the device is alive the request is never lost (it runs at the
   // next g_main_loop_run, even a later one on the same context), a
   // destroyed device drops it (weak reference), and same-priority sources
   // dispatch in attachment order (FIFO for Start/Stop). The request
   // becomes owned by the source's callback.
   void AttachPwStreamRequest(std::weak_ptr<Device> self, bool start)
   {
      auto* req = new PwStreamRequest{std::move(self), start};
      GSource* src = g_idle_source_new();
      g_source_set_callback(src, DispatchPwStreamRequest, req, nullptr);
      g_source_attach(src, g_main_context_default());
      g_source_unref(src);
   }
}


Device::Device(const std::string& name, const std::shared_ptr<ForwardingGate>& gate):
   m_name(name),
   m_gate(gate)
{
   m_state = UNINITIALIZED;
}


Device::~Device()
{
   m_sides.clear();
}


// Called whenever another 320 samples are ready.
bool Device::SendAudio(const RawS16& samples, uint64_t expected_generation)
{
   // The final check and the complete encoder/transport operation are
   // serialized against HOLD/RELEASE. Buffered callers supply the generation
   // captured when the frame entered their buffer; stale frames are rejected
   // even if the gate has already been released again.
   if (m_gate)
      return m_gate->WithOpenGeneration(expected_generation, [this, &samples] {
         return SendAudioImpl(samples);
      });
   return SendAudioImpl(samples);
}

bool Device::SendAudioImpl(const RawS16& samples)
{
   // Relaxed read of the main-loop-owned state (atomic): a cheap early-out
   // so an idle device does not take the encoder mutex at all. Whether the
   // state changes after this read does not matter here: Start() re-uses
   // m_encoder_mutex, so the encode below is serialized against a
   // (re-)initialisation no matter when the transition lands.
   if (m_state.load(std::memory_order_relaxed) != STREAMING)
      return false;

   // Lock order (see Device.hh): gate m_send_mutex (held by SendAudio's
   // WithOpenGeneration) -> m_encoder_mutex -> m_sides_mutex.
   // The encoder mutex is held across the whole encode+send so Start() on
   // the main loop can never re-initialise the G.722 state or reset the
   // sequence counter while this frame is in flight. The critical section is
   // bounded: Side::WriteAudioFrame is non-blocking (poll timeout 0,
   // non-blocking GSocket), so a Start() waiting on this mutex waits for at
   // most one frame.
   std::lock_guard<std::mutex> encoder_lock(m_encoder_mutex);

   // Called from pipewire thread, don't let sides disappear while we are using
   // them.
   std::lock_guard<std::mutex> lock(m_sides_mutex);
   if (!SidesAreAll(Side::STREAMING))
      return false;

   // TODO: Also check for closed socket?
   struct pollfd fds[m_sides.size()];
   for (size_t i = 0; i < m_sides.size(); ++i)
   {
      fds[i] = pollfd{
         .fd = m_sides[i].second->Sock(),
         .events = POLLOUT
      };
   }
   if (m_sides.size() != poll(fds, m_sides.size(), 0))
   {
      return false;
   }

   AudioPacket packets[2];
   AudioPacket* left;
   AudioPacket* right;

   if (m_sides.size() == 1)
   {
      // Mix the two sides together.
      int16_t mono_samples[RawS16::SAMPLE_COUNT];
      for (size_t i = 0; i < RawS16::SAMPLE_COUNT; ++i)
         mono_samples[i] = ((int32_t)samples.l[i] + (int32_t)samples.r[i]) / 2;
      left = right = &packets[0];
      g722_encode(&m_state_left, left->data, mono_samples, samples.SAMPLE_COUNT);
   }
   else
   {
      left = &packets[0];
      right = &packets[1];

      g722_encode(&m_state_left, left->data, samples.l, samples.SAMPLE_COUNT);
      g722_encode(&m_state_right, right->data, samples.r, samples.SAMPLE_COUNT);
   }
   assert(left);
   assert(right);

   left->seq = right->seq = m_audio_seq;
   bool success = false;
   for (auto& kv: m_sides)
   {
      Side::WriteStatus status = kv.second->WriteAudioFrame(kv.second->Right() ? *right : *left);
      switch(status)
      {
      case Side::WRITE_OK:
         success = true;
         break;
      case Side::DISCONNECTED:
         g_info("WriteAudioFrame returned DISCONNECTED");
         // Kick to stopping state, and retry?
         break;
      case Side::BUFFER_FULL: // Shoudn't hit this, we already validated that we can write.
         g_info("WriteAudioFrame returned BUFFER_FULL");
         break;
      case Side::NOT_READY:   // Shouldn't hit this, we already validated Ready().
         g_info("WriteAudioFrame returned NOT_READY");
         break;
      case Side::TRUNCATED:   // This is just an O/S l2cap stack error.
         g_info("WriteAudioFrame returned TRUNCATED");
         break;
      case Side::OVERSIZED:   // This is just an O/S l2cap stack error.
         g_info("WriteAudioFrame returned OVERSIZED");
         break;
      }
   }
   if (success)
      ++m_audio_seq;

   return success;
}


void Device::SetStreamVolume(bool left, int8_t v)
{
   // m_sides can be mutated on the main loop while this runs, so iterate
   // under the sides mutex like SendAudioImpl does.
   std::lock_guard<std::mutex> lock(m_sides_mutex);
   m_volume = v;
   for (auto& kv: m_sides)
   {
      if (left == kv.second->Left())
         kv.second->SetStreamVolume(v);
   }
}


// Called when a new asha bluetooth device is detected and connected.
void Device::AddSide(const std::string& path, const std::shared_ptr<Side>& side)
{
   // We shouldn't have received a side until after it has already connected to
   // the PSM
   assert(side->State() == Side::STOPPED);

   g_info("Adding %s device to %s", side->Left() ? "left" : "right", Name().c_str());
   side->SubscribeExtra();

   bool otherstate = !m_sides.empty();

   {
      std::lock_guard<std::mutex> lock(m_sides_mutex);
      m_sides.emplace_back(path, side);
   }

   std::weak_ptr<Side> ws = side;
   std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());

   switch(m_state)
   {
   case UNINITIALIZED:
      // First device. Transition to STOPPED.
      assert(m_sides.size() == 1);
      m_state = STOPPED;
      break;
   case STOPPED:
      // Second device. Stay in STOPPED, but inform the others.
      assert(!m_sides.empty());
      for (auto& kv: m_sides) // Is this necessary?
      {
         if (kv.second != side)
            kv.second->UpdateOtherConnected(true);
      }
      break;
   case START_STREAMING:
      // We were requested to start audio streaming already, but the first
      // device hasn't responded yet. Go ahead and request the second device
      // start as well.
      side->Start(true, [ws, wt](bool status){
         auto t = wt.lock();
         if (t)
            t->OnStarted(ws, status);
      });
      break;
   case STREAMING:               // Already running. Need to shut down and restart.
      m_state = START_STREAMING;
      for (auto& kv: m_sides)
      {
         if (kv.second == side)
            continue;
         std::weak_ptr<Side> other = kv.second;
         kv.second->Stop([wt, other](bool status){
            auto t = wt.lock();
            if (t)
               t->OnRestart(other, status);
         });
      }
      break;
   }

   // The device is part of the aggregated stream view; the state it was
   // left in (STOPPED for a first side, START_STREAMING for a restart-on-
   // add) is a real transition worth an event.
   NotifyChanged();
}


// Called when an asha bluetooth device is removed.
bool Device::RemoveSide(const std::string& path)
{
   // Is this meant for us?
   auto it = m_sides.begin();
   for (; it != m_sides.end(); ++it)
   {
      if (it->first == path)
         break;
   }
   if (it == m_sides.end())
      return false;

   // Meant for us. Lock, and remove, but don't delete just yet.
   std::shared_ptr<Side> to_delete = it->second;
   {
      std::lock_guard<std::mutex> lock(m_sides_mutex);
      m_sides.erase(it);
   }

   // The side we are removing is no longer present, and will not respond to
   // any further bluetooth requests from us.

   switch(m_state)
   {
   case UNINITIALIZED:        // Nothing was happening.
      // In theory, we can't be in the stopped state unless we already had no devices.
      assert(0 && "Removed device while already in the stopped state. This shouldn't be possible.");
      break;
   case STOPPED:              // No streaming audio when it was removed.
      if (m_sides.empty())
         m_state = UNINITIALIZED;
      for (auto& kv: m_sides) // Is this necessary?
         kv.second->UpdateOtherConnected(false);
      break;
   case START_STREAMING:
      // TODO: Treating these as the same for now with a fallthrough... but we
      //       may want to instead wait until the remaining device begins
      //       streaming before we issue a stop and reset.
   case STREAMING:       // Device was disconnected while we were streaming.
      if (m_sides.empty())
         m_state = UNINITIALIZED;
      else
      {
         // Should we leave the existing devices streaming? I don't have the
         // greatest luck with that :(
         m_state = START_STREAMING;
         for (auto& kv: m_sides)
         {
            std::weak_ptr<Side> other = kv.second;
            std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
            // If we are just going to re-issue the start and indicate that
            // the other side isn't connected, this probably isn't necessary.
            kv.second->UpdateOtherConnected(false);

            kv.second->Stop([other, wt](bool success) {
               auto t = wt.lock();
               if (t)
                  t->OnRestart(other, success);
            });
         }
      }

      break;
   }

   return true;
}


Side* Device::Left()
{
   for (auto& s: m_sides)
   {
      if (s.second->Left())
      {
         return s.second.get();
      }
   }
   return nullptr;
}


Side* Device::Right()
{
   for (auto& s: m_sides)
   {
      if (s.second->Right())
      {
         return s.second.get();
      }
   }
   return nullptr;
}

// Called when a device acknowledges the start command, or it failed.
void Device::OnStarted(const std::weak_ptr<Side>& side, bool status)
{
   // Make sure this callback isn't stale.
   auto s = side.lock();
   if (!s)
      return;
   auto it = m_sides.begin();
   for (; it != m_sides.end(); ++it)
   {
      if (it->second == s)
         break;
   }
   if (it == m_sides.end())
      return;
   
   assert(m_state == START_STREAMING);

   if (status)
   {
      if (SidesAreAll(Side::STREAMING))
      {
         Start();
         m_state = STREAMING;
      }
   }
   else
   {
      // Failed. Keep trying again until bluez invalidates the device.
      bool otherstate = m_sides.size() > 1;
      std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
      auto ws = side;
      s->Start(otherstate, [wt, ws](bool success){
         auto self = wt.lock();
         if (self)
            self->OnStarted(ws, success);
      });
   }
}


void Device::OnRestart(const std::weak_ptr<Side>& side, bool status)
{
   // Make sure this callback isn't stale.
   auto s = side.lock();
   if (!s)
      return;
   auto it = m_sides.begin();
   for (; it != m_sides.end(); ++it)
   {
      if (it->second == s)
         break;
   }
   if (it == m_sides.end())
      return;

   if (SidesAreAll(Side::STOPPED))
   {
      m_state = START_STREAMING;
      // Since the device is still valid, reinitialize it.
      bool otherstate = m_sides.size() > 1;
      for (auto& side: m_sides)
      {
         std::weak_ptr<Side> ws = side.second;
         std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
         side.second->Start(otherstate, [wt, ws](bool success){
            auto self = wt.lock();
            if (self)
               self->OnStarted(ws, success);
         });
      }
      NotifyChanged();
   }
}


void Device::OnStop(const std::weak_ptr<Side>& side, bool status)
{
   // Make sure this callback isn't stale.
   auto s = side.lock();
   if (!s)
      return;
   auto it = m_sides.begin();
   for (; it != m_sides.end(); ++it)
   {
      if (it->second == s)
         break;
   }
   if (it == m_sides.end())
      return;

   // Once the devices are all stopped, transition to stopped so that we can
   // start again.
   if (SidesAreAll(Side::STOPPED))
   {
      Stop();
   }
}


void Device::Start()
{
   // Rate means bit/sec telephone bandwidth, not sample rate. 64000
   // just means "Use all 8 bits of each byte".
   //
   // The encoder state and the sequence counter are shared with
   // SendAudioImpl() on the PipeWire thread: hold m_encoder_mutex so a
   // frame that is being encoded/sent right now finishes with the encoder
   // it started with, and the re-initialisation is fully visible to the
   // next frame. Main thread only.
   std::lock_guard<std::mutex> encoder_lock(m_encoder_mutex);
   g722_encode_init(&m_state_left, 64000, G722_PACKED);
   g722_encode_init(&m_state_right, 64000, G722_PACKED);
   m_audio_seq = 0;
   m_state = STREAMING;
   ++m_stream_generation;
   // The readiness point: a new stream session is complete. This is the
   // transition the control server's STREAMING event reports.
   NotifyChanged();
   ProcessDeferred();
}

void Device::Stop()
{
   // Called once all sides have transitioned to stop.
   m_state = STOPPED;
   NotifyChanged();
   ProcessDeferred();
}


bool Device::SidesAreAll(int state) const
{
   if (m_sides.empty())
      return state == Side::STOPPED;
   for (auto& kv: m_sides)
   {
      if (kv.second->State() != state)
         return false;
   }
   return true;
}



// void Device::OnConnect()
// {
//    g_info("Ignoring Connect event");
// }
//
// void Device::OnDisconnect()
// {
//    g_info("Ignoring Disconnect event");
// }


void Device::StartCallback(const std::shared_ptr<Side>& s, bool status)
{
   if (!s)
      return;

   if (status)
   {
      OnStarted(s, status);
   }
   else
   {
      // TODO: Cooldown?
      // Try again, call back here when finished.
      std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
      std::weak_ptr<Side> ws = s;

      s->Start(m_sides.size() > 1, [wt, ws](bool status) {
         auto t = wt.lock();
         if (t)
            t->StartCallback(ws.lock(), status);
      });
   }
}


void Device::StreamStart()
{
   // pw::Stream::state_changed calls this on the PipeWire thread. The state
   // machine is owned by the main loop (Device.hh, "Threading"), so a
   // foreign caller only marshals the request; the transition runs there.
   // Requests are FIFO (same-priority idle sources) and never lost while
   // the device is alive; a destroyed device drops the request (weak ref).
   if (!StreamRequestOnMainThread(true))
      return;
   StreamStartMain();
}

void Device::StreamStartMain()
{
   g_info("Requesting Stream Start");
   // Called when we get a stream start event from pipewire.
   if (m_state.load(std::memory_order_relaxed) == STOPPED && m_deferred_state_changes.empty())
   {
      StreamStartImpl();
   }
   else
   {
      g_info("Deferring request stream start, because we are in state %s", StateStr());
      m_deferred_state_changes.push_back([this](){StreamStart();});
   }
}

void Device::StreamStartImpl()
{
   std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
   m_state = START_STREAMING;
   bool otherstate = m_sides.size() > 1;
   for (auto& kv: m_sides)
   {
      std::weak_ptr<Side> ws = kv.second;
      kv.second->Start(otherstate, [wt, ws](bool status) {
         auto t = wt.lock();
         if (t)
            t->StartCallback(ws.lock(), status);
      });
   }
   NotifyChanged();
}

RestartResult Device::Restart()
{
   if (m_sides.empty())
      return RestartResult::NO_DEVICE;

   switch (m_state)
   {
   case STREAMING:
      if (!m_deferred_state_changes.empty())
      {
         g_info("Stream restart requested while a state change is queued; not restarting twice");
         return RestartResult::ALREADY;
      }
      break;
   case STOPPED:
      if (!m_deferred_state_changes.empty())
         return RestartResult::ALREADY;
      g_info("Stream restart requested while stopped: starting the stream");
      StreamStartImpl();
      return RestartResult::ACCEPTED;
   case UNINITIALIZED:
   case START_STREAMING:
   default:
      // A start, stop or restart is already in flight. Issuing another ACP
      // command now would race it (Side::Start/Stop assert their own state).
      g_info("Stream restart requested while in state %s; one is already in progress", StateStr());
      return RestartResult::ALREADY;
   }

   g_info("Restarting the ASHA stream (stop, then start with status acknowledgement)");
   // Same sequence AddSide() uses when a device is already STREAMING: stop
   // every side; OnRestart() starts them all again once all are stopped, and
   // OnStarted() -> Start() completes it. The stop callback does not depend on
   // the write status (a failed stop still leaves the side STOPPED).
   std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
   m_state = START_STREAMING;
   for (auto& kv: m_sides)
   {
      std::weak_ptr<Side> ws = kv.second;
      kv.second->Stop([wt, ws](bool status) {
         auto t = wt.lock();
         if (t)
            t->OnRestart(ws, status);
      });
   }
   NotifyChanged();
   return RestartResult::ACCEPTED;
}

void Device::StreamStop()
{
   // See StreamStart(): PipeWire-thread callers marshal; the state machine
   // runs on the main loop only.
   if (!StreamRequestOnMainThread(false))
      return;
   StreamStopMain();
}

void Device::StreamStopMain()
{
   g_info("Requesting Stream Stop");
   // Called when we get a stream stop event from pipewire.
   if (m_state.load(std::memory_order_relaxed) != STOPPED && m_deferred_state_changes.empty())
   {
      StreamStopImpl();
   }
   else
   {
      g_info("Deferring stream stop, because we are in state %s", StateStr());
      m_deferred_state_changes.push_back([this](){StreamStop();});
   }
}


bool Device::StreamRequestOnMainThread(bool start)
{
   // Main-loop dispatch (or a thread that acquired the default context, as
   // the device unit tests do): run the state machine inline, exactly like
   // the pre-marshalling code did for main-thread callers.
   GMainContext* ctx = g_main_context_default();
   if (g_main_context_is_owner(ctx) == TRUE)
      return true;

   // Foreign thread (PipeWire in production): queue the request as a source
   // on the default main context and return (see AttachPwStreamRequest for
   // why g_main_context_invoke is not used here). The job keeps only a weak
   // reference so a device destroyed before the dispatch is never
   // dereferenced, and while the device is alive the request can neither
   // vanish (it stays attached until it dispatches) nor run twice (the
   // source removes itself after dispatch).
   AttachPwStreamRequest(
      std::weak_ptr<Device>(std::dynamic_pointer_cast<Device>(shared_from_this())),
      start);
   return false;
}

void Device::StreamStopImpl()
{
   std::weak_ptr<Device> wt = std::dynamic_pointer_cast<Device>(shared_from_this());
   m_state = UNINITIALIZED;
   for (auto& kv: m_sides)
   {
      std::weak_ptr<Side> ws = kv.second;
      kv.second->Stop([wt, ws](bool status)
      {
         if (status)
         {
            // True here means that we successfully sent the message. We don't
            // wait for a status update, because some hearing aids won't
            // respond to it anyways, and android doesn't wait either.
            auto self = wt.lock();
            if (self)
               self->OnStop(ws, status);
         }
      });
   }
   NotifyChanged();
}

void Device::ProcessDeferred()
{
   if (!m_deferred_state_changes.empty())
   {
      auto next = m_deferred_state_changes.front();
      m_deferred_state_changes.erase(m_deferred_state_changes.begin());
      g_info("Initiating deferred state change");
      next();
   }
}
