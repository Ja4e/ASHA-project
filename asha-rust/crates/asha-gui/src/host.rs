// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GTK4 host (`gui/gtk_manager.py`): runs GTK in its own thread,
//! independent of the ASHA session. Closing the window does NOT end the
//! session, and the UI can be reopened or recreated at any time.
//!
//! Threading contract: every widget is created and touched on the one
//! GUI thread (`gtk-ui`). Other threads (event-bus callbacks, the
//! application) never touch a widget: they compute plain data and post
//! a closure to the GUI thread with `glib::idle_add_once`. Widget
//! handles live in a thread-local `Rc`, handed out by clone, so a
//! signal fired while a widget is being updated can re-enter the
//! handlers without a double borrow.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use asha_core::events::Event;
use asha_core::poison::PoisonPolicy;
use asha_core::state::EventFlag;
use asha_core::{EventBus, Subscription};
use gtk4::prelude::*;
use gtk4::{gio, glib};

use crate::model::GuiModel;

/// What the window currently shows (automation and tests).
#[derive(Debug, Clone, PartialEq)]
pub struct UiSnapshot {
    pub title: String,
    pub devices_text: String,
    /// `None` when the latency controls are hidden.
    pub latencies: Option<(i64, i64)>,
    pub gatt_entry: String,
    pub gatt_placeholder: String,
    pub gatt_tooltip: String,
    pub gatt_status: String,
}

/// The window's buttons, for automation (`click`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiButton {
    Apply,
    Reset,
    Restart,
    TriggerGatt,
}

struct Widgets {
    app: gtk4::Application,
    _hold: RefCell<Option<gio::ApplicationHoldGuard>>,
    window: RefCell<Option<gtk4::ApplicationWindow>>,
    spin1: RefCell<Option<gtk4::SpinButton>>,
    spin2: RefCell<Option<gtk4::SpinButton>>,
    devices: RefCell<Option<gtk4::Label>>,
    entry: RefCell<Option<gtk4::Entry>>,
    status: RefCell<Option<gtk4::Label>>,
    apply: RefCell<Option<gtk4::Button>>,
    reset: RefCell<Option<gtk4::Button>>,
    restart: RefCell<Option<gtk4::Button>>,
    trigger: RefCell<Option<gtk4::Button>>,
    entry_initialized: Cell<bool>,
    entry_edited: Cell<bool>,
    setting_readback: Cell<bool>,
    host: Arc<Shared>,
}

/// GTK (gtk4-rs) can be initialized from ONE thread per process: once a
/// GUI thread has run, a later one cannot take over. The GUI thread
/// lives for the process; `destroy()` is the terminal step.
static GTK_THREAD_STARTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static UI: RefCell<Option<Rc<Widgets>>> = const { RefCell::new(None) };
}

fn current() -> Option<Rc<Widgets>> {
    UI.with(|u| u.borrow().clone())
}

/// State shared between the host handle, the GUI thread and the bus callbacks.
struct Shared {
    model: Arc<GuiModel>,
    show_latency_controls: bool,
    context_ready: EventFlag,
    window_ready: EventFlag,
    /// r15 / PHASE78 §11: set by the GUI thread when the window has
    /// actually come down (`clear_window`), so a restart/destroy does
    /// not poll `window_open` at the widget-poll cadence — one
    /// wake-up on the real close instead.
    window_closed: EventFlag,
    window_open: AtomicBool,
    running: AtomicBool,
    stop_requested: AtomicBool,
    restarting: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// Run `f` on the GUI thread (dropped when no GUI thread is running).
fn post<F>(shared: &Arc<Shared>, f: F)
where
    F: FnOnce(&Rc<Widgets>) + Send + 'static,
{
    if !shared.running.load(Ordering::SeqCst) {
        return;
    }
    glib::idle_add_once(move || {
        if let Some(ui) = current() {
            f(&ui);
        }
    });
}

impl Widgets {
    fn clear_window(&self) {
        self.window.borrow_mut().take();
        for cell in [&self.spin1, &self.spin2] {
            cell.borrow_mut().take();
        }
        self.devices.borrow_mut().take();
        self.entry.borrow_mut().take();
        self.status.borrow_mut().take();
        for cell in [&self.apply, &self.reset, &self.restart, &self.trigger] {
            cell.borrow_mut().take();
        }
        self.host.window_open.store(false, Ordering::SeqCst);
        self.host.window_ready.clear();
        // r15: the window is down — wake the restart_ui()/destroy()
        // waiter at once instead of letting it poll to the deadline.
        self.host.window_closed.set();
    }

