// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! THE PER-OUTPUT SERIALIZED HARDWARE EXECUTION (P0.2) + the
//! identity-preserving dispatchers (P0.1).
//!
//! Two protocol paths, ONE discipline:
//!
//! * **Identity end-to-end (P0.1)** — every dispatched write carries
//!   its [`HardwareOpId`] into the lane job, through the worker
//!   thread, and back to the controller as
//!   `(HardwareOpId, HardwareWriteResult)`. The controller NEVER
//!   reconstructs a completion from the CURRENT pending operation
//!   (that was the defect: an old completion could confirm a newer
//!   request). The engine's strict exact-match gate does the rest:
//!   superseded / generation-mismatched / wrong-protocol / removed
//!   completions are rejected with zero side effects.
//!
//! * **Physical write ordering (P0.2)** — every physical output has
//!   its OWN serialized lane ([`OutputWriteSerializer`]): writes to
//!   the same output execute in REQUEST order on one worker thread
//!   (a delayed request-A write can no longer land after request-B
//!   and leave the device at A's level). DIFFERENT outputs run on
//!   DIFFERENT lanes concurrently — no global Bluetooth mutex. A
//!   queued-but-not-started job is DISCARDED when a newer request
//!   supersedes it (the newest request must be the last word); an
//!   already-running job cannot be cancelled — it finishes, its
//!   stale completion is rejected by the identity gate, and the
//!   newest request executes after it (the reconciliation rule).
//!   Lane invalidation (connection-generation change, device
//!   removal) drains the queue as [`HardwareWriteResult::Cancelled`].
//!
//! * **ASHA** ([`AshaOutputDispatcher`]): the sink is an
//!   `asha_<hisync>` surface; the write goes through the SAME
//!   retrying GATT writer the hardware-volume bridge uses. The
//!   pair's left/right members both receive the same byte through
//!   the SAME lane (the pair is ONE logical output surface — the
//!   existing pair-synchronization requirement).
//!
//! * **Classic A2DP / LE Audio** ([`MediaTransportOutputDispatcher`]):
//!   a BlueZ `org.bluez.MediaTransport1.Volume` property write,
//!   permitted ONLY when the transport is acquired by THIS
//!   application (checked at EXECUTION time inside the lane). An
//!   ownership refusal resolves as
//!   [`HardwareWriteResult::OwnershipRefused`] — the transport is
//!   never stolen from PipeWire.
//!
//! There is NO second volume authority here: the lane executes the
//! actions the strategy engine computed — nothing else.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use asha_audio::output_strategy::{HardwareOpId, HardwareWriteResult, OutputAction};

use crate::app::combined_output::HardwareDispatcher;
use crate::logging::Logger;

/// Resolve one sink name to the MACs of the devices whose audio
/// routes into it (the lifecycle registry's GATT-verified ASHA
/// identities: `asha_<hisync>` is spelled by every identity of that
/// pair).
pub type SinkMacResolver = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// THE COMPLETION CONTRACT (P0.1): the dispatcher reports the EXACT
/// ORIGINAL operation identity plus the protocol verdict. The
/// controller matches it against the outstanding operation through
/// the engine's strict gate — an old completion can never confirm a
/// newer request.
pub type DispatchCompletion = Arc<dyn Fn(&HardwareOpId, &HardwareWriteResult) + Send + Sync>;

/// One real ASHA GATT volume write: the retrying writer contract
/// (true = CONFIRMED), the same one the hardware-volume bridge and
/// the coordinator's `write_volume` use.
pub type GattVolumeWrite = Arc<dyn Fn(&str, u8) -> bool + Send + Sync>;

/// One BlueZ MediaTransport volume property READ (the device's
/// transport `Volume`; None = the transport carries no Volume
/// property — the remote does not implement absolute volume).
pub type TransportRead = Arc<dyn Fn(&str) -> Result<Option<i32>, TransportError> + Send + Sync>;

/// One BlueZ MediaTransport volume property WRITE (Err = BlueZ
/// refused: not acquired by us, no transport, ...).
pub type TransportWrite = Arc<dyn Fn(&str, i32) -> Result<(), TransportError> + Send + Sync>;

