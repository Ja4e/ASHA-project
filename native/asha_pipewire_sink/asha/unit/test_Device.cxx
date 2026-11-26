#include "unit_test.hh"

#include <glib.h>

#include "MockSide.hh"
#include "../Device.hh"
#include "../ForwardingGate.hh"
#include <cassert>

using namespace asha;

class MockDevice: public Device
{

};

class test_Device
{
public:
   test_Device():
      m_d(new Device("MockDevice", std::make_shared<asha::ForwardingGate>())),
      m_left(new MockSide),
      m_right(new MockSide)
   {
      m_left->SetProps(true, HISYNC);
      m_right->SetProps(false, HISYNC);
   }

   ~test_Device()
   {
      m_d->RemoveSide(LEFT);
      m_d->RemoveSide(RIGHT);
   }

   // Stably progress the device to the indicated state.
   void InitToState(Device::AudioState state, bool both)
   {
      // Note that sides are not passed to the Device class until they have
      // already transitioned to the STOPPED state.
      m_d->RemoveSide(LEFT);
      m_d->RemoveSide(RIGHT);
      m_left->Reset();
      m_right->Reset();
      ASSERT_TRUE(m_d->State() == Device::UNINITIALIZED) << "Could not transition to UNINITIALIZED";
      ASSERT_TRUE(m_left->State() == Side::STOPPED);
      ASSERT_TRUE(m_right->State() == Side::STOPPED);
      if (state == Device::UNINITIALIZED) return;

      m_d->AddSide(LEFT, m_left);
      ASSERT_TRUE(m_left->State() == Side::STOPPED);
      if (both)
      {
         m_d->AddSide(RIGHT, m_right);
         ASSERT_TRUE(m_right->State() == Side::STOPPED);
      }
      ASSERT_TRUE(m_d->State() == Device::STOPPED) << "Could not transition to STOPPED";
      if (state == Device::STOPPED) return;

      m_d->StreamStart();
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING) << "Could not transition to START_STREAMING";
      if (state == Device::START_STREAMING) return;

      ASSERT_TRUE(m_left->Called(MockSide::START));
      ASSERT_TRUE(both == m_left->Arg(MockSide::START));
      m_left->FinishCall(MockSide::START, true);
      ASSERT_TRUE(m_left->State() == Side::STREAMING);
      if (both)
      {
         ASSERT_TRUE(m_left->Called(MockSide::START));
         // ASSERT_TRUE(false == m_left->Arg(MockSide::START)); // Don't know if this should be true or false.
         m_right->FinishCall(MockSide::START, true);
         ASSERT_TRUE(m_right->State() == Side::STREAMING);
      }
      ASSERT_TRUE(m_d->State() == Device::STREAMING) << "Could not transition to STREAMING";
      if (state == Device::STREAMING) return;

