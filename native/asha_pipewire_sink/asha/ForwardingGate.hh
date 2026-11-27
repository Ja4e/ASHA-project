#pragma once

#include <atomic>
#include <cstdint>
#include <mutex>
#include <utility>

namespace asha
{

// A consistent snapshot of the forwarding gate, taken with a single atomic
// load. The held flag and the generation always correspond to the same
// gate state, so readers never observe a torn combination.
struct GateView
{
   bool held;
   uint64_t generation;
};


// Runtime-controllable gate for audio forwarding to the ASHA devices.
//
// When the gate is open (default), audio follows the existing path from the
// virtual PipeWire sink to the ASHA transport. When the gate is held, every
// component in the forwarding chain (PipeWire data callback, buffer
// algorithms, asynchronous delivery threads, and Device::SendAudio) discards
// audio instead of forwarding it. The PipeWire stream itself is never
// stopped, paused, or recreated by this class, and no ASHA protocol commands
// (Start/Stop) are sent as a result of holding or releasing.
//
// Stale-frame protection uses a generation counter. The generation is
// incremented on every state transition (both hold and release), so any
// frame that was queued before or during a hold is stamped with a generation
// that can never match the gate again:
//
//   open    (gen G)   -> frames stamped G are sent
//   hold    (gen G+1) -> held: everything is discarded, gen no longer matches G
//   release (gen G+2) -> held=false; only frames stamped G+2 may be sent
//
// Readers are expected to follow this pattern (see BufferThreaded,
// BufferPoll, Device::SendAudio):
//
//   GateView v = gate.View();
//   if (v.held)                        -> discard
//   else if (frame.gen != v.generation)-> stale frame, discard
//   else                               -> forward
//
// Threading:
//   - View()/Held()/Generation() are wait-free, lock-free, and real-time
//     safe. They are called from the PipeWire data callback and from the
//     asynchronous buffer delivery threads.
//   - Hold()/Release() take the short send-serialization mutex before their
//     atomic state transition. This makes the transition linearizable with
//     the final check + transport send. They are called from the glib main
//     loop, never from the PipeWire data callback.
//   - Holding never blocks, waits for Python, performs IPC, or allocates.
class ForwardingGate
{
public:
   ForwardingGate() = default;

   // Wait-free snapshot of the current gate state.
   GateView View() const
   {
      // Acquire: pairs with the release CAS in Hold()/Release(), so a reader
      // that observes a state change also observes everything before it.
      uint64_t s = m_state.load(std::memory_order_acquire);
      return GateView{(s & HELD_BIT) != 0, s >> GENERATION_SHIFT};
   }

   bool Held() const { return View().held; }
   uint64_t Generation() const { return View().generation; }

   // Serialize the final generation check and transport send against Hold()
   // and Release(). A mere atomic snapshot is insufficient: HOLD followed by
   // RELEASE could happen after a caller's check and before its send. The
   // callback must be short and must not call Hold()/Release() recursively.
   template <typename Fn>
   bool WithOpenGeneration(uint64_t expected_generation, Fn&& fn)
   {
      std::lock_guard<std::mutex> lock(m_send_mutex);
      const GateView view = View();
      if (view.held ||
          (expected_generation != CURRENT_GENERATION &&
           expected_generation != view.generation))
         return false;
      return static_cast<bool>(std::forward<Fn>(fn)());
   }

   // Used only for direct, non-buffered callers. Buffered frames must pass
   // the generation captured when their slot was acquired/queued.
   static constexpr uint64_t CURRENT_GENERATION = UINT64_MAX;

   // Engage the hold. Idempotent: if the gate is already held, the state and
   // generation are left untouched. Returns the generation after the call.
   uint64_t Hold()
   {
      std::lock_guard<std::mutex> lock(m_send_mutex);
      uint64_t s = m_state.load(std::memory_order_relaxed);
      while (!(s & HELD_BIT))
      {
         // open -> held: set the held bit and bump the generation in one
         // atomic step (layout: generation << 1 | held).
         if (m_state.compare_exchange_weak(s, s + 3,
               std::memory_order_acq_rel, std::memory_order_acquire))
            break;
      }
      return m_state.load(std::memory_order_relaxed) >> GENERATION_SHIFT;
   }

   // Release the hold. Idempotent: if the gate is already open, the state
   // and generation are left untouched. Returns the generation after the
   // call. The generation bump on release is what guarantees that frames
   // captured or stamped while the gate was held can never match again.
   uint64_t Release()
   {
      std::lock_guard<std::mutex> lock(m_send_mutex);
      uint64_t s = m_state.load(std::memory_order_relaxed);
      while (s & HELD_BIT)
      {
         // held -> open: clear the held bit and bump the generation.
         if (m_state.compare_exchange_weak(s, s + 1,
               std::memory_order_acq_rel, std::memory_order_acquire))
            break;
      }
      return m_state.load(std::memory_order_relaxed) >> GENERATION_SHIFT;
   }

private:
   static constexpr uint64_t HELD_BIT = 1;
   static constexpr int GENERATION_SHIFT = 1;

   // Layout: (generation << 1) | held. One atomic word so that readers get
   // a consistent (held, generation) pair without any multi-variable
   // ordering concerns. The generation occupies 63 bits and will not wrap.
   // Hold this across the final generation check and actual send. This mutex
   // is not used by View()/NextBuffer(), so those paths remain lock-free.
   std::mutex m_send_mutex;
   std::atomic<uint64_t> m_state{0};
};

}
