// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The window's behavior without any widget (`GtkUIManager`'s logic):
//! text formatting, the GATT request/status protocol, latency apply and
//! reset. The GTK layer asks this model what to show and does nothing
//! else, so every decision is unit-testable without a display.

use std::sync::{Arc, Mutex};

use asha_core::events::Event;
use asha_core::poison::PoisonPolicy;
use asha_core::EventBus;

use crate::services::GuiServices;
use crate::settings::{render_template, valid_volume, GuiSettings};

/// Initial content of the GATT volume entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryInit {
    pub text: String,
    pub placeholder: String,
    pub tooltip: String,
}

/// What a click on "Trigger GATT" produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerResult {
    /// Status text for the label (always set).
    pub status: String,
    /// The request id when a trigger event was published.
    pub request_id: Option<i64>,
}

/// What a `ManualGattResult` means for the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultAction {
    /// Readiness changed: recompute the readiness text (unless a request is showing).
    RefreshReadiness,
    /// Show this text on the status label.
    Status(String),
    /// A stale request id: ignore.
    Ignore,
}

/// Result of applying (or resetting) the latency controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub applied: bool,
    /// On a refused apply, the values the spin buttons must show again.
    pub restore: Option<(i64, i64)>,
}

struct State {
    gatt_request_seq: i64,
    gatt_has_request: bool,
}

pub struct GuiModel {
    pub settings: GuiSettings,
    services: Arc<dyn GuiServices>,
    events: Arc<EventBus>,
    state: Mutex<State>,
}

impl GuiModel {
    pub fn new(
        settings: GuiSettings,
        services: Arc<dyn GuiServices>,
        events: Arc<EventBus>,
    ) -> Self {
        Self {
            settings,
            services,
            events,
            state: Mutex::new(State {
                gatt_request_seq: 0,
                gatt_has_request: false,
            }),
        }
    }

    pub fn services(&self) -> &Arc<dyn GuiServices> {
        &self.services
    }

    /// `_update_device_list` text.
    pub fn devices_text(&self) -> String {
        let devices = self.services.connected_devices();
        if devices.is_empty() {
            return self.settings.devices_none_text.clone();
        }
        let listed: Vec<String> = devices
            .iter()
            .map(|d| format!("{} ({})", d.name, d.dtype))
            .collect();
        format!("{}{}", self.settings.devices_prefix, listed.join(", "))
    }

    /// `_gatt_ready_text`: the controller's decision plus the entry
    /// check (a ready controller with an invalid entry is not ready).
    pub fn gatt_ready_text(&self, entry_text: Option<&str>) -> String {
        let Some(readiness) = self.services.gatt_readiness() else {
            return self.settings.gatt_unavailable_text.clone();
        };
        if readiness.ready {
            if let Some(entry) = entry_text {
                if !valid_volume(entry.trim()) {
                    return self.settings.gatt_entry_invalid_text.clone();
                }
            }
        }
        readiness.text
    }

    /// `_initialize_gatt_config_value`: prefill the intended automatic
    /// value; this is not write confirmation.
    pub fn initial_gatt_entry(&self) -> EntryInit {
        let configured = self.services.configured_gatt_volume();
        let value = configured.trim();
        let tooltip = self.settings.gatt_volume_tooltip.clone();
        if valid_volume(value) {
            let digits = value
                .strip_prefix("0x")
                .or_else(|| value.strip_prefix("0X"))
                .unwrap_or(value);
            let byte = u8::from_str_radix(digits, 16).unwrap_or(0);
            EntryInit {
                text: format!("0x{byte:02X}"),
                placeholder: String::new(),
                tooltip,
            }
        } else {
            EntryInit {
                text: String::new(),
                placeholder: self.settings.gatt_invalid_placeholder.clone(),
                tooltip,
            }
        }
    }

