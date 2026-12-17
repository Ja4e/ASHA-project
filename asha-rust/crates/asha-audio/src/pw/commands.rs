// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Loop-thread command handling and continuation dispatch for the native backend.

use super::*;

/// Serve one command on the loop thread.
pub(super) fn handle_cmd(cmd: Cmd, ctx: &LoopCtx, main_loop: &pw::main_loop::MainLoopRc) {
    match cmd {
        // create_null materializes the real node: the adapter factory
        // wraps support.null-audio-sink, the same object pw-cli and
        // pactl's module-null-sink produce. The Ok leaves this file
        // only after the registry confirms the node (NodeCreated).
        Cmd::CreateNull { spec, reply } => {
            let props = pw::properties::properties! {
                "factory.name" => "support.null-audio-sink",
                "media.class" => "Audio/Sink",
                "node.name" => spec.name.as_str(),
                "node.description" => spec.description.as_str(),
                "audio.position" => "FL,FR",
            };
            match ctx.core.create_object::<pw::node::Node>("adapter", &props) {
                Ok(node) => {
                    let id = ctx.graph.borrow_mut().take_route_id("pw-null");
                    ctx.graph.borrow_mut().routes.insert(
                        id.clone(),
                        RouteState::NullSink {
                            name: spec.name.clone(),
                            node,
                        },
                    );
                    let pending = Pending::NodeCreated {
                        reply,
                        id,
                        name: spec.name,
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(PwCallError::Other(format!(
                        "the adapter factory refused the null-sink node {}: {e}",
                        spec.name
                    ))));
                }
            }
        }

        // create_loopback materializes the real branch: the capture
        // + playback stream pair with the CLOSED gate. Creation is
        // acknowledged when both stream nodes are in the graph.
        Cmd::CreateLoopback { spec, reply } => {
            let id = ctx.graph.borrow_mut().take_route_id("pw-route");
            match Branch::create(&ctx.core, &spec, &id) {
                Ok(branch) => {
                    let (capture, playback) =
                        (branch.capture_name.clone(), branch.playback_name.clone());
                    ctx.graph
                        .borrow_mut()
                        .routes
                        .insert(id.clone(), RouteState::Branch(branch));
                    let pending = Pending::BranchCreated {
                        reply,
                        id,
                        capture,
                        playback,
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(PwCallError::Other(format!(
                        "the branch for {} -> {} could not be created: {e}",
                        spec.source, spec.sink
                    ))));
                }
            }
        }

        // create_combined materializes the combined virtual sink node,
        // then (after the node is acknowledged present) the
        // link-factory links into every slave, then (after the links
        // are acknowledged present) replies Ok. A partial graph is
        // never reported as a complete combined output.
        Cmd::CreateCombined { spec, reply } => {
            let props = pw::properties::properties! {
                "factory.name" => "support.null-audio-sink",
                "media.class" => "Audio/Sink",
                "node.name" => spec.name.as_str(),
                "node.description" => spec.description.as_str(),
                "audio.position" => "FL,FR",
            };
            match ctx.core.create_object::<pw::node::Node>("adapter", &props) {
                Ok(node) => {
                    let id = ctx.graph.borrow_mut().take_route_id("pw-comb");
                    // The node lives in the route state from the
                    // start: a failed link phase then tears the
                    // WHOLE partial graph down through the normal
                    // unload path.
                    ctx.graph.borrow_mut().routes.insert(
                        id.clone(),
                        RouteState::Combined {
                            name: spec.name.clone(),
                            node,
                            links: Vec::new(),
                        },
                    );
                    let pending = Pending::CombinedNodeCreated {
                        reply,
                        id,
                        combined: spec.name.clone(),
                        slaves: spec.slaves.clone(),
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(PwCallError::Other(format!(
                        "the adapter factory refused the combined sink {}: {e}",
                        spec.name
                    ))));
                }
            }
        }

        // set_default_sink writes the metadata and verifies the
        // listener's readback before Ok.
        Cmd::SetDefaultSink { name, reply } => {
            // The object spelling: WirePlumber's default-nodes
            // adoption parses {"name":...}; a bare name is re-asserted
            // with its own choice (observed on 0.5.8).
            let value = format!("{{\"name\":\"{name}\"}}");
            let written = {
                let g = ctx.graph.borrow();
                match &g.metadata_proxy {
                    Some(metadata) => {
                        metadata.set_property(0, DEFAULT_SINK_KEY, None, Some(value.as_str()));
                        true
                    }
                    None => false,
                }
            };
            if !written {
                let _ = reply.send(Err(PwCallError::Other(
                    "the server has no default metadata (no session manager?)".to_owned(),
                )));
                return;
            }
            let pending = Pending::DefaultSinkWritten {
                reply,
                expected: name,
                retries: 0,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // set_sink_volume_percent writes the node's Props and verifies
        // the parsed readback before Ok.
        Cmd::SetSinkVolume {
            name,
            percent,
            reply,
        } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "set volume",
                }));
                return;
            };
            let channels = ctx
                .graph
                .borrow()
                .node_props
                .get(&node_id)
                .map(|p| p.effective().len())
                .unwrap_or(2)
                .max(1);
            let linear = percent_to_linear(percent);
            let expected = vec![linear; channels];
            let pod = props_pod(&expected);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err(PwCallError::Other(
                        "the Props pod did not serialize".to_owned(),
                    )));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::VolumeWritten {
                reply,
                node: node_id,
                expected,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // sink_volume_percent: enum the node's Props (the listener
        // caches them), answer from the cache after the round trip.
        Cmd::GetSinkVolume { name, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Ok(None));
                return;
            };
            node.subscribe_params(&[pw::spa::param::ParamType::Props]);
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::VolumeRead {
                reply,
                node: node_id,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The hardware capability probe: verified readback with a
        // delta-then-restore write, then the device route check.
        Cmd::VolumeProbe { targets, reply } => {
            let state = ProbeState {
                reply,
                targets,
                idx: 0,
                caps: Vec::new(),
                node: None,
                device: None,
                original: None,
                delta_verified: false,
                phase: ProbePhase::Read,
            };
            probe_advance(ctx, state);
        }

        // Unload tears the route down and verifies the objects are
        // GONE before Ok (a dropped route id answers Ok immediately —
        // the same idempotence the pactl path has).
        Cmd::Unload { id, reply } => {
            let route = ctx.graph.borrow_mut().routes.remove(&id);
            match route {
                Some(RouteState::NullSink { name, node }) => {
                    if let Err(e) = ctx.core.destroy_object(node) {
                        let _ = reply.send(Err(PwCallError::Other(format!(
                            "destroying the node failed: {e}"
                        ))));
                        return;
                    }
                    let pending = Pending::NodeGone { reply, name };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Some(RouteState::Branch(mut branch)) => {
                    let (capture, playback) =
                        (branch.capture_name.clone(), branch.playback_name.clone());
                    if let Err(e) = branch.destroy() {
                        let _ = reply.send(Err(PwCallError::Other(e)));
                        return;
                    }
                    let pending = Pending::BranchGone {
                        reply,
                        capture,
                        playback,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Some(RouteState::Combined { name, node, links }) => {
                    for link in links {
                        let _ = ctx.core.destroy_object(link);
                    }
                    if let Err(e) = ctx.core.destroy_object(node) {
                        let _ = reply.send(Err(PwCallError::Other(format!(
                            "destroying the combined node failed: {e}"
                        ))));
                        return;
                    }
                    let pending = Pending::CombinedGone {
                        reply,
                        combined: name,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                None => {
                    let _ = reply.send(Ok(()));
                }
            }
        }

        Cmd::ListSinks { reply } => {
            let _ = reply.send(Ok(ctx.inner.sinks.lock_recover().clone()));
        }

        Cmd::DefaultSink { reply } => {
            let _ = reply.send(Ok(ctx.inner.default_sink.lock_recover().clone()));
        }

        // P1.3 — the BlueZ identity correlation: MAC -> the ACTUAL
        // playback sink nodes, through the graph's authoritative
        // device identity (never a name convention). Every
        // Audio/Sink node whose owning device's
        // `api.bluez5.address` equals the MAC is returned; the
        // caller treats >1 as AMBIGUOUS (an explicit capability
        // failure) and 0 as "no verified target".
        Cmd::ResolveBluezSink { mac, reply } => {
            let want = mac.to_ascii_lowercase();
            let g = ctx.graph.borrow();
            // The BlueZ device globals carrying this MAC.
            let device_ids: Vec<u32> = g
                .bluez_devices
                .iter()
                .filter(|(_, id)| id.as_deref() == Some(want.as_str()))
                .map(|(id, _)| *id)
                .collect();
            if device_ids.is_empty() {
                let _ = reply.send(Ok(None));
                return;
            }
            // The Audio/Sink nodes owned by those devices. The media
            // class is re-derived from the sinks snapshot (the
            // registry's Audio/Sink set).
            let sinks: std::collections::HashSet<String> = ctx
                .inner
                .sinks
                .lock_recover()
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let mut names: Vec<String> = g
                .nodes
                .iter()
                .filter(|(name, _)| sinks.contains(name.as_str()))
                .filter_map(|(name, rec)| {
                    rec.device_id
                        .and_then(|dev| g.node_devices.get(&rec.id).copied().or(Some(dev)))
                        .and_then(|dev| {
                            if device_ids.contains(&dev) {
                                Some(name.clone())
                            } else {
                                None
                            }
                        })
                })
                .collect();
            names.sort();
            let _ = reply.send(Ok(Some(names)));
        }

        // The routing gate: hold/release every branch's gate; the
        // generation is the max over the branches (they stay in step —
        // every transition touches every branch).
        Cmd::GateHold { reply } => {
            let generation = for_each_branch(ctx, |branch| branch.shared.gate.hold());
            let _ = reply.send(Ok(generation));
        }
        Cmd::GateRelease { reply } => {
            let generation = for_each_branch(ctx, |branch| branch.shared.gate.release());
            let _ = reply.send(Ok(generation));
        }
        Cmd::GateState { reply } => {
            let snapshot = gate_snapshot(ctx);
            let _ = reply.send(Ok(snapshot));
        }
        Cmd::SetBranchVolume { linear, reply } => {
            for_each_branch(ctx, |branch| {
                branch.shared.set_gain(linear);
                branch.shared.gate.generation()
            });
            let _ = reply.send(Ok(()));
        }

        // The per-output strategy write: ONE branch's gain, named by
        // its TARGET sink. A missing target is an explicit error (the
        // output is not currently routed), never a silent no-op — the
        // caller must know the gain did not land.
        Cmd::SetBranchVolumeForTarget {
            target,
            linear,
            reply,
        } => {
            let applied = std::sync::atomic::AtomicBool::new(false);
            for_each_branch(ctx, |branch| {
                if branch.target == target {
                    branch.shared.set_gain(linear);
                    applied.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                branch.shared.gate.generation()
            });
            let _ = reply.send(if applied.load(std::sync::atomic::Ordering::Relaxed) {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "no routed branch for target {target} (the output is not currently \
                     shared; the gain applies when its branch exists)"
                )))
            });
        }

        // The LIVE channel selection: the branch named by its null
        // sink (the side's source). A missing branch is an explicit
        // error (the side is not currently routed), never a silent
        // no-op.
        Cmd::SetBranchChannel {
            source,
            mode,
            reply,
        } => {
            // The found flag lives behind a Cell-style shared slot:
            // for_each_branch takes a Fn (it may visit branches more
            // than once), so a captured `let mut` cannot serve.
            let applied = std::sync::atomic::AtomicBool::new(false);
            for_each_branch(ctx, |branch| {
                if branch.source == source {
                    branch.shared.set_channel(mode);
                    applied.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                branch.shared.gate.generation()
            });
            let _ = reply.send(if applied.load(std::sync::atomic::Ordering::Relaxed) {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "no routed branch for source {source} (the side is not currently                      shared; the selection applies at the next routing start)"
                )))
            });
        }

        // The linear mirror write: the default sink's observed linear,
        // unchanged, verified by readback (no percent conversion).
        Cmd::SetSinkVolumeLinear {
            name,
            linear,
            reply,
        } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "set volume",
                }));
                return;
            };
            let channels = ctx
                .graph
                .borrow()
                .node_props
                .get(&node_id)
                .map(|p| p.effective().len())
                .unwrap_or(2)
                .max(1);
            let expected = vec![linear; channels];
            let pod = crate::pw_pod::props_pod(&expected);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err(PwCallError::Other(
                        "the Props pod did not serialize".to_owned(),
                    )));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::VolumeWritten {
                reply,
                node: node_id,
                expected,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The system volume authority's read: the node's Props, verified by
        // the round trip, parsed into the observation.
        Cmd::ObserveSink { name, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Ok(None));
                return;
            };
            node.subscribe_params(&[pw::spa::param::ParamType::Props]);
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::ObserveRead {
                reply,
                node: node_id,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // Mute with the volumes PRESERVED: re-emit the node's current
        // channel volumes plus the mute flag, verified by readback.
        Cmd::SetSinkMute { name, muted, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "set mute",
                }));
                return;
            };
            let (channels, current) = ctx
                .graph
                .borrow()
                .node_props
                .get(&node_id)
                .map(|p| (p.effective().len().max(1), p.effective()))
                .unwrap_or((2, vec![1.0, 1.0]));
            let volumes = if current.is_empty() {
                vec![1.0; channels]
            } else {
                current
            };
            let pod = crate::pw_pod::props_pod_with_mute(&volumes, muted);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err(PwCallError::Other(
                        "the Props pod did not serialize".to_owned(),
                    )));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::VolumeWritten {
                reply,
                node: node_id,
                expected: volumes,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The hardware-volume bridge's receive surface: bind the
        // node, subscribe Props, mark it WATCHED (every later Props
        // event broadcasts). Idempotent.
        Cmd::WatchNodeProps { name, reply } => {
            let Some((node_id, _node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "watch Props",
                }));
                return;
            };
            let added = ctx.graph.borrow_mut().watched_nodes.insert(node_id);
            if added {
                ctx.inner.broadcast(PulseEvent::Sink {
                    kind: PulseEventKind::Change,
                    name: name.clone(),
                });
            }
            let pending = Pending::Watched { reply };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The bridge's raw Props read: the full parsed volumes
        // (softVolumes included) from the listener's cache, after a
        // sync round trip proves the enum completed.
        Cmd::ReadNodeProps { name, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "read Props",
                }));
                return;
            };
            node.enum_params(0, Some(pw::spa::param::ParamType::Props), 0, u32::MAX);
            let pending = Pending::PropsRead {
                reply,
                node: node_id,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // P3 — the PipeWire-mediated path's DETECTION probe: enum the
        // node's Route param and answer the FIRST route whose nested
        // Props parse as volumes (the route's mixer surface). On a
        // bluez5 node under an active transport volume, PipeWire
        // exposes channelVolumes with the HARDWARE flag plus the
        // read-only volumeStep — the source-verified marker that the
        // TRANSPORT OWNER can execute hardware-volume writes (the
        // application then requests volume through the node Props,
        // never through the BlueZ transport directly).
        Cmd::ReadNodeRoute { name, reply } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "read Route",
                }));
                return;
            };
            node.enum_params(0, Some(pw::spa::param::ParamType::Route), 0, u32::MAX);
            let pending = Pending::RoutePropsRead {
                reply,
                node: node_id,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        // The bridge's publication: channelVolumes (HARDWARE-flagged)
        // + softVolumes = unity. Verified by read-back like every
        // write (the VolumeWritten arm checks the CHANNEL vector).
        Cmd::SetNodeHardwareVolume {
            name,
            channel_volumes,
            muted,
            reply,
        } => {
            let Some((node_id, node)) = bind_node(ctx, &name) else {
                let _ = reply.send(Err(PwCallError::NodeGone {
                    sink: name.clone(),
                    operation: "publish hardware volume",
                }));
                return;
            };
            let pod = crate::pw_pod::hardware_props_pod(&channel_volumes, muted);
            let pod = match pw::spa::pod::Pod::from_bytes(&pod) {
                Some(p) => p,
                None => {
                    let _ = reply.send(Err(PwCallError::Other(
                        "the Props pod did not serialize".to_owned(),
                    )));
                    return;
                }
            };
            node.set_param(pw::spa::param::ParamType::Props, 0, pod);
            let pending = Pending::HardwareVolumeWritten {
                reply,
                node: node_id,
                expected: channel_volumes,
            };
            if let Err((e, pending)) = sync_then(ctx, pending) {
                pending.fail(e);
            }
        }

        Cmd::Shutdown => {
            ctx.inner.disconnected.store(true, Ordering::SeqCst);
            main_loop.quit();
        }
    }
}

mod dispatch;
pub(super) use dispatch::dispatch;
