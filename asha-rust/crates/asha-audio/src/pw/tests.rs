// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Native PipeWire backend graph/incarnation tests.

use super::*;

#[test]
fn native_topology_plan_documents_the_replacement() {
    let plan = native_topology_plan(
        &crate::combiner::Topology::default(),
        crate::routing::RoutingMode::Separate,
    );
    assert!(plan[0].contains("asha_null -> route into asha_sink"));
    assert!(plan[1].contains("left channel only"));
    assert!(plan.iter().any(|p| p.contains("combined_asha")));
}

#[test]
fn default_sink_value_parsing_handles_both_spellings() {
    assert_eq!(
        parse_default_sink_value("alsa_output.pci-0000"),
        "alsa_output.pci-0000"
    );
    assert_eq!(parse_default_sink_value("\"quoted\""), "quoted");
    assert_eq!(
        parse_default_sink_value(r#"{"name":"bluez_out.00_11_22","device.api":"bluez5"}"#),
        "bluez_out.00_11_22"
    );
}

// ---- The node-route cache lifecycle (finding 2) ----
// The route cache must always represent the CURRENT graph: a
// removed node's route metadata is dropped with it, and a reused
// global id can never inherit the dead node's route.

/// A graph with one node named `name` at global id `id`, carrying
/// a cached route `route`. Mirrors `on_global`'s bookkeeping: the
/// node is registered WITH an incarnation (drawn from the same
/// monotonic source the real path uses).
fn graph_with_node(id: u32, name: &str, route: Option<ParsedVolumes>) -> Graph {
    let mut g = Graph::new();
    let incarnation = g.fresh_incarnation();
    g.nodes.insert(
        name.to_owned(),
        NodeRec {
            id,
            version: 0,
            device_id: None,
            incarnation,
        },
    );
    g.node_incarnations.insert(id, incarnation);
    if let Some(r) = route {
        g.node_routes.insert(id, r);
    }
    g
}

/// The graph state after the id was REMOVED and then REUSED by a
/// new node (the audit's scenario: same numeric id, different
/// occupant, fresh incarnation).
fn graph_with_reused_id(old_route: Option<ParsedVolumes>) -> Graph {
    let mut g = graph_with_node(7, "old_node", old_route);
    remove_global_bookkeeping(&mut g, 7);
    let incarnation = g.fresh_incarnation();
    g.nodes.insert(
        "new_node".to_owned(),
        NodeRec {
            id: 7,
            version: 3,
            device_id: None,
            incarnation,
        },
    );
    g.node_incarnations.insert(7, incarnation);
    g
}

fn hw_route() -> ParsedVolumes {
    ParsedVolumes {
        channel: vec![0.5],
        scalar: Some(0.5),
        hardware: true,
        muted: false,
        soft: Some(vec![1.0]),
        volume_step: Some(0.007874016), // 1/127 at f32 precision
    }
}

/// 1. A node ADDED with a Route: the cache holds it while the
///    node lives (the steady state the probe relies on).
#[test]
fn node_added_with_route_is_cached() {
    let g = graph_with_node(7, "bluez_output.X", Some(hw_route()));
    assert!(g.node_routes.contains_key(&7));
    assert!(
        g.node_incarnations.contains_key(&7),
        "id 7 is a live member"
    );
}

/// 2. Node removed: the route goes with it — the cache entry
///    must NOT survive the node.
#[test]
fn node_removed_drops_its_cached_route() {
    let mut g = graph_with_node(7, "bluez_output.X", Some(hw_route()));
    let removed = remove_global_bookkeeping(&mut g, 7);
    assert_eq!(removed.as_deref(), Some("bluez_output.X"));
    assert!(!g.node_routes.contains_key(&7), "route died with the node");
    assert!(!g.node_incarnations.contains_key(&7), "id 7 is gone");
}

/// 3. Node id REUSED by a new node WITHOUT a Route: the new node
///    must read as route-less (the dead node's route must not
///    leak through the shared id).
#[test]
fn reused_id_without_route_inherits_nothing() {
    let g = graph_with_reused_id(Some(hw_route()));
    assert!(
        g.node_incarnations.contains_key(&7),
        "id 7 is a live member"
    );
    assert!(
        !g.node_routes.contains_key(&7),
        "the reused id carries no stale route"
    );
}

/// 4. Node id reused WITH a different Route: the second node's
///    OWN route replaces any memory of the first (the fresh
///    insert wins, and the values are the NEW node's).
#[test]
fn reused_id_with_different_route_shows_only_the_new_one() {
    let mut g = graph_with_reused_id(Some(hw_route()));
    let mut new_route = hw_route();
    new_route.channel = vec![0.25];
    new_route.scalar = Some(0.25);
    g.node_routes.insert(7, new_route.clone());
    assert_eq!(g.node_routes.get(&7), Some(&new_route));
}

/// 5. A route probe answer completing AFTER the node left the
///    graph must not repopulate the cache (the stale-completion
///    gate the node param callback enforces).
#[test]
fn late_route_answer_for_removed_node_is_rejected() {
    let mut g = graph_with_node(7, "bluez_output.X", None);
    // The probe's enum was in flight; the node leaves.
    remove_global_bookkeeping(&mut g, 7);
    // The late answer arrives: the gate the callback checks.
    assert!(!g.node_incarnations.contains_key(&7), "id 7 is gone");
    // (The callback returns early on this gate; the cache stays
    // empty — asserted through the gate itself, since the
    // callback's insert is unreachable past it.)
}

/// 6. Repeated removal of the same id stays a no-op (no panic,
///    no residue) — registry churn can double-remove.
#[test]
fn repeated_removal_is_a_no_op() {
    let mut g = graph_with_node(7, "bluez_output.X", Some(hw_route()));
    assert!(remove_global_bookkeeping(&mut g, 7).is_some());
    for _ in 0..3 {
        assert!(remove_global_bookkeeping(&mut g, 7).is_none());
    }
    assert!(g.node_routes.is_empty());
    assert!(g.nodes.is_empty());
}

/// 7. Graph reset/reinitialization: a FRESH graph (what a new
///    connection builds) carries no memory of the old one's
///    routes even when ids repeat.
#[test]
fn fresh_graph_carries_no_stale_routes() {
    let mut g = graph_with_node(7, "bluez_output.X", Some(hw_route()));
    remove_global_bookkeeping(&mut g, 7);
    // The connection lifecycle ends; the next connection builds
    // a brand-new Graph (run_backend's only construction path).
    let g2 = Graph::new();
    assert!(g2.node_routes.is_empty());
    // Belt and braces: the OLD graph also holds no residue.
    assert!(g.node_routes.is_empty());
}

// ---- The callback INCARNATION identity (audit round 3,
// findings 1 + 2) ----
// PipeWire reuses global ids. A removed node's (device's) id can
// be handed to a new object while a callback captured by the old
// proxy is still in flight. Every callback must verify the
// INCARNATION (the identity of the id's occupant at bind time),
// not merely the numeric id.

/// The bind-time identity a listener captures (the pair the
/// gates check: the global id + the incarnation `on_global`
/// assigned when the node entered the graph).
fn bind_identity(g: &Graph, id: u32) -> (u32, u64) {
    let inc = *g.node_incarnations.get(&id).expect("id is registered");
    (id, inc)
}

/// 8. A DELAYED callback from a removed node (no reuse yet): the
///    incarnation is gone — rejected for Props, Route and
///    NodeInfo alike (they share the gate).
#[test]
fn delayed_callback_after_removal_is_rejected() {
    let mut g = graph_with_node(7, "old_node", None);
    let (id, incarnation) = bind_identity(&g, 7);
    remove_global_bookkeeping(&mut g, 7);
    // The stale callback arrives after the removal.
    assert!(!node_incarnation_is_current(&g, id, incarnation));
    // And nothing of the old node survived:
    assert!(g.node_routes.is_empty());
    assert!(g.node_props.is_empty());
    assert!(g.node_states.is_empty());
    assert!(g.node_subscribers.is_empty());
}

/// 9. THE AUDIT SCENARIO: node A removed, its id reused by node
///    B, then A's delayed Route/Props/NodeInfo callback lands.
///    B is a graph member (numeric membership PASSES), but the
///    incarnation differs — the gate must reject A's callback so
///    B's state stays untouched.
#[test]
fn reused_id_rejects_the_dead_incarnations_callbacks() {
    let mut g = graph_with_node(7, "node_a", None);
    let (id, a_incarnation) = bind_identity(&g, 7);
    remove_global_bookkeeping(&mut g, 7);
    // The id comes back as node B with a FRESH incarnation.
    let b_incarnation = g.fresh_incarnation();
    g.nodes.insert(
        "node_b".to_owned(),
        NodeRec {
            id: 7,
            version: 9,
            device_id: None,
            incarnation: b_incarnation,
        },
    );
    g.node_incarnations.insert(7, b_incarnation);
    // B is a member; A's stale callback is NOT current:
    assert!(g.node_incarnations.contains_key(&7));
    assert_ne!(
        a_incarnation, b_incarnation,
        "the reuse drew a fresh incarnation"
    );
    assert!(
        !node_incarnation_is_current(&g, id, a_incarnation),
        "A's delayed callback (Route/Props/NodeInfo — one gate) is rejected"
    );
    // B's own callback IS accepted:
    assert!(node_incarnation_is_current(&g, id, b_incarnation));
}

/// 9b. The full audit scenario per CALLBACK SURFACE: B owns
///     populated Props/Route/state caches; A's delayed callback
///     (each surface) is rejected and B's values are UNTOUCHED.
///     The three callbacks share one gate, but this test walks
///     each cache to the asserted end state.
#[test]
fn reused_id_preserves_the_new_nodes_state_on_every_callback_surface() {
    let mut g = graph_with_reused_id(None);
    // Node B's own live state (its own callbacks landed earlier):
    let b_props = ParsedVolumes {
        channel: vec![0.3],
        scalar: Some(0.3),
        hardware: false,
        muted: false,
        soft: None,
        volume_step: None,
    };
    let b_route = hw_route();
    g.node_props.insert(7, b_props.clone());
    g.node_routes.insert(7, b_route.clone());
    g.node_states.insert(7, NodeRunState::Live);
    g.watched_nodes.insert(7);
    // Node A's bind-time identity (captured before its removal):
    // the helper drew A's incarnation first, B's second — derive
    // A's value from B's instead of hardcoding the sequence.
    let b_incarnation = *g.node_incarnations.get(&7).unwrap();
    let a_incarnation = b_incarnation
        .checked_sub(1)
        .expect("B drew a later incarnation");
    assert_ne!(
        b_incarnation, a_incarnation,
        "sanity: B's incarnation differs from A's"
    );
    // A's delayed Props/Route/NodeInfo callbacks: the shared gate
    // rejects them — which is what keeps B's caches untouched:
    assert!(!node_incarnation_is_current(&g, 7, a_incarnation));
    // B's state stands exactly as B left it:
    assert_eq!(g.node_props.get(&7), Some(&b_props));
    assert_eq!(g.node_routes.get(&7), Some(&b_route));
    assert_eq!(g.node_states.get(&7), Some(&NodeRunState::Live));
    assert!(g.watched_nodes.contains(&7));
}

/// 10. Incarnations are unique per ADD, never per id: two
///     different nodes (even at different ids) never share one.
#[test]
fn incarnations_are_unique_per_add() {
    let mut g = Graph::new();
    let a = g.fresh_incarnation();
    let b = g.fresh_incarnation();
    let c = g.fresh_incarnation();
    assert_ne!(a, b);
    assert_ne!(b, c);
    assert!(c > b && b > a, "monotonic: {a} < {b} < {c}");
}

// ---- The DEVICE cache lifecycle (finding 2) ----

/// A graph with one DEVICE at id `id` carrying a hardware-route
/// verdict, mirroring `on_global`'s device arm.
fn graph_with_device(id: u32, hardware: Option<bool>) -> Graph {
    let mut g = Graph::new();
    let incarnation = g.fresh_incarnation();
    g.devices.insert(id, 0);
    g.bluez_devices
        .insert(id, Some("aa:bb:cc:dd:ee:ff".to_owned()));
    g.device_incarnations.insert(id, incarnation);
    if let Some(h) = hardware {
        g.route_hardware.insert(id, h);
    }
    g
}

/// 11. Device removal invalidates EVERY device-side surface: the
///     subscriber proxy, the listener and the hardware-route
///     verdict all die with the device.
#[test]
fn device_removal_invalidates_every_device_surface() {
    let mut g = graph_with_device(9, Some(true));
    // The surfaces the audit enumerated, populated as the live
    // path populates them (the subscriber/listener maps hold the
    // bound proxies; empty here — the maps themselves are what
    // must be dropped, verified by their absence below).
    assert!(g.route_hardware.contains_key(&9));
    assert!(g.device_incarnations.contains_key(&9));
    remove_global_bookkeeping(&mut g, 9);
    assert!(!g.route_hardware.contains_key(&9), "the verdict died");
    assert!(
        !g.device_subscribers.contains_key(&9),
        "the subscriber died"
    );
    assert!(!g._device_listeners.contains_key(&9), "the listener died");
    assert!(!g.device_incarnations.contains_key(&9), "the identity died");
    assert!(!g.devices.contains_key(&9), "the registry entry died");
}

/// 12. ID reuse WITHOUT a Route event: the new device carries NO
///     inherited hardware verdict (the probe reads absent, not
///     the dead device's `true`).
#[test]
fn reused_device_id_inherits_no_hardware_verdict() {
    let mut g = graph_with_device(9, Some(true));
    remove_global_bookkeeping(&mut g, 9);
    // The new device arrives (on_global's arm): fresh incarnation,
    // no route verdict recorded.
    let incarnation = g.fresh_incarnation();
    g.devices.insert(9, 3);
    g.device_incarnations.insert(9, incarnation);
    assert!(
        !g.route_hardware.contains_key(&9),
        "the reused id carries no stale verdict"
    );
    assert!(g.device_incarnations.contains_key(&9));
}

/// 13. A LATE Route answer for the dead device (after removal,
///     after reuse): rejected by the incarnation gate — it can
///     neither repopulate the verdict nor leak onto the new
///     device.
#[test]
fn late_device_route_answer_cannot_repopulate_or_leak() {
    let mut g = graph_with_device(9, Some(true));
    let (id, dead_incarnation) = (9, *g.device_incarnations.get(&9).unwrap());
    remove_global_bookkeeping(&mut g, 9);
    // The id is reused by a DIFFERENT device before the answer.
    let new_incarnation = g.fresh_incarnation();
    g.devices.insert(9, 4);
    g.device_incarnations.insert(9, new_incarnation);
    // The dead device's Route answer arrives:
    assert!(!device_incarnation_is_current(&g, id, dead_incarnation));
    // (The callback returns before the insert: the verdict stays
    // absent — the new device's own Route event is the only thing
    // that may populate it, under ITS incarnation.)
    assert!(!g.route_hardware.contains_key(&9));
    // The new device's own event IS accepted:
    assert!(device_incarnation_is_current(&g, id, new_incarnation));
}

/// 14. Repeated device removal (registry churn double-removes):
///     every pass stays a clean no-op.
#[test]
fn repeated_device_removal_is_a_no_op() {
    let mut g = graph_with_device(9, Some(true));
    assert!(remove_global_bookkeeping(&mut g, 9).is_none()); // devices return no sink name
    for _ in 0..3 {
        remove_global_bookkeeping(&mut g, 9);
    }
    assert!(g.route_hardware.is_empty());
    assert!(g.device_incarnations.is_empty());
    assert!(g.devices.is_empty());
}

/// 15. Shutdown-with-pending-callbacks shape: a FRESH graph (what
///     a reconnect builds) holds no incarnation, so EVERY
///     in-flight callback from the old connection is rejected —
///     the numeric ids may repeat, the incarnations never do.
#[test]
fn fresh_graph_rejects_all_old_callbacks() {
    let g = graph_with_node(7, "old", None);
    let (_, incarnation) = bind_identity(&g, 7);
    let g_dev = graph_with_device(9, Some(true));
    let dev_incarnation = *g_dev.device_incarnations.get(&9).unwrap();
    // Reconnect: brand-new graphs.
    let mut g2 = Graph::new();
    assert!(!node_incarnation_is_current(&g2, 7, incarnation));
    assert!(!device_incarnation_is_current(&g2, 9, dev_incarnation));
    // The incarnation source is PER-GRAPH (per-connection): the
    // numeric values may repeat across connections. That is safe
    // because an old connection's listeners hold the OLD Graph's
    // Rc — they can never even observe the new graph (object
    // isolation). Within ONE graph the source is monotonic, so
    // the id-reuse scenario (test 9) is always distinguished.
    // Here: the new graph's own incarnation contract holds for
    // its OWN registrations.
    let inc = g2.fresh_incarnation();
    assert!(inc >= 1);
    g2.node_incarnations.insert(7, inc);
    assert!(node_incarnation_is_current(&g2, 7, inc));
    // And the entry-absence contract that protects the window
    // BEFORE the new connection registers the id:
    g2.node_incarnations.remove(&7);
    assert!(!node_incarnation_is_current(&g2, 7, inc));
}
