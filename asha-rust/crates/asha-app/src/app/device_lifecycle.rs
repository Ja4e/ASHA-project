// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! /the manager-side per-device lifecycle registry and
//! The left/right identity resolution.
//!
//! The registry OBSERVES the existing coordinators (the connection
//! Coordinator's decisions, the manager's events, the combiner's
//! Reports) — it is the record the GUI and the logs read, never a
//! Competing lifecycle coordinator.
//!
//! The side (left/right ear) and `hi_sync_id` are read from the ASHA
//! `ReadOnlyProperties` GATT characteristic on `DeviceReady` — the
//! Same 17-byte blob `asha-sink`'s `side.rs` parses; the manager-side
//! Parser here mirrors it byte for byte (the manager does NOT depend
//! On the sink crate).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asha_audio::lifecycle::{
    AckStatus, DeviceLifecycleEntry, DeviceLifecycleTable, LifecyclePhase, RequestedState,
};
use asha_bluetooth::manager::{BluetoothManager, ManagerEvent};

/// The ASHA ReadOnlyProperties characteristic UUID (the mandatory
/// Five-characteristic set's properties blob; `asha-sink`'s
/// `side.rs::uuids::ASHA_READ_ONLY_PROPERTIES`).
pub const ASHA_READ_ONLY_PROPERTIES_UUID: &str = "6333651e-c481-4a3e-9169-7c902aad37bb";

/// The pseudo-identity prefix of the combiner's routing-target records
/// (`routing-target-1` / `routing-target-2`, from
/// [`DeviceLifecycleRegistry::on_routing_report`]). These entries track
/// the ROUTING sides' outcomes for the logs and the diagnostics — they
/// are NOT audio-streamer devices: the ASHA streamer's device surface
/// (the GUI's left/right rows) filters them out.
pub const ROUTING_TARGET_PREFIX: &str = "routing-target-";

/// The capability bits (the ASHA spec's ReadOnlyProperties byte 1;
/// Mirrors `asha-sink`'s `side.rs`).
pub const CAPABILITY_RIGHT_SIDE: u8 = 0x01;
pub const CAPABILITY_BINAURAL: u8 = 0x02;

/// One hearing aid's ASHA identity (the ReadOnlyProperties payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AshaIdentity {
    pub mac: String,
    /// Which ear this device is (the capability bit).
    pub side: Side,
    /// Both aids of one binaural pair share this id.
    pub hi_sync_id: u64,
    pub binaural: bool,
    /// The device's codecs byte (0x2 = G.722 16 kHz).
    pub codecs: u8,
}

/// Which ear a device is.
///
/// `Serialize`/`Deserialize` (string form, "Left"/"Right") exist for
/// the known-aids store ([`crate::app::known_aids`]); the wire form is
/// the enum's name, not a number, so a hand-edited file stays legible.
/// `Hash`/`Eq` make `(hi_sync_id, Side)` usable as a HashMap key — the
/// known-aids resolver's claim table keys by exactly that composite.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn name(&self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }
}

/// Parse the 17-byte ReadOnlyProperties blob (mirrors
/// `asha-sink/src/side.rs::AshaProps::parse` and BlueCaster's
/// `core/src/asha.rs::parse_properties`):
/// `version(1) capabilities(1) hi_sync_id(8 LE) feature_map(1)
/// render_delay(2 LE) reserved(2 LE) codecs(2 LE)`.
pub fn parse_asha_props(mac: &str, blob: &[u8]) -> Option<AshaIdentity> {
    if blob.len() < 17 {
        return None;
    }
    let capabilities = blob[1];
    let Ok(hi_sync_id_bytes) = blob[2..10].try_into() else {
        return None;
    };
    let hi_sync_id = u64::from_le_bytes(hi_sync_id_bytes);
    // The codecs field is a LITTLE-ENDIAN u16 at bytes 15..17 (the
    // G.722 bit is 0x0002). The pre-fix shape read only byte 16 —
    // the HIGH byte, which is zero for every G.722 aid, so the
    // recorded codecs value was 0 instead of 0x2. The diagnostic
    // field only; the identity key (hi_sync_id + side) was never
    // affected.
    let codecs = u16::from_le_bytes([blob[15], blob[16]]);
    Some(AshaIdentity {
        mac: mac.to_owned(),
        side: if capabilities & CAPABILITY_RIGHT_SIDE != 0 {
            Side::Right
        } else {
            Side::Left
        },
        hi_sync_id,
        binaural: capabilities & CAPABILITY_BINAURAL != 0,
        codecs: codecs as u8,
    })
}

