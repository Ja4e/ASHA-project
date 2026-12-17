// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! PipeWire registry global/remove bookkeeping and graph helpers.

use super::*;

/// One registry `global` event: full graph bookkeeping + the sink
/// snapshot/events + the metadata bind. Borrows are scoped per arm:
/// the metadata bind takes its own.
pub(super) fn on_global(
    ctx: &LoopCtx,
    obj: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>,
) {
    use pw::types::ObjectType;
    let Some(props) = obj.props else { return };
    match obj.type_ {
        ObjectType::Node => {
            let name = props.get("node.name").unwrap_or_default().to_string();
            if name.is_empty() {
                return;
            }
            let device_id = props.get("device.id").and_then(|v| v.parse::<u32>().ok());
            // P1.3 — the node→device edge (the correlation surface):
            // a BlueZ device's audio nodes carry the owning device's
            // global id.
            if let Some(dev) = device_id {
                ctx.graph.borrow_mut().node_devices.insert(obj.id, dev);
            }
            let incarnation = ctx.graph.borrow_mut().fresh_incarnation();
            let rec = NodeRec {
                id: obj.id,
                version: obj.version,
                device_id,
                incarnation,
            };
            {
                let mut g = ctx.graph.borrow_mut();
                g.nodes.insert(name.clone(), rec);
                g.node_incarnations.insert(obj.id, incarnation);
            }
            // The sinks snapshot + events: Audio/Sink nodes only.
            if props.get("media.class") == Some("Audio/Sink") {
                let description = props.get("node.description").map(str::to_string);
                replace_sink(
                    &ctx.inner,
                    SinkGlobal {
                        info: SinkInfo {
                            name: name.clone(),
                            description,
                        },
                    },
                );
                ctx.inner.broadcast(PulseEvent::Sink {
                    kind: PulseEventKind::New,
                    name,
                });
            }
        }
        ObjectType::Port => {
            let node_id = props.get("node.id").and_then(|v| v.parse::<u32>().ok());
            let direction = props.get("port.direction").unwrap_or_default();
            let out = direction.eq_ignore_ascii_case("out");
            if let Some(node_id) = node_id {
                ctx.graph.borrow_mut().ports.insert(
                    obj.id,
                    PortRec {
                        node_id,
                        out,
                        channel: props.get("audio.channel").unwrap_or_default().to_string(),
                    },
                );
            }
        }
        ObjectType::Link => {
            let out_node = props
                .get("link.output.node")
                .and_then(|v| v.parse::<u32>().ok());
            let out_port = props
                .get("link.output.port")
                .and_then(|v| v.parse::<u32>().ok());
            let in_node = props
                .get("link.input.node")
                .and_then(|v| v.parse::<u32>().ok());
            let in_port = props
                .get("link.input.port")
                .and_then(|v| v.parse::<u32>().ok());
            if let (Some(o), Some(op), Some(i), Some(ip)) = (out_node, out_port, in_node, in_port) {
                ctx.graph.borrow_mut().links.insert(obj.id, (o, op, i, ip));
            }
        }
        ObjectType::Device => {
            // P1.3 — capture the device's BlueZ identity from the
            // GLOBAL PROPS (the authoritative correlation surface;
            // never a guessed node-name convention):
            //   device.api = "bluez5"                      (the family)
            //   api.bluez5.address = "AA:BB:CC:DD:EE:FF"   (the MAC)
            let is_bluez = props.get("device.api") == Some("bluez5");
            let mac = props
                .get("api.bluez5.address")
                .map(|a| a.to_ascii_lowercase());
            let identity = if is_bluez { mac } else { None };
            let mut g = ctx.graph.borrow_mut();
            let incarnation = g.fresh_incarnation();
            g.devices.insert(obj.id, obj.version);
            g.bluez_devices.insert(obj.id, identity);
            g.device_incarnations.insert(obj.id, incarnation);
        }
        ObjectType::Metadata
            if props.get("metadata.name") == Some("default")
                && ctx.graph.borrow().metadata_global.is_none() =>
        {
            bind_default_metadata(ctx, obj.id, obj.version);
        }
        _ => {}
    }
}

