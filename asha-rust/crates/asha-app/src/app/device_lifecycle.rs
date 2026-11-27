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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
/// `asha-sink/src/side.rs::AshaProps::parse`):
/// `version(1) capabilities(1) hi_sync_id(8 LE) feature_map(2 LE)
/// Render_delay(2 LE) reserved(2) codecs(1)`.
pub fn parse_asha_props(mac: &str, blob: &[u8]) -> Option<AshaIdentity> {
    if blob.len() < 17 {
        return None;
    }
    let capabilities = blob[1];
    let hi_sync_id = u64::from_le_bytes(blob[2..10].try_into().expect("8 bytes"));
    Some(AshaIdentity {
        mac: mac.to_owned(),
        side: if capabilities & CAPABILITY_RIGHT_SIDE != 0 {
            Side::Right
        } else {
            Side::Left
        },
        hi_sync_id,
        binaural: capabilities & CAPABILITY_BINAURAL != 0,
        codecs: blob[16],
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
    identities: HashMap<String, AshaIdentity>,
    generations: HashMap<String, u64>,
    reconnect_counts: HashMap<String, u32>,
    next_generation: AtomicU64,
    last_summary: String,
}

impl Default for DeviceLifecycleRegistry {
    fn default() -> Self {
        DeviceLifecycleRegistry {
            table: DeviceLifecycleTable::new(),
            identities: HashMap::new(),
            generations: HashMap::new(),
            reconnect_counts: HashMap::new(),
            next_generation: AtomicU64::new(1),
            last_summary: String::new(),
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
            ManagerEvent::DeviceAdded { mac, .. } => {
                // Seed the device's generation (the entry itself is
                // Created at DeviceReady, the first real transition).
                self.generation(mac);
            }
            ManagerEvent::DeviceReady { mac, .. } => {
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
                self.generations.remove(mac);
            }
            _ => {}
        }
    }

    /// Record the ASHA identity read at `DeviceReady` (side, hi_sync).
    pub fn set_identity(&mut self, identity: AshaIdentity) {
        self.identities.insert(identity.mac.clone(), identity);
    }

    /// The recorded identity for a device, if any.
    pub fn identity(&self, mac: &str) -> Option<&AshaIdentity> {
        self.identities.get(mac)
    }

    /// Per-side lookup: the first device of the pair `hi_sync_id` on
    /// `side`.
    pub fn device_on_side(&self, hi_sync_id: u64, side: Side) -> Option<&AshaIdentity> {
        self.identities
            .values()
            .find(|id| id.hi_sync_id == hi_sync_id && id.side == side)
    }

    /// Record the combiner's per-side dual report (the routing
    /// Targets are devices too).
    pub fn on_routing_report(&mut self, report: &asha_audio::combiner::DualStartReport) {
        for side in [&report.side1, &report.side2] {
            let identity = format!("routing-target-{}", side.side);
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
            .map(|entry| DeviceSnapshot {
                identity: entry.identity.clone(),
                phase: entry.phase,
                requested: entry.requested,
                ack: entry.ack.clone(),
                streaming: entry.streaming,
                generation: entry.generation,
                last_error: entry.last_error.clone(),
                asha: self.identities.get(&entry.identity).cloned(),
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

    fn bump(&mut self, mac: &str) -> u64 {
        let bumped = self.next_generation.fetch_add(1, Ordering::SeqCst);
        self.generations.insert(mac.to_owned(), bumped);
        bumped
    }
}

/// One device's observed state for readers (the GUI's device view).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSnapshot {
    pub identity: String,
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