    /// A refreshed readiness label is shown only while no request of
    /// this window is displayed.
    pub fn readiness_label_applies(&self) -> bool {
        !self.state.lock_recover().gatt_has_request
    }

    /// The request-status label starts out showing readiness again.
    pub fn reset_request_state(&self) {
        self.state.lock_recover().gatt_has_request = false;
    }

    pub fn current_request_seq(&self) -> i64 {
        self.state.lock_recover().gatt_request_seq
    }

    /// `_on_trigger_gatt`.
    pub fn trigger_gatt(&self, entry_text: &str) -> TriggerResult {
        let volume = entry_text.trim();
        let mut state = self.state.lock_recover();
        state.gatt_has_request = true;
        if volume.is_empty() {
            return TriggerResult {
                status: self.settings.gatt_empty_entry_status.clone(),
                request_id: None,
            };
        }
        if !valid_volume(volume) {
            tracing::warn!("Invalid GATT volume hex from GTK: {volume}");
            return TriggerResult {
                status: self.settings.gatt_invalid_entry_status.clone(),
                request_id: None,
            };
        }
        state.gatt_request_seq += 1;
        let request_id = state.gatt_request_seq;
        drop(state);
        let status = render_template(
            &self.settings.gatt_queued_template,
            &[("volume", volume.to_owned())],
        )
        .unwrap_or_else(|e| e);
        self.events.publish(&Event::ManualGattTrigger {
            volume: volume.to_owned(),
            request_id,
        });
        tracing::debug!(target: "gatt", "[MANUAL-GATT] request queued from GTK: {volume}");
        TriggerResult {
            status,
            request_id: Some(request_id),
        }
    }

    /// `_on_manual_gatt_result` + `_set_gatt_status`: aggregate results
    /// only ever replace the label for the CURRENT request id.
    pub fn on_manual_gatt_result(
        &self,
        state: &str,
        message: &str,
        request_id: i64,
    ) -> ResultAction {
        if state == "readiness" {
            return ResultAction::RefreshReadiness;
        }
        if request_id != self.current_request_seq() {
            return ResultAction::Ignore;
        }
        ResultAction::Status(message.to_owned())
    }

    /// `_apply_latency_values` (the change-handler path).
    pub fn apply_latency(&self, lat1: i64, lat2: i64) -> ApplyOutcome {
        let applied = self.services.apply_latency_pair(lat1, lat2);
        if applied {
            ApplyOutcome {
                applied: true,
                restore: None,
            }
        } else {
            tracing::error!(
                "Latency controls not applied; previous session configuration retained"
            );
            ApplyOutcome {
                applied: false,
                restore: Some(self.services.latencies()),
            }
        }
    }

    /// `_on_reset`: the configured startup values, applied as a pair.
    pub fn reset_latency(&self) -> ((i64, i64), ApplyOutcome) {
        self.reset_latency_with(|_, _| {})
    }

    /// Like [`reset_latency`](Self::reset_latency); `show` is called with
    /// the defaults BEFORE they are applied (the controls show them first).
    pub fn reset_latency_with(&self, show: impl FnOnce(i64, i64)) -> ((i64, i64), ApplyOutcome) {
        let defaults = self.services.latency_defaults();
        show(defaults.0, defaults.1);
        (defaults, self.apply_latency(defaults.0, defaults.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{ConnectedDevice, GattReadiness};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Fake {
        devices: Mutex<Vec<ConnectedDevice>>,
        readiness: Mutex<Option<GattReadiness>>,
        accept: AtomicBool,
        applied: Mutex<Vec<(i64, i64)>>,
        volume: Mutex<String>,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                devices: Mutex::new(vec![]),
                readiness: Mutex::new(None),
                accept: AtomicBool::new(true),
                applied: Mutex::new(vec![]),
                volume: Mutex::new("0xff".to_owned()),
            })
        }
    }