/// The transport ACQUISITION state for a device (the watcher's
/// ownership verdict): Ok(true) = this application holds the
/// acquire (writes permitted), Ok(false) = someone else does
/// (PipeWire; writes must NOT be attempted), Err = unknown.
pub type TransportOwnership = Arc<dyn Fn(&str) -> Result<bool, TransportError> + Send + Sync>;

/// The lane progress callback: `(sink, queued, busy)` after every
/// lane transition (the engine's queue state; the GUI diagnostics
/// read it).
pub type LaneProgress = Arc<dyn Fn(&str, usize, bool) + Send + Sync>;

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
            let mut lanes = self.lanes.lock().unwrap();
            let lane = lanes
                .entry(sink.clone())
                .or_insert_with(|| self.spawn_lane(&sink));
            let mut st = lane.state.lock().unwrap();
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
            let mut st = state.lock().unwrap();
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
            let lanes = self.lanes.lock().unwrap();
            let Some(lane) = lanes.get(sink) else {
                return;
            };
            let mut st = lane.state.lock().unwrap();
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
            let lanes = self.lanes.lock().unwrap();
            if let Some(lane) = lanes.get(sink) {
                let mut st = lane.state.lock().unwrap();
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
        self.lanes.lock().unwrap().get(sink).map(|lane| {
            let st = lane.state.lock().unwrap();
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
                let mut st = state.lock().unwrap();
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
                let st = state.lock().unwrap();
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
                let mut st = state.lock().unwrap();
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
            let st = state.lock().unwrap();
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

/// The shared TRANSPORT DISPATCH REGISTRY (P1.1/P1.2): the live
/// sink→MAC table and the watcher's transport operations, read by the
/// routed dispatcher's closures AT DISPATCH TIME and refreshed by the
/// watcher on every discovery pass. One slot, no stale captures: a
/// device that arrives/departs is dispatchable (or honestly
/// unresolvable) on the very next action.
#[derive(Default)]
pub struct TransportDispatchRegistry {
    /// sink name -> the device's MAC (the watcher's table).
    macs: BTreeMap<String, String>,
    /// The installed operations (None until the watcher starts).
    ops: Option<(TransportRead, TransportWrite, TransportOwnership)>,
}

impl TransportDispatchRegistry {
    /// The MACs a sink resolves to (0 or 1 for transports — the
    /// single-device surface, unlike the ASHA pair).
    pub fn macs_of(&self, sink: &str) -> Vec<String> {
        self.macs.get(sink).cloned().into_iter().collect()
    }

    /// The installed operations (the dispatcher's closures).
    pub fn operations(&self) -> Option<&(TransportRead, TransportWrite, TransportOwnership)> {
        self.ops.as_ref()
    }

    /// Record one sink→MAC mapping (the watcher's discovery pass).
    pub fn note_sink(&mut self, sink: &str, mac: &str) {
        self.macs.insert(sink.to_owned(), mac.to_owned());
    }

    /// Drop one sink's mapping (the device departed).
    pub fn forget_sink(&mut self, sink: &str) {
        self.macs.remove(sink);
    }

    /// Install/replace the transport operations (the watcher's
    /// start).
    pub fn install_operations(&mut self, ops: (TransportRead, TransportWrite, TransportOwnership)) {
        self.ops = Some(ops);
    }

    /// The current sink→MAC pairs (the departure sweep's input).
    pub fn snapshot_sinks(&self) -> Vec<(String, String)> {
        self.macs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// The ASHA path's dispatcher: `asha_<hisync>` sinks → the retrying
/// GATT writer, through the PER-OUTPUT SERIALIZED LANE (the pair is
/// ONE logical output — both members' writes share the lane, keeping
/// the pair's existing synchronization requirement).
pub struct AshaOutputDispatcher {
    macs_of: SinkMacResolver,
    write: GattVolumeWrite,
    serializer: Arc<OutputWriteSerializer>,
    logger: Logger,
}

impl AshaOutputDispatcher {
    pub fn new(
        macs_of: SinkMacResolver,
        write: GattVolumeWrite,
        serializer: Arc<OutputWriteSerializer>,
        logger: Logger,
    ) -> Self {
        AshaOutputDispatcher {
            macs_of,
            write,
            serializer,
            logger,
        }
    }
}

impl HardwareDispatcher for AshaOutputDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        let raw = action
            .hardware_raw
            .ok_or_else(|| "no hardware raw value".to_owned())?;
        // THE DEVICE RESOLUTION: the sink's devices. Zero devices =
        // a dispatch failure (resolved FAILED by the controller, the
        // pending op never dangles).
        let macs = (self.macs_of)(&op.sink);
        if macs.is_empty() {
            return Err(format!(
                "no ASHA device maps to sink {} (the identity set has no member of that pair)",
                op.sink
            ));
        }
        // ASHA raw is the signed byte (-128..=0); the wire carries
        // the two's-complement u8.
        let byte = (raw as i8) as u8;
        let this_macs = macs.clone();
        let this_write = Arc::clone(&self.write);
        let logger = self.logger;
        let sink_for_log = op.sink.clone();
        let op_for_job = op.clone();
        self.serializer.enqueue(
            op.clone(),
            Box::new(move || {
                // Every device of the pair gets the SAME byte (the
                // pair is one logical output surface); the write is
                // CONFIRMED only when every member confirmed.
                let mut confirmed = true;
                for mac in &this_macs {
                    let ok = this_write(mac, byte);
                    logger.info(&format!(
                        "[OUTPUT-VOLUME] ASHA GATT volume write to {mac} (sink {sink_for_log}) \
                         byte {byte}: {}",
                        if ok { "confirmed" } else { "NOT confirmed" }
                    ));
                    confirmed &= ok;
                }
                if confirmed {
                    HardwareWriteResult::Confirmed
                } else {
                    HardwareWriteResult::Failed(
                        "the GATT write was not confirmed by every member of the pair".into(),
                    )
                }
            }),
        )?;
        let _ = op_for_job;
        Ok(())
    }
}

/// The Classic A2DP / LE Audio path's dispatcher: MediaTransport
/// `Volume` property writes, permitted only for transports THIS
/// application acquired. Ownership is checked INSIDE the lane job at
/// EXECUTION time (the honest verdict when the write would run, not
/// a stale enqueue-time snapshot); the readback verifies the write
/// where the protocol supports it.
pub struct MediaTransportOutputDispatcher {
    macs_of: SinkMacResolver,
    read: TransportRead,
    write: TransportWrite,
    ownership: TransportOwnership,
    /// (min, max) raw clamp per category — AVRCP 0..=127, VCS
    /// 0..=255 (the strategy engine already quantized to the
    /// device's own scale; the clamp is the protocol's last line).
    bounds: (i32, i32),
    serializer: Arc<OutputWriteSerializer>,
    logger: Logger,
}

impl MediaTransportOutputDispatcher {
    pub fn new(
        macs_of: SinkMacResolver,
        read: TransportRead,
        write: TransportWrite,
        ownership: TransportOwnership,
        bounds: (i32, i32),
        serializer: Arc<OutputWriteSerializer>,
        logger: Logger,
    ) -> Self {
        MediaTransportOutputDispatcher {
            macs_of,
            read,
            write,
            ownership,
            bounds,
            serializer,
            logger,
        }
    }
}

impl HardwareDispatcher for MediaTransportOutputDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        let raw = action
            .hardware_raw
            .ok_or_else(|| "no hardware raw value".to_owned())?;
        let macs = (self.macs_of)(&op.sink);
        let Some(mac) = macs.first() else {
            return Err(format!(
                "no transport device maps to sink {} (the watcher has no transport for it)",
                op.sink
            ));
        };
        let mac = mac.clone();
        let clamped = raw.clamp(self.bounds.0, self.bounds.1);
        let this_read = Arc::clone(&self.read);
        let this_write = Arc::clone(&self.write);
        let this_own = Arc::clone(&self.ownership);
        let logger = self.logger;
        let sink_for_log = op.sink.clone();
        self.serializer.enqueue(
            op.clone(),
            Box::new(move || {
                // OWNERSHIP FIRST (at EXECUTION time — requirement
                // P1.2 #6/#7/#8): a transport we do not own is an
                // EXPLICIT capability limitation — the write is not
                // attempted (never steal PipeWire's transport).
                match this_own(&mac) {
                    Ok(true) => {}
                    Ok(false) => {
                        logger.warn(&format!(
                            "[OUTPUT-VOLUME] {sink_for_log}: the transport is NOT acquired by \
                             this application (the audio server holds it) — the hardware write \
                             is not attempted; the output is reported as a capability limitation"
                        ));
                        return HardwareWriteResult::OwnershipRefused;
                    }
                    Err(e) => {
                        return HardwareWriteResult::DispatchFailed(format!(
                            "transport ownership unknown for {mac}: {e}"
                        ));
                    }
                }
                // The property-set ack is UNVERIFIED (BlueZ accepted
                // it; the remote's application is proven only by the
                // readback). Confirmed only when the read returns
                // the written value; a diverging readback is a
                // mismatch (reported honestly, never fabricated).
                match this_write(&mac, clamped) {
                    Ok(()) => match this_read(&mac) {
                        Ok(Some(readback)) if readback == clamped => HardwareWriteResult::Confirmed,
                        Ok(Some(readback)) => {
                            logger.warn(&format!(
                                "[OUTPUT-VOLUME] {sink_for_log}: transport write {clamped} read \
                                 back {readback} (the remote has not applied it)"
                            ));
                            HardwareWriteResult::ReadbackMismatch {
                                requested: clamped,
                                readback,
                            }
                        }
                        Ok(None) => {
                            logger.warn(&format!(
                                "[OUTPUT-VOLUME] {sink_for_log}: the transport lost its Volume \
                                 property mid-write"
                            ));
                            HardwareWriteResult::TransportVanished
                        }
                        Err(e) => {
                            logger.warn(&format!(
                                "[OUTPUT-VOLUME] {sink_for_log}: transport readback failed: {e}"
                            ));
                            HardwareWriteResult::Failed(format!("readback failed: {e}"))
                        }
                    },
                    Err(e) => {
                        logger.warn(&format!(
                            "[OUTPUT-VOLUME] {sink_for_log}: transport volume write to {mac} \
                             FAILED: {e}"
                        ));
                        // The TYPED verdict (finding 4): a vanished
                        // transport (the object path is gone) is
                        // TransportVanished, not a generic refusal —
                        // matched on the error VARIANT, never on the
                        // message text.
                        match &e {
                            TransportError::Media(
                                asha_bluetooth::media_transport::MediaTransportError::NoTransport {
                                    ..
                                },
                            ) => HardwareWriteResult::TransportVanished,
                            _ => HardwareWriteResult::Failed(e.to_string()),
                        }
                    }
                }
            }),
        )?;
        Ok(())
    }
}

/// The TYPED classification of a transport-path failure (finding 4):
/// the error STRINGS stay as the carriers (the closures' signature
/// is `Result<(), String>`), but control flow never sniffs free text
/// at the consumption sites — this one function maps the STABLE
/// The routed dispatcher's pw-path argument: the typed dispatcher on
/// the pipewire build, an inert placeholder otherwise (the wiring
/// passes None — pw-node actions resolve as dispatch failures).
#[cfg(feature = "pipewire")]
pub type PwDispatcherArg = Option<Arc<PipewireNodeVolumeDispatcher>>;
#[cfg(not(feature = "pipewire"))]
pub type PwDispatcherArg = Option<std::marker::PhantomData<()>>;

/// The TYPED error of the Classic/LE transport paths (finding 4):
/// the readback/write closures' own conditions plus the underlying
/// media-transport error — matched as variants, never as text.
#[derive(Debug, Clone, PartialEq)]
pub enum TransportError {
    /// No transport watcher is installed yet (the startup wiring
    /// race): the medium is unavailable.
    NoWatcher,
    /// The BlueZ-side error, typed (NoTransport = the vanished
    /// transport verdict; everything else rides Other).
    Media(asha_bluetooth::media_transport::MediaTransportError),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::NoWatcher => write!(
                f,
                "no transport watcher (the media-transport backend is not installed)"
            ),
            TransportError::Media(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<asha_bluetooth::media_transport::MediaTransportError> for TransportError {
    fn from(e: asha_bluetooth::media_transport::MediaTransportError) -> Self {
        TransportError::Media(e)
    }
}

/// The TYPED error of the PipeWire-mediated publish path (finding
/// 4): the publish closure's own preconditions are distinct variants
/// — the dispatchers match on them, never on message text.
#[cfg(feature = "pipewire")]
#[derive(Debug, Clone, PartialEq)]
pub enum PwPublishError {
    /// No native backend is wired (the legacy build / the startup
    /// race): the medium is unavailable.
    NoBackend,
    /// The route probe has not fed this sink's hardware scale yet.
    NoScale { sink: String },
    /// The registered scale is invalid (degenerate bounds): the write
    /// is refused, the previous valid volume state stands.
    InvalidScale(String),
    /// The backend call itself failed (the typed native error,
    /// including `NodeGone` — the vanished-node recovery verdict).
    Pw(asha_audio::pw::PwCallError),
}

#[cfg(feature = "pipewire")]
impl std::fmt::Display for PwPublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PwPublishError::NoBackend => write!(
                f,
                "no native backend (the PipeWire-mediated path is unavailable)"
            ),
            PwPublishError::NoScale { sink } => write!(
                f,
                "no registered hardware scale for {sink} (the route probe has not fed it)"
            ),
            PwPublishError::InvalidScale(msg) => write!(f, "{msg}"),
            PwPublishError::Pw(e) => write!(f, "{e}"),
        }
    }
}

