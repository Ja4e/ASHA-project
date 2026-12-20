// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ORIGINAL-design window WITH the latency block
//! (`GTK.SHOW_LATENCY_CONTROLS` on): the C++ volume grid plus the
//! PYTHON design's latency block (heading + two spin buttons +
//! Apply/Reset) in the ONE window, driven under a virtual X display
//! (Xvfb). The window really MAPS on the X server (counted through
//! libX11 — see `gtk_window_original` for the volume-only default,
//! which must NOT show the latency block).
//!
//! Run with `xvfb-run -a cargo test -p asha-gui --features gtk
//! --test gtk_window_original_latency`; without a display the test
//! reports itself skipped. GTK is initialized from one thread per
//! process, so this file drives exactly one host.
#![cfg(feature = "gtk")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_gui::original::{
    LatencyActions, LatencyBlock, OriginalDeviceModel, OriginalHost, OriginalHostConfig,
    OriginalWindowModel,
};

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Count the root window's VIEWABLE (mapped) children through
/// libX11, independent of GTK (copied from `gtk_window_original`;
/// `None` degrades the X-level check away).
fn viewable_root_children() -> Option<usize> {
    let script = r#"
import ctypes, sys
try:
    x11 = ctypes.CDLL("libX11.so.6")
except OSError:
    print("no-xlib"); sys.exit(0)
class XWindowAttributes(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_int), ("y", ctypes.c_int),
        ("width", ctypes.c_int), ("height", ctypes.c_int),
        ("border_width", ctypes.c_int), ("depth", ctypes.c_int),
        ("visual", ctypes.c_void_p), ("root", ctypes.c_ulong),
        ("class", ctypes.c_int), ("bit_gravity", ctypes.c_int),
        ("win_gravity", ctypes.c_int), ("backing_store", ctypes.c_int),
        ("backing_planes", ctypes.c_ulong), ("backing_pixel", ctypes.c_ulong),
        ("save_under", ctypes.c_int), ("colormap", ctypes.c_ulong),
        ("map_installed", ctypes.c_int), ("map_state", ctypes.c_int),
        ("all_event_masks", ctypes.c_ulong), ("your_event_mask", ctypes.c_ulong),
        ("do_not_propagate_mask", ctypes.c_long), ("override_redirect", ctypes.c_int),
        ("screen", ctypes.c_void_p),
    ]
x11.XOpenDisplay.restype = ctypes.c_void_p
dpy = x11.XOpenDisplay(None)
if not dpy:
    print("no-display"); sys.exit(0)
root = x11.XDefaultRootWindow(dpy)
children = ctypes.POINTER(ctypes.c_ulong)()
r = ctypes.c_ulong(); p = ctypes.c_ulong(); n = ctypes.c_uint()
if x11.XQueryTree(dpy, root, ctypes.byref(r), ctypes.byref(p),
                  ctypes.byref(children), ctypes.byref(n)) == 0:
    print("no-tree"); sys.exit(0)
viewable = 0
attrs = XWindowAttributes()
for i in range(n.value):
    w = children[i]
    if x11.XGetWindowAttributes(dpy, w, ctypes.byref(attrs)) != 0:
        if attrs.map_state == 2:  # IsViewable
            viewable += 1
print(f"viewable {viewable}")
"#;
    let out = std::process::Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(script)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    text.strip_prefix("viewable ").and_then(|n| n.parse().ok())
}

fn wait_until(deadline_ms: u64, pred: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn original_window_with_latency_block_maps_and_reopens() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under xvfb-run for verification)");
        return;
    }
    // The fake latency wiring: live (34, 0), defaults (40, 40), every
    // apply accepted and recorded.
    let applied: Arc<Mutex<Vec<(i64, i64)>>> = Arc::new(Mutex::new(Vec::new()));
    let feeds = Arc::new(AtomicUsize::new(0));
    let feeds_in_feed = Arc::clone(&feeds);
    let feed = move || {
        let n = feeds_in_feed.fetch_add(1, Ordering::SeqCst);
        OriginalWindowModel {
            sink_name: format!("asha_test_{n:x}"),
            hisync: Some(0xabcd),
            reconnect_rssi: Some(-70),
            left: OriginalDeviceModel {
                mic_supported: false,
                identity: String::new(),
                alias: format!("LeftAid{n}"),
                battery: Some(88),
                rssi: Some(-61),
                stream_volume: Some(-30),
                mic_volume: Some(200),
                streaming: true,
                last_error: None,
            },
            right: OriginalDeviceModel::blank(),
            ..OriginalWindowModel::default()
        }
    };
    let actions = LatencyActions {
        get: Arc::new(|| (34, 0)),
        apply: {
            let applied = Arc::clone(&applied);
            Arc::new(move |a: i64, b: i64| {
                applied.lock().unwrap().push((a, b));
                true
            })
        },
        defaults: Arc::new(|| (40, 40)),
    };
    let host = OriginalHost::new(OriginalHostConfig {
        icon_name: "asha-manager".to_owned(),
        window_min_width: 360,
        window_width: -1,
        window_height: -1,
        show_microphone: true,
        title: "ASHA Devices + latency".to_owned(),
        model_feed: Arc::new(feed),
        // GTK.SHOW_LATENCY_CONTROLS on: the Python design's latency
        // block rides in the SAME window as the C++ volume grid.
        latency: Some((test_latency_block(), actions)),
        volume: None,
        combiner: None,
        volume_throttle_ms: 500,
        session: None,
        setup: None,
    });

    assert!(
        host.latency_controls_visible(),
        "the block is in the window"
    );
    let baseline = viewable_root_children();
    assert!(host.open(), "the window opened");
    assert!(host.is_open());
    if let Some(base) = baseline {
        assert_eq!(
            viewable_root_children(),
            Some(base + 1),
            "the volume+latency window really MAPS on the X server"
        );
    }

    // Close destroys the window (backend unaffected); reopen rebuilds
    // it with the re-fed model.
    host.close();
    if let Some(base) = baseline {
        assert!(
            wait_until(2_000, || !host.is_open()
                && viewable_root_children() == Some(base)),
            "the window is gone from the X server after close"
        );
    }
    assert!(host.open(), "the window reopened");
    assert!(host.is_open());
    if let Some(base) = baseline {
        assert!(
            wait_until(2_000, || viewable_root_children() == Some(base + 1)),
            "the window is viewable again after reopen"
        );
    }
    assert_eq!(
        feeds.load(Ordering::SeqCst),
        2,
        "the model re-fed on reopen"
    );

    host.destroy();
    assert!(!host.is_open());
    assert!(
        wait_until(2_000, || !host.open()),
        "open after destroy must fail fast (GTK cannot re-initialize)"
    );
    // No click happened in this headless run: the wiring is exercised
    // by the app-level suites through the same services.
    assert!(
        applied.lock().unwrap().is_empty(),
        "no spurious applies without a click"
    );
}

/// A deterministic block for tests (the registry defaults' shape).
fn test_latency_block() -> LatencyBlock {
    LatencyBlock {
        heading: "Latency Settings (ms)".to_owned(),
        min: 0,
        max: 500,
        step: 1,
        apply_label: "Apply".to_owned(),
        reset_label: "Reset".to_owned(),
        reset_tooltip: String::new(),
    }
}
