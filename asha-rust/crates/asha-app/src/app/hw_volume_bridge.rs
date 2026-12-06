// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The application-side host of the GNOME-to-ASHA hardware volume
//! bridge (AUDIO.OUTPUT_VOLUME_MODE = `hardware`, opt-in).
//!
//! # Position
//!
//! [`asha_audio::pw_bridge::VolumeBridge`] is the pure arbitration
//! state machine (mapping, echo suppression, per-device
//! requested/confirmed bookkeeping — unit-tested without a daemon).
//! THIS module is the host that makes it live:
//!
//! * the TRANSPORT is the native PipeWire backend's own typed surface
//!   (`watch_node_props` / `read_node_props` / `set_node_hardware_volume`)
//!   — one PipeWire connection, no protocol duplication;
//! * the GATT WRITES flow through the application's existing
//!   `write_volume` retry path and, on confirmation, the
//!   `VolumeSync::applied` choke point — no second GATT client, no
//!   second volume authority;
//! * the WATCHED NODE is the application's own combined sink surface
//!   (`comb.comb.name`, the node GNOME's slider drives when it is the
//!   default sink).
//!
//! # Threading
//!
//! Props events arrive through the run loop's event drain; each
//! spawns a short-lived worker for the GATT round (Bluetooth never
//! blocks the event loop, the PipeWire loop thread, or the sink's
//! real-time audio thread). Completions report back on the same
//! worker through [`HardwareVolumeBridge::complete`].

#[cfg(feature = "pipewire")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

#[cfg(feature = "pipewire")]
use asha_audio::pw::NativeBackend;
#[cfg(feature = "pipewire")]
use asha_audio::pw_bridge::{PropsObservation, VolumeBridge, VolumeBridgeDeps};

#[cfg(feature = "pipewire")]
use crate::logging::Logger;

/// The ambient surface the host needs from the application. All
/// methods must be callable from a worker thread.
pub trait BridgeHostDeps: Send + Sync {
    /// Dispatch ONE GATT volume write through the application's
    /// existing retrying writer; true = CONFIRMED.
    fn gatt_write(&self, mac: &str, byte: u8) -> bool;
    /// The current connection generation of a device (0 = unknown).
    fn connection_generation(&self, mac: &str) -> u64;
    /// Feed a confirmed byte into the application's volume choke
    /// point (`VolumeSync::applied` — sink sync + persistence).
    fn volume_applied(&self, byte: u8);
    /// Log through the VOLUME logger (0 = debug, 1 = info, 2 = warn).
    fn log(&self, level: u8, message: &str);
}

/// The observation-only deps the bridge sees: the host, adapted.
#[cfg(feature = "pipewire")]
struct HostObservation<H: BridgeHostDeps> {
    host: Arc<H>,
}

#[cfg(feature = "pipewire")]
impl<H: BridgeHostDeps> VolumeBridgeDeps for HostObservation<H> {
    fn connection_generation(&self, mac: &str) -> u64 {
        self.host.connection_generation(mac)
    }
    fn log(&self, level: u8, message: &str) {
        self.host.log(level, message)
    }
}

/// The live hardware-volume bridge host. One per application session,
/// created when the volume mode resolves to `hardware` AND the native
/// backend was selected.
#[cfg(feature = "pipewire")]
pub struct HardwareVolumeBridge<H: BridgeHostDeps> {
    transport: NativeBackend,
    bridge: VolumeBridge<HostObservation<H>>,
    host: Arc<H>,
    /// The watched sink surface (the combined sink's name).
    surface: String,
    /// The channel count the last read reported (publications use it).
    channels: AtomicU64,
    logger: Logger,
}