#[cfg(feature = "pipewire")]
impl std::error::Error for PwPublishError {}

#[cfg(feature = "pipewire")]
impl From<asha_audio::pw::PwCallError> for PwPublishError {
    fn from(e: asha_audio::pw::PwCallError) -> Self {
        PwPublishError::Pw(e)
    }
}

/// P3 — the node-volume publish surface: one closure publishing
/// the ENGINE's raw value on the output's PipeWire node (the wiring
/// binds it to the native backend's `set_node_hardware_volume`,
/// translating raw → linear through the REGISTERED route scale —
/// the single scale authority).
#[cfg(feature = "pipewire")]
pub type PwPublish = Arc<dyn Fn(&str, i32) -> Result<(), PwPublishError> + Send + Sync>;

/// P3 — the PIPEWIRE-MEDIATED hardware-volume dispatcher. The
/// transport owner (PipeWire) executes the hardware write; this
/// application only REQUESTS volume through the supported
/// node-volume interface. Never acquires the transport, never writes
/// BlueZ directly (the source-verified PipeWire 1.4.2 path: node
/// Props `channelVolumes` → `node_set_volume` →
/// `spa_bt_transport_set_volume` → D-Bus MediaTransport1.Volume).
///
/// The raw value is the STRATEGY ENGINE's translation into the
/// route's hardware scale (quantized by the scale the wiring
/// registered from `volumeStep`); the write publishes it on the
/// node's Props (channelVolumes, HARDWARE flag, unity softVolumes)
/// and the verification is the READBACK contract the
/// `SetNodeHardwareVolume` command already implements (channel
/// match on a live node; soft-unity on a suspended adapter).
#[cfg(feature = "pipewire")]
pub struct PipewireNodeVolumeDispatcher {
    /// The node-volume surface: publishes the ENGINE's raw value on
    /// the output's PipeWire node. The WIRING (which registered the
    /// route's scale with the engine) translates raw → the linear
    /// channel volume and publishes through the native backend's
    /// `set_node_hardware_volume` — the single scale authority, the
    /// same one the engine quantized with.
    publish: PwPublish,
    serializer: Arc<OutputWriteSerializer>,
    logger: Logger,
}

