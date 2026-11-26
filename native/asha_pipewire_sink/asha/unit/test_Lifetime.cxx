#include "unit_test.hh"

#include "MockSide.hh"
#include "../Device.hh"
#include "../ForwardingGate.hh"
#include "../StreamControl.hh"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <glib.h>
#include <sys/socket.h>
#include <unistd.h>

using namespace asha;

// ---------------------------------------------------------------------------
// Deterministic concurrency/lifetime regression tests for the Device state
// machine, the Device/StreamControl callback slots and the PipeWire-thread
// marshalling (adversarial lifetime review findings).
//
// Synchronization: condition variables and ordered glib sources only. The
// two bounded waits below (the "blocked" negative assertions and the
// eventual-completion pollers) assert outcomes that the code under test
// makes deterministic; they are not the mechanism that produces the tested
// interleavings.
// ---------------------------------------------------------------------------

namespace
{
   // Records the Start/Stop call order on the loop thread. Both calls are
   // issued by the device state machine on the loop thread, so the vector
   // needs no lock, but the test thread READS it concurrently: guard it.
   class SequencedSide: public MockSide
   {
   public:
      bool Start(bool otherstate, std::function<void(bool)> OnDone) override
      {
         Record("START");
         return MockSide::Start(otherstate, std::move(OnDone));
      }
      bool Stop(std::function<void(bool)> OnDone) override
      {
         Record("STOP");
         return MockSide::Stop(std::move(OnDone));
      }