// 'static: the host is threaded into detached GATT workers, so the
// trait object must not borrow shorter-lived state.
#[cfg(feature = "pipewire")]
impl<H: BridgeHostDeps + 'static> HardwareVolumeBridge<H> {
    /// Build and START the bridge: subscribes the surface's Props and
    /// publishes the initial confirmed volume (with the unity guard).
    /// `devices` seeds per-MAC state with each device's last applied
    /// byte (the persisted `ASHA.SINK_VOLUME`).
    pub fn start(
        transport: NativeBackend,
        surface: &str,
        devices: &[(String, i8)],
        host: Arc<H>,
        logger: Logger,
    ) -> Result<Arc<Self>, asha_audio::pw::PwCallError> {
        let bridge = VolumeBridge::new(
            surface,
            HostObservation {
                host: Arc::clone(&host),
            },
            devices,
        );
        let this = Arc::new(HardwareVolumeBridge {
            transport,
            bridge,
            host,
            surface: surface.to_owned(),
            channels: AtomicU64::new(2),
            logger,
        });
        this.transport.watch_node_props(surface)?;
        // The initial publication: the seeded confirmed value, with
        // the unity guard.
        let byte = this
            .bridge
            .agreed_confirmed()
            .unwrap_or_else(|| devices.first().map(|(_, b)| *b).unwrap_or(0));
        this.publish_byte(byte)?;
        this.logger.info(&format!(
            "[VOL-BRIDGE] hardware volume bridge started on surface {surface:?}"
        ));
        Ok(this)
    }

    /// The watched surface name (the run loop filters Props broadcasts
    /// by it).
    pub fn surface(&self) -> &str {
        &self.surface
    }

    /// The bridge's instrumentation counters (the unity-gain proof
    /// surface for tests and telemetry).
    pub fn stats(&self) -> asha_audio::pw_bridge::BridgeStats {
        self.bridge.stats()
    }

    /// Whether the unity guard is currently intact.
    pub fn guard_intact(&self) -> bool {
        self.bridge.guard_intact()
    }

    /// One Props event for our surface arrived (the run loop's event
    /// drain calls this after a sink Change broadcast). Reads the
    /// CURRENT Props through the backend (a verified round trip),
    /// classifies, dispatches GATT writes on workers, and re-publishes
    /// the guard when a foreign software-volume write is detected.
    pub fn on_sink_event(self: &Arc<Self>) {
        let parsed = match self.transport.read_node_props(&self.surface) {
            Ok(Some(parsed)) => parsed,
            _ => return,
        };
        let channels = parsed.effective().len().max(1) as u64;
        self.channels.store(channels, Ordering::Relaxed);
        let observation = PropsObservation {
            channel: parsed.effective(),
            hardware: parsed.hardware,
            muted: parsed.muted,
        };
        let soft = parsed.soft.clone();
        let actions = self.bridge.on_props(&observation, soft.as_deref());
        if actions.republish_guard {
            if let Err(e) = self.republish_guard() {
                self.logger
                    .warn(&format!("[VOL-BRIDGE] guard re-publish failed: {e}"));
            }
        }
        for (mac, byte, request_id) in &actions.dispatch {
            self.dispatch_write(mac, *byte, *request_id);
        }
    }

    /// Dispatch one GATT write on a fresh worker thread (Bluetooth
    /// never blocks the run loop): the write flows through the
    /// application's retrying writer; the completion reports back
    /// through [`Self::complete`] on the SAME worker, carrying the
    /// operation identity (request ID + connection generation)
    /// observed at dispatch time. A spawn FAILURE is resolved
    /// immediately as a failed completion — the device's pending
    /// operation is never left dangling (a later completion for
    /// another byte would otherwise be misclassified as superseded).
    fn dispatch_write(self: &Arc<Self>, mac: &str, byte: i8, request_id: u64) {
        let this = Arc::clone(self);
        let mac = mac.to_owned();
        let generation = this.host.connection_generation(&mac);
        // A spawn FAILURE must still resolve the operation: keep
        // usable clones OUTSIDE the moved closure (the closure takes
        // its own clones).
        let this_for_error = Arc::clone(&this);
        let mac_for_error = mac.clone();
        let spawned = std::thread::Builder::new()
            .name("hw-volume-gatt".to_owned())
            .spawn(move || {
                let started = std::time::Instant::now();
                let confirmed = this.host.gatt_write(&mac, byte as u8);
                this.logger.info(&format!(
                    "[VOL-BRIDGE] GATT volume write to {mac} byte {byte}: {} \
                     ({} ms, generation {generation})",
                    if confirmed {
                        "confirmed"
                    } else {
                        "NOT confirmed"
                    },
                    started.elapsed().as_millis()
                ));
                this.complete(&mac, request_id, generation, confirmed, byte);
            });
        if let Err(e) = spawned {
            this_for_error.logger.warn(&format!(
                "[VOL-BRIDGE] worker spawn failed for {mac_for_error} (byte {byte}): {e} — \
                 resolving the operation as failed"
            ));
            this_for_error.complete(&mac_for_error, request_id, generation, false, byte);
        }
    }

    /// A GATT completion landed (from the dispatch worker): update the
    /// per-device state. The downstream shared-volume state
    /// (`VolumeSync::applied` — sink sync, next-spawn volume,
    /// persistence) is fed ONLY when the bridge ACCEPTED the
    /// completion AND the participating devices reached AGREEMENT
    /// (the accepted publication's byte). A stale, superseded or
    /// generation-mismatched completion has ZERO side effects: no
    /// publication, no VolumeSync, no persistence — a successful
    /// protocol write is not authorization to publish a value the
    /// group never agreed on.
    fn complete(
        self: &Arc<Self>,
        mac: &str,
        request_id: u64,
        generation: u64,
        confirmed: bool,
        byte: i8,
    ) {
        if let Some(agreed_byte) = self
            .bridge
            .on_completion(mac, request_id, generation, confirmed, byte)
        {
            if let Err(e) = self.publish_byte(agreed_byte) {
                self.logger
                    .warn(&format!("[VOL-BRIDGE] volume publication failed: {e}"));
            }
            // The agreement barrier: ONLY the byte every participating
            // device confirmed feeds the shared volume state. A
            // partial confirmation (one aid failed) publishes nothing
            // here — the display keeps the last agreed value and the
            // failed device re-applies its requested byte on
            // reconnect (stale-but-true, never a fabricated success).
            self.host.volume_applied(agreed_byte as u8);
        }
    }

    /// A device reconnected: re-apply its requested byte under the new
    /// generation (the post-connect re-assert discipline — the same
    /// intent the coordinator's own re-assert carries, routed through
    /// the same retrying writer). A device the bridge has not seen
    /// (it connected after the bridge started) is REGISTERED first
    /// with the application's last known volume: it becomes a
    /// participant without a bridge reconstruction.
    pub fn on_device_reconnected(self: &Arc<Self>, mac: &str, last_volume: Option<u8>) {
        if self.bridge.device_state(mac).is_none() {
            // A late joiner: seed its baseline from the shared volume
            // state (the persisted ASHA.SINK_VOLUME), never fabricated.
            let seed = last_volume.map(|v| v as i8).unwrap_or(-1);
            self.bridge.register_device(mac, seed);
        }
        if let Some((mac, byte, request_id)) = self.bridge.on_reconnect(mac) {
            self.dispatch_write(&mac, byte, request_id);
        }
    }

    /// A device left the identity set for good (disconnected /
    /// unpaired): remove it from the volume group. Its in-flight
    /// operation dies with it (the late completion finds no state —
    /// stale by construction, zero side effects) and the remaining
    /// devices' operations are untouched.
    pub fn on_device_gone(self: &Arc<Self>, mac: &str) {
        if self.bridge.remove_device(mac).is_some() {
            self.logger.info(&format!(
                "[VOL-BRIDGE] {mac} left the hardware volume group"
            ));
        }
    }

    /// The PipeWire server restarted (the run loop's
    /// `on_audio_server_restarted` calls this): the watched flag and
    /// every publication died with the connection — re-watch the
    /// surface and re-publish the confirmed volume with the guard.
    pub fn on_server_restarted(self: &Arc<Self>) {
        if let Err(e) = self.transport.watch_node_props(&self.surface) {
            self.logger
                .warn(&format!("[VOL-BRIDGE] re-watch after restart failed: {e}"));
            return;
        }
        let byte = self
            .bridge
            .agreed_confirmed()
            .or_else(|| {
                // Partial failure: keep the last device's confirmed
                // value — stale-but-true display during the gap.
                self.last_confirmed()
            })
            .unwrap_or(0);
        if let Err(e) = self.publish_byte(byte) {
            self.logger.warn(&format!(
                "[VOL-BRIDGE] re-publish after restart failed: {e}"
            ));
        }
    }

    fn last_confirmed(&self) -> Option<i8> {
        // The first seeded device's current confirmed value (any
        // deterministic pick is honest: disagreement means the display
        // cannot claim agreement).
        self.bridge.device_state_any().map(|d| d.confirmed)
    }

    /// Publish one byte: the Props pod (channelVolumes with the
    /// HARDWARE flag, plus softVolumes at unity) through the
    /// backend's typed surface, after recording the publication (the
    /// echo match) in the bridge.
    fn publish_byte(self: &Arc<Self>, byte: i8) -> Result<(), asha_audio::pw::PwCallError> {
        let channels = self.channels.load(Ordering::Relaxed).max(1) as usize;
        let publication = self.bridge.publish(byte, channels);
        self.transport
            .set_node_hardware_volume(&self.surface, &publication.channel_volumes, false)
    }

    /// Re-assert the unity guard (a foreign software-volume write was
    /// detected): publishes the current confirmed value again — the
    /// corrective pod overwrites BOTH channelVolumes and softVolumes,
    /// so one round trip restores the invariant.
    fn republish_guard(self: &Arc<Self>) -> Result<(), asha_audio::pw::PwCallError> {
        let channels = self.channels.load(Ordering::Relaxed).max(1) as usize;
        let publication = self.bridge.republish_guard(channels);
        self.transport
            .set_node_hardware_volume(&self.surface, &publication.channel_volumes, false)
    }
}