      assert(0 && "You forgot to add a state.");
   }

   void test_Init()
   {
      ASSERT_TRUE(m_d->State() == Device::UNINITIALIZED);
      ASSERT_TRUE(m_d->SideCount() == 0);
      ASSERT_TRUE(m_d->Name() == "MockDevice");
   }

   void test_RemoveAll(Device::AudioState state, bool both)
   {
      InitToState(state, both);
      m_d->RemoveSide(LEFT);
      m_d->RemoveSide(RIGHT);
      ASSERT_TRUE(m_d->State() == Device::UNINITIALIZED)
         << "state: " << state << " both: " << both;
   }

   void test_RemoveOneInit()
   {
      InitToState(Device::STOPPED, true);
      m_d->RemoveSide(RIGHT);

      // Left should have been notified.
      ASSERT_TRUE(m_left->Called(MockSide::OTHER));
      ASSERT_TRUE(false == m_left->Arg(MockSide::OTHER));

      // Shouldn't modify the state (We haven't started yet)
      ASSERT_TRUE(m_d->State() == Device::STOPPED);
   }

   void test_RemoveOneStopped()
   {
      InitToState(Device::STOPPED, true);
      m_d->RemoveSide(RIGHT);

      // Left should have been notified.
      ASSERT_TRUE(m_left->Called(MockSide::OTHER));
      ASSERT_TRUE(false == m_left->Arg(MockSide::OTHER));

      // Shouldn't modify the state
      ASSERT_TRUE(m_d->State() == Device::STOPPED);
   }

   void test_RemoveOneStreaming()
   {
      InitToState(Device::STREAMING, true);
      m_d->RemoveSide(RIGHT);

      // Left should have been notified.
      ASSERT_TRUE(m_left->Called(MockSide::OTHER));
      ASSERT_TRUE(false == m_left->Arg(MockSide::OTHER));

      // This should stop and restart the stream.
      ASSERT_TRUE(m_left->Called(MockSide::STOP));

      // Already streaming, if we remove a side, it should stop and restart.
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);         // ie, waiting for sides to enter stopped
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STOP);
      m_left->FinishCall(MockSide::STOP, true);                // Stop only remaining side.
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->Called(MockSide::START));            // It should have attempted to restart.
      ASSERT_TRUE(false == m_left->Arg(MockSide::START));
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STREAM);
      m_left->FinishCall(MockSide::START, true);
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
   }

   void test_AddOneInit()
   {
      InitToState(Device::UNINITIALIZED, false);
      m_d->AddSide(RIGHT, m_right);
      // Shouldn't modify the state (We haven't started yet)
      ASSERT_TRUE(m_d->State() == Device::STOPPED);
      ASSERT_TRUE(m_right->State() == asha::Side::STOPPED);
   }

   void test_AddOneStopped()
   {
      InitToState(Device::STOPPED, false);
      m_d->AddSide(RIGHT, m_right);
      
      // Should remain in STOPPED, since we never started yet.
      ASSERT_TRUE(m_d->State() == Device::STOPPED);
      ASSERT_TRUE(m_right->State() == asha::Side::STOPPED);
      ASSERT_TRUE(m_left->State() == asha::Side::STOPPED);
   }

   void test_AddOneStreaming()
   {
      InitToState(Device::STREAMING, false);
      m_d->AddSide(RIGHT, m_right);

      // Already streaming, if we add a side, it should stop and restart.
      ASSERT_TRUE(m_left->Called(MockSide::STOP));
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STOP);
      ASSERT_TRUE(m_right->State() == Side::STOPPED);
      m_left->FinishCall(MockSide::STOP, true);

      // Once the right side has finished connecting, the device should
      // request that they both start again.
      ASSERT_TRUE(m_left->Called(MockSide::START));
      ASSERT_TRUE(m_right->Called(MockSide::START));
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STREAM);
      ASSERT_TRUE(m_right->State() == Side::WAITING_FOR_STREAM);

      // Once both sides are ready, it should transition to STREAMING
      // TODO: I haven't figured out to do with start::otherstate here.
      //       Is it supposed to be true if we are connected? Or only if
      //       the other side has been sent a start command? Or should
      //       the other side have acknowledged it first?
      // TODO: Also... if acp start has been sent with otherstate false
      //       on both of them, should we send a status other side
      //       connected? This unit test should be filled in with the
      //       correct assumptions if we ever figure it out.
      m_left->FinishCall(MockSide::START, true);
      ASSERT_TRUE(m_left->State() == Side::STREAMING);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      m_right->FinishCall(MockSide::START, true);
      ASSERT_TRUE(m_right->State() == Side::STREAMING);
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
   }

   void test_FailOneStreamStart()
   {
      InitToState(Device::START_STREAMING, false);

      // On start, if a device fails, it should retry to reinitialize it.
      m_left->ClearCalls();
      m_left->FinishCall(MockSide::START, false);
      ASSERT_TRUE(m_left->Called(asha::MockSide::START));
      ASSERT_TRUE(m_left->State() == MockSide::WAITING_FOR_STREAM);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);

      // Allow it to finish this time, and verify that it made it to streaming.
      m_left->FinishCall(MockSide::START, true);
      ASSERT_TRUE(m_left->State() == MockSide::STREAMING);
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
   }

   void test_FailTwoStreamStart()
   {
      InitToState(Device::START_STREAMING, true);
      m_left->ClearCalls();
      m_right->ClearCalls();

      // Allow left to finish, but fail right.
      m_left->FinishCall(MockSide::START, true);
      m_right->FinishCall(MockSide::START, false);
      ASSERT_TRUE(m_left->State() == MockSide::STREAMING);
      ASSERT_TRUE(!m_left->Called(MockSide::START));
      ASSERT_TRUE(m_right->Called(MockSide::START));
      ASSERT_TRUE(m_right->State() == MockSide::WAITING_FOR_STREAM);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);

      // Allow it to finish this time, and verify that it made it to streaming.
      m_right->FinishCall(MockSide::START, true);
      ASSERT_TRUE(m_right->State() == MockSide::STREAMING);
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
   }

   void test_StopStartSingle()
   {
      InitToState(Device::STREAMING, false);

      m_d->StreamStop();
      ASSERT_TRUE(m_d->State() == Device::UNINITIALIZED);
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STOP);
      ASSERT_TRUE(m_left->Called(asha::MockSide::STOP));
      m_left->FinishCall(asha::MockSide::STOP, true);

      ASSERT_TRUE(m_d->State() == Device::STOPPED);

      m_d->StreamStart();
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STREAM);
      m_left->FinishCall(asha::MockSide::START, true);

      ASSERT_TRUE(m_d->State() == Device::STREAMING);
   }

   void test_StopStartBoth()
   {
      InitToState(Device::STREAMING, true);

      m_d->StreamStop();
      ASSERT_TRUE(m_d->State() == Device::UNINITIALIZED);
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STOP);
      ASSERT_TRUE(m_right->State() == Side::WAITING_FOR_STOP);
      ASSERT_TRUE(m_left->Called(asha::MockSide::STOP));
      ASSERT_TRUE(m_right->Called(asha::MockSide::STOP));
      m_left->FinishCall(asha::MockSide::STOP, true);
      ASSERT_TRUE(m_d->State() == Device::UNINITIALIZED);
      m_right->FinishCall(asha::MockSide::STOP, true);
      ASSERT_TRUE(m_d->State() == Device::STOPPED);

      m_d->StreamStart();
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->State() == Side::WAITING_FOR_STREAM);
      ASSERT_TRUE(m_right->State() == Side::WAITING_FOR_STREAM);
      ASSERT_TRUE(m_left->Called(asha::MockSide::START));
      ASSERT_TRUE(m_right->Called(asha::MockSide::START));
      m_left->FinishCall(asha::MockSide::START, true);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      m_right->FinishCall(asha::MockSide::START, true);

      ASSERT_TRUE(m_d->State() == Device::STREAMING);
   }

   // Restart() reuses the sink's own stop -> start lifecycle: ACP Stop on every
   // side, ACP Start (with the status acknowledgement) once all are stopped,
   // then Start() completes it and increases the stream generation.
   void test_RestartStreamingBoth()
   {
      InitToState(Device::STREAMING, true);
      uint64_t gen = m_d->StreamGeneration();
      ASSERT_TRUE(gen == 1) << "the first start completes generation 1, got " << gen;
      m_left->ClearCalls();
      m_right->ClearCalls();

      ASSERT_TRUE(m_d->Restart() == RestartResult::ACCEPTED);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->Called(asha::MockSide::STOP));
      ASSERT_TRUE(m_right->Called(asha::MockSide::STOP));
      ASSERT_TRUE(!m_left->Called(asha::MockSide::START));

      // Not ready, and not restarted twice, while the sequence is in flight.
      ASSERT_TRUE(m_d->Restart() == RestartResult::ALREADY);
      ASSERT_TRUE(m_d->StreamGeneration() == gen);

      m_left->FinishCall(asha::MockSide::STOP, true);
      ASSERT_TRUE(!m_left->Called(asha::MockSide::START)) << "start only after ALL sides stopped";
      m_right->FinishCall(asha::MockSide::STOP, true);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->Called(asha::MockSide::START));
      ASSERT_TRUE(m_right->Called(asha::MockSide::START));
      ASSERT_TRUE(m_d->StreamGeneration() == gen) << "not ready until the start is acknowledged";

      // Still idempotent while the start is awaiting its acknowledgement.
      ASSERT_TRUE(m_d->Restart() == RestartResult::ALREADY);

      m_left->FinishCall(asha::MockSide::START, true);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_d->StreamGeneration() == gen);
      m_right->FinishCall(asha::MockSide::START, true);
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
      ASSERT_TRUE(m_d->StreamGeneration() == gen + 1);
   }

   void test_RestartSingleSide()
   {
      InitToState(Device::STREAMING, false);
      m_left->ClearCalls();
      ASSERT_TRUE(m_d->Restart() == RestartResult::ACCEPTED);
      ASSERT_TRUE(m_left->Called(asha::MockSide::STOP));
      m_left->FinishCall(asha::MockSide::STOP, true);
      ASSERT_TRUE(m_left->Called(asha::MockSide::START));
      ASSERT_TRUE(false == m_left->Arg(asha::MockSide::START));
      m_left->FinishCall(asha::MockSide::START, true);
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
      ASSERT_TRUE(m_d->StreamGeneration() == 2);
   }

   // A stop write that fails (status false) still leaves the side STOPPED, so
   // the restart proceeds to the start instead of hanging.
   void test_RestartWithFailedStopWrite()
   {
      InitToState(Device::STREAMING, true);
      m_left->ClearCalls();
      m_right->ClearCalls();
      ASSERT_TRUE(m_d->Restart() == RestartResult::ACCEPTED);
      m_left->FinishCall(asha::MockSide::STOP, false);
      m_right->FinishCall(asha::MockSide::STOP, false);
      ASSERT_TRUE(m_left->Called(asha::MockSide::START));
      ASSERT_TRUE(m_right->Called(asha::MockSide::START));
   }

   // A failed start acknowledgement keeps retrying (existing behaviour); the
   // generation only advances when a start is really acknowledged.
   void test_RestartGenerationOnlyAdvancesOnAcknowledgedStart()
   {
      InitToState(Device::STREAMING, false);
      uint64_t gen = m_d->StreamGeneration();
      m_left->ClearCalls();
      ASSERT_TRUE(m_d->Restart() == RestartResult::ACCEPTED);
      m_left->FinishCall(asha::MockSide::STOP, true);
      m_left->FinishCall(asha::MockSide::START, false);   // device refused
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_d->StreamGeneration() == gen);
      ASSERT_TRUE(m_d->Restart() == RestartResult::ALREADY);
      m_left->FinishCall(asha::MockSide::START, true);     // retried start acknowledged
      ASSERT_TRUE(m_d->State() == Device::STREAMING);
      ASSERT_TRUE(m_d->StreamGeneration() == gen + 1);
   }

   void test_RestartWhileStoppedStarts()
   {
      InitToState(Device::STOPPED, true);
      m_left->ClearCalls();
      m_right->ClearCalls();
      ASSERT_TRUE(m_d->Restart() == RestartResult::ACCEPTED);
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
      ASSERT_TRUE(m_left->Called(asha::MockSide::START));
      ASSERT_TRUE(!m_left->Called(asha::MockSide::STOP));
   }

   void test_RestartWithoutSides()
   {
      ASSERT_TRUE(m_d->Restart() == RestartResult::NO_DEVICE);
   }

   // A restart requested while a deferred state change is queued is refused
   // rather than interleaved with it.
   void test_RestartWithQueuedStateChange()
   {
      InitToState(Device::STREAMING, true);
      m_d->StreamStop();                                   // begins a stop
      m_d->StreamStart();                                  // queued behind it
      ASSERT_TRUE(m_d->Restart() == RestartResult::ALREADY);
      m_left->FinishCall(asha::MockSide::STOP, true);
      m_right->FinishCall(asha::MockSide::STOP, true);     // -> STOPPED -> queued start runs
      ASSERT_TRUE(m_d->State() == Device::START_STREAMING);
   }