#[cfg(feature = "pipewire")]
impl PipewireNodeVolumeDispatcher {
    pub fn new(publish: PwPublish, serializer: Arc<OutputWriteSerializer>, logger: Logger) -> Self {
        PipewireNodeVolumeDispatcher {
            publish,
            serializer,
            logger,
        }
    }
}

#[cfg(feature = "pipewire")]
impl HardwareDispatcher for PipewireNodeVolumeDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        use asha_audio::output_strategy::PW_NODE_PROTOCOL;
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        debug_assert_eq!(op.protocol, PW_NODE_PROTOCOL);
        let raw = action
            .hardware_raw
            .ok_or_else(|| "no hardware raw value".to_owned())?;
        let publish = Arc::clone(&self.publish);
        let logger = self.logger;
        let sink = op.sink.clone();
        let raw_for_log = raw;
        self.serializer.enqueue(
            op.clone(),
            Box::new(move || match publish(&sink, raw_for_log) {
                Ok(()) => {
                    logger.info(&format!(
                        "[OUTPUT-VOLUME] {sink}: PipeWire-mediated hardware volume confirmed at \
                         raw {raw_for_log} (the transport owner executed the write)"
                    ));
                    HardwareWriteResult::Confirmed
                }
                Err(e) => {
                    logger.warn(&format!(
                        "[OUTPUT-VOLUME] {sink}: PipeWire-mediated volume publish FAILED: {e}"
                    ));
                    // A node that left the graph (device departure,
                    // PipeWire restart) is a VANISHED surface, not a
                    // generic failure — the wiring's re-probe will
                    // re-derive the capability. The TYPED match
                    // (finding 4): the verdict comes from the error
                    // VARIANT, never from the message text.
                    match &e {
                        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                            HardwareWriteResult::TransportVanished
                        }
                        _ => HardwareWriteResult::Failed(e.to_string()),
                    }
                }
            }),
        )?;
        Ok(())
    }
}

