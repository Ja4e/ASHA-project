// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The BlueZ subsystem for the unified ASHA workspace.
//!
//! # What this crate ports
//!
//! | Original | Here | Status |
//! |---|---|---|
//! | Python `bluetooth/backend/dbus.py` — the canonical D-Bus client (device-path resolution cache, GATT reads/writes, pairing, BlueZ restart detection) | [`bluez`], [`resolver`], [`gatt`], [`pairing`] | ported |
//! | Python `bluetooth/gatt_outcome.py` + `retry_policy.py` — outcome vocabulary and the retry engine | [`outcome`], [`retry`] | ported verbatim (counting contract, uncertain-never-retry default) |
//! | Python `bluetooth/asha_control.py` — generation-guarded ASHA Start/Stop engine | [`control`] | core ported (generation staleness, coalescing, per-op retry policies, reattempt invalidation) |
//! | C++ `Bluetooth.cxx` + `BluetoothMonitor.cxx` — ObjectManager discovery, ASHA device detection, RSSI-driven auto pair/connect | [`monitor`] | ported |
//! | C++ `Characteristic.cxx` + `Properties.cxx` + `ObjectManager.cxx` | [`gatt`], [`resolver`] | ported (typed over zbus) |
//! | C++ `GattProfile.cxx` (server-side GattProfile1 registration) | [`gatt_profile`] | ported (application ObjectManager + GattProfile1 + RegisterApplication/UnregisterApplication, restart re-registration) |
//! | C++ `Side.cxx` GATT half + L2CAP CoC | [`asha_side`] behind `side` feature | composes asha-sink's `SideTransport`/`GattCommands` with the L2CAP socket |
//! | Python `reconnect.py` (secondary reconnection backoff workers) | [`reconnect`] | ported (generation-guarded, backoff modes, pair-gated, cancellable) |
//! | Python `discovery.py` + `startup.py`'s `adapter_ready`/`rfkill_state` | [`discovery`], [`rfkill`] | ported (session state machine, adapter readiness, sysfs rfkill rows) |
//! | Python `advertisement.py` | [`advertise`] | ported (LEAdvertisement1 object server + register/unregister + restart re-registration) |
//! | Python `agent.py` | [`agent`] | ported (Agent1 with the deliberately-unimplemented fail-closed policy) |
//! | Python `scanner.py`'s bluetoothctl path, `bluez_state.py`, `connect_trace.py`, `manual_gatt.py` (GTK), `startup.py`'s service commands, `gatt_manager.py`'s UI event fanout | deferred | manager/UI-facing text/batch plumbing around the bluetoothctl backend and the GTK event bus; the D-Bus paths they drive are all here |
//!
//! # Invariants preserved from the originals
//!
//! * **Address is the identity**: object paths are never reconstructed
//!   from a MAC; they come from `GetManagedObjects` and the
//!   `Device1.Address` match (case-insensitive). Positive resolutions
//!   are cached; misses re-resolve every call. A missing-object error
//!   drops the cached path. Removal, `ServicesResolved` changes and a
//!   BlueZ restart (name owner change) invalidate every cached handle.
//! * **Fail-closed pairing**: an unpaired device is only Pair-ed before
//!   Connect when the gate is enabled; an UNKNOWN pairing state blocks
//!   the connect unless the policy explicitly opted into fail-open
//!   (`DBUS.PAIR_UNKNOWN_STATE_POLICY`, default `fail_closed`).
//! * **Uncertain writes are never auto-repeated**: a GATT write that
//!   times out is `UNCONFIRMED` and stops the sequence unless the
//!   operation's policy explicitly set `ON_UNCERTAIN=retry`.
//! * **Stale completions never update current state**: every operation
//!   captures the connection epoch; a completion whose epoch is no
//!   longer current is dropped.
//! * The ASHA payloads and protocol semantics come from
//!   [`asha_sink::side`] — no second ASHA protocol implementation
//!   exists here, and the control socket stays [`asha_protocol`].

pub mod adapter_power;
pub mod adv_monitor;
pub mod advertise;
pub mod agent;
pub mod bluez;
pub mod connect_failure;
mod connect_gate;
pub mod control;
pub mod controller;
pub mod discovery;
pub mod gatt;
pub mod gatt_profile;
pub mod hw_volume;
pub mod hw_volume_backends;
pub mod manager;
pub mod media_transport;
pub mod monitor;
pub mod outcome;
pub mod pairing;
pub mod raw_hci;
pub mod reconnect;
pub mod resolver;
pub mod retry;
pub mod rfkill;
pub mod session_bus;
pub mod settings;
pub mod startup;
pub mod systemd1;
pub mod volume_coordinator;

pub mod address_observations;
pub mod asha_advert;
#[cfg(feature = "side")]
pub mod asha_side;
pub mod auth_failure_classifier;
pub mod bond_recovery;
pub mod connection_parameters;
pub mod mgmt_observer;
pub mod pairing_diagnostics;
pub mod recovery_timeline;
pub mod recovery_verification;
