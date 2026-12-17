// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Concurrent dual-device start/stop and target-wait machinery for the combiner.

use super::*;

/// Join a scoped side worker. A panicking backend leaves that side's sink
/// state mid-update, so continuing with a half-updated side would be unsound:
/// propagate the original panic payload unchanged (fail fast, like join()).
fn join_side<T>(result: std::thread::Result<T>) -> T {
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

impl Combiner {
    // -------------------------------------------------- dual-device

    ///: the CONCURRENT dual-device start. Side A and side B
    /// Run on separate threads, each with its own backend instance
    /// (constructed by `make_backend`; the legacy backend then has at
    /// Most one `pactl` child in flight per side, the native backend
    /// Shares its context). Each side waits for ITS OWN target
    /// (event-driven when the caller provides an event-source factory,
    /// Polling otherwise — never a fixed sleep as "readiness"), then
    /// Creates its own null sink and loopback and records its own
    /// Outcome.
    ///
    /// Partial success is per side : a side whose module creation
    /// Fails is torn down ON ITS OWN — the healthy side keeps its
    /// Routes and the combined sink is created over the ready sides
    /// Only. `min_sides` (AUDIO.START_MIN_SIDES, default 1) sets how
    /// Many sides must be ready for the combined start to succeed:
    /// 1 keeps the legacy contract (side 1 / the ASHA side is
    /// Required, side 2 is best-effort and its loopback is created
    /// Even while its target is pending); 2 requires BOTH.
    ///
    /// Stale-write protection: `stopping`/`shutdown_pending` are
    /// Re-checked after the sides join, and `start_abort` is read
    /// Inside each side's wait loops — an abort tears down whatever
    /// Was created and answers [`StartOutcome::AbortedDuringStart`].
    pub fn start_dual(
        &mut self,
        make_backend: impl Fn() -> Box<dyn RoutingBackend> + Send + Sync,
        wait_timeout: f64,
        poll_interval: f64,
        events: Option<&dyn crate::pulse_subscribe::EventSourceFactory>,
        sleep: &(dyn Fn(f64) + Sync),
        min_sides: usize,
    ) -> DualStartReport {
        let targets = (self.sink1.target.clone(), self.sink2.target.clone());
        if self.running || self.starting {
            return DualStartReport::pre_checked(
                StartOutcome::AlreadyRunning,
                targets.0,
                targets.1,
            );
        }
        if self.shutdown_pending.load(Ordering::SeqCst) {
            return DualStartReport::pre_checked(
                StartOutcome::RefusedShutdownPending,
                targets.0,
                targets.1,
            );
        }
        self.stopping = false;
        self.start_abort.store(false, Ordering::SeqCst);
        self.starting = true;
        // Start-side cleanup of every owned module (one backend
        // Serializes it before the sides fork out).
        {
            let mut backend = make_backend();
            self.cleanup_owned_modules(backend.as_mut());
        }
        let required2 = min_sides >= 2;
        let sink1 = &mut self.sink1;
        let sink2 = &mut self.sink2;
        let topology = &self.topology;
        let abort = &self.start_abort;
        let make = &make_backend;
        let (side1, side2) = std::thread::scope(|scope| {
            let ctx = DualSideCtx {
                required: true,
                wait_timeout,
                poll_interval,
                sleep,
                abort,
                topology,
            };
            let ctx2 = DualSideCtx {
                required: required2,
                wait_timeout,
                poll_interval,
                sleep,
                abort,
                topology,
            };
            let t1 = scope.spawn(move || {
                let mut backend = make();
                let source = events.map(|factory| factory.source());
                side_start(1, sink1, backend.as_mut(), source, &ctx)
            });
            let t2 = scope.spawn(move || {
                let mut backend = make();
                let source = events.map(|factory| factory.source());
                side_start(2, sink2, backend.as_mut(), source, &ctx2)
            });
            (join_side(t1.join()), join_side(t2.join()))
        });
        // Merge each side's scratch bookkeeping under the owner.
        let (report1, book1) = side1;
        let (report2, book2) = side2;
        self.bookkeeping.merge(book1);
        self.bookkeeping.merge(book2);

        let finish = |me: &mut Self,
                      outcome: StartOutcome,
                      report1: SideReport,
                      report2: SideReport,
                      combined: bool,
                      slaves: Vec<String>|
         -> DualStartReport {
            me.starting = false;
            me.running = matches!(outcome, StartOutcome::Running);
            DualStartReport {
                outcome,
                side1: report1,
                side2: report2,
                combined_created: combined,
                slaves,
            }
        };

        // A REQUIRED side whose target never appeared: the documented
        // Legacy failure — nothing more to create for it, and
        // Anything the other side created is torn back down (start is
        // All-or-nothing at THIS level; the monitor reconciles later
        // Appearances).
        if report1.outcome == SideOutcome::TargetMissing
            || (required2 && report2.outcome == SideOutcome::TargetMissing)
        {
            let outcome = StartOutcome::TargetMissing;
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            return finish(self, outcome, report1, report2, combined, slaves);
        }
        let ready1 = matches!(
            report1.outcome,
            SideOutcome::Ready | SideOutcome::ReadyTargetPending
        );
        let ready2 = matches!(
            report2.outcome,
            SideOutcome::Ready | SideOutcome::ReadyTargetPending
        );
        // No side made it: module creation failed everywhere.
        if !ready1 && !ready2 {
            let outcome = if self.start_abort.load(Ordering::SeqCst) {
                StartOutcome::AbortedDuringStart
            } else {
                StartOutcome::ModuleCreationFailed
            };
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            return finish(self, outcome, report1, report2, combined, slaves);
        }
        // Refuse to transition to running if a stop or a
        // Process-terminal shutdown began while the sides were
        // Creating modules.
        if self.stopping || self.shutdown_pending.load(Ordering::SeqCst) {
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            self.stopping = false;
            return finish(
                self,
                StartOutcome::AbortedDuringStart,
                report1,
                report2,
                combined,
                slaves,
            );
        }
        // The combined sink over exactly the ready sides (order: side
        // 1 first — the ASHA primary — matching the legacy slave list
        // Whenever both are ready).
        let mut slaves = Vec::new();
        if ready1 {
            slaves.push(self.sink1.name.clone());
        }
        if ready2 {
            slaves.push(self.sink2.name.clone());
        }
        self.comb.slaves = slaves.clone();
        let combined = self
            .comb
            .create(make_backend().as_mut(), &mut self.bookkeeping)
            .is_some();
        if !combined {
            let outcome = StartOutcome::ModuleCreationFailed;
            let (report1, report2, combined, slaves) =
                self.teardown_dual_sides(&make_backend, report1, report2);
            return finish(self, outcome, report1, report2, combined, slaves);
        }
        // The topology is complete ("all sorted"): route the main
        // audio through it.
        self.take_default(make_backend().as_mut());
        finish(self, StartOutcome::Running, report1, report2, true, slaves)
    }

    /// Teardown used by the dual failure paths: unloads whatever the
    /// Sides created (per-side backends, concurrently), clears the
    /// Bookkeeping and returns the final report values.
    fn teardown_dual_sides(
        &mut self,
        make_backend: &(impl Fn() -> Box<dyn RoutingBackend> + Send + Sync),
        report1: SideReport,
        report2: SideReport,
    ) -> (SideReport, SideReport, bool, Vec<String>) {
        // The per-side unloads ride the concurrent teardown path.
        self.stop_dual_sides(make_backend);
        (report1, report2, false, Vec::new())
    }

    ///: the concurrent per-side teardown (stop_dual's
    /// Inner half — the combined sink is already gone when the dual
    /// Start failure paths call this).
    fn stop_dual_sides(
        &mut self,
        make_backend: &(impl Fn() -> Box<dyn RoutingBackend> + Send + Sync),
    ) {
        let sink1 = &mut self.sink1;
        let sink2 = &mut self.sink2;
        let make = make_backend;
        let (side1_book, side2_book) = std::thread::scope(|scope| {
            // Each side thread gets its own scratch bookkeeping; the
            // Owner's table is rebuilt from the authoritative state
            // Afterwards (a scratch cannot remove from it).
            let t1 = scope.spawn(move || {
                let mut scratch = ModuleBookkeeping::default();
                let mut backend = make();
                sink1.cleanup(backend.as_mut(), &mut scratch);
                scratch
            });
            let t2 = scope.spawn(move || {
                let mut scratch = ModuleBookkeeping::default();
                let mut backend = make();
                sink2.cleanup(backend.as_mut(), &mut scratch);
                scratch
            });
            (join_side(t1.join()), join_side(t2.join()))
        });
        let _ = (side1_book, side2_book);
        self.rebuild_bookkeeping_from_state();
        self.running = false;
        self.starting = false;
    }

    ///: the concurrent dual-device stop. The combined sink
    /// Is torn down first (one backend), then side A and side B are
    /// Unloaded on separate threads — each side's unload failures and
    /// Bounded timeouts are its own (the legacy backend bounds every
    /// `pactl` call individually) and never block or restart the
    /// Other side.
    pub fn stop_dual(
        &mut self,
        make_backend: impl Fn() -> Box<dyn RoutingBackend> + Send + Sync,
    ) -> DualStopReport {
        self.start_abort.store(true, Ordering::SeqCst);
        if !self.running && !self.starting {
            return DualStopReport {
                side1: SideStopReport::idle(1),
                side2: SideStopReport::idle(2),
            };
        }
        self.stopping = true;
        self.running = false;
        self.starting = false;
        {
            let mut backend = make_backend();
            self.restore_default(backend.as_mut());
            self.comb.cleanup(backend.as_mut(), &mut self.bookkeeping);
        }
        let sink1 = &mut self.sink1;
        let sink2 = &mut self.sink2;
        let book = &mut self.bookkeeping;
        let make = &make_backend;
        let ((_r1, _b1), (_r2, _b2)) = std::thread::scope(|scope| {
            let t1 = scope.spawn(move || {
                let mut backend = make();
                let mut scratch = ModuleBookkeeping::default();
                let r = side_stop(1, sink1, backend.as_mut(), &mut scratch);
                (r, scratch)
            });
            let t2 = scope.spawn(move || {
                let mut backend = make();
                let mut scratch = ModuleBookkeeping::default();
                let r = side_stop(2, sink2, backend.as_mut(), &mut scratch);
                (r, scratch)
            });
            (join_side(t1.join()), join_side(t2.join()))
        });
        let _ = (book, _b1, _b2);
        // The side cleanups removed their ids from their own scratch,
        // So the owner's table is rebuilt from the authoritative
        // Remaining module ids (empty after a full teardown).
        self.rebuild_bookkeeping_from_state();
        // _stopping PERSISTS after stop (the Python contract clears it
        // Only at the top of start).
        DualStopReport {
            side1: _r1,
            side2: _r2,
        }
    }

    /// Rebuild the bookkeeping from the authoritative per-object module
    /// Ids (the dual stop paths tear down through per-side scratch
    /// Bookkeeping, which cannot remove from this table directly).
    fn rebuild_bookkeeping_from_state(&mut self) {
        let mut module_ids: Vec<String> = Vec::new();
        let mut loopback_ids: Vec<String> = Vec::new();
        for id in [
            self.comb.module_id.as_ref(),
            self.sink1.module_id.as_ref(),
            self.sink2.module_id.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            module_ids.push(id.clone());
        }
        for id in [
            self.sink1.loopback_id.as_ref(),
            self.sink2.loopback_id.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            loopback_ids.push(id.clone());
        }
        self.bookkeeping.module_ids = module_ids;
        self.bookkeeping.loopback_ids = loopback_ids;
    }

    ///: the monitor's per-side reconcile, applied
    /// Concurrently (each side that needs a loopback recreated gets
    /// Its own backend; the combined sink's slave update happens
    /// Afterwards on one backend).
    pub fn monitor_apply_dual(
        &mut self,
        decision: &MonitorDecision,
        make_backend: impl Fn() -> Box<dyn RoutingBackend> + Send + Sync,
    ) {
        if self.stopping {
            return;
        }
        if decision.create_sink1_loopback || decision.create_sink2_loopback {
            let sink1 = &mut self.sink1;
            let sink2 = &mut self.sink2;
            let topology = &self.topology;
            let book = &mut self.bookkeeping;
            let make = &make_backend;
            let (b1, b2) = std::thread::scope(|scope| {
                let need1 = decision.create_sink1_loopback && sink1.loopback_id.is_none();
                let need2 = decision.create_sink2_loopback && sink2.loopback_id.is_none();
                let t1 = scope.spawn(move || {
                    if !need1 {
                        return ModuleBookkeeping::default();
                    }
                    let mut backend = make();
                    let mut scratch = ModuleBookkeeping::default();
                    sink1.create_loopback(backend.as_mut(), topology, &mut scratch);
                    scratch
                });
                let t2 = scope.spawn(move || {
                    if !need2 {
                        return ModuleBookkeeping::default();
                    }
                    let mut backend = make();
                    let mut scratch = ModuleBookkeeping::default();
                    sink2.create_loopback(backend.as_mut(), topology, &mut scratch);
                    scratch
                });
                (join_side(t1.join()), join_side(t2.join()))
            });
            book.merge(b1);
            book.merge(b2);
        }
        if !self.stopping {
            if let Some(slaves) = &decision.update_slaves {
                let mut backend = make_backend();
                self.comb
                    .update_slaves(slaves.clone(), backend.as_mut(), &mut self.bookkeeping);
            }
        }
    }
}

/// The polling target wait (bounded; aborts on stop/shutdown). Shared
/// By [`Combiner::wait_target`] and the dual start's per-side threads.
pub(super) fn wait_target_poll(
    backend: &mut dyn RoutingBackend,
    target: &str,
    timeout: f64,
    poll_interval: f64,
    abort: &AtomicBool,
    sleep: &dyn Fn(f64),
) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed().as_secs_f64() < timeout {
        if abort.load(Ordering::SeqCst) {
            return false;
        }
        if let Ok(sinks) = backend.list_sinks() {
            if sinks.iter().any(|s| s.name == target) {
                return true;
            }
        }
        sleep(poll_interval);
    }
    false
}

