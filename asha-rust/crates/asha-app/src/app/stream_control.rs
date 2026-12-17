// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA stream-control engine.
//!
//! The engine decides WHEN to hold, stop, start and release; the
//! Forwarding gate (.2) owns HOW an acknowledged request reaches the
//! Sink. The GATT Start/Stop writes go through the ONE Bluetooth
//! Manager (the [`AshaWriter`] boundary); the connected-device view
//! Comes from the coordinator's authoritative state
//! ([`ConnectedDevices`]).
//!
//! The recovery sequence (request_stream_recovery), exactly as the
//! Python engine:
//!
//! 1. capture the current readiness generation;
//! 2. request an acknowledged forwarding HOLD (every hold starts a new
//!    epoch; ON_HOLD_FAILURE=abort abandons the recovery and reports
//!    it, proceed continues without the gate);
//! 3. stop the affected ASHA stream (the existing Stop dispatch per
//!    connected device, under its retry policy);
//! 4. start the affected ASHA stream (the sink's native RESTART +
//!    event readiness when supported, else the Start dispatch per
//!    device);
//! 5. wait for every targeted Start to receive its response;
//! 6. wait for the correct STREAMING readiness generation (an event
//!    with a generation strictly newer than the hold baseline);
//! 7. release forwarding ONLY if the recovery epoch is still current.
//!
//! Invariants enforced here:
//! * no release after a failed Start;
//! * no release for a stale recovery generation (a newer hold, a real
//!   pause, a newer request or shutdown owns the gate decision from
//!   there);
//! * no release because an UNRELATED device became ready (readiness
//!   must beat the hold's baseline generation, and every targeted
//!   start must be confirmed);
//! * recovery operations never interleave (one worker, one job);
//! * a gate left held by a failure is reported, never silently kept.
//!
//! Triggers (independently configurable, defaults unchanged):
//! * ASHA_CONTROL.RESTART_AFTER_STOP — recovery after an acknowledged
//!   aSHA STOP;
//! * ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED — recovery after a
//!   genuine STREAMING → PAUSED transition.
use asha_core::poison::PoisonPolicy;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::app::combined_output::{self, CombinedOutputBarrier};
use crate::app::forwarding::{ForwardingGate, ReadyOutcome, RestartMode};
use crate::logging::Logger;

mod worker;

// ---------------------------------------------------------------------------
// Retry policies (RETRY.START_* / RETRY.STOP_* / RETRY.VOLUME_*)
// ---------------------------------------------------------------------------

/// One operation's retry budget. Counting contract (defaults.py,
/// Honoured verbatim): the initial attempt is NOT a retry;
/// Enabled + max_retries = N → one initial attempt plus at most N
/// Additional; unlimited → additional attempts not numerically capped
/// While the operation stays valid; disabled → the initial attempt
/// Only.
#[derive(Debug, Clone)]
pub struct OperationRetryPolicy {
    pub enabled: bool,
    pub max_retries: Option<u64>,
    pub unlimited: bool,
    pub delay_s: f64,
    /// 'retry' or 'never': whether an UNCERTAIN outcome is retried.
    pub on_uncertain: String,
}

impl OperationRetryPolicy {
    /// Build one policy from the resolver. `prefix` is the registered
    /// Policy family (`RETRY.START` / `RETRY.STOP`); each field key is
    /// The REGISTERED id (`RETRY.START_ENABLED`, `RETRY.STOP_MAX_RETRIES`,
    /// …). The keymap layer accepts the canonical hierarchical
    /// Spellings (`ASHA.STREAM.RECOVERY.*`) and every ENV/CLI spelling
    /// Through the same lookup.
    ///
    /// The earlier dotted construction (`format!("{prefix}.ENABLED")`
    /// → `RETRY.START.ENABLED`) matched NO registered spelling: the
    /// File tier and the registry defaults never resolved, so
    /// MAX_RETRIES silently fell back to 0 (retries disabled) instead
    /// Of the registered 3.
    pub fn from_resolver(resolver: &asha_config::ConfigResolver, prefix: &str) -> Self {
        use asha_config::TypeHint;
        let key = |suffix: &str| format!("{prefix}_{suffix}");
        // Coercion failures fall back to the REGISTERED default (never
        // A consumer-side literal): an invalid file/ENV/CLI value keeps
        // The registry's pinned value, exactly like the resolver's own
        // Default tier.
        let get = |k: String, hint: TypeHint| {
            let registered = resolver.registry().default_of(&k).cloned();
            resolver.get(&k, hint, registered, None, None)
        };
        let unlimited = get(key("UNLIMITED"), TypeHint::Bool)
            .as_bool()
            .unwrap_or(false);
        let max_retries = get(key("MAX_RETRIES"), TypeHint::Int).as_i64();
        Self {
            enabled: get(key("ENABLED"), TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
            max_retries: if unlimited {
                None
            } else {
                Some(max_retries.unwrap_or(0).max(0) as u64)
            },
            unlimited,
            // The retry pacing wait: DELAYS.OFF forces 0 s (the
            // RETRY.* prefixes — START/STOP/VOLUME — are all on the
            // Forced list). The registered default (0.5 s) is the
            // Coercion-failure fallback, read from the registry rather
            // Than duplicated here.
            delay_s: crate::delays::seconds(
                resolver,
                &key("DELAY_S"),
                resolver
                    .registry()
                    .default_of(&key("DELAY_S"))
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.5),
            ),
            on_uncertain: get(key("ON_UNCERTAIN"), TypeHint::Str)
                .as_str()
                .unwrap_or("never")
                .to_string(),
        }
    }

