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

use asha_core::state::EventFlag;
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use super::{OriginalDeviceModel, OriginalWindowModel};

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
    static STRUCTURE: RefCell<Option<(bool, bool, bool)>> = const { RefCell::new(None) };
    /// The combiner section's channel toggle packs (side → the three
    /// LEFT/RIGHT/BOTH buttons), for the inspection snapshot.
    static CHANNEL_BUTTONS: RefCell<Vec<(VolumeSide, [gtk::ToggleButton; 3])>> =
        const { RefCell::new(Vec::new()) };
    /// The live device labels (side → name/battery/rssi) and the
    /// sink-name row, for the inspection snapshot below.
    static DEVICE_LABELS: RefCell<Vec<(VolumeSide, [gtk::Label; 3])>> =
        const { RefCell::new(Vec::new()) };
    static SINK_NAME_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    /// The route probe's degradation notice label (system volume
    /// mode): shown only while a genuine route-probe failure is
    /// current, updated in place by a refresh.
    static ROUTE_PROBE_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
    /// The GUI thread's main loop (quit at destroy).
    static LOOP: RefCell<Option<glib::MainLoop>> = const { RefCell::new(None) };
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
            model_feed: Arc::new(OriginalWindowModel::default),
            combiner: None,
            latency: None,
            volume: None,
            volume_throttle_ms: 500,
            session: None,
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
                feed: config.model_feed,
                combiner: config.combiner,
                latency: config.latency,
                volume: config.volume,
                volume_throttle_ms: config.volume_throttle_ms,
                session: config.session,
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
            let mut thread = self.shared.thread.lock().unwrap();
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
                *thread = Some(
                    std::thread::Builder::new()
                        .name("gtk-ui-original".to_owned())
                        .spawn(move || gtk_main(shared, first_model))
                        .expect("spawn gtk-ui-original"),
                );
                true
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
        let handle = self.shared.thread.lock().unwrap().take();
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

/// The GUI thread body: initializes GTK, builds the window, runs the
/// main loop until `destroy`, then clears every flag a waiter could
/// block on.
fn gtk_main(shared: Arc<Shared>, model: OriginalWindowModel) {
    if gtk4::init().is_err() {
        shared.mapped.set(); // wake the waiter (the failure path)
        return;
    }
    shared.running.store(true, Ordering::SeqCst);
    present_new_window(&shared, &model);
    let loop_ = glib::MainLoop::new(None, false);
    LOOP.with(|l| *l.borrow_mut() = Some(loop_.clone()));
    loop_.run();
    // The loop ended (destroy): a thread body must never leave the
    // flags stuck.
    destroy_tracked_window();
    LOOP.with(|l| *l.borrow_mut() = None);
    shared.visible.store(false, Ordering::SeqCst);
    shared.running.store(false, Ordering::SeqCst);
    shared.mapped.set(); // wake any remaining waiter
}

/// Destroy the tracked window and untrack it (GUI thread only —
/// the deferred half of a user or application close). A bare drop of
/// the wrapper does not guarantee the X window is destroyed; GTK's
/// explicit `destroy` does.
fn destroy_tracked_window() {
    UI.with(|ui| {
        if let Some(w) = ui.borrow_mut().take() {
            w.destroy();
        }
    });
    SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    SPIN1.with(|s| *s.borrow_mut() = None);
    SPIN2.with(|s| *s.borrow_mut() = None);
    CHANNEL_BUTTONS.with(|buttons| buttons.borrow_mut().clear());
    COMBINER_WIDGETS.with(|w| *w.borrow_mut() = None);
    DROPDOWN1.with(|d| *d.borrow_mut() = None);
    DROPDOWN2.with(|d| *d.borrow_mut() = None);
    TARGET_LIST.with(|tl| tl.borrow_mut().clear());
    DEVICES_LABEL.with(|l| *l.borrow_mut() = None);
    HISYNC_LABEL.with(|l| *l.borrow_mut() = None);
    RSSI_SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    STRUCTURE.with(|s| *s.borrow_mut() = None);
    DEVICE_LABELS.with(|labels| labels.borrow_mut().clear());
    SINK_NAME_LABEL.with(|l| *l.borrow_mut() = None);
    ROUTE_PROBE_LABEL.with(|l| *l.borrow_mut() = None);
}

/// Build a fresh window with `model`, wire its signals, track it and
/// present it (GUI thread only).
fn present_new_window(shared: &Arc<Shared>, model: &OriginalWindowModel) {
    let window = build_window(
        &shared.title,
        model,
        shared.combiner.as_ref(),
        shared.latency.as_ref(),
        shared.volume.as_ref(),
        shared.volume_throttle_ms,
        shared.session.as_ref(),
    );
    {
        let shared = Arc::clone(shared);
        window.connect_map(move |_| {
            shared.mapped.set();
            shared.visible.store(true, Ordering::SeqCst);
        });
    }
    {
        // The deliberate divergence from the C++ (which owned the
        // pipelines): a user close DESTROYS the window and stops
        // nothing. The drop itself is deferred to an idle so the
        // close-request emission is not destroyed reentrantly.
        window.connect_close_request(move |_| {
            glib::idle_add_once(destroy_tracked_window);
            glib::Propagation::Stop
        });
    }
    window.present();
    UI.with(|ui| {
        *ui.borrow_mut() = Some(Rc::new(window));
    });
}