/// The event-driven target wait (subscribe -> snapshot -> event
/// Wait; burst coalescing; the 2 s missed-event re-verify). Shared by
/// [`Combiner::wait_target_with_events`] and the dual start's
/// Per-side threads (each side consumes its OWN event source).
pub(super) fn wait_target_events(
    backend: &mut dyn RoutingBackend,
    target: &str,
    timeout: f64,
    poll_interval: f64,
    events: &dyn crate::pulse_subscribe::PulseEventSource,
    abort: &AtomicBool,
) -> bool {
    let start = std::time::Instant::now();
    // The initial authoritative enumeration AFTER subscribing.
    let snapshot = |backend: &mut dyn RoutingBackend| -> bool {
        match backend.list_sinks() {
            Ok(sinks) => sinks.iter().any(|s| s.name == target),
            Err(_) => false,
        }
    };
    if snapshot(backend) {
        return true;
    }
    let reverify = std::time::Duration::from_secs(2);
    let mut last_list = std::time::Instant::now();
    loop {
        if abort.load(Ordering::SeqCst) {
            return false;
        }
        let elapsed = start.elapsed().as_secs_f64();
        if elapsed >= timeout {
            return false;
        }
        let slice = poll_interval.clamp(0.001, 1.0).min(timeout - elapsed);
        match events.recv_timeout(std::time::Duration::from_secs_f64(slice)) {
            Some(ev) => {
                if !ev.is_audio_relevant() {
                    continue;
                }
                // Coalesce an already-queued burst into one pass.
                while events.try_recv().is_some() {}
                if snapshot(backend) {
                    return true;
                }
                last_list = std::time::Instant::now();
            }
            None => {
                // No event within the slice: the abort flag was
                // Re-checked at the loop top; re-verify slowly
                // (the missed-event safety net).
                if last_list.elapsed() >= reverify {
                    if snapshot(backend) {
                        return true;
                    }
                    last_list = std::time::Instant::now();
                }
            }
        }
    }
}