/// Read one device's ASHA identity through the manager's GATT client
/// (the `DeviceReady` moment: connected + services resolved).
pub fn read_asha_identity(manager: &BluetoothManager, mac: &str) -> Option<AshaIdentity> {
    // A read failure (disconnected, characteristic absent, timeout)
    // Simply leaves the identity unresolved — side-aware features
    // Degrade to side-agnostic until the next DeviceReady.
    let blob = manager
        .read_characteristic(mac, ASHA_READ_ONLY_PROPERTIES_UUID, Some(4.0))
        .ok()?;
    parse_asha_props(mac, &blob)
}

/// The manager-side per-device lifecycle registry: one entry per
/// Hearing aid MAC (identity + the nine fields) plus the resolved
/// ASHA identity (side/hi_sync) when the ReadOnlyProperties read
/// Succeeded.
pub struct DeviceLifecycleRegistry {
    table: DeviceLifecycleTable,
    /// Per-MAC live telemetry (alias/RSSI/battery/confirmed volumes).
    telemetry: HashMap<String, DeviceTelemetry>,
    /// Whether any device was ever seen (the GUI's "searching" vs
    /// "removed" distinction; set once, never reset).
    ever_had_devices: bool,
    identities: HashMap<String, AshaIdentity>,
    generations: HashMap<String, u64>,
    reconnect_counts: HashMap<String, u32>,
    next_generation: AtomicU64,
    last_summary: String,
    /// The hardware-volume bridge's shared slot (weak participation:
    /// the registry only NOTIFIES it on device removal; it never
    /// reads bridge state, so no lock cycles are possible). None in
    /// tests and before the App wires the bridge.
    #[cfg(feature = "pipewire")]
    pub hw_volume: Option<
        Arc<
            crate::app::hw_volume_bridge::HardwareVolumeBridge<
                crate::app::hw_volume_bridge::AppHwVolumeHost,
            >,
        >,
    >,
}

impl Default for DeviceLifecycleRegistry {
    fn default() -> Self {
        DeviceLifecycleRegistry {
            table: DeviceLifecycleTable::new(),
            telemetry: HashMap::new(),
            ever_had_devices: false,
            identities: HashMap::new(),
            generations: HashMap::new(),
            reconnect_counts: HashMap::new(),
            next_generation: AtomicU64::new(1),
            last_summary: String::new(),
            #[cfg(feature = "pipewire")]
            hw_volume: None,
        }
    }
}

impl DeviceLifecycleRegistry {
    /// Observe one manager event: the per-device record transitions
    /// Exactly with the connection lifecycle (event-driven; the
    /// Generations come from the connection sequence, so a late
    /// Callback for a previous incarnation is rejected by the entry's
    /// Own guard).
    pub fn on_manager_event(&mut self, event: &ManagerEvent) {
        match event {
            ManagerEvent::DeviceAdded {
                mac,
                alias,
                rssi,
                battery,
                ..
            } => {
                // Seed the device's generation (the entry itself is
                // Created at DeviceReady, the first real transition).
                self.generation(mac);
                // The telemetry the GUI displays: the alias the C++
                // `Side::Alias` showed, the live RSSI (0 = unobserved)
                // and the Battery1 percentage. The event re-fires on
                // every BlueZ property change, so these refresh.
                self.ever_had_devices = true;
                let telemetry = self.telemetry.entry(mac.to_owned()).or_default();
                if !alias.is_empty() {
                    telemetry.alias = alias.clone();
                }
                telemetry.rssi = (*rssi != 0).then_some(*rssi);
                telemetry.battery = *battery;
            }
            ManagerEvent::DeviceReady { mac, .. } => {
                self.ever_had_devices = true;
                let generation = self.generation(mac);
                self.entry(mac, |entry| {
                    entry.request_start(generation);
                    entry.acknowledge_start(generation);
                });
            }
            ManagerEvent::DeviceDisconnected { mac } => {
                let generation = self.generation(mac);
                self.entry(mac, |entry| {
                    entry.request_stop(generation);
                    entry.mark_stopped(generation);
                    entry.mark_lost(generation, "disconnected");
                });
            }
            ManagerEvent::Reconnected { mac } => {
                // A re-connect is a NEW incarnation: bump the
                // Generation (older callbacks become stale) and begin
                // The recovery attempt — its own counter per device.
                let attempt = *self
                    .reconnect_counts
                    .entry(mac.to_owned())
                    .and_modify(|count| *count += 1)
                    .or_insert(1);
                let generation = self.bump(mac);
                self.entry(mac, move |entry| {
                    entry.begin_recovery(attempt);
                    entry.request_start(generation);
                    entry.acknowledge_start(generation);
                });
            }
            ManagerEvent::DeviceRemoved { mac } => {
                self.table.remove(mac);
                self.identities.remove(mac);
                self.telemetry.remove(mac);
                self.generations.remove(mac);
                // The hardware-volume bridge's participant set follows
                // the identity set: a removed device leaves the volume
                // group (its in-flight operation dies; a late
                // completion is stale by construction).
                #[cfg(feature = "pipewire")]
                if let Some(bridge) = self.hw_volume.as_ref() {
                    bridge.on_device_gone(mac);
                }
            }
            _ => {}
        }
    }