    /// The budget as (initial attempt, additional attempts).
    fn budget(&self) -> (bool, Option<u64>) {
        if !self.enabled {
            return (true, Some(0));
        }
        if self.unlimited {
            return (true, None);
        }
        (true, self.max_retries)
    }

    fn retries_uncertain(&self) -> bool {
        self.enabled && self.on_uncertain == "retry"
    }
}

/// The final outcome of one commanded operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalOutcome {
    Confirmed,
    Failed,
    Uncertain,
    Cancelled,
}

/// The result of one backend write attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteResult {
    Confirmed,
    Failed(String),
    Uncertain(String),
}

/// Executes one operation under a retry policy. `attempt` performs one
/// Backend write; `still_valid` is re-checked before EVERY additional
/// Attempt (an obsolete operation never issues another write) and the
/// Inter-attempt wait is interruptible by `stop_flag`. Returns
/// (outcome, attempts).
pub fn run_with_retry(
    policy: &OperationRetryPolicy,
    stop_flag: &AtomicBool,
    mut attempt: impl FnMut(u64) -> WriteResult,
    still_valid: impl Fn() -> bool,
) -> (FinalOutcome, u64) {
    let (initial, additional) = policy.budget();
    let mut attempts: u64 = 0;
    let mut outcome = FinalOutcome::Failed;
    if initial {
        attempts += 1;
        outcome = match attempt(1) {
            WriteResult::Confirmed => FinalOutcome::Confirmed,
            WriteResult::Failed(_) => FinalOutcome::Failed,
            WriteResult::Uncertain(_) => FinalOutcome::Uncertain,
        };
    }
    let mut used: u64 = 0;
    loop {
        if outcome == FinalOutcome::Confirmed {
            return (outcome, attempts);
        }
        if outcome == FinalOutcome::Uncertain && !policy.retries_uncertain() {
            return (outcome, attempts);
        }
        if !policy.enabled {
            return (outcome, attempts);
        }
        if let Some(cap) = additional {
            if used >= cap {
                return (outcome, attempts);
            }
        }
        if stop_flag.load(Ordering::SeqCst) || !still_valid() {
            return (FinalOutcome::Cancelled, attempts);
        }
        // Interruptible inter-attempt wait.
        let deadline = Instant::now() + Duration::from_secs_f64(policy.delay_s.max(0.001));
        while Instant::now() < deadline {
            if stop_flag.load(Ordering::SeqCst) || !still_valid() {
                return (FinalOutcome::Cancelled, attempts);
            }
            std::thread::sleep(Duration::from_millis(20).min(deadline - Instant::now()));
        }
        attempts += 1;
        used += 1;
        outcome = match attempt(attempts) {
            WriteResult::Confirmed => FinalOutcome::Confirmed,
            WriteResult::Failed(_) => FinalOutcome::Failed,
            WriteResult::Uncertain(_) => FinalOutcome::Uncertain,
        };
    }
}

