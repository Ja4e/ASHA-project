// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the gtk host of the ORIGINAL C++ design (the
//! `MainWindow.cxx`/`DeviceWidget.cxx` grid port). Compile-verified
//! with the `gtk` feature against GTK 4.14 (gtk4-rs 0.9) and
//! display-verified against a real X server (Xvfb; the window MAPS,
//! survives a user close and reopens).
//!
//! The port keeps the C++ layout faithfully: the sink-name title,
//! the "Id:" + HiSync line, the "Reconnect Rssi" scale, and the
//! FIXED left/right `DeviceWidget`s — each a label-column grid
//! (Name / Battery / Rssi) with HORIZONTAL `Volume:` (-128..0) and
//! `Microphone:` (0..255) scales. The scales WRITE like the C++'s:
//! a stream-volume change posts the two's-complement byte to the
//! device's ASHA volume characteristic and a microphone change the
//! 0..255 byte to its external-volume characteristic, through the
//! `VolumeActions` the application provides (the same GATT writer
//! the manual queue uses). Rapid bursts coalesce on the C++
//! `PendingEvent` discipline — the first change applies at once,
//! the trailing edge applies once after the throttle window
//! (`GTK.ORIGINAL_VOLUME_THROTTLE_MS`, 500 ms by default).
//!
//! The "Reconnect Rssi" scale stays display-only: the reference C++
//! shipped its write commented out (`SetRssiPaired` TODO) and this
//! application has no RSSI-threshold consumer either.
//!
//! `GTK.SHOW_LATENCY_CONTROLS` (off by default) appends the PYTHON
//! design's latency block — the heading, the two spin buttons and
//! the Apply/Reset buttons, exactly the block the legacy window
//! shows — BELOW the device widgets: volume and latency in ONE
//! window.
//!
//! Closing the window does NOT stop the backend (the deliberate
//! divergence from the C++, which owned the pipelines): a user close
//! DESTROYS the window; the second instance's GUI-reopen request
//! builds it again with a freshly fed model.
//!
//! The host runs the window the same way the legacy Rust host runs
//! ITS window (the one discipline this crate guarantees): every GTK
//! call happens on ONE dedicated `gtk-ui-original` thread that owns
//! a `glib::MainLoop` — `present()` only QUEUES the map, so a window
//! that no loop ever iterates is never shown. `open` therefore
//! waits for the window's actual MAP before reporting success.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use asha_core::poison::PoisonPolicy;
use asha_core::state::EventFlag;
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use super::{OriginalDeviceModel, OriginalWindowModel, SetupRole};

mod widgets;

use widgets::*;

mod window;
use window::{
    channel_status_text, destroy_tracked_window, gtk_main, post, topology_status_text, BUILD_COUNT,
};

/// How long `open` waits for the window to actually map (the map
/// happens when the loop first iterates past `present`).
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `destroy` waits for the GUI thread to join.
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
/// The poll slice while waiting for the window to come up.
const POLL_SLICE: Duration = Duration::from_millis(10);

/// One GUI thread per process: GTK cannot be re-initialized once its
/// thread has run and ended (the same guard the legacy host has).
static GTK_THREAD_STARTED: AtomicBool = AtomicBool::new(false);

