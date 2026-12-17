// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device restart, deferred-transition, start/stop and side-status handling.

use super::*;

impl Device {
    /// `Restart`: the sink's own stop → acknowledged-start sequence,
    /// Idempotent while a transition is in flight.
    pub fn restart(self: &Arc<Self>) -> RestartResult {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.sides.is_empty() {
            return RestartResult::None;
        }
        match inner.state {
            AudioState::Streaming => {
                if !inner.deferred.is_empty() {
                    return RestartResult::Already;
                }
            }
            AudioState::Stopped => {
                if !inner.deferred.is_empty() {
                    return RestartResult::Already;
                }
                drop(inner);
                self.stream_start_impl();
                return RestartResult::Accepted;
            }
            AudioState::Uninitialized | AudioState::StartStreaming => {
                return RestartResult::Already;
            }
        }
        // Stop every side; OnRestart restarts them all once stopped.
        // The write results dispatch into on_side_stop_write after the
        // Lock drops (the same synchronous completion as
        // Stream_stop_impl — without it the restart never left the
        // Stopping half).
        let mut completions: Vec<(String, bool)> = Vec::new();
        self.set_state(&mut inner, AudioState::StartStreaming);
        for e in &mut inner.sides {
            let ok = issue_stop(e);
            e.pending = Some(Pending::StopForRestart);
            completions.push((e.path.clone(), ok));
        }
        drop(inner);
        self.notify_changed();
        for (path, ok) in completions {
            self.on_side_stop_write(&path, ok);
        }
        RestartResult::Accepted
    }