    fn set_spins(&self, lat1: i64, lat2: i64) {
        if let (Some(a), Some(b)) = (&*self.spin1.borrow(), &*self.spin2.borrow()) {
            a.set_value(lat1 as f64);
            b.set_value(lat2 as f64);
        }
    }

    fn refresh_readiness(&self) {
        let (Some(status), Some(entry)) = (&*self.status.borrow(), &*self.entry.borrow()) else {
            return;
        };
        if self.host.model.readiness_label_applies() {
            status.set_text(&self.host.model.gatt_ready_text(Some(&entry.text())));
        }
    }
}

fn create_window(ui: &Rc<Widgets>) {
    let shared = &ui.host;
    if shared.stop_requested.load(Ordering::SeqCst) || ui.window.borrow().is_some() {
        return;
    }
    let model = &shared.model;
    let s = &model.settings;
    let window = gtk4::ApplicationWindow::new(&ui.app);
    window.set_title(Some(s.title_for(shared.show_latency_controls)));
    // NOTE: the default size is applied AFTER the content is built
    // (clamped to the measured minimum) — see `set_child` below.
    {
        let ui_weak = Rc::downgrade(ui);
        window.connect_close_request(move |_| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.host.model.services().window_closed();
                ui.clear_window();
            }
            glib::Propagation::Proceed
        });
    }

    let margin = s.margin as i32;
    let spacing = s.layout_spacing as i32;
    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, spacing);
    vbox.set_margin_top(margin);
    vbox.set_margin_bottom(margin);
    vbox.set_margin_start(margin);
    vbox.set_margin_end(margin);

    let restart = gtk4::Button::with_label(&s.restart_button_label);
    {
        let shared = Arc::clone(shared);
        restart.connect_clicked(move |_| {
            // Restart in a background thread: the GTK main thread must
            // not block waiting for close/open to complete.
            let shared = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name("gtk-ui-restart".to_owned())
                .spawn(move || {
                    restart_ui(&shared);
                }) {
                Ok(_handle) => {}
                // [T6] A failed spawn is an observable dead worker, never a silent drop.
                Err(e) => tracing::error!("[WORKER-SPAWN-FAIL] gtk-ui-restart: {e}"),
            }
        });
    }

    let devices = gtk4::Label::new(Some(&s.devices_none_text));
    devices.set_text(&model.devices_text());

    if shared.show_latency_controls {
        let spin1 = gtk4::SpinButton::with_range(
            s.latency_min as f64,
            s.latency_max as f64,
            s.latency_step as f64,
        );
        let spin2 = gtk4::SpinButton::with_range(
            s.latency_min as f64,
            s.latency_max as f64,
            s.latency_step as f64,
        );
        let (lat1, lat2) = model.services().latencies();
        spin1.set_value(lat1 as f64);
        spin2.set_value(lat2 as f64);

        let apply = gtk4::Button::with_label(&s.apply_button_label);
        {
            let ui_weak = Rc::downgrade(ui);
            apply.connect_clicked(move |_| {
                if let Some(ui) = ui_weak.upgrade() {
                    on_apply(&ui);
                }
            });
        }
        let reset = gtk4::Button::with_label(&s.reset_button_label);
        reset.set_tooltip_text(Some(&s.reset_button_tooltip));
        {
            let ui_weak = Rc::downgrade(ui);
            reset.connect_clicked(move |_| {
                if let Some(ui) = ui_weak.upgrade() {
                    on_reset(&ui);
                }
            });
        }
        vbox.append(&gtk4::Label::new(Some(&s.latency_heading)));
        vbox.append(&spin1);
        vbox.append(&spin2);
        let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, spacing);
        hbox.append(&apply);
        hbox.append(&reset);
        vbox.append(&hbox);
        *ui.spin1.borrow_mut() = Some(spin1);
        *ui.spin2.borrow_mut() = Some(spin2);
        *ui.apply.borrow_mut() = Some(apply);
        *ui.reset.borrow_mut() = Some(reset);
    }
    vbox.append(&restart);
    vbox.append(&devices);

    // --- GATT volume control (works regardless of combiner state) ---
    vbox.append(&gtk4::Label::new(Some(&s.gatt_volume_heading)));
    let gatt_hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, spacing);
    let entry = gtk4::Entry::new();
    entry.set_hexpand(true);
    ui.entry_initialized.set(false);
    ui.entry_edited.set(false);
    ui.setting_readback.set(false);
    initialize_gatt_entry(ui, &entry);
    {
        let ui_weak = Rc::downgrade(ui);
        entry.connect_changed(move |_| {
            if let Some(ui) = ui_weak.upgrade() {
                if !ui.setting_readback.get() {
                    ui.entry_edited.set(true);
                    ui.refresh_readiness();
                }
            }
        });
    }
    entry.set_max_length(s.gatt_volume_entry_max_len as i32);
    gatt_hbox.append(&entry);
    let trigger = gtk4::Button::with_label(&s.gatt_trigger_label);
    {
        let ui_weak = Rc::downgrade(ui);
        trigger.connect_clicked(move |_| {
            if let Some(ui) = ui_weak.upgrade() {
                on_trigger(&ui);
            }
        });
    }
    gatt_hbox.append(&trigger);

    // Fill narrow windows, but keep the input/button row centered and
    // capped at the configured width (default 480 logical pixels).
    let container = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    let layout = gtk4::ConstraintLayout::new();
    container.set_layout_manager(Some(layout.clone()));
    container.append(&gatt_hbox);
    use gtk4::glib::translate::IntoGlib;
    use gtk4::{ConstraintAttribute as A, ConstraintRelation as R, ConstraintStrength as St};
    let none: Option<&gtk4::Widget> = None;
    for (target_attr, relation, source_attr, multiplier, constant, strength) in [
        (A::CenterX, R::Eq, A::CenterX, 1.0, 0.0, St::Required),
        (A::Top, R::Eq, A::Top, 1.0, 0.0, St::Required),
        (A::Bottom, R::Eq, A::Bottom, 1.0, 0.0, St::Required),
        (
            A::Width,
            R::Le,
            A::None,
            0.0,
            s.gatt_row_max_width as f64,
            St::Required,
        ),
        (A::Width, R::Le, A::Width, 1.0, 0.0, St::Required),
        (A::Width, R::Eq, A::Width, 1.0, 0.0, St::Strong),
    ] {
        layout.add_constraint(gtk4::Constraint::new(
            Some(&gatt_hbox),
            target_attr,
            relation,
            none,
            source_attr,
            multiplier,
            constant,
            strength.into_glib(),
        ));
    }
    vbox.append(&container);
    model.reset_request_state();
    let status = gtk4::Label::new(Some(&model.gatt_ready_text(Some(&entry.text()))));
    vbox.append(&status);

    window.set_child(Some(&vbox));
    // The configured default size is applied as the GREATER of the
    // user's value and the content's measured minimum. A default
    // smaller than the minimum (e.g. a 465px height carried over from
    // an older, smaller window layout while the content now measures
    // 483) otherwise triggers GTK's "Trying to measure GtkWindow for
    // height of 465, but it needs at least 483" warning on every
    // configure pass — the window still rendered at the minimum, but
    // the warning spam is real. Measuring right after `set_child`
    // (before `set_visible`) is the supported GTK4 pattern.
    {
        let (min_w, nat_w, _, _) = vbox.measure(gtk4::Orientation::Horizontal, -1);
        let (min_h, nat_h, _, _) = vbox.measure(gtk4::Orientation::Vertical, -1);
        let want_w = if s.window_width > 0 {
            s.window_width as i32
        } else {
            nat_w
        };
        let want_h = if s.window_height > 0 {
            s.window_height as i32
        } else {
            nat_h
        };
        window.set_default_size(want_w.max(min_w), want_h.max(min_h));
    }
    window.set_visible(true);

    *ui.window.borrow_mut() = Some(window);
    *ui.devices.borrow_mut() = Some(devices);
    *ui.entry.borrow_mut() = Some(entry);
    *ui.status.borrow_mut() = Some(status);
    *ui.restart.borrow_mut() = Some(restart);
    *ui.trigger.borrow_mut() = Some(trigger);
    // The window is fully initialized (readback hook included) BEFORE
    // `open_ui` can observe it as open.
    model.services().window_opened();
    shared.window_open.store(true, Ordering::SeqCst);
    shared.window_ready.set();
}

