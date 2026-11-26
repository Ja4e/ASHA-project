#pragma once

#include "AudioPacket.hh"
#include "Buffer.hh"
#include "DeviceInterface.hh"
#include "ForwardingGate.hh"
#include "Now.hh"

#include <atomic>
#include <cassert>
#include <functional>
#include <thread>

#include <glib.h>
#include <pthread.h>

namespace asha
{

// The tested asha devices don't like the irregular packet delivery caused by
// the mismatch between the frame sizes between pipewire and asha. This class
// is designed to have a minimal 2~3 frame buffer and its own delivery thread
// that can regularly space out the frame delivery. If either side fails to
// write a packet, then we will drop a frame from both sides to try and let it
// catch up. If there is no packet ready, then we will write silence to keep
// the stream running.
//
// Forwarding gate: each ring slot is stamped with the gate generation at the
// time the frame is queued. The delivery thread re-reads the gate before
// sending, and only forwards a frame if the gate is open and the frame's
// generation still matches. Because the generation is bumped on every hold
// and every release (see ForwardingGate.hh), frames that were queued before
// or during a hold can never be sent afterwards, no matter how quickly the
// gate is toggled. Frames captured while the gate is held are discarded in
// NextBuffer(), so the ring cannot fill up with stale audio. While the gate
// is held, the delivery thread neither sends audio nor synthesizes silence;
// it just drains and discards whatever is queued.
template <size_t RING_SIZE>
class BufferThreaded: public Buffer
{
public:
   static_assert((RING_SIZE & (RING_SIZE - 1)) == 0, "RING_SIZE must be a power of two");
   static_assert(RING_SIZE > 1, "RING_SIZE must be at least 2");

   BufferThreaded(const std::shared_ptr<DeviceInterface>& d,
                  const std::shared_ptr<ForwardingGate>& gate)
      :Buffer(d, gate)
   {
   }

   virtual ~BufferThreaded() override
   {
      if (m_running)
      {
         Stop();
         auto device = m_device.lock();
         if (device)
            device->StreamStop();
      }
   }

   virtual RawS16* NextBuffer() override
   {
      // While forwarding is held, discard incoming audio instead of queuing
      // it. The caller treats nullptr as "no buffer available" and drops the
      // samples, so nothing stale can enter the ring during a hold.
      if (m_gate->Held())
         return nullptr;

      // ...RxxW...
      size_t idx = m_write.load(std::memory_order_relaxed);
      size_t read = m_read.load(std::memory_order_acquire);

      if (idx - read >= RING_SIZE)
      {
         m_buffer_full.fetch_add(1, std::memory_order_relaxed);
         return nullptr;
      }
      return &m_buffer[idx & (RING_SIZE-1)].samples;
   }

   virtual void SendBuffer() override
   {
      assert(m_write >= m_read);
      assert(m_write < m_read + RING_SIZE);
      // Stamp the slot with the current gate generation as the frame enters
      // the ring. The delivery thread will only send this frame if the gate
      // is open and the generation is still current at send time.
      m_buffer[m_write.load(std::memory_order_relaxed) & (RING_SIZE-1)].generation =
         m_gate->Generation();
      ++m_write;
   }

   virtual void StreamStart() override
   {
      if (!m_running)
      {
         auto device = m_device.lock();
         if (device)
         {
            device->StreamStart();
            Start();
         }
      }
   }

   virtual void StreamStop() override
   {
      // Ignore. We only stop the stream when we quit.
   }

protected:
   void Start()
   {
      if (!m_thread.joinable())
      {
         g_info("Starting asynchronous buffer thread");
         m_startup = true;
         m_running = true;
         m_thread = std::thread(&BufferThreaded::DeliveryThread, this);
         pthread_setname_np(m_thread.native_handle(), "buffer_encode");
      }
   }

   void Stop()
   {
      if (m_thread.joinable())
      {
         g_info("Stopping asynchronous buffer thread");

         m_running = false;
         m_thread.join();
      }
   }

   // Attempt to send a single queued slot. Takes a fresh snapshot of the
   // gate immediately before the send, so that a hold that engages while a
   // flush loop is running is still honored for every subsequent frame.
   void ProcessSlot(size_t idx)
   {
      auto device = m_device.lock();
      if (!device)
         return;

      auto& slot = m_buffer[idx & (RING_SIZE-1)];
      GateView view = m_gate->View();
      if (view.held || slot.generation != view.generation)
      {
         // The frame was queued before the current forwarding session
         // started (or the gate is held right now). Drop it without
         // touching the encoder or the ASHA transport. It must still be
         // consumed from the ring, or it would be re-examined every tick
         // and block the producer.
         ++m_gate_dropped;
         ++m_read;
         return;
      }
      if (!device->SendAudio(slot.samples, slot.generation))
      {
         ++m_failed_writes;
         // If we failed to send a packet, drop an extra from input
         size_t write = m_write.load(std::memory_order_acquire);
         if (write > idx + 1)
         {
            ++m_read;
            m_buffer_full.fetch_add(1, std::memory_order_relaxed);
         }
      }
      ++m_read;
   }

