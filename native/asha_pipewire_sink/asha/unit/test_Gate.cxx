#include "unit_test.hh"

#include <glib.h>

#include "MockSide.hh"
#include "../Device.hh"
#include "../ForwardingGate.hh"
#include "../Buffer.hh"
#include "../BufferNone.hh"
#include "../BufferThreaded.hh"
#include "../BufferPoll.hh"
#include "../BufferTimed.hh"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <set>
#include <thread>
#include <vector>

#include <sys/socket.h>
#include <unistd.h>

using namespace asha;

namespace
{
   // A DeviceInterface test double that records every SendAudio call and can
   // optionally block inside SendAudio to freeze the caller at a known point
   // (deterministic synchronization instead of sleeps).
   class MockTransport: public DeviceInterface
   {
   public:
      bool SendAudio(const RawS16& samples, uint64_t /*expected_generation*/ = UINT64_MAX) override
      {
         {
            std::unique_lock<std::mutex> lock(m_mutex);
            m_waiters++;
            m_cv.notify_all();
            if (m_block)
               m_cv.wait(lock, [this]{ return !m_block; });
            m_waiters--;
            m_sends.push_back(samples.l[0]); // First left sample identifies the frame.
         }
         m_send_count++;
         return m_result;
      }
      void StreamStart() override { m_starts++; }
      void StreamStop() override { m_stops++; }

      void Block(bool b)
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         m_block = b;
         m_cv.notify_all();
      }

      // Wait until the sender is inside SendAudio (blocked or about to record).
      bool WaitInSend(int count, int timeout_ms)
      {
         std::unique_lock<std::mutex> lock(m_mutex);
         return m_cv.wait_for(lock, std::chrono::milliseconds(timeout_ms),
                              [&]{ return m_waiters >= count; });
      }

      // Wait until a condition on the send count holds. Bounded polling wait
      // with a deadline; used for eventual async completions.
      template <typename Pred>
      bool WaitFor(Pred pred, int timeout_ms)
      {
         auto deadline = std::chrono::steady_clock::now() +
                         std::chrono::milliseconds(timeout_ms);
         while (std::chrono::steady_clock::now() < deadline)
         {
            if (pred())
               return true;
            std::this_thread::sleep_for(std::chrono::milliseconds(1));
         }
         return pred();
      }

      std::vector<int16_t> Sends() const
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         return m_sends;
      }

      // Real (non-silence) frames that reached SendAudio. Test frames always
      // carry a non-zero marker; the synthesized SILENCE frame (all zeros)
      // is excluded so that assertions about which audio frames reached the
      // transport are timing-independent.
      std::vector<int16_t> RealSends() const
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         std::vector<int16_t> ret;
         for (auto v : m_sends)
            if (v != 0)
               ret.push_back(v);
         return ret;
      }

      int RealSendCount() const
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         int ret = 0;
         for (auto v : m_sends)
            if (v != 0)
               ++ret;
         return ret;
      }

      std::atomic<int> m_send_count{0};
      std::atomic<int> m_starts{0};
      std::atomic<int> m_stops{0};
      std::atomic<bool> m_result{true};

   private:
      mutable std::mutex m_mutex;
      std::condition_variable m_cv;
      bool m_block = false;
      int m_waiters = 0;
      std::vector<int16_t> m_sends;
   };

   RawS16 Frame(int16_t marker)
   {
      RawS16 f{};
      f.l[0] = marker;
      f.r[0] = marker;
      return f;
   }

   // A MockSide with a working socket so that Device::SendAudio can get past
   // its poll() readiness check, plus a WriteAudioFrame counter.
   class CountingSide: public MockSide
   {
   public:
      CountingSide()
      {
         int fds[2];
         ASSERT_TRUE(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
         m_sock = fds[1]; // Keep the write end; close the read end.
         close(fds[0]);
         // Sides are only handed to the Device after they reached STOPPED.
         SetState(STOPPED);
      }
      ~CountingSide() { if (m_sock >= 0) close(m_sock); }
      int Sock() const { return m_sock; }
      WriteStatus WriteAudioFrame(const AudioPacket&) override
      {
         m_frames++;
         return WRITE_OK;
      }
      std::atomic<int> m_frames{0};

   private:
      int m_sock = -1;
   };
}


