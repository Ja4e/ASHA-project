// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Node/device proxy binding and routing-gate snapshots.

use super::*;

/// Run `f` on every branch route; returns the max generation seen
/// after the call (0 when there are no branches).
pub(super) fn for_each_branch(ctx: &LoopCtx, f: impl Fn(&mut Branch) -> u64) -> u64 {
    let g = &mut *ctx.graph.borrow_mut();
    let mut generation = 0u64;
    for route in g.routes.values_mut() {
        if let RouteState::Branch(branch) = route {
            generation = generation.max(f(branch));
        }
    }
    generation
}

/// The routing-gate snapshot: one report per branch.
pub(super) fn gate_snapshot(ctx: &LoopCtx) -> RoutingGateSnapshot {
    let g = ctx.graph.borrow();
    let mut branches = Vec::new();
    let mut generation = 0u64;
    for (id, route) in g.routes.iter() {
        let RouteState::Branch(branch) = route else {
            continue;
        };
        let present =
            g.nodes.contains_key(&branch.playback_name) && g.nodes.contains_key(&branch.target);
        let streaming = branch.playback.state() == pw::stream::StreamState::Streaming;
        let report = branch.report(id, present, streaming);
        generation = generation.max(report.generation);
        branches.push(report);
    }
    RoutingGateSnapshot {
        generation,
        branches,
    }
}

/// Bind a FRESH proxy for the node of a sink name (PipeWire proxies
/// are one-per-operation here; they are not `Clone`). Registers the
/// Props-tracking listener on the first bind only. `None` when the
/// name is not in the graph.
pub(super) fn bind_node(ctx: &LoopCtx, name: &str) -> Option<(u32, pw::node::Node)> {
    let (rec, need_listener) = {
        let g = &mut *ctx.graph.borrow_mut();
        let rec = g.nodes.get(name)?.clone();
        let need_listener = !g._node_listeners.contains_key(&rec.id);
        (rec, need_listener)
    };
    let obj = make_global(rec.id, pw::types::ObjectType::Node, rec.version);
    let node = ctx.registry.bind::<pw::node::Node, _>(&obj).ok()?;
    // Param events only flow to SUBSCRIBED proxies: every fresh bind
    // subscribes to Props (the volume surface) up front.
    node.subscribe_params(&[pw::spa::param::ParamType::Props]);
    node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
    if need_listener {
        let node_id = rec.id;
        // The listener's IDENTITY: the incarnation of the node this
        // proxy bound. Every callback below must still match it —
        // a removed-then-reused global id must not accept the dead
        // proxy's delayed events.
        let node_incarnation = rec.incarnation;
        let graph = Rc::clone(&ctx.graph);
        let info_graph = Rc::clone(&ctx.graph);
        let inner = Arc::clone(&ctx.inner);
        let node_name = name.to_owned();
        let listener = node
            .add_listener_local()
            .info(move |info: &pw::node::NodeInfoRef| {
                // The identity gate FIRST: a delayed NodeInfo from a
                // removed (or id-reused) node must not touch the
                // state cache of the id's current occupant.
                if !node_incarnation_is_current(&info_graph.borrow(), node_id, node_incarnation) {
                    return;
                }
                // The node's run state: a SUSPENDED adapter normalizes
                // channelVolumes (no channelmix instantiated) — the
                // hardware-volume publication verifier must know which
                // readback contract applies.
                let state = match info.state() {
                    pw::node::NodeState::Suspended | pw::node::NodeState::Creating => {
                        NodeRunState::Suspended
                    }
                    pw::node::NodeState::Running
                    | pw::node::NodeState::Idle
                    | pw::node::NodeState::Error(_) => NodeRunState::Live,
                };
                info_graph.borrow_mut().node_states.insert(node_id, state);
            })
            .param(move |_seq, id, _index, _next, param| {
                // THE IDENTITY GATE for every param answer this proxy
                // originated: the node that bound this listener must
                // still BE the current occupant of its global id. A
                // delayed Props/Route answer after removal — or after
                // the id was reused by a different node — is dropped
                // here (numeric-id membership alone cannot tell the
                // two apart).
                if !node_incarnation_is_current(&graph.borrow(), node_id, node_incarnation) {
                    return;
                }
                if id == pw::spa::param::ParamType::Props {
                    let Some(pod) = param else { return };
                    if let Some(parsed) = parse_props(pod) {
                        // A WATCHED node's Props are also broadcast: the
                        // hardware-volume bridge's receive surface (the
                        // app filters by the event's sink name).
                        let watched = graph.borrow().watched_nodes.contains(&node_id);
                        if watched {
                            inner.broadcast(PulseEvent::Sink {
                                kind: PulseEventKind::Change,
                                name: node_name.clone(),
                            });
                        }
                        graph.borrow_mut().node_props.insert(node_id, parsed);
                    }
                } else if id == pw::spa::param::ParamType::Route {
                    // P3 — the route's mixer surface: cached for the
                    // detection probe (ReadNodeRoute). A watched node
                    // ALSO broadcasts (a remote volume change moves the
                    // route's channelVolumes — the app observes it).
                    let Some(pod) = param else { return };
                    if let Some(parsed) = parse_route_props(pod) {
                        let watched = graph.borrow().watched_nodes.contains(&node_id);
                        if watched {
                            inner.broadcast(PulseEvent::Sink {
                                kind: PulseEventKind::Change,
                                name: node_name.clone(),
                            });
                        }
                        graph.borrow_mut().node_routes.insert(node_id, parsed);
                    }
                }
            })
            .register();
        let g = &mut *ctx.graph.borrow_mut();
        // The subscriber proxy is KEPT ALIVE: param events die with
        // the proxy. The fresh per-operation proxies (returned to the
        // callers) are write/enum surfaces only.
        g.node_subscribers.insert(rec.id, node);
        g._node_listeners.insert(rec.id, listener);
        let obj = make_global(rec.id, pw::types::ObjectType::Node, rec.version);
        let fresh = ctx.registry.bind::<pw::node::Node, _>(&obj).ok()?;
        return Some((rec.id, fresh));
    }
    Some((rec.id, node))
}

