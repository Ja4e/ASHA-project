// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The per-side OUTPUT DEVICE dropdowns: the items come from the
//! model's live sink list, the selection follows the side's effective
//! target, a list CHANGE rebuilds the items in place (no grid
//! rebuild), and the save-status line mirrors the model. The removed
//! sharing controls are gone: no "Share audio" toggle, no Devices
//! count spinner — the combiner's own toggle and the channel packs
//! remain.
//!
//! One host per process (GTK's one-thread rule).
#![cfg(feature = "gtk")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_gui::original::{
    CombinerActions, LatencyActions, LatencyBlock, OriginalHost, OriginalHostConfig,
    OriginalWindowModel, VolumeActions,
};

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Task 10-B: skip-vs-run must be VISIBLE, never a silent pass.
/// - Without a display the test SKIPS (headless dev flows keep
///   working) and prints a machine-greppable marker.
/// - With ASHA_REQUIRE_DISPLAY=1 (the GUI-capable CI steps) a missing
///   display FAILS the test loudly: the CI job that promises a
///   display can never report skipped-GUI coverage as green.
fn require_display() {
    if have_display() {
        return;
    }
    if std::env::var_os("ASHA_REQUIRE_DISPLAY").is_some_and(|v| v == "1") {
        panic!(
            "GUI test requires a display (ASHA_REQUIRE_DISPLAY=1): \
             this CI step promises a GUI-capable environment (xvfb-run); \
             the display is missing, so the suite must fail RED here \
             instead of skipping silently."
        );
    }
    eprintln!("SKIPPED_GUI: no display (run under xvfb-run)");
}