// ---------------------------------------------------------------------------
// Engine settings (ASHA_CONTROL.*)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StreamControlSettings {
    pub enabled: bool,
    /// Recovery after an acknowledged ASHA STOP.
    pub restart_after_stop: bool,
    /// Recovery after a genuine STREAMING -> PAUSED transition.
    pub restart_on_streaming_to_paused: bool,
    pub stop_min_pause_seconds: f64,
    /// The sink-side pause-hold window (ASHA.SILENCE_HOLD_SECONDS,
    ///): the pause-driven stop is CLAMPED to never fire before
    /// The sink's hold expires — an out-of-band stop earlier would
    /// Kill the hold's stream while the sink still believes it is
    /// Streaming (the field report: the manager's 5 s stop
    /// Tore down a 30 s hold's stream, and the resume then skipped
    /// The ACP Start — nothing streamed again).
    pub silence_hold_seconds: f64,
    /// ASHA.SILENCE_FOREVER: the sink never stops on a pause — the
    /// Manager's pause-driven stop must not dispatch at all.
    pub silence_forever: bool,
    /// ASHA_CONTROL.STOP_FLAG_REARM ('per-pause-episode', the
    /// Registered default; or 'once-per-session'): the lifecycle of
    /// The deferred-stop desire.
    pub stop_flag_rearm: String,
    /// The effective pause-stop window: `f64::INFINITY` under
    /// Silence_forever, else max(STOP_MIN_PAUSE_SECONDS,
    /// SILENCE_HOLD_SECONDS). Computed once here so every use site
    /// (arming, the deferred wait) agrees.
    pub effective_stop_min_pause_seconds: f64,
    pub opcode_start: i64,
    pub opcode_stop: i64,
    pub codec: i64,
    pub audio_type: i64,
    /// The configured volume string, decoded under `volume_base` at
    /// Payload time — Python's `int(volume, volume_base)`; the registry
    /// Default is "0x00" (base 16 → byte 0).
    pub volume: String,
    pub volume_base: i64,
    pub other_state: String,
    pub write_timeout: f64,
    pub start_dispatch_enabled: bool,
    pub stop_dispatch_enabled: bool,
    pub auto_recover: bool,
    pub auto_recover_delay: f64,
    pub auto_recover_max_attempts: i64,
}

impl Default for StreamControlSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            restart_after_stop: false,
            restart_on_streaming_to_paused: false,
            stop_min_pause_seconds: 0.5,
            silence_hold_seconds: 0.0,
            silence_forever: false,
            stop_flag_rearm: "per-pause-episode".to_string(),
            effective_stop_min_pause_seconds: 0.5,
            // The registry defaults (ASHA_CONTROL.*): Start 1, Stop 2,
            // Codec G.722-16kHz 1, audiotype 3, volume "0x00" decoded
            // Under base 16 (Python: int("0x00", 16) = 0), 10 s write
            // Timeout.
            opcode_start: 1,
            opcode_stop: 2,
            codec: 1,
            audio_type: 3,
            volume: "0x00".into(),
            volume_base: 16,
            other_state: "auto".into(),
            write_timeout: 10.0,
            start_dispatch_enabled: true,
            stop_dispatch_enabled: true,
            auto_recover: true,
            auto_recover_delay: 2.0,
            auto_recover_max_attempts: 1,
        }
    }
}

