// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-output serialized hardware write lanes.

use super::*;

/// One queued hardware write: everything the lane needs to execute
/// it and report it — the FULL operation identity travels with the
/// job (P0.1 #1/#2/#3: copied into the worker, preserved through
/// every asynchronous hop, returned to the controller verbatim).
struct LaneJob {
    op: HardwareOpId,
    /// The physical write (the dispatcher resolved the MAC and
    /// clamped the raw value at enqueue; the closure executes ON the
    /// lane's worker thread — the only place a hardware write runs).
    write: Box<dyn FnOnce() -> HardwareWriteResult + Send>,
}

/// The lane's bookkeeping (shared between the enqueue side and the
/// worker under one lock).
#[derive(Default)]
struct LaneState {
    queue: VecDeque<LaneJob>,
    /// Whether the worker is currently executing a job (a running
    /// job is NOT in the queue — it was popped).
    busy: bool,
    /// The lane's connection generation: bumped by every
    /// invalidation; jobs queued under an older generation are
    /// cancelled at take-time.
    generation: u64,
    /// Set when the lane should wind down after the running job.
    shutdown: bool,
}

/// One lane's shared handle: the wake-up sender + the state.
struct Lane {
    tx: mpsc::Sender<()>,
    state: Arc<Mutex<LaneState>>,
}

/// ONE physical output's serialized write lane manager (P0.2): a
/// dedicated worker thread per OUTPUT (per sink), executing that
/// output's hardware writes strictly in enqueue order. Different
/// lanes never block each other.
pub struct OutputWriteSerializer {
    lanes: Mutex<BTreeMap<String, Lane>>,
    completion: DispatchCompletion,
    on_progress: LaneProgress,
    logger: Logger,
}

impl OutputWriteSerializer {
    pub fn new(completion: DispatchCompletion, on_progress: LaneProgress, logger: Logger) -> Self {
        OutputWriteSerializer {
            lanes: Mutex::new(BTreeMap::new()),
            completion,
            on_progress,
            logger,
        }
    }

    /// Enqueue ONE write on the output's lane. The job carries the
    /// FULL operation identity; the write closure was already
    /// resolved (MAC + clamped raw) by the dispatcher.
    ///
    /// COALESCING (P0.2 #4/#8): a queued-but-not-started job is
    /// discarded when a NEWER request for the same output arrives —
    /// the newest request must be the last word, so every
    /// intermediate undispatched write is dropped and resolved as
    /// [`HardwareWriteResult::Cancelled`] (honest tracking, P0.2
    /// #5). A RUNNING job cannot be cancelled: it finishes, its
    /// (stale) completion is rejected by the engine's identity gate,
    /// and this newest job executes after it — the reconciliation
    /// rule (P0.2 #9).
    pub fn enqueue(
        &self,
        op: HardwareOpId,
        write: Box<dyn FnOnce() -> HardwareWriteResult + Send>,
    ) -> Result<(), String> {
        let sink = op.sink.clone();
        let cancelled: Vec<HardwareOpId> = {
            let mut lanes = self.lanes.lock_recover();
            let lane = lanes
                .entry(sink.clone())
                .or_insert_with(|| self.spawn_lane(&sink));
            let mut st = lane.state.lock_recover();
            if st.shutdown {
                return Err(format!("the write lane for {sink} is shut down"));
            }
            // Supersede every QUEUED (not yet started) job: the
            // newest request is the last word.
            let drained: Vec<HardwareOpId> = std::mem::take(&mut st.queue)
                .into_iter()
                .map(|j| j.op)
                .collect();
            st.queue.push_back(LaneJob { op, write });
            let queued = st.queue.len();
            let busy = st.busy;
            drop(st);
            // Wake the worker (idempotent: a kick with an empty
            // drain loop is a no-op).
            let _ = lane.tx.send(());
            self.report_progress(&sink, queued, busy);
            drained
        };
        for op in cancelled {
            self.logger.debug(&format!(
                "[OUTPUT-VOLUME] {} queued write op #{} superseded before dispatch — discarded \
                 (the newest request is the last word)",
                op.sink, op.op_seq
            ));
            (self.completion)(&op, &HardwareWriteResult::Cancelled);
        }
        Ok(())
    }

    /// Report the lane progress (queued/busy) to the controller's
    /// engine view.
    fn report_progress(&self, sink: &str, queued: usize, busy: bool) {
        (self.on_progress)(sink, queued, busy);
    }

    /// Spawn one output's lane worker (called with the lanes map
    /// already locked, under the entry vacancy).
    fn spawn_lane(&self, sink: &str) -> Lane {
        let (tx, rx) = mpsc::channel::<()>();
        let state = Arc::new(Mutex::new(LaneState::default()));
        let completion = Arc::clone(&self.completion);
        let on_progress = Arc::clone(&self.on_progress);
        let logger = self.logger;
        let state_for_worker = Arc::clone(&state);
        let sink_owned = sink.to_owned();
        // A spawn failure is reported honestly: the lane never comes
        // up, every enqueue on it fails (the controller resolves the
        // dispatch as DispatchFailed).
        let spawned = std::thread::Builder::new()
            .name(format!("hw-lane-{sink_owned}"))
            .spawn(move || {
                lane_worker(
                    &sink_owned,
                    state_for_worker,
                    rx,
                    completion,
                    on_progress,
                    logger,
                );
            });
        if spawned.is_err() {
            // No worker: leave a shutdown lane so enqueues fail
            // loudly instead of silently queueing forever.
            let mut st = state.lock_recover();
            st.shutdown = true;
        }
        Lane { tx, state }
    }

