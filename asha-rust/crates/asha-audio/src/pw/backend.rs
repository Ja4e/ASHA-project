// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `RoutingBackend` implementation and public native-backend API surface.

use super::*;

impl RoutingBackend for NativeBackend {
    fn id(&self) -> &'static str {
        "native-pipewire"
    }

    fn describe(&self) -> String {
        "native PipeWire backend (in-process pipewire crate: server-acknowledged virtual sinks, \
         branch routes with gates, combined links, metadata, verified volumes; no pactl)"
            .to_owned()
    }

    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        self.call(|reply| Cmd::ListSinks { reply })
            .map_err(PwCallError::into_string)
    }

    fn resolve_bluez_sink(&mut self, mac: &str) -> Result<Option<Vec<String>>, String> {
        NativeBackend::resolve_bluez_sink(self, mac).map_err(PwCallError::into_string)
    }

    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        // The registry snapshot already carries descriptions.
        self.call(|reply| Cmd::ListSinks { reply })
            .map_err(PwCallError::into_string)
    }

    fn default_sink(&mut self) -> Result<Option<String>, String> {
        self.call(|reply| Cmd::DefaultSink { reply })
            .map_err(PwCallError::into_string)
    }

    fn list_modules(&mut self) -> Result<Vec<crate::routing::ForeignModule>, String> {
        // No pulse modules exist on the native path.
        Ok(Vec::new())
    }

    fn supports_module_reconcile(&self) -> bool {
        false
    }

    fn create_null(&mut self, spec: &NullSpec) -> Result<String, String> {
        self.call(|reply| Cmd::CreateNull {
            spec: spec.clone(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn create_loopback(&mut self, spec: &LoopbackSpec) -> Result<String, String> {
        self.call(|reply| Cmd::CreateLoopback {
            spec: spec.clone(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn create_combined(&mut self, spec: &CombineSpec) -> Result<String, String> {
        self.call(|reply| Cmd::CreateCombined {
            spec: spec.clone(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn set_default_sink(&mut self, sink: &str) -> Result<(), String> {
        self.call(|reply| Cmd::SetDefaultSink {
            name: sink.to_owned(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn sink_volume_percent(&mut self, sink: &str) -> Result<Option<u32>, String> {
        self.call(|reply| Cmd::GetSinkVolume {
            name: sink.to_owned(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn set_sink_volume_percent(&mut self, sink: &str, percent: u32) -> Result<(), String> {
        self.call(|reply| Cmd::SetSinkVolume {
            name: sink.to_owned(),
            percent,
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn unload(&mut self, id: &str) -> Result<(), String> {
        self.call(|reply| Cmd::Unload {
            id: id.to_owned(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn shared_handle(&self) -> Option<Box<dyn RoutingBackend>> {
        Some(Box::new(self.clone()))
    }

    fn event_source(&self) -> Option<Box<dyn PulseEventSource>> {
        // One listener channel per caller: the registry listener's
        // events fan out to every side of a dual start.
        let (tx, rx) = channel();
        self.inner.listeners.lock_recover().push(tx);
        Some(Box::new(RegistrySource { rx }))
    }

    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        self.call(|reply| Cmd::GateHold { reply })
            .map_err(PwCallError::into_string)
    }

    fn routing_gate_release(&mut self) -> Result<u64, String> {
        self.call(|reply| Cmd::GateRelease { reply })
            .map_err(PwCallError::into_string)
    }

    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        self.call(|reply| Cmd::GateState { reply })
            .map_err(PwCallError::into_string)
    }

    fn set_branch_volume(&mut self, linear: f32) -> Result<(), String> {
        self.call(|reply| Cmd::SetBranchVolume { linear, reply })
            .map_err(PwCallError::into_string)
    }

    fn set_branch_volume_for_target(&mut self, target: &str, linear: f32) -> Result<(), String> {
        self.call(|reply| Cmd::SetBranchVolumeForTarget {
            target: target.to_owned(),
            linear,
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn set_branch_channel(
        &mut self,
        source: &str,
        mode: crate::routing::ChannelMode,
    ) -> Result<(), String> {
        self.call(|reply| Cmd::SetBranchChannel {
            source: source.to_owned(),
            mode,
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn observe_sink(
        &mut self,
        name: &str,
    ) -> Result<Option<crate::routing::SinkObservation>, String> {
        self.call(|reply| Cmd::ObserveSink {
            name: name.to_owned(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn set_sink_volume_linear(&mut self, name: &str, linear: f32) -> Result<(), String> {
        self.call(|reply| Cmd::SetSinkVolumeLinear {
            name: name.to_owned(),
            linear,
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn set_sink_mute(&mut self, name: &str, muted: bool) -> Result<(), String> {
        self.call(|reply| Cmd::SetSinkMute {
            name: name.to_owned(),
            muted,
            reply,
        })
        .map_err(PwCallError::into_string)
    }

    fn probe_output_volume(&mut self, targets: &[String]) -> Result<VolumeProbeReport, String> {
        self.call(|reply| Cmd::VolumeProbe {
            targets: targets.to_vec(),
            reply,
        })
        .map_err(PwCallError::into_string)
    }
}

/// The hardware-volume bridge's transport surface: the two
/// bridge-specific operations, exposed as inherent methods (they are
/// NOT part of [`crate::routing::RoutingBackend`] — only the
/// hardware-volume path uses them, and the trait's implementors must
/// stay legacy-compatible). `&self`: every clone shares the one loop.
impl NativeBackend {
    /// Watch one node's Props forever: every Props event for `name`
    /// is broadcast through the event listeners as a sink Change.
    /// Idempotent. The caller then reads the CURRENT Props with
    /// [`Self::read_node_props`] on each broadcast.
    pub fn watch_node_props(&self, name: &str) -> Result<(), PwCallError> {
        self.call(|reply| Cmd::WatchNodeProps {
            name: name.to_owned(),
            reply,
        })
    }

    /// Read one node's current Props (a verified round trip: the
    /// answer comes from the listener's cache after the server
    /// acknowledged the enum). The bridge's receive path — the FULL
    /// parse including softVolumes (the guard check needs it).
    pub fn read_node_props(&self, name: &str) -> Result<Option<ParsedVolumes>, PwCallError> {
        self.call(|reply| Cmd::ReadNodeProps {
            name: name.to_owned(),
            reply,
        })
    }

    /// P3 — read one node's CURRENT Route mixer surface (the nested
    /// Props of its Route param, verified by the enum round trip):
    /// `hardware: true` + `volume_step: Some(_)` mark a
    /// PipeWire-owned transport hardware-volume surface (the
    /// application may request volume through the NODE Props —
    /// PipeWire, the transport acquirer, executes the hardware
    /// write). `Ok(None)` = no route volume surface.
    pub fn read_node_route(&self, name: &str) -> Result<Option<ParsedVolumes>, PwCallError> {
        self.call(|reply| Cmd::ReadNodeRoute {
            name: name.to_owned(),
            reply,
        })
    }

    /// P1.3 — resolve one BlueZ MAC to the device's ACTUAL playback
    /// sink node names through the graph's authoritative identity
    /// (the device global's `api.bluez5.address` + the node's
    /// `device.id` edge). `Ok(None)` = no BlueZ device node exists
    /// for that MAC; `Ok(Some(names))` = the verified targets (more
    /// than one is AMBIGUOUS — an explicit capability failure for
    /// the caller, never a guess). This is the correlation the old
    /// `bluez_output.MAC` name-convention guess replaced.
    pub fn resolve_bluez_sink(&self, mac: &str) -> Result<Option<Vec<String>>, PwCallError> {
        self.call(|reply| Cmd::ResolveBluezSink {
            mac: mac.to_owned(),
            reply,
        })
    }

    /// Publish the CONFIRMED hardware volume (channelVolumes, HARDWARE
    /// flag) with the UNITY software guard (softVolumes = 1.0) on one
    /// node. Verified by read-back.
    pub fn set_node_hardware_volume(
        &self,
        name: &str,
        channel_volumes: &[f32],
        muted: bool,
    ) -> Result<(), PwCallError> {
        self.call(|reply| Cmd::SetNodeHardwareVolume {
            name: name.to_owned(),
            channel_volumes: channel_volumes.to_vec(),
            muted,
            reply,
        })
    }
}

/// One listener's channel into the registry listener's broadcast.
struct RegistrySource {
    rx: Receiver<PulseEvent>,
}

impl PulseEventSource for RegistrySource {
    fn recv_timeout(&self, bound: Duration) -> Option<PulseEvent> {
        self.rx.recv_timeout(bound).ok()
    }
    fn try_recv(&self) -> Option<PulseEvent> {
        self.rx.try_recv().ok()
    }
}

/// The native topology helper: the routes the native backend creates
/// for one combiner topology (documented; the Cmd loop materializes
/// them). Kept for parity with the legacy wire sequence.
pub fn native_topology_plan(
    topology: &crate::combiner::Topology,
    mode: crate::routing::RoutingMode,
) -> Vec<String> {
    let mut plan = Vec::new();
    for (side, (sink, target)) in [
        (&topology.sink1, &topology.target1),
        (&topology.sink2, &topology.target2),
    ]
    .into_iter()
    .enumerate()
    {
        plan.push(format!("virtual sink {} -> route into {}", sink, target));
        if mode == crate::routing::RoutingMode::Separate {
            plan.push(format!(
                "  side {} carries the {} channel only",
                side + 1,
                if side == 0 { "left" } else { "right" }
            ));
        }
    }
    plan.push(format!("combined virtual sink {}", topology.comb));
    plan
}