// ------------------------------------------------------- the app's host

/// The application's [`BridgeHostDeps`]: the existing surfaces ONLY —
/// the manager's GATT writer (through the retry engine's policy), the
/// volume choke point (`VolumeSync::applied`), the device lifecycle
/// registry's connection generations and the VOLUME logger.
///
/// Constructed by the App at wiring time; shared with the bridge and
/// every GATT worker thread.
pub struct AppHwVolumeHost {
    /// The manager slot (the same `Mutex<Option<Arc<BluetoothManager>>>`
    /// every other GATT path locks).
    pub manager: Arc<Mutex<Option<Arc<asha_bluetooth::manager::BluetoothManager>>>>,
    /// The volume choke point.
    pub volume: Arc<crate::app::volume_sync::VolumeSync>,
    /// The device lifecycle registry (identities + generations).
    pub lifecycle: Arc<Mutex<crate::app::device_lifecycle::DeviceLifecycleRegistry>>,
    /// The GATT retry policy (RETRY.VOLUME_* — the same settings the
    /// coordinator's write_volume uses).
    pub retry: asha_bluetooth::settings::OperationRetrySettings,
    /// GATT.VOLUME_ID (the coordinator policy's own registry read).
    pub volume_uuid: String,
    /// GATT.VOLUME_SEC_ID (the secondary side's characteristic).
    pub volume_sec_uuid: String,
}

