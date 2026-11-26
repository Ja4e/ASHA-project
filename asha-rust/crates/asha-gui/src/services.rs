// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The boundary between the GUI and the application.
//!
//! The GUI never owns a Bluetooth or audio manager (the –11
//! architecture rule): device state, latency application and the
//! manual-GATT writes all go through these traits, implemented by the
//! application over its single authoritative owners.

/// One connected device: `(mac, name, dtype)` of `device_manager.list_connected()`;
/// `dtype` is `"primary"` or `"secondary"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedDevice {
    pub mac: String,
    pub name: String,
    pub dtype: String,
}

/// The controller's readiness decision. The flag decides; the text is
/// configurable wording and must never be parsed (`GattReadiness`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GattReadiness {
    pub text: String,
    pub ready: bool,
}

/// Source of connected devices.
pub trait DeviceSource: Send + Sync {
    fn connected(&self) -> Vec<ConnectedDevice>;
    /// Record the volume last written to `mac` (`device_manager.set_vol`).
    fn set_volume(&self, _mac: &str, _volume: &str) {}
}

/// The Bluetooth write used by the manual-GATT controller.
pub trait GattWriter: Send + Sync {
    /// `Ok(true)` = backend-confirmed write, `Ok(false)` = not
    /// confirmed (includes indeterminate failures; never retried).
    fn write_manual_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        volume: &str,
        timeout: f64,
    ) -> Result<bool, String>;
    /// Diagnostic backend name for outcome reports.
    fn backend_name(&self) -> String;
}

/// What the window needs from the application.
pub trait GuiServices: Send + Sync {
    fn connected_devices(&self) -> Vec<ConnectedDevice>;
    /// Current `(lat1, lat2)` from the runtime state.
    fn latencies(&self) -> (i64, i64);
    /// Apply both latency controls together (`handle_latency_pair`);
    /// `true` means the latency consumer accepted the whole pair.
    fn apply_latency_pair(&self, lat1: i64, lat2: i64) -> bool;
    /// Configured `(AUDIO.LAT1, AUDIO.LAT2)` for Reset (resolved at
    /// startup, not the session overlay).
    fn latency_defaults(&self) -> (i64, i64);
    /// Configured automatic `GATT.VOLUME_VALUE` (initial entry text).
    fn configured_gatt_volume(&self) -> String;
    /// The manual-GATT controller's readiness; `None` when no
    /// controller exists (shows the unavailable text).
    fn gatt_readiness(&self) -> Option<GattReadiness>;
    /// The window opened (the GATT readback controller starts a snapshot).
    fn window_opened(&self) {}
    /// The window closed or the UI shut down.
    fn window_closed(&self) {}
}
