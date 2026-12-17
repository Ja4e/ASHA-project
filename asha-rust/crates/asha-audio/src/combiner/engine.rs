// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The combiner state machine: start/stop, monitor decisions and latency application.

use super::*;

impl Combiner {
    /// `(lat1, lat2)` are the validated initial latencies
    /// (AUDIO.LAT1 / AUDIO.LAT2; the Python validates range and
    /// Non-negative before here).
    pub fn new(topology: Topology, protocol: PactlProtocol, lat1: i64, lat2: i64) -> Self {
        // sharing_count defaults to the dual topology: every existing
        // caller keeps byte-identical behavior until the application
        // explicitly arms a single-output topology.
        let sharing_count = 2;
        let sink1 = Sink::new(
            &topology.sink1,
            &topology.target1,
            &topology.desc1,
            &topology.chan1,
            lat1,
        );
        let sink2 = Sink::new(
            &topology.sink2,
            &topology.target2,
            &topology.desc2,
            &topology.chan2,
            lat2,
        );
        let comb = CombinedSink::new(
            &topology.comb,
            vec![sink1.name.clone(), sink2.name.clone()],
            &topology.desc3,
        );
        Combiner {
            sharing_count,
            sink1,
            sink2,
            comb,
            protocol,
            topology,
            bookkeeping: ModuleBookkeeping::default(),
            running: false,
            starting: false,
            stopping: false,
            lat1,
            lat2,
            latency_reconcile_pending: Default::default(),
            shutdown_pending: AtomicBool::new(false),
            start_abort: AtomicBool::new(false),
            prior_default: None,
        }
    }

    pub fn latencies(&self) -> (i64, i64) {
        (self.lat1, self.lat2)
    }

    pub fn is_running(&self) -> bool {
        self.running || self.starting
    }

    pub fn health(&self) -> CombinerHealth {
        CombinerHealth {
            running: self.running,
            starting: self.starting,
            stopping: self.stopping,
            combined_sink_loaded: self.comb.module_id.is_some(),
        }
    }

    /// The process-terminal shutdown signal (idempotent, never
    /// Cleared): any queued or in-flight start refuses to run.
    pub fn begin_shutdown(&self) {
        self.shutdown_pending.store(true, Ordering::SeqCst);
        self.start_abort.store(true, Ordering::SeqCst);
    }

    /// The wait-for-target poll (bounded; aborts on stop/shutdown).
    pub fn wait_target(
        &self,
        backend: &mut dyn RoutingBackend,
        target: &str,
        timeout: f64,
        poll_interval: f64,
        sleep: impl Fn(f64),
    ) -> bool {
        wait_target_poll(
            backend,
            target,
            timeout,
            poll_interval,
            &self.start_abort,
            &sleep,
        )
    }

    ///: the event-driven target wait. The subscription is
    /// Live BEFORE this runs (the caller started it), so the ordering
    /// Is subscribe -> snapshot -> wait: conditions already satisfied
    /// Are caught by the snapshot; later ones arrive as events and
    /// Each relevant event triggers an authoritative re-read (a
    /// Queued burst is coalesced into ONE re-read). The abort slice
    /// Keeps the legacy `poll_interval` cancellation latency (a
    /// Futex-grade wait, not a CPU spin) while the pactl
    /// Spawn-per-tick is gone: a spawn happens on the snapshot, on
    /// Relevant events and on the 2 s missed-event re-verify.
    pub fn wait_target_with_events(
        &self,
        backend: &mut dyn RoutingBackend,
        target: &str,
        timeout: f64,
        poll_interval: f64,
        events: &dyn crate::pulse_subscribe::PulseEventSource,
    ) -> bool {
        wait_target_events(
            backend,
            target,
            timeout,
            poll_interval,
            events,
            &self.start_abort,
        )
    }

