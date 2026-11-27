#pragma once


#include "AudioPacket.hh"
#include "Buffer.hh"
#include "ForwardingGate.hh"
#include "Now.hh"
#include "DeviceInterface.hh"

#include <cstddef>
#include <cassert>
#include <iostream>

namespace asha
{

// This keeps a buffer of packets ready, and once it is full, it will keep
// sending traffic until epoll says that there are no more slots ready.
// This will rely on the socket's epoll to tell us if the sockets are in
// sync, but it requires us to intentionally keep the audio latency high.
//
// Forwarding gate: ring slots are stamped with the gate generation when
// they are queued. Flush() drops any frame whose generation is stale (or
// that was queued while the gate was held) instead of sending it, so
// pre-hold audio can never leak out after a release. While the gate is
// held, NextBuffer() discards incoming audio, and Flush() drains the ring
// without touching the ASHA transport. NextBuffer()/SendBuffer()/Flush()
// all run on the same (PipeWire data) thread, so the ring indices need no
// locking; only the gate snapshot is atomic.
template <size_t RING_SIZE>
class BufferPoll: public Buffer
{
public:
   static_assert((RING_SIZE & (RING_SIZE - 1)) == 0, "RING_SIZE must be a power of two");
   static_assert(RING_SIZE > 1, "RING_SIZE must be at least 2");

   BufferPoll(const std::shared_ptr<DeviceInterface>& d,
              const std::shared_ptr<ForwardingGate>& gate)
      : Buffer(d, gate) {}
   virtual ~BufferPoll() override {}

   virtual RawS16* NextBuffer() override
   {
      // While forwarding is held, discard incoming audio and drain anything
      // that is still queued without sending it.
      if (m_gate->Held())
      {
         FlushHeld();
         return nullptr;
      }

      if (!m_startup)
         Flush();

      if (m_write - m_read >= RING_SIZE)
      {
         assert(!m_startup);
         m_buffer_full.fetch_add(1, std::memory_order_relaxed);
         return nullptr;
      }
      return &m_buffer[m_write & (RING_SIZE-1)].samples;
   }

   virtual void SendBuffer() override
   {
      assert(m_write >= m_read);
      assert(m_write < m_read + RING_SIZE);
      static const RawS16 SILENCE{};
      ++m_write;

      // Stamp the slot with the current gate generation as the frame enters
      // the ring. Flush() will only send it if the generation is still
      // current when it is dequeued.
      m_buffer[(m_write - 1) & (RING_SIZE-1)].generation = m_gate->Generation();

      // If we don't deliver any traffic for a while, kick back into startup
      // mode.
      uint64_t t = Now();
      if (t - m_stamp > ASHA_STREAM_DEPTH)
         m_startup = true;
      m_stamp = t;

      if (m_startup)
      {
         // Wait until the ring is full.
         if (m_write - m_read < RING_SIZE)
            return;

         m_startup = false;

         // Now that the ring is full, flush 6 packets of silence.
         for (size_t i = 0; i < 6; ++i)
         {
            // Don't synthesize silence while forwarding is held.
            if (m_gate->Held())
               return;
            auto device = m_device.lock();
            if (device)
            {
               if (!device->SendAudio(SILENCE, m_gate->Generation()))
                  return; // We know we can't send any real data, so quit;
            }
            else
               return;
            ++m_silence;
         }
      }
   }

   virtual void StreamStart() override
   {
      // TODO: If we have a pending stop waiting on buffered silence, maybe
      //       clear out the silence, set m_startup = true, and cancel the
      //       stop call?
      if (!m_started)
      {
         auto device = m_device.lock();
         if (device)
         {
            m_started = true;
            device->StreamStart();
         }
      }
   };

   virtual void StreamStop() override
   {
      // TODO: Put half a second of silence on the buffer, then don't actually
      //       callstop until the buffer is empty? This implies that we have a
      //       way to insert packets when Send/Next aren't getting called.
      //       perhaps a new idle() method that gets called when there is no
      //       traffic available?
      if (m_started)
      {
         auto device = m_device.lock();
         if (device)
         {
            m_started = false;
            device->StreamStop();
         }
      }
   };

private:
   void Flush()
   {
      m_occupancy.store(m_write - m_read, std::memory_order_relaxed);
      size_t occ = m_occupancy.load(std::memory_order_relaxed);
      if (occ > m_high_occupancy.load(std::memory_order_relaxed))
         m_high_occupancy.store(occ, std::memory_order_relaxed);

      // Write however much traffic it lets you each time.
      auto device = m_device.lock();
      if (device)
      {
         while (m_write > m_read)
         {
            auto& slot = m_buffer[m_read & (RING_SIZE - 1)];
            GateView view = m_gate->View();
            if (view.held || slot.generation != view.generation)
            {
               // Stale (queued before the current forwarding session) or the
               // gate was engaged between frames: discard instead of send.
               ++m_read;
               ++m_gate_dropped;
               continue;
            }
            if (!device->SendAudio(slot.samples, slot.generation))
               break;
            ++m_read;
         }
      }
   }

   // Drain the ring while the gate is held, discarding everything. Called
   // from the same thread as the producer, so no other thread is touching
   // the indices.
   void FlushHeld()
   {
      m_occupancy.store(m_write - m_read, std::memory_order_relaxed);
      size_t occ = m_occupancy.load(std::memory_order_relaxed);
      if (occ > m_high_occupancy.load(std::memory_order_relaxed))
         m_high_occupancy.store(occ, std::memory_order_relaxed);
      while (m_write > m_read)
      {
         ++m_read;
         ++m_gate_dropped;
      }
      m_occupancy.store(m_write - m_read, std::memory_order_relaxed);
   }

   bool m_startup = true;
   bool m_started = true;
   uint64_t m_stamp = 0;

   size_t m_read{};
   size_t m_write{};

   struct Slot
   {
      RawS16 samples{};
      uint64_t generation = 0;
   };
   Slot m_buffer[RING_SIZE];
};

}