/// Bind a FRESH proxy for a device; registers the Route-tracking
/// listener on the first bind.
pub(super) fn bind_device(ctx: &LoopCtx, device_id: u32) -> Option<pw::device::Device> {
    let (version, need_listener) = {
        let g = &mut *ctx.graph.borrow_mut();
        let version = g.devices.get(&device_id).copied()?;
        let need_listener = !g._device_listeners.contains_key(&device_id);
        (version, need_listener)
    };
    let obj = make_global(device_id, pw::types::ObjectType::Device, version);
    let device = ctx.registry.bind::<pw::device::Device, _>(&obj).ok()?;
    // Route events only flow to subscribed proxies.
    device.subscribe_params(&[pw::spa::param::ParamType::Route]);
    device.enum_params(0, Some(pw::spa::param::ParamType::Route), 0, u32::MAX);
    if need_listener {
        let graph = Rc::clone(&ctx.graph);
        // The listener's IDENTITY: the incarnation of the device this
        // proxy bound. A Route answer can arrive AFTER the device left
        // the graph (the probe's enum was in flight at removal) — or
        // after the global id was REUSED by a different device: the
        // verdict must not leak to the new occupant. The incarnation
        // gate rejects both.
        let device_incarnation = *graph.borrow().device_incarnations.get(&device_id)?;
        let listener = device
            .add_listener_local()
            .param(move |_seq, id, _index, _next, param| {
                if id != pw::spa::param::ParamType::Route {
                    return;
                }
                // THE IDENTITY GATE: accept the verdict only from the
                // device that subscribed — never from a removed
                // device's in-flight answer, never onto a reused id.
                if !device_incarnation_is_current(&graph.borrow(), device_id, device_incarnation) {
                    return;
                }
                let Some(pod) = param else { return };
                if let Some(parsed) = parse_route_props(pod) {
                    graph
                        .borrow_mut()
                        .route_hardware
                        .insert(device_id, parsed.hardware);
                }
            })
            .register();
        let g = &mut *ctx.graph.borrow_mut();
        // The subscriber proxy is KEPT ALIVE (events die with it).
        g.device_subscribers.insert(device_id, device);
        g._device_listeners.insert(device_id, listener);
        let obj = make_global(device_id, pw::types::ObjectType::Device, version);
        let fresh = ctx.registry.bind::<pw::device::Device, _>(&obj).ok()?;
        return Some(fresh);
    }
    Some(device)
}