    impl GuiServices for Fake {
        fn connected_devices(&self) -> Vec<ConnectedDevice> {
            self.devices.lock().unwrap().clone()
        }
        fn latencies(&self) -> (i64, i64) {
            (11, 22)
        }
        fn apply_latency_pair(&self, a: i64, b: i64) -> bool {
            self.applied.lock().unwrap().push((a, b));
            self.accept.load(Ordering::SeqCst)
        }
        fn latency_defaults(&self) -> (i64, i64) {
            (100, 200)
        }
        fn configured_gatt_volume(&self) -> String {
            self.volume.lock().unwrap().clone()
        }
        fn gatt_readiness(&self) -> Option<GattReadiness> {
            self.readiness.lock().unwrap().clone()
        }
    }

    pub(crate) fn test_settings() -> GuiSettings {
        GuiSettings {
            widget_create_timeout: 5.0,
            widget_poll_interval: 0.05,
            restart_close_timeout: 3.0,
            thread_join_timeout: 3.0,
            keep_on_reconnect: false,
            application_id: "com.asha.manager".into(),
            window_title: "ASHA Manager".into(),
            window_width: 300,
            window_height: 200,
            margin: 10,
            latency_min: 0,
            latency_max: 500,
            latency_step: 1,
            layout_spacing: 10,
            gatt_volume_entry_max_len: 10,
            window_ready_poll_slice: 0.1,
            gatt_row_max_width: 480,
            gatt_only_title: "ASHA Manager".into(),
            ui_poll_interval: 0.1,
            restart_button_label: "Restart GUI".into(),
            devices_none_text: "Devices: none".into(),
            devices_prefix: "Devices: ".into(),
            apply_button_label: "Apply".into(),
            reset_button_label: "Reset to startup".into(),
            reset_button_tooltip: "tt".into(),
            latency_heading: "Latency Settings (ms)".into(),
            gatt_volume_heading: "GATT Volume (hex)".into(),
            gatt_trigger_label: "Trigger GATT".into(),
            gatt_invalid_placeholder: "Invalid configured volume".into(),
            gatt_volume_tooltip: "Configured automatic ASHA volume".into(),
            gatt_mixed_placeholder: "Different device values".into(),
            gatt_unreadable_placeholder: "Read unavailable".into(),
            gatt_applied_tooltip_header: "Last applied:".into(),
            gatt_unavailable_text: "Not ready: manual GATT controller unavailable".into(),
            gatt_entry_invalid_text: "Not ready: enter one hex byte".into(),
            gatt_empty_entry_status: "Enter a hex volume value".into(),
            gatt_invalid_entry_status: "Enter one hex byte, e.g. 0xE0".into(),
            gatt_queued_template: "Queued: {volume}".into(),
            factory_window_title: "ASHA Manager".into(),
        }
    }

    fn model(fake: &Arc<Fake>) -> (GuiModel, Arc<EventBus>) {
        let bus = Arc::new(EventBus::new());
        (
            GuiModel::new(
                test_settings(),
                fake.clone() as Arc<dyn GuiServices>,
                bus.clone(),
            ),
            bus,
        )
    }

    #[test]
    fn device_list_text() {
        let fake = Fake::new();
        let (m, _) = model(&fake);
        assert_eq!(m.devices_text(), "Devices: none");
        *fake.devices.lock().unwrap() = vec![
            ConnectedDevice {
                mac: "A".into(),
                name: "Left".into(),
                dtype: "primary".into(),
            },
            ConnectedDevice {
                mac: "B".into(),
                name: "Right".into(),
                dtype: "secondary".into(),
            },
        ];
        assert_eq!(
            m.devices_text(),
            "Devices: Left (primary), Right (secondary)"
        );
    }

