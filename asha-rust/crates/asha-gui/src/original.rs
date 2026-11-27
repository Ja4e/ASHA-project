// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the ORIGINAL C++ PipeWire GUI design, ported to Rust.
//!
//! The reference is `native/asha_pipewire_sink/gui/` (gtkmm-4):
//! `MainWindow.cxx` (a 2-column grid: the sink-name title line, the
//! HiSync id line, a reconnect-RSSI scale, and FIXED Left/Right
//! `DeviceWidget`s) and `DeviceWidget.cxx` (a per-side grid: Name,
//! Battery %, Rssi dB, a stream-volume scale −128..0 and a
//! Microphone-volume scale 0..255, both throttled by the nested
//! `PendingEvent` class: the FIRST event fires immediately, further
//! Drag events coalesce and fire after 500 ms — `DeviceWidget.cxx:
//! 96-147`).
//!
//! What is deliberately NOT ported (documented divergences):
//!
//! * The C++ window OWNED the backend (`MainWindow.hh:36` — closing it
//!   destroyed the `asha::Asha` pipelines and stopped the sinks). The
//!   rust GUI's guarantee is the opposite: closing the window keeps
//!   the backend running and a second instance reopens it — the
//!   existing single-instance lock protocol stays the only lifecycle
//!   owner.
//! * The C++ widgets had no start/stop controls (streaming was driven
//!   by PipeWire node state). The Rust port keeps that: per-device
//!   status comes from the manager's lifecycle records, not from
//!   window-local control.
//! * The reconnect-RSSI scale was a dead control in the C++
//!   (`OnReconnectRssiChanged` empty, `MainWindow.cxx:100-103`); it
//!   is not ported as a control.
//!
//! The widget-free MODEL here is unit-testable without GTK (the same
//! Split as the existing design's `model.rs`); the gtk host lives in
//! [`host_original`] behind the `gtk` feature. Both designs share the
//! ONE `GuiServices` backend boundary — no duplicated backend logic.

use std::time::{Duration, Instant};

/// `GTK.DESIGN`: which window design the GUI host builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtkDesign {
    /// The original C++-derived design (; the default).
    Original,
    /// The legacy Rust design (the legacy option).
    Legacy,
}

impl GtkDesign {
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "original" => Some(GtkDesign::Original),
            "legacy" => Some(GtkDesign::Legacy),
            _ => None,
        }
    }
}

/// One side's per-device model (the C++ `DeviceWidget`'s data).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OriginalDeviceModel {
    /// The hearing aid's name (the C++ `Side::Alias`).
    pub alias: String,
    /// Battery percent (None = not available manager-side: the C++
    /// Read it from the sink's GATT notifications; the manager does
    /// Not subscribe to those yet — shown as "—").
    pub battery: Option<u8>,
    /// RSSI in dB (None = not yet observed).
    pub rssi: Option<i16>,
    /// Stream volume, the ASHA int8 range −128..0.
    pub stream_volume: Option<i8>,
    /// Microphone volume 0..255 (None = the external-volume
    /// Characteristic is unavailable/not read manager-side).
    pub mic_volume: Option<u8>,
    /// Whether the device is actually streaming (from the lifecycle
    /// Records — the C++ had no such display; the port surfaces the
    /// REAL state rather than only empty-vs-filled widgets).
    pub streaming: bool,
    /// The last error string for this side, when any.
    pub last_error: Option<String>,
}

impl OriginalDeviceModel {
    /// The C++ blank state (`DeviceWidget::UpdateDevice(nullptr)`):
    /// Volume −128, mic 0, everything else empty.
    pub fn blank() -> Self {
        OriginalDeviceModel {
            alias: String::new(),
            battery: None,
            rssi: None,
            stream_volume: None,
            mic_volume: None,
            streaming: false,
            last_error: None,
        }
    }
}

