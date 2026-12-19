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

/// The setup workflow's per-aid role assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupRole {
    #[default]
    Unselected,
    /// Left / primary audio role (`APP.SESSION.DEVICES.PRIMARY_DEVICES`).
    Left,
    /// Right / secondary audio role (`APP.SESSION.DEVICES.SECONDARY_DEVICES`).
    Right,
    /// Single-aid/monaural session (saved as the primary device).
    Monaural,
}

impl SetupRole {
    pub const ALL: [SetupRole; 4] = [
        SetupRole::Unselected,
        SetupRole::Left,
        SetupRole::Right,
        SetupRole::Monaural,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SetupRole::Unselected => "Not selected",
            SetupRole::Left => "Left (primary)",
            SetupRole::Right => "Right (secondary)",
            SetupRole::Monaural => "Monaural (single aid)",
        }
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL
            .get(index)
            .copied()
            .unwrap_or(SetupRole::Unselected)
    }

    pub fn index(self) -> u32 {
        Self::ALL.iter().position(|r| *r == self).unwrap_or(0) as u32
    }
}

/// One discovered first-run candidate shown in setup. Only ASHA
/// candidates enter this model: `verified` means the five GATT
/// characteristics/ReadOnlyProperties identity were observed; an
/// advertisement-only candidate is marked unverified (probable).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SetupCandidateModel {
    pub mac: String,
    /// The BlueZ alias, falling back to the address when unnamed.
    pub display_name: String,
    pub alias: String,
    pub rssi: Option<i16>,
    pub battery: Option<u8>,
    pub advert_prefix: Option<u32>,
    pub advert_right: Option<bool>,
    pub advert_binaural: Option<bool>,
    pub verified: bool,
    pub connected: bool,
    pub ready: bool,
    pub role: SetupRole,
}

/// The setup/empty-state view model (no configured hearing aids yet,
/// or the user reopened setup from management).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SetupModel {
    /// True when the setup/empty-state view replaces the management grid.
    pub visible: bool,
    /// True when the candidate selection panel is open (Open setup).
    pub open: bool,
    /// Whether at least one hearing aid is configured.
    pub configured: bool,
    /// Human-readable summary of the configured aids/roles.
    pub configured_lines: Vec<String>,
    pub discovery_requested: bool,
    pub discovery_owned: bool,
    pub discovery_status: String,
    pub adapter_available: bool,
    pub adapter_error: Option<String>,
    pub instructions: Vec<String>,
    pub candidates: Vec<SetupCandidateModel>,
    pub empty_hint: Option<String>,
    pub confirm_prompt: Option<String>,
    pub confirm_lines: Vec<String>,
    pub status_message: Option<String>,
    pub diagnostics_text: Option<String>,
    pub busy: bool,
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
    /// Whether the device's GATT surface exposes the external-volume
    /// characteristic (the microphone-volume control) — decided at
    /// DeviceReady from the device's actual characteristics, never a
    /// guess. The microphone row renders ONLY when true.
    pub mic_supported: bool,
    /// The identity line the "Id:" row shows (v2): the MAC BlueZ
    /// reports plus the ASHA HiSync id in hex once the GATT
    /// ReadOnlyProperties read verified it ("AA:BB:…:F1 · HiSync
    /// 0x1234…"), empty while nothing is known.
    pub identity: String,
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
            mic_supported: false,
            identity: String::new(),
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
    /// Whether a device has EVER been seen (the C++ distinguished the
    /// initial "No device found" search state from the REMOVED
    /// device's cleared row; the feeder carries that distinction).
    pub device_seen: bool,
    /// The Audio Combiner + Audio Delay section (the restored PYTHON
    /// design) — the section is built ABOVE the volume controls when
    /// true, and hidden when false (no restart).
    pub combiner_enabled: bool,
    /// The output devices offered per side (the dropdowns): (sink
    /// name, display label) from the routing snapshot's live sink
    /// list.
    pub output_devices: Vec<(String, String)>,
    /// Side 1's EFFECTIVE loopback target (the dropdown's selection).
    pub target1: Option<String>,
    /// Side 2's EFFECTIVE loopback target.
    pub target2: Option<String>,
    /// The target-save result line ("Saved to config" / the failure).
    pub target_save_status: Option<String>,
    /// The number of devices sharing the output (default 2) — the
    /// CONFIGURED count (`AUDIO.SHARING_COUNT`).
    pub sharing_count: u32,
    /// The count the routing backend ACTUALLY materialized (the
    /// established loopback branches). Reported from the application's
    /// observed runtime state — never derived from the configuration
    /// or the spinner.
    pub active_sharing_count: u32,
    /// A topology change is owed: the configured and active counts
    /// differ (the recovery lifecycle materializes the change at the
    /// next combiner start).
    pub sharing_topology_pending: bool,
    /// The last topology activation/monitor failure (reported to the
    /// user; cleared when the configured topology materializes).
    pub topology_error: Option<String>,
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
    /// The channel selections' persistence state: `None` — in sync
    /// (the live pair is saved); `Some(reason)` — the runtime change
    /// applied but the save failed (Apply retries).
    pub channel_save_error: Option<String>,
    /// Whether the LIVE channel pair is fully saved in the
    /// configuration (shown as the channel status' positive state).
    pub channel_saved: bool,
    /// P2 — THE PER-OUTPUT VOLUME DIAGNOSTICS (one line per physical
    /// output the strategy layer serves): the physical identity, the
    /// volume mechanism, the requested logical/raw, the CONFIRMED
    /// raw, the published branch gain, the pending operation and the
    /// failure/capability state — every distinguishable fact the
    /// engine tracks, rendered for the user.
    pub output_volume_lines: Vec<String>,
    /// The system-mode route probe's degradation notice (`None` =
    /// healthy / not in system mode): a genuine route-probe FAILURE
    /// the user must see (the default sink could not be looked up or
    /// its observation errored). An absent default sink never sets
    /// this. Cleared by the next healthy probe.
    pub route_probe_diagnostic: Option<String>,
    /// First-run/empty-state setup view (discovery, candidates, roles,
    /// confirmation, diagnostics). Default hidden in the management UI.
    pub setup: SetupModel,
}

impl Default for OriginalWindowModel {
    fn default() -> Self {
        OriginalWindowModel {
            sink_name: String::new(),
            hisync: None,
            reconnect_rssi: None,
            device_seen: false,
            combiner_enabled: false,
            output_devices: Vec::new(),
            target1: None,
            target2: None,
            target_save_status: None,
            sharing_count: 2,
            active_sharing_count: 0,
            sharing_topology_pending: false,
            topology_error: None,
            chan1: asha_core::channel::ChannelMode::Both,
            chan2: asha_core::channel::ChannelMode::Both,
            lat1: 0,
            lat2: 0,
            auto_latency_enabled: false,
            devices: Vec::new(),
            channel_save_error: None,
            channel_saved: true,
            output_volume_lines: Vec::new(),
            route_probe_diagnostic: None,
            setup: SetupModel::default(),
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
    OriginalHostConfig, SessionActions, SetupActions, SetupCandidateSnapshot, SetupSnapshot,
    SliderSnapshot, VolumeActions, VolumeControl, VolumeSide,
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
            mic_supported: true,
            identity: "AA:BB:CC:DD:EE:F1 · HiSync 0x11223344".into(),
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
