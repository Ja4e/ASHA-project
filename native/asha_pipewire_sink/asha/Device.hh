#pragma once


#include <atomic>
#include <cstdint>
#include <cstddef>
#include <functional>
#include <memory>
#include <mutex>
#include <vector>
#include <string>

#include "AudioPacket.hh"
#include "DeviceInterface.hh"
#include "StreamControl.hh"

#include "../g722/g722_enc_dec.h"

namespace pw {
   class Stream;
   class Thread;
}

namespace asha {

class Side;
class Buffer;
class ForwardingGate;

// Manage a pair of hearing devices.
//
// Threading ("single-owner state machine"):
//   The device state machine -- m_state, m_stream_generation,
//   m_deferred_state_changes, m_sides membership, the G.722 encoder state and
//   m_audio_seq -- is owned by the glib main loop thread: every transition
//   (AddSide/RemoveSide, OnStarted/OnRestart/OnStop, Start()/Stop(),
//   Restart(), StreamStartImpl/StreamStopImpl) runs there.
//
//   pw::Stream's state_changed (PAUSED/STREAMING) fires on the PipeWire
//   thread and reaches StreamStart()/StreamStop(). Those two entry points are
//   the ONLY cross-thread entries: when the caller does not own the default
//   main context they marshal the request onto the main loop
//   (g_main_context_invoke) and return immediately. The marshalled job holds
//   only a weak reference to this Device, so a device destroyed before the
//   dispatch simply drops the request (it can never act on a live device
//   again); while the device is alive the request is never lost -- it stays
//   queued on the context and runs when the loop next dispatches. Requests
//   are FIFO: they are same-priority idle sources, and glib dispatches
//   sources of equal priority in the order they were attached.
//
//   The remaining cross-thread access is read-only: SendAudioImpl() runs on
//   the PipeWire thread and reads m_state (an atomic; writers are the main
//   loop only). The encoder state and m_audio_seq are shared with Start():
//   m_encoder_mutex serializes a (re-)initialisation against an in-flight
//   encode+send so an ASHA (re)start can never corrupt a frame that is being
//   encoded. Lock order: ForwardingGate::m_send_mutex (SendAudio's wrapper)
//   -> m_encoder_mutex -> m_sides_mutex; no path acquires any of them in the
//   reverse order, so there is no cycle (see docs/forwarding_gate.md).
class Device: public DeviceInterface
{
public:
   Device(const std::string& name, const std::shared_ptr<ForwardingGate>& gate);
   virtual ~Device();

   const std::string& Name() const { return m_name; }

   size_t SideCount() const { return m_sides.size(); }

   // These will be called by the asha management singleton. (main thread)
   void AddSide(const std::string& path, const std::shared_ptr<Side>& side);
   bool RemoveSide(const std::string& path);
   void SetStreamVolume(bool left, int8_t v);
   // NOTE (2026-10 audit, revalidated 2026-10-22): the never-called
   // SetExternalVolume() was removed. The GUI microphone-volume widget
   // (gui/DeviceWidget.cxx) drives Side::SetMicrophoneVolume() directly;
   // this Device-level facade (which also wrote the stream volume member)
   // was an abandoned half-feature.

   // PipeWire-thread entry points (pw::Stream state_changed). If the caller
   // owns the default main context (main-loop dispatch, or a test thread
   // that acquired the context) the state machine runs inline; otherwise the
   // request is marshalled onto the main loop (see the class comment) and
   // this call is a no-op beyond that scheduling. Buffered callers pass the
   // gate generation captured when the frame entered their buffer (or queue
   // slot); the default is for direct, non-buffered callers. SendAudio()
   // serializes the final gate check and the transport send against
   // Hold()/Release(), so a frame whose generation no longer matches -- e.g.
   // captured before a hold that has since been released -- is rejected even
   // though the gate is open again.
   bool SendAudio(const RawS16& samples,
                  uint64_t expected_generation = UINT64_MAX) override;
   bool SendAudioImpl(const RawS16& samples);

   enum AudioState{UNINITIALIZED, STOPPED, START_STREAMING, STREAMING };
   // Atomic: written by the main loop only (single owner), read by
   // SendAudioImpl() on the PipeWire thread as an early-out.
   AudioState State() const { return m_state.load(std::memory_order_relaxed); }
   const char* StateStr() const
   {
      switch(m_state.load(std::memory_order_relaxed))
      {
      case UNINITIALIZED: return "UNINITIALIZED";
      case STOPPED: return "STOPPED";
      case START_STREAMING: return "START_STREAMING";
      case STREAMING: return "STREAMING";
      default: return "UNKNOWN";
      }
   }