fn wait_for(deadline_ms: u64, pred: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

type Log = Arc<Mutex<Vec<String>>>;

#[test]
fn output_device_dropdowns_follow_the_model_in_place() {
    if !have_display() {
        require_display();
        return;
    }
    let target_log: Log = Arc::new(Mutex::new(Vec::new()));
    let save_log: Log = Arc::new(Mutex::new(Vec::new()));
    let latencies = Arc::new(Mutex::new((34i64, 0i64)));

    let target_rec = Arc::clone(&target_log);
    let save_rec = Arc::clone(&save_log);
    let lat_for_get = Arc::clone(&latencies);
    let lat_for_apply = Arc::clone(&latencies);

    let host = OriginalHost::new(OriginalHostConfig {
        icon_name: "asha-manager".to_owned(),
        window_min_width: 360,
        window_width: -1,
        window_height: -1,
        show_microphone: true,
        title: "ASHA Manager".to_owned(),
        model_feed: Arc::new(OriginalWindowModel::default),
        combiner: Some(CombinerActions {
            set_channel: Arc::new(|_, _| {}),
            set_enabled: Arc::new(|_| {}),
            set_auto_latency: Arc::new(|_| {}),
            set_target: Arc::new(move |side, name| {
                target_rec
                    .lock()
                    .unwrap()
                    .push(format!("target({side:?},{name})"));
            }),
            save_targets: Arc::new(move || {
                save_rec.lock().unwrap().push("save".to_owned());
            }),
        }),
        latency: Some((
            LatencyBlock {
                heading: "Audio Combiner".to_owned(),
                min: 0,
                max: 500,
                step: 1,
                apply_label: "Apply".to_owned(),
                reset_label: "Reset".to_owned(),
                reset_tooltip: String::new(),
            },
            LatencyActions {
                get: Arc::new(move || *lat_for_get.lock().unwrap()),
                apply: Arc::new(move |lat1, lat2| {
                    *lat_for_apply.lock().unwrap() = (lat1, lat2);
                    true
                }),
                defaults: Arc::new(|| (34, 0)),
            },
        )),
        volume: Some(VolumeActions {
            set_stream_volume: Arc::new(|_, _| {}),
            set_microphone_volume: Arc::new(|_, _| {}),
        }),
        volume_throttle_ms: 500,
        session: None,
        setup: None,
    });

    assert!(host.open(), "the window opened");
    // The DEFAULT model: no sinks yet — empty dropdowns, present
    // section.
    assert!(wait_for(2_000, || host
        .snapshot_sliders()
        .is_some_and(|s| s.target_items == Some(Vec::new()))));
    let snap = host.snapshot_sliders().expect("the widget state");
    assert_eq!(
        snap.target_selected,
        Some((None, None)),
        "nothing selected while the list is empty"
    );
    let baseline = snap.rebuild_count;

    // ---- The sink list arrives: the dropdowns carry it, and each
    // side's effective target is selected.
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        output_devices: vec![
            ("asha_sink".into(), "Left Aid".into()),
            ("alsa_output.pci-1f.3".into(), "Built-in Audio".into()),
            ("bluez_output.AA_BB".into(), String::new()),
        ],
        target1: Some("asha_sink".into()),
        target2: Some("alsa_output.pci-1f.3".into()),
        ..OriginalWindowModel::default()
    });
    assert!(
        wait_for(2_000, || host.snapshot_sliders().is_some_and(|s| s
            .target_items
            .as_ref()
            .is_some_and(|items| items.len() == 3))),
        "the dropdowns carry the live sink list"
    );
    let snap = host.snapshot_sliders().expect("the state");
    assert_eq!(
        snap.target_items,
        Some(vec![
            "asha_sink".to_owned(),
            "alsa_output.pci-1f.3".to_owned(),
            "bluez_output.AA_BB".to_owned()
        ])
    );
    assert_eq!(
        snap.target_selected,
        Some((
            Some("asha_sink".to_owned()),
            Some("alsa_output.pci-1f.3".to_owned())
        )),
        "each side's effective target is selected"
    );
    assert_eq!(
        snap.rebuild_count, baseline,
        "the item list arrived without a grid rebuild"
    );

    // ---- The target moves (a retarget): the selection follows, the
    // items stay, still no rebuild.
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        output_devices: vec![
            ("asha_sink".into(), "Left Aid".into()),
            ("alsa_output.pci-1f.3".into(), "Built-in Audio".into()),
            ("bluez_output.AA_BB".into(), String::new()),
        ],
        target1: Some("bluez_output.AA_BB".into()),
        target2: Some("alsa_output.pci-1f.3".into()),
        ..OriginalWindowModel::default()
    });
    assert!(wait_for(2_000, || host.snapshot_sliders().is_some_and(
        |s| s.target_selected
            == Some((
                Some("bluez_output.AA_BB".to_owned()),
                Some("alsa_output.pci-1f.3".to_owned())
            ))
    )));
    assert_eq!(
        host.snapshot_sliders().unwrap().rebuild_count,
        baseline,
        "the selection flip is in place"
    );

    // ---- The target is NOT in the list (an unresolved sink): GTK's
    // DropDown cannot deselect on a non-empty list, so the display
    // KEEPS the last shown selection (the model's target remains the
    // truth; the topology status line carries the unresolved state).
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        output_devices: vec![("asha_sink".into(), "Left Aid".into())],
        target1: Some("bt_sink".into()),
        target2: Some("asha_sink".into()),
        ..OriginalWindowModel::default()
    });
    assert!(wait_for(2_000, || host.snapshot_sliders().is_some_and(
        |s| s.target_selected == Some((Some("asha_sink".to_owned()), Some("asha_sink".to_owned())))
    )));

    // ---- The save-status line mirrors the model (the Save button's
    // feedback path).
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        output_devices: vec![("asha_sink".into(), "Left Aid".into())],
        target1: Some("asha_sink".into()),
        target2: Some("asha_sink".into()),
        target_save_status: Some("Saved to config".to_owned()),
        ..OriginalWindowModel::default()
    });
    assert!(wait_for(2_000, || host.snapshot_sliders().is_some_and(
        |s| s.target_save_status == Some("Saved to config".to_owned())
    )));

    // ---- The removed controls: the sharing toggle and the Devices
    // count spinner are GONE (no snapshot field, and the section's
    // only checkbuttons are the Enabled and the automatic-latency
    // toggles — verified by the model carrying no sharing toggle
    // state at all). No write channel fired from the refreshes.
    assert!(
        target_log.lock().unwrap().is_empty(),
        "no target writes from programmatic refreshes: {:?}",
        target_log.lock().unwrap()
    );
    assert!(
        save_log.lock().unwrap().is_empty(),
        "no save writes from programmatic refreshes: {:?}",
        save_log.lock().unwrap()
    );
    assert_eq!(
        host.snapshot_sliders().unwrap().rebuild_count,
        baseline,
        "no rebuild across every refresh above"
    );

    host.destroy();
}
