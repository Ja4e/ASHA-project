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
//! `Microphone:` (0..255) scales. The stream-volume scale WRITES: a
//! pointer release commits through the application's runtime path
//! (the sink's `VOLUME` control command), and the slider repaints only
//! from the confirmed characteristic read-back. The microphone scale
//! remains display-only (no runtime write path exists for it).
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
    /// The GUI thread's main loop (quit at destroy).
    static LOOP: RefCell<Option<glib::MainLoop>> = const { RefCell::new(None) };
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

/// The runtime stream-volume write, wired to the application's
/// commit path (the sink's `VOLUME` control command + a characteristic
/// read-back). `commit` runs on the GTK thread and must only enqueue:
/// the write and its read-back happen on a worker, and the confirmed
/// value returns through a model refresh.
pub struct VolumeActions {
    /// Commit one stream-volume value for the device with this MAC. The
    /// value is already clamped to the ASHA range -128..=0.
    pub commit: Arc<dyn Fn(String, i8) + Send + Sync>,
    /// Commit one microphone-volume value (0..=255) for the device with
    /// this MAC.
    pub commit_microphone: Arc<dyn Fn(String, u8) + Send + Sync>,
    /// Commit the window-wide Reconnect Rssi threshold (-127..=0).
    pub commit_rssi: Arc<dyn Fn(i64) + Send + Sync>,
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
    /// The runtime volume commit path; `None` keeps the sliders
    /// display-only (a build without a sink control channel).
    volume: Option<VolumeActions>,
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
    /// The runtime stream-volume commit path; `None` (the default)
    /// keeps the volume scales display-only.
    pub volume: Option<VolumeActions>,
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

    /// Whether the window is currently visible.
    pub fn is_open(&self) -> bool {
        self.shared.visible.load(Ordering::SeqCst)
    }