/// The window model (the C++ `MainWindow`'s data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalWindowModel {
    /// The sink title line (the C++ `m_pw_name` — the device name; in
    /// The Rust port the application's combined sink identity).
    pub sink_name: String,
    /// The HiSync id line (hex, the C++ `m_hisync`).
    pub hisync: Option<u64>,
    /// The reconnect RSSI threshold shown in the window's
    /// "Reconnect Rssi" scale (the C++ `Config::RssiPaired()`).
    pub reconnect_rssi: Option<i64>,
    pub left: OriginalDeviceModel,
    pub right: OriginalDeviceModel,
    /// The combined output volume (0..100) shown by the Output
    /// slider; `None` keeps the 100% default.
    pub output_volume_percent: Option<u32>,
    /// Whether a device has EVER been seen (the C++ distinguished the
    /// initial "No device found" search state from the REMOVED
    /// device's cleared row; the feeder carries that distinction).
    pub device_seen: bool,
    /// The Audio Combiner + Audio Delay section (the restored PYTHON
    /// design) — the section is built ABOVE the volume controls when
    /// true, and hidden when false (no restart).
    pub combiner_enabled: bool,
    /// Device sharing enabled (the live toggle).
    pub sharing_enabled: bool,
    /// The number of devices sharing the output (default 2).
    pub sharing_count: u32,
    /// Side 1's channel selection (the LEFT / RIGHT / BOTH buttons).
    pub chan1: asha_core::channel::ChannelMode,
    /// Side 2's channel selection.
    pub chan2: asha_core::channel::ChannelMode,
    /// The live `(lat1, lat2)` the spin buttons show.
    pub lat1: i64,
    pub lat2: i64,
    /// Automatic latency adjustment enabled (the PL engine's state).
    pub auto_latency_enabled: bool,
    /// The connected-device list (the Python design's device row).
    pub devices: Vec<String>,
    /// True when the desktop owns the output volume: the Output slider is a
    /// READ-ONLY display of the observed level.
    pub output_read_only: bool,
    /// The observed mute state (system mode; None = not observed).
    pub output_muted: Option<bool>,
}

impl Default for OriginalWindowModel {
    fn default() -> Self {
        OriginalWindowModel {
            sink_name: String::new(),
            hisync: None,
            reconnect_rssi: None,
            output_volume_percent: None,
            device_seen: false,
            combiner_enabled: false,
            sharing_enabled: true,
            sharing_count: 2,
            chan1: asha_core::channel::ChannelMode::Both,
            chan2: asha_core::channel::ChannelMode::Both,
            lat1: 0,
            lat2: 0,
            auto_latency_enabled: false,
            devices: Vec::new(),
            output_read_only: false,
            output_muted: None,
            left: OriginalDeviceModel::blank(),
            right: OriginalDeviceModel::blank(),
        }
    }
}

impl OriginalWindowModel {
    /// The C++ `OnDeviceUpdated`/`OnDeviceRemoved` blanking semantics:
    /// A device disappearing blanks BOTH header lines and the side
    /// Widgets.
    pub fn device_removed(&mut self) {
        self.sink_name.clear();
        self.hisync = None;
        self.left = OriginalDeviceModel::blank();
        self.right = OriginalDeviceModel::blank();
    }
}

/// The C++ `DeviceWidget`'s nested `PendingEvent` throttle
/// (`DeviceWidget.hh:46-59`): the FIRST value change fires
/// Immediately; subsequent drag events coalesce and emit ONE value
/// After the 500 ms window (the C++ used
/// `Glib::signal_timeout.connect_once`; the port is pure logic with
/// An injectable clock so it is deterministic in tests).
pub struct PendingThrottle {
    window: Duration,
    last_fire: Option<Instant>,
    pending: Option<ThrottledValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottledValue {
    pub value: i64,
    /// Whether this emission was immediate (the first event) or the
    /// Coalesced follow-up.
    pub coalesced: bool,
}

impl PendingThrottle {
    pub fn new(window_ms: u64) -> Self {
        PendingThrottle {
            window: Duration::from_millis(window_ms),
            last_fire: None,
            pending: None,
        }
    }

    /// A value changed at `now`. Returns the emission (if any) and
    /// Whether a pending window is armed: the FIRST event emits
    /// Immediately; later events within the window are coalesced and
    /// Emitted by [`PendingThrottle::tick`] once it elapsed.
    pub fn push(&mut self, value: i64, now: Instant) -> (Option<ThrottledValue>, bool) {
        let within = self
            .last_fire
            .is_some_and(|t| now.duration_since(t) < self.window);
        if within {
            // Coalesce: only the LATEST value survives (the C++ stored
            // One double and re-armed the timeout).
            self.pending = Some(ThrottledValue {
                value,
                coalesced: true,
            });
            (None, true)
        } else {
            self.last_fire = Some(now);
            self.pending = None;
            (
                Some(ThrottledValue {
                    value,
                    coalesced: false,
                }),
                false,
            )
        }
    }