void test_gate_transitions()
{
   ForwardingGate gate;
   ASSERT_TRUE(gate.View().held == false);
   ASSERT_TRUE(gate.View().generation == 0);

   uint64_t g1 = gate.Hold();
   ASSERT_TRUE(g1 == 1);
   ASSERT_TRUE(gate.Held() == true);
   ASSERT_TRUE(gate.View().generation == 1);

   // Idempotent hold: no generation change.
   uint64_t g2 = gate.Hold();
   ASSERT_TRUE(g2 == 1);
   ASSERT_TRUE(gate.View().generation == 1);

   uint64_t g3 = gate.Release();
   ASSERT_TRUE(g3 == 2);
   ASSERT_TRUE(gate.Held() == false);

   // Idempotent release.
   uint64_t g4 = gate.Release();
   ASSERT_TRUE(g4 == 2);

   // Hold again: generation keeps increasing.
   ASSERT_TRUE(gate.Hold() == 3);
   ASSERT_TRUE(gate.Release() == 4);

   // The (held, generation) consistency invariant: starting from an open
   // gate at generation 0, held is true exactly when generation is odd.
   ASSERT_TRUE(gate.View().held == (gate.View().generation % 2 == 1));
}


void test_gate_concurrent_toggles()
{
   ForwardingGate gate;
   constexpr int THREADS = 8;
   constexpr int TOGGLES = 500;

   std::vector<std::thread> threads;
   for (int t = 0; t < THREADS; ++t)
   {
      threads.emplace_back([&gate]() {
         for (int i = 0; i < TOGGLES; ++i)
         {
            gate.Hold();
            // The invariant must hold from every thread at any point.
            auto view = gate.View();
            ASSERT_TRUE(view.held == (view.generation % 2 == 1));
            gate.Release();
            view = gate.View();
            ASSERT_TRUE(view.held == (view.generation % 2 == 1));
         }
      });
   }
   for (auto& t : threads)
      t.join();

   auto view = gate.View();
   // Every thread ends its loop with a release, so the final state must be
   // open and the generation even. The exact generation depends on how
   // often concurrent holds/releases overlapped and were absorbed
   // idempotently, so only consistency is asserted here; exact generation
   // accounting is covered by test_gate_transitions().
   ASSERT_TRUE(view.held == false);
   ASSERT_TRUE(view.generation % 2 == 0);
   ASSERT_TRUE(view.generation >= 2);
}


void test_buffer_none_gate()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferNone buffer(transport, gate);

   // Open: frame goes out.
   auto* p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(101);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->m_send_count == 1);
   ASSERT_TRUE(transport->Sends().at(0) == 101);

   // Held: NextBuffer refuses, so nothing can be queued or sent.
   gate->Hold();
   ASSERT_TRUE(buffer.NextBuffer() == nullptr);
   // Defensive path: a SendBuffer without a frame is counted, not sent.
   buffer.SendBuffer();
   ASSERT_TRUE(transport->m_send_count == 1);
   ASSERT_TRUE(buffer.GateDropped() == 1);

   // Release: forwarding resumes with fresh audio.
   gate->Release();
   p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(102);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->m_send_count == 2);
   ASSERT_TRUE(transport->Sends().at(1) == 102);
}