/// Prefill the intended automatic value; this is not write confirmation.
fn initialize_gatt_entry(ui: &Rc<Widgets>, entry: &gtk4::Entry) {
    let init = ui.host.model.initial_gatt_entry();
    ui.entry_initialized.set(true);
    ui.setting_readback.set(true);
    entry.set_text(&init.text);
    entry.set_placeholder_text(Some(&init.placeholder));
    entry.set_tooltip_text(Some(&init.tooltip));
    ui.setting_readback.set(false);
}

fn on_apply(ui: &Rc<Widgets>) {
    let values = match (&*ui.spin1.borrow(), &*ui.spin2.borrow()) {
        (Some(a), Some(b)) => Some((a.value() as i64, b.value() as i64)),
        _ => None,
    };
    let Some((lat1, lat2)) = values else {
        return;
    };
    let outcome = ui.host.model.apply_latency(lat1, lat2);
    if let Some((l1, l2)) = outcome.restore {
        ui.set_spins(l1, l2);
    }
}

fn on_reset(ui: &Rc<Widgets>) {
    // Configured ENV/CLI/file values, not factory defaults and not the
    // session overlay written by Apply. The controls show the defaults
    // first; a refused apply puts the live values back.
    let (defaults, outcome) = ui
        .host
        .model
        .reset_latency_with(|l1, l2| ui.set_spins(l1, l2));
    let _ = defaults;
    if let Some((l1, l2)) = outcome.restore {
        ui.set_spins(l1, l2);
    }
}