    /// Re-feed the model and repaint the LIVE window in place (the
    /// confirmed-volume read-back path). A closed window is never
    /// reopened from here; only `open` does that.
    pub fn refresh(&self) {
        if !self.shared.visible.load(Ordering::SeqCst) {
            return;
        }
        let model = (self.shared.feed)();
        post(&self.shared, model);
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
}

/// Build a fresh window with `model`, wire its signals, track it and
/// present it (GUI thread only).
fn present_new_window(shared: &Arc<Shared>, model: &OriginalWindowModel) {
    let window = build_window(
        &shared.title,
        model,
        shared.latency.as_ref(),
        shared.volume.as_ref(),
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
) -> gtk::Window {
    let window = gtk::Window::new();
    window.set_title(Some(title));
    // The C++ sets a 320 width request; the height follows the
    // content (the latency block adds its rows).
    window.set_default_size(320, if latency.is_some() { 470 } else { 330 });
    window.set_child(Some(&build_grid(model, latency, volume)));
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
) -> gtk::Grid {
    let layout = gtk::Grid::new();
    layout.set_column_spacing(6);
    layout.set_row_spacing(6);
    let mut row = 0;

    // Row 0: the sink-name title (the C++ m_pw_name, spanning both
    // columns; "No device found" until a device reports).
    let sink_name = gtk::Label::new(Some(if model.sink_name.is_empty() {
        "No device found"
    } else {
        &model.sink_name
    }));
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
    rssi.set_value(model.reconnect_rssi.unwrap_or(0) as f64);
    rssi.set_sensitive(volume.is_some());
    if let Some(actions) = volume {
        let commit = Arc::clone(&actions.commit_rssi);
        wire_commit(&rssi, move |value| commit(value));
    }
    rssi.set_hexpand(true);
    layout.attach(&rssi, 1, row, 1, 1);
    row += 1;

    // Row 3: the FIXED left/right device widgets (column 0/1).
    let left = device_grid(&model.left, volume);
    let right = device_grid(&model.right, volume);
    left.set_hexpand(true);
    right.set_hexpand(true);
    layout.attach(&left, 0, row, 1, 1);
    layout.attach(&right, 1, row, 1, 1);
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
/// (-128..0) and microphone-volume (0..255) scales. The stream-volume
/// scale WRITES through the app's commit path when a MAC and a
/// [`VolumeActions`] are present; the microphone scale stays
/// display-only (no runtime write path exists for it).
fn device_grid(model: &OriginalDeviceModel, volume_actions: Option<&VolumeActions>) -> gtk::Grid {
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

    // "Battery:" + percent.
    let battery_label = right_aligned("Battery:");
    grid.attach(&battery_label, 0, row, 1, 1);
    let battery = gtk::Label::new(Some(
        &model.battery.map(|b| format!("{b}%")).unwrap_or_default(),
    ));
    battery.set_hexpand(true);
    grid.attach(&battery, 1, row, 1, 1);
    row += 1;

    // "Rssi:" + dB.
    let rssi_label = right_aligned("Rssi:");
    grid.attach(&rssi_label, 0, row, 1, 1);
    let rssi = gtk::Label::new(Some(
        &model.rssi.map(|r| format!("{r} dB")).unwrap_or_default(),
    ));
    rssi.set_hexpand(true);
    grid.attach(&rssi, 1, row, 1, 1);
    row += 1;

    // "Volume:" + the HORIZONTAL stream-volume scale (-128..0,
    // integer-rounded, value drawn — the C++ `m_volume`).
    let volume_label = right_aligned("Volume:");
    grid.attach(&volume_label, 0, row, 1, 1);
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, -128.0, 0.0, 1.0);
    volume.set_round_digits(0);
    volume.set_draw_value(true);
    if let Some(v) = model.stream_volume {
        volume.set_value(v as f64);
    }
    let writable = model.stream_volume.is_some() && model.mac.is_some() && volume_actions.is_some();
    volume.set_sensitive(writable);
    if let (Some(mac), Some(actions)) = (model.mac.as_ref(), volume_actions) {
        wire_volume_commit(&volume, mac.clone(), actions);
    }
    volume.set_hexpand(true);
    grid.attach(&volume, 1, row, 1, 1);
    row += 1;

    // "Microphone:" + the HORIZONTAL microphone-volume scale
    // (0..255 — the C++ `m_microphone`).
    let mic_label = right_aligned("Microphone:");
    grid.attach(&mic_label, 0, row, 1, 1);
    let mic = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 255.0, 1.0);
    mic.set_round_digits(0);
    mic.set_draw_value(true);
    if let Some(v) = model.mic_volume {
        mic.set_value(v as f64);
    }
    let mic_writable = model.mic_volume.is_some() && model.mac.is_some() && volume_actions.is_some();
    mic.set_sensitive(mic_writable);
    if let (Some(mac), Some(actions)) = (model.mac.as_ref(), volume_actions) {
        let commit = Arc::clone(&actions.commit_microphone);
        let mac = mac.clone();
        wire_commit(&mic, move |value| {
            commit(mac.clone(), (value.clamp(0, 255)) as u8)
        });
    }
    mic.set_hexpand(true);
    grid.attach(&mic, 1, row, 1, 1);

    grid
}

/// Wire one stream-volume scale to the commit path.
fn wire_volume_commit(scale: &gtk::Scale, mac: String, actions: &VolumeActions) {
    let commit = Arc::clone(&actions.commit);
    wire_commit(scale, move |value| {
        commit(mac.clone(), (value.clamp(-128, 0)) as i8)
    });
}

/// Wire a scale to the commit path. The commit point is POINTER
/// RELEASE (one write per drag); a keyboard or programmatic change
/// falls back to a short debounce so arrows and Page Up/Down still
/// commit. The slider value is only a REQUEST — the app's read-back
/// repaints the confirmed value.
fn wire_commit(scale: &gtk::Scale, on_commit: impl Fn(i64) + 'static) {
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let on_commit = Rc::new(on_commit);

    // Keyboard / non-pointer changes: coalesce and commit after 400 ms.
    {
        let pending = Rc::clone(&pending);
        let on_commit = Rc::clone(&on_commit);
        let scale = scale.clone();
        scale.connect_value_changed(move |s| {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            let value = s.value().round() as i64;
            let on_commit = Rc::clone(&on_commit);
            let id = glib::timeout_add_local_once(Duration::from_millis(400), move || {
                on_commit(value);
            });
            *pending.borrow_mut() = Some(id);
        });
    }

    // Pointer release: cancel the debounce and commit immediately.
    {
        let pending = Rc::clone(&pending);
        let on_commit = Rc::clone(&on_commit);
        let scale_for_release = scale.clone();
        let gesture = gtk::GestureClick::new();
        gesture.set_button(1);
        gesture.connect_released(move |_, _, _, _| {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            on_commit(scale_for_release.value().round() as i64);
        });
        scale.add_controller(gesture);
    }

    // A rebuilt grid must never leave a stale debounce armed.
    {
        let pending = Rc::clone(&pending);
        scale.connect_destroy(move |_| {
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Mutex;

    /// GTK must be initialized from one thread; a headless run skips
    /// these (the window tests drive the real host under Xvfb).
    fn gtk_ready() -> bool {
        gtk::init().is_ok()
    }

    fn device(mac: Option<&str>) -> OriginalDeviceModel {
        OriginalDeviceModel {
            alias: "Left".into(),
            mac: mac.map(str::to_owned),
            battery: Some(80),
            rssi: Some(-60),
            stream_volume: Some(-40),
            mic_volume: Some(120),
            streaming: true,
            last_error: None,
        }
    }

    fn actions(volume: Arc<AtomicI64>, mic: Arc<AtomicI64>, rssi: Arc<AtomicI64>) -> VolumeActions {
        VolumeActions {
            commit: Arc::new(move |_mac, value| {
                volume.store(value as i64, Ordering::SeqCst);
            }),
            commit_microphone: Arc::new(move |_mac, value| {
                mic.store(value as i64, Ordering::SeqCst);
            }),
            commit_rssi: Arc::new(move |value| {
                rssi.store(value, Ordering::SeqCst);
            }),
        }
    }

    #[test]
    fn controls_are_live_only_with_a_mac_and_actions() {
        if !gtk_ready() {
            return;
        }
        let volume = Arc::new(AtomicI64::new(i64::MIN));
        let mic = Arc::new(AtomicI64::new(i64::MIN));
        let rssi = Arc::new(AtomicI64::new(i64::MIN));
        let acts = actions(volume, mic, rssi);
        let grid = device_grid(&device(Some("AA:BB:CC:DD:EE:FF")), Some(&acts));
        assert!(has_sensitive_scale(&grid, -128.0, 0.0));
        assert!(has_sensitive_scale(&grid, 0.0, 255.0));
        let grid = device_grid(&device(None), Some(&acts));
        assert!(!has_sensitive_scale(&grid, -128.0, 0.0));
    }

    #[test]
    fn keyboard_change_commits_after_the_debounce() {
        if !gtk_ready() {
            return;
        }
        let seen = Arc::new(Mutex::new(Vec::<i64>::new()));
        let captured = Arc::clone(&seen);
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, -128.0, 0.0, 1.0);
        wire_commit(&scale, move |value| {
            captured.lock().unwrap().push(value);
        });
        scale.set_value(-24.0);
        // Drive the main context until the 400 ms debounce fires.
        let deadline = std::time::Instant::now() + Duration::from_millis(1500);
        while seen.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(*seen.lock().unwrap(), vec![-24]);
    }

    fn has_sensitive_scale(grid: &gtk::Grid, low: f64, high: f64) -> bool {
        let mut child = grid.first_child();
        while let Some(widget) = child {
            if let Ok(scale) = widget.clone().downcast::<gtk::Scale>() {
                if scale.adjustment().lower() == low && scale.adjustment().upper() == high {
                    return scale.is_sensitive();
                }
            }
            if let Ok(inner) = widget.clone().downcast::<gtk::Grid>() {
                if has_sensitive_scale(&inner, low, high) {
                    return true;
                }
            }
            child = widget.next_sibling();
        }
        false
    }
}