/// Update the LIVE window's tracked widgets from `model` WITHOUT
/// rebuilding the grid — under `UPDATE_LOCK`, so the programmatic
/// `set_value`/`set_active` calls never fire a write (only a user
/// gesture does). This is the path that keeps the horizontal sliders
/// draggable across the telemetry refreshes a volume write itself
/// triggers.
/// The grid-build counter (the rebuild detector for the tests and the
/// in-place path's proof: ordinary status updates never bump it).
static BUILD_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn update_window_in_place(model: &OriginalWindowModel) {
    UPDATE_LOCK.store(true, Ordering::Relaxed);
    // The sink-name row (the C++ three states).
    SINK_NAME_LABEL.with(|l| {
        if let Some(label) = l.borrow().as_ref() {
            let text = if model.sink_name.is_empty() {
                if model.device_seen {
                    ""
                } else {
                    "No device found"
                }
            } else {
                &model.sink_name
            };
            label.set_text(text);
        }
    });
    HISYNC_LABEL.with(|l| {
        if let Some(label) = l.borrow().as_ref() {
            label.set_text(
                &model
                    .hisync
                    .map(|h| format!("0x{h:016x}"))
                    .unwrap_or_default(),
            );
        }
    });
    RSSI_SLIDERS.with(|sliders| {
        if let Some(scale) = sliders.borrow().first() {
            scale.set_value(model.reconnect_rssi.unwrap_or(-127) as f64);
        }
    });
    // The combiner section's per-side output-device dropdowns: the
    // items rebuild only when the sink SET changed; the selection
    // follows the side's EFFECTIVE target (the unresolved target
    // clears the selection).
    refresh_dropdowns(model);
    // The device columns (name/battery/rssi, per side).
    DEVICE_LABELS.with(|labels| {
        for (side, [name, battery, rssi]) in labels.borrow().iter() {
            let device = match side {
                VolumeSide::Left => &model.left,
                VolumeSide::Right => &model.right,
            };
            name.set_text(&device.alias);
            battery.set_text(
                &device
                    .battery
                    .map(|b| format!("{b}%"))
                    .unwrap_or_else(|| "—".to_owned()),
            );
            rssi.set_text(
                &device
                    .rssi
                    .map(|r| format!("{r} dB"))
                    .unwrap_or_else(|| "—".to_owned()),
            );
        }
    });
    // The per-device stream/microphone scales.
    SLIDERS.with(|sliders| {
        for (side, stream, mic) in sliders.borrow().iter() {
            let device = match side {
                VolumeSide::Left => &model.left,
                VolumeSide::Right => &model.right,
            };
            if let Some(v) = device.stream_volume {
                stream.set_value(v.clamp(-128, 0) as f64);
            }
            if let Some(v) = device.mic_volume {
                mic.set_value(v.clamp(0, 255) as f64);
            }
        }
    });
    // The combiner section's spins, packs, toggles and device row.
    SPIN1.with(|s| {
        if let Some(sp) = s.borrow().as_ref() {
            sp.set_value(model.lat1 as f64);
        }
    });
    SPIN2.with(|s| {
        if let Some(sp) = s.borrow().as_ref() {
            sp.set_value(model.lat2 as f64);
        }
    });
    CHANNEL_BUTTONS.with(|buttons| {
        for (side, [left, right, both]) in buttons.borrow().iter() {
            let mode = match side {
                VolumeSide::Left => model.chan1,
                VolumeSide::Right => model.chan2,
            };
            let want = match mode {
                asha_core::channel::ChannelMode::LeftOnly => left,
                asha_core::channel::ChannelMode::RightOnly => right,
                asha_core::channel::ChannelMode::Both => both,
            };
            // Only touch the pack when it actually differs (a
            // same-state set_active would still shuffle the group).
            if !want.is_active() {
                want.set_active(true);
            }
        }
    });
    COMBINER_WIDGETS.with(|w| {
        if let Some(live) = w.borrow().as_ref() {
            if live.enable.is_active() != model.combiner_enabled {
                live.enable.set_active(model.combiner_enabled);
            }
            if live.auto.is_active() != model.auto_latency_enabled {
                live.auto.set_active(model.auto_latency_enabled);
            }
            // The target-save result line.
            live.save_status
                .set_text(model.target_save_status.as_deref().unwrap_or(""));
            // The status lines: a label text swap, never a rebuild —
            // the sliders stay draggable mid-refresh.
            live.status.set_text(&topology_status_text(model));
            live.channel_status.set_text(&channel_status_text(model));
            // The latency settings + status lines belong to a RUNNING
            // combiner: an in-place visibility flip follows the
            // runtime enabled state (the channel packs, the sharing
            // controls and the devices row stay reachable — the user
            // turns the combiner back on without a restart).
            for widget in &live.latency_widgets {
                widget.set_visible(model.combiner_enabled);
            }
        }
    });
    DEVICES_LABEL.with(|l| {
        if let Some(label) = l.borrow().as_ref() {
            label.set_text(&if model.devices.is_empty() {
                "No devices connected".to_owned()
            } else {
                format!("Devices: {}", model.devices.join(", "))
            });
        }
    });
    // The route probe's degradation notice: a label text/visibility
    // swap, never a rebuild. `None` HIDES the notice (a healthy
    // probe — or an expected absent default sink — never shows one).
    ROUTE_PROBE_LABEL.with(|l| {
        if let Some(label) = l.borrow().as_ref() {
            match &model.route_probe_diagnostic {
                Some(text) => {
                    label.set_text(text);
                    label.set_visible(true);
                }
                None => label.set_visible(false),
            }
        }
    });
    UPDATE_LOCK.store(false, Ordering::Relaxed);
}

/// (Re)present the window on the GUI thread with fresh content: a
/// LIVE window whose STRUCTURE is unchanged is updated IN PLACE (no
/// widget is destroyed — the sliders stay draggable mid-refresh); a
/// structural change rebuilds the grid; a CLOSED window is BUILT
/// FRESH (the reopen path). Dropped when the GUI thread is not
/// running.
fn post(shared: &Arc<Shared>, model: OriginalWindowModel, reopen: bool) {
    if !shared.running.load(Ordering::SeqCst) {
        return;
    }
    let shared = Arc::clone(shared);
    // The structural fingerprint of THIS refresh: an unchanged
    // fingerprint updates in place; a change rebuilds.
    let fingerprint = (
        shared.combiner.is_some(),
        shared.volume.is_some(),
        shared.latency.is_some(),
    );
    glib::idle_add_once(move || {
        let live = UI.with(|ui| ui.borrow().clone());
        match live {
            Some(w) => {
                let same_structure =
                    STRUCTURE.with(|s| s.borrow().map(|cur| cur == fingerprint).unwrap_or(false));
                if same_structure {
                    update_window_in_place(&model);
                } else {
                    w.set_child(Some(&build_grid(
                        &model,
                        shared.combiner.as_ref(),
                        shared.latency.as_ref(),
                        shared.volume.as_ref(),
                        shared.volume_throttle_ms,
                        shared.session.as_ref(),
                    )));
                }
                // No present() here: a visible window repaints on its
                // own, and presenting on every refresh races a user
                // close (the destroy's idle may re-map after the
                // window is gone). present() belongs to open().
            }
            // A refresh against a DESTROYED window is dropped: the
            // user's close must stick (a telemetry refresh must never
            // resurrect the window — the reopen belongs to open()).
            None if !reopen => {}
            None => present_new_window(&shared, &model),
        }
    });
}

