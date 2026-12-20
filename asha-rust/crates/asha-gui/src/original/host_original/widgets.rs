// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GTK window/grid/widget builders for the original-design host.

use super::*;

// The translation macro: falls back to the English source
// when no catalog is loaded (see asha-i18n).
use asha_i18n::tr;

/// The dropdown's item text for a sink: the description with the
/// raw name in tow (the pick resolves the NAME; the label is for the
/// human).
pub(super) fn device_display(items: &[(String, String)]) -> Vec<String> {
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

pub(super) fn combiner_section(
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
    // A fresh build owns a fresh gated-row list (the previous
    // window's rows are destroyed with it).
    COMBINER_GATED_ROWS.with(|rows| rows.borrow_mut().clear());

    // --- heading + the combiner enable toggle ------------------
    let header = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    header.set_hexpand(true);
    let heading = gtk::Label::new(Some(
        latency
            .map(|(block, _)| block.heading.as_str())
            .unwrap_or(tr!("Audio Combiner and Audio Delay")),
    ));
    heading.set_hexpand(true);
    heading.set_halign(gtk::Align::Start);
    header.append(&heading);
    let enable = gtk::CheckButton::new();
    enable.set_label(Some(tr!("Enabled")));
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
    // v2 visibility: the save row picks the COMBINER's per-side
    // targets, so it hides with the rest of the combiner-only body
    // while the combiner is disabled (the heading + toggle stay).
    let save_row = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    save_row.set_hexpand(true);
    save_row.set_visible(model.combiner_enabled);
    let save = gtk::Button::new();
    save.set_label(tr!("Save output devices"));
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
    // Tracked with the latency widgets: the in-place refresh flips
    // the WHOLE combiner-only body's visibility on a live toggle
    // (save row + both per-side rows + the devices label).
    COMBINER_GATED_ROWS.with(|rows| rows.borrow_mut().push(save_row.clone().upcast()));

    // --- per-side channel selection + latency -------------------
    // "three buttons next to each of two lat button": each side's
    // latency spin carries its LEFT / RIGHT / BOTH pack. Exactly one
    // mode is active per side (the toggle group).
    let mut dropdown1 = None;
    let mut dropdown2 = None;
    for (side, (_mode, lat)) in [
        (VolumeSide::Left, (model.chan1, model.lat1)),
        (VolumeSide::Right, (model.chan2, model.lat2)),
    ] {
        let row_ = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        row_.set_hexpand(true);
        // v2 visibility: the whole per-side row (the target dropdown
        // — the "(None)" control when no sink exists — the channel
        // pack and the latency spin) is combiner-ONLY; it hides with
        // the save row while the combiner is disabled.
        row_.set_visible(model.combiner_enabled);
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
            VolumeSide::Left => {
                DROPDOWN1.with(|d| *d.borrow_mut() = Some(dropdown.clone()));
                dropdown1 = Some(dropdown.clone());
            }
            VolumeSide::Right => {
                DROPDOWN2.with(|d| *d.borrow_mut() = Some(dropdown.clone()));
                dropdown2 = Some(dropdown.clone());
            }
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
        COMBINER_GATED_ROWS.with(|rows| rows.borrow_mut().push(row_.clone().upcast()));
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
                .unwrap_or(tr!("Apply")),
        );
        let reset = gtk::Button::new();
        reset.set_label(
            latency
                .map(|(block, _)| block.reset_label.as_str())
                .unwrap_or(tr!("Reset")),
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
    auto.set_label(Some(tr!("Automatic latency adjustment")));
    auto.set_active(model.auto_latency_enabled);
    auto_row.set_visible(model.combiner_enabled);
    latency_widgets.push(auto_row.clone().upcast());
    // (tracked for the in-place refresh; the handlers are
    // UPDATE_LOCK-guarded so a refresh never writes)
    if let (Some(dropdown1), Some(dropdown2)) = (dropdown1, dropdown2) {
        // The v2 gated body joins the flip list: the in-place
        // refresh flips the save row, the per-side rows and the
        // devices label together with the latency widgets on a LIVE
        // enabled toggle.
        COMBINER_GATED_ROWS.with(|rows| latency_widgets.extend(rows.borrow_mut().drain(..)));
        COMBINER_WIDGETS.with(|w| {
            *w.borrow_mut() = Some(CombinerLive {
                enable: enable.clone(),
                auto: auto.clone(),
                dropdown1,
                dropdown2,
                save_status: save_status.clone(),
                status: topology_status.clone(),
                channel_status: channel_status.clone(),
                latency_widgets,
            })
        });
    }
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
        tr!("No devices connected").to_owned()
    } else {
        format!("Devices: {}", model.devices.join(", "))
    }));
    DEVICES_LABEL.with(|l| *l.borrow_mut() = Some(devices.clone()));
    devices.set_halign(gtk::Align::Start);
    // v2 visibility: the "Devices:" line lists the combiner's
    // combined-output device targets — it belongs to the gated body.
    devices.set_visible(model.combiner_enabled);
    COMBINER_GATED_ROWS.with(|rows| rows.borrow_mut().push(devices.clone().upcast()));
    box_.append(&devices);

    box_
}

