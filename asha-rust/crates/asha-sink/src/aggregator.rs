// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA aggregator (`Asha.cxx/.hh`): maps hi_sync_id → device
//! Pipeline, tracks pending sides until their connection is ready,
//! Aggregates the stream view and generation counters, and feeds the
//! Device-added/updated/removed callbacks.
//!
//! The Bluetooth discovery half (BlueZ D-Bus monitor + GATT profile)
//! Belongs to the `asha-bluetooth` phase and calls
//! [`Aggregator::on_add_device`] / [`Aggregator::side_ready`] /
//! [`Aggregator::on_remove_device`]; the PipeWire node creation belongs
//! To the `pipewire` integration and feeds [`Aggregator::buffer_of`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use asha_protocol::{RestartResult, StreamView, StreamViewState};

use crate::buffer::{create_buffer, Buffer};
use crate::config::SinkConfig;
use crate::device::Device;
use crate::gate::ForwardingGate;
use crate::side::{AshaProps, SideTransport};

/// A side discovered but not yet connection-ready (`Asha::m_sides`).
struct PendingSide {
    path: String,
    name: String,
    props: AshaProps,
    transport: Box<dyn SideTransport>,
}

/// One device pipeline (`Asha::Pipeline`): device + its buffer. The
/// PipeWire stream node (`pw::Stream`) is created by the audio frontend
/// And feeds the buffer through the shared handle.
struct Pipeline {
    device: Arc<Device>,
    buffer: Arc<Mutex<Box<dyn Buffer>>>,
}

type DeviceCallback = Box<dyn FnMut(u64, &Device) + Send>;
type IdCallback = Box<dyn FnMut(u64) + Send>;
type NotifyCallback = Arc<dyn Fn() + Send + Sync>;

/// The aggregator (`class Asha`), implementing the protocol's
/// [`asha_protocol::gate::StreamControl`] view over every device.
pub struct Aggregator {
    gate: Arc<ForwardingGate>,
    /// Shared with the devices (the C++ `Config` statics): every Start
    /// Re-reads the configured volumes from here.
    config: Arc<Mutex<SinkConfig>>,
    devices: Mutex<HashMap<u64, Pipeline>>,
    pending: Mutex<Vec<PendingSide>>,
    /// Sum of the stream generations of erased devices, so the
    /// Aggregate generation never goes backwards
    /// (`m_removed_stream_generations`).
    removed_stream_generations: Mutex<u64>,
    device_added: Mutex<Option<DeviceCallback>>,
    device_updated: Mutex<Option<DeviceCallback>>,
    device_removed: Mutex<Option<IdCallback>>,
    /// The aggregated stream-changed publication (`OnStreamChanged`);
    /// Wired by `control.rs` to the ControlServer publisher.
    stream_changed: Mutex<Option<NotifyCallback>>,
}

impl Aggregator {
    pub fn new(gate: Arc<ForwardingGate>, config: SinkConfig) -> Arc<Self> {
        Arc::new(Self {
            gate,
            config: Arc::new(Mutex::new(config)),
            devices: Mutex::new(HashMap::new()),
            pending: Mutex::new(Vec::new()),
            removed_stream_generations: Mutex::new(0),
            device_added: Mutex::new(None),
            device_updated: Mutex::new(None),
            device_removed: Mutex::new(None),
            stream_changed: Mutex::new(None),
        })
    }

    pub fn gate(&self) -> &Arc<ForwardingGate> {
        &self.gate
    }

    pub fn set_device_added(&self, f: impl FnMut(u64, &Device) + Send + 'static) {
        *self.device_added.lock().unwrap() = Some(Box::new(f));
    }

    pub fn set_device_updated(&self, f: impl FnMut(u64, &Device) + Send + 'static) {
        *self.device_updated.lock().unwrap() = Some(Box::new(f));
    }

    pub fn set_device_removed(&self, f: impl FnMut(u64) + Send + 'static) {
        *self.device_removed.lock().unwrap() = Some(Box::new(f));
    }

    /// The aggregated stream-changed callback (device transitions and
    /// Device-set changes funnel through here).
    pub fn set_stream_changed(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.stream_changed.lock().unwrap() = Some(Arc::new(f));
    }

