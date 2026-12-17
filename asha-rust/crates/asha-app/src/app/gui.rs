// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GTK4 GUI wired onto the application (`app/wiring.py`'s GUI part).
//!
//! The GUI is a client of the existing owners, never a second backend:
//! Devices come from the coordinator, latency application goes through
//! The single combiner, and manual GATT writes go through the one
//! Bluetooth manager. `GTK.ENABLED` (or `--gtk-ui`) turns it on; without
//! It the application runs headless exactly as before.

use std::sync::{Arc, Mutex};

use crate::app::gui_original::resolve_design;
use asha_bluetooth::gatt::WriteResult;
use asha_bluetooth::manager::BluetoothManager;
use asha_core::events::Event;
use asha_core::poison::PoisonPolicy;
use asha_core::{EventBus, Subscription};
use asha_gui::host::GtkUiHost;
use asha_gui::{
    ConnectedDevice, DeviceSource, GattReadiness, GattWriter, GuiModel, GuiServices, GuiSettings,
    ManualGattController, ManualGattSettings, ManualGattTexts,
};

use super::*;
mod original_window;
use crate::coordinator::DeviceKind;
use crate::persistence::{LATENCY_MAX, LATENCY_MIN};

/// Everything the running GUI owns (dropped at shutdown).
pub(super) struct GuiRuntime {
    pub host: WindowHost,
    pub controller: Arc<ManualGattController>,
    _subscriptions: Vec<Subscription>,
}

/// The active window host: the legacy Rust window or the original
/// C++-port design. Both carry the SAME lifecycle guarantees —
/// `open_ui` (re)presents the window, `destroy` tears it down, and a
/// user close never stops the backend.
#[derive(Clone)]
pub enum WindowHost {
    Legacy(Arc<GtkUiHost>),
    Original(Arc<asha_gui::original::OriginalHost>),
}

impl WindowHost {
    /// (Re)open the window. True when the window is up.
    pub fn open_ui(&self) -> bool {
        match self {
            WindowHost::Legacy(h) => h.open_ui(),
            // The original host re-feeds the model itself (its
            // feeder closes over the lifecycle registry).
            WindowHost::Original(h) => h.open(),
        }
    }

    /// Push a fresh model into the LIVE window — the device-event
    /// refresh path (the C++ `SetDeviceUpdatedCallback` →
    /// `UpdateDevice` chain the port was missing). The original host
    /// re-feeds itself from the lifecycle registry; the legacy host
    /// re-presents through its own `open_ui`. Never blocks: the model
    /// crosses to the GUI thread through a glib idle.
    pub fn refresh_ui(&self) {
        match self {
            WindowHost::Legacy(h) => {
                let _ = h.open_ui();
            }
            WindowHost::Original(h) => h.refresh_from_feed(),
        }
    }

    /// Tear the window down (app shutdown; both hosts are safe to
    /// destroy when the GUI never started).
    pub fn destroy(&self) {
        match self {
            WindowHost::Legacy(h) => h.destroy(),
            WindowHost::Original(h) => h.destroy(),
        }
    }
}

struct Devices {
    coordinator: Arc<Coordinator>,
}

impl DeviceSource for Devices {
    fn connected(&self) -> Vec<ConnectedDevice> {
        let mut devices: Vec<ConnectedDevice> = self
            .coordinator
            .devices()
            .into_iter()
            .filter(|d| d.connected)
            .map(|d| ConnectedDevice {
                mac: d.mac,
                name: d.name,
                dtype: match d.kind {
                    DeviceKind::Primary => "primary".to_owned(),
                    DeviceKind::Secondary => "secondary".to_owned(),
                },
            })
            .collect();
        // Stable order for display and for the per-device write order.
        devices.sort_by(|a, b| {
            (a.dtype != "primary", &a.name, &a.mac).cmp(&(b.dtype != "primary", &b.name, &b.mac))
        });
        devices
    }
}

struct Writer {
    manager: Arc<Mutex<Option<Arc<BluetoothManager>>>>,
    /// The volume choke point: a confirmed GUI manual write
    /// Flows into the same sync the coordinator's post-connect write
    /// Uses (running sink `VOLUME`, next spawn's `--volume`,
    /// Post-connect re-assert, persisted ASHA.SINK_VOLUME) — the GUI
    /// Path previously bypassed all of it.
    volume: Arc<crate::app::volume_sync::VolumeSync>,
}

