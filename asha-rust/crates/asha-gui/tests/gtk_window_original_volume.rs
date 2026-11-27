// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ORIGINAL-design window's slider WRITE path: a value change
//! (the automation `set_volume`, which routes through the SAME
//! value-changed signal a user drag takes) reaches the application's
//! write channel, per side and per control, with the C++
//! `PendingEvent` coalescing — the first change of a burst applies
//! immediately, the trailing changes apply ONCE with the LAST value
//! after the throttle window.
//!
//! Run with `xvfb-run -a cargo test -p asha-gui --features gtk
//! --test gtk_window_original_volume`; without a display the test
//! reports itself skipped. GTK is initialized from one thread per
//! process, so this file drives exactly one host.
#![cfg(feature = "gtk")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_gui::original::{
    OriginalHost, OriginalHostConfig, VolumeActions, VolumeControl, VolumeSide,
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

type Recording = Arc<Mutex<Vec<(String, i64)>>>;

fn recorder() -> Recording {
    Arc::new(Mutex::new(Vec::new()))
}

#[test]
fn sliders_write_per_side_and_control_and_coalesce() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under xvfb-run for verification)");
        return;
    }
    let stream = recorder();
    let output: Arc<Mutex<Vec<(String, i64)>>> = Arc::new(Mutex::new(Vec::new()));
    let mic = recorder();
    // A short window so the coalescing check is quick; the discipline
    // is the same as the production 500 ms.
    const THROTTLE_MS: u64 = 120;

    let host = OriginalHost::new(OriginalHostConfig {
        title: "ASHA volume writes".to_owned(),
        model_feed: Arc::new(asha_gui::original::OriginalWindowModel::default),
        latency: None,
        volume: Some(VolumeActions {
            set_stream_volume: {
                let stream = Arc::clone(&stream);
                Arc::new(move |side, value| {
                    let tag = match side {
                        VolumeSide::Left => "left-stream",
                        VolumeSide::Right => "right-stream",
                    };
                    stream.lock().unwrap().push((tag.to_owned(), value));
                })
            },
            set_microphone_volume: {
                let mic = Arc::clone(&mic);
                Arc::new(move |side, value| {
                    let tag = match side {
                        VolumeSide::Left => "left-mic",
                        VolumeSide::Right => "right-mic",
                    };
                    mic.lock().unwrap().push((tag.to_owned(), value));
                })
            },
            set_output_volume: {
                let output = Arc::clone(&output);
                Arc::new(move |value| {
                    output.lock().unwrap().push(("output".to_owned(), value));
                })
            },
        }),
        combiner: None,
        volume_throttle_ms: THROTTLE_MS,
    });

    assert!(host.open(), "the window opened");
    assert_eq!(
        stream.lock().unwrap().len(),
        0,
        "the model-fed initial value never writes"
    );

    // The FIRST change of a burst applies immediately.
    host.set_volume(VolumeSide::Left, VolumeControl::Stream, -30);
    assert!(
        wait_for(2_000, || stream.lock().unwrap().len() == 1),
        "the first stream-volume change writes at once"
    );
    assert_eq!(
        stream.lock().unwrap().last().cloned(),
        Some(("left-stream".to_owned(), -30))
    );

    // A burst on the SAME control coalesces: only the LAST value
    // applies, once, after the window.
    host.set_volume(VolumeSide::Left, VolumeControl::Stream, -28);
    host.set_volume(VolumeSide::Left, VolumeControl::Stream, -26);
    host.set_volume(VolumeSide::Left, VolumeControl::Stream, -20);
    assert!(
        wait_for(2_000, || stream.lock().unwrap().len() == 2),
        "the burst coalesces into exactly one trailing write"
    );
    std::thread::sleep(Duration::from_millis(THROTTLE_MS * 2));
    assert_eq!(
        stream.lock().unwrap().len(),
        2,
        "no further writes after the burst settled"
    );
    assert_eq!(
        stream.lock().unwrap().last().cloned(),
        Some(("left-stream".to_owned(), -20)),
        "the coalesced write carries the LAST value"
    );

    // The OTHER side and the OTHER control have independent
    // throttles and both write.
    host.set_volume(VolumeSide::Right, VolumeControl::Stream, -45);
    host.set_volume(VolumeSide::Left, VolumeControl::Microphone, 200);
    assert!(
        wait_for(2_000, || {
            stream.lock().unwrap().len() == 3 && mic.lock().unwrap().len() == 1
        }),
        "the right stream and left microphone write independently"
    );
    assert_eq!(
        stream.lock().unwrap().last().cloned(),
        Some(("right-stream".to_owned(), -45))
    );
    assert_eq!(
        mic.lock().unwrap().last().cloned(),
        Some(("left-mic".to_owned(), 200))
    );

    // The clamping the C++ applies (stream -128..0, mic 0..255).
    host.set_volume(VolumeSide::Right, VolumeControl::Microphone, 999);
    assert!(
        wait_for(2_000, || mic.lock().unwrap().len() == 2),
        "the microphone write lands"
    );
    assert_eq!(
        mic.lock().unwrap().last().cloned(),
        Some(("right-mic".to_owned(), 255)),
        "a microphone value clamps to 255"
    );

    // The combined OUTPUT slider: the third volume domain — its
    // writes carry the percent (0..100) and never touch the stream or
    // microphone channels above.
    let stream_len = stream.lock().unwrap().len();
    let mic_len = mic.lock().unwrap().len();
    host.set_output_volume(50);
    assert!(
        wait_for(2_000, || output.lock().unwrap().len() == 1),
        "the output slider writes through the same throttle"
    );
    assert_eq!(
        output.lock().unwrap().last().cloned(),
        Some(("output".to_owned(), 50))
    );
    assert_eq!(
        stream.lock().unwrap().len(),
        stream_len,
        "an output write never becomes a stream-volume write"
    );
    assert_eq!(
        mic.lock().unwrap().len(),
        mic_len,
        "an output write never becomes a microphone write"
    );
    // A burst coalesces like the device sliders (the LAST value wins).
    host.set_output_volume(60);
    host.set_output_volume(70);
    std::thread::sleep(Duration::from_millis(THROTTLE_MS * 2));
    assert!(
        wait_for(2_000, || output.lock().unwrap().len() == 2),
        "the coalesced output write lands"
    );
    assert_eq!(
        output.lock().unwrap().last().cloned(),
        Some(("output".to_owned(), 70))
    );

    // Closing the window stops the writes (the automation path finds
    // no sliders; a rebuild on reopen resets the throttles).
    host.close();
    assert!(wait_for(2_000, || !host.is_open()));
    let before = stream.lock().unwrap().len();
    host.set_volume(VolumeSide::Left, VolumeControl::Stream, -10);
    std::thread::sleep(Duration::from_millis(THROTTLE_MS * 2));
    assert_eq!(
        stream.lock().unwrap().len(),
        before,
        "a closed window has no live sliders to write through"
    );

    host.destroy();
}