    /// Process one deferred state change (`ProcessDeferred`; the C++
    /// Pops exactly one per call).
    pub(super) fn process_deferred(self: &Arc<Self>) {
        let next = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.deferred.is_empty() {
                None
            } else {
                Some(inner.deferred.remove(0))
            }
        };
        match next {
            Some(Deferred::Start) => self.stream_start(),
            Some(Deferred::Stop) => self.stream_stop(),
            None => {}
        }
    }

    /// `Start`: all sides acknowledged the start — re-initialize the
    /// Encoders and the sequence counter, enter STREAMING, bump the
    /// Generation, publish, run one deferred change.
    pub(super) fn start(self: &Arc<Self>) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // R7: the stream-ready verification before any Start is
            // issued. The mandatory transport requirements per side
            // (props read, PSM known, CoC connected, writable); a
            // missing MANDATORY requirement refuses the Start — an
            // optional optimization (PHY/interval) never does.
            for e in &mut inner.sides {
                let props = e.transport.props();
                // props_read: the setup read the 17-byte blob (a
                // side cannot be in Stopped/Streaming without it).
                // psm: a side past Init has its PSM (setup read it).
                let state = e.transport.state();
                let props_read = props.version != 0 || props.capabilities != 0;
                let psm_known = state != crate::side::SideState::Init;
                // R12: the CoC transport facts as ONE atomic snapshot
                // (connect state, negotiated MTU, and the generation
                // of the exact socket instance those facts describe —
                // the generation travels WITH the facts so a socket
                // replacement can never interleave between two reads;
                // a separate "current generation" method would either
                // be tautologically equal to the facts' generation or
                // race a reconnect between the two reads). The
                // snapshot's generation is compared against the
                // side's VERIFIED record — the transport's own
                // counter domain, never the device's stream-session
                // generation (the cross-domain comparison locked the
                // very first Start out forever: session 0 vs socket
                // 1). The sentinels (0 / u64::MAX = no verified
                // generation) skip the comparison: a fresh side or a
                // freshly-reconnected transport cannot be locked out
                // by a record that names no socket at all — the R7
                // checks alone decide, and the record heals from the
                // passing snapshot.
                let coc = e
                    .transport
                    .coc_facts(crate::audio::AudioPacket::FRAME_BYTES);
                let verified = e.verified_socket_generation;
                let generation_is_verified = verified != 0 && verified != u64::MAX && coc.is_some();
                let verdict = crate::side::StreamReadiness::check_coc(
                    props_read,
                    psm_known.then_some(1),
                    state != crate::side::SideState::Init,
                    e.transport.poll_writable(),
                    coc,
                    if generation_is_verified {
                        verified
                    } else {
                        // Match any generation: the comparison is
                        // skipped (sentinel passed below matches
                        // every facts generation through the same
                        // code path — see check_coc's guard).
                        f_any_generation(&coc)
                    },
                );
                if !verdict.ready {
                    tracing::warn!(
                        "start refused: stream not ready — {} (R7/R12 mandatory gate)",
                        verdict.missing
                    );
                    return;
                }
                // The gate passed: heal the verified record from the
                // passing snapshot (a no-op unless the record was a
                // sentinel or the socket changed since the last
                // Start).
                if let Some(f) = coc {
                    e.verified_socket_generation = f.generation;
                }
            }
            inner.encoder_left = Encoder::new(EncoderRate::RATE_64000);
            inner.encoder_right = Encoder::new(EncoderRate::RATE_64000);
            inner.audio_seq = 0;
            // R13 — the render-delay hold: armed HERE, the point the
            // Start sequence is complete (every side answered
            // STATUS_OK). `auto` uses the MAXIMUM render delay the
            // sides reported in ReadOnlyProperties (bytes 11-12) —
            // both aids are past their pipelines' fill time when the
            // window elapses, and the two channels open at the same
            // sample. The hold only ever DELAYS the first packet
            // (send_audio re-checks the deadline per call); a Stop
            // clears it.
            inner.audio_hold_until = render_delay_hold_window(&inner);
            self.set_state(&mut inner, AudioState::Streaming);
            inner.stream_generation += 1;
            // The phone's post-Start volume write (the btsnoop
            // Evidence): Android's ACP-Start carries a constant byte
            // (0xc0) and the REAL volume goes to the Volume
            // Characteristic right after the Start ack. Without this
            // The aid settles at the Start byte's volume on every
            // (re)start — the "keeps applying the older volume"
            // Report. Re-asserting the TRACKED volume here keeps every
            // (re)start at the CURRENT value.
            let (vl, vr) = inner.volumes();
            for e in &mut inner.sides {
                e.transport.set_stream_volume(side_volume(e, vl, vr));
            }
        }
        // The readiness point: a new stream session is complete.
        self.notify_changed();
        self.process_deferred();
    }

    /// `Stop`: all sides stopped.
    pub(super) fn stop(self: &Arc<Self>) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.set_state(&mut inner, AudioState::Stopped);
            // R13: a stop ends any pending render-delay hold — the
            // next Start re-arms its own window.
            inner.audio_hold_until = None;
        }
        self.notify_changed();
        self.process_deferred();
    }

    // ------------------------------------------------------------------
    // Asynchronous completions (the OnDone callbacks)
    // ------------------------------------------------------------------

    /// An AudioStatus notification arrived for a pending Start
    /// (`OnStatusNotify` → `m_next_status_fn` → `OnStarted` /
    /// `StartCallback`).
    pub fn on_side_start_status(self: &Arc<Self>, path: &str, ok: bool) {
        self.on_side_start_status_at(path, ok, u64::MAX);
    }

    /// [`Device::on_side_start_status`] for a status that arrived at ACP
    /// Command epoch `arrival` ([`acp_epoch`] sampled by the
    /// Notification thread on arrival). A status older than the side's
    /// Outstanding Start answered an earlier command and is ignored.
    pub fn on_side_start_status_at(self: &Arc<Self>, path: &str, ok: bool, arrival: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = inner.sides.iter().position(|e| e.path == path) else {
            return; // stale callback: the side is gone
        };
        if inner.sides[idx].pending != Some(Pending::Start) {
            return; // no start outstanding for this side
        }
        if arrival < inner.sides[idx].start_epoch {
            tracing::debug!(
                "asha-sink: side {path}: AudioStatus (ok={ok}) predates the outstanding \
                 Start (arrival epoch {arrival} < {}); it answered the preceding Stop",
                inner.sides[idx].start_epoch
            );
            return;
        }
        // The side's own state transition (the C++ lambda):
        // STATUS_OK -> STREAMING, anything else -> STOPPED.
        inner.sides[idx].transport.set_state(if ok {
            SideState::Streaming
        } else {
            SideState::Stopped
        });

        if ok {
            // An accepted Start ends any reject sequence.
            inner.sides[idx].rejected_starts = 0;
            if sides_are_all(&inner, SideState::Streaming) {
                drop(inner);
                self.start();
            }
        } else {
            // The aid rejected the Start (AudioStatus -1 / -2 / -128,
            // Typically alongside an ATT application error on the
            // Write itself). The original's failure path re-issued the
            // Start immediately and unconditionally ("keep trying
            // Until bluez invalidates the device") — but a live GATT
            // Link is never invalidated, and the field run
            // Showed the result: a wedged aid (its session never saw
            // A Stop after the no-credit local re-sync) answered
            // Every Start with ILLEGAL_PARAMETER at ~26/s until the
            // User intervened. Recovery now clears the aid's session
            // FIRST: one ACP Stop — the aid's GATT is alive, it
            // Answered every rejected write — then one fresh Start
            // When the stop write completes. A second reject means
            // The aid needs a reconnect, not more writes: the side
            // Stays Stopped, the escalation is logged once, and a
            // Later start wave (streaming transition) resets the
            // Counter and tries again.
            inner.sides[idx].rejected_starts += 1;
            if inner.sides[idx].rejected_starts == 1 {
                let stop_ok = issue_stop(&mut inner.sides[idx]);
                inner.sides[idx].pending = Some(Pending::StopForRejectRecovery);
                // The clearing Stop write has already completed
                // (synchronous transport): deliver its completion now,
                // Outside the lock — it issues the one fresh Start.
                // Without this the side stayed parked in
                // StopForRejectRecovery forever (field log:
                // ILLEGAL_PARAMETER, Stop OK, then no Start and silence
                // Until restart).
                drop(inner);
                self.on_side_stop_write(path, stop_ok);
            } else {
                inner.sides[idx].pending = None;
                tracing::warn!(
                    "asha-sink: device {}: side {} rejected the Start twice \
                     (the clearing Stop did not help); giving up this side — \
                     reconnect the aid (toggle BT or power-cycle) to recover",
                    self.name(),
                    path
                );
            }
        }
    }

    /// An ACP Stop write completed for a pending Stop (`OnRestart` /
    /// `OnStop`). The write result no longer changes the outcome: a
    /// Failed write still completes the side (the aid's state is
    /// Unknown; a completed stop + fresh Start recovers either way),
    /// So the parameter is accepted for signature clarity only.
    pub fn on_side_stop_write(self: &Arc<Self>, path: &str, _write_ok: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = inner.sides.iter().position(|e| e.path == path) else {
            return;
        };
        let pending = inner.sides[idx].pending;
        // A stale or duplicate stop completion (no stop outstanding,
        // Or a fresh Start already re-armed) must be ignored — the
        // Unconditional version clobbered the side state and cleared
        // The Start pending, so the aid's next start ack was
        // Swallowed and the stream never came back (the
        // Control-test hang). The same guard shape as
        // On_side_start_status.
        if !matches!(
            pending,
            Some(Pending::StopForStop)
                | Some(Pending::StopForRestart)
                | Some(Pending::StopForRejectRecovery)
        ) {
            return;
        }
        // A side is STOPPED after the write lands regardless of its
        // Status (the C++ mock sets STOPPED for both; the real side's
        // Stop callback is the write completion). A FAILED write also
        // Completes the side and still feeds the all-stopped check
        // Below: the old early return stranded the device in
        // UNINITIALIZED (a later resume would defer forever). The
        // Aid's actual state is unknown after a failed write — a
        // Completed stop followed by a fresh Start recovers either
        // Way.
        inner.sides[idx].pending = None;
        inner.sides[idx].transport.set_state(SideState::Stopped);

        match pending {
            Some(Pending::StopForRejectRecovery) => {
                // The clearing Stop landed (or its write failed —
                // Either way the attempt was made; the aid's session
                // Got the Stop if it was receivable). One fresh Start
                // For THIS side only, mirroring the original failure
                // Path's per-side retry. If the aid rejects this one
                // Too, on_side_start_status's counter gives up.
                let otherstate = inner.sides.len() > 1;
                let (vl, vr) = inner.volumes();
                let volume = side_volume(&inner.sides[idx], vl, vr);
                issue_start(&mut inner.sides[idx], otherstate, volume);
            }
            Some(Pending::StopForRestart) => {
                if sides_are_all(&inner, SideState::Stopped) {
                    self.set_state(&mut inner, AudioState::StartStreaming);
                    let otherstate = inner.sides.len() > 1;
                    let (vl, vr) = inner.volumes();
                    for e in &mut inner.sides {
                        let v = side_volume(e, vl, vr);
                        issue_start(e, otherstate, v);
                        e.rejected_starts = 0;
                    }
                    drop(inner);
                    self.notify_changed();
                }
            }
            Some(Pending::StopForStop) if sides_are_all(&inner, SideState::Stopped) => {
                drop(inner);
                self.stop();
            }
            _ => {}
        }
    }
}