/// Build the window (title, default size, the model's grid).
/// The AUDIO COMBINER + AUDIO DELAY section — the restored PYTHON
/// design (`gtk_manager.py :: _create_window`'s block: the latency
/// heading, the two spin buttons, Apply/Reset) integrated ABOVE the
/// volume controls and extended with the shared-device controls, the
/// per-device LEFT / RIGHT / BOTH channel selection and the automatic
/// latency toggle. Everything here is LIVE: the write channels run
/// off the GTK thread, and no operation restarts the application.
/// The combiner section's per-side row label: the DEVICE'S own alias
/// (the model's left/right name — "Left Aid", not a generic "Device
/// 1"), falling back to the side's name while no device is there.
/// The sharing-topology status text: the ACTIVE count (what the
/// backend materialized) vs the CONFIGURED one, the pending marker
/// while they differ, and the last activation error. Ordinary status
/// changes update this label in place — never a grid rebuild.
fn topology_status_text(model: &OriginalWindowModel) -> String {
    let mut text = format!(
        "Active sharing count: {}\nConfigured sharing count: {}",
        model.active_sharing_count, model.sharing_count
    );
    // The pending marker shows whenever the counts differ — derived
    // from the displayed values themselves (the field is the
    // application's explicit in-flight marker on top).
    if model.sharing_topology_pending || model.active_sharing_count != model.sharing_count {
        text.push_str("\nRestart/recovery required to apply");
    }
    if let Some(error) = &model.topology_error {
        text.push('\n');
        text.push_str(error);
    }
    text
}

/// The channel-selection persistence status: an error when the
/// runtime change applied but the save failed (Apply retries), the
/// pending marker while a save is owed, and the quiet "saved" state
/// only once the pair genuinely is in the file.
fn channel_status_text(model: &OriginalWindowModel) -> String {
    if let Some(error) = &model.channel_save_error {
        return format!("Channel change applied but not saved: {error} (Apply retries the save)");
    }
    if model.channel_saved {
        "Channel selections saved".to_owned()
    } else {
        "Channel save pending".to_owned()
    }
}

/// Refresh BOTH output-device dropdowns IN PLACE: the item list is
/// rebuilt (on BOTH dropdowns — they share the list, so the change
/// decision must not be consumed by the first) only when the sink set
/// changed; then each side's selection follows its effective target
/// (an unresolvable target clears the selection).
fn refresh_dropdowns(model: &OriginalWindowModel) {
    let changed = TARGET_LIST.with(|tl| {
        let mut list = tl.borrow_mut();
        if *list != model.output_devices {
            *list = model.output_devices.clone();
            true
        } else {
            false
        }
    });
    if changed {
        let strings = device_display(&model.output_devices);
        let refs: Vec<&str> = strings.iter().map(|s| s.as_str()).collect();
        let list = gtk::StringList::new(&refs);
        DROPDOWN1.with(|d| {
            if let Some(dd) = d.borrow().as_ref() {
                dd.set_model(Some(&list));
            }
        });
        DROPDOWN2.with(|d| {
            if let Some(dd) = d.borrow().as_ref() {
                dd.set_model(Some(&list));
            }
        });
    }
    set_dropdown_selection(&DROPDOWN1, model.target1.as_deref(), &model.output_devices);
    set_dropdown_selection(&DROPDOWN2, model.target2.as_deref(), &model.output_devices);
}

/// One side's selection: the effective target's position, or the
/// cleared selection when it is not in the live list.
fn set_dropdown_selection(
    dropdown: &'static std::thread::LocalKey<RefCell<Option<gtk::DropDown>>>,
    want: Option<&str>,
    items: &[(String, String)],
) {
    dropdown.with(|d| {
        if let Some(dd) = d.borrow().as_ref() {
            // Only a target that IS in the live list drives the
            // display. GTK's DropDown cannot DESELECT on a non-empty
            // list (set_selected(INVALID) is refused), so an
            // unresolvable target keeps the last shown selection —
            // the topology status line carries the unresolved truth.
            if let Some(p) = want.and_then(|w| items.iter().position(|(n, _)| n == w)) {
                let sel = p as u32;
                if dd.selected() != sel {
                    dd.set_selected(sel);
                }
            }
        }
    });
}

/// The dropdown's item text for a sink: the description with the
/// raw name in tow (the pick resolves the NAME; the label is for the
/// human).
fn device_display(items: &[(String, String)]) -> Vec<String> {
    items
        .iter()
        .map(|(name, label)| {
            if label.is_empty() || label == name {
                name.clone()
            } else {
                format!("{label} — {name}")
            }
        })
        .collect()
}