    /// Zombie reconciliation: unload topology modules left
    /// Behind by a dead manager — foreign module-loopback /
    /// Module-combine-sink / module-null-sink entries whose arguments
    /// Reference OUR sink names but whose index is not in our
    /// Bookkeeping (the Python scanner's grep semantics). Returns the
    /// Number of zombies reaped.
    pub fn reconcile_foreign_modules(&mut self, backend: &mut dyn RoutingBackend) -> usize {
        let modules = match backend.list_modules() {
            Ok(modules) => modules,
            Err(_) => return 0,
        };
        let mut owned = std::collections::BTreeSet::new();
        for id in self
            .bookkeeping
            .module_ids
            .iter()
            .chain(self.bookkeeping.loopback_ids.iter())
            .chain(self.sink1.module_id.iter())
            .chain(self.sink1.loopback_id.iter())
            .chain(self.sink2.module_id.iter())
            .chain(self.sink2.loopback_id.iter())
            .chain(self.comb.module_id.iter())
        {
            owned.insert(id.clone());
        }
        // The topology's own names: the null sinks, the combined sink
        // And the targets the loopbacks point at.
        let markers = [
            self.topology.sink1.clone(),
            self.topology.sink2.clone(),
            self.topology.comb.clone(),
            self.topology.target1.clone(),
            self.topology.target2.clone(),
        ];
        // The module names are the PROTOCOL's (registered spellings),
        // So a customized MODULE_LOOPBACK is still recognized.
        let topology_modules = [
            self.protocol.module_loopback.as_str(),
            self.protocol.module_combine_sink.as_str(),
            self.protocol.module_null_sink.as_str(),
        ];
        let mut zombies = 0;
        for module in modules {
            let is_topology_module = topology_modules.contains(&module.name.as_str())
                && markers
                    .iter()
                    .any(|m| !m.is_empty() && module.argument.contains(m.as_str()));
            if is_topology_module && !module.id.is_empty() && !owned.contains(&module.id) {
                let _ = backend.unload(&module.id);
                zombies += 1;
            }
        }
        zombies
    }

    ///: the audio server restarted — every server-side
    /// Module this combiner tracked is GONE. Drop the bookkeeping
    /// WITHOUT issuing unloads (there is nothing to unload on a fresh
    /// Server) and leave the state ready for a fresh start; the app
    /// Re-runs the combiner start on the next (event-triggered)
    /// Opportunity. `stopping` deliberately persists (the Python
    /// Contract clears it only at the top of start).
    pub fn reset_server_state(&mut self) {
        // The remembered prior default died with the server; the next
        // take re-observes it.
        self.prior_default = None;
        self.bookkeeping.module_ids.clear();
        self.bookkeeping.loopback_ids.clear();
        self.sink1.module_id = None;
        self.sink1.loopback_id = None;
        self.sink2.module_id = None;
        self.sink2.loopback_id = None;
        self.comb.module_id = None;
        self.running = false;
        self.starting = false;
    }

    /// The full start sequence (the Python start's control flow,
    /// Including the stop-during-start re-check inside the final
    /// Transition) — the LEGACY form: the target wait polls.
    /// Keeps it as the documented fallback when no subscription is
    /// Available (pactl missing, server down).
    pub fn start(
        &mut self,
        backend: &mut dyn RoutingBackend,
        wait_timeout: f64,
        poll_interval: f64,
        sleep: impl Fn(f64),
    ) -> StartOutcome {
        self.start_opt(backend, wait_timeout, poll_interval, None, &sleep)
    }

    ///: the event-driven start — the target waits ride a live
    /// `pactl subscribe` subscription (subscribe -> snapshot ->
    /// Event wait); every other step is byte-identical to [`start`].
    pub fn start_with_events(
        &mut self,
        backend: &mut dyn RoutingBackend,
        wait_timeout: f64,
        poll_interval: f64,
        events: &dyn crate::pulse_subscribe::PulseEventSource,
        sleep: impl Fn(f64),
    ) -> StartOutcome {
        self.start_opt(backend, wait_timeout, poll_interval, Some(events), &sleep)
    }