impl GattWriter for Writer {
    fn write_manual_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        volume: &str,
        timeout: f64,
    ) -> Result<bool, String> {
        let digits = volume
            .trim()
            .strip_prefix("0x")
            .or_else(|| volume.trim().strip_prefix("0X"))
            .unwrap_or(volume.trim());
        let byte = u8::from_str_radix(digits, 16)
            .map_err(|_| format!("invalid volume byte {volume:?}"))?;
        let manager = self
            .manager
            .lock_recover()
            .clone()
            .ok_or_else(|| "Bluetooth manager not running".to_owned())?;
        match manager.write_characteristic(mac, uuid, &[byte], false, Some(timeout)) {
            WriteResult::Confirmed => {
                //: the GUI's volume choice now outlives the
                // Write (it previously never reached the sink sync or
                // Any persistence).
                self.volume.applied(byte);
                Ok(true)
            }
            // Indeterminate and definitive failures are both "not
            // Confirmed"; a manual write is never retried automatically.
            WriteResult::Uncertain(_) | WriteResult::Failed(_) => Ok(false),
            WriteResult::NotAvailable(reason) => Err(reason),
        }
    }

    fn backend_name(&self) -> String {
        "RustBluetoothManager".to_owned()
    }
}

struct Services {
    runtime: Arc<RuntimeState>,
    combiner: Arc<Mutex<Combiner>>,
    ///: the routing-backend factory (every latency
    /// Application constructs its backend through it).
    make_backend: Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync>,
    events: Arc<EventBus>,
    devices: Arc<Devices>,
    controller: Arc<ManualGattController>,
    latency_defaults: (i64, i64),
    configured_volume: String,
    logger: Logger,
}

impl GuiServices for Services {
    fn connected_devices(&self) -> Vec<ConnectedDevice> {
        self.devices.connected()
    }

    fn latencies(&self) -> (i64, i64) {
        self.runtime.get_latencies()
    }

    /// `handle_latency_pair`: both controls together through the one
    /// latency consumer (the Python's `set_latencies` contract). The
    /// pair ALWAYS reaches the combiner's state machine when it is in
    /// range: a RUNNING combiner recreates the live loopbacks at the
    /// new `latency_msec`; a stopped one records the desired values
    /// for the next routing start. The bootstrap `combiner_enabled`
    /// constant never gates this — the Python original applies through
    /// the same consumer whether the session started with the audio
    /// enabled or the toggle flipped it later; a constant gate is why
    /// an Apply could silently do nothing while the topology ran.
    fn apply_latency_pair(&self, lat1: i64, lat2: i64) -> bool {
        let previous = self.runtime.get_latencies();
        // An out-of-range pair is never handed to the consumer — and
        // the refusal is LOUD (the Python raises through
        // check_latency; a silent revert reads as "latency does not
        // work").
        let in_range = (LATENCY_MIN..=LATENCY_MAX).contains(&lat1)
            && (LATENCY_MIN..=LATENCY_MAX).contains(&lat2);
        if !in_range {
            self.logger.warn(&format!(
                "Latency pair ({lat1}, {lat2}) refused: both values must be \
                 {LATENCY_MIN}..={LATENCY_MAX} ms (the controls revert to the live pair)"
            ));
        }
        let applied = if in_range {
            let result = self.combiner.lock_recover().set_latencies(
                lat1,
                lat2,
                (self.make_backend)().as_mut(),
            );
            match result {
                Ok(_) => {
                    self.runtime.set_latencies(lat1, lat2);
                    true
                }
                Err(reject) => {
                    self.logger
                        .error(&format!("Latency pair application failed: {reject:?}"));
                    false
                }
            }
        } else {
            false
        };
        for (key, old, new) in [
            ("AUDIO.LAT1", previous.0, lat1),
            ("AUDIO.LAT2", previous.1, lat2),
        ] {
            self.events.publish(&Event::ConfigChanged {
                key: key.to_owned(),
                old_value: serde_json::json!(old),
                new_value: serde_json::json!(new),
                source: "gtk".to_owned(),
                applied_live: applied,
                restart_backend: false,
            });
        }
        self.logger.info(&format!(
            "Latency pair {}: {previous:?} -> {:?}",
            if applied {
                "applied live"
            } else {
                "not applied"
            },
            (lat1, lat2)
        ));
        applied
    }

    fn latency_defaults(&self) -> (i64, i64) {
        self.latency_defaults
    }

    fn configured_gatt_volume(&self) -> String {
        self.configured_volume.clone()
    }

    fn gatt_readiness(&self) -> Option<GattReadiness> {
        Some(self.controller.readiness())
    }
}