void test_buffer_threaded_open_forwarding()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferThreaded<4> buffer(transport, gate);

   // The startup flush sends every queued frame exactly once when the
   // transport accepts it: a successful send consumes its slot and the
   // flush continues (regression for the inverted SendAudio check that
   // stopped the flush after the first success, counted it as a failure
   // and left the slot queued, so the frame was sent twice -- once by the
   // flush and once again by ProcessSlot on the next tick). The mock
   // reports success (its default) and the assertions below fail on the
   // inverted implementation: it produced [10, 10, 11, 12, 13] with
   // failed_writes 1 instead of [10, 11, 12, 13] with failed_writes 0.

   // Fill the ring before the delivery thread exists, and arm the blocker
   // first: the very first tick must find a full ring and block inside the
   // startup flush on the first frame. This makes the sequence fully
   // deterministic (no silence tick can sneak in).
   transport->Block(true);
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(10 + i);
      buffer.SendBuffer();
   }
   buffer.StreamStart();
   ASSERT_TRUE(transport->m_starts == 1);

   ASSERT_TRUE(transport->WaitInSend(1, 2000));
   ASSERT_TRUE(transport->m_send_count == 0);

   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Occupancy() == 0; }, 2000));

   // The startup flushed every queued frame (frames 10..13), each exactly
   // once, in ring order, and counted no failures.
   auto sends = transport->RealSends();
   ASSERT_TRUE(sends.size() == 4)
      << "startup flush must send each queued frame exactly once, got "
      << sends.size() << " sends";
   ASSERT_TRUE(sends.at(0) == 10 && sends.at(1) == 11 && sends.at(2) == 12 && sends.at(3) == 13);
   ASSERT_TRUE(buffer.FailedWrites() == 0)
      << "a successful startup flush must not count failures";
   buffer.StreamStop(); // Buffer ignores this by design; stream stays active.
   ASSERT_TRUE(transport->m_stops == 0);
}


void test_buffer_threaded_hold_discards_incoming()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferThreaded<4> buffer(transport, gate);

   // Get past startup deterministically.
   transport->m_result = false;
   transport->Block(true);
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(10 + i);
      buffer.SendBuffer();
   }
   buffer.StreamStart();
   ASSERT_TRUE(transport->WaitInSend(1, 2000));
   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Occupancy() == 0; }, 2000));
   transport->m_result = true; // Steady state uses normal success reporting.

   // Hold and feed frames: they must be discarded at the source, and
   // silence must not be synthesized either. The transport is blocked with
   // a tick parked inside a (pre-hold) send first, so no tick can complete
   // concurrently with the sampling below: the parked send is released and
   // awaited before the baseline is taken, and every later tick sees the
   // held gate and skips both the send and the silence path.
   transport->Block(true);
   ASSERT_TRUE(transport->WaitInSend(1, 2000));
   gate->Hold();
   const size_t silence_at_hold = buffer.Silence();
   for (int i = 0; i < 10; ++i)
      ASSERT_TRUE(buffer.NextBuffer() == nullptr);
   ASSERT_TRUE(buffer.Occupancy() == 0);
   const int real_at_hold = transport->RealSendCount();

   // Release the parked pre-hold send and wait for it to land.
   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Silence() == silence_at_hold + 1; }, 2000));

   // Held window: several delivery ticks run; nothing may reach the
   // transport and no silence may be synthesized.
   transport->WaitFor([&]{ return false; }, 120);
   ASSERT_TRUE(transport->RealSendCount() == real_at_hold);
   ASSERT_TRUE(buffer.Silence() == silence_at_hold + 1);

   // Release: fresh audio is accepted and forwarded (steady state, one
   // frame per tick).
   gate->Release();
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(20 + i);
      buffer.SendBuffer();
   }
   ASSERT_TRUE(transport->WaitFor([&]{ return transport->RealSendCount() == real_at_hold + 4; }, 2000));
   auto sends = transport->RealSends();
   ASSERT_TRUE(sends.at(real_at_hold) == 20 && sends.at(real_at_hold + 3) == 23);
}