    /// Record the ASHA identity read at `DeviceReady` (side, hi_sync).
    pub fn set_identity(&mut self, identity: AshaIdentity) {
        self.identities.insert(identity.mac.clone(), identity);
    }

    /// Whether any device was ever seen (the GUI's "searching" vs
    /// "removed" distinction).
    pub fn ever_had_devices(&self) -> bool {
        self.ever_had_devices
    }

    /// The recorded identity for a device, if any.
    pub fn identity(&self, mac: &str) -> Option<&AshaIdentity> {
        self.identities.get(mac)
    }

    /// Record the stream volume (-128..0) the application last
    /// CONFIRMED for `mac` (a GATT write that came back Ok, or the
    /// startup value the sink applies at stream start). The GUI's
    /// slider re-reads it on its next model refresh: the display
    /// follows the confirmed value, not a merely requested one.
    pub fn set_stream_volume(&mut self, mac: &str, volume: i8) {
        self.telemetry
            .entry(mac.to_owned())
            .or_default()
            .stream_volume = Some(volume);
    }

    /// Record the microphone volume (0..255) the application last
    /// CONFIRMED for `mac` (same discipline as the stream volume).
    pub fn set_mic_volume(&mut self, mac: &str, volume: u8) {
        self.telemetry.entry(mac.to_owned()).or_default().mic_volume = Some(volume);
    }

    /// Record whether `mac`'s GATT surface exposes the external-volume
    /// characteristic (the microphone-volume control): decided at
    /// DeviceReady from the device's ACTUAL characteristics — the
    /// GUI's microphone row renders only when true.
    pub fn set_mic_supported(&mut self, mac: &str, supported: bool) {
        self.telemetry
            .entry(mac.to_owned())
            .or_default()
            .mic_supported = supported;
    }

    /// Record a streaming-time RSSI observation for `mac` (the sink's
    /// per-second stats line carries what the DEVICES reported — an
    /// EVENT, not a poll). `rssi == 0` is the sink's "no side
    /// reported" marker and is stored as None (never a real dB).
    pub fn observe_stream_rssi(&mut self, mac: &str, rssi: i16) {
        let telemetry = self.telemetry.entry(mac.to_owned()).or_default();
        telemetry.rssi = (rssi != 0).then_some(rssi);
    }

    /// The resolved ASHA identities' per-ear MACs (the streaming-RSSI
    /// router: the sink's stats tail is per-EAR, the telemetry table
    /// is per-MAC).
    pub fn macs_by_side(&self) -> Vec<(Side, String)> {
        self.identities
            .iter()
            .map(|(mac, id)| (id.side, mac.clone()))
            .collect()
    }

    /// Per-side lookup: the first device of the pair `hi_sync_id` on
    /// `side`.
    pub fn device_on_side(&self, hi_sync_id: u64, side: Side) -> Option<&AshaIdentity> {
        self.identities
            .values()
            .find(|id| id.hi_sync_id == hi_sync_id && id.side == side)
    }