/// The graph bookkeeping half of one registry `global_remove`
/// event: drop every per-global record and, when the id was a node,
/// the node's name (the caller then broadcasts the sink Remove).
///
/// The node's cached Route metadata goes WITH the node: a removed
/// node's route must not survive (a later node reusing the global id
/// would otherwise inherit the dead route's hardware-volume surface
/// verdict — the route cache must always represent the CURRENT
/// graph). Split out of `on_global_remove` so the lifecycle is
/// directly unit-testable without a live PipeWire connection.
pub(super) fn remove_global_bookkeeping(g: &mut Graph, id: u32) -> Option<String> {
    g.ports.remove(&id);
    g.links.remove(&id);
    g.devices.remove(&id);
    g.bluez_devices.remove(&id);
    g.node_devices.remove(&id);
    let sink = g
        .nodes
        .iter()
        .find(|(_, rec)| rec.id == id)
        .map(|(name, _)| name.clone());
    if let Some(name) = &sink {
        g.nodes.remove(name);
        g.node_subscribers.remove(&id);
        g._node_listeners.remove(&id);
        g.node_props.remove(&id);
        g.node_routes.remove(&id);
        g.node_states.remove(&id);
        g.watched_nodes.remove(&id);
    }
    // The node's incarnation dies with it: every callback still in
    // flight from the removed proxy is rejected from here on (the id
    // may already be, or later become, a DIFFERENT node's).
    g.node_incarnations.remove(&id);
    // The DEVICE-side lifecycle: the subscriber proxy, its listener
    // and the hardware-route verdict are per-DEVICE state — they die
    // with the device, so a reused device global id can never
    // inherit the previous device's hardware-route verdict, and a
    // late Route answer for the dead device finds no incarnation to
    // match (rejected by the identity gate).
    g.device_subscribers.remove(&id);
    g._device_listeners.remove(&id);
    g.route_hardware.remove(&id);
    g.device_incarnations.remove(&id);
    sink
}

/// THE CALLBACK IDENTITY GATE: whether `incarnation` is still the
/// CURRENT incarnation of `node_id`. PipeWire can remove node A,
/// reuse its global id for node B, and then deliver a delayed
/// callback that A's proxy originated: numeric-id membership would
/// accept it (B is a member). The incarnation is the tie-breaker —
/// a callback is accepted only when it belongs to the SAME graph
/// occupant that created it. Split out of the listeners so the
/// lifecycle is directly unit-testable without a live connection.
pub(super) fn node_incarnation_is_current(g: &Graph, node_id: u32, incarnation: u64) -> bool {
    g.node_incarnations
        .get(&node_id)
        .is_some_and(|current| *current == incarnation)
}

/// The device-side identity gate (the same contract for device Route
/// callbacks: a reused device global id must not accept the dead
/// device's in-flight Route answer).
pub(super) fn device_incarnation_is_current(g: &Graph, device_id: u32, incarnation: u64) -> bool {
    g.device_incarnations
        .get(&device_id)
        .is_some_and(|current| *current == incarnation)
}

/// One registry `global_remove` event: un-bookkeep + the sink
/// Remove event.
pub(super) fn on_global_remove(ctx: &LoopCtx, id: u32) {
    let removed_sink: Option<String> = {
        let g = &mut *ctx.graph.borrow_mut();
        remove_global_bookkeeping(g, id)
    };
    if let Some(name) = removed_sink {
        let mut sinks = ctx.inner.sinks.lock_recover();
        sinks.retain(|s| s.name != name);
        drop(sinks);
        ctx.inner.broadcast(PulseEvent::Sink {
            kind: PulseEventKind::Remove,
            name,
        });
    }
}