fn combiner_section(
    model: &OriginalWindowModel,
    combiner: Option<&CombinerActions>,
    latency: Option<&(LatencyBlock, LatencyActions)>,
) -> gtk::Box {
    use asha_core::channel::ChannelMode;

    let spacing = 6;
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, spacing);
    // The section sizes like the latency block: every row and the
    // section itself expand to the window's full width (spanning both
    // grid columns), so the controls line up with the rows below
    // instead of huddling at the left.
    box_.set_hexpand(true);

    // --- heading + the combiner enable toggle ------------------
    let header = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    header.set_hexpand(true);
    let heading = gtk::Label::new(Some(
        latency
            .map(|(block, _)| block.heading.as_str())
            .unwrap_or("Audio Combiner and Audio Delay"),
    ));
    heading.set_hexpand(true);
    heading.set_halign(gtk::Align::Start);
    header.append(&heading);
    let enable = gtk::CheckButton::new();
    enable.set_label(Some("Enabled"));
    // The toggle reflects the LIVE combiner state (the model): a
    // disabled combiner keeps the section reachable — the user can
    // turn it back on without a restart.
    enable.set_active(model.combiner_enabled);
    if let Some(actions) = combiner {
        let set_enabled = Arc::clone(&actions.set_enabled);
        enable.connect_toggled(move |btn| {
            // A programmatic refresh never writes (UPDATE_LOCK); a
            // user toggle flips the backend state and the model
            // refresh follows.
            if UPDATE_LOCK.load(Ordering::Relaxed) {
                return;
            }
            set_enabled(btn.is_active());
        });
    }
    header.append(&enable);
    box_.append(&header);

    TARGET_LIST.with(|tl| *tl.borrow_mut() = model.output_devices.clone());

    // --- save the picked devices to the configuration -------------
    // The write is UNCONDITIONAL: whatever the persistence settings
    // say, an explicit Save lands in the config file.
    let save_row = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    save_row.set_hexpand(true);
    let save = gtk::Button::new();
    save.set_label("Save output devices");
    save.set_tooltip_text(Some(
        "writes this side's device picks to the configuration file \
         (AUDIO.TARGET1 / AUDIO.TARGET2), regardless of the persistence settings",
    ));
    if let Some(actions) = combiner {
        let save_targets = Arc::clone(&actions.save_targets);
        save.connect_clicked(move |_| {
            if UPDATE_LOCK.load(Ordering::Relaxed) {
                return;
            }
            save_targets();
        });
    }
    save_row.append(&save);
    let save_status = gtk::Label::new(None);
    save_status.set_hexpand(true);
    save_status.set_halign(gtk::Align::Start);
    save_status.set_text(model.target_save_status.as_deref().unwrap_or(""));
    save_row.append(&save_status);
    box_.append(&save_row);

    // --- per-side channel selection + latency -------------------
    // "three buttons next to each of two lat button": each side's
    // latency spin carries its LEFT / RIGHT / BOTH pack. Exactly one
    // mode is active per side (the toggle group).
    for (side, (_mode, lat)) in [
        (VolumeSide::Left, (model.chan1, model.lat1)),
        (VolumeSide::Right, (model.chan2, model.lat2)),
    ] {
        let row_ = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        row_.set_hexpand(true);
        // The side's OUTPUT DEVICE pick: a dropdown over the live sink
        // list (the user chooses what this side's loopback feeds). The
        // old fixed alias label is gone — the choice is the user's,
        // and it retargets the side live.
        let strings = device_display(&model.output_devices);
        let refs: Vec<&str> = strings.iter().map(|s| s.as_str()).collect();
        let list = gtk::StringList::new(&refs);
        let dropdown = gtk::DropDown::new(Some(list), None::<gtk::Expression>);
        dropdown.set_hexpand(true);
        dropdown.set_tooltip_text(Some(
            "the output device this side's loopback feeds (a pick retargets it live)",
        ));
        let current = match side {
            VolumeSide::Left => model.target1.as_deref(),
            VolumeSide::Right => model.target2.as_deref(),
        };
        if let Some(want) = current {
            if let Some(pos) = model
                .output_devices
                .iter()
                .position(|(name, _)| name == want)
            {
                dropdown.set_selected(pos as u32);
            }
        }
        if let Some(actions) = combiner {
            let set_target = Arc::clone(&actions.set_target);
            dropdown.connect_selected_notify(move |dd| {
                // A programmatic refresh never writes (UPDATE_LOCK);
                // a user pick retargets the side's loopback.
                if UPDATE_LOCK.load(Ordering::Relaxed) {
                    return;
                }
                let pos = dd.selected() as usize;
                TARGET_LIST.with(|tl| {
                    if let Some((name, _)) = tl.borrow().get(pos) {
                        set_target(side, name.clone());
                    }
                });
            });
        }
        row_.append(&dropdown);
        match side {
            VolumeSide::Left => DROPDOWN1.with(|d| *d.borrow_mut() = Some(dropdown.clone())),
            VolumeSide::Right => DROPDOWN2.with(|d| *d.borrow_mut() = Some(dropdown.clone())),
        }

        let group = gtk::ToggleButton::new();
        let buttons: Vec<(gtk::ToggleButton, ChannelMode)> = [
            ChannelMode::LeftOnly,
            ChannelMode::RightOnly,
            ChannelMode::Both,
        ]
        .into_iter()
        .map(|mode| {
            let btn = gtk::ToggleButton::new();
            let label = mode.as_str().to_uppercase();
            btn.set_label(label.as_str());
            btn.set_group(Some(&group));
            btn.set_active(
                mode == (match side {
                    VolumeSide::Left => model.chan1,
                    VolumeSide::Right => model.chan2,
                }),
            );
            (btn, mode)
        })
        .collect();
        if let Some(actions) = combiner {
            for (btn, mode) in buttons.iter() {
                let set_channel = Arc::clone(&actions.set_channel);
                let btn = btn.clone();
                let mode = *mode;
                btn.connect_toggled(move |b| {
                    // Only a USER activation fires a write; the
                    // initial state was set before the connection and
                    // an in-place refresh is guarded by UPDATE_LOCK.
                    if b.is_active() && !UPDATE_LOCK.load(Ordering::Relaxed) {
                        set_channel(side, mode);
                    }
                });
            }
        }
        CHANNEL_BUTTONS.with(|tracked| {
            let mut pack: [gtk::ToggleButton; 3] = [group.clone(), group.clone(), group.clone()];
            for (i, (btn, _)) in buttons.iter().enumerate() {
                pack[i] = btn.clone();
            }
            tracked.borrow_mut().push((side, pack));
        });
        for (btn, _) in &buttons {
            row_.append(btn);
        }

        // The side's latency spin (the PYTHON design's spin1/spin2,
        // placed with the channel pack per the requirement).
        let (min, max, step) = latency
            .map(|(block, _)| (block.min as f64, block.max as f64, block.step as f64))
            .unwrap_or((0.0, 500.0, 1.0));
        let spin = gtk::SpinButton::with_range(min, max, step);
        spin.set_value(lat as f64);
        spin.set_hexpand(true);
        row_.append(&spin);
        // The current value, live (the spin shows its own value; keep
        // the side's spin tracked for Apply).
        match side {
            VolumeSide::Left => SPIN1.with(|s| *s.borrow_mut() = Some(spin.clone())),
            VolumeSide::Right => SPIN2.with(|s| *s.borrow_mut() = Some(spin)),
        }
        box_.append(&row_);
    }

    // --- Apply / Reset (the PYTHON design's buttons) ------------
    // ALWAYS present in the combiner section (the section is the
    // combined-output + audio-delay UI; without an Apply row the
    // latency spins would be display-only). When no latency actions
    // are configured the buttons stay visible but insensitive.
    // Enter (and KP_Enter) applies from anywhere in the section.
    // The latency settings hide when the combiner is disabled (the
    // combiner needs them; without it they are meaningless).
    let mut latency_widgets: Vec<gtk::Widget> = Vec::new();
    SPIN1.with(|s| {
        if let Some(sp) = s.borrow().as_ref() {
            sp.set_visible(model.combiner_enabled);
            latency_widgets.push(sp.clone().upcast());
        }
    });
    SPIN2.with(|s| {
        if let Some(sp) = s.borrow().as_ref() {
            sp.set_visible(model.combiner_enabled);
            latency_widgets.push(sp.clone().upcast());
        }
    });
    {
        let apply_row = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        apply_row.set_hexpand(true);
        let apply = gtk::Button::new();
        apply.set_label(
            latency
                .map(|(block, _)| block.apply_label.as_str())
                .unwrap_or("Apply"),
        );
        let reset = gtk::Button::new();
        reset.set_label(
            latency
                .map(|(block, _)| block.reset_label.as_str())
                .unwrap_or("Reset"),
        );
        if let Some((block, actions)) = latency {
            reset.set_tooltip_text(Some(block.reset_tooltip.as_str()));
            let get = Arc::clone(&actions.get);
            let apply_fn = Arc::clone(&actions.apply);
            // ONE apply closure shared by the button, the key
            // controller below and Enter: read the live spins, apply,
            // and restore the LIVE values on refusal (the Python's
            // "Latency controls not applied" path).
            let apply_from_spins = Arc::new(move || {
                let (lat1, lat2) = current_spin_values();
                if !apply_fn(lat1, lat2) {
                    let (live1, live2) = get();
                    set_spin_values(live1, live2);
                }
            });
            let on_apply = Arc::clone(&apply_from_spins);
            apply.connect_clicked(move |_| on_apply());
            // Enter ( keypad too) applies — the same handler the
            // button takes, so the two paths cannot diverge.
            let on_enter = Arc::clone(&apply_from_spins);
            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(move |_, key, _, modifier| {
                if (key == gtk::gdk::Key::Return || key == gtk::gdk::Key::KP_Enter)
                    && modifier.is_empty()
                {
                    on_enter();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            box_.add_controller(keys);
            let get = Arc::clone(&actions.get);
            let apply_fn = Arc::clone(&actions.apply);
            let defaults = Arc::clone(&actions.defaults);
            reset.connect_clicked(move |_| {
                let (d1, d2) = defaults();
                set_spin_values(d1, d2);
                if !apply_fn(d1, d2) {
                    let (live1, live2) = get();
                    set_spin_values(live1, live2);
                }
            });
        } else {
            apply.set_sensitive(false);
            reset.set_sensitive(false);
            apply.set_tooltip_text(Some("no latency actions configured"));
        }
        apply_row.append(&apply);
        apply_row.append(&reset);
        apply_row.set_visible(model.combiner_enabled);
        latency_widgets.push(apply_row.clone().upcast());
        box_.append(&apply_row);
    }

    // --- the status lines (in-place updated; never a rebuild) ----
    // The sharing topology: the ACTIVE count the backend actually
    // materialized vs the CONFIGURED one, the pending marker while
    // they differ, and the activation error.
    let topology_status = gtk::Label::new(Some(&topology_status_text(model)));
    topology_status.set_visible(model.combiner_enabled);
    latency_widgets.push(topology_status.clone().upcast());
    topology_status.set_hexpand(true);
    topology_status.set_halign(gtk::Align::Start);
    topology_status.set_valign(gtk::Align::Start);
    topology_status.set_xalign(0.0);
    topology_status.set_wrap(true);
    // The channel selections' persistence state (saved / save
    // failed / save pending).
    let channel_status = gtk::Label::new(Some(&channel_status_text(model)));
    channel_status.set_visible(model.combiner_enabled);
    latency_widgets.push(channel_status.clone().upcast());
    channel_status.set_hexpand(true);
    channel_status.set_halign(gtk::Align::Start);
    channel_status.set_xalign(0.0);
    channel_status.set_wrap(true);

    // --- automatic latency + the device list --------------------
    let auto_row = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    let auto = gtk::CheckButton::new();
    auto.set_label(Some("Automatic latency adjustment"));
    auto.set_active(model.auto_latency_enabled);
    auto_row.set_visible(model.combiner_enabled);
    latency_widgets.push(auto_row.clone().upcast());
    // (tracked for the in-place refresh; the handlers are
    // UPDATE_LOCK-guarded so a refresh never writes)
    COMBINER_WIDGETS.with(|w| {
        *w.borrow_mut() = Some(CombinerLive {
            enable: enable.clone(),
            auto: auto.clone(),
            dropdown1: DROPDOWN1.with(|d| d.borrow().clone().expect("side-1 dropdown")),
            dropdown2: DROPDOWN2.with(|d| d.borrow().clone().expect("side-2 dropdown")),
            save_status: save_status.clone(),
            status: topology_status.clone(),
            channel_status: channel_status.clone(),
            latency_widgets,
        })
    });
    if let Some(actions) = combiner {
        let set_auto = Arc::clone(&actions.set_auto_latency);
        auto.connect_toggled(move |btn| {
            if UPDATE_LOCK.load(Ordering::Relaxed) {
                return;
            }
            set_auto(btn.is_active());
        });
    }
    auto_row.append(&auto);
    box_.append(&auto_row);
    box_.append(&topology_status);
    box_.append(&channel_status);

    let devices = gtk::Label::new(Some(&if model.devices.is_empty() {
        "No devices connected".to_owned()
    } else {
        format!("Devices: {}", model.devices.join(", "))
    }));
    DEVICES_LABEL.with(|l| *l.borrow_mut() = Some(devices.clone()));
    devices.set_halign(gtk::Align::Start);
    box_.append(&devices);

    box_
}

/// The current (lat1, lat2) the section's spins show (GUI thread).
fn current_spin_values() -> (i64, i64) {
    (
        SPIN1.with(|s| s.borrow().as_ref().map(|sp| sp.value() as i64).unwrap_or(0)),
        SPIN2.with(|s| s.borrow().as_ref().map(|sp| sp.value() as i64).unwrap_or(0)),
    )
}

/// Set the section's spin values (GUI thread).
fn set_spin_values(lat1: i64, lat2: i64) {
    SPIN1.with(|s| {
        if let Some(sp) = s.borrow().as_ref() {
            sp.set_value(lat1 as f64);
        }
    });
    SPIN2.with(|s| {
        if let Some(sp) = s.borrow().as_ref() {
            sp.set_value(lat2 as f64);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn build_window(
    title: &str,
    model: &OriginalWindowModel,
    combiner: Option<&CombinerActions>,
    latency: Option<&(LatencyBlock, LatencyActions)>,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
    session: Option<&SessionActions>,
) -> gtk::Window {
    let window = gtk::Window::new();
    window.set_title(Some(title));
    // The C++ sets a 320 width request; the height follows the
    // content (the combiner section, the latency block and the
    // process-control row add rows).
    let rows: i32 = i32::from(combiner.is_some()) * 7
        + i32::from(combiner.is_none() && latency.is_some()) * 3
        + i32::from(session.is_some()) * 2;
    window.set_default_size(320, 330 + rows * 34);
    window.set_child(Some(&build_grid(
        model,
        combiner,
        latency,
        volume,
        volume_throttle_ms,
        session,
    )));
    window
}

/// The `MainWindow.cxx` grid: the sink-name title (spanning both
/// columns), the "Id:" + HiSync line, the "Reconnect Rssi" scale,
/// the FIXED left/right device grids — and, when the latency block
/// is configured, the Python design's latency rows below them
/// (volume and latency in ONE window). The process-control row (Kill
/// All Processes / Restart) closes the window when its actions are
/// provided.
fn build_grid(
    model: &OriginalWindowModel,
    combiner: Option<&CombinerActions>,
    latency: Option<&(LatencyBlock, LatencyActions)>,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
    session: Option<&SessionActions>,
) -> gtk::Grid {
    BUILD_COUNT.fetch_add(1, Ordering::SeqCst);
    // A fresh build replaces the tracked sliders (the automation
    // path must never touch a destroyed window's scales).
    SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    CHANNEL_BUTTONS.with(|buttons| buttons.borrow_mut().clear());
    SPIN1.with(|s| *s.borrow_mut() = None);
    SPIN2.with(|s| *s.borrow_mut() = None);
    let layout = gtk::Grid::new();
    layout.set_column_spacing(6);
    layout.set_row_spacing(6);
    let mut row = 0;

    // Rows 0..n: the AUDIO COMBINER + AUDIO DELAY section (the
    // restored PYTHON design) ABOVE every volume control — present
    // whenever the combiner actions exist, INCLUDING while the
    // combiner is disabled: the "Enabled" toggle stays reachable so
    // the user can turn the combined output on/off on the go (a live
    // toggle, no restart, no section disappearance).
    if combiner.is_some() {
        let section = combiner_section(model, combiner, latency);
        layout.attach(&section, 0, row, 2, 1);
        row += 1;
    }

    // The sink-name title (the C++ m_pw_name, spanning both
    // columns). Three states, exactly the C++'s: "No device found"
    // while NO device was ever seen (the searching state), the
    // device's name while connected, and the CLEARED row after a
    // removal (`OnDeviceRemoved` set it to "") — distinct states,
    // never a misleading "No device found" while a device exists.
    let sink_name = gtk::Label::new(Some(if model.sink_name.is_empty() {
        if model.device_seen {
            ""
        } else {
            "No device found"
        }
    } else {
        &model.sink_name
    }));
    SINK_NAME_LABEL.with(|l| *l.borrow_mut() = Some(sink_name.clone()));
    sink_name.set_hexpand(true);
    layout.attach(&sink_name, 0, row, 2, 1);
    row += 1;

    // Row 1: "Id:" + the HiSync id in hex (the C++ "0x%016x").
    let hisync_label = right_aligned("Id:");
    layout.attach(&hisync_label, 0, row, 1, 1);
    let hisync = gtk::Label::new(Some(
        &model
            .hisync
            .map(|h| format!("0x{h:016x}"))
            .unwrap_or_default(),
    ));
    HISYNC_LABEL.with(|l| *l.borrow_mut() = Some(hisync.clone()));
    hisync.set_hexpand(true);
    layout.attach(&hisync, 1, row, 1, 1);
    row += 1;

    // Row 2: "Reconnect Rssi:" + the scale (-127..0, drawn value,
    // rounded to integers — the C++ row). The default is -127 (every
    // observable signal reconnects) — NOT 0, which reads as "never
    // reconnect" in the threshold's semantics; the C++ control
    // started at its range floor too. The scale WRITES through the
    // session action the moment the user releases it (the C++ row
    // was a dead control; the port keeps the write-back).
    let rssi_label = right_aligned("Reconnect Rssi:");
    layout.attach(&rssi_label, 0, row, 1, 1);
    let rssi = gtk::Scale::with_range(gtk::Orientation::Horizontal, -127.0, 0.0, 1.0);
    rssi.set_round_digits(0);
    rssi.set_draw_value(true);
    rssi.set_value_pos(gtk::PositionType::Right);
    rssi.set_value(model.reconnect_rssi.unwrap_or(-127) as f64);
    if let Some(write) = session.and_then(|actions| actions.set_reconnect_rssi.as_ref()) {
        let write = Arc::clone(write);
        // connect_value_changed (NOT only release): the scale's
        // step is one dB, so every detent is a deliberate stop;
        // the write path itself is off-thread and idempotent.
        rssi.connect_value_changed(move |scale| {
            let value = scale.value().round() as i64;
            let write = Arc::clone(&write);
            let _ = std::thread::Builder::new()
                .name("gui-rssi-write".to_owned())
                .spawn(move || write(value));
        });
    }
    RSSI_SLIDERS.with(|sliders| *sliders.borrow_mut() = vec![rssi.clone()]);
    rssi.set_hexpand(true);
    layout.attach(&rssi, 1, row, 1, 1);
    row += 1;

    // Row 3: the FIXED left/right device widgets (column 0/1).
    let left = device_grid(&model.left, VolumeSide::Left, volume, volume_throttle_ms);
    let right = device_grid(&model.right, VolumeSide::Right, volume, volume_throttle_ms);
    left.set_hexpand(true);
    right.set_hexpand(true);
    layout.attach(&left, 0, row, 1, 1);
    layout.attach(&right, 1, row, 1, 1);
    row += 1;

    // (The former Row 4 — the combined "Output:" slider — is GONE:
    // the slider had no observable effect on the audio path, and the
    // real volume controls the window offers — the per-device GATT
    // stream/microphone sliders — remain above. The physical output
    // level stays where it always was: the desktop's own volume
    // control.)

    // P2 — THE PER-OUTPUT VOLUME DIAGNOSTICS: one line per physical
    // output the strategy layer serves (identity, mechanism,
    // requested/confirmed values, published gain, pending operation,
    // failure/capability state). Rendered only when the diagnostics
    // exist (the model feed renders them from the controller's
    // output_report); the existing layout is untouched otherwise.
    if !model.output_volume_lines.is_empty() {
        let frame = gtk::Frame::new(Some("Output Volume"));
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.set_margin_start(8);
        list.set_margin_end(8);
        list.set_margin_top(4);
        list.set_margin_bottom(4);
        for line in &model.output_volume_lines {
            let label = gtk::Label::new(Some(line));
            label.set_halign(gtk::Align::Start);
            label.set_wrap(true);
            list.append(&label);
        }
        frame.set_child(Some(&list));
        frame.set_hexpand(true);
        layout.attach(&frame, 0, row, 2, 1);
        row += 1;
    }
    // The route probe's degradation notice (system volume mode): a
    // genuine route-probe failure the user must see. A dedicated
    // always-present label (kept in a thread-local for the in-place
    // refresh) — the notice appears and disappears with the probe's
    // health, an absent default sink never sets it, and the SAME
    // persistent failure does not stack repeats (the model carries
    // one notice, deduplicated at the source).
    {
        let notice = gtk::Label::new(None);
        notice.set_halign(gtk::Align::Start);
        notice.set_wrap(true);
        notice.set_visible(false);
        if let Some(text) = &model.route_probe_diagnostic {
            notice.set_text(text);
            notice.set_visible(true);
        }
        layout.attach(&notice, 0, row, 2, 1);
        row += 1;
        ROUTE_PROBE_LABEL.with(|l| *l.borrow_mut() = Some(notice));
    }
    // The standalone latency block (the Python design's) below the
    // devices — only when NO combiner section carries the latency
    // controls (the two would duplicate each other) and the block is
    // configured.
    if combiner.is_none() {
        if let Some((block, actions)) = latency {
            layout.attach(&latency_widget(block, actions), 0, row, 2, 1);
        }
    }
    // The process-control row: the power switch the desktop user
    // otherwise reaches for with a terminal. Kill All stops the
    // managed ASHA sink session and keeps it down (the supervisor's
    // automatic respawn is suspended — a plain kill would be undone
    // within one main-loop tick); Restart clears the suspension and
    // spawns a fresh session. The actions run OFF the GUI thread (the
    // app's closures own their worker); the buttons stay usable while
    // the kill chain waits for the process to exit.
    if let Some(actions) = session {
        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        separator.set_hexpand(true);
        layout.attach(&separator, 0, row, 2, 1);
        row += 1;
        let kill = gtk::Button::with_label("Kill All Processes");
        {
            let write = Arc::clone(&actions.kill_all);
            kill.connect_clicked(move |_| write());
        }
        let restart = gtk::Button::with_label("Restart");
        {
            let write = Arc::clone(&actions.restart);
            restart.connect_clicked(move |_| write());
        }
        kill.set_hexpand(true);
        restart.set_hexpand(true);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_hexpand(true);
        buttons.append(&kill);
        buttons.append(&restart);
        layout.attach(&buttons, 0, row, 2, 1);
    }
    // The structural fingerprint: a later refresh with the SAME
    // fingerprint updates the tracked widgets IN PLACE (a rebuild
    // mid-drag is what made the sliders undraggable); a change
    // (the combiner section toggling, the volume actions appearing)
    // rebuilds.
    STRUCTURE.with(|s| {
        *s.borrow_mut() = Some((combiner.is_some(), volume.is_some(), latency.is_some()))
    });
    layout
}

/// The Python design's latency block: the heading, the two spin
/// buttons, the Apply/Reset buttons (the same widgets, settings and
/// refusal-restore semantics the legacy window shows).
fn latency_widget(block: &LatencyBlock, actions: &LatencyActions) -> gtk::Box {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
    vbox.append(&gtk::Label::new(Some(&block.heading)));

    let spin1 = gtk::SpinButton::with_range(block.min as f64, block.max as f64, block.step as f64);
    let spin2 = gtk::SpinButton::with_range(block.min as f64, block.max as f64, block.step as f64);
    let (lat1, lat2) = (actions.get)();
    spin1.set_value(lat1 as f64);
    spin2.set_value(lat2 as f64);

    // Apply: a refusal restores the live values (the Python design's
    // semantics, ported through the legacy window).
    let apply = gtk::Button::with_label(&block.apply_label);
    {
        let spin1 = spin1.clone();
        let spin2 = spin2.clone();
        let on_apply = Arc::clone(&actions.apply);
        let get = Arc::clone(&actions.get);
        apply.connect_clicked(move |_| {
            let (a, b) = (spin1.value() as i64, spin2.value() as i64);
            if !on_apply(a, b) {
                let (l1, l2) = get();
                spin1.set_value(l1 as f64);
                spin2.set_value(l2 as f64);
            }
        });
    }
    // Reset: the configured defaults, applied (a refusal restores the
    // live values).
    let reset = gtk::Button::with_label(&block.reset_label);
    reset.set_tooltip_text(Some(&block.reset_tooltip));
    {
        let spin1 = spin1.clone();
        let spin2 = spin2.clone();
        let on_apply = Arc::clone(&actions.apply);
        let defaults = Arc::clone(&actions.defaults);
        let get = Arc::clone(&actions.get);
        reset.connect_clicked(move |_| {
            let (d1, d2) = defaults();
            spin1.set_value(d1 as f64);
            spin2.set_value(d2 as f64);
            if !on_apply(d1, d2) {
                let (l1, l2) = get();
                spin1.set_value(l1 as f64);
                spin2.set_value(l2 as f64);
            }
        });
    }
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    hbox.append(&apply);
    hbox.append(&reset);

    vbox.append(&spin1);
    vbox.append(&spin2);
    vbox.append(&hbox);
    vbox
}

/// A right-aligned label (the C++ `set_halign(Gtk::Align::END)`
/// label column).
fn right_aligned(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_halign(gtk::Align::End);
    label
}

/// One side's device grid (the C++ `DeviceWidget` port): the
/// Name/Battery/Rssi label rows and the HORIZONTAL stream-volume
/// (-128..0) and microphone-volume (0..255) scales. The scales
/// DISPLAY the fed values (there is no runtime stream-volume write
/// channel in this application — see the module docs); they stay
/// insensitive until a device reports a value.
fn device_grid(
    model: &OriginalDeviceModel,
    side: VolumeSide,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_column_spacing(4);
    grid.set_row_spacing(4);
    let mut row = 0;

    // "Name:" + the alias.
    let name_label = right_aligned("Name:");
    grid.attach(&name_label, 0, row, 1, 1);
    let name = gtk::Label::new(Some(&model.alias));
    name.set_hexpand(true);
    grid.attach(&name, 1, row, 1, 1);
    row += 1;

    // "Battery:" + percent. None is an EXPLICIT unavailable state
    // (the device does not expose `org.bluez.Battery1`), never an
    // unexplained empty field — and never a fabricated value.
    let battery_label = right_aligned("Battery:");
    grid.attach(&battery_label, 0, row, 1, 1);
    let battery = gtk::Label::new(Some(
        &model
            .battery
            .map(|b| format!("{b}%"))
            .unwrap_or_else(|| "—".to_owned()),
    ));
    battery.set_hexpand(true);
    grid.attach(&battery, 1, row, 1, 1);
    row += 1;

    // "Rssi:" + dB. None is an explicit unavailable state (BlueZ
    // has not observed an RSSI for this device — the C++ showed the
    // side's last known value the same way).
    let rssi_label = right_aligned("Rssi:");
    grid.attach(&rssi_label, 0, row, 1, 1);
    let rssi = gtk::Label::new(Some(
        &model
            .rssi
            .map(|r| format!("{r} dB"))
            .unwrap_or_else(|| "—".to_owned()),
    ));
    rssi.set_hexpand(true);
    grid.attach(&rssi, 1, row, 1, 1);
    row += 1;

    // "Volume:" + the HORIZONTAL stream-volume scale (-128..0,
    // integer-rounded, value drawn — the C++ `m_volume`). The model
    // value is set BEFORE the handler is connected, so a model
    // refresh never writes; a user drag (or the automation path)
    // throttles into the write channel.
    let volume_label = right_aligned("Volume:");
    grid.attach(&volume_label, 0, row, 1, 1);
    let volume_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, -128.0, 0.0, 1.0);
    volume_scale.set_round_digits(0);
    // The numerical value the slider stands at (the C++ drew the
    // reconnect-RSSI scale's value the same way): drawn ON the
    // scale, right of the fill, updating live while dragging — no
    // backend write is involved in the display itself.
    volume_scale.set_draw_value(true);
    volume_scale.set_value_pos(gtk::PositionType::Right);
    if let Some(v) = model.stream_volume {
        volume_scale.set_value(v as f64);
    }
    // The C++ scales are always interactive; a write whose side
    // resolves to no device is guarded in the actions (the C++
    // `if (m_side)`).
    volume_scale.set_sensitive(volume.is_some());
    volume_scale.set_hexpand(true);
    if let Some(actions) = volume {
        let throttle = Rc::new(PendingEvent::new());
        let write = Arc::clone(&actions.set_stream_volume);
        let scale = volume_scale.clone();
        volume_scale.connect_value_changed(move |_| {
            // A programmatic refresh never writes (see UPDATE_LOCK).
            if UPDATE_LOCK.load(Ordering::Relaxed) {
                return;
            }
            let value = scale.value() as i64;
            let write = Arc::clone(&write);
            PendingEvent::post(
                &throttle,
                volume_throttle_ms,
                Box::new(move || write(side, value)),
            );
        });
    }
    grid.attach(&volume_scale, 1, row, 1, 1);
    row += 1;

    // "Microphone:" + the HORIZONTAL microphone-volume scale
    // (0..255 — the C++ `m_microphone`), wired the same way.
    let mic_label = right_aligned("Microphone:");
    grid.attach(&mic_label, 0, row, 1, 1);
    let mic_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 255.0, 1.0);
    mic_scale.set_round_digits(0);
    mic_scale.set_draw_value(true);
    mic_scale.set_value_pos(gtk::PositionType::Right);
    if let Some(v) = model.mic_volume {
        mic_scale.set_value(v as f64);
    }
    mic_scale.set_sensitive(volume.is_some());
    mic_scale.set_hexpand(true);
    if let Some(actions) = volume {
        let throttle = Rc::new(PendingEvent::new());
        let write = Arc::clone(&actions.set_microphone_volume);
        let scale = mic_scale.clone();
        mic_scale.connect_value_changed(move |_| {
            // A programmatic refresh never writes (see UPDATE_LOCK).
            if UPDATE_LOCK.load(Ordering::Relaxed) {
                return;
            }
            let value = scale.value() as i64;
            let write = Arc::clone(&write);
            PendingEvent::post(
                &throttle,
                volume_throttle_ms,
                Box::new(move || write(side, value)),
            );
        });
    }
    grid.attach(&mic_scale, 1, row, 1, 1);

    // Track the pair for the automation path (cleared by the next
    // build or the window's destruction).
    SLIDERS.with(|sliders| sliders.borrow_mut().push((side, volume_scale, mic_scale)));
    // Track the label rows for the inspection snapshot (same
    // lifecycle as the sliders).
    DEVICE_LABELS.with(|labels| labels.borrow_mut().push((side, [name, battery, rssi])));

    grid
}
