// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hardware-dispatch and hardware-volume wiring for [`super::Application`].
//!
//! Groups the P0.1 routed dispatcher installation and the PipeWire/BlueZ
//! capability-tracking and volume-bridge methods, keeping them separate from
//! bootstrap and the main event loop.

use super::*;

impl Application {
    /// Stage 1+2: configuration bootstrap and native wiring. Returns
    /// The application inside an `Arc` (the event and sink callbacks
    /// Hold `Weak` references — no reference cycles).
    /// The P0.1 hardware-dispatch wiring (Task 8: extracted from
    /// `bootstrap` stage 3, behavior-identical). Installs the routed
    /// ASHA/BlueZ dispatcher into the output-volume controller; the
    /// shared slots are bootstrap's own locals, passed in the same
    /// construction order they were built there.
    pub(super) fn install_hw_dispatch_wiring(
        device_lifecycle: &Arc<Mutex<crate::app::device_lifecycle::DeviceLifecycleRegistry>>,
        transport_dispatch_shared: &Arc<Mutex<crate::app::hw_dispatch::TransportDispatchRegistry>>,
        hardware_serializer_shared: &Arc<
            Mutex<Option<Arc<crate::app::hw_dispatch::OutputWriteSerializer>>>,
        >,
        hw_volume_host: &Arc<crate::app::hw_volume_bridge::AppHwVolumeHost>,
        #[cfg(feature = "pipewire")] pw_dispatcher_shared: &PwDispatchSlot,
        #[cfg(feature = "pipewire")] routing: &Arc<RoutingWiring>,
        output_volume: &Arc<crate::app::combined_output::OutputVolumeController>,
    ) {
        use crate::app::hw_dispatch::{
            AshaOutputDispatcher, MediaTransportOutputDispatcher, OutputWriteSerializer,
            RoutedDispatcher,
        };
        let lifecycle_for_sink = Arc::clone(device_lifecycle);
        // ASHA: the sink `asha_<hisync>` is spelled by every
        // GATT-verified identity of that pair (identity_macs +
        // identity(mac) are the registry's public surface).
        let asha_macs_of: crate::app::hw_dispatch::SinkMacResolver = Arc::new(move |sink| {
            let reg = lifecycle_for_sink.lock_recover();
            reg.identity_macs()
                .into_iter()
                .filter(|mac| {
                    reg.identity(mac)
                        .map(|id| format!("asha_{:x}", id.hi_sync_id) == sink)
                        .unwrap_or(false)
                })
                .collect()
        });
        // Classic/LE: the media-transport watcher (P1.2) owns the
        // sink→MAC table; the dispatcher resolves through the
        // SHARED registry (Application.transport_dispatch) — LIVE
        // at dispatch time, so the watcher's refreshes move the
        // dispatch without any re-wiring. Until a transport sink
        // is registered the transport arm resolves EMPTY — the
        // dispatch fails honestly (the write is never
        // fabricated).
        let registry_for_macs = Arc::clone(transport_dispatch_shared);
        let transport_macs_of: crate::app::hw_dispatch::SinkMacResolver =
            Arc::new(move |sink| registry_for_macs.lock_recover().macs_of(sink));
        let host_for_gatt = Arc::clone(hw_volume_host);
        use crate::app::hw_volume_bridge::BridgeHostDeps as _;
        // The ASHA GATT write: the SAME retrying-writer contract
        // the hardware-volume bridge uses (the host's gatt_write —
        // RETRY.VOLUME_*, the manager's single connection).
        let asha_write: crate::app::hw_dispatch::GattVolumeWrite =
            Arc::new(move |mac, byte| host_for_gatt.gatt_write(mac, byte));
        // P0.1 — THE COMPLETION CONTRACT: the serializer reports
        // the EXACT ORIGINAL (HardwareOpId, HardwareWriteResult)
        // pair; the controller's on_hardware_completion runs the
        // engine's strict identity gate. No sink-name lookup, no
        // current-pending reconstruction — an old completion can
        // never confirm a newer request.
        let controller_for_completion = Arc::clone(output_volume);
        let completion: crate::app::hw_dispatch::DispatchCompletion =
            Arc::new(move |op, result| {
                controller_for_completion.on_hardware_completion(op, result);
            });
        let controller_for_progress = Arc::clone(output_volume);
        let on_progress: crate::app::hw_dispatch::LaneProgress =
            Arc::new(move |sink, queued, busy| {
                controller_for_progress.on_lane_progress(sink, queued, busy);
            });
        let logger_for_dispatch = Logger::new("OUTPUT-VOLUME");
        // P0.2 — THE PER-OUTPUT SERIALIZED LANES: every sink's
        // hardware writes execute in REQUEST order on the sink's
        // OWN lane; different sinks run concurrently. ASHA pairs
        // share one lane (one logical output surface).
        let serializer = Arc::new(OutputWriteSerializer::new(
            Arc::clone(&completion),
            on_progress,
            logger_for_dispatch,
        ));
        // The MediaTransport path's operations: the watcher (P1.2)
        // installs them when it starts; until then every call
        // answers Err (the honest no-watcher answer).
        let ops_for_read = Arc::clone(transport_dispatch_shared);
        let ops_for_write = Arc::clone(transport_dispatch_shared);
        let ops_for_own = Arc::clone(transport_dispatch_shared);
        let t_read: crate::app::hw_dispatch::TransportRead =
            Arc::new(move |mac| match ops_for_read.lock_recover().operations() {
                Some((read, _, _)) => read(mac),
                None => Err(crate::app::hw_dispatch::TransportError::NoWatcher),
            });
        let t_write: crate::app::hw_dispatch::TransportWrite =
            Arc::new(
                move |mac, raw| match ops_for_write.lock_recover().operations() {
                    Some((_, write, _)) => write(mac, raw),
                    None => Err(crate::app::hw_dispatch::TransportError::NoWatcher),
                },
            );
        let t_own: crate::app::hw_dispatch::TransportOwnership =
            Arc::new(move |mac| match ops_for_own.lock_recover().operations() {
                Some((_, _, own)) => own(mac),
                None => Err(crate::app::hw_dispatch::TransportError::NoWatcher),
            });
        // P3 — the PipeWire-mediated publish surface: the raw the
        // engine quantized is translated by THE SAME scale the
        // wiring registered (the single authority) and published
        // on the output's node Props — PipeWire, the transport
        // acquirer, executes the hardware write. The per-sink
        // scale table is fed by the capability path below (each
        // PW-mediated output registers its route's bounds).
        #[cfg(feature = "pipewire")]
        let pw_scales: std::sync::Arc<
            std::sync::Mutex<std::collections::BTreeMap<String, (i32, i32)>>,
        > = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
        #[cfg(feature = "pipewire")]
        let pw_publish: crate::app::hw_dispatch::PwPublish = {
            let transport = routing.native_handle.clone();
            let scales = std::sync::Arc::clone(&pw_scales);
            std::sync::Arc::new(move |sink: &str, raw: i32| {
                use crate::app::hw_dispatch::PwPublishError;
                let transport = transport.as_ref().ok_or(PwPublishError::NoBackend)?;
                let (min, max) = scales.lock_recover().get(sink).copied().ok_or_else(|| {
                    PwPublishError::NoScale {
                        sink: sink.to_owned(),
                    }
                })?;
                // A degenerate or non-finite scale is INVALID: it
                // must never be answered with full volume (the
                // old `max <= min => 1.0` silently requested the
                // AVRCP maximum on every degenerate range). The
                // write is refused instead — the controller keeps
                // the previous valid volume state, the hardware
                // is untouched, and the diagnostic names the
                // offending bounds.
                let linear =
                    raw_to_linear(sink, raw, min, max).map_err(PwPublishError::InvalidScale)?;
                // ONE channel vector on the node's Props: the
                // HARDWARE-flagged channelVolumes publication with
                // the unity softVolumes guard — the verified
                // write surface the native backend exposes.
                transport
                    .set_node_hardware_volume(sink, &[linear], false)
                    .map_err(crate::app::hw_dispatch::PwPublishError::from)
            })
        };
        let routed = Arc::new(RoutedDispatcher::new(
            Arc::new(AshaOutputDispatcher::new(
                asha_macs_of,
                asha_write,
                Arc::clone(&serializer),
                logger_for_dispatch,
            )),
            Arc::new(MediaTransportOutputDispatcher::new(
                transport_macs_of,
                t_read,
                t_write,
                t_own,
                (0, 255), // the widest transport scale; the watcher's write clamps per-transport
                Arc::clone(&serializer),
                logger_for_dispatch,
            )),
            {
                #[cfg(feature = "pipewire")]
                {
                    Some(Arc::new(
                        crate::app::hw_dispatch::PipewireNodeVolumeDispatcher::new(
                            pw_publish,
                            Arc::clone(&serializer),
                            logger_for_dispatch,
                        ),
                    ))
                }
                #[cfg(not(feature = "pipewire"))]
                {
                    None
                }
            },
            serializer,
        ));
        #[cfg(feature = "pipewire")]
        {
            if let Some(pw_disp) = routed.pw_dispatcher() {
                *pw_dispatcher_shared.lock_recover() =
                    Some((pw_disp, std::sync::Arc::clone(&pw_scales)));
            }
        }
        // The serializer the wiring's invalidation hooks use
        // (generation changes / departures drain the lanes).
        *hardware_serializer_shared.lock_recover() = Some(routed.serializer());
        output_volume.install_hardware_dispatcher(
            routed,
            Box::new(
                |_op: &asha_audio::output_strategy::HardwareOpId,
                 _result: &asha_audio::output_strategy::HardwareWriteResult| {
                    // The routed dispatcher reports through its OWN
                    // completion channel (the Arc above); this boxed
                    // callback is the controller's formal channel —
                    // the no-op twin so the installation completes
                    // without a reference cycle.
                },
            ),
        );
    }