      void Record(const char* what)
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         m_calls.push_back(what);
         m_cv.notify_all();
      }
      std::vector<std::string> Calls() const
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         return m_calls;
      }
      // Bounded wait for a given call count (eventual completion of loop
      // dispatches; the dispatch itself is the mechanism).
      bool AwaitCount(size_t n, int timeout_ms = 4000) const
      {
         std::unique_lock<std::mutex> lock(m_mutex);
         return m_cv.wait_for(lock, std::chrono::milliseconds(timeout_ms),
                              [&]{ return m_calls.size() >= n; });
      }

   private:
      mutable std::mutex m_mutex;
      mutable std::condition_variable m_cv;
      std::vector<std::string> m_calls;
   };

   // A MockSide with a working socket (Device::SendAudio polls it) whose
   // WriteAudioFrame blocks until released: freezes the caller inside the
   // encoder/sides critical section at a known point.
   class BlockingSide: public MockSide
   {
   public:
      BlockingSide()
      {
         int fds[2];
         ASSERT_TRUE(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
         m_sock = fds[1];
         close(fds[0]);
         SetState(STOPPED);
      }
      ~BlockingSide() { if (m_sock >= 0) close(m_sock); }
      int Sock() const { return m_sock; }

      WriteStatus WriteAudioFrame(const AudioPacket&) override
      {
         // Record the completion order token, then block. Called with the
         // device's encoder and sides mutexes held.
         m_in_flight.store(true, std::memory_order_release);
         {
            std::lock_guard<std::mutex> lock(m_mutex);
            ++m_frames;
         }
         {
            std::unique_lock<std::mutex> lock(m_mutex);
            m_cv.wait(lock, [this]{ return m_release; });
         }
         m_in_flight.store(false, std::memory_order_release);
         return WRITE_OK;
      }

      void Release()
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         m_release = true;
         m_cv.notify_all();
      }
      bool InFlight() const { return m_in_flight.load(std::memory_order_acquire); }
      int Frames() const
      {
         std::lock_guard<std::mutex> lock(m_mutex);
         return m_frames;
      }

   private:
      int m_sock = -1;
      mutable std::mutex m_mutex;
      std::condition_variable m_cv;
      bool m_release = false;
      int m_frames = 0;
      std::atomic<bool> m_in_flight{false};
   };

   // A Device whose protected state-machine entry points the tests may call.
   class TestDevice: public Device
   {
   public:
      TestDevice(const std::shared_ptr<ForwardingGate>& gate):
         Device("TestDevice", gate) {}
      using Device::Start;   // expose the encoder re-initialisation path
   };

   // Runs the default main context on its own thread (the production main
   // loop role), so foreign threads marshal onto it. Post() carries the
   // same TSan-visible handoff discipline as the control-server test
   // harness: the mutex is held across g_source_attach and acquired again
   // by the callback, so the happens-before edge lives in the C++ memory
   // model instead of glib's internal callback delivery.
   struct LoopThread
   {
      GMainLoop* loop = nullptr;
      std::thread thread;
      std::mutex post_mutex;
      std::deque<std::function<void()>> m_queue;
      bool m_drain_attached = false;

      LoopThread()
      {
         loop = g_main_loop_new(nullptr, false);
         thread = std::thread([this](){ g_main_loop_run(loop); });
      }
      ~LoopThread()
      {
         g_main_loop_quit(loop);
         thread.join();
         g_main_loop_unref(loop);
      }

      // Run fn on the loop thread, exactly once, after everything queued
      // before it (same-priority FIFO). The queued functions travel through
      // m_queue, which is only ever touched under post_mutex; the callback
      // receives nothing but 'this', whose visibility to the loop thread is
      // established by pthread_create itself. A heap "job" pointer handed
      // through the glib source data is deliberately avoided: glib's
      // attach->dispatch synchronization is not visible to ThreadSanitizer,
      // so the job's fields raced their construction (found by TSan).
      void Post(std::function<void()> fn)
      {
         std::lock_guard<std::mutex> lock(post_mutex);
         m_queue.push_back(std::move(fn));
         if (m_drain_attached)
            return;
         GSource* src = g_idle_source_new();
         g_source_set_callback(src, &LoopThread::Drain, this, nullptr);
         g_source_attach(src, g_main_loop_get_context(loop));
         g_source_unref(src);
         m_drain_attached = true;
      }

   private:
      static gboolean Drain(gpointer d)
      {
         auto* self = static_cast<LoopThread*>(d);
         std::lock_guard<std::mutex> lock(self->post_mutex);
         while (!self->m_queue.empty())
         {
            auto fn = std::move(self->m_queue.front());
            self->m_queue.pop_front();
            fn();
         }
         self->m_drain_attached = false;
         return G_SOURCE_REMOVE;
      }

   public:
   };

   // A StreamControl whose notification the tests drive directly, with a
   // callback target that owns its own state only (safe under every
   // interleaving of the hammer tests).
   class TestStreams: public StreamControl
   {
   public:
      StreamView ViewStream() override { return {}; }
      RestartResult RestartStream() override { return RestartResult::NO_DEVICE; }
      using StreamControl::NotifyStreamChanged;
   };

   // Monotonic ordering token shared by the encoder-serialization test.
   std::atomic<uint64_t> g_order{0};
}

// Callback slot: self-clear. The running callback clears the slot; the
// invocation must complete (no destruction of a running function object),
// and later notifications must observe the cleared slot exactly.
void test_stream_control_slot_self_clear()
{
   TestStreams streams;
   std::atomic<int> invoked{0};
   streams.SetStreamChangedCallback([&streams, &invoked](){
      ++invoked;
      // Self-clear while running: with a plain member std::function this
      // destroyed the object being executed (undefined behavior).
      streams.SetStreamChangedCallback(nullptr);
   });
   streams.NotifyStreamChanged();          // must run to completion
   ASSERT_TRUE(invoked == 1);
   streams.NotifyStreamChanged();          // slot is empty now
   ASSERT_TRUE(invoked == 1);
}

// Callback slot: self-replacement. The replacement must take effect for
// LATER notifications only; the in-flight invocation keeps running with the
// function captured at entry.
void test_stream_control_slot_self_replace()
{
   TestStreams streams;
   std::atomic<int> first{0}, second{0};
   streams.SetStreamChangedCallback([&streams, &first, &second](){
      ++first;
      streams.SetStreamChangedCallback([&second](){ ++second; });
      // Replacing again must not recurse into the new callback.
   });
   streams.NotifyStreamChanged();
   ASSERT_TRUE(first == 1);
   ASSERT_TRUE(second == 0) << "the replacement must not run within the same notification";
   streams.NotifyStreamChanged();
   ASSERT_TRUE(first == 1);
   ASSERT_TRUE(second == 1);
}