fn on_trigger(ui: &Rc<Widgets>) {
    let text = ui
        .entry
        .borrow()
        .as_ref()
        .map(|e| e.text().to_string())
        .unwrap_or_default();
    let result = ui.host.model.trigger_gatt(&text);
    if let Some(status) = &*ui.status.borrow() {
        status.set_text(&result.status);
    }
}

fn close_window(ui: &Rc<Widgets>) {
    // Clone the handle OUT of the cell first: `close()` runs the
    // close-request handler, which clears (mutably borrows) the cell.
    let window = ui.window.borrow().clone();
    if let Some(window) = window {
        window.close(); // the close-request handler clears the widgets
        if ui.window.borrow().is_some() {
            ui.host.model.services().window_closed();
            ui.clear_window();
        }
    }
}

fn gtk_main(shared: Arc<Shared>) {
    // Initialize GTK explicitly so "no display" is a recoverable error
    // (the session continues headless), never a process-killing panic
    // inside the application startup hook.
    if let Err(e) = gtk4::init() {
        tracing::error!("[GUI] GTK could not be initialized ({e}); no display?");
        shared.window_ready.set(); // wake the open_ui() waiter: no window
        return;
    }
    shared.running.store(true, Ordering::SeqCst);
    let id = shared.model.settings.application_id.clone();
    let app = gtk4::Application::builder()
        .application_id(id)
        // The process lock already guarantees a single instance; no
        // session-bus registration is needed (or wanted: headless).
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    {
        let shared = Arc::clone(&shared);
        app.connect_startup(move |app| {
            // Closing/restarting the window must not stop the GUI
            // thread's dispatch (D-Bus mode keeps the application held).
            let ui = Rc::new(Widgets {
                app: app.clone(),
                _hold: RefCell::new(Some(app.hold())),
                window: RefCell::new(None),
                spin1: RefCell::new(None),
                spin2: RefCell::new(None),
                devices: RefCell::new(None),
                entry: RefCell::new(None),
                status: RefCell::new(None),
                apply: RefCell::new(None),
                reset: RefCell::new(None),
                restart: RefCell::new(None),
                trigger: RefCell::new(None),
                entry_initialized: Cell::new(false),
                entry_edited: Cell::new(false),
                setting_readback: Cell::new(false),
                host: Arc::clone(&shared),
            });
            UI.with(|u| *u.borrow_mut() = Some(ui));
        });
    }
    {
        let shared = Arc::clone(&shared);
        app.connect_activate(move |_| {
            shared.context_ready.set();
            if let Some(ui) = current() {
                create_window(&ui);
            }
        });
    }
    {
        app.connect_shutdown(move |_| {
            if let Some(ui) = current() {
                ui.host.model.services().window_closed();
                ui.clear_window();
            }
            UI.with(|u| u.borrow_mut().take());
        });
    }
    let _ = app.run_with_args::<&str>(&[]);
    // A thread body must never leave `running` stuck true.
    shared.context_ready.clear();
    shared.window_ready.set();
    shared.running.store(false, Ordering::SeqCst);
    shared.window_open.store(false, Ordering::SeqCst);
    // r15: the whole GUI thread is down (window included) — wake any
    // restart_ui()/destroy() waiter still sleeping on the close.
    shared.window_closed.set();
}

