#pragma once

#include <cstddef>
#include <cstdint>
#include <functional>
#include <mutex>
#include <utility>

namespace asha
{

// Aggregated view of the ASHA stream lifecycle, used by the control socket.
//
// "Ready" means exactly what the sink's own start sequence establishes: every
// side of every device has sent ACP Start and received an AudioStatus
// notification with STATUS_OK, the encoder and sequence counter have been
// re-initialised (Device::Start()), and the device is in STREAMING. It is the
// protocol's own acknowledgement; it does not prove that audio is audible.
struct StreamView
{
   enum State
   {
      NONE,       // no device is connected
      STOPPED,    // every device is stopped
      STARTING,   // at least one device is starting, stopping or restarting
      STREAMING,  // every device is streaming and ready to receive audio
      MIXED       // devices are in different settled states
   };
   State state = NONE;
   // Monotonic counter, increased every time a device completes a (re)start.
   // Comparing it with a value read earlier proves that a NEW stream session
   // became ready after that point, independent of the state value.
   uint64_t generation = 0;
   size_t devices = 0;

   static const char* StateStr(State s)
   {
      switch (s)
      {
      case NONE: return "NONE";
      case STOPPED: return "STOPPED";
      case STARTING: return "STARTING";
      case STREAMING: return "STREAMING";
      case MIXED: return "MIXED";
      }
      return "UNKNOWN";
   }
};

enum class RestartResult
{
   ACCEPTED,   // a stop/start sequence was initiated
   ALREADY,    // a start/stop/restart is already in progress; nothing was done
   NO_DEVICE   // no device is connected
};

// What the control server needs from the ASHA lifecycle owner.
//
// Event publication: the lifecycle owner calls NotifyStreamChanged() at the
// authoritative points where the stream state actually changes -- never
// from a timer and never by re-inspecting state.
//
// Threading of the notification path: in production every transition that
// reaches NotifyStreamChanged() happens on the glib main loop thread. The
// one former exception is gone: pw::Stream's state_changed (PAUSED /
// STREAMING) runs on the PipeWire thread, but Device::StreamStart() /
// StreamStop() marshal those requests onto the main loop before any state
// changes (see Device.hh, "Threading"), so Device::NotifyChanged() -- and
// therefore this notification -- fires on the loop thread only. The slot
// below is nevertheless safe for foreign threads (the unit tests exercise
// exactly that, and ControlServer::SchedulePublish() marshals the
// publication onto the loop regardless), so a future state owner that
// notifies off the loop is race-free by construction, not by convention.
//
// Callback-slot contract (deadlock safety + target-lifetime safety):
//   - The slot has its own mutex, and the callback is COPIED OUT under that
//     mutex and invoked OUTSIDE it. A callback may therefore re-enter
//     SetStreamChangedCallback() (self-clear or self-replacement) and even
//     NotifyStreamChanged() (bounded re-entrancy) without deadlocking, and
//     a concurrent SetStreamChangedCallback() can never destroy a
//     std::function that is currently executing: an in-flight invocation
//     always runs to completion with the function captured at entry.
//     Self-clear: the running callback completes; the slot stays empty for
//     later notifications. Self-replacement: the replacement takes effect
//     for LATER notifications only.
//   - Target-lifetime guarantee: the slot stores only the function object.
//     The OWNER of the target (the observer whose member state the lambda
//     touches) must clear or replace the slot before its target state is
//     destroyed, and must do so serialized against notifications --
//     ControlServer does this in CleanupLocked(), which runs on the loop
//     thread (or on a thread that has proven no dispatch is in flight), so
//     no notification can be running while the observer dies. Copying the
//     function out under the mutex keeps the std::function object itself
//     alive for the duration of one invocation; it does NOT extend the
//     lifetime of the observer the target may reference.
// The callback registration lives here so both the production
// implementation (Asha) and the unit-test fakes inherit it unchanged.
class StreamControl
{
public:
   virtual ~StreamControl() = default;
   virtual StreamView ViewStream() = 0;
   // Idempotent: a restart that is already in flight is reported as ALREADY
   // and never produces a second ACP Start.
   virtual RestartResult RestartStream() = 0;

   // Register the callback invoked after the stream lifecycle state changed.
   // Thread-safe with respect to NotifyStreamChanged() and itself (see the
   // class comment for the slot contract). Pass nullptr to clear.
   void SetStreamChangedCallback(std::function<void()> cb)
   {
      std::lock_guard<std::mutex> lock(m_cb_mutex);
      m_changed_cb = std::move(cb);
   }

protected:
   // Called by the lifecycle owner after a real state change. Cheap no-op
   // when nobody observes the stream. Never blocks; the callback runs
   // outside the slot mutex (see the class comment). The std::function is
   // copied out under the mutex, so a concurrent clear/replacement can
   // never destroy an object this invocation is executing.
   void NotifyStreamChanged()
   {
      // Copy first: invoking the member directly while the callback clears
      // or replaces the slot would destroy the function object mid-call.
      std::function<void()> cb;
      {
         std::lock_guard<std::mutex> lock(m_cb_mutex);
         cb = m_changed_cb;
      }
      if (cb)
         cb();
   }

   // Guarded by m_cb_mutex. The mutex is a leaf: it is never taken while
   // another lock is held and is always released before the callback runs.
   std::function<void()> m_changed_cb;
   mutable std::mutex m_cb_mutex;
};

}