    /// Whether the hardware-volume bridge may run RIGHT NOW: the mode
    /// is `hardware` and the native backend was selected. The SURFACE
    /// differs by topology (see [`Self::hw_volume_surface`]): the
    /// direct topology watches the application's own `asha_(hisync)`
    /// node; the combined topology watches the COMBINED sink — the
    /// node GNOME's slider actually drives. The combiner is NOT an
    /// exclusion anymore: one request on the combined surface fans
    /// out to BOTH aids' GATT volumes through the same dispatch, and
    /// the unity guard keeps the loopback software gain untouched.
    #[cfg(feature = "pipewire")]
    pub(super) fn hw_volume_allowed(&self) -> bool {
        self.output_volume.mode() == crate::app::combined_output::VolumeMode::Hardware
            && self.routing.native_events
    }

    /// The sink surface the bridge watches: the combiner's combined
    /// sink when the combined topology runs (the slider's node), else
    /// the direct topology's `asha_(hisync)` node. A topology
    /// transition changes the watched NAME — the bridge is restarted
    /// so the watch follows the live node.
    #[cfg(feature = "pipewire")]
    pub(super) fn hw_volume_surface(&self) -> Option<String> {
        if self.combiner_running() {
            Some(self.combiner.lock_recover().comb.name.clone())
        } else {
            self.device_lifecycle
                .lock_recover()
                .any_identity()
                .map(|identity| format!("asha_{:x}", identity.hi_sync_id))
        }
    }

