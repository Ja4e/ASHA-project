// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the application side of the original-design GUI
//! Selection: `GTK.DESIGN` resolution, the model feed from the
//! Per-device lifecycle registry, and the open path.
//!
//! The window's three controls all write through the application's
//! existing owners (never a second backend): the stream volume and the
//! microphone volume go through the sink's control socket (`VOLUME` /
//! `MICROPHONE`, the sink's own characteristic write) and are only
//! treated as applied after a characteristic read-back; the Reconnect
//! Rssi scale updates the live advertisement-monitor threshold. Every
//! commit runs on its own worker thread — the GTK thread only enqueues.

use std::sync::{Arc, Mutex};

use asha_bluetooth::manager::BluetoothManager;
use asha_core::events::Event;
use asha_core::EventBus;

use crate::app::device_lifecycle::{DeviceLifecycleRegistry, Side, EXTERNAL_VOLUME_UUID};
use crate::app::forwarding::{ForwardingClient, ForwardingHoldSettings};
use crate::app::volume_sync::VolumeSync;
use crate::logging::Logger;
use asha_gui::original::OriginalDeviceModel;
use asha_gui::GtkDesign;

/// The runtime control path the original window's controls commit
/// through. One instance per GUI runtime; every commit is asynchronous
/// (a named worker) and reports its outcome through the event bus.
pub struct RuntimeControls {
    manager: Arc<Mutex<Option<Arc<BluetoothManager>>>>,
    lifecycle: Arc<Mutex<DeviceLifecycleRegistry>>,
    volume_sync: Arc<VolumeSync>,
    events: Arc<EventBus>,
    logger: Logger,
    socket_path: String,
    volume_uuid: String,
    read_timeout: f64,
}

impl RuntimeControls {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        manager: Arc<Mutex<Option<Arc<BluetoothManager>>>>,
        lifecycle: Arc<Mutex<DeviceLifecycleRegistry>>,
        volume_sync: Arc<VolumeSync>,
        events: Arc<EventBus>,
        logger: Logger,
        resolver: &asha_config::ConfigResolver,
    ) -> Arc<Self> {
        let forwarding = ForwardingHoldSettings::from_resolver(resolver);
        let readback = asha_gui::readback::ReadbackSettings::from_resolver(resolver);
        Arc::new(Self {
            manager,
            lifecycle,
            volume_sync,
            events,
            logger,
            socket_path: forwarding.resolved_path(),
            volume_uuid: readback.volume_uuid,
            read_timeout: readback.read_timeout,
        })
    }

    /// Commit one stream-volume value: sink write, then read-back; only
    /// a matching read-back is treated as applied (the `VolumeSync`
    /// bookkeeping then syncs the sink's start byte, the coordinator's
    /// re-assert and the persisted `ASHA.SINK_VOLUME`).
    pub fn commit_stream_volume(self: &Arc<Self>, mac: String, value: i8) {
        let this = Arc::clone(self);
        spawn("volume-commit", move || {
            this.events.publish(&Event::StreamVolumeCommit {
                mac: mac.clone(),
                value,
            });
            let applied = match ForwardingClient::new(&this.socket_path, 5.0)
                .set_volume(value)
            {
                Ok(v) => v,
                Err(e) => {
                    this.logger.warn(&format!(
                        "[VOLUME] runtime write for {mac} unavailable: {e}"
                    ));
                    this.result(&mac, value, None, "sink-unavailable");
                    return;
                }
            };
            let observed = this.read_volume(&mac);
            match observed {
                Some(byte) if byte == applied => {
                    this.lifecycle
                        .lock()
                        .unwrap()
                        .set_stream_volume(&mac, byte);
                    this.volume_sync.applied(byte as u8);
                    this.result(&mac, value, Some(byte), "confirmed");
                }
                Some(byte) => {
                    this.logger.warn(&format!(
                        "[VOLUME] read-back mismatch for {mac}: requested {value}, \
                         sink applied {applied}, aid reports {byte}"
                    ));
                    this.lifecycle
                        .lock()
                        .unwrap()
                        .set_stream_volume(&mac, byte);
                    this.result(&mac, value, Some(byte), "mismatch");
                }
                None => {
                    this.logger.warn(&format!(
                        "[VOLUME] read-back failed for {mac}: the write is unconfirmed"
                    ));
                    this.result(&mac, value, None, "read-failed");
                }
            }
        });
    }

    /// Commit one microphone-volume value through the sink's External
    /// Volume write, confirmed by a read-back of the same
    /// characteristic.
    pub fn commit_microphone(self: &Arc<Self>, mac: String, value: u8) {
        let this = Arc::clone(self);
        spawn("microphone-commit", move || {
            let applied = match ForwardingClient::new(&this.socket_path, 5.0)
                .set_microphone(value)
            {
                Ok(v) => v,
                Err(e) => {
                    this.logger.warn(&format!(
                        "[MICROPHONE] runtime write for {mac} unavailable: {e}"
                    ));
                    this.mic_result(&mac, value, None, "sink-unavailable");
                    return;
                }
            };
            let observed = this.read_microphone(&mac);
            match observed {
                Some(byte) if byte == applied => {
                    this.lifecycle.lock().unwrap().set_mic_volume(&mac, byte);
                    this.mic_result(&mac, value, Some(byte), "confirmed");
                }
                Some(byte) => {
                    this.logger.warn(&format!(
                        "[MICROPHONE] read-back mismatch for {mac}: requested {value}, \
                         sink applied {applied}, aid reports {byte}"
                    ));
                    this.lifecycle.lock().unwrap().set_mic_volume(&mac, byte);
                    this.mic_result(&mac, value, Some(byte), "mismatch");
                }
                None => {
                    this.logger.warn(&format!(
                        "[MICROPHONE] read-back failed for {mac}: the write is unconfirmed"
                    ));
                    this.mic_result(&mac, value, None, "read-failed");
                }
            }
        });
    }

    /// Commit the Reconnect Rssi threshold: the live advertisement
    /// monitor picks it up for the next decision; the fed model carries
    /// it back so a reopen shows the chosen value.
    pub fn commit_rssi(self: &Arc<Self>, value: i64) {
        let this = Arc::clone(self);
        spawn("reconnect-rssi-commit", move || {
            let value = value.clamp(-127, 0);
            this.lifecycle.lock().unwrap().set_reconnect_rssi(value);
            match this.manager.lock().unwrap().as_ref() {
                Some(manager) => manager.set_rssi_paired(value as i16),
                None => this.logger.warn(
                    "[GUI] Reconnect Rssi stored, but no Bluetooth manager is running",
                ),
            }
            this.refresh("reconnect-rssi");
        });
    }

    fn read_volume(&self, mac: &str) -> Option<i8> {
        let manager = self.manager.lock().unwrap().clone()?;
        let blob = manager
            .read_characteristic(mac, &self.volume_uuid, Some(self.read_timeout))
            .ok()?;
        blob.first().copied().map(|byte| byte as i8)
    }

    fn read_microphone(&self, mac: &str) -> Option<u8> {
        let manager = self.manager.lock().unwrap().clone()?;
        let blob = manager
            .read_characteristic(mac, EXTERNAL_VOLUME_UUID, Some(self.read_timeout))
            .ok()?;
        blob.first().copied()
    }

    fn result(&self, mac: &str, requested: i8, observed: Option<i8>, outcome: &str) {
        self.events.publish(&Event::StreamVolumeResult {
            mac: mac.to_owned(),
            requested,
            observed,
            outcome: outcome.to_owned(),
        });
        self.refresh(outcome);
    }

    fn mic_result(&self, mac: &str, requested: u8, observed: Option<u8>, outcome: &str) {
        self.events.publish(&Event::MicrophoneVolumeResult {
            mac: mac.to_owned(),
            requested,
            observed,
            outcome: outcome.to_owned(),
        });
        self.refresh(outcome);
    }

    fn refresh(&self, reason: &str) {
        self.events.publish(&Event::OriginalRefreshRequested {
            reason: reason.to_owned(),
        });
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work);
}