    /// Record the combiner's per-side dual report. The routing targets
    /// are tracked as pseudo-devices (`routing-target-N`, see
    /// [`ROUTING_TARGET_PREFIX`]) for the lifecycle logs and
    /// diagnostics — the GUI's ASHA device surface filters them out.
    pub fn on_routing_report(&mut self, report: &asha_audio::combiner::DualStartReport) {
        for side in [&report.side1, &report.side2] {
            let identity = format!("{ROUTING_TARGET_PREFIX}{}", side.side);
            let generation = self.generation(&identity);
            self.entry(&identity, |entry| match side.outcome {
                asha_audio::combiner::SideOutcome::Ready => {
                    let _ = entry.request_start(generation);
                    let _ = entry.acknowledge_start(generation);
                    let _ = entry.mark_streaming(generation);
                }
                asha_audio::combiner::SideOutcome::ReadyTargetPending => {
                    let _ = entry.request_start(generation);
                    let _ = entry.acknowledge_start(generation);
                }
                asha_audio::combiner::SideOutcome::TargetMissing => {
                    let _ = entry.request_start(generation);
                    entry.ack = AckStatus::Failed("target missing".into());
                }
                asha_audio::combiner::SideOutcome::ModuleFailed => {
                    let _ = entry.report_error(
                        generation,
                        side.error.as_deref().unwrap_or("module creation failed"),
                    );
                    let _ = entry.mark_lost(generation, "module creation failed");
                }
                asha_audio::combiner::SideOutcome::Aborted => {
                    let _ = entry.request_stop(generation);
                }
            });
        }
    }

    /// The current summary line (unchanged since the last call → the
    /// Caller skips logging).
    pub fn summary_if_changed(&mut self) -> Option<String> {
        let summary = self.table.summary();
        if summary == self.last_summary {
            return None;
        }
        self.last_summary = summary.clone();
        Some(summary)
    }

    /// A snapshot of every tracked device (the GUI reads this).
    pub fn snapshot(&self) -> Vec<DeviceSnapshot> {
        self.table
            .snapshot()
            .into_iter()
            .map(|entry| {
                let telemetry = self.telemetry.get(&entry.identity);
                DeviceSnapshot {
                    identity: entry.identity.clone(),
                    alias: telemetry
                        .filter(|t| !t.alias.is_empty())
                        .map(|t| t.alias.clone())
                        .unwrap_or_else(|| entry.identity.clone()),
                    rssi: telemetry.and_then(|t| t.rssi),
                    battery: telemetry.and_then(|t| t.battery),
                    stream_volume: telemetry.and_then(|t| t.stream_volume),
                    mic_volume: telemetry.and_then(|t| t.mic_volume),
                    mic_supported: telemetry.is_some_and(|t| t.mic_supported),
                    phase: entry.phase,
                    requested: entry.requested,
                    ack: entry.ack.clone(),
                    streaming: entry.streaming,
                    generation: entry.generation,
                    last_error: entry.last_error.clone(),
                    asha: self.identities.get(&entry.identity).cloned(),
                }
            })
            .collect()
    }

    fn entry(&mut self, mac: &str, mutate: impl FnOnce(&mut DeviceLifecycleEntry)) {
        let generation = self.generation(mac);
        mutate(self.table.entry(mac, generation));
    }

    fn generation(&mut self, mac: &str) -> u64 {
        let next = &self.next_generation;
        *self
            .generations
            .entry(mac.to_owned())
            .or_insert_with(|| next.fetch_add(1, Ordering::SeqCst))
    }

    /// The device's CURRENT connection generation, read-only (0 =
    /// never seen). The hardware-volume bridge's staleness check: a
    /// GATT completion carrying an older generation belongs to a dead
    /// connection and must not touch confirmed state.
    pub fn connection_generation(&self, mac: &str) -> u64 {
        self.generations.get(mac).copied().unwrap_or(0)
    }

    /// The identity of any device this registry holds a GATT-verified
    /// identity for (the `asha_<hisync>` sink node suffix source).
    /// Read-only, for the hardware-volume bridge's node resolution.
    pub fn any_identity(&self) -> Option<&AshaIdentity> {
        self.identities.values().next()
    }