    /// Start (or restart) the hardware-volume bridge on the current
    /// sink surface. No-op when the gate (see [`Self::hw_volume_allowed`])
    /// refuses; the refusal is logged ONCE per transition, not per tick.
    #[cfg(feature = "pipewire")]
    pub(super) fn hw_volume_ensure(self: &Arc<Self>) {
        if !self.hw_volume_allowed() {
            // Tear down an existing bridge only when the MODE or the
            // BACKEND withdrew (never for a topology change): the
            // watch, the publications and the GATT dispatch intent
            // stop; the LAST confirmed volume stays applied in the
            // aids and the software path resumes untouched.
            let mut slot = self.hw_volume.lock_recover();
            if slot.take().is_some() {
                self.device_lifecycle.lock_recover().hw_volume = None;
                self.logger.warn(
                    "[VOL-BRIDGE] hardware volume bridge stopped (the mode is no longer \
                     hardware, or the native backend was lost); the software volume path \
                     resumes unchanged",
                );
            }
            return;
        }
        let surface = match self.hw_volume_surface() {
            Some(surface) => surface,
            None => return, // no sink node yet; retried at the next hook
        };
        let mut slot = self.hw_volume.lock_recover();
        // A topology transition (direct <-> combined) changes the
        // watched node: restart the bridge so the watch follows it.
        if let Some(bridge) = slot.as_ref() {
            if bridge.surface() != surface {
                self.logger.info(&format!(
                    "[VOL-BRIDGE] sink surface moved to {surface}; restarting the watch"
                ));
                slot.take();
                self.device_lifecycle.lock_recover().hw_volume = None;
            }
        }
        if slot.is_some() {
            return; // already watching the right surface
        }
        // The bridge's device set: the lifecycle registry's
        // GATT-verified identities (mac -> last applied byte from the
        // volume state). The set is TOPOLOGY-INDEPENDENT: both aids
        // are dispatched in either topology.
        let Some(transport) = self.routing.native_handle.as_ref() else {
            // No native transport (legacy backend selected at runtime):
            // the software path continues — the documented fallback.
            return;
        };
        let devices: Vec<(String, i8)> = {
            let lifecycle = self.device_lifecycle.lock_recover();
            let last = self.coordinator.last_volume();
            lifecycle
                .identity_macs()
                .into_iter()
                .map(|mac| {
                    // The persisted/last applied byte (ASHA.SINK_
                    // VOLUME through VolumeSync), -1 (0xff) when none.
                    let byte = last.unwrap_or(0xff) as i8;
                    (mac, byte)
                })
                .collect()
        };
        if devices.is_empty() {
            return; // nothing connected yet; retried at the next hook
        }
        match crate::app::hw_volume_bridge::HardwareVolumeBridge::start(
            transport.clone(),
            &surface,
            &devices,
            Arc::clone(&self.hw_volume_host),
            Logger::new("VOL-BRIDGE"),
        ) {
            Ok(bridge) => {
                *slot = Some(Arc::clone(&bridge));
                // The lifecycle registry's participant set follows the
                // bridge: a DeviceRemoved event removes the device from
                // the volume group too.
                self.device_lifecycle.lock_recover().hw_volume = Some(Arc::clone(&bridge));
                let topology = if self.combiner_running() {
                    "combined"
                } else {
                    "direct"
                };
                self.logger.info(&format!(
                    "[VOL-BRIDGE] hardware volume bridge active on {surface} ({topology} \
                     topology, {} device(s)); GNOME's sink-volume slider now drives the ASHA \
                     GATT volume on BOTH aids with software gain pinned at unity",
                    devices.len()
                ));
            }
            Err(e) => {
                // A not-yet-exported node (the combiner or the sink is
                // still attaching) is the normal early-life case: the
                // next hook retries. If the node NEVER appears the
                // bridge stays down and the software path continues —
                // the documented fallback.
                self.logger.debug(&format!(
                    "[VOL-BRIDGE] bridge start on {surface} deferred: {e}"
                ));
            }
        }
    }