/// The in-place-update lock: while a REFRESH sets widget values
/// programmatically, every write-firing handler returns early — only
/// a real user gesture (a drag, a click) issues a write. This is
/// what keeps the horizontal sliders DRAGGABLE: the refresh a volume
/// write itself triggers updates the LIVE widgets instead of
/// destroying the grid mid-drag (a full rebuild replaced the scale
/// the pointer was holding, which read as "not draggable").
static UPDATE_LOCK: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The live window (destroyed on a user close; rebuilt fresh on
    /// every reopen — the same destroy/rebuild semantics the legacy
    /// host has, so a closed window is GONE from the X server).
    static UI: RefCell<Option<Rc<gtk::Window>>> = const { RefCell::new(None) };
    /// The window's volume/microphone sliders, for the
    /// `set_volume` automation path (rebuilt with every window; see
    /// `build_grid`).
    static SLIDERS: RefCell<Vec<(VolumeSide, gtk::Scale, gtk::Scale)>> = const { RefCell::new(Vec::new()) };
    /// The combiner section's latency spins (for Apply/Reset and the
    /// live-value restore).
    static SPIN1: RefCell<Option<gtk::SpinButton>> = const { RefCell::new(None) };
    static SPIN2: RefCell<Option<gtk::SpinButton>> = const { RefCell::new(None) };
    /// The hisync row's value label, the reconnect-RSSI scale, the
    /// combiner section's devices row and its interactive widgets —
    /// all updated IN PLACE by a refresh (no grid rebuild).
    static HISYNC_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static RSSI_SLIDERS: RefCell<Vec<gtk::Scale>> = const { RefCell::new(Vec::new()) };
    static DEVICES_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static COMBINER_WIDGETS: RefCell<Option<CombinerLive>> = const { RefCell::new(None) };
    /// The combiner-only body rows the v2 visibility rules gate on
    /// the runtime enabled state (the save row, both per-side
    /// target/channel/latency rows, the devices label): collected
    /// during the build and folded into `CombinerLive`'s flip list
    /// so the LIVE toggle flips them in place, no rebuild.
    static COMBINER_GATED_ROWS: RefCell<Vec<gtk::Widget>> = const { RefCell::new(Vec::new()) };
    /// The combiner section's per-side OUTPUT DEVICE dropdowns, for
    /// the in-place refresh (items + selection).
    static DROPDOWN1: RefCell<Option<gtk::DropDown>> = const { RefCell::new(None) };
    static DROPDOWN2: RefCell<Option<gtk::DropDown>> = const { RefCell::new(None) };
    /// The CURRENT (name, label) sink list behind the dropdowns —
    /// the pick handler resolves the selected position against THIS
    /// list, never a stale build-time snapshot.
    static TARGET_LIST: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The live window's STRUCTURAL fingerprint (combiner section
    /// present, volume actions present, latency block present): a
    /// refresh rebuilds the grid ONLY when this changes; every other
    /// refresh updates the tracked widgets in place.
    static STRUCTURE: RefCell<Option<(bool, bool, bool, bool)>> = const { RefCell::new(None) };
    /// The combiner section's channel toggle packs (side → the three
    /// LEFT/RIGHT/BOTH buttons), for the inspection snapshot.
    static CHANNEL_BUTTONS: RefCell<Vec<(VolumeSide, [gtk::ToggleButton; 3])>> =
        const { RefCell::new(Vec::new()) };
    /// The live device labels (side → name/battery/rssi) and the
    /// sink-name row, for the inspection snapshot below.
    static DEVICE_LABELS: RefCell<Vec<(VolumeSide, [gtk::Label; 3])>> =
        const { RefCell::new(Vec::new()) };
    /// The v2 "Id:" row's value label per side (present only when the
    /// device provided an identity; updated in place).
    static DEVICE_ID_LABELS: RefCell<Vec<(VolumeSide, gtk::Label)>> =
        const { RefCell::new(Vec::new()) };
    static SINK_NAME_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    /// The route probe's degradation notice label (system volume
    /// mode): shown only while a genuine route-probe failure is
    /// current, updated in place by a refresh.
    static ROUTE_PROBE_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    /// Setup/empty-state view tracking (rebuilt on every setup refresh).
    static SETUP_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SETUP_BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SETUP_HEADING: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_INSTRUCTIONS: RefCell<Vec<gtk::Label>> = const { RefCell::new(Vec::new()) };
    static SETUP_DISCOVERY_STATUS: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_ADAPTER_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_EMPTY_HINT: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_CONFIRM_PROMPT: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_CONFIRM_LINES: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_STATUS_MESSAGE: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_DIAGNOSTICS: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    static SETUP_ROWS: RefCell<Vec<SetupRowWidgets>> = const { RefCell::new(Vec::new()) };
    static SETUP_BUTTONS: RefCell<Vec<(String, gtk::Button)>> = const { RefCell::new(Vec::new()) };
    /// The GUI thread's main loop (quit at destroy).
    static LOOP: RefCell<Option<glib::MainLoop>> = const { RefCell::new(None) };
}

/// One candidate's live setup widgets (GUI thread only).
pub(super) struct SetupRowWidgets {
    pub mac: String,
    pub name: gtk::Label,
    pub details: gtk::Label,
    pub role: gtk::DropDown,
}

/// Clear every setup-view tracker (called on grid rebuild, setup
/// rebuild, and window destruction).
pub(super) fn clear_setup_tracking() {
    SETUP_ACTIVE.set(false);
    SETUP_BUSY.set(false);
    SETUP_HEADING.with(|l| *l.borrow_mut() = None);
    SETUP_INSTRUCTIONS.with(|l| l.borrow_mut().clear());
    SETUP_DISCOVERY_STATUS.with(|l| *l.borrow_mut() = None);
    SETUP_ADAPTER_LABEL.with(|l| *l.borrow_mut() = None);
    SETUP_EMPTY_HINT.with(|l| *l.borrow_mut() = None);
    SETUP_CONFIRM_PROMPT.with(|l| *l.borrow_mut() = None);
    SETUP_CONFIRM_LINES.with(|l| *l.borrow_mut() = None);
    SETUP_STATUS_MESSAGE.with(|l| *l.borrow_mut() = None);
    SETUP_DIAGNOSTICS.with(|l| *l.borrow_mut() = None);
    SETUP_ROWS.with(|r| r.borrow_mut().clear());
    SETUP_BUTTONS.with(|b| b.borrow_mut().clear());
}

/// Which ear a volume write targets (the window's left/right device
/// columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeSide {
    Left,
    Right,
}

/// Which of a side's sliders a volume write came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeControl {
    /// The stream-volume scale (-128..0, the C++ `m_volume`).
    Stream,
    /// The microphone-volume scale (0..255, the C++ `m_microphone`).
    Microphone,
}

/// One side's live widget state (the inspection snapshot): the
/// label texts and the two sliders' values and value-drawing flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceWidgetState {
    /// The "Name:" row's text.
    pub name: String,
    /// The "Battery:" row's text.
    pub battery: String,
    /// The "Rssi:" row's text.
    pub rssi: String,
    /// The stream-volume slider's current value (-128..0).
    pub stream_volume: i64,
    /// The microphone slider's current value (0..255).
    pub mic_volume: i64,
    /// Whether the stream slider draws its numerical value.
    pub stream_draws_value: bool,
    /// Whether the microphone slider draws its numerical value.
    pub mic_draws_value: bool,
    /// Whether the microphone ROW renders at all (v2: the device's
    /// `mic_supported` GATT signal AND `GTK.SHOW_MICROPHONE`).
    pub mic_visible: bool,
    /// The "Id:" row's identity text (v2: MAC + HiSync; empty when
    /// the row is hidden because nothing is known).
    pub identity: String,
}