/// One routing side's outcome in the dual start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideOutcome {
    /// Null sink + loopback created and the target was visible.
    Ready,
    /// Null sink + loopback created while the target is still pending
    /// (the legacy contract for the non-required side: the
    /// Loopback idles until the target appears, then flows).
    ReadyTargetPending,
    /// The target never appeared within the wait bound (for a
    /// REQUIRED side this fails the combined start).
    TargetMissing,
    /// This side's module creation failed — the side tore itself
    /// Down; the OTHER side is unaffected (partial success).
    ModuleFailed,
    /// The start was aborted (stop/shutdown) while this side was
    /// Waiting or creating.
    Aborted,
}

/// One routing side's dual-start record (the per-device lifecycle
/// Surface the application tracks;).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideReport {
    /// 1 = side A (the ASHA primary routing side), 2 = side B.
    pub side: usize,
    pub target: String,
    pub outcome: SideOutcome,
    pub null_module_id: Option<String>,
    pub loopback_module_id: Option<String>,
    pub error: Option<String>,
}

impl SideReport {
    fn pre_checked(side: usize, target: &str, outcome: SideOutcome) -> Self {
        SideReport {
            side,
            target: target.to_owned(),
            outcome,
            null_module_id: None,
            loopback_module_id: None,
            error: None,
        }
    }
}