    #[test]
    fn readiness_text_uses_the_flag_and_the_entry() {
        let fake = Fake::new();
        let (m, _) = model(&fake);
        assert_eq!(
            m.gatt_ready_text(Some("0xE0")),
            "Not ready: manual GATT controller unavailable"
        );
        *fake.readiness.lock().unwrap() = Some(GattReadiness {
            text: "Ready: go".into(),
            ready: true,
        });
        assert_eq!(m.gatt_ready_text(Some("0xE0")), "Ready: go");
        assert_eq!(
            m.gatt_ready_text(Some("zz")),
            "Not ready: enter one hex byte"
        );
        assert_eq!(m.gatt_ready_text(None), "Ready: go");
        *fake.readiness.lock().unwrap() = Some(GattReadiness {
            text: "Not ready: busy".into(),
            ready: false,
        });
        assert_eq!(m.gatt_ready_text(Some("zz")), "Not ready: busy");
    }

    #[test]
    fn initial_entry_formats_or_flags_the_configured_volume() {
        let fake = Fake::new();
        let (m, _) = model(&fake);
        let init = m.initial_gatt_entry();
        assert_eq!(
            (init.text.as_str(), init.placeholder.as_str()),
            ("0xFF", "")
        );
        *fake.volume.lock().unwrap() = " e0 ".into();
        assert_eq!(m.initial_gatt_entry().text, "0xE0");
        *fake.volume.lock().unwrap() = "nope".into();
        let init = m.initial_gatt_entry();
        assert_eq!(init.text, "");
        assert_eq!(init.placeholder, "Invalid configured volume");
        assert_eq!(init.tooltip, "Configured automatic ASHA volume");
    }

    #[test]
    fn trigger_protocol_and_stale_results() {
        let fake = Fake::new();
        let (m, bus) = model(&fake);
        let seen: Arc<Mutex<Vec<(String, i64)>>> = Arc::new(Mutex::new(vec![]));
        let s = seen.clone();
        let _sub = bus.subscribe("ManualGattTrigger", move |e| {
            if let Event::ManualGattTrigger { volume, request_id } = e {
                s.lock().unwrap().push((volume.clone(), *request_id));
            }
        });
        assert_eq!(m.trigger_gatt("  ").status, "Enter a hex volume value");
        assert!(!m.readiness_label_applies(), "a request is now showing");
        assert_eq!(
            m.trigger_gatt("12345").status,
            "Enter one hex byte, e.g. 0xE0"
        );
        assert!(seen.lock().unwrap().is_empty());
        let t = m.trigger_gatt(" 0xE0 ");
        assert_eq!((t.status.as_str(), t.request_id), ("Queued: 0xE0", Some(1)));
        let t2 = m.trigger_gatt("E1");
        assert_eq!(t2.request_id, Some(2));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("0xE0".to_owned(), 1), ("E1".to_owned(), 2)]
        );
        // Only the newest request may update the label.
        assert_eq!(
            m.on_manual_gatt_result("completed", "old", 1),
            ResultAction::Ignore
        );
        assert_eq!(
            m.on_manual_gatt_result("completed", "done", 2),
            ResultAction::Status("done".into())
        );
        assert_eq!(
            m.on_manual_gatt_result("readiness", "x", 0),
            ResultAction::RefreshReadiness
        );
        m.reset_request_state();
        assert!(m.readiness_label_applies());
    }

    #[test]
    fn latency_apply_reset_and_refusal() {
        let fake = Fake::new();
        let (m, _) = model(&fake);
        assert_eq!(
            m.apply_latency(30, 40),
            ApplyOutcome {
                applied: true,
                restore: None
            }
        );
        let (defaults, outcome) = m.reset_latency();
        assert_eq!(defaults, (100, 200));
        assert!(outcome.applied);
        fake.accept.store(false, Ordering::SeqCst);
        assert_eq!(
            m.apply_latency(1, 2),
            ApplyOutcome {
                applied: false,
                restore: Some((11, 22))
            }
        );
        assert_eq!(
            *fake.applied.lock().unwrap(),
            vec![(30, 40), (100, 200), (1, 2)]
        );
    }
}
