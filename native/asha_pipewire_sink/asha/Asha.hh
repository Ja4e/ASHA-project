#pragma once

#include "Bluetooth.hh"
#include "Device.hh"
#include "ForwardingGate.hh"
#include "StreamControl.hh"

#include <cstdint>
#include <map>
#include <string>
#include <vector>
#include <deque>
#include <functional>

namespace pw { class Stream; }


namespace asha
{

class Buffer;

class Asha final: public StreamControl
{
public:
   Asha();
   ~Asha();

   size_t Occupancy() const;
   size_t OccupancyHigh() const;
   size_t RingDropped() const;
   size_t FailedWrites() const;
   size_t Silence() const;
   size_t GateDropped() const;

   // The forwarding gate shared by every pipeline this instance creates.
   // The control server holds/releases audio forwarding through it.
   std::shared_ptr<ForwardingGate> Gate() const { return m_gate; }
   // Convenience accessor for the periodic statistics line.
   // NOTE (2026-10 audit, revalidated 2026-10-22): the never-called
   // ForwardingGeneration() accessor was removed (the Python control
   // client reads the generation through the control-socket protocol).
   bool ForwardingHeld() const { return m_gate->Held(); }

   int16_t LeftRssi() const;
   int16_t RightRssi() const;

   bool HasDevice() const { return !m_devices.empty(); }

   void SetDeviceAddedCallback(std::function<void(uint64_t, Device&)> fn) { m_device_added = fn; }
   void SetDeviceUpdatedCallback(std::function<void(uint64_t, Device&)> fn) { m_device_updated = fn; }
   void SetDeviceRemovedCallback(std::function<void(uint64_t)> fn) { m_device_removed = fn; }
   // NOTE (2026-10 audit, revalidated 2026-10-22): the never-called
   // GetDevice(uint64_t) lookup was removed; consumers observe devices
   // through the added/updated/removed callbacks and ViewStream().

   // StreamControl: aggregated stream state and an idempotent restart over
   // every device, for the control socket. Main thread only.
   StreamView ViewStream() override;
   RestartResult RestartStream() override;

protected:
   void OnAddDevice(const Bluetooth::BluezDevice& d);
   void OnRemoveDevice(const std::string& path);

   void SideReady(const std::string& path, const std::shared_ptr<Side>& side);

private:
   // Feed the StreamControl change callback from the state owners: every
   // device transition and every device-set change lands here, which
   // notifies the control server (a no-op until it registers its callback,
   // see StreamControl.hh). Main thread only.
   void OnStreamChanged() { NotifyStreamChanged(); }

   // Maintain a reference to m_sides as long as it is valid
   std::vector<std::pair<std::string, std::shared_ptr<Side>>> m_sides;
   std::shared_ptr<Bluetooth> m_b;

   // One forwarding gate for every pipeline (see ForwardingGate.hh).
   std::shared_ptr<ForwardingGate> m_gate = std::make_shared<ForwardingGate>();

   struct Pipeline
   {
      // In this order so that they will destruct in in the proper order
      std::shared_ptr<Device> device;        // ASHA audio output device.
      std::shared_ptr<Buffer> buffer;        // Buffer algorithm used to queue audio.
      std::shared_ptr<pw::Stream> stream;    // Pipewire stream to produce audio.
   };
   std::map<uint64_t, Pipeline> m_devices;
   // Stream generations of devices that have been removed, so the aggregate
   // generation stays monotonic when a device disappears.
   uint64_t m_removed_stream_generations = 0;

   std::function<void(uint64_t, Device&)> m_device_added;
   std::function<void(uint64_t, Device&)> m_device_updated;
   std::function<void(uint64_t)> m_device_removed;
};

}