   void DeliveryThread()
   {
      // Need to deliver a packet every 20 ms. Wake up every 5 ms and check for
      // one.
      static const struct timespec SLEEP_INTERVAL{0, 5000000};
      static constexpr uint64_t INTERVAL = 20000000;
      static const RawS16 SILENCE = {};

      uint64_t next = Now() + INTERVAL;
      while (m_running)
      {
         uint64_t now = Now();
         if (now > next)
         {
            // ...RxxW...
            size_t idx = m_read.load(std::memory_order_relaxed);
            size_t write = m_write.load(std::memory_order_acquire);
            m_occupancy.store(write - idx, std::memory_order_relaxed);
            size_t occ = m_occupancy.load(std::memory_order_relaxed);
            size_t high = m_high_occupancy.load(std::memory_order_relaxed);
            if (occ > high)
               m_high_occupancy.store(occ, std::memory_order_relaxed);
            if (write > idx)
            {
               // Make sure we fill up our ring at least halfway before
               // starting, so that we can fill the buffers on the hearing
               // devices.
               if (m_startup)
               {
                  if (m_occupancy < RING_SIZE)
                     continue;
                  m_startup = false;
                  // Flush all available packets to start up. Each frame
                  // re-checks the gate so that a hold that engages mid-flush
                  // is honored for every frame after it. A failed send
                  // counts, drops one extra frame so the ring drains and the
                  // devices can catch up (same policy as ProcessSlot), and
                  // stops the flush; a successful send consumes its slot and
                  // the flush continues.
                  auto device = m_device.lock();
                  if (device)
                  {
                     for (; idx < write; ++idx)
                     {
                        auto& slot = m_buffer[idx & (RING_SIZE-1)];
                        GateView view = m_gate->View();
                        if (view.held || slot.generation != view.generation)
                        {
                           // Stale or held: discard instead of flushing.
                           ++m_gate_dropped;
                           continue;
                        }

                        if (!device->SendAudio(slot.samples, slot.generation))
                        {
                           ++m_failed_writes;
                           if (write > idx + 1)
                           {
                              // Drop an extra from input so the ring drains
                              // (same policy as ProcessSlot: the failed slot
                              // and one more are consumed).
                              ++idx;
                              m_buffer_full.fetch_add(1, std::memory_order_relaxed);
                           }
                           ++idx;   // consume the failed slot
                           break;
                        }
                     }
                  }
                  m_read = idx;
               }
               else
               {
                  ProcessSlot(idx);
               }
            }
            else if (!m_gate->Held())
            {
               // Buffer was empty. This isn't necessarily unexpected, as
               // pipewire will stop streaming data if nobody is producing it.
               // TODO: should we continue to stream silence? My hearing aids
               //       tend to shut off one side for some reason if there is
               //       no more data, and then it takes it about a second to
               //       start playing data again when it arrives, leaving gaps
               //       in the audio. Its also possible that we have somehow
               //       overtaken pipewire, and it may be better to just skip
               //       the packet to allow the hearing devices to drain their
               //       buffers and catch up.
               //
               // While the forwarding gate is held we must not send silence
               // either, so this path is skipped entirely during a hold.
               auto device = m_device.lock();
               if (device)
               {
                  if (!device->SendAudio(SILENCE, m_gate->Generation()))
                     ++m_failed_writes;
                  ++m_silence;
               }
            }
            next += INTERVAL;
         }
         else
         {
            // Try and sleep until the next packet is needed. If this sleep
            // isn't reliable enough, we can switch to sleeping for 5ms or so.
            struct timespec sleep_interval {0, (uint32_t)(next - now)};
            nanosleep(&SLEEP_INTERVAL, nullptr);
         }
      }
   }

private:
   struct Slot
   {
      RawS16 samples{};
      uint64_t generation = 0;
   };

   bool m_startup = true; // Written before the thread starts; then only the delivery thread.
   std::atomic<bool> m_running{false};
   std::thread m_thread;

   // Use padding to force reader/writer vars to be on their own cache lines.
   uint8_t m_padding0[64 - 4 * sizeof(std::atomic<size_t>)];
   std::atomic<size_t> m_read{};
   uint8_t m_padding1[64 - 2 * sizeof(std::atomic<size_t>)];
   std::atomic<size_t> m_write{};
   uint8_t m_padding2[64];

   Slot m_buffer[RING_SIZE];
};

}