/// The current (lat1, lat2) the section's spins show (GUI thread).
pub(super) fn current_spin_values() -> (i64, i64) {
    (
        SPIN1.with(|s| s.borrow().as_ref().map(|sp| sp.value() as i64).unwrap_or(0)),
        SPIN2.with(|s| s.borrow().as_ref().map(|sp| sp.value() as i64).unwrap_or(0)),
    )
}

/// Set the section's spin values (GUI thread).
pub(super) fn set_spin_values(lat1: i64, lat2: i64) {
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
pub(super) fn build_window(
    title: &str,
    window_min_width: i32,
    window_width: i32,
    window_height: i32,
    show_microphone: bool,
    model: &OriginalWindowModel,
    combiner: Option<&CombinerActions>,
    latency: Option<&(LatencyBlock, LatencyActions)>,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
    session: Option<&SessionActions>,
    setup: Option<&SetupActions>,
) -> gtk::Window {
    let window = gtk::Window::new();
    window.set_title(Some(title));
    // Natural sizing (the v2 design): with the default `-1` settings
    // every window opens at its content's natural size — GTK derives
    // the size from the VISIBLE widgets, so the hidden combiner body
    // shrinks the window, the full section grows it, and no launch
    // leaves trailing blank space. The configured minimum width
    // (`GTK.WINDOW_MIN_WIDTH`, 360 by default) keeps the phone-class
    // floor; an explicit `GTK.WINDOW_WIDTH/HEIGHT` is honored as the
    // opening size, clamped to the measured content minimum below.
    //
    // The default size comes from MEASURING the built child (the
    // supported GTK4 pattern), not from a hardcoded guess: an
    // unmeasured default lets the first allocation land at an
    // arbitrary width (a WM-less X server stretches a default-less
    // window to the full screen), and the height GTK then computes
    // for THAT width no longer matches the minimum for the width the
    // content actually settles at — every configure pass re-prints
    // "Trying to measure GtkWindow for height of N, but it needs at
    // least M". Clamping to the child's measured (minimum, natural)
    // makes the first allocation agree with the content, and the
    // warning disappears.
    let child: gtk::Widget = if setup.is_some() && model.setup.visible {
        build_setup_page(model, setup, session).upcast()
    } else {
        build_grid(
            model,
            show_microphone,
            combiner,
            latency,
            volume,
            volume_throttle_ms,
            session,
            setup,
        )
        .upcast()
    };
    window.set_child(Some(&child));
    {
        // Size the window FROM the measured content instead of letting
        // the first allocation be arbitrary (a WM-less X server
        // stretches a default-less window to the full screen width,
        // and the height computed for THAT width then disagrees with
        // the minimum for the width the content actually settles at —
        // GTK prints
        // "Trying to measure GtkWindow for height of N, but it needs
        // at least M" on every configure pass).
        //
        // The height must satisfy the content at BOTH candidate
        // widths: at the natural width labels wrap least, at the
        // minimum width they wrap most. The hard size-request floor
        // (width, height) is what GTK clamps every later allocation
        // to, so the window can never be asked to lay its content
        // out below the measured minimum — the default stays natural
        // for a pleasant opening size, the floor keeps re-measures
        // consistent, and the warning cannot fire.
        let (min_w, nat_w, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
        let floor_w = min_w.max(window_min_width.max(1));
        let width = if window_width > 0 {
            window_width.max(floor_w)
        } else {
            nat_w.max(floor_w)
        };
        let (min_h_wnat, nat_h_wnat, _, _) =
            child.measure(gtk::Orientation::Vertical, nat_w.max(-1));
        let (min_h_wfloor, _, _, _) = child.measure(gtk::Orientation::Vertical, floor_w);
        let min_height = min_h_wnat.max(min_h_wfloor).max(nat_h_wnat);
        let height = if window_height > 0 {
            window_height.max(min_height)
        } else {
            min_height
        };
        window.set_default_size(width, height);
        window.set_size_request(floor_w, min_height);
    }
    window
}

/// The setup/empty-state page: plain-language explanation, discovery
/// controls, candidate list with role assignment, confirmation panel,
/// diagnostics and explicit Quit. Uses the SAME window/backend as the
/// management grid (no second GTK application).
pub(super) fn build_setup_page(
    model: &OriginalWindowModel,
    actions: Option<&SetupActions>,
    session: Option<&SessionActions>,
) -> gtk::Box {
    BUILD_COUNT.fetch_add(1, Ordering::SeqCst);
    clear_setup_tracking();
    SETUP_ACTIVE.set(true);
    SETUP_BUSY.set(model.setup.busy);
    STRUCTURE.with(|s| *s.borrow_mut() = Some((model.combiner_enabled, false, false, true)));
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 8);
    box_.set_margin_top(10);
    box_.set_margin_bottom(10);
    box_.set_margin_start(10);
    box_.set_margin_end(10);
    box_.set_hexpand(true);
    box_.set_vexpand(true);

    let heading = gtk::Label::new(Some(if model.setup.configured {
        tr!("Set up ASHA hearing aids")
    } else {
        tr!("Welcome — set up your ASHA hearing aids")
    }));
    heading.set_halign(gtk::Align::Start);
    heading.set_hexpand(true);
    heading.set_wrap(true);
    SETUP_HEADING.with(|l| *l.borrow_mut() = Some(heading.clone()));
    box_.append(&heading);

    let status = gtk::Label::new(Some(&model.setup.discovery_status));
    status.set_halign(gtk::Align::Start);
    status.set_hexpand(true);
    status.set_wrap(true);
    SETUP_DISCOVERY_STATUS.with(|l| *l.borrow_mut() = Some(status.clone()));
    box_.append(&status);

    let adapter_text = model
        .setup
        .adapter_error
        .clone()
        .unwrap_or_else(|| tr!("Bluetooth adapter unavailable.").to_owned());
    let adapter = gtk::Label::new(Some(&adapter_text));
    adapter.set_halign(gtk::Align::Start);
    adapter.set_hexpand(true);
    adapter.set_wrap(true);
    adapter.set_visible(!model.setup.adapter_available || model.setup.adapter_error.is_some());
    SETUP_ADAPTER_LABEL.with(|l| *l.borrow_mut() = Some(adapter.clone()));
    box_.append(&adapter);

    for line in &model.setup.instructions {
        let label = gtk::Label::new(Some(line));
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);
        label.set_wrap(true);
        SETUP_INSTRUCTIONS.with(|l| l.borrow_mut().push(label.clone()));
        box_.append(&label);
    }

    if model.setup.configured {
        let configured = gtk::Label::new(Some(&format!(
            "Configured hearing aids:\n{}",
            model.setup.configured_lines.join("\n")
        )));
        configured.set_halign(gtk::Align::Start);
        configured.set_hexpand(true);
        configured.set_wrap(true);
        box_.append(&configured);
    }

    // Candidate list with per-aid role selection.
    if model.setup.open && (!model.setup.candidates.is_empty() || model.setup.empty_hint.is_some())
    {
        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.set_hexpand(true);
        box_.append(&sep);
        let list_heading = gtk::Label::new(Some(tr!("Available ASHA hearing aids")));
        list_heading.set_halign(gtk::Align::Start);
        box_.append(&list_heading);
        if model.setup.candidates.is_empty() {
            if let Some(hint) = &model.setup.empty_hint {
                let label = gtk::Label::new(Some(hint));
                label.set_halign(gtk::Align::Start);
                label.set_hexpand(true);
                label.set_wrap(true);
                SETUP_EMPTY_HINT.with(|l| *l.borrow_mut() = Some(label.clone()));
                box_.append(&label);
            }
        } else {
            for candidate in &model.setup.candidates {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.set_hexpand(true);
                let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
                texts.set_hexpand(true);
                let name = gtk::Label::new(Some(&candidate.display_name));
                name.set_halign(gtk::Align::Start);
                name.set_hexpand(true);
                name.set_wrap(true);
                let mut details = vec![candidate.mac.clone()];
                if candidate.verified {
                    details.push(tr!("ASHA verified (GATT)").to_owned());
                } else {
                    details.push(tr!("ASHA advertisement (unverified)").to_owned());
                }
                if let Some(prefix) = candidate.advert_prefix {
                    details.push(format!("HiSync prefix {prefix:08x}"));
                }
                if let Some(right) = candidate.advert_right {
                    details.push(
                        if right {
                            "right ear advert"
                        } else {
                            "left ear advert"
                        }
                        .to_owned(),
                    );
                }
                if let Some(rssi) = candidate.rssi {
                    details.push(format!("{rssi} dB"));
                }
                if let Some(battery) = candidate.battery {
                    details.push(format!("battery {battery}%"));
                }
                if candidate.connected {
                    details.push("connected".to_owned());
                }
                let detail_label = gtk::Label::new(Some(&details.join(" · ")));
                detail_label.set_halign(gtk::Align::Start);
                detail_label.set_hexpand(true);
                detail_label.set_wrap(true);
                texts.append(&name);
                texts.append(&detail_label);
                row.append(&texts);
                let role_labels: Vec<&str> = SetupRole::ALL.iter().map(|r| r.label()).collect();
                let list = gtk::StringList::new(&role_labels);
                let dropdown = gtk::DropDown::new(Some(list), None::<gtk::Expression>);
                dropdown.set_selected(candidate.role.index());
                if let Some(actions) = actions {
                    let set_role = Arc::clone(&actions.set_role);
                    let mac = candidate.mac.clone();
                    dropdown.connect_selected_notify(move |dd| {
                        let role = SetupRole::from_index(dd.selected() as usize);
                        set_role(mac.clone(), role);
                    });
                }
                row.append(&dropdown);
                SETUP_ROWS.with(|rows| {
                    rows.borrow_mut().push(SetupRowWidgets {
                        mac: candidate.mac.clone(),
                        name: name.clone(),
                        details: detail_label.clone(),
                        role: dropdown.clone(),
                    })
                });
                box_.append(&row);
            }
        }
    } else if let Some(hint) = &model.setup.empty_hint {
        let label = gtk::Label::new(Some(hint));
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);
        label.set_wrap(true);
        SETUP_EMPTY_HINT.with(|l| *l.borrow_mut() = Some(label.clone()));
        box_.append(&label);
    }

    // Discovery / setup / diagnostics buttons — TWO rows (the v2
    // layout): the discovery controls on row 1 (Retry Discovery
    // pushed to the row's right end), Open setup / Diagnostics on
    // row 2 at the two edges. Two narrow rows instead of one
    // stretched one keeps the window's natural width compact.
    let make_button = |label: &str, action: Option<Arc<dyn Fn() + Send + Sync>>| {
        let button = gtk::Button::with_label(label);
        button.set_sensitive(!model.setup.busy);
        if let Some(action) = action {
            button.connect_clicked(move |_| action());
        }
        SETUP_BUTTONS.with(|buttons| {
            buttons
                .borrow_mut()
                .push((label.to_owned(), button.clone()))
        });
        button
    };
    let discovery_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    discovery_row.set_hexpand(true);
    discovery_row.append(&make_button(
        tr!("Start Discovery"),
        actions.map(|a| Arc::clone(&a.start_discovery)),
    ));
    discovery_row.append(&make_button(
        tr!("Stop Discovery"),
        actions.map(|a| Arc::clone(&a.stop_discovery)),
    ));
    let retry = make_button(
        tr!("Retry Discovery"),
        actions.map(|a| Arc::clone(&a.retry_discovery)),
    );
    {
        let spacer = gtk::Label::new(None);
        spacer.set_hexpand(true);
        discovery_row.append(&spacer);
    }
    discovery_row.append(&retry);
    box_.append(&discovery_row);
    let tools_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tools_row.set_hexpand(true);
    tools_row.append(&make_button(
        tr!("Open setup"),
        actions.map(|a| Arc::clone(&a.open_setup)),
    ));
    let diagnostics = make_button(
        tr!("Diagnostics"),
        actions.map(|a| Arc::clone(&a.diagnostics)),
    );
    {
        let spacer = gtk::Label::new(None);
        spacer.set_hexpand(true);
        tools_row.append(&spacer);
    }
    tools_row.append(&diagnostics);
    box_.append(&tools_row);

    if model.setup.configured {
        let back = gtk::Button::with_label(tr!("Back to management"));
        if let Some(actions) = actions {
            let close = Arc::clone(&actions.close_setup);
            back.connect_clicked(move |_| close());
        }
        box_.append(&back);
    }

    // Confirmation panel (explicit consent before pairing/saving).
    if let Some(prompt) = &model.setup.confirm_prompt {
        let frame = gtk::Frame::new(Some(tr!("Confirm")));
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 6);
        panel.set_margin_top(6);
        panel.set_margin_bottom(6);
        panel.set_margin_start(6);
        panel.set_margin_end(6);
        let prompt_label = gtk::Label::new(Some(prompt));
        prompt_label.set_halign(gtk::Align::Start);
        prompt_label.set_hexpand(true);
        prompt_label.set_wrap(true);
        SETUP_CONFIRM_PROMPT.with(|l| *l.borrow_mut() = Some(prompt_label.clone()));
        panel.append(&prompt_label);
        let lines_label = gtk::Label::new(Some(&model.setup.confirm_lines.join("\n")));
        lines_label.set_halign(gtk::Align::Start);
        lines_label.set_hexpand(true);
        lines_label.set_wrap(true);
        SETUP_CONFIRM_LINES.with(|l| *l.borrow_mut() = Some(lines_label.clone()));
        panel.append(&lines_label);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let confirm = gtk::Button::with_label(tr!("Confirm and pair"));
        confirm.set_sensitive(!model.setup.busy);
        if let Some(actions) = actions {
            let confirm_save = Arc::clone(&actions.confirm_save);
            confirm.connect_clicked(move |_| confirm_save());
        }
        SETUP_BUTTONS.with(|b| {
            b.borrow_mut()
                .push((tr!("Confirm and pair").to_owned(), confirm.clone()))
        });
        let cancel = gtk::Button::with_label(tr!("Cancel"));
        if let Some(actions) = actions {
            let cancel_confirm = Arc::clone(&actions.cancel_confirm);
            cancel.connect_clicked(move |_| cancel_confirm());
        }
        SETUP_BUTTONS.with(|b| {
            b.borrow_mut()
                .push((tr!("Cancel").to_owned(), cancel.clone()))
        });
        buttons.append(&confirm);
        buttons.append(&cancel);
        panel.append(&buttons);
        frame.set_child(Some(&panel));
        box_.append(&frame);
    } else if model.setup.open && !model.setup.candidates.is_empty() {
        let review = gtk::Button::with_label(tr!("Review and continue"));
        review.set_sensitive(!model.setup.busy);
        if let Some(actions) = actions {
            let review_save = Arc::clone(&actions.review_save);
            review.connect_clicked(move |_| review_save());
        }
        SETUP_BUTTONS.with(|b| {
            b.borrow_mut()
                .push((tr!("Review and continue").to_owned(), review.clone()))
        });
        box_.append(&review);
    }

    if let Some(status) = &model.setup.status_message {
        let label = gtk::Label::new(Some(status));
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);
        label.set_wrap(true);
        SETUP_STATUS_MESSAGE.with(|l| *l.borrow_mut() = Some(label.clone()));
        box_.append(&label);
    } else {
        let label = gtk::Label::new(Some(""));
        label.set_visible(false);
        SETUP_STATUS_MESSAGE.with(|l| *l.borrow_mut() = Some(label));
    }

    if let Some(text) = &model.setup.diagnostics_text {
        let frame = gtk::Frame::new(Some(tr!("Diagnostics (read-only)")));
        let label = gtk::Label::new(Some(text));
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);
        label.set_wrap(true);
        label.set_selectable(true);
        SETUP_DIAGNOSTICS.with(|l| *l.borrow_mut() = Some(label.clone()));
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_min_content_height(180);
        scroll.set_child(Some(&label));
        frame.set_child(Some(&scroll));
        box_.append(&frame);
    }

    // Explicit Quit affordance (background-with-reopen lifecycle; the
    // window close still keeps the session running).
    if let Some(quit) = session.and_then(|s| s.quit.as_ref()) {
        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        separator.set_hexpand(true);
        box_.append(&separator);
        let quit_button = gtk::Button::with_label(tr!("Quit ASHA Manager"));
        let quit = Arc::clone(quit);
        quit_button.connect_clicked(move |_| quit());
        SETUP_BUTTONS.with(|b| {
            b.borrow_mut()
                .push((tr!("Quit ASHA Manager").to_owned(), quit_button.clone()))
        });
        box_.append(&quit_button);
    }
    box_
}