/// The live window's widget state (the inspection snapshot): the
/// sink-name row, both device widgets, and the combiner section's
/// channel selections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SliderSnapshot {
    /// The window's title row (the device name line).
    pub sink_name: String,
    /// The left column's device widget.
    pub left: DeviceWidgetState,
    /// The right column's device widget.
    pub right: DeviceWidgetState,
    /// Side 1's active channel mode (None: no combiner section).
    pub chan1: Option<asha_core::channel::ChannelMode>,
    /// Side 2's active channel mode (None: no combiner section).
    pub chan2: Option<asha_core::channel::ChannelMode>,
    /// The combiner section's enable toggle (None: no combiner
    /// section — no combiner actions were configured).
    pub combiner_enabled: Option<bool>,
    /// The combiner section's topology status text (None: no
    /// section). The verification path for the active/configured
    /// counts, the pending marker and the activation error.
    pub combiner_status: Option<String>,
    /// The combiner section's channel-persistence status text.
    pub channel_status: Option<String>,
    /// Whether the latency settings + status lines are VISIBLE (the
    /// disabled combiner hides them — the verification path for the
    /// in-place visibility flip).
    pub latency_visible: Option<bool>,
    /// Whether the combiner-only BODY rows (v2: the save row, both
    /// per-side target/channel rows, the devices label — folded into
    /// the same flip list) are VISIBLE (None: no combiner section).
    /// The verification path for the disabled-combiner's "no dead
    /// controls" rule.
    pub combiner_body_visible: Option<bool>,
    /// The dropdowns' current sink list (the raw names; None: no
    /// combiner section).
    pub target_items: Option<Vec<String>>,
    /// The dropdowns' current selections: (side 1, side 2) — None per
    /// side when the target is not in the list.
    pub target_selected: Option<(Option<String>, Option<String>)>,
    /// The target-save result line's text.
    pub target_save_status: Option<String>,
    /// The route probe's degradation notice: the label's text when a
    /// genuine probe failure is current, `None` when the notice is
    /// hidden (healthy / absent sink / not in system mode).
    pub route_probe_notice: Option<String>,
    /// How many times the grid was BUILT (the rebuild counter): an
    /// ordinary status update must not increment it (the in-place
    /// path), while a structural change must.
    pub rebuild_count: u64,
}

/// The side's ACTIVE channel mode from the tracked toggle pack
/// (None when the section carries no pack for that side).
fn channel_button_state(side: VolumeSide) -> Option<asha_core::channel::ChannelMode> {
    CHANNEL_BUTTONS.with(|buttons| {
        for (btn_side, [left, right, both]) in buttons.borrow().iter() {
            if *btn_side != side {
                continue;
            }
            if left.is_active() {
                return Some(asha_core::channel::ChannelMode::LeftOnly);
            }
            if right.is_active() {
                return Some(asha_core::channel::ChannelMode::RightOnly);
            }
            if both.is_active() {
                return Some(asha_core::channel::ChannelMode::Both);
            }
        }
        None
    })
}

/// Read one side's widget state (GUI thread only).
fn device_widget_state(side: VolumeSide) -> DeviceWidgetState {
    let mut state = DeviceWidgetState::default();
    SLIDERS.with(|sliders| {
        for (slider_side, stream, mic) in sliders.borrow().iter() {
            if *slider_side != side {
                continue;
            }
            state.stream_volume = stream.value() as i64;
            state.mic_volume = mic.value() as i64;
            state.stream_draws_value = stream.draws_value();
            state.mic_draws_value = mic.draws_value();
            state.mic_visible = mic.is_visible();
        }
    });
    DEVICE_LABELS.with(|labels| {
        for (label_side, [name, battery, rssi]) in labels.borrow().iter() {
            if *label_side == side {
                state.name = name.label().to_string();
                state.battery = battery.label().to_string();
                state.rssi = rssi.label().to_string();
            }
        }
    });
    DEVICE_ID_LABELS.with(|labels| {
        for (label_side, identity) in labels.borrow().iter() {
            if *label_side == side {
                state.identity = identity.label().to_string();
            }
        }
    });
    state
}

/// The device-side volume write channels (the C++
/// `Side::SetStreamVolume` / `Side::SetMicrophoneVolume`
/// equivalents), provided by the application. Called ON the GUI
/// thread (throttled); the implementation must not block it.
pub struct VolumeActions {
    /// Stream volume: `value` in -128..0 (two's-complement byte on
    /// the wire).
    pub set_stream_volume: Arc<dyn Fn(VolumeSide, i64) + Send + Sync>,
    /// Microphone volume: `value` in 0..255.
    pub set_microphone_volume: Arc<dyn Fn(VolumeSide, i64) + Send + Sync>,
}

/// The process-control buttons' write channels (the Kill All /
/// Restart row), provided by the application. Called ON the GUI
/// thread; the implementation only forwards the intent onto a worker
/// thread — it must not block the GUI thread (the kill chain's
/// graceful phase can wait seconds for the sink to exit).
pub struct SessionActions {
    /// "Kill All Processes": stop the managed ASHA sink session (the
    /// graceful SIGINT → grace → SIGTERM → SIGKILL chain) and KEEP it
    /// down — the supervisor's automatic respawn stays suspended
    /// until the Restart button clears it.
    pub kill_all: Arc<dyn Fn() + Send + Sync>,
    /// "Restart": clear the suspension and start a FRESH sink session
    /// (the spawn path replaces any live session first).
    pub restart: Arc<dyn Fn() + Send + Sync>,
    /// The reconnect-RSSI scale's write-back: called (off the GUI
    /// thread, from a worker) with the slider's current value the
    /// moment the user releases it. `None` (a headless/no-session
    /// build) leaves the scale display-only, exactly as before.
    pub set_reconnect_rssi: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    /// Explicit orderly shutdown ("Quit ASHA Manager"): the window
    /// close itself keeps the background session alive (reopen with a
    /// second invocation); this affordance ends the backend cleanly.
    pub quit: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// First-run setup actions wired to the application (real backend
/// calls; the GUI thread only forwards intent). All callbacks are
/// cheap/non-blocking: backend work runs on application workers.
pub struct SetupActions {
    pub open_setup: Arc<dyn Fn() + Send + Sync>,
    pub close_setup: Arc<dyn Fn() + Send + Sync>,
    pub start_discovery: Arc<dyn Fn() + Send + Sync>,
    pub stop_discovery: Arc<dyn Fn() + Send + Sync>,
    pub retry_discovery: Arc<dyn Fn() + Send + Sync>,
    pub diagnostics: Arc<dyn Fn() + Send + Sync>,
    pub set_role: Arc<dyn Fn(String, SetupRole) + Send + Sync>,
    pub review_save: Arc<dyn Fn() + Send + Sync>,
    pub confirm_save: Arc<dyn Fn() + Send + Sync>,
    pub cancel_confirm: Arc<dyn Fn() + Send + Sync>,
}

/// One candidate row as shown by the live setup page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SetupCandidateSnapshot {
    pub mac: String,
    pub display_name: String,
    pub details: String,
    pub role: String,
}

