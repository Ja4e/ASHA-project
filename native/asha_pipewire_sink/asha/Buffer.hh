#pragma once


#include "AudioPacket.hh"
#include "ForwardingGate.hh"

#include <atomic>
#include <functional>
#include <memory>

class DeviceInterface;

namespace asha
{


// The tested ASHA-enabled devices don't all respond equally well to the same
// buffering algorithm. This is an abstract interface that allows us to
// implement multiple algorithms under the hood.
//
// Every algorithm shares a ForwardingGate. When the gate is held, the
// algorithms discard audio instead of queueing or sending it (see
// ForwardingGate.hh for the generation-invalidation contract). The
// PipeWire stream and the ASHA stream lifecycle are never touched by the
// gate; only the delivery of audio data is suppressed.
class Buffer
{
public:
   // Create a the appropriate derived class based on the user config.
   static std::shared_ptr<Buffer> Create(const std::shared_ptr<DeviceInterface>& d,
                                         const std::shared_ptr<ForwardingGate>& gate);
   virtual ~Buffer() { }

   virtual RawS16* NextBuffer() = 0;
   virtual void SendBuffer() = 0;
   virtual void StreamStart() = 0;
   virtual void StreamStop() = 0;

   // Statistics. These are advisory counters that can be written by
   // delivery threads and read by the main-loop statistics timer, so they
   // are relaxed atomics (value tearing and lost updates are avoided;
   // exact consistency between counters is not meaningful).
   size_t Occupancy() const { return m_occupancy.load(std::memory_order_relaxed); }
   size_t OccupancyHigh() const { return m_high_occupancy.load(std::memory_order_relaxed); }
   size_t RingDropped() const { return m_buffer_full.load(std::memory_order_relaxed); }
   size_t FailedWrites() const { return m_failed_writes.load(std::memory_order_relaxed); }
   size_t Silence() const { return m_silence.load(std::memory_order_relaxed); }
   // Number of frames discarded because forwarding was held or because they
   // were queued before/during a hold (stale generation).
   size_t GateDropped() const { return m_gate_dropped.load(std::memory_order_relaxed); }

   // True while audio forwarding is held by the ForwardingGate. Wait-free,
   // safe to call from the PipeWire data callback.
   bool ForwardingHeld() const { return m_gate->Held(); }

protected:
   Buffer(const std::shared_ptr<DeviceInterface>& d,
          const std::shared_ptr<ForwardingGate>& gate)
      :m_device{d}
      ,m_gate{gate}
   {
   }

   std::weak_ptr<DeviceInterface> m_device;
   std::shared_ptr<ForwardingGate> m_gate;

   std::atomic<size_t> m_failed_writes{0};
   std::atomic<size_t> m_occupancy{0};
   std::atomic<size_t> m_high_occupancy{0};
   std::atomic<size_t> m_silence{0};
   std::atomic<size_t> m_buffer_full{0};
   std::atomic<size_t> m_gate_dropped{0};
};

}