/// The dual start's combined report: the overall outcome PLUS the
/// Per-side records (partial successes are visible here — the
/// Application's lifecycle tracker consumes both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualStartReport {
    pub outcome: StartOutcome,
    pub side1: SideReport,
    pub side2: SideReport,
    pub combined_created: bool,
    pub slaves: Vec<String>,
}

impl DualStartReport {
    fn pre_checked(outcome: StartOutcome, target1: String, target2: String) -> Self {
        DualStartReport {
            outcome,
            side1: SideReport::pre_checked(1, &target1, SideOutcome::Aborted),
            side2: SideReport::pre_checked(2, &target2, SideOutcome::Aborted),
            combined_created: false,
            slaves: Vec::new(),
        }
    }
}

/// One routing side's stop record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideStopReport {
    pub side: usize,
    /// Whether this side had routes to unload.
    pub had_routes: bool,
    /// Whether every unload call completed (each is individually
    /// Bounded by the backend; a failure here is this side's own).
    pub unloaded: bool,
}

impl SideStopReport {
    fn idle(side: usize) -> Self {
        SideStopReport {
            side,
            had_routes: false,
            unloaded: true,
        }
    }
}

/// The dual stop's combined report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualStopReport {
    pub side1: SideStopReport,
    pub side2: SideStopReport,
}