    /// Time advanced to `now`: emit the coalesced value if its window
    /// Has elapsed.
    pub fn tick(&mut self, now: Instant) -> Option<ThrottledValue> {
        let elapsed = self
            .last_fire
            .is_some_and(|t| now.duration_since(t) >= self.window);
        if elapsed {
            if let Some(pending) = self.pending.take() {
                self.last_fire = Some(now);
                return Some(pending);
            }
        }
        None
    }
}

#[cfg(feature = "gtk")]
pub mod host_original;

#[cfg(feature = "gtk")]
pub use host_original::{
    CombinerActions, DeviceWidgetState, LatencyActions, LatencyBlock, OriginalHost,
    OriginalHostConfig, SliderSnapshot, VolumeActions, VolumeControl, VolumeSide,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: u64) -> Instant {
        let base = Instant::now();
        base + Duration::from_millis(ms)
    }

    #[test]
    fn design_spellings_resolve() {
        assert_eq!(GtkDesign::resolve("original"), Some(GtkDesign::Original));
        assert_eq!(GtkDesign::resolve("legacy"), Some(GtkDesign::Legacy));
        assert_eq!(GtkDesign::resolve("modern"), None);
    }

    #[test]
    fn first_event_fires_immediately_and_followups_coalesce() {
        // The C++ PendingEvent contract (DeviceWidget.cxx:117-147):
        // Rapid slider drags would otherwise drop ~half the events.
        let mut throttle = PendingThrottle::new(500);
        let (emit, armed) = throttle.push(-64, t(0));
        assert_eq!(
            emit,
            Some(ThrottledValue {
                value: -64,
                coalesced: false
            })
        );
        assert!(!armed);
        // Drag events inside the window coalesce; the LATEST wins.
        let (emit, armed) = throttle.push(-60, t(100));
        assert_eq!(emit, None);
        assert!(armed);
        let (emit, _) = throttle.push(-55, t(300));
        assert_eq!(emit, None);
        // Not yet elapsed at 400 ms.
        assert_eq!(throttle.tick(t(400)), None);
        // Elapsed at 600 ms: ONE coalesced emission with the latest.
        assert_eq!(
            throttle.tick(t(600)),
            Some(ThrottledValue {
                value: -55,
                coalesced: true
            })
        );
        // The window re-arms from the emission: a change at 700 ms
        // Coalesces again.
        let (emit, armed) = throttle.push(-50, t(700));
        assert_eq!(emit, None);
        assert!(armed);
    }

    #[test]
    fn a_new_window_allows_an_immediate_event_again() {
        let mut throttle = PendingThrottle::new(500);
        let _ = throttle.push(-64, t(0));
        let (emit, _) = throttle.push(-60, t(1000));
        assert!(emit.is_some_and(|e| !e.coalesced));
    }

    #[test]
    fn the_blank_and_removed_states_match_the_cpp() {
        let mut model = OriginalWindowModel::default();
        assert_eq!(model.left.stream_volume, None);
        model.sink_name = "asha_11223344".into();
        model.hisync = Some(0x11223344);
        model.left = OriginalDeviceModel {
            alias: "Left Hearing Aid".into(),
            battery: Some(88),
            rssi: Some(-54),
            stream_volume: Some(-64),
            mic_volume: Some(128),
            streaming: true,
            last_error: None,
        };
        model.device_removed();
        assert!(model.sink_name.is_empty());
        assert_eq!(model.hisync, None);
        assert_eq!(model.left, OriginalDeviceModel::blank());
        assert_eq!(model.right, OriginalDeviceModel::blank());
    }

    #[test]
    fn both_sides_are_independently_populated() {
        // Left and right are separate fixed widgets (the C++ grid
        // Columns 0/1), never a list: left/right identity is preserved.
        let mut model = OriginalWindowModel::default();
        model.left.alias = "LeftAid".into();
        model.right.alias = "RightAid".into();
        model.left.streaming = true;
        assert!(!model.right.streaming);
        assert_ne!(model.left.alias, model.right.alias);
    }
}