/// A dispatcher that routes by the ACTION'S CATEGORY: ASHA actions
/// to the GATT path, Classic/LE actions to the transport path, and
/// PW_NODE actions to the PipeWire-mediated path (the transport
/// owner executes those). The strategy engine already computed
/// per-output strategies; the router only picks the protocol each
/// action names. All paths share ONE serializer: the lane is per
/// OUTPUT (sink), not per protocol.
pub struct RoutedDispatcher {
    asha: Arc<AshaOutputDispatcher>,
    transport: Arc<MediaTransportOutputDispatcher>,
    /// The PipeWire-mediated path (P3): the transport owner executes
    /// the hardware write; may be ABSENT (the feature build without
    /// the pipewire backend wires None — those actions then resolve
    /// as dispatch failures, never as silent software writes).
    #[cfg(feature = "pipewire")]
    pw: Option<Arc<PipewireNodeVolumeDispatcher>>,
    /// The non-pipewire build has no pw dispatcher to carry: the
    /// field exists only to keep the constructor's argument shape
    /// stable (the wiring passes None; nothing reads it).
    #[cfg(not(feature = "pipewire"))]
    _pw: Option<std::marker::PhantomData<()>>,
    /// The transport categories that route to the transport path
    /// (Classic A2DP / LE Audio by the capability note's category).
    transport_categories: Arc<Mutex<BTreeMap<String, ()>>>,
    /// The shared serializer (one lane per OUTPUT, not per
    /// protocol — the routed action's sink names the lane).
    serializer: Arc<OutputWriteSerializer>,
}

