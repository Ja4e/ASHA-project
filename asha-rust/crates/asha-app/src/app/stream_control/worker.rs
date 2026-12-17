// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stream-control worker jobs: stop/start dispatch and coordinated recovery.

use super::*;

impl StreamControlEngine {
    // -- worker --------------------------------------------------------

    pub(super) fn run_job(&self, job: Job) {
        match job {
            Job::Recovery { generation, source } => self.run_recovery(generation, &source),
            Job::StopAll { generation } => self.run_stop_all(generation, false),
            Job::DeferredStop { generation } => {
                // The deferred stop fires only if it is still armed for
                // THIS generation (a short pause dropped it).
                let fire = {
                    let st = self.state.lock_recover();
                    st.deferred_stop == Some(generation)
                };
                if fire {
                    self.run_stop_all(generation, true);
                }
            }
            Job::StartAll { generation } => self.run_start_all(generation),
            Job::AutoRecover {
                generation,
                attempt,
            } => {
                let go = {
                    let st = self.state.lock_recover();
                    !st.shutdown
                        && st.generation == generation
                        && st.observed == Some("STREAMING")
                        && st.desired == Some("start")
                        && attempt <= self.settings.auto_recover_max_attempts
                };
                if go {
                    self.logger.warn(&format!(
                        "[ASHA-CONTROL] auto-recovery attempt {attempt} after an unconfirmed start"
                    ));
                    self.run_recovery(generation, "auto-recover");
                }
            }
        }
    }

    fn stale(&self, generation: u64) -> bool {
        let st = self.state.lock_recover();
        st.shutdown || st.generation != generation
    }

    fn run_stop_all(&self, generation: u64, deferred: bool) {
        if deferred {
            let st = self.state.lock_recover();
            if let Some(started) = st.pause_started_at {
                let held = started.elapsed().as_secs_f64();
                if held < self.settings.effective_stop_min_pause_seconds {
                    let wait = self.settings.effective_stop_min_pause_seconds - held;
                    drop(st);
                    // Interruptible minimum-pause hold. The pause may
                    // END while we hold — the resume arrives on the
                    // Reader's thread and clears both the deferred
                    // Marker and pause_started_at; a stop for a
                    // Resumed stream must never fire (the
                    // 23:04:04 stop: this worker entered the hold
                    // Before the reader processed the resume, and the
                    // Old loop never looked).
                    let deadline = Instant::now() + Duration::from_secs_f64(wait);
                    // Event-driven hold (Task 7): wait on the
                    // hold condvar until the remaining deadline —
                    // every early-exit condition (resume clears
                    // deferred_stop/pause_started_at, a newer
                    // generation, shutdown) both mutates the state
                    // under the same lock and notifies, so the loop
                    // body needs no poll interval at all. The 20 ms
                    // poll (≈1500 wakeups over the default 30 s
                    // window) is gone: 1 wait + 1 notify.
                    let mut st = self.state.lock_recover();
                    while Instant::now() < deadline {
                        if st.shutdown
                            || st.generation != generation
                            || st.deferred_stop != Some(generation)
                            || st.pause_started_at.is_none()
                        {
                            return;
                        }
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        // Poison recovery (Task 2 policy): take the
                        // guard back, re-check the conditions at the
                        // loop top (a poisoned state still answers the
                        // early-exit checks); the WaitTimeoutResult is
                        // irrelevant (the loop re-derives it).
                        let guard = match self.hold_cv.wait_timeout(st, remaining) {
                            Ok((guard, _)) => guard,
                            Err(poisoned) => poisoned.into_inner().0,
                        };
                        st = guard;
                    }
                    drop(st);
                    // The stop flag flips outside the state lock;
                    // check it after the wait returns (the notified
                    // wakeups cover the lock-internal conditions, the
                    // stop flag needs this one explicit look — still
                    // zero polling, it runs once per wakeup).
                    if self.stop_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    if self.stale(generation) {
                        return;
                    }
                }
            }
            // Post-hold re-verify: the pause must still be ongoing
            // (the same race, one hold later).
            let st = self.state.lock_recover();
            if st.deferred_stop != Some(generation) || st.pause_started_at.is_none() {
                return;
            }
        }
        if !self.settings.stop_dispatch_enabled || self.stale(generation) {
            return;
        }
        //: the no-stream invariant. A Stop only ever answers
        // A PAUSED report that is still in force — if the sink's last
        // Observed state is not PAUSED (the stream already came down,
        // Or never came up), NO stop is written to any device.
        {
            let st = self.state.lock_recover();
            let observed = st.observed;
            if observed != Some("PAUSED") {
                drop(st);
                self.logger.info(&format!(
                    "[ASHA-CONTROL] stop not dispatched: the sink reports no paused stream \
                     (last observed {observed:?}) — a stop without a stream is never written"
                ));
                return;
            }
        }
        let devices = self.devices.list_connected();
        for (mac, name) in devices {
            if self.stale(generation) {
                return;
            }
            if !self.devices.is_connected(&mac) {
                self.logger.warn(&format!(
                    "[ASHA-CONTROL] stop skipped for {name}: device no longer connected"
                ));
                continue;
            }
            let payload = self.settings.stop_payload();
            let stop_flag = Arc::clone(&self.stop_flag);
            let (outcome, attempts) = run_with_retry(
                &self.stop_policy,
                &stop_flag,
                |_| {
                    self.writer
                        .write_asha(&mac, &payload, self.settings.write_timeout)
                },
                || !self.stale(generation) && self.devices.is_connected(&mac),
            );
            self.logger.info(&format!(
                "[ASHA-CONTROL] stop to {name}: {outcome:?} after {attempts} attempt(s)"
            ));
            if outcome == FinalOutcome::Confirmed && self.settings.restart_after_stop {
                // The acknowledged-STOP trigger (independent of the
                // STREAMING -> PAUSED trigger).
                self.logger
                    .info("[ASHA-CONTROL] acknowledged ASHA STOP; stream recovery");
                self.request_stream_recovery("after-stop");
            }
        }
        {
            let mut st = self.state.lock_recover();
            if st.generation == generation {
                st.deferred_stop = None;
                st.desired = None;
            }
        }
    }