    /// Feed one sink Change broadcast to the bridge (the run loop's
    /// event drain): only the watched surface's events matter.
    #[cfg(feature = "pipewire")]
    pub(super) fn hw_volume_on_event(self: &Arc<Self>, name: &str) {
        let bridge = self.hw_volume.lock_recover().clone();
        if let Some(bridge) = bridge {
            if bridge.surface() == name {
                bridge.on_sink_event();
            }
        }
    }

    /// Feed the per-output strategy layer with an ASHA output's
    /// capability: the GATT-verified identity implies the ASHA byte
    /// scale and a USABLE hardware volume. Keyed by the ASHA sink
    /// surface the branches route into.
    pub(super) fn note_output_capability_asha(&self, hi_sync_id: u64) {
        use crate::app::combined_output::OutputCapabilityNote;
        let sink = format!("asha_{:x}", hi_sync_id);
        self.output_volume.note_output(
            &sink,
            OutputCapabilityNote {
                category: asha_audio::output_strategy::OutputCategory::Asha,
                usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
                scale: Some((-128, 0, 1)), // the ASHA signed byte
            },
        );
    }

    /// Feed the per-output strategy layer with a NON-ASHA Bluetooth
    /// audio output (Classic A2DP or LE Audio): the sink is the
    /// PipeWire device node BlueZ+PipeWire expose (the target the
    /// routing resolves); the hardware-volume usability comes from
    /// the capability registry's discovery (MediaTransport Volume
    /// property present + acquired, or absent -> software).
    pub fn note_output_capability_bluetooth(
        &self,
        sink: &str,
        category: asha_audio::output_strategy::OutputCategory,
        usability: asha_audio::output_strategy::HardwareVolumeUsability,
        scale: Option<(i32, i32, i32)>,
    ) {
        use crate::app::combined_output::OutputCapabilityNote;
        self.output_volume.note_output(
            sink,
            OutputCapabilityNote {
                category,
                usability,
                scale,
            },
        );
    }