/// The live setup/empty-state widgets' observable state (tests and
/// accessibility tooling).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SetupSnapshot {
    pub heading: String,
    pub instructions: Vec<String>,
    pub discovery_status: String,
    pub adapter_message: Option<String>,
    pub empty_hint: Option<String>,
    pub candidates: Vec<SetupCandidateSnapshot>,
    pub confirm_prompt: Option<String>,
    pub confirm_lines: Option<String>,
    pub status_message: Option<String>,
    pub diagnostics_text: Option<String>,
    pub buttons: Vec<String>,
    pub busy: bool,
}

/// The C++ `DeviceWidget::PendingEvent` port: rapid slider bursts
/// coalesce — the first change after an idle window applies
/// immediately, later changes replace the pending write and apply
/// ONCE after the window elapses. GUI-thread only.
struct PendingEvent {
    /// A timeout is already scheduled.
    pending: std::cell::Cell<bool>,
    /// The last EMIT time (ms), the window's origin.
    previous_ms: std::cell::Cell<u64>,
    /// The coalesced write (the newest one wins).
    event: RefCell<Option<Box<dyn FnOnce()>>>,
}

thread_local! {
    /// The throttle clock's origin (CLOCK_MONOTONIC, like the C++
    /// `NowTicks`).
    static CLOCK_ORIGIN: Instant = Instant::now();
}

fn now_ms() -> u64 {
    CLOCK_ORIGIN.with(|origin| origin.elapsed().as_millis() as u64)
}

impl PendingEvent {
    fn new() -> Self {
        PendingEvent {
            pending: std::cell::Cell::new(false),
            previous_ms: std::cell::Cell::new(0),
            event: RefCell::new(None),
        }
    }

    /// The C++ `PendingEvent::Post`: run `f` now when the window has
    /// been idle, otherwise coalesce it behind the pending timeout.
    fn post(this: &Rc<Self>, throttle_ms: u64, f: Box<dyn FnOnce()>) {
        let now = now_ms();
        // A newer post supersedes the unsent pending one.
        *this.event.borrow_mut() = None;
        let since_previous = now.saturating_sub(this.previous_ms.get());
        if since_previous > throttle_ms {
            f();
            this.previous_ms.set(now);
            return;
        }
        *this.event.borrow_mut() = Some(f);
        if this.pending.get() {
            return; // an Emit is already scheduled; it takes the newest event
        }
        this.pending.set(true);
        let remaining = throttle_ms.saturating_sub(since_previous);
        let this = Rc::clone(this);
        glib::timeout_add_local_once(Duration::from_millis(remaining), move || {
            this.emit();
        });
    }

    /// The C++ `PendingEvent::Emit`: the coalesced write fires.
    fn emit(&self) {
        self.pending.set(false);
        if let Some(f) = self.event.borrow_mut().take() {
            f();
        }
        self.previous_ms.set(now_ms());
    }
}

/// The PYTHON design's latency block, appended to the original
/// window when `GTK.SHOW_LATENCY_CONTROLS` is on (resolved from the
/// same `GTK.LATENCY_*` / `GTK.*_BUTTON_*` settings the legacy
/// window uses).
#[derive(Debug, Clone)]
pub struct LatencyBlock {
    /// Heading above the two spin buttons.
    pub heading: String,
    /// Spin range (milliseconds).
    pub min: i64,
    pub max: i64,
    pub step: i64,
    /// The Apply button's label.
    pub apply_label: String,
    /// The Reset button's label.
    pub reset_label: String,
    /// The Reset button's tooltip.
    pub reset_tooltip: String,
}

impl LatencyBlock {
    /// Resolve the block from the configuration resolver (the legacy
    /// window's settings; the validation lives in `GuiSettings`).
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let get = |key: &str, hint: TypeHint| resolver.get(key, hint, None, None, None);
        LatencyBlock {
            heading: get("GTK.LATENCY_HEADING", TypeHint::Str)
                .as_str()
                .unwrap_or("Audio Combiner")
                .to_owned(),
            min: get("GTK.LATENCY_MIN", TypeHint::Int).as_i64().unwrap_or(0),
            max: get("GTK.LATENCY_MAX", TypeHint::Int)
                .as_i64()
                .unwrap_or(500),
            step: get("GTK.LATENCY_STEP", TypeHint::Int)
                .as_i64()
                .unwrap_or(1)
                .max(1),
            apply_label: get("GTK.APPLY_BUTTON_LABEL", TypeHint::Str)
                .as_str()
                .unwrap_or("Apply")
                .to_owned(),
            reset_label: get("GTK.RESET_BUTTON_LABEL", TypeHint::Str)
                .as_str()
                .unwrap_or("Reset")
                .to_owned(),
            reset_tooltip: get("GTK.RESET_BUTTON_TOOLTIP", TypeHint::Str)
                .as_str()
                .unwrap_or("")
                .to_owned(),
        }
    }
}