    fn run_start_all(&self, generation: u64) {
        if !self.settings.start_dispatch_enabled || self.stale(generation) {
            return;
        }
        //: the no-stream invariant, start side. StartAll is
        // Dispatched by a sink STREAMING report (the resume); at
        // Execution the sink must still report STREAMING — a start
        // Outside a live stream session is never written. (The
        // Recovery paths deliberately bypass this: their whole
        // Purpose is to bring a dead stream back with a fresh Start.)
        {
            let st = self.state.lock_recover();
            let observed = st.observed;
            if observed != Some("STREAMING") {
                drop(st);
                self.logger.info(&format!(
                    "[ASHA-CONTROL] start not dispatched: the sink reports no streaming \
                     session (last observed {observed:?}) — a start outside a stream is \
                     never written"
                ));
                return;
            }
        }
        let devices = self.devices.list_connected();
        let mut all_confirmed = true;
        for (mac, name) in devices {
            if self.stale(generation) {
                return;
            }
            if !self.devices.is_connected(&mac) {
                all_confirmed = false;
                continue;
            }
            let other = self.writer.other_state_for(&mac);
            let payload = self.settings.start_payload(other);
            let stop_flag = Arc::clone(&self.stop_flag);
            let (outcome, attempts) = run_with_retry(
                &self.start_policy,
                &stop_flag,
                |_| {
                    self.writer
                        .write_asha(&mac, &payload, self.settings.write_timeout)
                },
                || !self.stale(generation) && self.devices.is_connected(&mac),
            );
            self.logger.info(&format!(
                "[ASHA-CONTROL] start to {name}: {outcome:?} after {attempts} attempt(s)"
            ));
            if outcome != FinalOutcome::Confirmed {
                all_confirmed = false;
            }
        }
        if !all_confirmed && self.settings.auto_recover && !self.stale(generation) {
            let attempt = self.state.lock_recover().auto_attempts + 1;
            self.state.lock_recover().auto_attempts = attempt;
            self.queue.lock_recover().push(Job::AutoRecover {
                generation,
                attempt,
            });
            self.cv.notify_all();
        }
    }

