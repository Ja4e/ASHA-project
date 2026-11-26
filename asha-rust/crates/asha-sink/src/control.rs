// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Control-server wiring: connects the aggregator + gate to
//! `asha-protocol`'s [`ControlServer`] — the single protocol
//! implementation (no second one lives in this crate). The publication
//! pattern matches the C++ `ControlServer::SchedulePublish`: the
//! aggregated view is snapshotted at the transition point and queued,
//! never re-inspected later.
//!
//! `ControlServer::start` drives a tokio task: call it within a tokio
//! runtime (the sink main() provides one, exactly like the glib main
//! loop carried the C++ server's idle sources).

use std::sync::Arc;

use asha_protocol::server::ControlServer;

use crate::aggregator::Aggregator;
use crate::gate::ForwardingGate;

/// Start the control interface over the aggregator and gate.
///
/// `path` semantics are the protocol's: `""`/`"none"` disable the
/// interface; a live socket owned by another sink disables this
/// instance's interface with a warning while the sink keeps running
/// (check [`ControlServer::bound`]).
pub fn start_control(
    path: &str,
    aggregator: Arc<Aggregator>,
    gate: Arc<ForwardingGate>,
) -> std::io::Result<ControlServer> {
    let server = ControlServer::start(
        path,
        gate as Arc<dyn asha_protocol::gate::Gate>,
        Some(Arc::clone(&aggregator) as Arc<dyn asha_protocol::gate::StreamControl>),
    )?;
    // Device transitions and device-set changes funnel into the
    // aggregator's stream-changed slot; snapshot the view here (the
    // authoritative point) and queue it on the publisher.
    let publisher = server.publisher();
    aggregator.set_stream_changed({
        let aggregator = Arc::clone(&aggregator);
        move || publisher.publish(aggregator.view_stream())
    });
    Ok(server)
}