impl Application {
    /// Whether the GUI is requested (`GTK.ENABLED`, i.e. `--gtk-ui`).
    pub(super) fn gui_requested(&self) -> bool {
        self.config
            .resolver
            .get("GTK.ENABLED", asha_config::TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(false)
    }

    /// Build the manual-GATT controller and the GTK host, subscribe the
    /// Trigger path and open the window. A GUI that cannot start never
    /// Stops the ASHA session: the failure is logged and the
    /// Application continues headless.
    pub(super) fn start_gui(self: &Arc<Self>) {
        match self.build_gui() {
            Ok(runtime) => {
                runtime.controller.start();
                //: GTK.DESIGN — the original C++-derived
                // Window (the default) or the legacy Rust window.
                // Both share the ONE services backend and the same
                // Close/reopen guarantees (closing never stops the
                // Backend; the second instance's SIGUSR1 reopens).
                let design = crate::app::gui_original::resolve_design(&self.config.resolver);
                self.logger.info(&format!(
                    "[GUI] window design: {} (GTK.DESIGN)",
                    match design {
                        asha_gui::GtkDesign::Original => "original (C++ port)",
                        asha_gui::GtkDesign::Legacy => "legacy",
                    }
                ));
                if self.setup_visible() {
                    self.logger
                        .info("[GUI] first-run setup view opened (discovery, selection, pairing)");
                }
                let opened = runtime.host.open_ui();
                if opened {
                    self.logger.info("[GUI] GTK4 window opened");
                } else {
                    self.logger
                        .warn("[GUI] the GTK4 window did not open in time; continuing headless");
                }
                *self.gui.lock_recover() = Some(runtime);
            }
            Err(e) => self
                .logger
                .error(&format!("[GUI] not started ({e}); continuing headless")),
        }
    }

    /// The GUI services bundle (extracted from `build_gui`, T8): the
    /// single-structure wiring of the runtime/combiner/backend
    /// factory/event bus/device source/controller plus the two
    /// resolver-sourced fields (latency defaults, the configured
    /// volume byte). Inputs are exactly the values build_gui already
    /// held; behavior identical — one construction moved, nothing
    /// reordered.
    fn make_gui_services(
        &self,
        resolver: &asha_config::resolver::ConfigResolver,
        devices: &Arc<Devices>,
        controller: &Arc<ManualGattController>,
    ) -> Arc<dyn GuiServices> {
        Arc::new(Services {
            runtime: Arc::clone(&self.runtime),
            combiner: Arc::clone(&self.combiner),
            make_backend: Arc::clone(&self.routing.make_backend),
            events: Arc::clone(&self.event_bus),
            devices: Arc::clone(devices),
            controller: Arc::clone(controller),
            latency_defaults: audio_latencies(resolver),
            configured_volume: resolver
                .get(
                    "GATT.VOLUME_VALUE",
                    asha_config::TypeHint::Str,
                    None,
                    None,
                    None,
                )
                .as_str()
                .unwrap_or("0xff")
                .to_owned(),
            logger: Logger::new("GUI"),
        })
    }

    fn build_gui(self: &Arc<Self>) -> Result<GuiRuntime, String> {
        let resolver = &self.config.resolver;
        let settings = GuiSettings::from_resolver(resolver)?;
        let gatt_settings = ManualGattSettings::from_resolver(resolver)?;
        let gatt_texts = ManualGattTexts::from_resolver(resolver)?;
        let devices = Arc::new(Devices {
            coordinator: Arc::clone(&self.coordinator),
        });
        // The one GattWriter (the manual queue AND the original
        // design's stream-volume sliders share it, so a slider write
        // lands in the same volume persistence the manual trigger
        // feeds).
        let gatt_writer = Arc::new(Writer {
            manager: Arc::clone(&self.manager_slot),
            volume: Arc::clone(&self.volume_sync),
        });
        let controller = Arc::new(ManualGattController::new(
            gatt_settings,
            gatt_texts,
            Arc::clone(&gatt_writer) as Arc<dyn GattWriter>,
            Arc::clone(&devices) as Arc<dyn DeviceSource>,
            Arc::clone(&self.event_bus),
        ));
        // The original design's slider write channels resolve the
        // write target's dtype through the same device source.
        let devices_for_stream = Arc::clone(&devices) as Arc<dyn DeviceSource>;
        let devices_for_mic = Arc::clone(&devices) as Arc<dyn DeviceSource>;
        let services = self.make_gui_services(resolver, &devices, &controller);
        // The original-design latency wiring shares this services
        // object (cloned before the model consumes it).
        let services_for_original = Arc::clone(&services);
        let model = Arc::new(GuiModel::new(
            settings,
            services,
            Arc::clone(&self.event_bus),
        ));
        // GTK.DESIGN selects the window the session runs: the legacy
        // Rust window (with its full subscriptions) or the original
        // C++-port grid (fed from the lifecycle registry). Both are
        // driven through the same WindowHost lifecycle. The first-run
        // setup view lives in the original host (same window/backend);
        // an empty configuration selects it even when GTK.DESIGN=legacy
        // so the first-run user always gets a usable setup screen.
        let design = resolve_design(resolver);
        let first_run_setup = self.setup_visible();
        if design == asha_gui::GtkDesign::Legacy && first_run_setup {
            self.logger.warn(
                "[GUI] GTK.DESIGN=legacy requested while no hearing aids are configured; \
                 using the original setup view for first-run discovery/selection/pairing",
            );
        }
        let use_legacy = design == asha_gui::GtkDesign::Legacy && !first_run_setup;
        let host = if use_legacy {
            WindowHost::Legacy(Arc::new(GtkUiHost::new(
                model,
                &self.event_bus,
                self.combiner_enabled,
            )))
        } else {
            self.build_original_window(
                resolver,
                &services_for_original,
                Arc::clone(&devices_for_stream),
                Arc::clone(&devices_for_mic),
                &gatt_writer,
            )
        };

        // The GUI's ManualGattTrigger feeds the one controller.
        let controller_for_trigger = Arc::clone(&controller);
        let trigger = self.event_bus.subscribe("ManualGattTrigger", move |event| {
            if let Event::ManualGattTrigger { volume, request_id } = event {
                controller_for_trigger.submit(volume, *request_id);
            }
        });
        // A backend GUI-reopen request (the second instance's SIGUSR1).
        // The original Python entry logged the received signal in the
        // Holder before reopening ("... received - reopening GUI"); the
        // Result line additionally gives process-level evidence that
        // The window really came back.
        let host_for_reopen = host.clone();
        let logger_for_reopen = self.logger;
        let reopen = self.event_bus.subscribe("GuiReopenRequested", move |_| {
            let host = host_for_reopen.clone();
            let logger = logger_for_reopen;
            // Never open a window from the event dispatch thread.
            match std::thread::Builder::new()
                .name("gui-reopen".to_owned())
                .spawn(move || {
                    logger.info("[GUI] GUI-reopen signal received - reopening the window");
                    if host.open_ui() {
                        logger.info("[GUI] GTK4 window reopened");
                    } else {
                        logger.warn("[GUI] the window did not reopen; continuing headless");
                    }
                }) {
                Ok(_handle) => {}
                // [T6] A failed spawn is an observable dead worker, never a silent drop.
                Err(e) => tracing::error!("[WORKER-SPAWN-FAIL] gui-reopen: {e}"),
            }
        });
        // The device-event model refreshes: every device lifecycle
        // transition (and the quieter telemetry updates — RSSI,
        // battery, confirmed volume writes) re-feeds the LIVE
        // window's model. This is the C++ `SetDevice*Callback` →
        // `UpdateDevice` chain the port was missing: the original
        // window's labels and sliders now follow the real device
        // state instead of staying at whatever the FIRST open fed.
        // The callback never blocks the dispatch thread: the refresh
        // itself runs on a short-lived worker (the host's model
        // build is posted onto the GUI thread through a glib idle).
        let mut refresh_subscriptions = Vec::new();
        for topic in [
            "DeviceConnected",
            "DeviceDisconnected",
            "DeviceReconnected",
            "DeviceTelemetry",
        ] {
            let host_for_refresh = host.clone();
            let refresh = self.event_bus.subscribe(topic, move |_| {
                let host = host_for_refresh.clone();
                // Never build a model on the event dispatch thread.
                match std::thread::Builder::new()
                    .name("gui-model-refresh".to_owned())
                    .spawn(move || host.refresh_ui())
                {
                    Ok(_handle) => {}
                    // [T6] A failed spawn is an observable dead worker, never a silent drop.
                    Err(e) => tracing::error!("[WORKER-SPAWN-FAIL] gui-model-refresh: {e}"),
                }
            });
            refresh_subscriptions.push(refresh);
        }
        Ok(GuiRuntime {
            host,
            controller,
            _subscriptions: {
                let mut subs = vec![trigger, reopen];
                subs.extend(refresh_subscriptions);
                subs
            },
        })
    }

    /// The GUI controller (None headless): paused around backend teardown.
    pub(super) fn gui_controller(&self) -> Option<Arc<ManualGattController>> {
        self.gui
            .lock_recover()
            .as_ref()
            .map(|g| Arc::clone(&g.controller))
    }

    /// Tear the GUI down: no new manual writes, then the window.
    pub(super) fn stop_gui(&self) {
        let runtime = self.gui.lock_recover().take();
        if let Some(runtime) = runtime {
            runtime.controller.shutdown();
            runtime.host.destroy();
        }
    }
}