    /// The coordinated recovery (.3): hold -> stop -> start ->
    /// Readiness -> release-if-current.
    fn run_recovery(&self, generation: u64, source: &str) {
        let devices = self.devices.list_connected();
        if devices.is_empty() {
            self.logger.warn(&format!(
                "[ASHA-CONTROL] recovery (generation {generation}): no connected device to recover"
            ));
            self.finish_recovery(generation);
            return;
        }
        self.logger.info(&format!(
            "[ASHA-CONTROL] stream recovery (generation {generation}, {source}) -> {} device(s)",
            devices.len()
        ));

        // ---- Phase H: acknowledged forwarding hold --------------------
        // The routing-side branch gates close FIRST — the strict
        // barrier's global close, before any per-device messaging. On
        // the legacy backend this logs the refusal once and degrades
        // to the sink-side gate alone (never a silent no-op).
        {
            let barrier = self.routing_barrier.lock_recover().clone();
            combined_output::engine_hold(&barrier, "recovery-stop");
        }
        let mut gate = self.gate.clone();
        let mut mode = RestartMode::Gatt;
        if let Some(g) = gate.as_ref() {
            if !g.settings.enabled {
                self.logger.info(
                    "[FORWARDING-HOLD] recovery proceeds without the gate (FORWARDING_HOLD.ENABLED is false)",
                );
                gate = None;
            } else {
                let proceed = g.settings.on_hold_failure == "proceed";
                match g.resolve_restart_mode() {
                    Some(resolved) => {
                        let held_ok = if g.held_by_us() == Some(true) {
                            if resolved == RestartMode::Native {
                                g.mark_stream_baseline();
                            }
                            true
                        } else {
                            g.hold("recovery-stop")
                        };
                        if !held_ok {
                            self.logger.warn(&format!(
                                "[FORWARDING-HOLD] recovery hold NOT acknowledged ({} policy)",
                                if proceed { "proceed" } else { "abort" }
                            ));
                            if !proceed {
                                // The gate is NOT released and the
                                // Failure is reported: never silently
                                // Held, never silently abandoned.
                                self.logger.error(&format!(
                                    "[ASHA-CONTROL] recovery aborted (generation {generation}): forwarding hold not acknowledged"
                                ));
                                self.finish_recovery(generation);
                                return;
                            }
                            gate = None;
                        } else {
                            mode = resolved;
                        }
                    }
                    None => {
                        self.logger.warn(&format!(
                            "[FORWARDING-HOLD] recovery hold NOT acknowledged: RESTART_VIA cannot be honoured by this sink ({} policy)",
                            if proceed { "proceed" } else { "abort" }
                        ));
                        if !proceed {
                            self.logger.error(&format!(
                                "[ASHA-CONTROL] recovery aborted (generation {generation}): forwarding hold not acknowledged"
                            ));
                            self.finish_recovery(generation);
                            return;
                        }
                        gate = None;
                    }
                }
            }
        } else {
            self.logger
                .info("[FORWARDING-HOLD] recovery proceeds without a gate (no coordinator wired)");
        }

        // ---- Phase S: the existing Stop path per device ----------------
        for (mac, name) in &devices {
            if self.stale(generation) {
                self.logger.info(&format!(
                    "[ASHA-CONTROL] recovery generation {generation} superseded before stop ({name}); the gate decision belongs to the newer operation now"
                ));
                return; // the gate stays held: the newer operation owns it
            }
            if !self.devices.is_connected(mac) {
                self.logger.warn(&format!(
                    "[ASHA-CONTROL] recovery stop skipped for {name}: device no longer connected"
                ));
                continue;
            }
            let payload = self.settings.stop_payload();
            let stop_flag = Arc::clone(&self.stop_flag);
            let (_, attempts) = run_with_retry(
                &self.stop_policy,
                &stop_flag,
                |_| {
                    self.writer
                        .write_asha(mac, &payload, self.settings.write_timeout)
                },
                || !self.stale(generation) && self.devices.is_connected(mac),
            );
            self.logger.info(&format!(
                "[ASHA-CONTROL] recovery stop to {name} after {attempts} attempt(s)"
            ));
        }

        // ---- Phase R: restart + readiness, then the guarded release ---
        let token = gate.as_ref().and_then(|g| g.hold_token());
        let baseline = gate.as_ref().and_then(|g| g.stream_baseline());
        if let Some(g) = gate.as_ref() {
            if mode == RestartMode::Native {
                if self.stale(generation) {
                    return;
                }
                let restart = g.restart_stream();
                self.logger.info(&format!(
                    "[ASHA-CONTROL] native stream restart: {restart:?}"
                ));
                let stop_flag = Arc::clone(&self.stop_flag);
                let cancelled = move || stop_flag.load(Ordering::SeqCst);
                let ready = g.wait_stream_ready(baseline, Some(&cancelled), None);
                match ready {
                    ReadyOutcome::Ready => {
                        let stale_now = self.stale(generation);
                        self.release_if_current(
                            g,
                            token,
                            generation,
                            "recovery-complete",
                            stale_now,
                        );
                    }
                    verdict => {
                        // The gate stays held through any other
                        // Outcome; the failure is reported.
                        self.logger.error(&format!(
                            "[ASHA-CONTROL] recovery readiness verdict {verdict:?} (generation {generation}); forwarding stays held"
                        ));
                    }
                }
                self.finish_recovery(generation);
                return;
            }
        }
        // GATT mode: start per device, wait for every response, then
        // Release only if all confirmed AND the generation is current.
        let mut all_confirmed = true;
        for (mac, name) in &devices {
            if self.stale(generation) {
                self.logger.info(&format!(
                    "[ASHA-CONTROL] recovery generation {generation} superseded before start ({name}); the gate decision belongs to the newer operation now"
                ));
                return;
            }
            if !self.devices.is_connected(mac) {
                all_confirmed = false;
                continue;
            }
            let other = self.writer.other_state_for(mac);
            let payload = self.settings.start_payload(other);
            let stop_flag = Arc::clone(&self.stop_flag);
            let (outcome, attempts) = run_with_retry(
                &self.start_policy,
                &stop_flag,
                |_| {
                    self.writer
                        .write_asha(mac, &payload, self.settings.write_timeout)
                },
                || !self.stale(generation) && self.devices.is_connected(mac),
            );
            self.logger.info(&format!(
                "[ASHA-CONTROL] recovery start to {name}: {outcome:?} after {attempts} attempt(s)"
            ));
            if outcome != FinalOutcome::Confirmed {
                all_confirmed = false;
            }
        }
        if self.stale(generation) {
            return;
        }
        {
            let mut st = self.state.lock_recover();
            if st.generation == generation {
                st.desired = Some("start");
            }
        }
        if let Some(g) = gate.as_ref() {
            if !all_confirmed {
                // A failed Start never releases the gate.
                self.logger.error(&format!(
                    "[ASHA-CONTROL] recovery (generation {generation}) start not confirmed on every device; forwarding stays held"
                ));
            } else {
                let stale_now = self.stale(generation);
                self.release_if_current(g, token, generation, "recovery-complete", stale_now);
            }
        }
        self.finish_recovery(generation);
    }