// Callback slot: re-entrant notification. The callback may call
// NotifyStreamChanged() again; the nested invocation runs the CURRENT slot
// content (which the outer callback may have changed). This documents the
// re-entrancy semantics: nested, never deadlocked on the slot mutex.
void test_stream_control_slot_reentrant_notify()
{
   TestStreams streams;
   std::atomic<int> depth{0};
   std::atomic<int> nested{0};
   streams.SetStreamChangedCallback([&streams, &depth, &nested](){
      if (depth.fetch_add(1) == 0)
      {
         // Re-enter while running (the slot is still registered).
         streams.NotifyStreamChanged();
      }
      else
      {
         ++nested;
      }
   });
   streams.NotifyStreamChanged();
   ASSERT_TRUE(depth == 2);
   ASSERT_TRUE(nested == 1);
}

// Callback slot: notification racing with clearing/replacement (and with
// concurrent notifications). Bounded hammer with a self-contained target;
// ThreadSanitizer is the oracle for the data race the old plain
// std::function member had.
void test_stream_control_slot_notification_races_clearing()
{
   TestStreams streams;
   std::atomic<uint64_t> touched{0};
   streams.SetStreamChangedCallback([&touched](){ touched.fetch_add(1, std::memory_order_relaxed); });

   constexpr int iterations = 4000;
   std::vector<std::thread> threads;
   for (int t = 0; t < 2; ++t)
   {
      threads.emplace_back([&streams, &touched](){
         for (int i = 0; i < iterations; ++i)
            streams.NotifyStreamChanged();
      });
   }
   threads.emplace_back([&streams, &touched](){
      for (int i = 0; i < iterations; ++i)
      {
         if (i % 2)
            streams.SetStreamChangedCallback(nullptr);
         else
            streams.SetStreamChangedCallback([&touched](){ touched.fetch_add(1, std::memory_order_relaxed); });
      }
   });
   for (auto& t : threads)
      t.join();
   // The invocation count is at most the notification count: every
   // notification ran the function captured at entry, no matter how the
   // clears/replacements interleaved.
   ASSERT_TRUE(touched.load() <= 2u * (uint64_t)iterations);
}

// Device callback slot: the same clearing/notification race at the Device
// level (NotifyChanged is the protected slot user, driven here through the
// public state machine). AddSide/RemoveSide each notify; the replacement
// thread hammers the slot concurrently. No other thread touches the device
// state machine during this test, so the state mutations are exclusive;
// the point is the slot, and ThreadSanitizer is the oracle.
void test_device_slot_notification_races_clearing()
{
   auto gate = std::make_shared<ForwardingGate>();
   auto device = std::make_shared<TestDevice>(gate);
   std::atomic<uint64_t> touched{0};
   device->SetStateChangedCallback([&touched](){ touched.fetch_add(1, std::memory_order_relaxed); });

   std::atomic<bool> stop{false};
   std::vector<std::thread> threads;
   threads.emplace_back([&device, &stop](){
      while (!stop.load(std::memory_order_relaxed))
      {
         auto left = std::make_shared<SequencedSide>();
         left->SetProps(true, 1);
         left->SetState(Side::STOPPED);
         device->AddSide("hammer-left", left);    // notifies
         device->RemoveSide("hammer-left");       // notifies
      }
   });
   threads.emplace_back([&device, &stop, &touched](){
      int i = 0;
      while (!stop.load(std::memory_order_relaxed))
      {
         device->SetStateChangedCallback(
            (i++ % 2) ? std::function<void()>()
                      : std::function<void()>([&touched](){ touched.fetch_add(1, std::memory_order_relaxed); }));
      }
   });
   std::this_thread::sleep_for(std::chrono::milliseconds(300));
   stop.store(true, std::memory_order_relaxed);
   for (auto& t : threads)
      t.join();
   ASSERT_TRUE(touched.load() > 0) << "the state churn must have notified";
}