/// A compact empty-management panel shown when configured aids exist
/// but none has been seen yet: discovery controls + setup/diagnostics
/// without replacing the management grid.
fn empty_management_section(model: &OriginalWindowModel, setup: Option<&SetupActions>) -> gtk::Box {
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 4);
    box_.set_hexpand(true);
    let status = gtk::Label::new(Some(&model.setup.discovery_status));
    status.set_halign(gtk::Align::Start);
    status.set_wrap(true);
    box_.append(&status);
    if let Some(hint) = &model.setup.empty_hint {
        let label = gtk::Label::new(Some(hint));
        label.set_halign(gtk::Align::Start);
        label.set_wrap(true);
        box_.append(&label);
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    // ONLY the live discovery controls here: the always-reachable
    // tools row lower in the grid already carries Retry Discovery /
    // Open Setup / Diagnostics, so listing them here too printed the
    // top section's buttons TWICE in the first-run (no device seen
    // yet) management window.
    for (label, action) in [
        (
            tr!("Start Discovery"),
            setup.map(|s| Arc::clone(&s.start_discovery)),
        ),
        (
            tr!("Stop Discovery"),
            setup.map(|s| Arc::clone(&s.stop_discovery)),
        ),
    ] {
        let button = gtk::Button::with_label(label);
        if let Some(action) = action {
            button.connect_clicked(move |_| action());
        }
        row.append(&button);
    }
    box_.append(&row);
    box_
}