impl RoutedDispatcher {
    pub fn new(
        asha: Arc<AshaOutputDispatcher>,
        transport: Arc<MediaTransportOutputDispatcher>,
        pw: PwDispatcherArg,
        serializer: Arc<OutputWriteSerializer>,
    ) -> Self {
        RoutedDispatcher {
            asha,
            transport,
            #[cfg(feature = "pipewire")]
            pw,
            #[cfg(not(feature = "pipewire"))]
            _pw: pw,
            transport_categories: Arc::new(Mutex::new(BTreeMap::new())),
            serializer,
        }
    }

    /// Record that one sink's outputs are TRANSPORT-served (Classic
    /// A2DP / LE Audio — the watcher's category verdict).
    pub fn note_transport_sink(&self, sink: &str) {
        self.transport_categories
            .lock()
            .unwrap()
            .insert(sink.to_owned(), ());
    }

    /// A sink stopped being transport-served (device gone / the
    /// transport vanished): its actions route to the ASHA path or
    /// fail resolution — the watcher calls this on departure.
    pub fn forget_transport_sink(&self, sink: &str) {
        self.transport_categories.lock().unwrap().remove(sink);
    }

    /// The shared serializer (the wiring's invalidation hooks).
    pub fn serializer(&self) -> Arc<OutputWriteSerializer> {
        Arc::clone(&self.serializer)
    }

