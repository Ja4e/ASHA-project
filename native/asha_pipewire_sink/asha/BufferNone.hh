#pragma once

#include "AudioPacket.hh"
#include "Buffer.hh"
#include "DeviceInterface.hh"

#include <atomic>
#include <cassert>
#include <thread>

namespace asha
{

// No buffering. Just forward the packet immediately.
//
// Forwarding gate: there is no queue to invalidate, so a held gate only
// needs to discard incoming audio at NextBuffer() and skip the send in
// SendBuffer(). Device::SendAudio() re-checks the gate as a final choke
// point.
class BufferNone: public Buffer
{
public:
   BufferNone(const std::shared_ptr<DeviceInterface>& d,
              const std::shared_ptr<ForwardingGate>& gate)
      :Buffer(d, gate) {}
   virtual ~BufferNone() override {}

   virtual RawS16* NextBuffer() override
   {
      // While forwarding is held, discard incoming audio instead of
      // handing the caller a buffer to fill.
      const GateView view = m_gate->View();
      if (view.held)
         return nullptr;
      m_buffer_generation = view.generation;
      return &m_buffer;
   }
   virtual void SendBuffer() override
   {
      // Fast-path rejection. Device::SendAudio() repeats this validation
      // under the send-serialization mutex to close the check/send race.
      const GateView view = m_gate->View();
      if (view.held || view.generation != m_buffer_generation)
      {
         ++m_gate_dropped;
         return;
      }
      auto device = m_device.lock();
      if (device)
      {
         if (!device->SendAudio(m_buffer, m_buffer_generation))
            ++m_failed_writes;
      }
   }

   virtual void StreamStart() override
   {
      auto device = m_device.lock();
      if (device)
      {
         device->StreamStart();
      }
   };

   virtual void StreamStop() override
   {
      auto device = m_device.lock();
      if (device)
      {
         device->StreamStop();
      }
   };

private:
   RawS16 m_buffer;
   uint64_t m_buffer_generation = 0;
};

}
