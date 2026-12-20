// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GTK window construction, in-place refresh and dropdown synchronization.

use super::*;

// The translation macro: falls back to the English source
// when no catalog is loaded (see asha-i18n).
use asha_i18n::tr;

/// The GUI thread body: initializes GTK, builds the window, runs the
/// main loop until `destroy`, then clears every flag a waiter could
/// block on.
pub(super) fn gtk_main(shared: Arc<Shared>, model: OriginalWindowModel) {
    // The translation catalog: resolved from the environment once,
    // before any user-visible string is built. A missing catalog
    // (untranslated language, bare checkout) is never an error —
    // every tr!() then returns its English source.
    asha_i18n::install(asha_i18n::resolve_language().as_deref());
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
pub(super) fn destroy_tracked_window() {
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
    COMBINER_GATED_ROWS.with(|rows| rows.borrow_mut().clear());
    DROPDOWN1.with(|d| *d.borrow_mut() = None);
    DROPDOWN2.with(|d| *d.borrow_mut() = None);
    TARGET_LIST.with(|tl| tl.borrow_mut().clear());
    DEVICES_LABEL.with(|l| *l.borrow_mut() = None);
    HISYNC_LABEL.with(|l| *l.borrow_mut() = None);
    RSSI_SLIDERS.with(|sliders| sliders.borrow_mut().clear());
    STRUCTURE.with(|s| *s.borrow_mut() = None);
    DEVICE_LABELS.with(|labels| labels.borrow_mut().clear());
    DEVICE_ID_LABELS.with(|labels| labels.borrow_mut().clear());
    SINK_NAME_LABEL.with(|l| *l.borrow_mut() = None);
    ROUTE_PROBE_LABEL.with(|l| *l.borrow_mut() = None);
    clear_setup_tracking();
}

/// Build a fresh window with `model`, wire its signals, track it and
/// present it (GUI thread only).
/// Apply the window/Alt-Tab icon by NAME through the icon theme.
///
/// Resolution order (logging-only observable side effect: one DEBUG
/// line saying which path won):
/// 1. the system icon theme (installed packages register
///    `asha-manager` in the standard hicolor directories);
/// 2. the bundled assets fallback: `<exe_dir>/assets/icons` (copied
///    beside `target/{debug,release}` at build time), the repo root
///    `<exe_dir>/../../../assets/icons`, the older
///    `<exe_dir>/../../assets/icons` layout, and
///    `<exe_dir>/../share/icons` / `<exe_dir>/../icons` (relocated
///    prefixes such as AppDir) are prepended to the theme's search
///    path, so a bare binary tree shows the icon too.
///
/// A missing icon leaves the default (no window icon) — never an
/// error: the GUI's function is device management, and every desktop
/// shows a fallback glyph.
pub(super) fn apply_window_icon(icon_name: &str) {
    // The bundled-assets fallback paths (only added when they exist):
    // an unpacked tree shows the icon without a theme entry.
    let mut added = 0;
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in [
                "assets/icons",
                "../../../assets/icons",
                "../../assets/icons",
                "../share/icons",
                "../icons",
            ] {
                let cand = dir.join(rel);
                if cand.is_dir() {
                    let theme = gtk4::IconTheme::for_display(
                        &gtk4::gdk::Display::default().expect("a display after gtk init"),
                    );
                    theme.add_search_path(&cand);
                    added += 1;
                }
            }
        }
    }
    // Set-by-NAME only: the lookup is the THEME's job at render time
    // (an eager has_icon probe here proved able to stall the window
    // build on minimal icon themes); a missing icon simply keeps the
    // desktop's default glyph.
    gtk4::Window::set_default_icon_name(icon_name);
    tracing::info!(
        "[GUI] window icon set to '{icon_name}' ({added} bundled search path(s); the theme resolves it)"
    );
}

fn present_new_window(shared: &Arc<Shared>, model: &OriginalWindowModel) {
    // The window/Alt-Tab icon (v0.0.1): by NAME through the icon
    // theme — the deb/rpm/AppImage/Flatpak/snap installs register it
    // system-wide, and the bundled-assets search path (added below)
    // covers a bare unpacked tree. The name is configured, so a
    // downstream repack can rebrand without a code change.
    apply_window_icon(&shared.icon_name);
    let window = build_window(
        &shared.title,
        shared.window_min_width,
        shared.window_width,
        shared.window_height,
        shared.show_microphone,
        model,
        shared.combiner.as_ref(),
        shared.latency.as_ref(),
        shared.volume.as_ref(),
        shared.volume_throttle_ms,
        shared.session.as_ref(),
        shared.setup.as_ref(),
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
pub(super) static BUILD_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn update_window_in_place(model: &OriginalWindowModel) {
    UPDATE_LOCK.store(true, Ordering::Relaxed);
    // The sink-name row (the C++ three states).
    SINK_NAME_LABEL.with(|l| {
        if let Some(label) = l.borrow().as_ref() {
            let text = if model.sink_name.is_empty() {
                if model.device_seen {
                    ""
                } else {
                    tr!("No device found")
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
    // The v2 identity rows (Id:), per side.
    DEVICE_ID_LABELS.with(|labels| {
        for (side, identity) in labels.borrow().iter() {
            let text = match side {
                VolumeSide::Left => &model.left.identity,
                VolumeSide::Right => &model.right.identity,
            };
            identity.set_text(text);
        }
    });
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
                tr!("No devices connected").to_owned()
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
pub(super) fn post(shared: &Arc<Shared>, model: OriginalWindowModel, reopen: bool) {
    if !shared.running.load(Ordering::SeqCst) {
        return;
    }
    let shared = Arc::clone(shared);
    // The structural fingerprint of THIS refresh: an unchanged
    // management fingerprint updates in place; a structural change or
    // any setup-view refresh rebuilds the content.
    let show_setup = shared.setup.is_some() && model.setup.visible;
    let fingerprint = (
        shared.combiner.is_some(),
        shared.volume.is_some(),
        shared.latency.is_some(),
        show_setup,
    );
    glib::idle_add_once(move || {
        let live = UI.with(|ui| ui.borrow().clone());
        match live {
            Some(w) => {
                if show_setup {
                    w.set_child(Some(&build_setup_page(
                        &model,
                        shared.setup.as_ref(),
                        shared.session.as_ref(),
                    )));
                } else {
                    let same_structure = STRUCTURE
                        .with(|s| s.borrow().map(|cur| cur == fingerprint).unwrap_or(false));
                    if same_structure {
                        update_window_in_place(&model);
                    } else {
                        w.set_child(Some(&build_grid(
                            &model,
                            shared.show_microphone,
                            shared.combiner.as_ref(),
                            shared.latency.as_ref(),
                            shared.volume.as_ref(),
                            shared.volume_throttle_ms,
                            shared.session.as_ref(),
                            shared.setup.as_ref(),
                        )));
                    }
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
pub(super) fn topology_status_text(model: &OriginalWindowModel) -> String {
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
pub(super) fn channel_status_text(model: &OriginalWindowModel) -> String {
    if let Some(error) = &model.channel_save_error {
        return format!("Channel change applied but not saved: {error} (Apply retries the save)");
    }
    if model.channel_saved {
        tr!("Channel selections saved").to_owned()
    } else {
        tr!("Channel save pending").to_owned()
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
