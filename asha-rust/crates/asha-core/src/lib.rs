// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Core runtime — the behavioral port of `asha_manager.core`.
//!
//! Migrated in this crate: `events.py`, `event_bus.py`, `state.py`,
//! `requested_volume.py`, `container.py`, `lock.py`.
//!
//! Deliberate Rust mappings (documented in the migration report):
//! * `async_loop.py` (a background asyncio-loop thread) maps to the tokio
//!   runtime owned by the application crate; no separate port exists.
//! * `snapshot.py`'s thread/asyncio introspection has no Rust equivalent
//!   (std has no thread enumeration); the thread-role classifier policy is
//!   portable and lives in `roles`.
//! * `health.py` collects reports from subsystems not yet migrated; it
//!   ports together with them.
//! * `RuntimeState.gtk_ui` (a live GTK window handle) belongs to the GUI
//!   layer and is not part of core state in Rust.

pub mod channel;
pub mod container;
pub mod containment;
pub mod event_bus;
pub mod events;
pub mod lock;
pub mod pidfd;
pub mod poison;
pub mod redaction;
pub mod requested_volume;
pub mod roles;
pub mod state;
pub mod subprocess;
pub mod worker;

pub use container::ServiceContainer;
pub use event_bus::{EventBus, Subscription};
pub use events::Event;
pub use lock::{prepare_lock_directory, LockConfig, ProcessLockManager};
pub use requested_volume::{hex_to_volume, RequestedVolumeState};
pub use roles::{ThreadRolePolicy, ThreadRoleSettings};
pub use state::{DeviceState, EventFlag, RuntimeState};