void test_buffer_threaded_stale_frames_cannot_leak()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferThreaded<4> buffer(transport, gate);

   // Queue 4 frames and freeze the delivery thread inside the first send.
   // (The mock reports success: with the fixed startup flush a successful
   // send continues the flush, so the frames queued before the hold are
   // re-checked against the gate and discarded as stale. The old inverted
   // flush needed a failing mock to keep the loop going at all.)
   transport->Block(true);
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(30 + i);
      buffer.SendBuffer();
   }
   buffer.StreamStart();
   ASSERT_TRUE(transport->WaitInSend(1, 2000));

   // While frame 30 is in flight (already past the gate), hold and release.
   // Frames 31..33 were queued before the hold and must never be sent.
   gate->Hold();
   gate->Release();

   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Occupancy() == 0; }, 2000));

   // Exactly one frame escaped: the one that was already being handed to
   // the transport when the hold request arrived. The rest were discarded.
   auto sends = transport->RealSends();
   ASSERT_TRUE(sends.size() == 1);
   ASSERT_TRUE(sends.at(0) == 30);
   ASSERT_TRUE(buffer.GateDropped() == 3);

   // Fresh audio queued after the release is forwarded (steady state).
   auto* p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(99);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->WaitFor([&]{ return transport->RealSendCount() == 2; }, 2000));
   sends = transport->RealSends();
   ASSERT_TRUE(sends.at(1) == 99);
}


void test_buffer_threaded_hold_blocks_all_sends()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferThreaded<4> buffer(transport, gate);

   // Get past startup with the gate open (the mock reports success; the
   // fixed flush forwards every queued frame exactly once).
   transport->Block(true);
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(40 + i);
      buffer.SendBuffer();
   }
   buffer.StreamStart();
   ASSERT_TRUE(transport->WaitInSend(1, 2000));
   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Occupancy() == 0; }, 2000));
   ASSERT_TRUE(transport->RealSendCount() == 4);

   // Now hold and feed frames. They must be discarded at the source. As in
   // the hold-discards test, park a delivery tick inside a (pre-hold)
   // silence send first and await it, so no tick can complete concurrently
   // with the baseline sampling; every later tick sees the held gate.
   transport->Block(true);
   ASSERT_TRUE(transport->WaitInSend(1, 2000));
   gate->Hold();
   const size_t silence_at_hold = buffer.Silence();
   for (int i = 0; i < 4; ++i)
      ASSERT_TRUE(buffer.NextBuffer() == nullptr);
   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Silence() == silence_at_hold + 1; }, 2000));
   transport->WaitFor([&]{ return false; }, 120);
   ASSERT_TRUE(transport->RealSendCount() == 4);
   ASSERT_TRUE(buffer.Silence() == silence_at_hold + 1);

   // Queued audio from before the hold is gone; release and verify fresh
   // audio flows.
   gate->Release();
   auto* p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(50);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->WaitFor([&]{ return transport->RealSendCount() == 5; }, 2000));
   ASSERT_TRUE(transport->RealSends().at(4) == 50);
}


void test_buffer_threaded_rapid_toggle()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferThreaded<4> buffer(transport, gate);

   // Freeze delivery on the first frame, then toggle the gate rapidly while
   // stale frames sit in the ring. No stale frame may escape, no matter how
   // fast the gate changes. (The mock reports success: the fixed flush
   // re-checks the gate for every frame after the in-flight one.)
   transport->Block(true);
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(60 + i);
      buffer.SendBuffer();
   }
   buffer.StreamStart();
   ASSERT_TRUE(transport->WaitInSend(1, 2000));

   for (int i = 0; i < 200; ++i)
   {
      gate->Hold();
      gate->Release();
   }
   ASSERT_TRUE(gate->View().held == false);

   transport->Block(false);
   ASSERT_TRUE(transport->WaitFor([&]{ return buffer.Occupancy() == 0; }, 2000));

   auto sends = transport->RealSends();
   ASSERT_TRUE(sends.size() == 1); // Only the in-flight frame 60.
   ASSERT_TRUE(sends.at(0) == 60);
   ASSERT_TRUE(buffer.GateDropped() == 3);

   // Fresh frames after the storm are forwarded (steady state now uses the
   // normal success reporting).
   transport->m_result = true;
   for (int i = 0; i < 2; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(70 + i);
      buffer.SendBuffer();
   }
   // Steady state delivers one frame per 20ms tick.
   ASSERT_TRUE(transport->WaitFor([&]{ return transport->RealSendCount() == 3; }, 2000));
   sends = transport->RealSends();
   ASSERT_TRUE(sends.at(1) == 70 && sends.at(2) == 71);
}