private:
   static constexpr uint64_t HISYNC = 1234;
   static const std::string LEFT;
   static const std::string RIGHT;
   std::shared_ptr<Device> m_d;
   std::shared_ptr<MockSide> m_left;
   std::shared_ptr<MockSide> m_right;
};

const std::string test_Device::LEFT = "left";
const std::string test_Device::RIGHT = "right";


int main()
{
   setenv("G_MESSAGES_DEBUG", "all", false);

   // These tests drive the device state machine directly from this thread.
   // In production the state machine runs on the main loop thread; acquiring
   // the default main context makes this thread the loop owner, so the
   // Device marshalling entry points (StreamStart/StreamStop) take their
   // inline main-thread path -- the exact code path a main-loop dispatch
   // would run. The marshalled foreign-thread path is covered by
   // test_Lifetime.cxx.
   GMainContext* ctx = g_main_context_default();
   if (!g_main_context_acquire(ctx))
      return 1;

   test_Device().test_Init();
   test_Device().test_RemoveAll(Device::UNINITIALIZED, false);
   test_Device().test_RemoveAll(Device::STOPPED, false);
   test_Device().test_RemoveAll(Device::STREAMING, false);
   test_Device().test_RemoveAll(Device::UNINITIALIZED, true);
   test_Device().test_RemoveAll(Device::STOPPED, true);
   test_Device().test_RemoveAll(Device::STREAMING, true);

   test_Device().test_RemoveOneInit();
   // 2026-10 audit: this case was defined but never registered in this
   // runner (it sat between RemoveOneInit and RemoveOneStreaming in the
   // source); restored to the intended coverage.
   test_Device().test_RemoveOneStopped();
   test_Device().test_RemoveOneStreaming();
   test_Device().test_AddOneInit();
   test_Device().test_AddOneStopped();
   test_Device().test_AddOneStreaming();

   test_Device().test_FailOneStreamStart();
   test_Device().test_FailTwoStreamStart();

   test_Device().test_StopStartSingle();
   test_Device().test_StopStartBoth();

   test_Device().test_RestartStreamingBoth();
   test_Device().test_RestartSingleSide();
   test_Device().test_RestartWithFailedStopWrite();
   test_Device().test_RestartGenerationOnlyAdvancesOnAcknowledgedStart();
   test_Device().test_RestartWhileStoppedStarts();
   test_Device().test_RestartWithoutSides();
   test_Device().test_RestartWithQueuedStateChange();

   std::cout << "All test passed\n";

   return 0;
}