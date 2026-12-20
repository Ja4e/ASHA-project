// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ORIGINAL-design window's DEVICE-INFO and slider
//! INITIALIZATION behaviour: the model the application feeds at open
//! (and on every device-event refresh) is what the widgets actually
//! show — the alias, the explicit "—" unavailable battery/RSSI
//! states, the per-side slider initial values, the Output slider's
//! applied percent, and the numerical value every scale draws next to
//! its fill. A live `refresh` re-builds the widgets from a NEW model
//! (the C++ `SetDeviceUpdatedCallback` → `UpdateDevice` chain).
//!
//! One test drives the whole lifecycle on ONE host (GTK is
//! initialized from one thread per process): searching → connected →
//! telemetry updated → telemetry unavailable → removed →
//! reconnected.
//!
//! Run with `DISPLAY=:99 cargo test -p asha-gui --features gtk --test
//! gtk_window_original_refresh` (an Xvfb display); without a display
//! the test reports itself skipped.
#![cfg(feature = "gtk")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_gui::original::{
    DeviceWidgetState, OriginalDeviceModel, OriginalHost, OriginalHostConfig, OriginalWindowModel,
    VolumeActions,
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

/// A controllable model source: the test mutates it and the host's
/// feeder re-reads it (the same shape the application's registry
/// feeder has).
type ModelCell = Arc<Mutex<OriginalWindowModel>>;

fn model_cell(model: OriginalWindowModel) -> ModelCell {
    Arc::new(Mutex::new(model))
}

fn host_with(cell: &ModelCell) -> OriginalHost {
    let cell = Arc::clone(cell);
    OriginalHost::new(OriginalHostConfig {
        icon_name: "asha-manager".to_owned(),
        window_min_width: 360,
        window_width: -1,
        window_height: -1,
        show_microphone: true,
        title: "ASHA Manager".to_owned(),
        model_feed: Arc::new(move || cell.lock().unwrap().clone()),
        latency: None,
        // Sliders stay interactive: the write channels record nothing
        // here (the write path has its own test file).
        volume: Some(VolumeActions {
            set_stream_volume: Arc::new(|_, _| {}),
            set_microphone_volume: Arc::new(|_, _| {}),
        }),
        combiner: None,
        volume_throttle_ms: 500,
        session: None,
        setup: None,
    })
}

fn connected_model() -> OriginalWindowModel {
    OriginalWindowModel {
        sink_name: "Left Aid".to_owned(),
        hisync: Some(0x1234),
        reconnect_rssi: Some(-70),
        left: OriginalDeviceModel {
            mic_supported: false,
            identity: String::new(),
            alias: "Left Aid".to_owned(),
            battery: Some(87),
            rssi: Some(-58),
            stream_volume: Some(-40),
            mic_volume: Some(120),
            streaming: true,
            last_error: None,
        },
        right: OriginalDeviceModel::blank(),
        device_seen: true,
        ..OriginalWindowModel::default()
    }
}

fn expected_left_state() -> DeviceWidgetState {
    DeviceWidgetState {
        mic_visible: false,
        identity: String::new(),
        name: "Left Aid".to_owned(),
        battery: "87%".to_owned(),
        rssi: "-58 dB".to_owned(),
        stream_volume: -40,
        mic_volume: 120,
        stream_draws_value: true,
        mic_draws_value: true,
    }
}

#[test]
fn widgets_show_the_fed_model_through_the_whole_device_lifecycle() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under Xvfb for verification)");
        return;
    }

    // ---- 1. SEARCHING: no device was ever seen. The C++
    // `m_pw_name`'s initial "No device found", plus the explicit
    // "—" unavailable telemetry fields (never unexplained blanks).
    let cell: ModelCell = model_cell(OriginalWindowModel::default());
    let host = host_with(&cell);
    assert!(host.open(), "the window opened");
    let snapshot = host
        .snapshot_sliders()
        .expect("the widget state read completed");
    assert_eq!(snapshot.sink_name, "No device found");
    assert_eq!(
        snapshot.left.battery, "—",
        "no device: explicit unavailable"
    );
    assert_eq!(snapshot.left.rssi, "—", "no device: explicit unavailable");

    // ---- 2. CONNECTED: the fed model is what the widgets show (the
    // slider initialization: no zero, no stale default).
    *cell.lock().unwrap() = connected_model();
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.sink_name == "Left Aid")),
        "the connected device replaced the searching state"
    );
    let snapshot = host
        .snapshot_sliders()
        .expect("the widget state read completed");
    assert_eq!(snapshot.left, expected_left_state());
    // (The Output slider's initialization and value assertions went
    // with the slider: the window's physical-output row no longer
    // exists.)
    // The blank right side: the C++ null-device state (volume -128,
    // mic 0) with the explicit "—" unavailable battery/RSSI.
    assert_eq!(
        snapshot.right,
        DeviceWidgetState {
            mic_visible: false,
            identity: String::new(),
            name: String::new(),
            battery: "—".to_owned(),
            rssi: "—".to_owned(),
            stream_volume: -128,
            mic_volume: 0,
            stream_draws_value: true,
            mic_draws_value: true,
        },
        "an absent side shows the C++ blank state with explicit unavailable telemetry"
    );

    // ---- 3. TELEMETRY UPDATED: the refresh path carries new RSSI,
    // battery, volumes (the C++ update callback).
    {
        let mut model = connected_model();
        model.left.battery = Some(64);
        model.left.rssi = Some(-71);
        model.left.stream_volume = Some(-22);
        model.left.mic_volume = Some(7);
        *cell.lock().unwrap() = model;
    }
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || {
            host.snapshot_sliders()
                .is_some_and(|s| s.left.stream_volume == -22)
        }),
        "the refresh applied the new model"
    );
    let snapshot = host.snapshot_sliders().expect("the refreshed state");
    assert_eq!(snapshot.left.battery, "64%");
    assert_eq!(snapshot.left.rssi, "-71 dB");
    assert_eq!(snapshot.left.stream_volume, -22);
    assert_eq!(snapshot.left.mic_volume, 7);

    // ---- 4. TELEMETRY UNAVAILABLE: "—" (never a stale value, never
    // a fabricated one).
    {
        let mut model = connected_model();
        model.left.battery = None;
        model.left.rssi = None;
        *cell.lock().unwrap() = model;
    }
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || {
            host.snapshot_sliders()
                .is_some_and(|s| s.left.battery == "—")
        }),
        "the unavailable state applied"
    );
    let snapshot = host.snapshot_sliders().expect("the unavailable state");
    assert_eq!(snapshot.left.battery, "—");
    assert_eq!(snapshot.left.rssi, "—");

    // ---- 5. REMOVED: the C++ `OnDeviceRemoved` clears the row (an
    // EMPTY sink name) — distinct from the never-seen "No device
    // found" (the `device_seen` distinction).
    {
        *cell.lock().unwrap() = OriginalWindowModel {
            device_seen: true,
            ..OriginalWindowModel::default()
        };
    }
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.sink_name.is_empty())),
        "the removal cleared the device line"
    );
    let snapshot = host.snapshot_sliders().expect("the removed state");
    assert_eq!(
        snapshot.sink_name, "",
        "a removal clears the row (C++ semantics)"
    );
    assert_eq!(snapshot.left.battery, "—");

    // ---- 6. RECONNECTED: the device's information comes back.
    *cell.lock().unwrap() = connected_model();
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.left == expected_left_state())),
        "the reconnected device's full state restored"
    );

    host.destroy();
}