    /// An output left the topology: its capability note and strategy
    /// state go with it (the survivors are untouched).
    pub fn forget_output_capability(&self, sink: &str) {
        self.output_volume.forget_output(sink);
    }

    /// P1.2 — ONE transport-discovery pass: enumerate every BlueZ
    /// MediaTransport1 object (the DETERMINISTIC active-playback
    /// selection per device), classify it (the source-verified UUID
    /// family table: Classic A2DP / BAP unicast / BAP broadcast) and
    /// feed the per-output capability layer.
    ///
    /// P1.4 — the capability note distinguishes PROPERTY presence
    /// from CONTROL availability: a Classic transport with a Volume
    /// property is `PropertyPresent` + `OwnedBySystem` (PipeWire
    /// holds the acquire — the honest P0.3 verdict: software serves
    /// the output, the hardware write is never attempted, never
    /// fabricated); a transport without the property is
    /// `PropertyAbsent` (Unsupported).
    ///
    /// P1.5 — DEPARTURES FIRST: a device whose transports all
    /// vanished loses its capability note, its strategy state, its
    /// generation note, its dispatch mapping AND its serializer lane
    /// (queued writes resolve cancelled; the survivors are
    /// untouched). A discovery FAILURE keeps the previous table (a
    /// transient D-Bus hiccup never clears state).
    pub(super) fn refresh_transport_capabilities(
        self: &Arc<Self>,
        watcher: &Arc<asha_bluetooth::media_transport::MediaTransportWatcher>,
    ) {
        use asha_audio::output_strategy::{
            ControlAvailability, HardwareVolumeUsability, OutputCategory,
        };
        use asha_bluetooth::media_transport::TransportCategory;
        match watcher.discover_all() {
            Ok(table) => {
                // P1.5 — DEPARTURES FIRST: a MAC whose active-playback
                // transport vanished from the fresh table loses its
                // capability note, its strategy state, its generation
                // note and its dispatch mapping (a late hardware
                // completion for it finds nothing to match). The
                // survivors are untouched.
                let survivors: Vec<String> = table.keys().cloned().collect();
                {
                    let mut registry = self.transport_dispatch.lock_recover();
                    for (sink, mac) in registry.snapshot_sinks() {
                        if !survivors.contains(&mac) {
                            registry.forget_sink(&sink);
                            drop(registry);
                            // The output's lane is drained: queued
                            // writes resolve CANCELLED (P0.2 #7).
                            if let Some(serializer) =
                                self.hardware_serializer.lock_recover().clone()
                            {
                                serializer.shutdown_lane(&sink);
                            }
                            self.forget_output_capability(&sink);
                            self.logger.info(&format!(
                                "[OUTPUT-VOLUME] transport sink {sink} departed (device {mac} \
                                 gone): capability, strategy state, dispatch mapping and write \
                                 lane dropped"
                            ));
                            registry = self.transport_dispatch.lock_recover();
                        }
                    }
                }
                for (mac, info) in &table {
                    let category = match info.category {
                        TransportCategory::ClassicA2dp => OutputCategory::ClassicAudio,
                        TransportCategory::LeAudioUnicast | TransportCategory::LeAudioBroadcast => {
                            OutputCategory::LeAudio
                        }
                        TransportCategory::Unknown => OutputCategory::Unknown,
                    };
                    // P1.3 — THE VERIFIED PIPEWIRE IDENTITY: resolve
                    // the MAC to its ACTUAL playback sink node through
                    // the graph's authoritative device identity
                    // (`device.api = bluez5` + `api.bluez5.address` +
                    // the node's `device.id` edge). The old
                    // `bluez_output.MAC` name-convention guess could
                    // never match WirePlumber's real
                    // `bluez_output.<addr>.<id>` naming — a missing or
                    // AMBIGUOUS resolution is an explicit capability
                    // failure (the output keeps the software strategy
                    // and is reported unverifiable, never a guessed
                    // write target).
                    let resolved = {
                        let mut backend = self.make_backend();
                        backend.resolve_bluez_sink(mac)
                    };
                    #[cfg(feature = "pipewire")]
                    let resolved_node = match &resolved {
                        Ok(Some(names)) if names.len() == 1 => Some(names[0].clone()),
                        _ => None,
                    };
                    let sink = match resolved {
                        Ok(Some(names)) if names.len() == 1 => names[0].clone(),
                        Ok(Some(names)) => {
                            // AMBIGUOUS: more than one playback node
                            // claims this device — an explicit failure,
                            // never an arbitrary pick.
                            self.logger.warn(&format!(
                                "[OUTPUT-VOLUME] {mac} resolves to {} PipeWire playback nodes \
                                 ({}) — ambiguous; the output stays unverifiable and the \
                                 software strategy serves it",
                                names.len(),
                                names.join(", ")
                            ));
                            transport_sink_name(mac)
                        }
                        Ok(None) => {
                            // No verified node: the capability note is
                            // recorded under the transport identity but
                            // marked unverifiable (software serves it).
                            transport_sink_name(mac)
                        }
                        Err(e) => {
                            self.logger.debug(&format!(
                                "[OUTPUT-VOLUME] {mac} PipeWire identity resolution failed: {e}"
                            ));
                            transport_sink_name(mac)
                        }
                    };
                    // P3 — THE PIPEWIRE-MEDIATED DETECTION: probe the
                    // output's PipeWire node ROUTE for the transport
                    // hardware-volume surface (PipeWire 1.4.2 exposes
                    // channelVolumes with the HARDWARE flag + the
                    // read-only volumeStep exactly when the
                    // transport's Volume property is ACTIVE under its
                    // ownership — the source-verified path). When the
                    // surface is there, PipeWire EXECUTES hardware
                    // writes for node-volume requests: the output is
                    // ControlSupported through the pw-node path, and
                    // the route's bounds feed the single scale
                    // authority. When it is not (BAP under BlueZ
                    // 5.79 — no transport Volume property at all; a
                    // hw-volume-quirked device; a suspended route),
                    // the P0.3 verdict stands: OwnedBySystem /
                    // PropertyAbsent, software serves the output.
                    // The route probe runs ONLY on the pipewire
                    // build (the native backend's surface); the
                    // legacy build keeps the P0.3 verdicts.
                    #[cfg(feature = "pipewire")]
                    let pw_mediated = resolved_node.as_ref().is_some_and(|node| {
                        let route = self.routing.native_handle.as_ref().map(|backend| {
                            // Three DISTINCT outcomes, never conflated:
                            // Ok(Some) = the route exists (its flags
                            // decide), Ok(None) = no route surface
                            // (the honest P0.3 absence), Err = the
                            // LOOKUP FAILED (the state is unknown).
                            // The old `.ok().flatten()` folded Err
                            // into absence — a dead backend or a
                            // vanished node was indistinguishable
                            // from a probed, route-less output.
                            backend.read_node_route(node)
                        });
                        match route {
                            // No backend handle at all (the legacy
                            // wiring): the same unknown-state bucket,
                            // quietly (the startup race, not an error).
                            None => false,
                            Some(Ok(maybe)) => {
                                maybe.is_some_and(|r| r.hardware && r.volume_step.is_some())
                            }
                            Some(Err(e)) => {
                                // UNKNOWN STATE: the probe failed. The
                                // architecture's explicit failure
                                // semantics (the same verdict an
                                // ambiguous identity resolution gets:
                                // P1.5/P0.3 — unverifiable, software
                                // serves the output) apply, but the
                                // failure is OBSERVABLE and diagnosable
                                // (node + error), never a silent fold
                                // into "no route".
                                //
                                // The node-removal race (the device
                                // left between resolution and probe)
                                // answers the typed NodeGone variant —
                                // expected churn on every disconnect;
                                // logged at DEBUG. Everything else
                                // (timeout, lost connection) is a real
                                // backend problem: WARN.
                                if matches!(e, asha_audio::pw::PwCallError::NodeGone { .. }) {
                                    self.logger.debug(&format!(
                                        "[OUTPUT-VOLUME] route probe raced the node removal \
                                         ({node}): {e}"
                                    ));
                                } else {
                                    self.logger.warn(&format!(
                                        "[OUTPUT-VOLUME] route probe FAILED for node {node}: \
                                         {e} — the output stays unverifiable and the software \
                                         strategy serves it"
                                    ));
                                }
                                false
                            }
                        }
                    });
                    #[cfg(not(feature = "pipewire"))]
                    let pw_mediated = false;
                    let availability = match (info.has_volume, pw_mediated) {
                        // The transport OWNER exposes an active
                        // hardware-volume surface on the node's route:
                        // application control is SUPPORTED through the
                        // documented node-volume interface.
                        (_, true) => ControlAvailability::ControlSupported,
                        (true, false) => ControlAvailability::OwnedBySystem,
                        (false, false) => ControlAvailability::PropertyAbsent,
                    };
                    let usability = match availability {
                        ControlAvailability::PropertyAbsent => HardwareVolumeUsability::Unsupported,
                        ControlAvailability::ControlSupported => HardwareVolumeUsability::Usable,
                        _ => HardwareVolumeUsability::Unknown,
                    };
                    let scale = if info.has_volume || pw_mediated {
                        Some(info.category.scale_bounds().into_scale())
                    } else {
                        None
                    };
                    // The pw-node scale registration: the publish
                    // surface translates the engine's raw through
                    // THESE bounds (the single authority — the same
                    // bounds the capability note registered).
                    #[cfg(feature = "pipewire")]
                    if pw_mediated {
                        if let Some((_, scales)) = self.pw_dispatcher.lock_recover().as_ref() {
                            scales
                                .lock_recover()
                                .insert(sink.clone(), info.category.scale_bounds());
                        }
                    }
                    // The dispatch registry's LIVE sink→MAC mapping
                    // (P1.1: the routed dispatcher resolves through
                    // it at dispatch time).
                    self.transport_dispatch.lock_recover().note_sink(&sink, mac);
                    self.note_output_capability_bluetooth(&sink, category, usability, scale);
                    if pw_mediated {
                        // P3: the protocol override (pw-node) + the
                        // ControlSupported availability, set together.
                        #[cfg(feature = "pipewire")]
                        self.output_volume.note_pw_mediated(&sink);
                        #[cfg(not(feature = "pipewire"))]
                        {
                            let _ = &sink;
                        }
                    } else {
                        self.output_volume
                            .note_control_availability(&sink, availability);
                    }
                    let generation = self
                        .device_lifecycle
                        .lock_recover()
                        .connection_generation(mac);
                    self.output_volume.note_output_generation(&sink, generation);
                    self.logger.info(&format!(
                        "[OUTPUT-VOLUME] transport {mac} ({}): category {:?}, direction {:?}, \
                         volume property {}, control {} — the software strategy serves it",
                        info.path,
                        info.category,
                        info.direction,
                        if info.has_volume { "present" } else { "absent" },
                        match availability {
                            ControlAvailability::OwnedBySystem => {
                                "owned by the system audio stack"
                            }
                            ControlAvailability::PropertyAbsent => "absent",
                            _ => "unknown",
                        },
                    ));
                }
            }
            Err(e) => {
                // A discovery failure keeps the previous table (a
                // transient D-Bus hiccup never clears state); the
                // next lifecycle event retries.
                self.logger
                    .debug(&format!("[OUTPUT-VOLUME] transport discovery failed: {e}"));
            }
        }
    }

    /// A device (re)connected: the bridge registers it when it is a
    /// new participant, then re-applies its requested byte under the
    /// new connection generation.
    #[cfg(feature = "pipewire")]
    pub(super) fn hw_volume_on_reconnect(self: &Arc<Self>, mac: &str) {
        let bridge = self.hw_volume.lock_recover().clone();
        if let Some(bridge) = bridge {
            let last = self.coordinator.last_volume();
            bridge.on_device_reconnected(mac, last);
        }
    }

    /// A device disconnected for good (removed from the lifecycle
    /// registry's identity set): it leaves the bridge's volume group
    /// — its in-flight operation is dropped (a late completion finds
    /// no state and is stale by construction) and the survivors'
    /// state is untouched.
    #[cfg(feature = "pipewire")]
    #[allow(dead_code)]
    pub(super) fn hw_volume_on_device_gone(self: &Arc<Self>, mac: &str) {
        let bridge = self.hw_volume.lock_recover().clone();
        if let Some(bridge) = bridge {
            bridge.on_device_gone(mac);
        }
    }
}