impl StreamControlSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let get = |key: &str, hint: TypeHint| resolver.get(key, hint, None, None, None);
        let d = Self::default();
        Self {
            enabled: get("ASHA_CONTROL.ENABLED", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.enabled),
            restart_after_stop: get("ASHA_CONTROL.RESTART_AFTER_STOP", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.restart_after_stop),
            restart_on_streaming_to_paused: get(
                "ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED",
                TypeHint::Bool,
            )
            .as_bool()
            .unwrap_or(d.restart_on_streaming_to_paused),
            stop_min_pause_seconds: get("ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.stop_min_pause_seconds),
            silence_hold_seconds: get("ASHA.SILENCE_HOLD_SECONDS", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.silence_hold_seconds),
            silence_forever: get("ASHA.SILENCE_FOREVER", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.silence_forever),
            stop_flag_rearm: get("ASHA_CONTROL.STOP_FLAG_REARM", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.stop_flag_rearm)
                .to_string(),
            // The coordination: the manager's stop may never
            // Fire before the sink's own hold decision. Computed from
            // The two resolved values (never inline at the use sites:
            // The arming and the deferred wait must agree).
            effective_stop_min_pause_seconds: {
                let hold = get("ASHA.SILENCE_HOLD_SECONDS", TypeHint::Float)
                    .as_f64()
                    .unwrap_or(d.silence_hold_seconds);
                let forever = get("ASHA.SILENCE_FOREVER", TypeHint::Bool)
                    .as_bool()
                    .unwrap_or(false);
                let stop = get("ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS", TypeHint::Float)
                    .as_f64()
                    .unwrap_or(d.stop_min_pause_seconds);
                if forever {
                    f64::INFINITY
                } else {
                    stop.max(hold)
                }
            },
            opcode_start: get("ASHA_CONTROL.OPCODE_START", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.opcode_start),
            opcode_stop: get("ASHA_CONTROL.OPCODE_STOP", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.opcode_stop),
            codec: get("ASHA_CONTROL.CODEC", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.codec),
            audio_type: get("ASHA_CONTROL.AUDIO_TYPE", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.audio_type),
            volume: get("ASHA_CONTROL.VOLUME", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.volume)
                .to_string(),
            volume_base: get("ASHA_CONTROL.VOLUME_BASE", TypeHint::Int)
                .as_i64()
                .unwrap_or(d.volume_base),
            other_state: get("ASHA_CONTROL.OTHER_STATE", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.other_state)
                .to_string(),
            write_timeout: get("ASHA_CONTROL.WRITE_TIMEOUT", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.write_timeout),
            start_dispatch_enabled: get("ASHA_CONTROL.START_DISPATCH_ENABLED", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.start_dispatch_enabled),
            stop_dispatch_enabled: get("ASHA_CONTROL.STOP_DISPATCH_ENABLED", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.stop_dispatch_enabled),
            auto_recover: get("FORWARDING_HOLD.AUTO_RECOVER", TypeHint::Bool)
                .as_bool()
                .unwrap_or(d.auto_recover),
            auto_recover_delay: get("FORWARDING_HOLD.AUTO_RECOVER_DELAY", TypeHint::Float)
                .as_f64()
                .unwrap_or(d.auto_recover_delay),
            auto_recover_max_attempts: get(
                "FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS",
                TypeHint::Int,
            )
            .as_i64()
            .unwrap_or(d.auto_recover_max_attempts),
        }
    }

    /// The five protocol bytes of one Start command
    /// (`AshaControlSettings.start_payload`):
    /// `(opcode_start, codec, audio_type, int(volume, volume_base),
    /// Other_state)` — the volume byte is the configured string decoded
    /// Under the configured base (default `int("0x00", 16)` = 0), never
    /// A scaled value.
    pub fn start_payload(&self, other_state: u8) -> Vec<u8> {
        let volume = python_int(&self.volume, self.volume_base).unwrap_or(0);
        vec![
            self.opcode_start.clamp(0, 255) as u8,
            self.codec.clamp(0, 255) as u8,
            self.audio_type.clamp(0, 255) as u8,
            volume.clamp(0, 255) as u8,
            other_state,
        ]
    }

    /// The single protocol byte of one Stop command.
    pub fn stop_payload(&self) -> Vec<u8> {
        vec![self.opcode_stop.clamp(0, 255) as u8]
    }
}

/// Python's `int(s, base)`: surrounding whitespace, an optional sign,
/// A base-matching `0x`/`0o`/`0b` prefix and `_` separators are
/// Accepted; anything else fails (`None`). The payload caller clamps
/// The result into 0..=255 (the Python schema rejects undecodable
/// Strings at config-validation time).
pub fn python_int(s: &str, base: i64) -> Option<i64> {
    if !(2..=36).contains(&base) {
        return None;
    }
    let t: String = s.trim().chars().filter(|&c| c != '_').collect();
    let b = t.as_str();
    let (neg, b) = if let Some(r) = b.strip_prefix('-') {
        (true, r)
    } else {
        (false, b.strip_prefix('+').unwrap_or(b))
    };
    let b = if base == 16 {
        b.strip_prefix("0x")
            .or_else(|| b.strip_prefix("0X"))
            .unwrap_or(b)
    } else if base == 8 {
        b.strip_prefix("0o")
            .or_else(|| b.strip_prefix("0O"))
            .unwrap_or(b)
    } else if base == 2 {
        b.strip_prefix("0b")
            .or_else(|| b.strip_prefix("0B"))
            .unwrap_or(b)
    } else {
        b
    };
    if b.is_empty() {
        return None;
    }
    let v = i64::from_str_radix(b, base as u32).ok()?;
    Some(if neg { -v } else { v })
}