/// The `MainWindow.cxx` grid: the sink-name title (spanning both
/// columns), the "Id:" + HiSync line, the "Reconnect Rssi" scale,
/// the FIXED left/right device grids — and, when the latency block
/// is configured, the Python design's latency rows below them
/// (volume and latency in ONE window). The process-control row (Kill
/// All Processes / Restart) closes the window when its actions are
/// provided.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_grid(
    model: &OriginalWindowModel,
    show_microphone: bool,
    combiner: Option<&CombinerActions>,
    latency: Option<&(LatencyBlock, LatencyActions)>,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
    session: Option<&SessionActions>,
    setup: Option<&SetupActions>,
) -> gtk::Grid {
    BUILD_COUNT.fetch_add(1, Ordering::SeqCst);
    clear_setup_tracking();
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

    // Empty management state: configured aids exist but none was seen
    // yet — the discovery status/hint plus the live discovery
    // controls stay in the SAME management window; setup/diagnostics
    // remain reachable through the pinned tools row below (no
    // duplicate buttons).
    if model.setup.configured && !model.device_seen && setup.is_some() {
        let section = empty_management_section(model, setup);
        layout.attach(&section, 0, row, 2, 1);
        row += 1;
    }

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
    let hisync_label = right_aligned(tr!("Id:"));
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
    let rssi_label = right_aligned(tr!("Reconnect Rssi:"));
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
            match std::thread::Builder::new()
                .name("gui-rssi-write".to_owned())
                .spawn(move || write(value))
            {
                Ok(_handle) => {}
                // [T6] A failed spawn is an observable dead worker, never a silent drop.
                Err(e) => tracing::error!("[WORKER-SPAWN-FAIL] gui-rssi-write: {e}"),
            }
        });
    }
    RSSI_SLIDERS.with(|sliders| *sliders.borrow_mut() = vec![rssi.clone()]);
    rssi.set_hexpand(true);
    layout.attach(&rssi, 1, row, 1, 1);
    row += 1;

    // Row 3: the FIXED left/right device widgets (column 0/1).
    let left = device_grid(
        &model.left,
        VolumeSide::Left,
        volume,
        volume_throttle_ms,
        show_microphone,
    );
    let right = device_grid(
        &model.right,
        VolumeSide::Right,
        volume,
        volume_throttle_ms,
        show_microphone,
    );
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
        let frame = gtk::Frame::new(Some(tr!("Output Volume")));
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
    // The device-present management window keeps the setup tools
    // reachable at ALL times (v2): the user can retry discovery,
    // reopen setup or pull a diagnostics report mid-session —
    // including while streaming, which is exactly when a problem
    // report is worth attaching. The row sits above the process
    // controls; Kill All Processes / Restart / Quit stay untouched
    // below it.
    if let Some(actions) = setup {
        let tools_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tools_row.set_hexpand(true);
        let retry = gtk::Button::with_label(tr!("Retry Discovery"));
        {
            let action = Arc::clone(&actions.retry_discovery);
            retry.connect_clicked(move |_| action());
        }
        let open_setup = gtk::Button::with_label(tr!("Open Setup"));
        {
            let action = Arc::clone(&actions.open_setup);
            open_setup.connect_clicked(move |_| action());
        }
        let diagnostics = gtk::Button::with_label(tr!("Diagnostics"));
        {
            let action = Arc::clone(&actions.diagnostics);
            diagnostics.connect_clicked(move |_| action());
        }
        for button in [&retry, &open_setup, &diagnostics] {
            button.set_hexpand(true);
            tools_row.append(button);
        }
        layout.attach(&tools_row, 0, row, 2, 1);
        row += 1;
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
        let kill = gtk::Button::with_label(tr!("Kill All Processes"));
        {
            let write = Arc::clone(&actions.kill_all);
            kill.connect_clicked(move |_| write());
        }
        let restart = gtk::Button::with_label(tr!("Restart"));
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
        row += 1;
        if let Some(quit) = actions.quit.as_ref() {
            let quit_button = gtk::Button::with_label("Quit ASHA Manager");
            let quit = Arc::clone(quit);
            quit_button.connect_clicked(move |_| quit());
            layout.attach(&quit_button, 0, row, 2, 1);
        }
    }
    // The structural fingerprint: a later refresh with the SAME
    // fingerprint updates the tracked widgets IN PLACE (a rebuild
    // mid-drag is what made the sliders undraggable); a change
    // (the combiner section toggling, the volume actions appearing)
    // rebuilds.
    STRUCTURE.with(|s| {
        *s.borrow_mut() = Some((
            combiner.is_some(),
            volume.is_some(),
            latency.is_some(),
            false,
        ))
    });
    layout
}

