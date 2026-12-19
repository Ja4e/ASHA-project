// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA Manager GUI — the Rust port of `asha_manager.gui` and
//! `bluetooth/manual_gatt.py`.
//!
//! * [`settings`] — validated GUI / manual-GATT settings and texts;
//! * [`services`] — the boundary to the application (devices, latency
//!   apply, GATT writes): the GUI owns no second backend;
//! * [`manual_gatt`] — the manual-GATT request controller;
//! * [`model`] — the window's behavior without widgets;
//! * `host` (feature `gtk`) — the GTK4 application thread and window.

pub mod manual_gatt;
pub mod model;
pub mod readback;
pub mod services;
pub mod settings;

#[cfg(feature = "gtk")]
pub mod host;
pub mod icon;
pub mod original;
pub use original::{
    GtkDesign, OriginalDeviceModel, OriginalWindowModel, SetupCandidateModel, SetupModel, SetupRole,
};

pub use manual_gatt::ManualGattController;
pub use model::GuiModel;
pub use services::{ConnectedDevice, DeviceSource, GattReadiness, GattWriter, GuiServices};
pub use settings::{GuiSettings, ManualGattSettings, ManualGattTexts};