    /// Invalidate one output's lane (P0.2 #6/#7 — a
    /// connection-generation change or device removal): every QUEUED
    /// job resolves as [`HardwareWriteResult::Cancelled`]; the
    /// RUNNING job is left to finish (an already-sent physical write
    /// is never claimed cancelled — its completion lands on the
    /// engine's generation gate); the lane's generation bumps so
    /// jobs from the old generation are cancelled at take-time.
    pub fn invalidate(&self, sink: &str, generation: u64) {
        let cancelled: Vec<HardwareOpId> = {
            let lanes = self.lanes.lock_recover();
            let Some(lane) = lanes.get(sink) else {
                return;
            };
            let mut st = lane.state.lock_recover();
            st.generation = st.generation.max(generation);
            let drained: Vec<HardwareOpId> = std::mem::take(&mut st.queue)
                .into_iter()
                .map(|j| j.op)
                .collect();
            let queued = st.queue.len();
            let busy = st.busy;
            drop(st);
            let _ = lane.tx.send(());
            self.report_progress(sink, queued, busy);
            drained
        };
        for op in cancelled {
            self.logger.debug(&format!(
                "[OUTPUT-VOLUME] {} queued write op #{} invalidated (generation change) — \
                 resolved cancelled",
                op.sink, op.op_seq
            ));
            (self.completion)(&op, &HardwareWriteResult::Cancelled);
        }
    }

    /// Drop one output's lane entirely (the output left the
    /// topology): queued jobs resolve Cancelled and the worker winds
    /// down after its running job completes.
    pub fn shutdown_lane(&self, sink: &str) {
        let cancelled: Vec<HardwareOpId> = {
            let lanes = self.lanes.lock_recover();
            if let Some(lane) = lanes.get(sink) {
                let mut st = lane.state.lock_recover();
                st.shutdown = true;
                let drained: Vec<HardwareOpId> = std::mem::take(&mut st.queue)
                    .into_iter()
                    .map(|j| j.op)
                    .collect();
                let _ = lane.tx.send(());
                drained
            } else {
                Vec::new()
            }
        };
        for op in cancelled {
            (self.completion)(&op, &HardwareWriteResult::Cancelled);
        }
    }

    /// Whether one output's lane currently has queued or running
    /// work (the GUI's queue state + the tests' assertions).
    pub fn lane_busy(&self, sink: &str) -> bool {
        self.lane_state(sink)
            .map(|(busy, queued)| busy || queued > 0)
            .unwrap_or(false)
    }

    /// Whether the lane's worker is EXECUTING a job right now (a
    /// running write cannot be discarded; the tests synchronize on
    /// this before superseding).
    pub fn lane_executing(&self, sink: &str) -> bool {
        self.lane_state(sink).map(|(busy, _)| busy).unwrap_or(false)
    }

    fn lane_state(&self, sink: &str) -> Option<(bool, usize)> {
        self.lanes.lock_recover().get(sink).map(|lane| {
            let st = lane.state.lock_recover();
            (st.busy, st.queue.len())
        })
    }

    /// Wait (bounded) until one output's lane is fully drained — the
    /// ordering tests' synchronization point.
    pub fn wait_lane_idle(&self, sink: &str, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if !self.lane_busy(sink) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        !self.lane_busy(sink)
    }
}

/// The lane worker: take jobs strictly in queue order, execute the
/// write on THIS thread, report the completion with the ORIGINAL
/// identity, and repeat until the queue is empty; then wait for the
/// next kick (or exit when the lane was shut down and drained).
fn lane_worker(
    sink: &str,
    state: Arc<Mutex<LaneState>>,
    rx: mpsc::Receiver<()>,
    completion: DispatchCompletion,
    on_progress: LaneProgress,
    _logger: Logger,
) {
    loop {
        loop {
            let job = {
                let mut st = state.lock_recover();
                if st.busy {
                    // The previous iteration's report already marked
                    // the transition; nothing to take yet.
                    None
                } else {
                    match st.queue.pop_front() {
                        Some(job) => {
                            st.busy = true;
                            let queued = st.queue.len();
                            let busy = true;
                            drop(st);
                            (on_progress)(sink, queued, busy);
                            Some(job)
                        }
                        None => None,
                    }
                }
            };
            let Some(job) = job else { break };
            // The generation check at TAKE time (P0.2 #6): a job
            // enqueued under an older connection generation is
            // cancelled, never executed.
            let result = {
                let st = state.lock_recover();
                if job.op.connection_generation < st.generation {
                    HardwareWriteResult::Cancelled
                } else {
                    drop(st);
                    // EXECUTE the physical write — the only place a
                    // hardware write runs, serialized per output.
                    (job.write)()
                }
            };
            // Report with the ORIGINAL identity (P0.1 #3).
            completion(&job.op, &result);
            {
                let mut st = state.lock_recover();
                st.busy = false;
                let queued = st.queue.len();
                let busy = false;
                drop(st);
                (on_progress)(sink, queued, busy);
            }
        }
        // The queue is drained: wait for the next kick, or exit when
        // the lane is shutting down.
        {
            let st = state.lock_recover();
            if st.shutdown && st.queue.is_empty() {
                return;
            }
        }
        if rx.recv().is_err() {
            // All senders dropped (the lane was removed): exit after
            // the running job completes.
            return;
        }
    }
}
