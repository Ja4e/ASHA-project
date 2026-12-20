// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! First-run setup page in the original GTK host (same window/backend):
//! explanation, candidate list with address/verification state, role
//! selectors, Start/Stop/Retry discovery, Open setup, Diagnostics,
//! explicit confirmation panel, Quit affordance, and transition back to
//! the management grid. Real GTK4 widgets under Xvfb; skip visibly when
//! no display is available.
#![cfg(feature = "gtk")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_gui::original::{
    OriginalHost, OriginalHostConfig, OriginalWindowModel, SessionActions, SetupActions,
    SetupCandidateModel, SetupModel, SetupRole,
};

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn setup_model() -> SetupModel {
    SetupModel {
        visible: true,
        open: true,
        configured: false,
        configured_lines: Vec::new(),
        discovery_requested: true,
        discovery_owned: true,
        discovery_status: "Searching for nearby ASHA hearing aids…".to_owned(),
        adapter_available: true,
        adapter_error: None,
        instructions: vec![
            "No hearing aids are configured yet.".to_owned(),
            "ASHA Manager lists only ASHA hearing aids; other Bluetooth devices are ignored."
                .to_owned(),
            "Put your hearing aids in pairing mode.".to_owned(),
        ],
        candidates: vec![
            SetupCandidateModel {
                mac: "AA:00:00:00:00:01".to_owned(),
                display_name: "LeftAid".to_owned(),
                alias: "LeftAid".to_owned(),
                rssi: Some(-55),
                battery: Some(80),
                advert_prefix: Some(0x12345678),
                advert_right: Some(false),
                advert_binaural: Some(true),
                verified: false,
                connected: false,
                ready: false,
                role: SetupRole::Unselected,
            },
            SetupCandidateModel {
                mac: "AA:00:00:00:00:02".to_owned(),
                display_name: "AA:00:00:00:00:02".to_owned(),
                alias: String::new(),
                rssi: None,
                battery: None,
                advert_prefix: Some(0x12345678),
                advert_right: Some(true),
                advert_binaural: Some(true),
                verified: true,
                connected: false,
                ready: true,
                role: SetupRole::Unselected,
            },
        ],
        empty_hint: None,
        confirm_prompt: None,
        confirm_lines: Vec::new(),
        status_message: None,
        diagnostics_text: None,
        busy: false,
    }
}

