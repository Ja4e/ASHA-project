// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ORIGINAL-design GTK4 window (the C++ `MainWindow.cxx` grid
//! port), driven under a virtual X display (Xvfb): the window really
//! MAPS on the X server (counted through libX11 itself, not GTK's own
//! bookkeeping — a window that no main loop iterates is never mapped,
//! which is exactly the regression this guards), survives an
//! application-side close, reopens with a freshly fed model, and
//! `destroy` stops the GUI thread for good.
//!
//! Run with `xvfb-run -a cargo test -p asha-gui --features gtk
//! --test gtk_window_original`; without a display the test reports
//! itself skipped. The X-level check needs `python3` with libX11 —
//! when either is missing the GTK-level assertions still run.
//!
//! GTK is initialized from one thread per process, so this file
//! drives exactly one host (as in production).
#![cfg(feature = "gtk")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use asha_gui::original::{
    OriginalDeviceModel, OriginalHost, OriginalHostConfig, OriginalWindowModel,
};

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Count the root window's VIEWABLE (mapped) children through
/// libX11, independent of GTK. `None` when python3/libX11/the
/// display are unavailable (the check degrades away).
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
fn original_window_maps_closes_and_reopens_on_a_real_display() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under xvfb-run for verification)");
        return;
    }
    // The model feeder: populated sides, and a different alias on the
    // SECOND feed so the reopen visibly refreshes the content.
    let feeds = Arc::new(AtomicUsize::new(0));
    let feeds_in_feed = Arc::clone(&feeds);
    let feed = move || {
        let n = feeds_in_feed.fetch_add(1, Ordering::SeqCst);
        OriginalWindowModel {
            sink_name: format!("asha_test_{n:x}"),
            hisync: Some(0xabcd),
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
            right: OriginalDeviceModel {
                mic_supported: false,
                identity: String::new(),
                alias: String::new(),
                ..OriginalDeviceModel::default()
            },
            ..OriginalWindowModel::default()
        }
    };
    let host = OriginalHost::new(OriginalHostConfig {
        icon_name: "asha-manager".to_owned(),
        window_min_width: 360,
        window_width: -1,
        window_height: -1,
        show_microphone: true,
        title: "ASHA Devices".to_owned(),
        model_feed: Arc::new(feed),
        // No latency block: the default window is the C++ volume
        // design only (GTK.SHOW_LATENCY_CONTROLS off).
        latency: None,
        volume: None,
        combiner: None,
        volume_throttle_ms: 500,
        session: None,
        setup: None,
    });
    let baseline = viewable_root_children();

    // The FIRST open must report an honest success: it waits for the
    // window's actual MAP, not just a created widget.
    assert!(host.open(), "the original window opened");
    assert!(host.is_open());
    if let Some(base) = baseline {
        assert_eq!(
            viewable_root_children(),
            Some(base + 1),
            "the window really MAPS on the X server (a main loop must \
             iterate for present() to take effect)"
        );
    }

    // The application-side close (the same path a user close takes):
    // the window is DESTROYED (gone from the X server), the GUI
    // thread keeps running.
    host.close();
    if let Some(base) = baseline {
        assert!(
            wait_until(2_000, || !host.is_open()
                && viewable_root_children() == Some(base)),
            "the window is gone from the X server after close"
        );
    }
    assert!(wait_until(2_000, || !host.is_open()), "the window closed");

    // The reopen (the second instance's GUI-reopen request): the
    // window is BUILT FRESH with a re-fed model.
    assert!(host.open(), "the original window reopened");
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

    // Teardown: the GUI thread stops; GTK cannot re-init in this
    // process, so a later open honestly fails instead of pretending.
    host.destroy();
    assert!(!host.is_open());
    assert!(
        wait_until(2_000, || !host.open()),
        "open after destroy must fail fast (GTK cannot re-initialize)"
    );
}