/// The latency actions, wired to the application's existing latency
/// services (the same path the legacy window's Apply/Reset use).
pub struct LatencyActions {
    /// The live `(lat1, lat2)`.
    pub get: Arc<dyn Fn() -> (i64, i64) + Send + Sync>,
    /// Apply a pair; `false` means the consumer refused (the controls
    /// restore the live values).
    pub apply: Arc<dyn Fn(i64, i64) -> bool + Send + Sync>,
    /// The configured `(AUDIO.LAT1, AUDIO.LAT2)` defaults.
    pub defaults: Arc<dyn Fn() -> (i64, i64) + Send + Sync>,
}

/// The Audio Combiner section's write channels (the application
/// provides them; every callback runs OFF the GTK thread — the
/// buttons only forward the intent, the workers do the backend I/O).
/// All of them are LIVE operations: no application restart is
/// involved.
pub struct CombinerActions {
    /// A side's channel selection (LEFT / RIGHT / BOTH — the
    /// duplication happens at the branch's capture stage).
    pub set_channel: Arc<dyn Fn(VolumeSide, asha_core::channel::ChannelMode) + Send + Sync>,
    /// The combiner section itself on/off (hides the section, stops
    /// the combining safely).
    pub set_enabled: Arc<dyn Fn(bool) + Send + Sync>,
    /// Automatic latency adjustment on/off (the PL engine).
    pub set_auto_latency: Arc<dyn Fn(bool) + Send + Sync>,
    /// A side's OUTPUT DEVICE pick (the dropdown): retargets that
    /// side's loopback at the chosen sink — live, through the
    /// established monitor reconcile.
    pub set_target: Arc<dyn Fn(VolumeSide, String) + Send + Sync>,
    /// Save the current per-side device picks to the CONFIG FILE —
    /// unconditionally, whatever the persistence settings say.
    pub save_targets: Arc<dyn Fn() + Send + Sync>,
}

/// The combiner section's interactive widgets (for the in-place
/// refresh; their handlers are guarded by `UPDATE_LOCK`).
struct CombinerLive {
    enable: gtk::CheckButton,
    auto: gtk::CheckButton,
    /// Per-side OUTPUT DEVICE dropdowns (the live sink list; the
    /// selection retargets that side's loopback). Items and selection
    /// update IN PLACE — the list is rebuilt only when the sink set
    /// actually changes.
    dropdown1: gtk::DropDown,
    dropdown2: gtk::DropDown,
    /// The save result line ("Saved to config" / the failure).
    save_status: gtk::Label,
    /// The sharing-topology status line (active vs configured counts,
    /// the pending marker, the activation error) — updated IN PLACE.
    status: gtk::Label,
    /// The channel-selection persistence status (saved / save failed
    /// / save pending) — updated IN PLACE.
    channel_status: gtk::Label,
    /// The LATENCY settings + the status lines — the widgets that
    /// belong to a RUNNING combiner (it needs those latency
    /// settings). They hide when the combiner is disabled (an
    /// in-place visibility flip, never a rebuild).
    latency_widgets: Vec<gtk::Widget>,
}