fn open_ui(shared: &Arc<Shared>) -> bool {
    let need_spawn = {
        let mut thread = shared.thread.lock_recover();
        let alive = thread.as_ref().is_some_and(|t| !t.is_finished());
        if alive
            && shared.running.load(Ordering::SeqCst)
            && shared.window_open.load(Ordering::SeqCst)
        {
            post(shared, |ui| {
                if let Some(w) = &*ui.window.borrow() {
                    w.present();
                }
            });
            return true;
        }
        if !alive {
            if GTK_THREAD_STARTED.swap(true, Ordering::SeqCst) {
                tracing::error!(
                    "the GTK thread has already run and ended; GTK cannot be \
                     re-initialized in this process (the UI stays closed)"
                );
                return false;
            }
            shared.stop_requested.store(false, Ordering::SeqCst);
            shared.window_ready.clear();
            let s = Arc::clone(shared);
            match std::thread::Builder::new()
                .name("gtk-ui".to_owned())
                .spawn(move || gtk_main(s))
            {
                Ok(handle) => {
                    *thread = Some(handle);
                    true
                }
                Err(e) => {
                    GTK_THREAD_STARTED.store(false, Ordering::SeqCst);
                    tracing::error!("could not spawn the GTK UI thread: {e}");
                    return false;
                }
            }
        } else {
            false
        }
    };
    if !need_spawn {
        post(shared, create_window);
    }
    // Wait for window creation without holding the lock; short slices so
    // a concurrent destroy() does not stall us for the full duration.
    let s = &shared.model.settings;
    let deadline = Instant::now() + Duration::from_secs_f64(s.widget_create_timeout);
    while Instant::now() < deadline && !shared.stop_requested.load(Ordering::SeqCst) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if shared
            .window_ready
            .wait_timeout(remaining.min(Duration::from_secs_f64(s.window_ready_poll_slice)))
        {
            break;
        }
    }
    shared.window_open.load(Ordering::SeqCst) && !shared.stop_requested.load(Ordering::SeqCst)
}