   Side* Left();
   Side* Right();

   void StreamStart() override;
   void StreamStop() override;

   // The main-thread bodies of the pw entry points. Public because the
   // marshalled job (an ordinary function) dispatches them on the loop
   // thread; the contract is the same as the entry points': main loop
   // thread only, the state machine runs inline there.
   void StreamStartMain();
   void StreamStopMain();

   // Restart the ASHA stream through the sink's own lifecycle (the same
   // sequence AddSide() uses for an already-streaming device): ACP Stop on
   // every side, then, once all sides are stopped, ACP Start on every side
   // with the AudioStatus acknowledgement awaited, then Start() (encoder and
   // sequence counter reset). Idempotent while a transition is in flight.
   // Main thread only.
   RestartResult Restart();
   // Incremented by Start(), i.e. every time a (re)start completes.
   uint64_t StreamGeneration() const { return m_stream_generation; }

   // Register a callback invoked after any real change of the device's audio
   // state or stream generation -- the authoritative transition points of
   // the state machine. Thread-safe (synchronized slot, copy-out invocation
   // -- see StreamControl.hh for the contract); the registration itself and
   // every current invocation are on the main loop thread. Used by the Asha
   // aggregator to feed the control server's stream events (see
   // docs/forwarding_gate.md, "SUBSCRIBE / EVENT").
   void SetStateChangedCallback(std::function<void()> cb)
   {
      std::lock_guard<std::mutex> lock(m_cb_mutex);
      m_changed_cb = std::move(cb);
   }

protected:
   // State management callbacks
   void OnStarted(const std::weak_ptr<Side>& side, bool success);
   void OnStop(const std::weak_ptr<Side>& side, bool success);
   void OnRestart(const std::weak_ptr<Side>& side, bool success);

   void Start();
   void Stop();

   bool SidesAreAll(int state) const;

   void StartCallback(const std::shared_ptr<Side>& s, bool status);

   void StreamStartImpl();
   void StreamStopImpl();
   void ProcessDeferred();

   // Marshals a Start/Stop request onto the default main context when the
   // caller does not own it. Returns true when the caller may proceed
   // inline (it is the loop thread); false when the request was queued.
   bool StreamRequestOnMainThread(bool start);

   // Invoked after every real m_state / m_stream_generation change (main
   // thread). Cheap no-op when nobody observes this device. The callback is
   // copied out under m_cb_mutex and invoked outside it (see
   // StreamControl.hh for the slot contract).
   void NotifyChanged()
   {
      std::function<void()> cb;
      {
         std::lock_guard<std::mutex> lock(m_cb_mutex);
         cb = m_changed_cb;
      }
      if (cb)
         cb();
   }

private:
   // Written on the main loop thread only; read (relaxed) by SendAudioImpl
   // on the PipeWire thread. Atomic so that the read is defined and cannot
   // observe a torn value; the state machine itself is still single-owner
   // (atomicity alone would NOT make it thread-safe -- see the class
   // comment).
   std::atomic<AudioState> m_state{UNINITIALIZED};
   uint64_t m_stream_generation = 0;
   std::function<void()> m_changed_cb;
   mutable std::mutex m_cb_mutex;   // guards m_changed_cb (leaf mutex)
   std::string m_name;

   // Shared forwarding gate. Held gates make SendAudio() refuse audio, so
   // no frame can reach the encoder or the ASHA transport. The gate never
   // modifies ASHA protocol state (see ForwardingGate.hh).
   std::shared_ptr<ForwardingGate> m_gate;

   g722_encode_state_t m_state_left{};
   g722_encode_state_t m_state_right{};

   // Serializes the encoder (re-)initialisation (Start()) against the
   // in-flight encode+send (SendAudioImpl on the PipeWire thread). Leaf
   // mutex; see the lock order in the class comment.
   std::mutex m_encoder_mutex;

   // Accessed from both pipewire and main, but only modified from main thread.
   // This means main thread only needs to lock it when modifying.
   std::vector<std::pair<std::string, std::shared_ptr<Side>>> m_sides;
   std::mutex m_sides_mutex;

   std::shared_ptr<pw::Stream> m_stream;
   // Guarded by m_encoder_mutex (SendAudioImpl increments it, Start()
   // resets it).
   uint8_t m_audio_seq = 0;
   int8_t m_volume = -60;


   // Main-loop-owned: pushed by StreamStartMain/StreamStopMain and consumed
   // by ProcessDeferred, both on the loop thread (the pw entry points
   // marshal before they can ever reach these).
   std::vector<std::function<void()>> m_deferred_state_changes;
};



}