impl BridgeHostDeps for AppHwVolumeHost {
    fn gatt_write(&self, mac: &str, byte: u8) -> bool {
        // The same retry contract as AppDeps::write_volume (the
        // coordinator's path): initial attempt + gated retries,
        // UNCERTAIN stops unless the policy says retry, stale on
        // shutdown. The bridge's own completion guards (generation +
        // pending match) sit on top of this.
        let policy = self.retry.to_policy();
        let stale = || crate::app::SIG_SHUTDOWN.load(Ordering::SeqCst);
        let uuid = self.uuid_for(mac);
        let perform = |_attempt: u32| {
            let result = self
                .manager
                .lock()
                .unwrap()
                .as_ref()
                .map(|m| m.write_characteristic(mac, &uuid, &[byte], false, None));
            match result {
                Some(asha_bluetooth::gatt::WriteResult::Confirmed) => (
                    asha_bluetooth::retry::AttemptOutcome::Confirmed,
                    String::new(),
                ),
                Some(asha_bluetooth::gatt::WriteResult::Uncertain(m)) => {
                    (asha_bluetooth::retry::AttemptOutcome::Uncertain, m)
                }
                Some(asha_bluetooth::gatt::WriteResult::Failed(m))
                | Some(asha_bluetooth::gatt::WriteResult::NotAvailable(m)) => {
                    (asha_bluetooth::retry::AttemptOutcome::Failed, m)
                }
                None => (
                    asha_bluetooth::retry::AttemptOutcome::Failed,
                    "no manager".to_string(),
                ),
            }
        };
        let cancel = asha_bluetooth::retry::Cancel::new();
        let result = asha_bluetooth::retry::execute_with_retries(
            perform,
            &policy,
            &stale,
            &cancel,
            "hw-volume",
        );
        result.final_outcome == asha_bluetooth::outcome::FINAL_CONFIRMED
    }