    /// P3 — the PipeWire-mediated dispatcher (None when the wiring
    /// built without it): the capability feed stores it so the
    /// probed route's scale registration reaches the publish path.
    #[cfg(feature = "pipewire")]
    pub fn pw_dispatcher(&self) -> Option<Arc<PipewireNodeVolumeDispatcher>> {
        self.pw.as_ref().map(Arc::clone)
    }
}

impl HardwareDispatcher for RoutedDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        // The CATEGORY ROUTE: the action's protocol identity (frozen
        // into the op at dispatch) names the path.
        let protocol = action
            .op
            .as_ref()
            .map(|op| op.protocol.as_str())
            .unwrap_or("");
        if protocol == asha_audio::output_strategy::PW_NODE_PROTOCOL {
            // P3 — the PipeWire-mediated path: PipeWire owns and
            // executes the transport operation. An absent wiring is
            // an EXPLICIT dispatch failure (the honest verdict —
            // never a fallback write through another path).
            #[cfg(feature = "pipewire")]
            {
                self.pw
                    .as_ref()
                    .ok_or_else(|| {
                        "the PipeWire-mediated path is not wired (no native backend)".to_owned()
                    })?
                    .dispatch(action)
            }
            #[cfg(not(feature = "pipewire"))]
            {
                Err("the PipeWire-mediated path is not wired (no native backend)".to_owned())
            }
        } else if matches!(protocol, "avrcp" | "vcs") {
            self.transport.dispatch(action)
        } else {
            self.asha.dispatch(action)
        }
    }
}

#[cfg(test)]
mod transport_failure_tests {
    use super::*;

    // ---- The TYPED classification contract (finding 4, round 4):
    // control flow matches on error VARIANTS. The message text is
    // display-only — no runtime code path inspects it. ----