/// `GTK.DESIGN` (default `original`, the ported C++ design; `legacy`
/// Keeps the legacy Rust window).
pub fn resolve_design(resolver: &asha_config::ConfigResolver) -> GtkDesign {
    resolver
        .get("GTK.DESIGN", asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .and_then(GtkDesign::resolve)
        .unwrap_or(GtkDesign::Original)
}

/// Feed the original window model from the lifecycle registry: the
/// LEFT and RIGHT side widgets take the devices whose ASHA identity
/// Says so (the fixed-grid port of the C++ `Left`/`Right` lookups);
/// Devices without a resolved identity keep side-agnostic placement
/// (first seen = left slot).
pub fn feed_model(
    registry: &Mutex<DeviceLifecycleRegistry>,
) -> asha_gui::original::OriginalWindowModel {
    let reg = registry.lock().unwrap();
    let mut model = asha_gui::original::OriginalWindowModel::default();
    let mut left_taken = false;
    for snap in reg.snapshot() {
        let readings = reg.readings(&snap.identity).copied().unwrap_or_default();
        let device = OriginalDeviceModel {
            alias: snap.identity.clone(),
            mac: Some(snap.identity.clone()),
            battery: readings.battery,
            rssi: readings.rssi,
            stream_volume: readings.stream_volume,
            mic_volume: readings.mic_volume,
            streaming: snap.streaming,
            last_error: snap.last_error.clone(),
        };
        match snap.asha.as_ref().map(|id| id.side) {
            Some(Side::Left) => {
                model.left = device;
                left_taken = true;
            }
            Some(Side::Right) => model.right = device,
            None => {
                if !left_taken {
                    model.left = device;
                    left_taken = true;
                } else if model.right.alias.is_empty() {
                    model.right = device;
                }
            }
        }
        if let Some(asha) = snap.asha.as_ref() {
            if model.hisync.is_none() {
                model.hisync = Some(asha.hi_sync_id);
                model.sink_name = format!("asha_{:x}", asha.hi_sync_id);
            }
        }
    }
    // The Reconnect Rssi scale shows the configured threshold (the C++
    // `Config::RssiPaired()`), independent of any device.
    model.reconnect_rssi = Some(reg.reconnect_rssi());
    model
}