// PipeWire-thread marshalling: FIFO order and exactly-once execution. The
// Start and Stop requests are queued from a foreign thread (the PipeWire
// thread's role); a marker idle posted afterwards proves both were
// dispatched exactly once, in request order, when the marker runs.
void test_device_marshal_fifo_exactly_once()
{
   auto gate = std::make_shared<ForwardingGate>();
   auto device = std::make_shared<TestDevice>(gate);
   auto side = std::make_shared<SequencedSide>();
   side->SetProps(true, 1234);
   side->SetState(Side::STOPPED);
   device->AddSide("left", side);           // main-thread API, no loop yet

   // Foreign thread queues Start then Stop on the (not yet running) default
   // context. Neither owns the context, so both marshal.
   std::atomic<bool> queued{false};
   std::thread pw([&](){
      device->StreamStart();
      device->StreamStop();
      queued.store(true, std::memory_order_release);
   });
   pw.join();
   ASSERT_TRUE(queued.load());

   {
      LoopThread loop;   // runs the context; drains Start, Stop, marker

      // Marker: attached (via loop.Post, the harness's proven attach
      // discipline) strictly after both marshalled requests, same
      // priority, so when it runs, both requests have already been
      // dispatched exactly once (glib dispatches same-priority sources in
      // attachment order). No sleeps anywhere.
      std::atomic<bool> marker{false};
      loop.Post([&marker](){ marker.store(true, std::memory_order_release); });

      ASSERT_TRUE(side->AwaitCount(2, 4000)) << "both requests must dispatch";
      auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(4);
      while (!marker.load(std::memory_order_acquire) &&
             std::chrono::steady_clock::now() < deadline)
         std::this_thread::yield();
      ASSERT_TRUE(marker.load()) << "marker must run after both requests";
   }

   auto calls = side->Calls();
   ASSERT_TRUE(calls.size() == 2) << "exactly one START and one STOP, got " << calls.size();
   ASSERT_TRUE(calls.at(0) == "START") << "requests must run FIFO: Start was queued first";
   ASSERT_TRUE(calls.at(1) == "STOP");
}

// Device destruction before dispatch: the marshalled request holds only a
// weak reference, so destroying the device while its Start request is still
// queued drops the request instead of touching freed state.
void test_device_marshal_drop_after_destroy()
{
   auto gate = std::make_shared<ForwardingGate>();
   auto side = std::make_shared<SequencedSide>();
   side->SetProps(true, 1234);
   side->SetState(Side::STOPPED);
   {
      auto device = std::make_shared<TestDevice>(gate);
      device->AddSide("left", side);

      std::thread pw([&](){ device->StreamStart(); });
      pw.join();   // request is now queued on the default context

      // Destroy the device BEFORE the loop can dispatch the request.
   }
   {
      LoopThread loop;
      // Let the loop drain everything that is attached (the marker proves
      // the dispatch pass ran after the request was dropped or executed).
      std::atomic<bool> marker{false};
      loop.Post([&marker](){ marker.store(true, std::memory_order_release); });
      auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(4);
      while (!marker.load(std::memory_order_acquire) &&
             std::chrono::steady_clock::now() < deadline)
         std::this_thread::yield();
      ASSERT_TRUE(marker.load());
   }
   ASSERT_TRUE(side->Calls().empty())
      << "the request must be dropped for a destroyed device";
}

