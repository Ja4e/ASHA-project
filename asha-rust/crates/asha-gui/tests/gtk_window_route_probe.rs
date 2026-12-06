// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ORIGINAL-design window's ROUTE-PROBE DIAGNOSTIC: a genuine
//! system-mode route-probe failure is VISIBLE in the window (the
//! notice label), an absent default sink never shows one, the notice
//! follows the fed model in place (no grid rebuild), and a healthy
//! probe hides it again. The model feed is the same channel the
//! application's `model_feed` closure drives.
//!
//! Run with `DISPLAY=:99 cargo test -p asha-gui --features gtk --test
//! gtk_window_route_probe` (an Xvfb display); without a display the
//! test reports itself skipped.
#![cfg(feature = "gtk")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_gui::original::{OriginalHost, OriginalHostConfig, OriginalWindowModel};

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

type ModelCell = Arc<Mutex<OriginalWindowModel>>;

fn host_with(cell: &ModelCell) -> OriginalHost {
    let cell = Arc::clone(cell);
    OriginalHost::new(OriginalHostConfig {
        title: "ASHA Manager".to_owned(),
        model_feed: Arc::new(move || cell.lock().unwrap().clone()),
        latency: None,
        volume: None,
        combiner: None,
        volume_throttle_ms: 500,
        session: None,
    })
}

#[test]
fn the_route_probe_notice_appears_updates_and_clears_in_place() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under Xvfb for verification)");
        return;
    }
    let cell: ModelCell = Arc::new(Mutex::new(OriginalWindowModel::default()));
    let host = host_with(&cell);
    assert!(host.open(), "the window opened");

    // ---- 1. HEALTHY (no diagnostic): the notice label is HIDDEN.
    let snapshot = host.snapshot_sliders().expect("the widget state read");
    assert_eq!(
        snapshot.route_probe_notice, None,
        "a healthy probe shows no notice"
    );
    let builds_before = snapshot.rebuild_count;

    // ---- 2. A GENUINE PROBE FAILURE: the fed model carries the
    // notice (exactly what the application's model_feed fills from
    // the authority's probe_diagnostic()); the label SHOWS it.
    let notice = "The default audio output could not be looked up (connection refused); \
                  the output volume is not being tracked.";
    {
        let mut model = cell.lock().unwrap();
        model.route_probe_diagnostic = Some(notice.to_owned());
    }
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.route_probe_notice.as_deref() == Some(notice))),
        "the failure notice becomes visible"
    );
    // IN PLACE: an ordinary status update must not rebuild the grid.
    let mid = host.snapshot_sliders().expect("the widget state read");
    assert_eq!(
        mid.rebuild_count, builds_before,
        "the notice swap is an in-place label update, not a rebuild"
    );

    // ---- 3. THE NOTICE CHANGES (a different failure): the label
    // follows the new text, still in place.
    let notice2 = "The default audio output 'primary' could not be read (timeout); \
                   its volume state is unknown until the next audio event.";
    {
        let mut model = cell.lock().unwrap();
        model.route_probe_diagnostic = Some(notice2.to_owned());
    }
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || {
            host.snapshot_sliders()
                .is_some_and(|s| s.route_probe_notice.as_deref() == Some(notice2))
        }),
        "a changed failure replaces the notice text"
    );

    // ---- 4. HEALTHY AGAIN: the notice is hidden (an absent default
    // sink also feeds None — the same hidden state; the distinction
    // lives in the authority, which never sets the field for it).
    {
        let mut model = cell.lock().unwrap();
        model.route_probe_diagnostic = None;
    }
    host.refresh_from_feed();
    assert!(
        wait_for(2_000, || host
            .snapshot_sliders()
            .is_some_and(|s| s.route_probe_notice.is_none())),
        "a healthy probe hides the notice"
    );
    let end = host.snapshot_sliders().expect("the widget state read");
    assert_eq!(
        end.rebuild_count, builds_before,
        "the whole notice lifecycle never rebuilt the grid"
    );

    host.destroy();
}
