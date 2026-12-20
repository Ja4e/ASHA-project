// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The combiner's Enabled toggle semantics in the WINDOW: the latency
//! settings (the spins, the Apply/Reset row, the automatic-latency
//! toggle) and the status lines belong to a RUNNING combiner — they
//! HIDE when the combiner is disabled and return when it is enabled,
//! as an IN-PLACE visibility flip (the rebuild counter must not move:
//! no widget is destroyed, the sliders stay draggable). The channel
//! packs, the sharing controls and the devices row stay reachable —
//! the user turns the combiner back on without a restart.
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
fn disabled_combiner_hides_the_latency_settings_and_the_status_in_place() {
    if !have_display() {
        require_display();
        return;
    }
    let enable_log: Log = Arc::new(Mutex::new(Vec::new()));
    let channel_log: Log = Arc::new(Mutex::new(Vec::new()));
    let latencies = Arc::new(Mutex::new((34i64, 0i64)));

    let enable_rec = Arc::clone(&enable_log);
    let channel_rec = Arc::clone(&channel_log);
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
            set_channel: Arc::new(move |side, mode| {
                channel_rec
                    .lock()
                    .unwrap()
                    .push(format!("channel({side:?},{})", mode.as_str()));
            }),
            set_target: Arc::new(|_, _| {}),
            save_targets: Arc::new(|| {}),
            set_enabled: Arc::new(move |on| {
                enable_rec.lock().unwrap().push(format!("enabled({on})"));
            }),
            set_auto_latency: Arc::new(|_| {}),
        }),
        latency: Some((
            LatencyBlock {
                heading: "Audio Combiner and Audio Delay".to_owned(),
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
    // The DEFAULT model: the combiner disabled — the section exists
    // (the toggle reachable) but the latency settings + status lines
    // are HIDDEN.
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.latency_visible == Some(false))),
        "the disabled combiner hides the latency settings and the status"
    );
    // v2: the combiner-only BODY (the save row, both per-side
    // target/channel rows, the devices label) hides too — no dead
    // "(None)" dropdowns, no repeated LEFT/RIGHT/BOTH packs, no
    // device list while the combiner is off.
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.combiner_body_visible == Some(false))),
        "the disabled combiner hides the save/target/Devices body"
    );
    let snap = host.snapshot_sliders().expect("the widget state");
    assert_eq!(snap.combiner_enabled, Some(false), "the toggle shows off");
    assert!(
        snap.chan1.is_some(),
        "the channel packs stay tracked (reachable) while hidden-off"
    );
    let baseline = snap.rebuild_count;

    // ---- Enabling the combiner: the latency settings + status
    // RETURN — an in-place visibility flip, never a rebuild.
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        sharing_count: 2,
        active_sharing_count: 2,
        channel_saved: true,
        ..OriginalWindowModel::default()
    });
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.latency_visible == Some(true))),
        "the enabled combiner shows the latency settings and the status"
    );
    // v2: the gated body RETURNS with it (the save/target/Devices
    // rows reappear — the same in-place flip, still no rebuild).
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.combiner_body_visible == Some(true))),
        "the enabled combiner shows the save/target/Devices body"
    );
    let snap = host.snapshot_sliders().expect("the section state");
    assert_eq!(
        snap.rebuild_count, baseline,
        "the visibility flip did not rebuild the grid"
    );
    // The status text is carried while visible.
    assert!(snap
        .combiner_status
        .unwrap()
        .contains("Active sharing count: 2"));

    // ---- Disabling again: hidden again, still no rebuild.
    host.refresh(OriginalWindowModel {
        combiner_enabled: false,
        sharing_count: 2,
        active_sharing_count: 0,
        ..OriginalWindowModel::default()
    });
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.latency_visible == Some(false))),
        "the disabled combiner hides them again"
    );
    assert_eq!(
        host.snapshot_sliders().unwrap().rebuild_count,
        baseline,
        "the second visibility flip did not rebuild the grid"
    );
    // The channel packs' state is still tracked (the section stays
    // reachable — the user re-enables without a restart).
    assert!(host.snapshot_sliders().unwrap().chan1.is_some());

    // ---- A programmatic refresh NEVER fires the write channels.
    assert!(
        enable_log.lock().unwrap().is_empty(),
        "no enable writes from programmatic refreshes: {:?}",
        enable_log.lock().unwrap()
    );
    assert!(
        channel_log.lock().unwrap().is_empty(),
        "no channel writes from programmatic refreshes: {:?}",
        channel_log.lock().unwrap()
    );

    host.destroy();
}