fn close_ui(shared: &Arc<Shared>) {
    shared.model.services().window_closed();
    if shared.window_open.load(Ordering::SeqCst) {
        post(shared, close_window);
    }
}

/// Close and recreate the window; the ASHA session/backend is never
/// affected. Safe to call when the GUI is already closed.
fn restart_ui(shared: &Arc<Shared>) -> bool {
    if shared.restarting.swap(true, Ordering::SeqCst) {
        return false;
    }
    close_ui(shared);
    let s = &shared.model.settings;
    // r15 / PHASE78 §11: the close wait is EVENT-driven — the GUI
    // thread sets `window_closed` inside `clear_window()` (and on GUI
    // thread exit), so this wakes the moment the window is really
    // down instead of polling `window_open` at the widget-poll
    // cadence. The restart deadline (`GTK.RESTART_CLOSE_TIMEOUT`)
    // still bounds the wait; short condvar slices (not sleep steps)
    // keep a concurrent destroy() responsive.
    shared.window_closed.clear();
    let deadline = Instant::now() + Duration::from_secs_f64(s.restart_close_timeout);
    while shared.window_open.load(Ordering::SeqCst) && Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if shared
            .window_closed
            .wait_timeout(remaining.min(Duration::from_secs_f64(s.window_ready_poll_slice)))
        {
            break;
        }
    }
    let opened = open_ui(shared);
    shared.restarting.store(false, Ordering::SeqCst);
    opened
}

/// The GUI lifecycle manager (`GtkUIManager`). Cheap to share; every
/// method is thread-safe.
pub struct GtkUiHost {
    shared: Arc<Shared>,
    subscriptions: Mutex<Vec<Subscription>>,
}

impl GtkUiHost {
    /// Create the host and subscribe to the application's events. No GTK
    /// call happens until [`open_ui`](Self::open_ui).
    pub fn new(model: Arc<GuiModel>, events: &Arc<EventBus>, show_latency_controls: bool) -> Self {
        let shared = Arc::new(Shared {
            model,
            show_latency_controls,
            context_ready: EventFlag::new(),
            window_ready: EventFlag::new(),
            window_closed: EventFlag::new(),
            window_open: AtomicBool::new(false),
            running: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            restarting: AtomicBool::new(false),
            thread: Mutex::new(None),
        });
        let host = Self {
            shared,
            subscriptions: Mutex::new(Vec::new()),
        };
        host.subscribe(events);
        host
    }