struct Shared {
    /// The window title (the app resolves `GTK.WINDOW_TITLE`; the
    /// default is the C++ reference's "ASHA Devices").
    title: String,
    /// The window/Alt-Tab icon name (the bundled
    /// hearing-accessibility logo, resolved at window build).
    icon_name: String,
    /// Re-feeds the window model on every (re)open — runs on the
    /// CALLING thread, never inside the GUI thread.
    feed: Arc<dyn Fn() -> OriginalWindowModel + Send + Sync>,
    /// The latency block + actions when `GTK.SHOW_LATENCY_CONTROLS`
    /// is on; `None` keeps the window the pure C++ volume design.
    combiner: Option<CombinerActions>,
    latency: Option<(LatencyBlock, LatencyActions)>,
    /// The slider write channels (see `OriginalHostConfig::volume`).
    volume: Option<VolumeActions>,
    /// The slider-burst coalescing window (ms).
    volume_throttle_ms: u64,
    /// The process-control buttons' write channels (Kill All /
    /// Restart); `None` keeps the row out of the window.
    session: Option<SessionActions>,
    /// First-run setup write channels; `None` keeps setup out of the
    /// window (management grid only).
    setup: Option<SetupActions>,
    /// The window's minimum width (the v2 natural-sizing floor;
    /// `GTK.WINDOW_MIN_WIDTH`, 360 by default).
    window_min_width: i32,
    /// The requested opening width (`GTK.WINDOW_WIDTH`; `-1` uses
    /// the measured natural width). Clamped to the width floor.
    window_width: i32,
    /// The requested opening height (`GTK.WINDOW_HEIGHT`; `-1` uses
    /// the measured natural height). Clamped to the content minimum.
    window_height: i32,
    /// Whether the microphone row may render at all
    /// (`GTK.SHOW_MICROPHONE`, the config kill-switch — a device's
    /// `mic_supported` GATT signal must ALSO hold).
    show_microphone: bool,
    /// Set when the window has actually mapped (the map signal), so
    /// `open` reports an honest success. Set again when the GUI
    /// thread ends, so waiters never hang.
    mapped: EventFlag,
    /// The window is currently visible (false after a user close).
    visible: AtomicBool,
    running: AtomicBool,
    stop_requested: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// The original-design window host configuration.
pub struct OriginalHostConfig {
    /// The window title.
    pub title: String,
    /// The window/Alt-Tab icon name (the bundled hearing-accessibility
    /// logo, `asha-manager`; resolved through the system icon theme
    /// with a bundled-assets search-path fallback).
    pub icon_name: String,
    /// The window's minimum width (`GTK.WINDOW_MIN_WIDTH`; the
    /// default-size floor under natural −1×−1 sizing).
    pub window_min_width: i32,
    /// Requested opening width (`GTK.WINDOW_WIDTH`; `-1` = measured
    /// natural width). Clamped to the width floor.
    pub window_width: i32,
    /// Requested opening height (`GTK.WINDOW_HEIGHT`; `-1` = measured
    /// natural height). Clamped to the content minimum.
    pub window_height: i32,
    /// Whether the microphone row may render at all
    /// (`GTK.SHOW_MICROPHONE`, true by default — the per-device
    /// `mic_supported` GATT signal gates it further).
    pub show_microphone: bool,
    /// The window-model feeder (the app feeds it from the
    /// device-lifecycle registry).
    pub model_feed: Arc<dyn Fn() -> OriginalWindowModel + Send + Sync>,
    /// The combiner section's write channels; `Some` compiles the
    /// section into the window (its VISIBILITY then follows the
    /// model's `combiner_enabled` — the live toggle rebuilds without a
    /// restart).
    pub combiner: Option<CombinerActions>,
    /// `Some((block, actions))` appends the Python design's latency
    /// block to the SAME window; `None` (the default) keeps the
    /// window the C++ volume design only.
    pub latency: Option<(LatencyBlock, LatencyActions)>,
    /// The slider write channels; `None` (the default) keeps the
    /// sliders display-only (a host without a writer).
    pub volume: Option<VolumeActions>,
    /// The slider-burst coalescing window (ms) — the app resolves
    /// `GTK.ORIGINAL_VOLUME_THROTTLE_MS` (500 by default).
    pub volume_throttle_ms: u64,
    /// The process-control buttons (Kill All Processes / Restart);
    /// `None` (the default) keeps the row out of the window (a host
    /// without process control).
    pub session: Option<SessionActions>,
    /// First-run setup actions; `None` keeps the pure management grid
    /// (a host without setup wiring).
    pub setup: Option<SetupActions>,
}

/// The original-design window host. `Clone`-cheap; every method is
/// thread-safe.
#[derive(Clone)]
pub struct OriginalHost {
    shared: Arc<Shared>,
}

impl Default for OriginalHost {
    fn default() -> Self {
        Self::new(OriginalHostConfig {
            title: "ASHA Manager".to_owned(),
            icon_name: crate::icon::ICON_NAME.to_owned(),
            window_min_width: 360,
            window_width: -1,
            window_height: -1,
            show_microphone: true,
            model_feed: Arc::new(OriginalWindowModel::default),
            combiner: None,
            latency: None,
            volume: None,
            volume_throttle_ms: 500,
            session: None,
            setup: None,
        })
    }
}

impl OriginalHost {
    /// Create the host. No GTK call happens until
    /// [`open`](Self::open) (a headless build never initializes GTK).
    pub fn new(config: OriginalHostConfig) -> Self {
        Self {
            shared: Arc::new(Shared {
                title: config.title,
                icon_name: config.icon_name,
                window_min_width: config.window_min_width,
                window_width: config.window_width,
                window_height: config.window_height,
                show_microphone: config.show_microphone,
                feed: config.model_feed,
                combiner: config.combiner,
                latency: config.latency,
                volume: config.volume,
                volume_throttle_ms: config.volume_throttle_ms,
                session: config.session,
                setup: config.setup,
                mapped: EventFlag::new(),
                visible: AtomicBool::new(false),
                running: AtomicBool::new(false),
                stop_requested: AtomicBool::new(false),
                thread: Mutex::new(None),
            }),
        }
    }

    /// Whether the latency block is compiled into this window (the
    /// `GTK.SHOW_LATENCY_CONTROLS` resolution at construction).
    pub fn latency_controls_visible(&self) -> bool {
        self.shared.latency.is_some()
    }

    /// Set a slider's value programmatically — the automation path
    /// (and the tests): routes through the SAME value-changed signal
    /// a user drag takes, so the write throttling applies too. A
    /// no-op when the GUI thread is not running or the window has no
    /// write channel.
    pub fn set_volume(&self, side: VolumeSide, control: VolumeControl, value: i64) {
        if !self.shared.running.load(Ordering::SeqCst) {
            return;
        }
        glib::idle_add_once(move || {
            SLIDERS.with(|sliders| {
                for (slider_side, stream, mic) in sliders.borrow().iter() {
                    if *slider_side != side {
                        continue;
                    }
                    match control {
                        VolumeControl::Stream => stream.set_value(value.clamp(-128, 0) as f64),
                        VolumeControl::Microphone => mic.set_value(value.clamp(0, 255) as f64),
                    }
                }
            });
        });
    }

