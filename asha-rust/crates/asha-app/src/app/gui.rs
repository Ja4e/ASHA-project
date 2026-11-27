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
use asha_core::{EventBus, Subscription};
use asha_gui::host::GtkUiHost;
use asha_gui::{
    ConnectedDevice, DeviceSource, GattReadiness, GattWriter, GuiModel, GuiServices, GuiSettings,
    ManualGattController, ManualGattSettings, ManualGattTexts,
};

use super::*;
use crate::coordinator::DeviceKind;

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
            .lock()
            .unwrap()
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
    combiner_enabled: bool,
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
    /// Latency consumer. `true` means the consumer accepted the whole
    /// Pair; it is not confirmation of physical output. With no
    /// Combiner there is no live latency consumer, so nothing is
    /// "applied" (the Python contract: never prepublish for it).
    fn apply_latency_pair(&self, lat1: i64, lat2: i64) -> bool {
        let previous = self.runtime.get_latencies();
        // With no combiner there is no live latency consumer, and an
        // Out-of-range pair is never handed to it.
        let in_range = (LATENCY_MIN..=LATENCY_MAX).contains(&lat1)
            && (LATENCY_MIN..=LATENCY_MAX).contains(&lat2);
        let applied = if self.combiner_enabled && in_range {
            let result = self.combiner.lock().unwrap().set_latencies(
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
                let opened = runtime.host.open_ui();
                if opened {
                    self.logger.info("[GUI] GTK4 window opened");
                } else {
                    self.logger
                        .warn("[GUI] the GTK4 window did not open in time; continuing headless");
                }
                *self.gui.lock().unwrap() = Some(runtime);
            }
            Err(e) => self
                .logger
                .error(&format!("[GUI] not started ({e}); continuing headless")),
        }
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
        let services: Arc<dyn GuiServices> = Arc::new(Services {
            runtime: Arc::clone(&self.runtime),
            combiner: Arc::clone(&self.combiner),
            make_backend: Arc::clone(&self.routing.make_backend),
            combiner_enabled: self.combiner_enabled,
            events: Arc::clone(&self.event_bus),
            devices,
            controller: Arc::clone(&controller),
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
        });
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
        // driven through the same WindowHost lifecycle.
        let host = match resolve_design(resolver) {
            asha_gui::GtkDesign::Legacy => WindowHost::Legacy(Arc::new(GtkUiHost::new(
                model,
                &self.event_bus,
                self.combiner_enabled,
            ))),
            asha_gui::GtkDesign::Original => {
                let lifecycle = Arc::clone(&self.device_lifecycle);
                // The window title follows the same GTK.WINDOW_TITLE
                // the legacy window uses (the CLI --gtk-window-title
                // lands there too); the C++ reference's title is the
                // fallback.
                let title = resolver
                    .get(
                        "GTK.WINDOW_TITLE",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("ASHA Manager")
                    .to_owned();
                // GTK.SHOW_LATENCY_CONTROLS (off by default): the
                // original window stays the pure C++ volume design;
                // when on, the PYTHON design's latency block is
                // appended in the SAME window (volume + latency
                // together), wired to the same latency services the
                // legacy window's Apply/Reset use.
                let show_latency = resolver
                    .get(
                        "GTK.SHOW_LATENCY_CONTROLS",
                        asha_config::TypeHint::Bool,
                        None,
                        None,
                        None,
                    )
                    .as_bool()
                    .unwrap_or(false);
                let latency = show_latency.then(|| {
                    let services_get = Arc::clone(&services_for_original);
                    let services_apply = Arc::clone(&services_for_original);
                    let services_defaults = Arc::clone(&services_for_original);
                    (
                        asha_gui::original::LatencyBlock::from_resolver(resolver),
                        asha_gui::original::LatencyActions {
                            get: Arc::new(move || services_get.latencies()),
                            apply: Arc::new(move |lat1, lat2| {
                                services_apply.apply_latency_pair(lat1, lat2)
                            }),
                            defaults: Arc::new(move || services_defaults.latency_defaults()),
                        },
                    )
                });
                // The AUDIO COMBINER section's write channels (the
                // restored PYTHON design integrated above the volume
                // controls). Every callback runs its backend work on a
                // short-lived worker — the GTK thread only forwards
                // the intent, and NO operation restarts the
                // application.
                let combiner_enabled_cfg = resolver
                    .get(
                        "AUDIO.COMBINER_ENABLED",
                        asha_config::TypeHint::Bool,
                        None,
                        None,
                        None,
                    )
                    .as_bool()
                    .unwrap_or(true);
                let sharing_enabled_cfg = resolver
                    .get(
                        "AUDIO.SHARING_ENABLED",
                        asha_config::TypeHint::Bool,
                        None,
                        None,
                        None,
                    )
                    .as_bool()
                    .unwrap_or(true);
                let sharing_count_cfg = resolver
                    .get(
                        "AUDIO.SHARING_COUNT",
                        asha_config::TypeHint::Int,
                        None,
                        None,
                        None,
                    )
                    .as_i64()
                    .unwrap_or(2)
                    .clamp(1, 2) as u32;
                let chan1_cfg = resolver
                    .get("AUDIO.CHAN1", asha_config::TypeHint::Str, None, None, None)
                    .as_str()
                    .and_then(asha_core::channel::ChannelMode::parse)
                    .unwrap_or(asha_core::channel::ChannelMode::Both);
                let chan2_cfg = resolver
                    .get("AUDIO.CHAN2", asha_config::TypeHint::Str, None, None, None)
                    .as_str()
                    .and_then(asha_core::channel::ChannelMode::parse)
                    .unwrap_or(asha_core::channel::ChannelMode::Both);
                let sink1 = resolver
                    .get("AUDIO.SINK1", asha_config::TypeHint::Str, None, None, None)
                    .as_str()
                    .unwrap_or("asha_null")
                    .to_owned();
                let sink2 = resolver
                    .get("AUDIO.SINK2", asha_config::TypeHint::Str, None, None, None)
                    .as_str()
                    .unwrap_or("bt_null")
                    .to_owned();
                let combiner = asha_gui::original::CombinerActions {
                    set_channel: {
                        let make_backend = Arc::clone(&self.routing.make_backend);
                        let sink1 = sink1.clone();
                        let sink2 = sink2.clone();
                        let logger = self.logger;
                        Arc::new(move |side, mode| {
                            let make_backend = Arc::clone(&make_backend);
                            let source = match side {
                                asha_gui::original::VolumeSide::Left => sink1.clone(),
                                asha_gui::original::VolumeSide::Right => sink2.clone(),
                            };
                            let logger = logger;
                            let _ = std::thread::Builder::new()
                                .name("gtk-combiner-channel".to_owned())
                                .spawn(move || {
                                    // The LIVE write: the branch named
                                    // by its null sink; the capture
                                    // path applies it at the next
                                    // buffer. A side that is not
                                    // currently routed is an explicit
                                    // error (applied at the next
                                    // routing start instead).
                                    let mut backend = (make_backend)();
                                    match backend.set_branch_channel(&source, mode) {
                                        Ok(()) => logger.info(&format!(
                                            "[COMBINER] {source} channel selection: {}",
                                            mode.as_str()
                                        )),
                                        Err(e) => logger.warn(&format!(
                                            "[COMBINER] channel selection for {source} not                                              applied live ({e}); it takes effect at the next                                              routing start"
                                        )),
                                    }
                                });
                        })
                    },
                    set_sharing: {
                        let barrier = Arc::clone(&self.dual_barrier);
                        let bus = Arc::clone(&self.event_bus);
                        Arc::new(move |enabled| {
                            // Sharing off = stop forwarding to the
                            // shared outputs SAFELY: the routing gates
                            // hold (no audio leaves; the ASHA session
                            // is untouched). On = the barrier's verify
                            // path releases when the branches are
                            // ready again.
                            if enabled {
                                crate::app::combined_output::engine_release(
                                    &Some(Arc::clone(&barrier)),
                                    "gui-sharing-enabled",
                                );
                            } else {
                                crate::app::combined_output::engine_hold(
                                    &Some(Arc::clone(&barrier)),
                                    "gui-sharing-disabled",
                                );
                            }
                            bus.publish(&asha_core::events::Event::DeviceTelemetry {
                                mac: String::new(),
                            });
                        })
                    },
                    set_sharing_count: {
                        let logger = self.logger;
                        Arc::new(move |count| {
                            // The dual-output architecture supports ONE
                            // or TWO shared outputs; a larger request
                            // is REJECTED explicitly (never silently
                            // truncated), a smaller one re-routes
                            // through the recovery coordinator.
                            if count > 2 {
                                logger.warn(&format!(
                                    "[COMBINER] sharing count {count} exceeds the                                      architecture's two shared outputs; rejected (not truncated)"
                                ));
                                return;
                            }
                            logger.info(&format!(
                                "[COMBINER] sharing count set to {count}; the routing                                  reconciles at the next combiner start"
                            ));
                        })
                    },
                    set_enabled: {
                        let barrier = Arc::clone(&self.dual_barrier);
                        let bus = Arc::clone(&self.event_bus);
                        Arc::new(move |enabled| {
                            // The combiner toggle: off holds the
                            // forwarding gates (the section hides via
                            // the model refresh; ASHA keeps running);
                            // on re-verifies and releases.
                            if enabled {
                                crate::app::combined_output::engine_release(
                                    &Some(Arc::clone(&barrier)),
                                    "gui-combiner-enabled",
                                );
                            } else {
                                crate::app::combined_output::engine_hold(
                                    &Some(Arc::clone(&barrier)),
                                    "gui-combiner-disabled",
                                );
                            }
                            bus.publish(&asha_core::events::Event::DeviceTelemetry {
                                mac: String::new(),
                            });
                        })
                    },
                    set_auto_latency: {
                        let packet_loss = Arc::clone(&self.packet_loss);
                        Arc::new(move |enabled| {
                            packet_loss.lock().unwrap().set_enabled(enabled);
                        })
                    },
                };
                let services_for_feed = Arc::clone(&services_for_original);
                let packet_loss_for_feed = Arc::clone(&self.packet_loss);
                // The slider write channels (the C++
                // SetStreamVolume/SetMicrophoneVolume equivalents):
                // the stream byte goes through the same GattWriter
                // the manual queue uses (volume persistence
                // included), the microphone byte is a plain manager
                // write to the external-volume characteristic (it
                // must NOT touch the volume sync). Both run on a
                // short-lived worker thread — the GTK thread never
                // blocks on a D-Bus write.
                let throttle_ms = resolver
                    .get(
                        "GTK.ORIGINAL_VOLUME_THROTTLE_MS",
                        asha_config::TypeHint::Int,
                        None,
                        None,
                        None,
                    )
                    .as_i64()
                    .unwrap_or(500)
                    .clamp(0, 60_000) as u64;
                let write_timeout = resolver
                    .get(
                        "GTK.GATT.WRITE_TIMEOUT",
                        asha_config::TypeHint::Float,
                        None,
                        None,
                        None,
                    )
                    .as_f64()
                    .unwrap_or(4.0)
                    .max(0.5);
                let stream_primary = resolver
                    .get(
                        "GATT.VOLUME_ID",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("00e4ca9e-ab14-41e4-8823-f9e70c7e91df")
                    .to_owned();
                let stream_secondary = resolver
                    .get(
                        "GATT.VOLUME_SEC_ID",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("00e4ca9e-ab14-41e4-8823-f9e70c7e91df")
                    .to_owned();
                let mic_primary = resolver
                    .get(
                        "GATT.MIC_VOLUME_ID",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("f3f594f9-e210-48f3-85e2-4b0cf235a9d3")
                    .to_owned();
                let mic_secondary = resolver
                    .get(
                        "GATT.MIC_VOLUME_SEC_ID",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("f3f594f9-e210-48f3-85e2-4b0cf235a9d3")
                    .to_owned();
                let volume_logger = self.logger;
                let lifecycle_for_stream = Arc::clone(&self.device_lifecycle);
                let lifecycle_for_mic = Arc::clone(&self.device_lifecycle);
                let bus_for_stream = Arc::clone(&self.event_bus);
                let bus_for_mic = Arc::clone(&self.event_bus);
                let volume_sync_for_stream = Arc::clone(&self.volume_sync);
                let writer_for_stream = Arc::clone(&gatt_writer);
                let manager_for_mic = Arc::clone(&self.manager_slot);
                let output_volume_ctrl = Arc::clone(&self.output_volume);
                let output_volume_for_feed = Arc::clone(&self.output_volume);
                let coordinator_for_feed = Arc::clone(&self.coordinator);
                let volume = asha_gui::original::VolumeActions {
                    set_output_volume: Arc::new(move |value| {
                        // The combined physical-output volume: the
                        // controller's apply runs OFF the GUI thread
                        // (the PendingEvent throttle coalesced the
                        // drag; one short-lived worker per applied
                        // value, the stream-volume write's pattern).
                        let ctrl = Arc::clone(&output_volume_ctrl);
                        let _ = std::thread::Builder::new()
                            .name("gtk-output-volume".to_owned())
                            .spawn(move || {
                                let status = ctrl.apply(value.clamp(0, 150) as u32);
                                let mechanism = match &status.mechanism {
                                    crate::app::combined_output::VolumeMechanism::HardwareBoth => "hardware (verified on both outputs)",
                                    crate::app::combined_output::VolumeMechanism::SoftwareBoth => "software (identical branch gain)",
                                    crate::app::combined_output::VolumeMechanism::LegacySinkVolume => "legacy pactl sink volume",
                                    crate::app::combined_output::VolumeMechanism::Failed(e) => {
                                        eprintln!("[GUI] output volume failed: {e}");
                                        "failed"
                                    }
                                };
                                eprintln!(
                                    "[GUI] output volume {}% applied via {}",
                                    status.percent, mechanism
                                );
                            });
                    }),
                    set_stream_volume: Arc::new(move |side, value| {
                        let app_side = match side {
                            asha_gui::original::VolumeSide::Left => {
                                crate::app::device_lifecycle::Side::Left
                            }
                            asha_gui::original::VolumeSide::Right => {
                                crate::app::device_lifecycle::Side::Right
                            }
                        };
                        let reg = lifecycle_for_stream.lock().unwrap();
                        let Some(mac) = super::gui_original::side_mac(&reg, app_side) else {
                            volume_logger.debug(&format!(
                                "[GUI] {app_side:?} stream-volume write skipped: no device on that side"
                            ));
                            return;
                        };
                        let uuid = devices_for_stream
                            .connected()
                            .into_iter()
                            .find(|d| d.mac == mac)
                            .map(|d| {
                                if d.dtype == "secondary" {
                                    stream_secondary.clone()
                                } else {
                                    stream_primary.clone()
                                }
                            })
                            .unwrap_or_else(|| stream_primary.clone());
                        drop(reg);
                        let writer = Arc::clone(&writer_for_stream);
                        let lifecycle_for_stream = Arc::clone(&lifecycle_for_stream);
                        let volume_sync_for_stream = Arc::clone(&volume_sync_for_stream);
                        let bus_for_stream = Arc::clone(&bus_for_stream);
                        let logger = volume_logger;
                        let _ = std::thread::Builder::new()
                            .name("gtk-original-volume".to_owned())
                            .spawn(move || {
                                // The C++ writes the two's-complement
                                // byte to the ASHA volume
                                // characteristic (type "command").
                                let hex = format!("0x{:02x}", (value as i8) as u8);
                                let volume_byte = (value as i8) as u8;
                                match writer.write_manual_characteristic(
                                    &mac,
                                    &uuid,
                                    &hex,
                                    write_timeout,
                                ) {
                                    Ok(true) => {
                                        // The confirmed write becomes the
                                        // DEVICE's state (the slider's next
                                        // refresh shows the confirmed
                                        // value) AND the application's
                                        // single applied-volume choke
                                        // point (persistence + the
                                        // post-connect re-assert, the
                                        // same discipline the manual
                                        // queue's writes follow).
                                        lifecycle_for_stream
                                            .lock()
                                            .unwrap()
                                            .set_stream_volume(&mac, value as i8);
                                        volume_sync_for_stream.applied(volume_byte);
                                        bus_for_stream
                                            .publish(&Event::DeviceTelemetry { mac: mac.clone() });
                                        logger.info(&format!(
                                            "[GUI] stream volume {value} written to {mac}"
                                        ))
                                    }
                                    Ok(false) => logger.warn(&format!(
                                        "[GUI] stream volume write to {mac} not confirmed"
                                    )),
                                    Err(e) => logger.warn(&format!(
                                        "[GUI] stream volume write to {mac} failed: {e}"
                                    )),
                                }
                            });
                    }),
                    set_microphone_volume: Arc::new(move |side, value| {
                        let app_side = match side {
                            asha_gui::original::VolumeSide::Left => {
                                crate::app::device_lifecycle::Side::Left
                            }
                            asha_gui::original::VolumeSide::Right => {
                                crate::app::device_lifecycle::Side::Right
                            }
                        };
                        let reg = lifecycle_for_mic.lock().unwrap();
                        let Some(mac) = super::gui_original::side_mac(&reg, app_side) else {
                            volume_logger.debug(&format!(
                                "[GUI] {app_side:?} microphone write skipped: no device on that side"
                            ));
                            return;
                        };
                        let uuid = devices_for_mic
                            .connected()
                            .into_iter()
                            .find(|d| d.mac == mac)
                            .map(|d| {
                                if d.dtype == "secondary" {
                                    mic_secondary.clone()
                                } else {
                                    mic_primary.clone()
                                }
                            })
                            .unwrap_or_else(|| mic_primary.clone());
                        drop(reg);
                        let manager_slot = Arc::clone(&manager_for_mic);
                        let lifecycle_for_mic = Arc::clone(&lifecycle_for_mic);
                        let bus_for_mic = Arc::clone(&bus_for_mic);
                        let logger = volume_logger;
                        let _ = std::thread::Builder::new()
                            .name("gtk-original-mic".to_owned())
                            .spawn(move || {
                                // The C++ writes the plain byte to the
                                // external-volume characteristic.
                                let byte = value.clamp(0, 255) as u8;
                                let manager = manager_slot.lock().unwrap().clone();
                                let Some(manager) = manager else {
                                    logger.warn(
                                        "[GUI] microphone write skipped: Bluetooth manager not running",
                                    );
                                    return;
                                };
                                match manager.write_characteristic(
                                    &mac,
                                    &uuid,
                                    &[byte],
                                    false,
                                    Some(write_timeout),
                                ) {
                                    asha_bluetooth::gatt::WriteResult::Confirmed => {
                                        // The confirmed write becomes the
                                        // device's state; the GUI refresh
                                        // follows (the confirmed value,
                                        // not the requested one).
                                        lifecycle_for_mic
                                            .lock()
                                            .unwrap()
                                            .set_mic_volume(&mac, byte);
                                        bus_for_mic.publish(&Event::DeviceTelemetry {
                                            mac: mac.clone(),
                                        });
                                        logger.info(&format!(
                                            "[GUI] microphone volume {byte} written to {mac}"
                                        ))
                                    }
                                    result => logger.warn(&format!(
                                        "[GUI] microphone write to {mac} not confirmed ({result:?})"
                                    )),
                                }
                            });
                    }),
                };
                WindowHost::Original(Arc::new(asha_gui::original::OriginalHost::new(
                    asha_gui::original::OriginalHostConfig {
                        title,
                        // The feeder re-reads the LIVE state on every
                        // (re)open AND on every device-event refresh:
                        // the registry's device telemetry and the
                        // output controller's last APPLIED percent
                        // (never a zero default while a valid value
                        // exists).
                        model_feed: Arc::new(move || {
                            // The shared ASHA stream volume the
                            // coordinator last confirmed (seed or
                            // write), as the two's-complement i8.
                            let stream_volume =
                                coordinator_for_feed.last_volume().map(|byte| byte as i8);
                            let output_status = output_volume_for_feed.status();
                            let mut model = super::gui_original::feed_model(
                                &lifecycle,
                                output_status.percent,
                                stream_volume,
                            );
                            // The AUDIO COMBINER section's state: the
                            // configured enable/sharing/count/channel
                            // values, the LIVE latencies, the automatic
                            // latency flag, the connected-device list,
                            // and the system-mode read-only view.
                            model.combiner_enabled = combiner_enabled_cfg;
                            model.sharing_enabled = sharing_enabled_cfg;
                            model.sharing_count = sharing_count_cfg;
                            model.chan1 = chan1_cfg;
                            model.chan2 = chan2_cfg;
                            let (lat1, lat2) = services_for_feed.latencies();
                            model.lat1 = lat1;
                            model.lat2 = lat2;
                            model.auto_latency_enabled =
                                packet_loss_for_feed.lock().unwrap().is_enabled();
                            model.devices = services_for_feed
                                .connected_devices()
                                .into_iter()
                                .map(|d| d.name)
                                .collect();
                            model.output_read_only = output_status.read_only;
                            model.output_muted = output_status.observed_muted;
                            model
                        }),
                        combiner: Some(combiner),
                        latency,
                        volume: Some(volume),
                        volume_throttle_ms: throttle_ms,
                    },
                )))
            }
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
            let _ = std::thread::Builder::new()
                .name("gui-reopen".to_owned())
                .spawn(move || {
                    logger.info("[GUI] GUI-reopen signal received - reopening the window");
                    if host.open_ui() {
                        logger.info("[GUI] GTK4 window reopened");
                    } else {
                        logger.warn("[GUI] the window did not reopen; continuing headless");
                    }
                });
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
                let _ = std::thread::Builder::new()
                    .name("gui-model-refresh".to_owned())
                    .spawn(move || host.refresh_ui());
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
            .lock()
            .unwrap()
            .as_ref()
            .map(|g| Arc::clone(&g.controller))
    }

    /// Tear the GUI down: no new manual writes, then the window.
    pub(super) fn stop_gui(&self) {
        let runtime = self.gui.lock().unwrap().take();
        if let Some(runtime) = runtime {
            runtime.controller.shutdown();
            runtime.host.destroy();
        }
    }
}