    fn subscribe(&self, events: &Arc<EventBus>) {
        let mut subs = self.subscriptions.lock_recover();
        let sh = &self.shared;

        // Manual GATT results: readiness refresh or the request status.
        let s = Arc::clone(sh);
        subs.push(events.subscribe("ManualGattResult", move |e| {
            if s.stop_requested.load(Ordering::SeqCst) {
                return;
            }
            let Event::ManualGattResult {
                request_id,
                state,
                message,
                ..
            } = e
            else {
                return;
            };
            match s.model.on_manual_gatt_result(state, message, *request_id) {
                crate::model::ResultAction::RefreshReadiness => {
                    post(&s, |ui| ui.refresh_readiness());
                }
                crate::model::ResultAction::Status(text) => post(&s, move |ui| {
                    if let Some(label) = &*ui.status.borrow() {
                        label.set_text(&text);
                    }
                }),
                crate::model::ResultAction::Ignore => {}
            }
        }));

        // Device list.
        for name in ["DeviceConnected", "DeviceDisconnected"] {
            let s = Arc::clone(sh);
            subs.push(events.subscribe(name, move |_| update_device_list(&s)));
        }

        // Latency controls follow the runtime / the combiner.
        for name in ["LatencyAdjusted", "UserLatencyChange"] {
            let s = Arc::clone(sh);
            subs.push(events.subscribe(name, move |_| refresh_spins_from_runtime(&s)));
        }
        let s = Arc::clone(sh);
        subs.push(events.subscribe("ConfigChanged", move |e| {
            if let Event::ConfigChanged { key, .. } = e {
                if key == "AUDIO.LAT1" || key == "AUDIO.LAT2" {
                    refresh_spins_from_runtime(&s);
                }
            }
        }));
        let s = Arc::clone(sh);
        subs.push(events.subscribe("ManualLatencyChange", move |e| {
            if s.stop_requested.load(Ordering::SeqCst) {
                return;
            }
            if let Event::ManualLatencyChange {
                new_asha, new_bt, ..
            } = e
            {
                let (a, b) = (*new_asha, *new_bt);
                post(&s, move |ui| ui.set_spins(a, b));
            }
        }));

        // A backend restart closes the window unless configured to keep it.
        let s = Arc::clone(sh);
        subs.push(events.subscribe("AshaRestart", move |_| {
            if s.stop_requested.load(Ordering::SeqCst)
                || s.model.settings.keep_on_reconnect
                || !s.window_open.load(Ordering::SeqCst)
            {
                return;
            }
            post(&s, close_window);
        }));

        // The system-mode route probe's degradation notice: a genuine
        // probe failure shows on the status label; a healthy pass
        // (empty message) restores it from the model. The label is
        // the SAME one the manual-GATT results write — one status
        // line, no second notification system. The notice text is
        // the authority's stable user-facing wording (never a debug
        // dump); an absent default sink never publishes here.
        let s = Arc::clone(sh);
        subs.push(events.subscribe("RouteProbeDegraded", move |e| {
            if s.stop_requested.load(Ordering::SeqCst) {
                return;
            }
            let Event::RouteProbeDegraded { message, .. } = e else {
                return;
            };
            let text = if message.is_empty() {
                s.model.gatt_ready_text(None)
            } else {
                message.clone()
            };
            post(&s, move |ui| {
                if let Some(label) = &*ui.status.borrow() {
                    label.set_text(&text);
                }
            });
        }));
    }

    /// Create and show the window. Idempotent if already open.
    pub fn open_ui(&self) -> bool {
        open_ui(&self.shared)
    }

    pub fn close_ui(&self) {
        close_ui(&self.shared);
    }

    pub fn restart_ui(&self) -> bool {
        restart_ui(&self.shared)
    }

    pub fn is_open(&self) -> bool {
        self.shared.window_open.load(Ordering::SeqCst)
    }

    /// A dispatched GTK activation confirms ownership, not a startup sleep.
    pub fn context_is_ready(&self) -> bool {
        let alive = self
            .shared
            .thread
            .lock_recover()
            .as_ref()
            .is_some_and(|t| !t.is_finished());
        self.shared.context_ready.is_set() && self.shared.running.load(Ordering::SeqCst) && alive
    }

    pub fn is_ui_thread(&self) -> bool {
        self.shared
            .thread
            .lock_recover()
            .as_ref()
            .is_some_and(|t| t.thread().id() == std::thread::current().id())
    }

    /// Re-read the connected devices into the window.
    pub fn update_device_list(&self) {
        update_device_list(&self.shared);
    }