    /// Open (or reopen) the window with a freshly fed model: spawn
    /// the GUI thread on the first call, and on later calls present
    /// the existing window with refreshed content. Returns whether
    /// the window is up — the FIRST open waits for the actual MAP,
    /// the honest "the window is really shown" signal.
    pub fn open(&self) -> bool {
        if self.shared.stop_requested.load(Ordering::SeqCst) {
            return false;
        }
        let model = (self.shared.feed)();
        let spawned = {
            let mut thread = self.shared.thread.lock_recover();
            let alive = thread.as_ref().is_some_and(|t| !t.is_finished());
            if alive {
                false
            } else if GTK_THREAD_STARTED.swap(true, Ordering::SeqCst) {
                tracing::error!(
                    "the original-design GTK thread has already run and ended; GTK \
                     cannot be re-initialized in this process (the window stays closed)"
                );
                false
            } else {
                self.shared.mapped.clear();
                self.shared.stop_requested.store(false, Ordering::SeqCst);
                let shared = Arc::clone(&self.shared);
                let first_model = model.clone();
                match std::thread::Builder::new()
                    .name("gtk-ui-original".to_owned())
                    .spawn(move || gtk_main(shared, first_model))
                {
                    Ok(handle) => {
                        *thread = Some(handle);
                        true
                    }
                    Err(e) => {
                        GTK_THREAD_STARTED.store(false, Ordering::SeqCst);
                        tracing::error!("could not spawn the original GTK UI thread: {e}");
                        false
                    }
                }
            }
        };
        if !spawned && !self.shared.running.load(Ordering::SeqCst) {
            return false;
        }
        if !spawned {
            // The window already exists: refresh its content on the
            // GUI thread and present it (the reopen path).
            post(&self.shared, model, true);
        }
        // Wait (without holding the thread lock) for the window to be
        // up: the map flag on first open, the visible flag on reopens.
        let deadline = Instant::now() + OPEN_TIMEOUT;
        while Instant::now() < deadline && !self.shared.stop_requested.load(Ordering::SeqCst) {
            if self.shared.visible.load(Ordering::SeqCst) {
                return true;
            }
            if spawned {
                if self.shared.mapped.wait_timeout(POLL_SLICE) {
                    // The map fired; give the loop one slice to apply
                    // the visibility bookkeeping before reporting.
                    std::thread::sleep(POLL_SLICE);
                    return self.shared.visible.load(Ordering::SeqCst);
                }
            } else {
                std::thread::sleep(POLL_SLICE);
            }
        }
        false
    }

    /// Push a fresh model into the LIVE window: the device widgets'
    /// labels and slider positions re-build on the GUI thread (the
    /// same `post` path a reopen takes). The C++ equivalent was the
    /// `SetDeviceAdded/Updated/RemovedCallback` → `UpdateDevice`
    /// chain: the Rust port kept the model but never pushed updates —
    /// this is that missing half. A no-op when the GUI thread is not
    /// running or the window was closed (the next `open` re-feeds);
    /// never blocks the caller (the model crosses to the GUI thread
    /// through a glib idle).
    pub fn refresh(&self, model: OriginalWindowModel) {
        if self.shared.running.load(Ordering::SeqCst) {
            post(&self.shared, model, false);
        }
    }