void test_buffer_poll_gate()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferPoll<4> buffer(transport, gate);

   // Startup: ring must fill before anything is sent (6 silence packets
   // first, then traffic on subsequent flushes).
   for (int i = 0; i < 4; ++i)
   {
      auto* p = buffer.NextBuffer();
      ASSERT_TRUE(p != nullptr);
      *p = Frame(80 + i);
      buffer.SendBuffer();
   }
   // Filling the ring triggered the startup silence preload.
   ASSERT_TRUE(transport->RealSendCount() == 0);
   ASSERT_TRUE(buffer.Silence() == 6);

   // Next NextBuffer flushes the queued frames.
   auto* p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   auto sends = transport->RealSends();
   ASSERT_TRUE(sends.size() == 4);
   ASSERT_TRUE(sends.at(0) == 80 && sends.at(3) == 83);

   // Queue one more frame, then hold before the next NextBuffer() gets a
   // chance to flush it. It must not reach the transport.
   p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(90);
   buffer.SendBuffer();
   gate->Hold();
   ASSERT_TRUE(buffer.NextBuffer() == nullptr); // Discards + drains ring.
   ASSERT_TRUE(buffer.Occupancy() == 0);
   ASSERT_TRUE(transport->RealSendCount() == 4);

   // Release and enqueue fresh audio; the stale frame must not be flushed
   // out, only the fresh one.
   gate->Release();
   p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(95);
   buffer.SendBuffer();
   p = buffer.NextBuffer(); // Triggers flush.
   ASSERT_TRUE(p != nullptr);
   sends = transport->RealSends();
   ASSERT_TRUE(sends.size() == 5);
   ASSERT_TRUE(sends.at(4) == 95);
   ASSERT_TRUE(buffer.GateDropped() == 1);
}


void test_buffer_timed_gate()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferTimed buffer(transport, gate);

   // Open: the first send after a long gap preloads 6 silence packets and
   // then sends the frame immediately.
   auto* p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(111);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->m_send_count == 7); // 6 silence + 1 audio.
   ASSERT_TRUE(transport->RealSendCount() == 1);
   ASSERT_TRUE(buffer.Silence() == 6);

   // Held: silence preload and frame are skipped entirely.
   gate->Hold();
   ASSERT_TRUE(buffer.NextBuffer() == nullptr);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->m_send_count == 7);
   ASSERT_TRUE(buffer.GateDropped() == 1);

   // Released: fresh audio flows (no silence preload, the gap was short).
   gate->Release();
   p = buffer.NextBuffer();
   ASSERT_TRUE(p != nullptr);
   *p = Frame(112);
   buffer.SendBuffer();
   ASSERT_TRUE(transport->m_send_count == 8);
   ASSERT_TRUE(transport->RealSendCount() == 2);
   ASSERT_TRUE(transport->RealSends().at(1) == 112);
}