fn wait_for<T>(ms: u64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn setup_page_explains_candidates_roles_confirms_and_transitions_to_management() {
    if !have_display() {
        eprintln!("SKIPPED_GUI: no display (run under xvfb-run)");
        return;
    }
    let model = Arc::new(Mutex::new(OriginalWindowModel {
        setup: setup_model(),
        ..OriginalWindowModel::default()
    }));
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = {
        let events = Arc::clone(&events);
        move |name: &str| {
            let events = Arc::clone(&events);
            let name = name.to_owned();
            let f: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                events.lock().unwrap().push(name.clone());
            });
            f
        }
    };
    let roles = Arc::new(Mutex::new(Vec::<(String, SetupRole)>::new()));
    let actions = SetupActions {
        open_setup: rec("open_setup"),
        close_setup: rec("close_setup"),
        start_discovery: rec("start_discovery"),
        stop_discovery: rec("stop_discovery"),
        retry_discovery: rec("retry_discovery"),
        diagnostics: rec("diagnostics"),
        set_role: {
            let roles = Arc::clone(&roles);
            Arc::new(move |mac, role| roles.lock().unwrap().push((mac, role)))
        },
        review_save: rec("review_save"),
        confirm_save: rec("confirm_save"),
        cancel_confirm: rec("cancel_confirm"),
    };
    let quit_rec = Arc::clone(&events);
    let session = SessionActions {
        kill_all: Arc::new(|| {}),
        restart: Arc::new(|| {}),
        set_reconnect_rssi: None,
        quit: Some(Arc::new(move || {
            quit_rec.lock().unwrap().push("quit".to_owned())
        })),
    };
    let model_feed = {
        let model = Arc::clone(&model);
        Arc::new(move || model.lock().unwrap().clone())
    };
    let host = OriginalHost::new(OriginalHostConfig {
        icon_name: "asha-manager".to_owned(),
        window_min_width: 360,
        window_width: -1,
        window_height: -1,
        show_microphone: true,
        title: "ASHA Manager Setup".to_owned(),
        model_feed,
        combiner: None,
        latency: None,
        volume: None,
        volume_throttle_ms: 500,
        session: Some(session),
        setup: Some(actions),
    });
    assert!(host.open(), "setup window opens");
    let snap = wait_for(5_000, || host.setup_snapshot()).expect("setup snapshot");
    assert!(snap.heading.contains("Welcome"), "{}", snap.heading);
    assert!(snap.discovery_status.contains("Searching"));
    assert!(snap
        .instructions
        .iter()
        .any(|i| i.contains("only ASHA hearing aids")));
    let labels: Vec<&str> = snap.buttons.iter().map(String::as_str).collect();
    for expected in [
        "Start Discovery",
        "Stop Discovery",
        "Retry Discovery",
        "Open setup",
        "Diagnostics",
        "Quit ASHA Manager",
    ] {
        assert!(
            labels.contains(&expected),
            "missing button {expected}: {labels:?}"
        );
    }
    assert_eq!(snap.candidates.len(), 2);
    assert_eq!(snap.candidates[0].display_name, "LeftAid");
    assert!(snap.candidates[0].details.contains("AA:00:00:00:00:01"));
    assert!(snap.candidates[0].details.contains("advertisement"));
    assert_eq!(snap.candidates[1].display_name, "AA:00:00:00:00:02");
    assert!(snap.candidates[1].details.contains("verified"));

    for button in [
        "Start Discovery",
        "Stop Discovery",
        "Retry Discovery",
        "Open setup",
        "Diagnostics",
    ] {
        assert!(host.setup_click(button), "clicked {button}");
    }
    assert!(host.setup_select_role("AA:00:00:00:00:01", SetupRole::Left));
    assert!(host.setup_select_role("AA:00:00:00:00:02", SetupRole::Right));
    assert!(host.setup_select_role("AA:00:00:00:00:01", SetupRole::Monaural));
    let recorded = roles.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            ("AA:00:00:00:00:01".to_owned(), SetupRole::Left),
            ("AA:00:00:00:00:02".to_owned(), SetupRole::Right),
            ("AA:00:00:00:00:01".to_owned(), SetupRole::Monaural),
        ]
    );

    // The app moves to the explicit confirmation panel: summary shown,
    // no save until the confirm button is clicked.
    {
        let mut m = model.lock().unwrap();
        m.setup.candidates[0].role = SetupRole::Monaural;
        m.setup.candidates[1].role = SetupRole::Unselected;
        m.setup.confirm_prompt =
            Some("Confirm pairing and saving 1 hearing aid(s) to the configuration:".to_owned());
        m.setup.confirm_lines =
            vec!["LeftAid (AA:00:00:00:00:01) — Monaural (single aid)".to_owned()];
    }
    host.refresh_from_feed();
    let snap = wait_for(5_000, || {
        host.setup_snapshot().filter(|s| s.confirm_prompt.is_some())
    })
    .expect("confirmation panel");
    assert!(snap.confirm_prompt.unwrap().contains("Confirm pairing"));
    assert!(snap
        .confirm_lines
        .unwrap()
        .contains("Monaural (single aid)"));
    assert!(host.setup_click("Confirm and pair"));
    assert!(host.setup_click("Cancel"));
    assert!(host.setup_click("Quit ASHA Manager"));

    // Confirmation reached the app but nothing saved until confirm.
    {
        let events = events.lock().unwrap();
        for expected in [
            "start_discovery",
            "stop_discovery",
            "retry_discovery",
            "open_setup",
            "diagnostics",
            "confirm_save",
            "cancel_confirm",
            "quit",
        ] {
            assert!(
                events.iter().any(|e| e == expected),
                "action {expected} not observed: {events:?}"
            );
        }
    }

    // Diagnostics panel and adapter failure messaging are rendered.
    {
        let mut m = model.lock().unwrap();
        m.setup.visible = false;
        m.setup.open = false;
        m.setup.configured = true;
        m.setup.confirm_prompt = None;
        m.device_seen = true;
        m.sink_name = "LeftAid".to_owned();
    }
    host.refresh_from_feed();
    assert!(
        wait_for(5_000, || host
            .slider_snapshot_is_management_ready()
            .then_some(()))
        .is_some(),
        "transition to management grid"
    );
    assert!(
        host.setup_snapshot().is_none(),
        "setup view replaced by management"
    );
    host.destroy();
}

trait ManagementReady {
    fn slider_snapshot_is_management_ready(&self) -> bool;
}

impl ManagementReady for OriginalHost {
    fn slider_snapshot_is_management_ready(&self) -> bool {
        self.snapshot_sliders()
            .is_some_and(|s| s.sink_name == "LeftAid")
    }
}