    /// Read the live window's widget state (the sliders' values, the
    /// device labels' texts, whether the scales draw their numerical
    /// value): the verification path for the slider INITIALIZATION
    /// and the model refresh. `None` when the GUI thread is not
    /// running or the read did not complete in time.
    pub fn snapshot_sliders(&self) -> Option<SliderSnapshot> {
        if !self.shared.running.load(Ordering::SeqCst) {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        glib::idle_add_once(move || {
            let snapshot = SliderSnapshot {
                sink_name: SINK_NAME_LABEL
                    .with(|l| l.borrow().clone().map(|l| l.label().to_string()))
                    .unwrap_or_default(),
                left: device_widget_state(VolumeSide::Left),
                right: device_widget_state(VolumeSide::Right),
                chan1: channel_button_state(VolumeSide::Left),
                chan2: channel_button_state(VolumeSide::Right),
                combiner_enabled: COMBINER_WIDGETS
                    .with(|w| w.borrow().as_ref().map(|live| live.enable.is_active())),
                combiner_status: COMBINER_WIDGETS.with(|w| {
                    w.borrow()
                        .as_ref()
                        .map(|live| live.status.label().to_string())
                }),
                channel_status: COMBINER_WIDGETS.with(|w| {
                    w.borrow()
                        .as_ref()
                        .map(|live| live.channel_status.label().to_string())
                }),
                latency_visible: COMBINER_WIDGETS.with(|w| {
                    w.borrow().as_ref().map(|live| {
                        live.latency_widgets
                            .first()
                            .is_some_and(|widget| widget.is_visible())
                    })
                }),
                // The v2 gated body: the LAST entries of the same
                // flip list (the save row, both per-side rows and the
                // devices label were appended after the latency
                // widgets) — the disabled-combiner "no dead
                // controls" verification.
                combiner_body_visible: COMBINER_WIDGETS.with(|w| {
                    w.borrow().as_ref().map(|live| {
                        live.latency_widgets
                            .last()
                            .is_some_and(|widget| widget.is_visible())
                    })
                }),
                target_items: if COMBINER_WIDGETS.with(|w| w.borrow().is_some()) {
                    Some(
                        TARGET_LIST.with(|tl| tl.borrow().iter().map(|(n, _)| n.clone()).collect()),
                    )
                } else {
                    None
                },
                target_selected: COMBINER_WIDGETS.with(|w| {
                    w.borrow().as_ref().map(|live| {
                        let pick = |dd: &gtk::DropDown| {
                            let pos = dd.selected() as usize;
                            TARGET_LIST.with(|tl| tl.borrow().get(pos).map(|(n, _)| n.clone()))
                        };
                        (pick(&live.dropdown1), pick(&live.dropdown2))
                    })
                }),
                target_save_status: COMBINER_WIDGETS.with(|w| {
                    w.borrow()
                        .as_ref()
                        .map(|live| live.save_status.label().to_string())
                }),
                route_probe_notice: ROUTE_PROBE_LABEL.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|label| label.is_visible())
                        .map(|label| label.label().to_string())
                }),
                rebuild_count: BUILD_COUNT.load(Ordering::SeqCst),
            };
            let _ = tx.send(snapshot);
        });
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    /// Read the live setup/empty-state widgets (None when the window
    /// is not open, the GUI thread is stopped, or the management grid
    /// is currently showing).
    pub fn setup_snapshot(&self) -> Option<SetupSnapshot> {
        if !self.shared.running.load(Ordering::SeqCst) {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        glib::idle_add_once(move || {
            let active = SETUP_ACTIVE.with(|a| a.get());
            if !active {
                let _ = tx.send(None);
                return;
            }
            let mut snap = SetupSnapshot {
                heading: SETUP_HEADING
                    .with(|l| l.borrow().as_ref().map(|l| l.label().to_string()))
                    .unwrap_or_default(),
                instructions: SETUP_INSTRUCTIONS.with(|list| {
                    list.borrow()
                        .iter()
                        .map(|l| l.label().to_string())
                        .collect()
                }),
                discovery_status: SETUP_DISCOVERY_STATUS
                    .with(|l| l.borrow().as_ref().map(|l| l.label().to_string()))
                    .unwrap_or_default(),
                adapter_message: SETUP_ADAPTER_LABEL.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|l| l.is_visible())
                        .map(|l| l.label().to_string())
                }),
                empty_hint: SETUP_EMPTY_HINT.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|l| l.is_visible())
                        .map(|l| l.label().to_string())
                }),
                confirm_prompt: SETUP_CONFIRM_PROMPT.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|l| l.is_visible())
                        .map(|l| l.label().to_string())
                }),
                confirm_lines: SETUP_CONFIRM_LINES.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|l| l.is_visible())
                        .map(|l| l.label().to_string())
                }),
                status_message: SETUP_STATUS_MESSAGE.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|l| l.is_visible())
                        .map(|l| l.label().to_string())
                }),
                diagnostics_text: SETUP_DIAGNOSTICS.with(|l| {
                    l.borrow()
                        .as_ref()
                        .filter(|l| l.is_visible())
                        .map(|l| l.label().to_string())
                }),
                buttons: SETUP_BUTTONS
                    .with(|b| b.borrow().iter().map(|(label, _)| label.clone()).collect()),
                busy: SETUP_BUSY.with(|b| b.get()),
                candidates: Vec::new(),
            };
            snap.candidates = SETUP_ROWS.with(|rows| {
                rows.borrow()
                    .iter()
                    .map(|row| SetupCandidateSnapshot {
                        mac: row.mac.clone(),
                        display_name: row.name.label().to_string(),
                        details: row.details.label().to_string(),
                        role: SetupRole::from_index(row.role.selected() as usize)
                            .label()
                            .to_owned(),
                    })
                    .collect()
            });
            let _ = tx.send(Some(snap));
        });
        rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
    }

    /// Activate a setup-page button by its label (real widget signal).
    pub fn setup_click(&self, label: &str) -> bool {
        if !self.shared.running.load(Ordering::SeqCst) {
            return false;
        }
        let label = label.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        glib::idle_add_once(move || {
            let clicked = SETUP_BUTTONS.with(|buttons| {
                buttons
                    .borrow()
                    .iter()
                    .find(|(text, _)| *text == label)
                    .map(|(_, button)| {
                        button.emit_clicked();
                        true
                    })
                    .unwrap_or(false)
            });
            let _ = tx.send(clicked);
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
    }

    /// Select a role for one candidate in the live setup page (routes
    /// through the real dropdown signal).
    pub fn setup_select_role(&self, mac: &str, role: SetupRole) -> bool {
        if !self.shared.running.load(Ordering::SeqCst) {
            return false;
        }
        let mac = mac.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        glib::idle_add_once(move || {
            let selected = SETUP_ROWS.with(|rows| {
                rows.borrow()
                    .iter()
                    .find(|r| r.mac == mac)
                    .map(|row| {
                        row.role.set_selected(role.index());
                        true
                    })
                    .unwrap_or(false)
            });
            let _ = tx.send(selected);
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
    }

    /// Push a freshly FED model into the live window: the application's
    /// device-event refresh path — the feeder re-reads the registry
    /// on the CALLING thread, then the build happens on the GUI thread.
    pub fn refresh_from_feed(&self) {
        if self.shared.running.load(Ordering::SeqCst) {
            let model = (self.shared.feed)();
            post(&self.shared, model, false);
        }
    }

    /// Whether the window is currently visible.
    pub fn is_open(&self) -> bool {
        self.shared.visible.load(Ordering::SeqCst)
    }

    /// Close the window from the application side (the same path a
    /// user close takes: the window is destroyed; the GUI thread and
    /// the backend keep running, and a later `open` rebuilds it).
    pub fn close(&self) {
        if self.shared.running.load(Ordering::SeqCst) {
            self.shared.visible.store(false, Ordering::SeqCst);
            glib::idle_add_once(destroy_tracked_window);
        }
    }

    /// Tear the window down and stop the GUI thread (app shutdown).
    /// Safe when the GUI never started.
    pub fn destroy(&self) {
        self.shared.stop_requested.store(true, Ordering::SeqCst);
        self.shared.mapped.set(); // wake any open() waiter
        if self.shared.running.load(Ordering::SeqCst) {
            glib::idle_add_once(|| {
                LOOP.with(|l| {
                    if let Some(loop_) = &*l.borrow() {
                        loop_.quit();
                    }
                });
            });
        }
        let handle = self.shared.thread.lock_recover().take();
        if let Some(handle) = handle {
            let deadline = Instant::now() + JOIN_TIMEOUT;
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(POLL_SLICE);
            }
            if !handle.is_finished() {
                tracing::warn!("the original-design GUI thread did not join in time");
            }
        }
    }
}