/// `AshaStreamController._other_state`: 'connected' forces 1,
/// 'not_connected' forces 0, and 'auto' derives 1 when at least one
/// OTHER device is currently connected.
pub fn derive_other_state(mode: &str, other_connected_devices: usize) -> u8 {
    match mode {
        "connected" => 1,
        "not_connected" => 0,
        _ => u8::from(other_connected_devices >= 1),
    }
}

// ---------------------------------------------------------------------------
// Engine boundaries
// ---------------------------------------------------------------------------

/// The GATT write boundary: implemented by the application over the
/// ONE Bluetooth manager (no second manager is ever created).
pub trait AshaWriter: Send + Sync {
    /// One AudioControlPoint write, with its own outcome contract.
    fn write_asha(&self, mac: &str, payload: &[u8], timeout: f64) -> WriteResult;
    /// The Otherstate byte for a device ('auto' derives it from the
    /// Current session; a number is used as-is).
    fn other_state_for(&self, mac: &str) -> u8;
}

/// The connected-device view (the coordinator's authoritative state).
pub trait ConnectedDevices: Send + Sync {
    fn list_connected(&self) -> Vec<(String, String)>;
    fn is_connected(&self, mac: &str) -> bool;
}

#[derive(Debug)]
enum Job {
    Recovery { generation: u64, source: String },
    StopAll { generation: u64 },
    StartAll { generation: u64 },
    DeferredStop { generation: u64 },
    AutoRecover { generation: u64, attempt: i64 },
}

struct EngineState {
    generation: u64,
    recovery_inflight: Option<u64>,
    desired: Option<&'static str>,
    observed: Option<&'static str>,
    first_streaming_seen: bool,
    deferred_stop: Option<u64>,
    pause_started_at: Option<Instant>,
    auto_attempts: i64,
    shutdown: bool,
    /// ASHA_CONTROL.STOP_FLAG_REARM='once-per-session' (asha_control
    ///.py:168/604-605/638): the deferred-stop desire fires at most
    /// ONCE per reader session — later pause episodes in the same
    /// Session never re-arm it. Reset together with the reader-session
    /// Baseline (`first_streaming_seen`).
    stop_flag_used: bool,
}

/// The stream-control engine: one worker thread, one job at a time
/// (recovery operations never interleave), generations for staleness.
pub struct StreamControlEngine {
    /// The combined-output barrier (the strict dual-output routing
    /// gate owner). Set after construction (wiring order); `None`
    /// means no routing barrier — the sink-side gate alone guards
    /// forwarding (the legacy behavior).
    routing_barrier: Mutex<Option<Arc<CombinedOutputBarrier>>>,
    pub settings: StreamControlSettings,
    stop_policy: OperationRetryPolicy,
    start_policy: OperationRetryPolicy,
    gate: Option<Arc<ForwardingGate>>,
    writer: Arc<dyn AshaWriter>,
    devices: Arc<dyn ConnectedDevices>,
    logger: Logger,
    state: Mutex<EngineState>,
    queue: Mutex<Vec<Job>>,
    cv: Condvar,
    stop_flag: Arc<AtomicBool>,
    /// The hold-wait condvar (Task 7): bound to `state`; the
    /// minimum-pause hold waits on it instead of a 20 ms poll, so a
    /// resume/shutdown wakes the holder THE MOMENT the state flips
    /// (the notify sites: the resume path, begin_shutdown, and the
    /// stop-flag rearm points below).
    hold_cv: Condvar,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl StreamControlEngine {
    pub fn new(
        settings: StreamControlSettings,
        resolver: &asha_config::ConfigResolver,
        gate: Option<Arc<ForwardingGate>>,
        writer: Arc<dyn AshaWriter>,
        devices: Arc<dyn ConnectedDevices>,
        logger: Logger,
    ) -> Arc<Self> {
        let engine = Arc::new(Self {
            routing_barrier: Mutex::new(None),
            stop_policy: OperationRetryPolicy::from_resolver(resolver, "RETRY.STOP"),
            start_policy: OperationRetryPolicy::from_resolver(resolver, "RETRY.START"),
            settings,
            gate,
            writer,
            devices,
            logger,
            state: Mutex::new(EngineState {
                generation: 0,
                recovery_inflight: None,
                desired: None,
                observed: None,
                first_streaming_seen: false,
                deferred_stop: None,
                pause_started_at: None,
                auto_attempts: 0,
                shutdown: false,
                stop_flag_used: false,
            }),
            queue: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            hold_cv: Condvar::new(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        });
        let weak = Arc::downgrade(&engine);
        let stop_flag = Arc::clone(&engine.stop_flag);
        let spawned = std::thread::Builder::new()
            .name("asha-stream-control".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::SeqCst) {
                    let engine = match weak.upgrade() {
                        Some(e) => e,
                        None => return,
                    };
                    let job = {
                        let mut queue = engine.queue.lock_recover();
                        loop {
                            if let Some(job) = queue.pop() {
                                break Some(job);
                            }
                            let (guard, timeout) = engine
                                .cv
                                .wait_timeout(queue, Duration::from_millis(200))
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            queue = guard;
                            if timeout.timed_out() && queue.is_empty() {
                                break None;
                            }
                        }
                    };
                    let Some(job) = job else { continue };
                    engine.run_job(job);
                }
            });
        match spawned {
            Ok(handle) => *engine.worker.lock_recover() = Some(handle),
            Err(e) => engine.logger.error(&format!(
                "[ASHA-CONTROL] could not spawn the stream-control worker: {e}"
            )),
        }
        engine
    }