    fn release_if_current(
        &self,
        gate: &ForwardingGate,
        token: Option<u64>,
        generation: u64,
        reason: &str,
        stale_now: bool,
    ) {
        if stale_now {
            self.logger.info(&format!(
                "[ASHA-CONTROL] recovery generation {generation} superseded; the release is refused and the gate stays with the newer operation"
            ));
            return;
        }
        // The strict dual-output barrier: the ROUTING gates verify and
        // open FIRST — a refused verification keeps BOTH the routing
        // gates and the sink-side gate closed (the barrier is the
        // enforcement point; the sink gate never opens into a closed
        // routing barrier).
        {
            let barrier = self.routing_barrier.lock_recover().clone();
            if !combined_output::engine_release(&barrier, reason) {
                self.logger.warn(&format!(
                    "[ASHA-CONTROL] recovery generation {generation}: the combined-output barrier refused the release ({reason}); forwarding stays held"
                ));
                return;
            }
        }
        let verdict = gate.release_if_current(token, Some(&|| !self.stale(generation)), reason);
        self.logger.info(&format!(
            "[FORWARDING-HOLD] recovery release ({reason}): {verdict:?}"
        ));
    }

    fn finish_recovery(&self, generation: u64) {
        let mut st = self.state.lock_recover();
        if st.recovery_inflight == Some(generation) {
            st.recovery_inflight = None;
        }
    }
}
