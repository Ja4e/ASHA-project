// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Completion dispatch for acknowledged native backend operations.

use super::*;

/// Dispatch one acknowledged continuation: VERIFY the graph
/// observation, then reply.
pub(crate) fn dispatch(ctx: &LoopCtx, pending: Pending) {
    match pending {
        Pending::NodeCreated {
            reply,
            id,
            name,
            retries,
        } => {
            let present = ctx.graph.borrow().nodes.contains_key(&name);
            if present {
                let _ = reply.send(Ok(id));
            } else if rearm(ctx, retries, |retries| Pending::NodeCreated {
                reply: reply.clone(),
                id: id.clone(),
                name: name.clone(),
                retries,
            }) {
            } else {
                let _ = reply.send(Err(PwCallError::Other(format!(
                    "the server did not materialize the null-sink node {name}"
                ))));
            }
        }
        Pending::NodeGone { reply, name } => {
            let gone = !ctx.graph.borrow().nodes.contains_key(&name);
            let _ = reply.send(if gone {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "the node {name} is still in the graph after unload"
                )))
            });
        }
        Pending::BranchCreated {
            reply,
            id,
            capture,
            playback,
            retries,
        } => {
            let g = ctx.graph.borrow();
            let ok = g.nodes.contains_key(&capture) && g.nodes.contains_key(&playback);
            drop(g);
            if ok {
                let _ = reply.send(Ok(id));
            } else if rearm(ctx, retries, |retries| Pending::BranchCreated {
                reply: reply.clone(),
                id: id.clone(),
                capture: capture.clone(),
                playback: playback.clone(),
                retries,
            }) {
            } else {
                let _ = reply.send(Err(PwCallError::Other(format!(
                    "the server did not materialize the branch {capture} -> {playback}"
                ))));
            }
        }
        Pending::BranchGone {
            reply,
            capture,
            playback,
        } => {
            let g = ctx.graph.borrow();
            let ok = !g.nodes.contains_key(&capture) && !g.nodes.contains_key(&playback);
            let _ = reply.send(if ok {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "the branch {capture} -> {playback} is still in the graph after unload"
                )))
            });
        }
        Pending::CombinedNodeCreated {
            reply,
            id,
            combined,
            slaves,
            retries,
        } => {
            // The combined node must be present; then create the
            // links into the slaves (the combiner passes the null
            // sink NAMES as the slaves — the graph's node ids come
            // from the registry).
            let ids = {
                let g = ctx.graph.borrow();
                let Some(combined_id) = g.nodes.get(&combined).map(|r| r.id) else {
                    drop(g);
                    if rearm(ctx, retries, |retries| Pending::CombinedNodeCreated {
                        reply: reply.clone(),
                        id: id.clone(),
                        combined: combined.clone(),
                        slaves: slaves.clone(),
                        retries,
                    }) {
                        return;
                    }
                    let _ = reply.send(Err(PwCallError::Other(format!(
                        "the server did not materialize the combined sink {combined}"
                    ))));
                    return;
                };
                let mut ids = Vec::new();
                for slave in &slaves {
                    let Some(slave_id) = g.nodes.get(slave).map(|r| r.id) else {
                        drop(g);
                        if rearm(ctx, retries, |retries| Pending::CombinedNodeCreated {
                            reply: reply.clone(),
                            id: id.clone(),
                            combined: combined.clone(),
                            slaves: slaves.clone(),
                            retries,
                        }) {
                            return;
                        }
                        let _ = reply.send(Err(PwCallError::Other(format!(
                            "the slave {slave} is not in the graph for the combined {combined}"
                        ))));
                        return;
                    };
                    ids.push((combined_id, slave_id));
                }
                ids
            };
            match create_combined_links(ctx, &ids) {
                Ok(links) => {
                    // The links join the route state (the unload path
                    // owns them from here on).
                    let expected = links.len();
                    if let Some(RouteState::Combined { links: slot, .. }) =
                        ctx.graph.borrow_mut().routes.get_mut(&id)
                    {
                        *slot = links;
                    }
                    let pending = Pending::CombinedLinksCreated {
                        reply,
                        id,
                        combined,
                        expected_links: expected,
                        retries: 0,
                    };
                    if let Err((e, pending)) = sync_then(ctx, pending) {
                        pending.fail(e);
                    }
                }
                Err(e) => {
                    // Port globals lag the node's creation by a round
                    // trip: the no-ports case retries (bounded,
                    // event-driven). A factory refusal tears the whole
                    // partial route down instead.
                    if matches!(e, PwCallError::NoPortsToLink(_))
                        && rearm(ctx, retries, |retries| Pending::CombinedNodeCreated {
                            reply: reply.clone(),
                            id: id.clone(),
                            combined: combined.clone(),
                            slaves: slaves.clone(),
                            retries,
                        })
                    {
                        return;
                    }
                    let route = ctx.graph.borrow_mut().routes.remove(&id);
                    if let Some(RouteState::Combined { node, links, .. }) = route {
                        for link in links {
                            let _ = ctx.core.destroy_object(link);
                        }
                        let _ = ctx.core.destroy_object(node);
                    }
                    let _ = reply.send(Err(e));
                }
            }
        }
        Pending::CombinedLinksCreated {
            reply,
            id,
            combined,
            expected_links,
            retries,
        } => {
            // The links must be present in the graph: count every
            // link whose output node is the combined node.
            let ok = {
                let g = ctx.graph.borrow();
                let Some(combined_id) = g.nodes.get(&combined).map(|r| r.id) else {
                    drop(g);
                    if rearm(ctx, retries, |retries| Pending::CombinedLinksCreated {
                        reply: reply.clone(),
                        id: id.clone(),
                        combined: combined.clone(),
                        expected_links,
                        retries,
                    }) {
                        return;
                    }
                    let _ = reply.send(Err(PwCallError::Other(format!(
                        "the combined sink {combined} vanished while linking"
                    ))));
                    return;
                };
                let linked = g
                    .links
                    .values()
                    .filter(|(out, _, _, _)| *out == combined_id)
                    .count();
                expected_links > 0 && linked >= expected_links
            };
            if ok {
                let _ = reply.send(Ok(id));
            } else if rearm(ctx, retries, |retries| Pending::CombinedLinksCreated {
                reply: reply.clone(),
                id: id.clone(),
                combined: combined.clone(),
                expected_links,
                retries,
            }) {
            } else {
                let _ = reply.send(Err(PwCallError::Other(format!(
                    "the combined sink {combined} has an incomplete link set in the graph"
                ))));
            }
        }
        Pending::CombinedGone { reply, combined } => {
            let node_gone = !ctx.graph.borrow().nodes.contains_key(&combined);
            let _ = reply.send(if node_gone {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "the combined sink {combined} is still in the graph after unload"
                )))
            });
        }
        Pending::DefaultSinkWritten {
            reply,
            expected,
            retries,
        } => {
            let observed = ctx.inner.default_sink.lock_recover().clone();
            if observed.as_deref() == Some(expected.as_str()) {
                let _ = reply.send(Ok(()));
            } else if rearm(ctx, retries, |retries| Pending::DefaultSinkWritten {
                reply: reply.clone(),
                expected: expected.clone(),
                retries,
            }) {
            } else {
                let _ = reply.send(Err(PwCallError::Other(format!(
                    "the default-sink metadata did not read back {expected} (observed {observed:?})"
                ))));
            }
        }
        Pending::VolumeWritten {
            reply,
            node,
            expected,
        } => {
            let observed = ctx.graph.borrow().node_props.get(&node).cloned();
            let verified = observed
                .as_ref()
                .map(|p| volumes_match(&p.effective(), &expected))
                .unwrap_or(false);
            let _ = reply.send(if verified {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "the node's Props did not read back the written volumes (observed {observed:?})"
                )))
            });
        }
        Pending::HardwareVolumeWritten {
            reply,
            node,
            expected,
        } => {
            let (observed, state) = {
                let g = ctx.graph.borrow();
                (
                    g.node_props.get(&node).cloned(),
                    g.node_states.get(&node).copied(),
                )
            };
            // The verification contract is state-gated:
            // * LIVE node (channelmix instantiated): the channel
            //   vector MUST read back the published value. Unity
            //   softVolumes alone proves NOTHING there — an active
            //   node whose channelVolumes did not take the write is a
            //   FAILED publication, not a suspended-adapter
            //   normalization.
            // * SUSPENDED adapter (no channelmix): the channelmix
            //   normalizes channelVolumes, so the soft-volume unity
            //   carrier is the verified proof — the write LANDED.
            // * UNKNOWN state (no NodeInfo yet): the STRICT live
            //   contract applies (never report success on the weaker
            //   evidence alone).
            let soft_is_unity = |p: &ParsedVolumes| {
                p.soft
                    .as_ref()
                    .is_some_and(|s| !s.is_empty() && s.iter().all(|v| (v - 1.0).abs() < 1e-6))
            };
            let verified = observed.as_ref().is_some_and(|p| {
                let channels_match = volumes_match(&p.effective(), &expected);
                match state {
                    Some(NodeRunState::Suspended) => channels_match || soft_is_unity(p),
                    _ => channels_match,
                }
            });
            let _ = reply.send(if verified {
                Ok(())
            } else {
                Err(PwCallError::Other(format!(
                    "the node's Props did not read back the hardware-volume publication \
                     (state {state:?}, observed {observed:?})"
                )))
            });
        }
        Pending::VolumeRead { reply, node } => {
            let percent = ctx
                .graph
                .borrow()
                .node_props
                .get(&node)
                .and_then(|p| p.effective().first().copied())
                .map(linear_to_percent);
            let _ = reply.send(Ok(percent));
        }
        Pending::ObserveRead { reply, node } => {
            let observed =
                ctx.graph
                    .borrow()
                    .node_props
                    .get(&node)
                    .map(|p| crate::routing::SinkObservation {
                        linear: p.effective().first().copied().unwrap_or(1.0),
                        channels: p.effective().len(),
                        muted: p.muted,
                        hardware: p.hardware,
                    });
            let _ = reply.send(Ok(observed));
        }
        Pending::Watched { reply } => {
            // The subscription and the watched flag were both set
            // BEFORE the sync was issued; the round trip proves the
            // server saw them.
            let _ = reply.send(Ok(()));
        }
        Pending::PropsRead { reply, node } => {
            let parsed = ctx.graph.borrow().node_props.get(&node).cloned();
            let _ = reply.send(Ok(parsed));
        }
        Pending::RoutePropsRead { reply, node } => {
            let parsed = ctx.graph.borrow().node_routes.get(&node).cloned();
            let _ = reply.send(Ok(parsed));
        }
        Pending::ProbeStep { state } => probe_advance(ctx, state),
    }
}