    // -- public API --------------------------------------------------------

    /// Request the coordinated ASHA stream recovery. The generation is
    /// Captured HERE (step 1 of the sequence).
    pub fn request_stream_recovery(&self, source: &str) {
        let generation = {
            let mut st = self.state.lock_recover();
            if st.shutdown {
                return;
            }
            st.generation += 1;
            st.recovery_inflight = Some(st.generation);
            st.generation
        };
        self.logger.info(&format!(
            "[ASHA-CONTROL] stream recovery requested ({source}, generation {generation})"
        ));
        self.queue.lock_recover().push(Job::Recovery {
            generation,
            source: source.to_string(),
        });
        self.cv.notify_all();
    }

    /// One observed sink stream transition (the authoritative state
    /// Event — never parsed from log messages by the caller).
    pub fn on_stream_state(&self, new_state: &str) {
        let streaming = new_state == "STREAMING";
        let paused = new_state == "PAUSED";
        if !streaming && !paused {
            self.logger.debug(&format!(
                "[ASHA-CONTROL] ignored unknown stream state {new_state:?}"
            ));
            return;
        }
        let mut followups: Vec<Job> = Vec::new();
        {
            let mut st = self.state.lock_recover();
            let generation = st.generation;
            let previous = st.observed;
            st.observed = Some(if streaming { "STREAMING" } else { "PAUSED" });
            // A real playback transition ends any automatic-recovery
            // Episode: it re-decides everything.
            st.auto_attempts = 0;
            if streaming {
                // The pause ended before STOP_MIN_PAUSE_SECONDS
                // Elapsed: the deferred Stop is discarded and never
                // Sent (and its desired-action claim is released).
                if st.deferred_stop.take().is_some() {
                    st.desired = None;
                    st.pause_started_at = None;
                    self.logger.info(
                        "[ASHA-CONTROL] short pause (< STOP_MIN_PAUSE_SECONDS): stop not sent",
                    );
                    // Wake the minimum-pause hold (Task 7): the
                    // holder returns as soon as the lock releases.
                    self.hold_cv.notify_all();
                }
            }
            if st.shutdown || !self.settings.enabled {
                return;
            }
            if streaming && st.recovery_inflight == Some(st.generation) {
                // A recovery owns the start dispatch for the current
                // Generation: an observed STREAMING must not queue a
                // Duplicate Start on top of it. A real PAUSED report is
                // Never suppressed.
                self.logger.info(
                    "[ASHA-CONTROL] observed STREAMING during recovery; the recovery owns the start dispatch",
                );
                return;
            }
            if paused {
                if !st.first_streaming_seen {
                    self.logger.debug(
                        "[ASHA-CONTROL] new=PAUSED skipped: no STREAMING seen yet this session",
                    );
                    return;
                }
                st.pause_started_at = Some(Instant::now());
                if self.settings.restart_on_streaming_to_paused && previous == Some("STREAMING") {
                    // The genuine STREAMING -> PAUSED trigger
                    // (independent of RESTART_AFTER_STOP).
                    self.logger.info(
                        "[ASHA-CONTROL] genuine STREAMING -> PAUSED transition; stream recovery",
                    );
                    drop(st);
                    self.request_stream_recovery("streaming-to-paused");
                    return;
                }
                if !self.settings.stop_dispatch_enabled {
                    return;
                }
                // The coordination: under SILENCE_FOREVER the
                // Sink never stops on a pause — a manager stop would
                // Kill the hold's stream out-of-band (the sink's
                // State machine never sees it), so the pause-driven
                // Stop is not dispatched at all.
                if !self.settings.effective_stop_min_pause_seconds.is_finite() {
                    drop(st);
                    self.logger.info(
                        "[ASHA-CONTROL] pause stop not dispatched: the sink's \
                         silence-forever hold owns the pause (ASHA.SILENCE_FOREVER)",
                    );
                    return;
                }
                // Desired action: a pending start is superseded; a
                // Duplicate stop coalesces.
                if st.desired == Some("stop") {
                    return;
                }
                // ASHA_CONTROL.STOP_FLAG_REARM='once-per-session'
                // (asha_control.py:604-605): the registered default
                // 'per-pause-episode' arms the deferred stop on every
                // Pause; 'once-per-session' arms it at most once per
                // Reader session.
                if self.settings.stop_flag_rearm == "once-per-session" && st.stop_flag_used {
                    self.logger.debug(
                        "[ASHA-CONTROL] pause stop not armed: STOP_FLAG_REARM=once-per-session \
                         and the stop flag already fired this session",
                    );
                    return;
                }
                st.desired = Some("stop");
                st.stop_flag_used = true;
                if self.settings.effective_stop_min_pause_seconds
                    > self.settings.stop_min_pause_seconds
                {
                    drop(st);
                    self.logger.info(&format!(
                        "[ASHA-CONTROL] deferred-stop window extended to {:.0}s by the \
                         sink's silence hold (configured STOP_MIN_PAUSE_SECONDS={:.0}s, \
                         ASHA.SILENCE_HOLD_SECONDS={:.0}s): the manager may not stop \
                         before the sink's own hold decision",
                        self.settings.effective_stop_min_pause_seconds,
                        self.settings.stop_min_pause_seconds,
                        self.settings.silence_hold_seconds
                    ));
                    st = self.state.lock_recover();
                }
                if self.settings.effective_stop_min_pause_seconds > 0.0 {
                    st.deferred_stop = Some(generation);
                    followups.push(Job::DeferredStop { generation });
                } else {
                    followups.push(Job::StopAll { generation });
                }
            } else {
                // STREAMING
                if !st.first_streaming_seen {
                    st.first_streaming_seen = true;
                    self.logger.debug(
                        "[ASHA-CONTROL] new=STREAMING skipped: first STREAMING of this reader session (startup baseline, no command)",
                    );
                    return;
                }
                if !self.settings.start_dispatch_enabled {
                    return;
                }
                if st.desired == Some("start") {
                    return; // duplicate coalescing
                }
                st.desired = Some("start");
                followups.push(Job::StartAll { generation });
            }
        }
        let mut queue = self.queue.lock_recover();
        queue.extend(followups);
        drop(queue);
        self.cv.notify_all();
    }