    /// `OnStreamChanged`: publish after a real aggregated change.
    fn notify_stream_changed(&self) {
        // Copy the slot out under the lock, invoke outside it; the
        // Registration stays (the C++ publishes on every transition).
        let cb = self.stream_changed.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    // ------------------------------------------------------------------
    // Discovery callbacks (the BlueZ monitor, main thread)
    // ------------------------------------------------------------------

    /// `OnAddDevice` + `Side::CreateIfValid`: a BlueZ device with the
    /// Full ASHA characteristic set appeared. The side is parked until
    /// Its L2CAP connection and property read complete
    /// (`side_ready`), exactly like the C++ m_sides list.
    pub fn on_add_device(
        &self,
        path: &str,
        name: &str,
        props: AshaProps,
        transport: Box<dyn SideTransport>,
    ) {
        self.pending.lock().unwrap().push(PendingSide {
            path: path.to_owned(),
            name: name.to_owned(),
            props,
            transport,
        });
    }

    /// `SideReady`: the parked side's connection is ready — attach it
    /// To its device, creating the pipeline (and registering the
    /// Device's state-changed callback) for a new hi_sync_id.
    pub fn side_ready(self: &Arc<Self>, path: &str) {
        let side = {
            let mut pending = self.pending.lock().unwrap();
            match pending.iter().position(|s| s.path == path) {
                Some(idx) => pending.remove(idx),
                None => return,
            }
        };
        let hisync = side.props.hi_sync_id;

        let mut devices = self.devices.lock().unwrap();
        let (device, added) = if let Some(p) = devices.get(&hisync) {
            (Arc::clone(&p.device), false)
        } else {
            // Device state transitions feed the stream events (the C++
            // Does this at pipeline creation, before AddSide). The
            // Device shares the sink config so every Start re-reads the
            // Configured left/right volumes (`Side::Start`).
            let device = Device::with_config(
                &side.name,
                Some(Arc::clone(&self.gate)),
                Arc::clone(&self.config),
            );
            let buffer = Arc::new(Mutex::new(create_buffer(
                self.config.lock().unwrap().buffer_algorithm,
                Arc::clone(&device),
                Arc::clone(&self.gate),
            )));
            let weak_agg = Arc::downgrade(self);
            device.set_state_changed_callback(Arc::new(move || {
                if let Some(agg) = weak_agg.upgrade() {
                    agg.notify_stream_changed();
                }
            }));
            devices.insert(
                hisync,
                Pipeline {
                    device: Arc::clone(&device),
                    buffer,
                },
            );
            (device, true)
        };
        drop(devices);

        device.add_side(path, side.transport);

        if added {
            if let Some(f) = self.device_added.lock().unwrap().as_mut() {
                f(hisync, &device);
            }
        } else if let Some(f) = self.device_updated.lock().unwrap().as_mut() {
            f(hisync, &device);
        }
    }

    /// An AudioStatus notification for a side — the sink app's
    /// Status-notify callback (`Side::OnStatusNotify` ->
    /// `m_next_status_fn` -> `Device::OnSideStartStatus` in the C++).
    /// Every device is offered the event: `Device::on_side_start_status`
    /// Routes by the side path and ignores stale or non-pending sides.
    pub fn on_side_start_status(self: &Arc<Self>, path: &str, ok: bool) {
        // Sample the ACP command epoch NOW, before anything can block on
        // A device lock: a status that arrives during a Stop write must
        // Not be taken for the acceptance of the Start issued after it.
        let arrival = crate::device::acp_epoch();
        // Collect under the lock, call WITHOUT it: the device can fire
        // The stream-changed callback (Device::start ->
        // Notify_changed), and the control server's callback
        // Re-enters the aggregator through view_stream — calling it
        // With `devices` held would self-deadlock the notifying thread
        // (non-reentrant mutex) and freeze every aggregator user.
        let devices: Vec<Arc<Device>> = {
            let devices = self.devices.lock().unwrap();
            devices.values().map(|p| Arc::clone(&p.device)).collect()
        };
        for device in devices {
            device.on_side_start_status_at(path, ok, arrival);
        }
    }

    /// `OnRemoveDevice`.
    pub fn on_remove_device(self: &Arc<Self>, path: &str) {
        enum After {
            Removed(u64),
            Updated(u64, Arc<Device>),
        }
        let after = {
            let mut devices = self.devices.lock().unwrap();
            let hisyncs: Vec<u64> = devices.keys().copied().collect();
            hisyncs.into_iter().find_map(|hisync| {
                let pipeline = devices.get(&hisync)?;
                if !pipeline.device.remove_side(path) {
                    return None;
                }
                Some(if pipeline.device.side_count() == 0 {
                    // Both sides disconnected: erase the device (this
                    // Also removes it from the set of pipewire sinks).
                    let gens = &mut *self.removed_stream_generations.lock().unwrap();
                    *gens += pipeline.device.stream_generation();
                    devices.remove(&hisync);
                    After::Removed(hisync)
                } else {
                    After::Updated(hisync, Arc::clone(&pipeline.device))
                })
            })
        };
        // Fire the callbacks with no lock held (they may snapshot the
        // Aggregated view).
        if let Some(after) = after {
            match after {
                After::Removed(h) => {
                    if let Some(f) = self.device_removed.lock().unwrap().as_mut() {
                        f(h);
                    }
                }
                After::Updated(h, d) => {
                    // The surviving side(s) were stopped for the restart
                    // Chain under the device-map lock; deliver the write
                    // Completions now that it is released.
                    d.flush_stop_completions();
                    if let Some(f) = self.device_updated.lock().unwrap().as_mut() {
                        f(h, &d);
                    }
                }
            }
            // The one consistent point after the device set settled.
            self.notify_stream_changed();
        }
        // Also drop a parked (not yet ready) side.
        self.pending.lock().unwrap().retain(|s| s.path != path);
    }

    // ------------------------------------------------------------------
    // Aggregated stream view (`ViewStream` / `RestartStream`)
    // ------------------------------------------------------------------

    pub fn view_stream(&self) -> StreamView {
        let devices = self.devices.lock().unwrap();
        let mut view = StreamView {
            state: StreamViewState::None,
            generation: *self.removed_stream_generations.lock().unwrap(),
            devices: devices.len(),
        };
        let mut streaming = 0usize;
        let mut stopped = 0usize;
        let mut transitioning = 0usize;
        for p in devices.values() {
            view.generation += p.device.stream_generation();
            match p.device.state() {
                crate::device::AudioState::Streaming => streaming += 1,
                crate::device::AudioState::Stopped => stopped += 1,
                // UNINITIALIZED, START_STREAMING
                _ => transitioning += 1,
            }
        }
        if devices.is_empty() {
            view.state = StreamViewState::None;
        } else if transitioning > 0 {
            view.state = StreamViewState::Starting;
        } else if streaming == devices.len() {
            view.state = StreamViewState::Streaming;
        } else if stopped == devices.len() {
            view.state = StreamViewState::Stopped;
        } else {
            view.state = StreamViewState::Mixed;
        }
        view
    }

    /// The manager-side volume sync (the sink's `VOLUME` stdin
    /// Command): every device records the value for BOTH ears (a
    /// Binaural pair shares one volume, like the phone's single
    /// Characteristic write). No GATT write happens here — the next
    /// ACP-Start byte and the post-Start volume re-assert carry the
    /// New value.
    pub fn note_volume_all(&self, v: i8) {
        let devices: Vec<Arc<Device>> = self
            .devices
            .lock()
            .unwrap()
            .values()
            .map(|p| Arc::clone(&p.device))
            .collect();
        for d in devices {
            d.note_volume(true, v);
            d.note_volume(false, v);
        }
    }

    /// The `VOLUME` control command: apply one value to BOTH ears of
    /// every live device NOW (the sink's own Volume-characteristic
    /// write). Unlike [`note_volume_all`](Self::note_volume_all) this
    /// writes the aid immediately; the manager's stdin `VOLUME` stays
    /// record-only because it follows the manager's own confirmed
    /// write. A positive value clamps to 0 in `Device::set_stream_volume`.
    pub fn set_volume_all(&self, v: i8) {
        let devices: Vec<Arc<Device>> = self
            .devices
            .lock()
            .unwrap()
            .values()
            .map(|p| Arc::clone(&p.device))
            .collect();
        for d in devices {
            d.set_stream_volume(true, v);
            d.set_stream_volume(false, v);
        }
    }

    /// The `MICROPHONE` control command: apply one 0..=255 value to
    /// BOTH ears of every live device NOW (the External Volume
    /// characteristic). Returns whether any side accepted the write;
    /// an aid without the characteristic is skipped.
    pub fn set_microphone_all(&self, v: u8) -> bool {
        let devices: Vec<Arc<Device>> = self
            .devices
            .lock()
            .unwrap()
            .values()
            .map(|p| Arc::clone(&p.device))
            .collect();
        let mut written = false;
        for d in devices {
            let left = d.set_microphone_volume(true, v);
            let right = d.set_microphone_volume(false, v);
            written |= left || right;
        }
        written
    }

    pub fn restart_stream(&self) -> RestartResult {
        // Snapshot the devices and drop the lock first: device.restart
        // Fires the state-changed chain, which snapshots the aggregated
        // View (view_stream) — re-entering this lock on the same thread
        // Would deadlock.
        let devices: Vec<Arc<Device>> = self
            .devices
            .lock()
            .unwrap()
            .values()
            .map(|p| Arc::clone(&p.device))
            .collect();
        if devices.is_empty() {
            return RestartResult::None;
        }
        let mut accepted = false;
        for d in &devices {
            if d.restart() == RestartResult::Accepted {
                accepted = true;
            }
        }
        if accepted {
            RestartResult::Accepted
        } else {
            RestartResult::Already
        }
    }

    /// The pause-hold policy for a new PipeWire stream: the
    /// Configured `silence_hold`/`silence_forever` plus whether the
    /// Buffer algorithm has its own delivery thread (the threaded
    /// Variants pace their dry-ring silence; the others need the hold
    /// Ticker to feed zero packets).
    pub fn silence_policy(&self) -> crate::config::SilencePolicy {
        self.config.lock().unwrap().silence_policy()
    }

    /// The buffer a PipeWire node feeds for `hisync`. The frontend
    /// Drives `next_buffer`/`send_buffer` on its data thread, like
    /// `pw::Stream::Process` did.
    pub fn buffer_of(&self, hisync: u64) -> Option<Arc<Mutex<Box<dyn Buffer>>>> {
        self.devices
            .lock()
            .unwrap()
            .get(&hisync)
            .map(|p| Arc::clone(&p.buffer))
    }

    /// The device for `hisync` (left/right side props, RSSI, volumes).
    pub fn device_of(&self, hisync: u64) -> Option<Arc<Device>> {
        self.devices
            .lock()
            .unwrap()
            .get(&hisync)
            .map(|p| Arc::clone(&p.device))
    }

    /// Aggregated buffer statistics over every live pipeline — the C++
    /// `Asha::Occupancy/OccupancyHigh/RingDropped/FailedWrites/
    /// Silence/GateDropped` (sums, except the high-water mark which
    /// Is the maximum).
    pub fn totals(&self) -> crate::stats::SinkTotals {
        use std::sync::atomic::Ordering::Relaxed;
        // Snapshot the buffer handles, then read each one's counters
        // Without holding the device map (the buffer mutex is shared
        // With the audio data path; keep that hold minimal).
        let buffers: Vec<Arc<Mutex<Box<dyn Buffer>>>> = self
            .devices
            .lock()
            .unwrap()
            .values()
            .map(|p| Arc::clone(&p.buffer))
            .collect();
        let mut totals = crate::stats::SinkTotals {
            has_device: !buffers.is_empty(),
            forwarding_held: self.gate.held(),
            ..Default::default()
        };
        for buffer in buffers {
            let buffer = buffer.lock().unwrap();
            let st = buffer.stats();
            totals.occupancy += st.occupancy.load(Relaxed);
            totals.occupancy_high = totals.occupancy_high.max(st.high_occupancy.load(Relaxed));
            totals.ring_dropped += st.buffer_full.load(Relaxed);
            totals.failed_writes += st.failed_writes.load(Relaxed);
            totals.silence += st.silence.load(Relaxed);
            totals.gate_dropped += st.gate_dropped.load(Relaxed);
        }
        totals
    }

    /// Number of live device pipelines.
    pub fn device_count(&self) -> usize {
        self.devices.lock().unwrap().len()
    }

    /// Names of the live pipelines, sorted by hi_sync_id (sink
    /// Registration order is deterministic).
    pub fn device_names(&self) -> Vec<(u64, String)> {
        let devices = self.devices.lock().unwrap();
        let mut names: Vec<(u64, String)> = devices
            .iter()
            .map(|(k, p)| (*k, p.device.name().to_owned()))
            .collect();
        names.sort();
        names
    }
}

impl asha_protocol::gate::StreamControl for Aggregator {
    fn view_stream(&self) -> StreamView {
        Aggregator::view_stream(self)
    }
    fn restart_stream(&self) -> RestartResult {
        Aggregator::restart_stream(self)
    }
    fn set_volume(&self, volume: i8) {
        self.set_volume_all(volume);
    }
    fn set_microphone(&self, volume: u8) {
        self.set_microphone_all(volume);
    }
}