/// The per-side context the dual start passes down (the shared wait
/// Bounds, the abort flag, the topology and the `required` contract).
struct DualSideCtx<'a> {
    required: bool,
    wait_timeout: f64,
    poll_interval: f64,
    sleep: &'a (dyn Fn(f64) + Sync),
    abort: &'a AtomicBool,
    topology: &'a Topology,
}

/// One side's dual-start work: wait for the side's own target, then
/// Create the side's null sink + loopback with the side's own backend
/// And scratch bookkeeping. `required` selects the legacy
/// Contract: a REQUIRED side whose target is missing creates nothing;
/// A non-required side creates its loopback anyway (it idles until
/// The target appears).
fn side_start(
    side: usize,
    sink: &mut Sink,
    backend: &mut dyn RoutingBackend,
    events: Option<Box<dyn crate::pulse_subscribe::PulseEventSource>>,
    ctx: &DualSideCtx,
) -> (SideReport, ModuleBookkeeping) {
    let DualSideCtx {
        required,
        wait_timeout,
        poll_interval,
        sleep,
        abort,
        topology,
    } = *ctx;
    let mut bookkeeping = ModuleBookkeeping::default();
    let found = match events {
        Some(events) => wait_target_events(
            backend,
            &sink.target,
            wait_timeout,
            poll_interval,
            events.as_ref(),
            abort,
        ),
        None => wait_target_poll(
            backend,
            &sink.target,
            wait_timeout,
            poll_interval,
            abort,
            sleep,
        ),
    };
    if abort.load(Ordering::SeqCst) {
        return (
            SideReport::pre_checked(side, &sink.target, SideOutcome::Aborted),
            bookkeeping,
        );
    }
    if !found && required {
        return (
            SideReport::pre_checked(side, &sink.target, SideOutcome::TargetMissing),
            bookkeeping,
        );
    }
    let null = sink.create_null(backend, &mut bookkeeping);
    let Some(null_id) = null else {
        return (
            SideReport {
                side,
                target: sink.target.clone(),
                outcome: SideOutcome::ModuleFailed,
                null_module_id: None,
                loopback_module_id: None,
                error: Some("null sink creation failed".into()),
            },
            bookkeeping,
        );
    };
    let loopback = sink.create_loopback(backend, topology, &mut bookkeeping);
    match loopback {
        Some(loopback_id) => {
            let outcome = if found {
                SideOutcome::Ready
            } else {
                SideOutcome::ReadyTargetPending
            };
            (
                SideReport {
                    side,
                    target: sink.target.clone(),
                    outcome,
                    null_module_id: Some(null_id),
                    loopback_module_id: Some(loopback_id),
                    error: None,
                },
                bookkeeping,
            )
        }
        None => {
            // Per-side teardown : never take the healthy side down
            // With a failed one.
            sink.cleanup(backend, &mut bookkeeping);
            (
                SideReport {
                    side,
                    target: sink.target.clone(),
                    outcome: SideOutcome::ModuleFailed,
                    null_module_id: None,
                    loopback_module_id: None,
                    error: Some("loopback creation failed".into()),
                },
                bookkeeping,
            )
        }
    }
}

/// One side's dual-stop work.
fn side_stop(
    side: usize,
    sink: &mut Sink,
    backend: &mut dyn RoutingBackend,
    bookkeeping: &mut ModuleBookkeeping,
) -> SideStopReport {
    let had_routes = sink.module_id.is_some() || sink.loopback_id.is_some();
    sink.cleanup(backend, bookkeeping);
    SideStopReport {
        side,
        had_routes,
        unloaded: sink.module_id.is_none() && sink.loopback_id.is_none(),
    }
}