    /// Every MAC with a GATT-verified identity (the hardware-volume
    /// bridge's device set: exactly the devices whose sink node
    /// exists and whose volume characteristic is addressable).
    pub fn identity_macs(&self) -> Vec<String> {
        self.identities.keys().cloned().collect()
    }

    fn bump(&mut self, mac: &str) -> u64 {
        let bumped = self.next_generation.fetch_add(1, Ordering::SeqCst);
        self.generations.insert(mac.to_owned(), bumped);
        bumped
    }
}

/// The BlueZ-reported live telemetry for one device: the alias the
/// GUI displays (the C++ `Side::Alias`), the last observed RSSI
/// (0 = never seen; BlueZ reports it as a signed int16), the Battery1
/// percentage when the device exposes the interface, and the
/// per-side volume state the application itself applied (the
/// stream-volume byte and the microphone byte) — the slider-init
/// source. None values are UNAVAILABLE, never defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceTelemetry {
    /// The BlueZ `Alias` (the device's display name).
    pub alias: String,
    /// Last observed RSSI in dB (0 = not observed).
    pub rssi: Option<i16>,
    /// The `org.bluez.Battery1` percentage, when exposed.
    pub battery: Option<u8>,
    /// The ASHA stream volume (-128..0) the application last
    /// confirmed for this device.
    pub stream_volume: Option<i8>,
    /// The external microphone volume (0..255) the application last
    /// confirmed for this device.
    pub mic_volume: Option<u8>,
    /// Whether the device's GATT surface exposes the external-volume
    /// characteristic (the microphone-volume control) — observed at
    /// DeviceReady.
    pub mic_supported: bool,
}

/// One device's observed state for readers (the GUI's device view).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSnapshot {
    pub identity: String,
    /// The device's display alias (BlueZ `Alias`; the table key when
    /// BlueZ has not reported one).
    pub alias: String,
    /// Last observed RSSI in dB (None = not observed).
    pub rssi: Option<i16>,
    /// The Battery1 percentage (None = not exposed).
    pub battery: Option<u8>,
    /// The stream volume the application last confirmed (-128..0).
    pub stream_volume: Option<i8>,
    /// The microphone volume the application last confirmed (0..255).
    pub mic_volume: Option<u8>,
    /// Whether the external-volume characteristic is present (the
    /// microphone row's visibility).
    pub mic_supported: bool,
    pub phase: LifecyclePhase,
    pub requested: Option<RequestedState>,
    pub ack: AckStatus,
    pub streaming: bool,
    pub generation: u64,
    pub last_error: Option<String>,
    /// The ASHA identity (side/hi_sync) when resolved.
    pub asha: Option<AshaIdentity>,
}

/// The shared wrapper the application holds.
pub type SharedDeviceLifecycle = Arc<Mutex<DeviceLifecycleRegistry>>;

#[cfg(test)]
mod telemetry_tests {
    use super::*;
    use asha_bluetooth::manager::ManagerEvent;

    fn added(mac: &str, rssi: i16, battery: Option<u8>) -> ManagerEvent {
        ManagerEvent::DeviceAdded {
            mac: mac.to_owned(),
            alias: "Aid".to_owned(),
            connected: true,
            rssi,
            battery,
            advert: None,
        }
    }

    fn ready(mac: &str) -> ManagerEvent {
        ManagerEvent::DeviceReady {
            mac: mac.to_owned(),
            path: format!("/org/bluez/hci0/dev_{}", mac.replace(':', "_")),
        }
    }