    /// Tear the UI down: unsubscribe, close the window, quit the GTK
    /// application and join its thread (bounded by `GTK.THREAD_JOIN_TIMEOUT`).
    pub fn destroy(&self) {
        let sh = &self.shared;
        sh.model.services().window_closed();
        sh.stop_requested.store(true, Ordering::SeqCst);
        sh.window_ready.set(); // wake any open_ui() waiter
        for sub in self.subscriptions.lock_recover().drain(..) {
            sub.unsubscribe();
        }
        if sh.running.load(Ordering::SeqCst) {
            post(sh, |ui| {
                close_window(ui);
                ui.app.quit();
            });
        }
        let handle = sh.thread.lock_recover().take();
        if let Some(handle) = handle {
            let deadline =
                Instant::now() + Duration::from_secs_f64(sh.model.settings.thread_join_timeout);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } // else: detach; a stuck GUI thread must not hang the shutdown
        }
    }

    // ---- automation hooks (tests, accessibility tooling) ----

    /// Run `f` on the GUI thread and return its result (`None` when the
    /// GUI thread is not running or does not answer in time).
    fn invoke<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Rc<Widgets>) -> R + Send + 'static,
    ) -> Option<R> {
        let (tx, rx) = channel();
        post(&self.shared, move |ui| {
            let _ = tx.send(f(ui));
        });
        rx.recv_timeout(Duration::from_secs(5)).ok()
    }

    /// What the window shows right now (`None` when no window is open).
    pub fn snapshot(&self) -> Option<UiSnapshot> {
        self.invoke(|ui| {
            let window = ui.window.borrow().clone()?;
            let spins = match (&*ui.spin1.borrow(), &*ui.spin2.borrow()) {
                (Some(a), Some(b)) => Some((a.value() as i64, b.value() as i64)),
                _ => None,
            };
            let entry = ui.entry.borrow().clone()?;
            Some(UiSnapshot {
                title: window.title().map(|t| t.to_string()).unwrap_or_default(),
                devices_text: ui
                    .devices
                    .borrow()
                    .as_ref()
                    .map(|l| l.text().to_string())
                    .unwrap_or_default(),
                latencies: spins,
                gatt_entry: entry.text().to_string(),
                gatt_placeholder: entry
                    .placeholder_text()
                    .map(|t| t.to_string())
                    .unwrap_or_default(),
                gatt_tooltip: entry
                    .tooltip_text()
                    .map(|t| t.to_string())
                    .unwrap_or_default(),
                gatt_status: ui
                    .status
                    .borrow()
                    .as_ref()
                    .map(|l| l.text().to_string())
                    .unwrap_or_default(),
            })
        })
        .flatten()
    }

    /// Activate one of the window's buttons.
    pub fn click(&self, button: UiButton) -> bool {
        self.invoke(move |ui| {
            let b = match button {
                UiButton::Apply => ui.apply.borrow().clone(),
                UiButton::Reset => ui.reset.borrow().clone(),
                UiButton::Restart => ui.restart.borrow().clone(),
                UiButton::TriggerGatt => ui.trigger.borrow().clone(),
            };
            b.map(|b| b.emit_clicked()).is_some()
        })
        .unwrap_or(false)
    }

    /// Type into the GATT entry as a user would (marks it edited).
    pub fn type_gatt_entry(&self, text: &str) -> bool {
        let text = text.to_owned();
        self.invoke(move |ui| {
            ui.entry
                .borrow()
                .as_ref()
                .map(|e| e.set_text(&text))
                .is_some()
        })
        .unwrap_or(false)
    }

    /// Put values into the two latency spin buttons.
    pub fn set_latency_spins(&self, lat1: i64, lat2: i64) -> bool {
        self.invoke(move |ui| {
            ui.set_spins(lat1, lat2);
        })
        .is_some()
    }
}

fn update_device_list(shared: &Arc<Shared>) {
    if shared.stop_requested.load(Ordering::SeqCst) {
        return;
    }
    let text = shared.model.devices_text();
    post(shared, move |ui| {
        ui.refresh_readiness();
        if let Some(label) = &*ui.devices.borrow() {
            label.set_text(&text);
        }
    });
}

fn refresh_spins_from_runtime(shared: &Arc<Shared>) {
    if shared.stop_requested.load(Ordering::SeqCst) {
        return;
    }
    let (a, b) = shared.model.services().latencies();
    post(shared, move |ui| ui.set_spins(a, b));
}