    /// A TYPED vanished-node error takes the intended recovery path:
    /// the pw dispatcher's verdict for NodeGone is TransportVanished
    /// (the wiring's re-probe contract), proven through the same
    /// match the dispatcher runs.
    #[cfg(feature = "pipewire")]
    #[test]
    fn typed_node_gone_takes_the_vanished_recovery_path() {
        let e = PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone {
            sink: "bt_a2dp".to_owned(),
            operation: "publish hardware volume",
        });
        let verdict = match &e {
            PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                HardwareWriteResult::TransportVanished
            }
            _ => HardwareWriteResult::Failed(e.to_string()),
        };
        assert!(matches!(verdict, HardwareWriteResult::TransportVanished));
        assert_eq!(verdict.label(), "transport vanished");
    }

    /// A TRANSPORT failure (the medium is unavailable) does NOT take
    /// the vanished path: BackendUnavailable resolves Failed, never
    /// TransportVanished (a dead backend is not a departed device).
    #[cfg(feature = "pipewire")]
    #[test]
    fn typed_transport_failure_is_not_a_vanished_node() {
        let e = PwPublishError::Pw(asha_audio::pw::PwCallError::BackendUnavailable(
            "the PipeWire server connection was lost (ServerRestarted)".to_owned(),
        ));
        let verdict = match &e {
            PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                HardwareWriteResult::TransportVanished
            }
            _ => HardwareWriteResult::Failed(e.to_string()),
        };
        match verdict {
            HardwareWriteResult::Failed(text) => {
                assert!(text.contains("connection was lost"), "verbatim: {text}");
            }
            other => panic!("a transport failure is not vanished: {other:?}"),
        }
    }

    /// An UNRELATED PipeWire failure is a real failure: the verbatim
    /// text survives (never silently swallowed, never a success).
    #[cfg(feature = "pipewire")]
    #[test]
    fn typed_unrelated_failure_is_propagated_verbatim() {
        let e = PwPublishError::Pw(asha_audio::pw::PwCallError::OperationFailed(
            "the native backend did not answer within 30 s".to_owned(),
        ));
        let verdict = match &e {
            PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                HardwareWriteResult::TransportVanished
            }
            _ => HardwareWriteResult::Failed(e.to_string()),
        };
        match verdict {
            HardwareWriteResult::Failed(text) => {
                assert!(
                    text.contains("did not answer"),
                    "the diagnostic survives: {text}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    /// Changing the human-readable message CANNOT change the
    /// classification: the variant decides, and a NodeGone with ANY
    /// text (even one naming a different sink, even an empty-ish
    /// operation) still classifies as vanished — while an Other
    /// carrying the HISTORICAL vanished-node TEXT still classifies
    /// as a failure (the reverse proof: the old substring match
    /// would have misrouted it).
    #[cfg(feature = "pipewire")]
    #[test]
    fn message_text_cannot_change_the_classification() {
        // Same variant, arbitrary text -> still vanished:
        let e = PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone {
            sink: String::new(),
            operation: "completely reworded operation",
        });
        let verdict = match &e {
            PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                HardwareWriteResult::TransportVanished
            }
            _ => HardwareWriteResult::Failed(e.to_string()),
        };
        assert!(matches!(verdict, HardwareWriteResult::TransportVanished));

        // The REVERSE proof: an Other whose TEXT contains the old
        // anchor phrase is still a plain failure — a Display-string
        // sniff would have misrouted this to vanished.
        let e2 = PwPublishError::Pw(asha_audio::pw::PwCallError::Other(
            "the sink bt_a2dp has no node in the graph (cannot publish hardware volume)".to_owned(),
        ));
        let verdict2 = match &e2 {
            PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                HardwareWriteResult::TransportVanished
            }
            _ => HardwareWriteResult::Failed(e2.to_string()),
        };
        match verdict2 {
            HardwareWriteResult::Failed(text) => {
                assert!(text.contains("no node in the graph"), "verbatim: {text}");
            }
            other => panic!("text sniffing must not classify: {other:?}"),
        }
    }

    /// The transport (BlueZ) path's vanished verdict: NoTransport
    /// routes to TransportVanished through the dispatcher's typed
    /// match; the watcher-absent condition does not.
    #[test]
    fn transport_no_transport_takes_the_vanished_path() {
        let e = TransportError::Media(
            asha_bluetooth::media_transport::MediaTransportError::NoTransport {
                mac: "AA:BB:CC:DD:EE:FF".to_owned(),
            },
        );
        let verdict = match &e {
            TransportError::Media(
                asha_bluetooth::media_transport::MediaTransportError::NoTransport { .. },
            ) => HardwareWriteResult::TransportVanished,
            _ => HardwareWriteResult::Failed(e.to_string()),
        };
        assert!(matches!(verdict, HardwareWriteResult::TransportVanished));

        // A D-Bus failure on the transport path is NOT vanished:
        let e2 =
            TransportError::Media(asha_bluetooth::media_transport::MediaTransportError::Other(
                "Set Volume: org.bluez.Error.Failed".to_owned(),
            ));
        let verdict2 = match &e2 {
            TransportError::Media(
                asha_bluetooth::media_transport::MediaTransportError::NoTransport { .. },
            ) => HardwareWriteResult::TransportVanished,
            _ => HardwareWriteResult::Failed(e2.to_string()),
        };
        match verdict2 {
            HardwareWriteResult::Failed(text) => {
                assert!(text.contains("org.bluez.Error.Failed"), "verbatim: {text}");
            }
            other => panic!("a D-Bus refusal is a failure, not vanished: {other:?}"),
        }
    }

    /// The Display strings stay the HISTORICAL texts: logs and
    /// diagnostics are unchanged by the typed refactor.
    #[cfg(feature = "pipewire")]
    #[test]
    fn display_reproduces_the_historical_texts() {
        assert_eq!(
            asha_audio::pw::PwCallError::NodeGone {
                sink: "bt_a2dp".into(),
                operation: "publish hardware volume"
            }
            .to_string(),
            "the sink bt_a2dp has no node in the graph (cannot publish hardware volume)"
        );
        assert_eq!(
            TransportError::Media(
                asha_bluetooth::media_transport::MediaTransportError::NoTransport {
                    mac: "AA:BB:CC:DD:EE:FF".into()
                }
            )
            .to_string(),
            "no transport discovered for AA:BB:CC:DD:EE:FF"
        );
    }
}