    #[test]
    fn telemetry_follows_the_lifecycle_and_survives_a_disconnect() {
        let mut reg = DeviceLifecycleRegistry::default();
        reg.on_manager_event(&added("AA:AA:AA:AA:AA:01", -58, Some(87)));
        reg.on_manager_event(&ready("AA:AA:AA:AA:AA:01"));
        let snap = reg
            .snapshot()
            .into_iter()
            .find(|s| s.identity == "AA:AA:AA:AA:AA:01")
            .expect("the device entry");
        assert_eq!(snap.alias, "Aid");
        assert_eq!(snap.rssi, Some(-58));
        assert_eq!(snap.battery, Some(87));

        // A disconnect marks the entry stopped but KEEPS the
        // last-known telemetry (the GUI shows the last real values,
        // not blanks, while the device is down).
        reg.on_manager_event(&ManagerEvent::DeviceDisconnected {
            mac: "AA:AA:AA:AA:AA:01".to_owned(),
        });
        let snap = reg
            .snapshot()
            .into_iter()
            .find(|s| s.identity == "AA:AA:AA:AA:AA:01")
            .expect("the entry survives the disconnect");
        assert_eq!(
            snap.rssi,
            Some(-58),
            "last known RSSI survives the disconnect"
        );
        assert_eq!(snap.battery, Some(87));

        // A telemetry UPDATE while disconnected still refreshes (the
        // event re-fires on every BlueZ property change).
        reg.on_manager_event(&added("AA:AA:AA:AA:AA:01", -62, Some(85)));
        let snap = reg
            .snapshot()
            .into_iter()
            .find(|s| s.identity == "AA:AA:AA:AA:AA:01")
            .expect("the entry");
        assert_eq!(snap.rssi, Some(-62));
        assert_eq!(snap.battery, Some(85));

        // A reconnect re-arms the entry with the telemetry intact.
        reg.on_manager_event(&ManagerEvent::Reconnected {
            mac: "AA:AA:AA:AA:AA:01".to_owned(),
        });
        let snap = reg
            .snapshot()
            .into_iter()
            .find(|s| s.identity == "AA:AA:AA:AA:AA:01")
            .expect("the entry survives the reconnect");
        assert_eq!(snap.rssi, Some(-62));

        // The removal clears everything — no stale device data.
        reg.on_manager_event(&ManagerEvent::DeviceRemoved {
            mac: "AA:AA:AA:AA:AA:01".to_owned(),
        });
        assert!(reg.snapshot().is_empty());
        assert!(!reg.identity("AA:AA:AA:AA:AA:01").is_some());
        assert!(reg.ever_had_devices(), "the seen flag survives the removal");
    }

    #[test]
    fn stream_rssi_observations_route_per_device_and_zero_means_unobserved() {
        // The EVENT-driven streaming-RSSI path: the sink's stats tail
        // is per-EAR; observe_stream_rssi stores the device's own
        // observation, and the sink's `0` marker stores None (never
        // a fabricated "0 dB").
        let mut reg = DeviceLifecycleRegistry::default();
        reg.on_manager_event(&added("AA:AA:AA:AA:AA:01", -58, None));
        reg.on_manager_event(&ready("AA:AA:AA:AA:AA:01"));
        reg.observe_stream_rssi("AA:AA:AA:AA:AA:01", -47);
        let snap = reg.snapshot();
        assert_eq!(
            snap[0].rssi,
            Some(-47),
            "the streaming observation replaces the stale one"
        );
        reg.observe_stream_rssi("AA:AA:AA:AA:AA:01", 0);
        assert_eq!(
            reg.snapshot()[0].rssi,
            None,
            "the sink's 0 marker is 'not observed', never 0 dB"
        );
    }

    #[test]
    fn confirmed_volume_writes_are_per_device() {
        let mut reg = DeviceLifecycleRegistry::default();
        reg.on_manager_event(&added("AA:AA:AA:AA:AA:01", -58, None));
        reg.on_manager_event(&ready("AA:AA:AA:AA:AA:01"));
        reg.on_manager_event(&added("BB:BB:BB:BB:BB:02", -60, None));
        reg.on_manager_event(&ready("BB:BB:BB:BB:BB:02"));
        reg.set_stream_volume("AA:AA:AA:AA:AA:01", -40);
        reg.set_mic_volume("BB:BB:BB:BB:BB:02", 120);
        let snaps: std::collections::HashMap<_, _> = reg
            .snapshot()
            .into_iter()
            .map(|s| (s.identity.clone(), s))
            .collect();
        assert_eq!(snaps["AA:AA:AA:AA:AA:01"].stream_volume, Some(-40));
        assert_eq!(snaps["AA:AA:AA:AA:AA:01"].mic_volume, None);
        assert_eq!(snaps["BB:BB:BB:BB:BB:02"].stream_volume, None);
        assert_eq!(snaps["BB:BB:BB:BB:BB:02"].mic_volume, Some(120));
    }
}
