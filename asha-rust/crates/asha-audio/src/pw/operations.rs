// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Volume comparison, combined-link creation and volume-probe driver.

use super::*;

/// Volume comparison with tolerance (float Props round trips).
pub(super) fn volumes_match(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

/// Create the links from the combined node's monitor ports into every
/// slave's input ports (the module-combine-sink fan-out shape).
/// Ports are matched by audio channel when possible, else by order.
pub(super) fn create_combined_links(
    ctx: &LoopCtx,
    pairs: &[(u32, u32)],
) -> Result<Vec<pw::link::Link>, PwCallError> {
    let g = ctx.graph.borrow();
    let mut links = Vec::new();
    for (combined_id, slave_id) in pairs {
        let mut outs: Vec<(u32, &PortRec)> = g
            .ports
            .iter()
            .filter(|(_, p)| p.node_id == *combined_id && p.out)
            .map(|(id, p)| (*id, p))
            .collect();
        let mut ins: Vec<(u32, &PortRec)> = g
            .ports
            .iter()
            .filter(|(_, p)| p.node_id == *slave_id && !p.out)
            .map(|(id, p)| (*id, p))
            .collect();
        outs.sort_by(|a, b| a.1.channel.cmp(&b.1.channel));
        ins.sort_by(|a, b| a.1.channel.cmp(&b.1.channel));
        if outs.is_empty() || ins.is_empty() {
            return Err(PwCallError::NoPortsToLink(format!(
                "no ports to link: combined {combined_id} has {} out, slave {slave_id} has {} in",
                outs.len(),
                ins.len()
            )));
        }
        for (out_global, out) in outs {
            // The slave's in port for the same channel, or the first
            // when unlabelled.
            let in_match = ins
                .iter()
                .find(|(_, p)| p.channel == out.channel)
                .or_else(|| ins.first());
            let Some((in_global, _)) = in_match else {
                continue;
            };
            // Idempotence: an existing link for the same port pair is
            // not re-created (a retry after partial progress).
            let already = g.links.values().any(|(o, op, i, ip)| {
                *o == *combined_id && *op == out_global && *i == *slave_id && *ip == *in_global
            });
            if already {
                continue;
            }
            let props = pw::properties::properties! {
                "link.output.node" => combined_id.to_string().as_str(),
                "link.output.port" => out_global.to_string().as_str(),
                "link.input.node" => slave_id.to_string().as_str(),
                "link.input.port" => in_global.to_string().as_str(),
            };
            let link = match ctx
                .core
                .create_object::<pw::link::Link>("link-factory", &props)
            {
                Ok(link) => link,
                Err(e) => {
                    // Self-cleaning: destroy what this call created
                    // (the caller retries or tears the route down).
                    drop(g);
                    for link in links {
                        let _ = ctx.core.destroy_object(link);
                    }
                    return Err(PwCallError::Other(format!(
                        "the link factory refused {combined_id} -> {slave_id}: {e}"
                    )));
                }
            };
            links.push(link);
        }
    }
    Ok(links)
}

/// The probe machine's driver: runs on every sync completion until
/// every target is probed, then replies.
pub(super) fn probe_advance(ctx: &LoopCtx, mut state: ProbeState) {
    loop {
        // Start the next target when the current one is finished.
        if state.phase == ProbePhase::RouteRead {
            // The current target just completed: consume the phase.
        }
        if state.node.is_none() && state.phase == ProbePhase::Read {
            if state.idx >= state.targets.len() {
                let _ = state.reply.send(Ok(VolumeProbeReport {
                    targets: state.caps,
                }));
                return;
            }
            let target = state.targets[state.idx].clone();
            let bound = bind_node(ctx, &target);
            let Some((node_id, node)) = bound else {
                state.caps.push(TargetVolumeCaps {
                    target,
                    node_verified: false,
                    hardware: false,
                });
                state.idx += 1;
                continue;
            };
            state.node = Some(node_id);
            // Read the current volumes (the listener caches them).
            node.subscribe_params(&[pw::spa::param::ParamType::Props]);
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::ProbeStep { state };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
            return;
        }
        let Some(node_id) = state.node else {
            let _ = state.reply.send(Err(PwCallError::Other(
                "the volume probe state lost its bound node".to_owned(),
            )));
            return;
        };
        match state.phase {
            ProbePhase::Read => {
                // The enum round trip completed.
                let volumes = {
                    let g = ctx.graph.borrow();
                    g.node_props.get(&node_id).map(|p| p.effective())
                };
                let Some(volumes) = volumes.filter(|v| !v.is_empty()) else {
                    // No readable Props: not verified.
                    state.caps.push(TargetVolumeCaps {
                        target: state.targets[state.idx].clone(),
                        node_verified: false,
                        hardware: false,
                    });
                    state.idx += 1;
                    state.node = None;
                    continue;
                };
                state.original = Some(volumes.clone());
                // The delta write: 0.01 up (clamped), inaudible.
                let delta: Vec<f32> = volumes.iter().map(|v| (v + 0.01).min(10.0)).collect();
                let pod = props_pod(&delta);
                let Some(pod) = pw::spa::pod::Pod::from_bytes(&pod) else {
                    state.caps.push(TargetVolumeCaps {
                        target: state.targets[state.idx].clone(),
                        node_verified: false,
                        hardware: false,
                    });
                    state.idx += 1;
                    state.node = None;
                    continue;
                };
                if let Some((_, node)) = bind_node(ctx, &state.targets[state.idx]) {
                    node.set_param(pw::spa::param::ParamType::Props, 0, pod);
                }
                state.phase = ProbePhase::DeltaWritten;
                let pending = Pending::ProbeStep { state };
                if let Err((e, pending)) = sync_then(ctx, pending) {
                    pending.fail(e);
                }
                return;
            }
            ProbePhase::DeltaWritten => {
                // Verify the delta landed, then restore.
                let observed = ctx.graph.borrow().node_props.get(&node_id).cloned();
                let delta_verified = observed
                    .map(|p| {
                        volumes_match(
                            &p.effective(),
                            &state
                                .original
                                .as_ref()
                                .map(|v| v.iter().map(|x| (x + 0.01).min(10.0)).collect::<Vec<_>>())
                                .unwrap_or_default(),
                        )
                    })
                    .unwrap_or(false);
                // Restore the original volumes (best effort).
                if let Some(original) = state.original.clone() {
                    let pod = props_pod(&original);
                    if let Some(pod) = pw::spa::pod::Pod::from_bytes(&pod) {
                        if let Some((_, node)) = bind_node(ctx, &state.targets[state.idx]) {
                            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
                        }
                    }
                }
                // The device route check (the hardware marker).
                let device_id = ctx
                    .graph
                    .borrow()
                    .nodes
                    .get(&state.targets[state.idx])
                    .and_then(|rec| rec.device_id);
                if let Some(device_id) = device_id {
                    if let Some(device) = bind_device(ctx, device_id) {
                        device.subscribe_params(&[pw::spa::param::ParamType::Route]);
                        device.enum_params(0, Some(pw::spa::param::ParamType::Route), 0, u32::MAX);
                        state.device = Some(device_id);
                        state.delta_verified = delta_verified;
                        state.phase = ProbePhase::RouteRead;
                        let pending = Pending::ProbeStep { state };
                        if let Err((e, pending)) = sync_then(ctx, pending) {
                            pending.fail(e);
                        }
                        return;
                    }
                }
                // No device surface: hardware stays unverified.
                state.caps.push(TargetVolumeCaps {
                    target: state.targets[state.idx].clone(),
                    node_verified: delta_verified,
                    hardware: false,
                });
                state.idx += 1;
                state.node = None;
                state.phase = ProbePhase::Read;
                continue;
            }
            ProbePhase::RouteRead => {
                // The route round trip completed: consume the results.
                let hardware = state
                    .device
                    .and_then(|d| ctx.graph.borrow().route_hardware.get(&d).copied())
                    .unwrap_or(false);
                let node_verified = state.delta_verified;
                state.caps.push(TargetVolumeCaps {
                    target: state.targets[state.idx].clone(),
                    node_verified,
                    hardware,
                });
                state.idx += 1;
                state.node = None;
                state.device = None;
                state.original = None;
                state.delta_verified = false;
                state.phase = ProbePhase::Read;
                continue;
            }
        }
    }
}