    pub(super) fn start_opt(
        &mut self,
        backend: &mut dyn RoutingBackend,
        wait_timeout: f64,
        poll_interval: f64,
        events: Option<&dyn crate::pulse_subscribe::PulseEventSource>,
        sleep: &dyn Fn(f64),
    ) -> StartOutcome {
        if self.running || self.starting {
            // Routine, expected: the post-connect tail deliberately
            // Submits a second audio-start check.
            return StartOutcome::AlreadyRunning;
        }
        if self.shutdown_pending.load(Ordering::SeqCst) {
            return StartOutcome::RefusedShutdownPending;
        }
        self.stopping = false;
        self.start_abort.store(false, Ordering::SeqCst);
        self.starting = true;
        let finish = |me: &mut Self, outcome: StartOutcome, running: bool| -> StartOutcome {
            me.starting = false;
            me.running = running;
            outcome
        };
        // Start-side cleanup of every owned module (the Python runs
        // This under _loopback_lock; here the single backend
        // Serializes the pactl calls the same way).
        self.cleanup_owned_modules(backend);
        let target1 = self.sink1.target.clone();
        let ok1 = match events {
            Some(src) => {
                self.wait_target_with_events(backend, &target1, wait_timeout, poll_interval, src)
            }
            None => self.wait_target(backend, &target1, wait_timeout, poll_interval, sleep),
        };
        if !ok1 {
            return finish(self, StartOutcome::TargetMissing, false);
        }
        // The BT target is waited for but its absence only logs —
        // and is not waited for at all in a single-output topology
        // (side 2's branch will not be created).
        if self.sharing_count > 1 {
            let target2 = self.sink2.target.clone();
            let _ = match events {
                Some(src) => self.wait_target_with_events(
                    backend,
                    &target2,
                    wait_timeout,
                    poll_interval,
                    src,
                ),
                None => self.wait_target(backend, &target2, wait_timeout, poll_interval, sleep),
            };
        }

        if self
            .sink1
            .create_null(backend, &mut self.bookkeeping)
            .is_none()
        {
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        // The single-output topology materializes side 1's branch
        // only; the dual topology creates side 2's null too. The
        // combiner's slaves list follows the topology so the combined
        // sink never references a branch that was not created.
        if self.sharing_count > 1
            && self
                .sink2
                .create_null(backend, &mut self.bookkeeping)
                .is_none()
        {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        self.comb.slaves = if self.sharing_count > 1 {
            vec![self.sink1.name.clone(), self.sink2.name.clone()]
        } else {
            vec![self.sink1.name.clone()]
        };
        if self
            .sink1
            .create_loopback(backend, &self.topology, &mut self.bookkeeping)
            .is_none()
        {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            self.sink2.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        if self.sharing_count > 1
            && self
                .sink2
                .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                .is_none()
        {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            self.sink2.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }
        if self.comb.create(backend, &mut self.bookkeeping).is_none() {
            self.sink1.cleanup(backend, &mut self.bookkeeping);
            self.sink2.cleanup(backend, &mut self.bookkeeping);
            return finish(self, StartOutcome::ModuleCreationFailed, false);
        }

        // Refuse to transition to running if a stop or a
        // Process-terminal shutdown began while we were creating
        // Modules above.
        if self.stopping || self.shutdown_pending.load(Ordering::SeqCst) {
            self.cleanup_owned_modules(backend);
            self.stopping = false;
            self.starting = false;
            self.running = false;
            return StartOutcome::AbortedDuringStart;
        }
        self.starting = false;
        // The topology is complete ("all sorted"): route the main
        // audio through it.
        self.take_default(backend);
        self.running = true;
        StartOutcome::Running
    }

    pub(super) fn cleanup_owned_modules(&mut self, backend: &mut dyn RoutingBackend) {
        let known = self.bookkeeping.module_ids.clone();
        for mid in known {
            let _ = backend.unload(&mid);
        }
        self.bookkeeping.module_ids.clear();
        self.bookkeeping.loopback_ids.clear();
        self.sink1.module_id = None;
        self.sink1.loopback_id = None;
        self.sink2.module_id = None;
        self.sink2.loopback_id = None;
        self.comb.module_id = None;
    }

    /// The number of shared output branches the backend ACTUALLY
    /// materialized right now (an established loopback per side).
    /// This is the topology's LIVE truth — not the configured count:
    /// the application reports it as the ACTIVE sharing count and
    /// derives the pending state from the difference.
    pub fn active_shared_outputs(&self) -> u32 {
        u32::from(self.sink1.loopback_id.is_some()) + u32::from(self.sink2.loopback_id.is_some())
    }

    /// The monitor's one-iteration decision: which loopbacks need
    /// (re)creating given the currently visible sinks, and the
    /// Combined sink's resulting slave list.
    pub fn monitor_decide(
        &self,
        visible_sinks: &std::collections::BTreeSet<String>,
    ) -> MonitorDecision {
        if self.stopping {
            return MonitorDecision {
                create_sink1_loopback: false,
                create_sink2_loopback: false,
                update_slaves: None,
            };
        }
        let need1 = visible_sinks.contains(&self.sink1.target) && self.sink1.loopback_id.is_none();
        // A single-output topology never (re)creates side 2's branch:
        // the configured count is honored at every materialization.
        let need2 = self.sharing_count > 1
            && visible_sinks.contains(&self.sink2.target)
            && self.sink2.loopback_id.is_none();
        if need1 || need2 {
            let sink1_live = self.sink1.loopback_id.is_some() || need1;
            let sink2_live = self.sink2.loopback_id.is_some() || need2;
            let slaves = match (sink1_live, sink2_live) {
                (true, true) => Some(vec![self.sink1.name.clone(), self.sink2.name.clone()]),
                (true, false) => Some(vec![self.sink1.name.clone()]),
                (false, true) => Some(vec![self.sink2.name.clone()]),
                (false, false) => None,
            };
            return MonitorDecision {
                create_sink1_loopback: need1,
                create_sink2_loopback: need2,
                update_slaves: slaves,
            };
        }
        MonitorDecision {
            create_sink1_loopback: false,
            create_sink2_loopback: false,
            update_slaves: None,
        }
    }

    /// Apply one monitor decision (called by the monitor loop under
    /// The loopback lock in the Python; the backend serializes here).
    pub fn monitor_apply(&mut self, decision: &MonitorDecision, backend: &mut dyn RoutingBackend) {
        if self.stopping {
            return;
        }
        if decision.create_sink1_loopback && self.sink1.loopback_id.is_none() {
            self.sink1
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
        if decision.create_sink2_loopback && self.sink2.loopback_id.is_none() {
            self.sink2
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
        if !self.stopping {
            if let Some(slaves) = &decision.update_slaves {
                self.comb
                    .update_slaves(slaves.clone(), backend, &mut self.bookkeeping);
            }
        }
    }

    /// The latency application with its rollback/reconcile behavior
    /// (the Python set_latencies' control flow). Returns
    /// `Ok(applied)` or `Err(rejected)`; on rejection the sinks are
    /// Restored to the AUTHORITATIVE old values before any recovery
    /// Attempt, and a failed restoration stays pending for the
    /// Monitor to reconcile later.
    pub fn set_latencies(
        &mut self,
        lat1: i64,
        lat2: i64,
        backend: &mut dyn RoutingBackend,
    ) -> Result<LatencyApplication, LatencyRejection> {
        let old = (self.lat1, self.lat2);
        let unchanged = old == (lat1, lat2);
        let pending = self.latency_reconcile_pending.clone();
        let targets_match = self.sink1.latency == old.0 && self.sink2.latency == old.1;
        if unchanged && pending.is_empty() && targets_match {
            return Ok(LatencyApplication::NoOp);
        }
        let mut attempted = std::collections::BTreeSet::new();
        self.sink1.latency = lat1;
        self.sink2.latency = lat2;
        let mut failed_index = None;
        for index in 0..2usize {
            let live = if index == 0 {
                self.sink1.loopback_id.is_some()
            } else {
                self.sink2.loopback_id.is_some()
            };
            if live || pending.contains(&index) {
                attempted.insert(index);
                if index == 0 {
                    self.sink1.cleanup_loopback(backend, &mut self.bookkeeping);
                    if self
                        .sink1
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                        .is_none()
                    {
                        failed_index = Some(index);
                        break;
                    }
                } else {
                    self.sink2.cleanup_loopback(backend, &mut self.bookkeeping);
                    if self
                        .sink2
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                        .is_none()
                    {
                        failed_index = Some(index);
                        break;
                    }
                }
            }
        }
        if let Some(failed_index) = failed_index {
            // Restore desired state BEFORE any recovery operation:
            // Even if the backend remains unavailable, the monitor can
            // Only recreate authoritative OLD values, never the
            // Rejected request.
            self.sink1.latency = old.0;
            self.sink2.latency = old.1;
            let mut still_pending = pending;
            let mut restoration_failed = Vec::new();
            for &index in &attempted {
                still_pending.insert(index);
                let restored = if index == 0 {
                    self.sink1.cleanup_loopback(backend, &mut self.bookkeeping);
                    self.sink1
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                } else {
                    self.sink2.cleanup_loopback(backend, &mut self.bookkeeping);
                    self.sink2
                        .create_loopback(backend, &self.topology, &mut self.bookkeeping)
                };
                if restored.is_none() {
                    restoration_failed.push(index);
                } else {
                    still_pending.remove(&index);
                }
            }
            self.latency_reconcile_pending = still_pending;
            return Err(LatencyRejection {
                requested: (lat1, lat2),
                authoritative: old,
                failed_index,
                restoration_pending: restoration_failed,
            });
        }
        self.latency_reconcile_pending.clear();
        if unchanged {
            return Ok(LatencyApplication::Reconciled(old));
        }
        self.lat1 = lat1;
        self.lat2 = lat2;
        Ok(LatencyApplication::Applied((lat1, lat2)))
    }

    /// Force the current latencies through fresh loopbacks.
    pub fn force_reapply_latencies(&mut self, backend: &mut dyn RoutingBackend) {
        let (lat1, lat2) = self.latencies();
        self.sink1.latency = lat1;
        self.sink2.latency = lat2;
        if self.sink1.loopback_id.is_some() {
            self.sink1.cleanup_loopback(backend, &mut self.bookkeeping);
            self.sink1
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
        if self.sink2.loopback_id.is_some() {
            self.sink2.cleanup_loopback(backend, &mut self.bookkeeping);
            self.sink2
                .create_loopback(backend, &self.topology, &mut self.bookkeeping);
        }
    }

    /// Override the topology's take-default policy (the tests and a
    /// future runtime control use it; the application seeds it from
    /// `AUDIO.COMBINER_TAKE_DEFAULT`).
    pub fn set_take_default(&mut self, take: bool) {
        self.topology.take_default = take;
    }

    /// ROUTE THE MAIN AUDIO: after a topology is fully up, the
    /// default sink moves to the combined sink — apps playing to the
    /// default now flow through the combiner's branches to the
    /// devices. The PRIOR default is remembered first (once, and
    /// never the combined sink itself) so [`Self::restore_default`]
    /// can put the session back exactly as it was.
    pub(super) fn take_default(&mut self, backend: &mut dyn RoutingBackend) {
        if !self.topology.take_default {
            return;
        }
        let comb = self.topology.comb.clone();
        if self.prior_default.is_none() {
            if let Ok(Some(prior)) = backend.default_sink() {
                if prior != comb {
                    self.prior_default = Some(prior);
                }
            }
        }
        let _ = backend.set_default_sink(&comb);
    }

    /// The stop-side counterpart: the default sink returns to the
    /// remembered prior BEFORE the modules unload, so the session's
    /// default never points at a sink that is about to die.
    pub(super) fn restore_default(&mut self, backend: &mut dyn RoutingBackend) {
        if let Some(prior) = self.prior_default.take() {
            let _ = backend.set_default_sink(&prior);
        }
    }

    /// The stop teardown (signal abort, teardown, clear state). The
    /// default sink returns FIRST — never unload the sink the session
    /// points at.
    pub fn stop(&mut self, backend: &mut dyn RoutingBackend) {
        self.start_abort.store(true, Ordering::SeqCst);
        if !self.running && !self.starting {
            return;
        }
        self.stopping = true;
        self.running = false;
        self.starting = false;
        // The default sink returns to the session's own sink FIRST:
        // unloading the combined sink while it is still the default
        // would leave the session pointing at a dead sink.
        self.restore_default(backend);
        self.comb.cleanup(backend, &mut self.bookkeeping);
        self.sink1.cleanup(backend, &mut self.bookkeeping);
        self.sink2.cleanup(backend, &mut self.bookkeeping);
        // _stopping PERSISTS after stop (the Python clears it only
        // At the top of start): the monitor stays muted until a new
        // Start explicitly resets it.
    }
}