/// The Python design's latency block: the heading, the two spin
/// buttons, the Apply/Reset buttons (the same widgets, settings and
/// refusal-restore semantics the legacy window shows).
pub(super) fn latency_widget(block: &LatencyBlock, actions: &LatencyActions) -> gtk::Box {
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
pub(super) fn right_aligned(text: &str) -> gtk::Label {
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
pub(super) fn device_grid(
    model: &OriginalDeviceModel,
    side: VolumeSide,
    volume: Option<&VolumeActions>,
    volume_throttle_ms: u64,
    show_microphone: bool,
) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_column_spacing(4);
    grid.set_row_spacing(4);
    let mut row = 0;

    // "Name:" + the alias.
    let name_label = right_aligned(tr!("Name:"));
    grid.attach(&name_label, 0, row, 1, 1);
    let name = gtk::Label::new(Some(&model.alias));
    name.set_hexpand(true);
    grid.attach(&name, 1, row, 1, 1);
    row += 1;

    // "Battery:" + percent. None is an EXPLICIT unavailable state
    // (the device does not expose `org.bluez.Battery1`), never an
    // unexplained empty field — and never a fabricated value.
    let battery_label = right_aligned(tr!("Battery:"));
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
    let rssi_label = right_aligned(tr!("Rssi:"));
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

    // "Id:" + whatever identity the device has provided (v2): the
    // MAC BlueZ reports plus the ASHA HiSync id once the GATT
    // ReadOnlyProperties read verified it — the identity a support
    // report or a pairing problem is about.
    if !model.identity.is_empty() {
        let id_label = right_aligned(tr!("Id:"));
        grid.attach(&id_label, 0, row, 1, 1);
        let identity = gtk::Label::new(Some(&model.identity));
        identity.set_hexpand(true);
        identity.set_ellipsize(gtk::pango::EllipsizeMode::End);
        grid.attach(&identity, 1, row, 1, 1);
        row += 1;
        DEVICE_ID_LABELS.with(|labels| labels.borrow_mut().push((side, identity.clone())));
    }

    // "Volume:" + the HORIZONTAL stream-volume scale (-128..0,
    // integer-rounded, value drawn — the C++ `m_volume`). The model
    // value is set BEFORE the handler is connected, so a model
    // refresh never writes; a user drag (or the automation path)
    // throttles into the write channel.
    let volume_label = right_aligned(tr!("Volume:"));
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
    // v2 visibility: shown ONLY when the device supports an external
    // microphone volume (the external-volume characteristic was
    // present at readiness) AND the config kill-switch
    // (GTK.SHOW_MICROPHONE) allows it — `mic_supported` from the
    // device's GATT surface, never a guess. An unsupported aid hides
    // the row entirely instead of showing a dead slider.
    let mic_visible = model.mic_supported && show_microphone;
    let mic_label = right_aligned(tr!("Microphone:"));
    mic_label.set_visible(mic_visible);
    grid.attach(&mic_label, 0, row, 1, 1);
    let mic_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 255.0, 1.0);
    mic_scale.set_round_digits(0);
    mic_scale.set_draw_value(true);
    mic_scale.set_value_pos(gtk::PositionType::Right);
    mic_scale.set_visible(mic_visible);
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