    /// Shutdown: cancel outstanding work; the worker exits promptly
    /// (the write path and the waits are interruptible through the
    /// Stop flag).
    pub fn begin_shutdown(&self) {
        self.state.lock_recover().shutdown = true;
        self.stop_flag.store(true, Ordering::SeqCst);
        self.cv.notify_all();
        // Wake any minimum-pause hold (Task 7).
        self.hold_cv.notify_all();
    }

    pub fn shutdown(&self) {
        self.begin_shutdown();
        if let Some(handle) = self.worker.lock_recover().take() {
            let _ = handle.join();
        }
    }

    /// Wire the combined-output barrier (the strict dual-output
    /// routing gates). Called after construction; the engine's jobs
    /// are the ONLY callers of its release path.
    pub fn set_routing_barrier(&self, barrier: Option<Arc<CombinedOutputBarrier>>) {
        *self.routing_barrier.lock_recover() = barrier;
    }

    pub fn recovery_in_flight(&self) -> bool {
        self.state.lock_recover().recovery_inflight.is_some()
    }

    pub fn set_other_state_observer(&self, _mac: &str, _value: u8) {
        // Reserved: the session-derived Otherstate view (the app
        // Implements AshaWriter::other_state_for directly)
    }
}

#[cfg(test)]
mod tests;
