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

thread_local! {
    /// The live window (destroyed on a user close; rebuilt fresh on
    /// every reopen — the same destroy/rebuild semantics the legacy
    /// host has, so a closed window is GONE from the X server).
    static UI: RefCell<Option<Rc<gtk::Window>>> = const { RefCell::new(None) };
    /// The window's volume/microphone sliders, for the
    /// `set_volume` automation path (rebuilt with every window; see
    /// `build_grid`).
    static SLIDERS: RefCell<Vec<(VolumeSide, gtk::Scale, gtk::Scale)>> = const { RefCell::new(Vec::new()) };
    /// The combined-output volume scales (not per-side): the
    /// automation path drives them like the device sliders.
    static OUTPUT_SLIDERS: RefCell<Vec<gtk::Scale>> = const { RefCell::new(Vec::new()) };
    /// The live device labels (side → name/battery/rssi) and the
    /// sink-name row, for the inspection snapshot below.
    static DEVICE_LABELS: RefCell<Vec<(VolumeSide, [gtk::Label; 3])>> =
        const { RefCell::new(Vec::new()) };
    static SINK_NAME_LABEL: RefCell<Option<gtk::Label>> = const { RefCell::new(None) };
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
/// sink-name row, both device widgets, and the output slider.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SliderSnapshot {
    /// The window's title row (the device name line).
    pub sink_name: String,
    /// The left column's device widget.
    pub left: DeviceWidgetState,
    /// The right column's device widget.
    pub right: DeviceWidgetState,
    /// The output slider's current value (0..100).
    pub output: i64,
    /// Whether the output slider draws its numerical value.
    pub output_draws_value: bool,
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
    /// The combined PHYSICAL output volume: `value` in 0..100 (the
    /// pactl percent level; the GATT domains above stay untouched).
    pub set_output_volume: Arc<dyn Fn(i64) + Send + Sync>,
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
                .unwrap_or("Latency Settings (ms)")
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

struct Shared {
    /// The window title (the app resolves `GTK.WINDOW_TITLE`; the
    /// default is the C++ reference's "ASHA Devices").
    title: String,
    /// Re-feeds the window model on every (re)open — runs on the
    /// CALLING thread, never inside the GUI thread.
    feed: Arc<dyn Fn() -> OriginalWindowModel + Send + Sync>,
    /// The latency block + actions when `GTK.SHOW_LATENCY_CONTROLS`
    /// is on; `None` keeps the window the pure C++ volume design.
    latency: Option<(LatencyBlock, LatencyActions)>,
    /// The slider write channels (see `OriginalHostConfig::volume`).
    volume: Option<VolumeActions>,
    /// The slider-burst coalescing window (ms).
    volume_throttle_ms: u64,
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
            title: "ASHA Devices".to_owned(),
            model_feed: Arc::new(OriginalWindowModel::default),
            latency: None,
            volume: None,
            volume_throttle_ms: 500,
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
                latency: config.latency,
                volume: config.volume,
                volume_throttle_ms: config.volume_throttle_ms,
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

    /// Set the combined OUTPUT volume programmatically — the
    /// automation path (and the tests): routes through the SAME
    /// value-changed signal a user drag takes, so the write
    /// throttling applies too. A no-op when the GUI thread is not
    /// running.
    pub fn set_output_volume(&self, value: i64) {
        if !self.shared.running.load(Ordering::SeqCst) {
            return;
        }
        glib::idle_add_once(move || {
            OUTPUT_SLIDERS.with(|sliders| {
                for scale in sliders.borrow().iter() {
                    scale.set_value(value.clamp(0, 100) as f64);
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
            post(&self.shared, model);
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
            post(&self.shared, model);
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
                output: OUTPUT_SLIDERS
                    .with(|s| s.borrow().first().map(|scale| scale.value() as i64))
                    .unwrap_or(0),
                output_draws_value: OUTPUT_SLIDERS
                    .with(|s| s.borrow().first().map(|scale| scale.draws_value()))
                    .unwrap_or(false),
            };
            let _ = tx.send(snapshot);
        });
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    /// Push a freshly FED model into the live window: the application's
    /// device-event refresh path — the feeder re-reads the registry
    /// (and the output controller's applied percent) on the CALLING
    /// thread, then the build happens on the GUI thread.
    pub fn refresh_from_feed(&self) {
        if self.shared.running.load(Ordering::SeqCst) {
            let model = (self.shared.feed)();
            post(&self.shared, model);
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
    OUTPUT_SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    DEVICE_LABELS.with(|labels| labels.borrow_mut().clear());
    SINK_NAME_LABEL.with(|l| *l.borrow_mut() = None);
}

/// Build a fresh window with `model`, wire its signals, track it and
/// present it (GUI thread only).
fn present_new_window(shared: &Arc<Shared>, model: &OriginalWindowModel) {
    let window = build_window(
        &shared.title,
        model,
        shared.latency.as_ref(),
        shared.volume.as_ref(),
        shared.volume_throttle_ms,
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

/// (Re)present the window on the GUI thread with fresh content: a
/// LIVE window is refreshed in place; a CLOSED one (destroyed) is
/// BUILT FRESH (the reopen path). Dropped when the GUI thread is not
/// running.
fn post(shared: &Arc<Shared>, model: OriginalWindowModel) {
    if !shared.running.load(Ordering::SeqCst) {
        return;
    }
    let shared = Arc::clone(shared);
    glib::idle_add_once(move || {
        let live = UI.with(|ui| ui.borrow().clone());
        match live {
            Some(w) => {
                w.set_child(Some(&build_grid(
                    &model,
                    shared.latency.as_ref(),
                    shared.volume.as_ref(),
                    shared.volume_throttle_ms,
                )));
                w.present();
            }
            None => present_new_window(&shared, &model),
        }
    });
}

/// Build the window (title, default size, the model's grid).
fn build_window(
    title: &str,
    model: &OriginalWindowModel,
    latency: Option<&(LatencyBlock, LatencyActions)>,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
) -> gtk::Window {
    let window = gtk::Window::new();
    window.set_title(Some(title));
    // The C++ sets a 320 width request; the height follows the
    // content (the latency block adds its rows).
    window.set_default_size(320, if latency.is_some() { 470 } else { 330 });
    window.set_child(Some(&build_grid(
        model,
        latency,
        volume,
        volume_throttle_ms,
    )));
    window
}

/// The `MainWindow.cxx` grid: the sink-name title (spanning both
/// columns), the "Id:" + HiSync line, the "Reconnect Rssi" scale,
/// the FIXED left/right device grids — and, when the latency block
/// is configured, the Python design's latency rows below them
/// (volume and latency in ONE window).
fn build_grid(
    model: &OriginalWindowModel,
    latency: Option<&(LatencyBlock, LatencyActions)>,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
) -> gtk::Grid {
    // A fresh build replaces the tracked sliders (the automation
    // path must never touch a destroyed window's scales).
    SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    OUTPUT_SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    let layout = gtk::Grid::new();
    layout.set_column_spacing(6);
    layout.set_row_spacing(6);
    let mut row = 0;

    // Row 0: the sink-name title (the C++ m_pw_name, spanning both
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
    hisync.set_hexpand(true);
    layout.attach(&hisync, 1, row, 1, 1);
    row += 1;

    // Row 2: "Reconnect Rssi:" + the scale (-127..0, drawn value,
    // rounded to integers — the C++ row).
    let rssi_label = right_aligned("Reconnect Rssi:");
    layout.attach(&rssi_label, 0, row, 1, 1);
    let rssi = gtk::Scale::with_range(gtk::Orientation::Horizontal, -127.0, 0.0, 1.0);
    rssi.set_round_digits(0);
    rssi.set_draw_value(true);
    rssi.set_value_pos(gtk::PositionType::Right);
    rssi.set_value(model.reconnect_rssi.unwrap_or(0) as f64);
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

    // Row 4: the COMBINED OUTPUT volume — one slider for both
    // physical outputs (the third volume domain: neither the GATT
    // stream nor the GATT microphone sliders above). Throttled with
    // the same PendingEvent coalescing the device sliders use; the
    // application's write runs off the GUI thread.
    let output_label = right_aligned("Output:");
    layout.attach(&output_label, 0, row, 1, 1);
    let output_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    output_scale.set_round_digits(0);
    output_scale.set_draw_value(true);
    output_scale.set_value_pos(gtk::PositionType::Right);
    output_scale.set_value(model.output_volume_percent.unwrap_or(100) as f64);
    output_scale.set_sensitive(volume.is_some());
    output_scale.set_hexpand(true);
    if let Some(actions) = volume {
        let throttle = Rc::new(PendingEvent::new());
        let write = Arc::clone(&actions.set_output_volume);
        let scale = output_scale.clone();
        output_scale.connect_value_changed(move |_| {
            let value = scale.value() as i64;
            let write = Arc::clone(&write);
            PendingEvent::post(
                &throttle,
                volume_throttle_ms,
                Box::new(move || write(value)),
            );
        });
    }
    OUTPUT_SLIDERS.with(|sliders| sliders.borrow_mut().push(output_scale.clone()));
    layout.attach(&output_scale, 1, row, 1, 1);
    row += 1;

    // The latency block (the Python design's), BELOW the devices in
    // the SAME window — only when configured.
    if let Some((block, actions)) = latency {
        layout.attach(&latency_widget(block, actions), 0, row, 2, 1);
    }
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