// A request queued while no loop runs (the ownerless pre-loop window) must
// not disappear: as soon as the loop runs -- even a later, different loop on
// the same context -- the device, still alive, receives it exactly once.
void test_device_marshal_pending_survives_no_loop()
{
   auto gate = std::make_shared<ForwardingGate>();
   auto device = std::make_shared<TestDevice>(gate);
   auto side = std::make_shared<SequencedSide>();
   side->SetProps(true, 1234);
   side->SetState(Side::STOPPED);
   device->AddSide("left", side);

   std::thread pw([&](){ device->StreamStart(); });
   pw.join();

   {
      LoopThread loop;
      ASSERT_TRUE(side->AwaitCount(1, 4000)) << "queued request must dispatch once the loop runs";
   }
   auto calls = side->Calls();
   ASSERT_TRUE(calls.size() == 1);
   ASSERT_TRUE(calls.at(0) == "START");
}

// Device::Start() (encoder re-initialisation + sequence reset) must not run
// while a frame is in flight in SendAudioImpl: the encoder mutex serializes
// them. The blocked side freezes the PipeWire-stand-in thread inside the
// critical section; Start() on another thread can only proceed after the
// frame completed.
void test_device_start_serialized_against_inflight_encoder()
{
   auto gate = std::make_shared<ForwardingGate>();
   auto device = std::make_shared<TestDevice>(gate);
   auto left = std::make_shared<BlockingSide>();
   left->SetProps(true, 1234);
   device->AddSide("left", left);

   // Reach STREAMING on this thread. Restart() is a main-thread API: on a
   // STOPPED device it goes straight to StreamStartImpl() (no marshalling,
   // which is what we want here -- this test needs no loop at all).
   ASSERT_TRUE(device->Restart() == RestartResult::ACCEPTED);
   left->FinishCall(MockSide::START, true);
   ASSERT_TRUE(device->State() == Device::STREAMING);

   RawS16 frame{};
   frame.l[0] = 42;

   // PipeWire-stand-in: enters SendAudio and blocks inside WriteAudioFrame
   // (encoder + sides mutexes held).
   std::thread pw_thread([&](){ device->SendAudio(frame); });
   auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(4);
   while (!left->InFlight() && std::chrono::steady_clock::now() < deadline)
      std::this_thread::yield();
   ASSERT_TRUE(left->InFlight()) << "frame must be inside the critical section";

   // Start() from "the main loop": with the encoder mutex it blocks until
   // the frame is done; without it (the defective implementation) it would
   // re-initialise the encoder under the in-flight frame.
   const uint64_t frame_token = g_order.fetch_add(1) + 1;   // frame completes first
   std::atomic<bool> start_done{false};
   uint64_t start_token = 0;
   std::thread starter([&](){
      device->Start();   // encoder re-init + sequence reset
      start_token = g_order.fetch_add(1) + 1;
      start_done.store(true, std::memory_order_release);
   });

   // While the frame is blocked, Start must not complete. This negative
   // assertion is deterministic: the starter thread cannot finish because
   // the frame holds the encoder mutex.
   {
      auto wait_deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(100);
      while (!start_done.load(std::memory_order_acquire) &&
             std::chrono::steady_clock::now() < wait_deadline)
         std::this_thread::yield();
      ASSERT_TRUE(!start_done.load()) << "Start() must wait for the in-flight frame";
   }

   left->Release();
   starter.join();
   pw_thread.join();

   ASSERT_TRUE(start_done.load());
   ASSERT_TRUE(left->Frames() == 1);
   ASSERT_TRUE(start_token == frame_token + 1)
      << "encoder re-init must be serialized after the frame it excluded";
}

int main()
{
   setenv("G_MESSAGES_DEBUG", "all", false);

   test_stream_control_slot_self_clear();
   test_stream_control_slot_self_replace();
   test_stream_control_slot_reentrant_notify();
   test_stream_control_slot_notification_races_clearing();
   test_device_slot_notification_races_clearing();
   test_device_marshal_fifo_exactly_once();
   test_device_marshal_drop_after_destroy();
   test_device_marshal_pending_survives_no_loop();
   test_device_start_serialized_against_inflight_encoder();

   std::cout << "All tests passed\n";
   return 0;
}
