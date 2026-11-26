// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hardware discovery (sysfs only) and optional hardware-matched
//! configuration profiles.
//!
//! The Rust port of the Python `asha_manager.hardware` package
//!:
//!
//! * [`sysfs`] — Wi-Fi (PCI) and Bluetooth (USB) discovery from
//!   Linux sysfs with explicit classification evidence;
//! * [`cache`] — the persistent inventory cache, validated against
//!   the current sysfs before it is ever trusted;
//! * [`profiles`] — hardware-matched configuration profiles (parsing,
//!   validation through the `asha-config` registry, conservative
//!   matching, at-most-one selection);
//! * [`paths`] — deterministic file locations beside the application
//!   configuration.
//!
//! # Ownership and concurrency
//!
//! Everything here is scan-on-demand with no background threads. The
//! only shared state is the process-wide inventory memo
//! ([`sysfs::get_inventory`], one scan per root, mutex-guarded); the
//! cache file is written atomically under a non-blocking flock.
//!
//! # Migration status
//!
//! The application still resolves profiles through the Python
//! package; this crate is the differentially-tested Rust twin and the
//! future in-process consumer (the loader's hardware-profile tier in
//! `asha-config` already accepts the resolved settings document from
//! either implementation).

pub mod cache;
pub mod paths;
pub mod profiles;
pub mod sysfs;

pub use cache::{cached_inventory, CacheInvalid, CacheReport};
pub use profiles::{
    resolve_hardware_profile, select_profile, HardwareProfile, HardwareProfileSettings, MatchEntry,
    ProfileError, ProfileResolution, Requirement, Selection,
};
pub use sysfs::{
    discover, get_inventory, normalize_hex, physical_relation, DiscoveredDevice, HardwareInventory,
};