void test_device_sendaudio_gate()
{
   auto gate = std::make_shared<ForwardingGate>();
   auto device = std::make_shared<Device>("GateDevice", gate);
   auto left = std::make_shared<CountingSide>();
   auto right = std::make_shared<CountingSide>();
   left->SetProps(true, 1234);
   right->SetProps(false, 1234);

   device->AddSide("left", left);
   device->AddSide("right", right);

   // Drive to STREAMING (single side first, like test_Device does).
   device->RemoveSide("right");
   device->StreamStart();
   ASSERT_TRUE(device->State() == Device::START_STREAMING);
   left->FinishCall(MockSide::START, true);
   ASSERT_TRUE(device->State() == Device::STREAMING);
   ASSERT_TRUE(left->State() == MockSide::STREAMING);

   // Open gate: audio reaches the sides.
   ASSERT_TRUE(device->SendAudio(Frame(1)) == true);
   ASSERT_TRUE(left->m_frames == 1);

   // From here on, watch for ASHA protocol commands triggered by the gate.
   // (The setup itself legitimately issued a START to reach STREAMING.)
   left->ClearCalls();

   // Held gate: audio is refused before encoding or transport access, and
   // no ASHA protocol commands are involved.
   gate->Hold();
   ASSERT_TRUE(device->SendAudio(Frame(2)) == false);
   ASSERT_TRUE(left->m_frames == 1);
   // The ASHA stream state is untouched by the gate.
   ASSERT_TRUE(device->State() == Device::STREAMING);
   ASSERT_TRUE(left->State() == MockSide::STREAMING);
   ASSERT_TRUE(!left->Called(MockSide::STOP));
   ASSERT_TRUE(!left->Called(MockSide::START));

   // Released gate: forwarding resumes without any restart.
   const uint64_t pre_hold_generation = gate->Generation() - 1;
   gate->Release();
   ASSERT_TRUE(device->SendAudio(Frame(3)) == true);
   ASSERT_TRUE(left->m_frames == 2);

   // Reproduce HOLD+RELEASE between the buffer's early check and the final
   // transport send. A frame carrying its original generation must still be
   // rejected after the gate has reopened.
   const uint64_t current_generation = gate->Generation();
   gate->Hold();
   gate->Release();
   ASSERT_TRUE(gate->Generation() > current_generation);
   ASSERT_TRUE(device->SendAudio(Frame(4), pre_hold_generation) == false);
   ASSERT_TRUE(left->m_frames == 2);
   ASSERT_TRUE(!left->Called(MockSide::STOP));
   ASSERT_TRUE(!left->Called(MockSide::START));

   device->RemoveSide("left");
}


void test_gate_does_not_touch_stream_lifecycle()
{
   auto transport = std::make_shared<MockTransport>();
   auto gate = std::make_shared<ForwardingGate>();
   BufferNone buffer(transport, gate);

   buffer.StreamStart();
   ASSERT_TRUE(transport->m_starts == 1);

   // Holding and releasing must not generate StreamStart/StreamStop calls
   // on the device (the PipeWire stream and ASHA lifecycle stay as they are).
   gate->Hold();
   gate->Hold();
   gate->Release();
   gate->Release();
   ASSERT_TRUE(transport->m_starts == 1);
   ASSERT_TRUE(transport->m_stops == 0);
}


int main()
{
   setenv("G_MESSAGES_DEBUG", "all", false);

   // test_device_sendaudio_gate drives the device state machine from this
   // thread; acquire the default main context so Device's marshalling entry
   // points take their inline main-thread path (same as test_Device.cxx).
   // The marshalled foreign-thread path is covered by test_Lifetime.cxx.
   GMainContext* ctx = g_main_context_default();
   if (!g_main_context_acquire(ctx))
      return 1;

   test_gate_transitions();
   test_gate_concurrent_toggles();
   test_buffer_none_gate();
   test_buffer_threaded_open_forwarding();
   test_buffer_threaded_hold_discards_incoming();
   test_buffer_threaded_stale_frames_cannot_leak();
   test_buffer_threaded_hold_blocks_all_sends();
   test_buffer_threaded_rapid_toggle();
   test_buffer_poll_gate();
   test_buffer_timed_gate();
   test_device_sendaudio_gate();
   test_gate_does_not_touch_stream_lifecycle();

   std::cout << "All tests passed\n";
   return 0;
}