/// Replace/insert one sink in the snapshot (sorted by name, like the
/// pactl listing).
pub(super) fn replace_sink(inner: &Inner, entry: SinkGlobal) {
    let mut sinks = inner.sinks.lock_recover();
    sinks.retain(|s| s.name != entry.info.name);
    sinks.push(entry.info);
    sinks.sort_by(|a, b| a.name.cmp(&b.name));
}

/// Bind the "default" metadata proxy and track the `default.audio.sink`
/// property (the readback surface for `set_default_sink`).
pub(super) fn bind_default_metadata(ctx: &LoopCtx, id: u32, version: u32) {
    let obj = make_global(id, pw::types::ObjectType::Metadata, version);
    let Ok(metadata) = ctx.registry.bind::<pw::metadata::Metadata, _>(&obj) else {
        return;
    };
    let inner = Arc::clone(&ctx.inner);
    let listener = metadata
        .add_listener_local()
        .property(move |subject, key, _type, value| {
            if subject == 0 && key == Some(DEFAULT_SINK_KEY) {
                inner.set_default_sink(value.map(parse_default_sink_value));
            }
            0
        })
        .register();
    let g = &mut *ctx.graph.borrow_mut();
    g.metadata_global = Some((id, version));
    g.metadata_proxy = Some(metadata);
    g._metadata_listener = Some(listener);
}

/// The default-sink metadata value: a node name, possibly quoted or a
/// `{"name": ...}` object spelling.
pub(super) fn parse_default_sink_value(value: &str) -> String {
    let trimmed = value.trim().trim_matches('"');
    if trimmed.starts_with('{') {
        // The object spelling: extract the "name" member (a tiny
        // scan; serde_json is not a dependency of this crate).
        if let Some(idx) = trimmed.find("\"name\"") {
            let rest = &trimmed[idx + 6..];
            if let Some(colon) = rest.find(':') {
                let rest = rest[colon + 1..].trim_start();
                if let Some(stripped) = rest.strip_prefix('"') {
                    if let Some(end) = stripped.find('"') {
                        return stripped[..end].to_string();
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

/// A synthetic GlobalObject for an on-demand bind (props are never
/// read by `bind`).
pub(super) fn make_global(
    id: u32,
    type_: pw::types::ObjectType,
    version: u32,
) -> pw::registry::GlobalObject<&'static pw::spa::utils::dict::DictRef> {
    pw::registry::GlobalObject {
        id,
        permissions: pw::permissions::PermissionFlags::all(),
        type_,
        version,
        props: None,
    }
}

/// The `done` dispatch: run the first pending continuation the server
/// has answered (sync answers are ordered; the seq comparison covers
/// both an exact echo and server-side increments).
pub(super) fn on_done(ctx: &LoopCtx, seq: pw::spa::utils::result::AsyncSeq) {
    let seq = seq.seq();
    let pending = {
        let g = &mut *ctx.graph.borrow_mut();
        let Some(pos) = g.pending.iter().position(|(s, _)| *s <= seq) else {
            return;
        };
        g.pending.remove(pos).map(|(_, p)| p)
    };
    if let Some(pending) = pending {
        dispatch(ctx, pending);
    }
}

/// Register a sync round trip and its continuation. On a `sync`
/// transport error the pending step is handed back so its own reply
/// channel gets the failure (never a lost answer). The error tuple
/// carries the pending step by design (a boxed dance would only move
/// the same bytes around).
#[allow(clippy::result_large_err)]
pub(super) fn sync_then(ctx: &LoopCtx, pending: Pending) -> Result<(), (PwCallError, Pending)> {
    let seq = ctx.graph.borrow_mut().next_sync();
    if let Err(e) = ctx.core.sync(seq) {
        return Err((
            PwCallError::Other(format!("pw_core_sync failed: {e}")),
            pending,
        ));
    }
    ctx.graph.borrow_mut().pending.push_back((seq, pending));
    Ok(())
}