    fn connection_generation(&self, mac: &str) -> u64 {
        self.lifecycle.lock().unwrap().connection_generation(mac)
    }

    fn volume_applied(&self, byte: u8) {
        self.volume.applied(byte);
    }

    fn log(&self, level: u8, message: &str) {
        self.logger_line(level, message);
    }
}

impl AppHwVolumeHost {
    /// The primary/secondary characteristic UUID for a device (the
    /// secondary side's own volume characteristic when the device is
    /// the pair's secondary).
    fn uuid_for(&self, mac: &str) -> String {
        let secondary = self
            .lifecycle
            .lock()
            .unwrap()
            .identity(mac)
            .map(|id| matches!(id.side, crate::app::device_lifecycle::Side::Right))
            .unwrap_or(false);
        if secondary {
            self.volume_sec_uuid.clone()
        } else {
            self.volume_uuid.clone()
        }
    }

    /// One log line through the app's VOLUME logger channel (the
    /// level: 0=debug 1=info 2=warn 3=error, matching the bridge's
    /// `log` contract).
    fn logger_line(&self, level: u8, message: &str) {
        // The app's Logger is cheap to construct per channel tag; the
        // host logs under the volume channel.
        let logger = crate::logging::Logger::new("VOL-BRIDGE");
        match level {
            0 => logger.debug(message),
            1 => logger.info(message),
            2 => logger.warn(message),
            _ => logger.error(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "pipewire")]
    use asha_audio::pw_bridge::volume_mapping;

    /// The host's pure logic that does not need a transport: the
    /// mapping is shared (never re-defined) and the observation adapter
    /// delegates faithfully. The full event path is exercised by the
    /// real PipeWire integration test (tests/hw_volume_pipewire.rs).
    #[allow(dead_code)]
    struct FakeHost {
        generations: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    }

    impl BridgeHostDeps for FakeHost {
        fn gatt_write(&self, _mac: &str, _byte: u8) -> bool {
            true
        }
        fn connection_generation(&self, mac: &str) -> u64 {
            // The production contract (DeviceLifecycle::connection_
            // generation): a MAC the registry has no generation for
            // reports 0 — "no connection-generation information".
            // 0 is never a generation a real connection stamps
            // (`bump` hands out nonzero counters), so a write
            // dispatched under it can never be mistaken for a live
            // connection's operation: `on_completion` matches
            // `op.generation == now_gen` and a 0-vs-0 match only
            // happens when BOTH dispatch and completion saw "no
            // information" — the stale-completion accounting then
            // classifies it exactly as the production host would.
            // The regression this fixture restores: the fallback had
            // drifted to `unwrap_or(1)`, fabricating a LIVE
            // generation (1) for an unknown device and diverging
            // from the contract the adapter test pins.
            self.generations
                .lock()
                .unwrap()
                .get(mac)
                .copied()
                .unwrap_or(0)
        }
        fn volume_applied(&self, _byte: u8) {}
        fn log(&self, _level: u8, _message: &str) {}
    }

    #[cfg(feature = "pipewire")]
    #[test]
    fn mapping_is_shared_not_duplicated() {
        // The host must never re-define the scale: the ONE mapping
        // module is the authority (0.5 linear == byte -64 == the GUI
        // slider's own midpoint).
        assert_eq!(volume_mapping::linear_to_byte(0.5), -64);
        assert_eq!(volume_mapping::byte_to_linear(-64), 0.5);
        assert_eq!(volume_mapping::linear_to_byte(1.0), 0);
        assert_eq!(volume_mapping::linear_to_byte(0.0), -128);
    }

    #[cfg(feature = "pipewire")]
    #[test]
    fn observation_adapter_delegates() {
        let host = Arc::new(FakeHost {
            generations: std::sync::Mutex::new([("AA".to_owned(), 7u64)].into_iter().collect()),
        });
        let obs = HostObservation { host };
        assert_eq!(obs.connection_generation("AA"), 7);
        assert_eq!(obs.connection_generation("ZZ"), 0);
    }
}
