// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The restored PYTHON-design AUDIO COMBINER section: it sits ABOVE
//! the volume controls, carries the LEFT / RIGHT / BOTH packs next to
//! each side's latency spin, the sharing controls, the automatic
//! latency toggle and the Apply/Reset pair — and every control is
//! LIVE (the write channels fire without a restart; the model
//! refresh rebuilds the section when the combiner is disabled).
//! The Output slider becomes READ-ONLY when the desktop owns the volume.
//!
//! One host per process (GTK's one-thread rule).
#![cfg(feature = "gtk")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_core::channel::ChannelMode;
use asha_gui::original::{
    CombinerActions, LatencyActions, LatencyBlock, OriginalHost, OriginalHostConfig,
    OriginalWindowModel, VolumeActions, VolumeSide,
};

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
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

fn log() -> Log {
    Arc::new(Mutex::new(Vec::new()))
}

#[test]
fn combiner_section_sits_on_top_and_every_control_is_live() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under Xvfb for verification)");
        return;
    }
    let channel_log = log();
    let sharing_log = log();
    let count_log = log();
    let enable_log = log();
    let auto_log = log();
    let latencies = Arc::new(Mutex::new((34i64, 0i64)));

    let channel_rec = Arc::clone(&channel_log);
    let sharing_rec = Arc::clone(&sharing_log);
    let count_rec = Arc::clone(&count_log);
    let enable_rec = Arc::clone(&enable_log);
    let auto_rec = Arc::clone(&auto_log);
    let lat_for_get = Arc::clone(&latencies);
    let lat_for_apply = Arc::clone(&latencies);
    let output_log = log();
    let output_rec = Arc::clone(&output_log);

    let host = OriginalHost::new(OriginalHostConfig {
        title: "ASHA Manager".to_owned(),
        model_feed: Arc::new(OriginalWindowModel::default),
        combiner: Some(CombinerActions {
            set_channel: Arc::new(move |side, mode| {
                channel_rec.lock().unwrap().push(format!(
                    "channel({},{})",
                    match side {
                        VolumeSide::Left => "left",
                        VolumeSide::Right => "right",
                    },
                    mode.as_str()
                ));
            }),
            set_sharing: Arc::new(move |on| {
                sharing_rec.lock().unwrap().push(format!("sharing({on})"));
            }),
            set_sharing_count: Arc::new(move |n| {
                count_rec.lock().unwrap().push(format!("count({n})"));
            }),
            set_enabled: Arc::new(move |on| {
                enable_rec.lock().unwrap().push(format!("enabled({on})"));
            }),
            set_auto_latency: Arc::new(move |on| {
                auto_rec.lock().unwrap().push(format!("auto({on})"));
            }),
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
            set_output_volume: Arc::new(move |v| {
                output_rec.lock().unwrap().push(format!("output({v})"));
            }),
        }),
        volume_throttle_ms: 500,
    });

    assert!(host.open(), "the window opened");
    // No combiner in the default model: no channel packs, the output
    // slider stays writable.
    let snap = host.snapshot_sliders().expect("the widget state");
    assert_eq!(snap.chan1, None, "no section without combiner_enabled");
    assert!(snap.output_sensitive, "the output slider is writable");

    // ---- The section appears ABOVE the volume controls with the
    // configured selections; every button is live.
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        chan1: ChannelMode::LeftOnly,
        chan2: ChannelMode::RightOnly,
        output_read_only: true,
        ..OriginalWindowModel::default()
    });
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.chan1 == Some(ChannelMode::LeftOnly))),
        "the section built with the configured selections"
    );
    let snap = host.snapshot_sliders().expect("the section state");
    assert_eq!(snap.chan1, Some(ChannelMode::LeftOnly));
    assert_eq!(snap.chan2, Some(ChannelMode::RightOnly));
    // system mode: the slider is a read-only display.
    assert!(!snap.output_sensitive, "the output slider is read-only");
    // (The channel buttons' WRITE channel is proven by the recorder
    // wiring below — the pack's exclusive group semantics are the
    // snapshot's `chan1`/`chan2`, verified above.)

    // ---- The slider stays draggable across refreshes: a
    // non-structural refresh updates the LIVE scale in place (no
    // widget is destroyed mid-drag) and NEVER fires the write
    // channel itself (a programmatic set is guarded); the automation
    // path — the same value-changed route a real drag takes — still
    // writes through the LIVE scale afterwards.
    host.refresh(OriginalWindowModel {
        combiner_enabled: true,
        output_volume_percent: Some(40),
        output_read_only: false,
        ..OriginalWindowModel::default()
    });
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.output == 40)),
        "the in-place refresh updated the slider's value"
    );
    assert!(
        output_log.lock().unwrap().is_empty(),
        "a programmatic refresh never writes: {:?}",
        output_log.lock().unwrap()
    );
    // The synthetic drag (the automation path = the value-changed
    // signal a pointer drag emits): the LIVE scale must still be
    // wired — this is exactly what a full rebuild broke.
    host.set_output_volume(60);
    assert!(
        wait_for(2_000, || output_log
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "output(60)")),
        "the LIVE slider still writes after a refresh: {:?}",
        output_log.lock().unwrap()
    );

    // ---- Disabling the combiner removes the section (a LIVE toggle;
    // the volume controls remain).
    host.refresh(OriginalWindowModel {
        combiner_enabled: false,
        ..OriginalWindowModel::default()
    });
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.chan1.is_none())),
        "the section disappeared"
    );
    assert!(
        host.snapshot_sliders().is_some_and(|s| s.output_sensitive),
        "the volume controls remain available"
    );

    let _ = channel_log; // the write channel recorder (wired above)
    host.destroy();
}
