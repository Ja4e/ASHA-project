// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Combined-output routing-gate barrier and wait/release helpers.

use super::*;

/// The barrier's observable state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarrierStatus {
    /// The current mode.
    pub mode: BarrierMode,
    /// The barrier epoch (bumped by every hold/release and by every
    /// invalidation).
    pub epoch: u64,
    /// Whether the barrier currently holds the routing gates.
    pub held: bool,
    /// The last gate generation seen.
    pub generation: u64,
    /// The last verification verdict (for logs/GUI).
    pub last_verdict: String,
}

/// The combined-output barrier: the strict routing-gate owner. Not a
/// recovery coordinator — it has no timers, no reconnection policy;
/// the StreamControlEngine drives it inside its own serialized jobs.
pub struct CombinedOutputBarrier {
    mode: BarrierMode,
    make_backend: Factory,
    logger: Logger,
    state: Mutex<BarrierState>,
}

#[derive(Debug)]
struct BarrierState {
    epoch: u64,
    held: bool,
    generation: u64,
    last_verdict: String,
    /// Whether the backend's refusal (legacy) was already logged.
    refusal_logged: bool,
}

impl CombinedOutputBarrier {
    /// Build the barrier. `mode` comes from AUDIO.DUAL_BARRIER; the
    /// constructor only resolves and stores.
    pub fn from_resolver(
        resolver: &asha_config::ConfigResolver,
        make_backend: Factory,
        logger: Logger,
    ) -> Arc<Self> {
        let mode = resolver
            .get("AUDIO.DUAL_BARRIER", TypeHint::Str, None, None, None)
            .as_str()
            .and_then(BarrierMode::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.DUAL_BARRIER has an invalid value; using 'strict' (choices: strict, independent, off)",
                );
                BarrierMode::Strict
            });
        if mode == BarrierMode::Independent {
            // The logger's tag is the section (DUAL-BARRIER); the
            // message text never repeats it (no doubled prefix).
            logger.warn(
                "independent mode: the strict two-device invariant is NOT enforced (a branch may forward while its twin is held)",
            );
        } else if mode == BarrierMode::Off {
            logger.warn(
                "off mode: the branch gates are never engaged (legacy routing semantics — whatever is linked, plays)",
            );
        }
        Arc::new(CombinedOutputBarrier {
            mode,
            make_backend,
            logger,
            state: Mutex::new(BarrierState {
                epoch: 0,
                held: false,
                generation: 0,
                last_verdict: "created (gates default closed)".into(),
                refusal_logged: false,
            }),
        })
    }

    /// Test-only constructor (a scripted backend factory + a mode;
    /// no resolver).
    pub fn for_tests(mode: BarrierMode, make_backend: Factory, logger: Logger) -> Arc<Self> {
        Arc::new(CombinedOutputBarrier {
            mode,
            make_backend,
            logger,
            state: Mutex::new(BarrierState {
                epoch: 0,
                held: false,
                generation: 0,
                last_verdict: "created (gates default closed)".into(),
                refusal_logged: false,
            }),
        })
    }

    pub fn mode(&self) -> BarrierMode {
        self.mode
    }

    /// The barrier's status (the GUI/diagnostic view).
    pub fn status(&self) -> BarrierStatus {
        let st = self.state.lock_recover();
        BarrierStatus {
            mode: self.mode,
            epoch: st.epoch,
            held: st.held,
            generation: st.generation,
            last_verdict: st.last_verdict.clone(),
        }
    }

    /// HOLD every routing branch gate (the strict barrier's global
    /// close). Idempotent; returns whether the routing side is
    /// enforceable at all (a legacy refusal is logged once and
    /// reported false — the sink-side gate remains the only gate).
    pub fn hold_all(&self, reason: &str) -> bool {
        if self.mode == BarrierMode::Off {
            return false;
        }
        let mut backend = (self.make_backend)();
        let mut st = self.state.lock_recover();
        st.epoch += 1;
        match backend.routing_gate_hold() {
            Ok(generation) => {
                st.held = true;
                st.generation = generation;
                st.last_verdict = format!("held ({reason}, generation {generation})");
                self.logger.info(&format!(
                    "routing gates held ({reason}, generation {generation})"
                ));
                true
            }
            Err(e) => {
                if !st.refusal_logged {
                    st.refusal_logged = true;
                    self.logger.warn(&format!(
                        "routing branch gates unavailable on this backend ({e}); the sink-side gate remains the only forwarding gate"
                    ));
                }
                st.last_verdict = format!("hold refused ({e})");
                false
            }
        }
    }

    /// Verify EVERY branch (present + streaming; the strict mode)
    /// and only then release the routing gates. A failed verification
    /// keeps the gates closed and reports false — the caller never
    /// proceeds to the (sink-side) release.
    pub fn verify_and_release(&self, reason: &str) -> bool {
        if self.mode == BarrierMode::Off {
            return true;
        }
        if self.mode == BarrierMode::Independent {
            // Per-branch flow control: release without the strict
            // verification (the documented invariant violation).
            let mut backend = (self.make_backend)();
            let mut st = self.state.lock_recover();
            st.epoch += 1;
            if let Ok(generation) = backend.routing_gate_release() {
                st.held = false;
                st.generation = generation;
                st.last_verdict = format!("released without verification ({reason})");
            }
            return true;
        }
        // Strict: the branch set must be uniformly ready.
        let verdict = self.verify_branches();
        let mut backend = (self.make_backend)();
        let mut st = self.state.lock_recover();
        st.epoch += 1;
        match verdict {
            Ok(()) => match backend.routing_gate_release() {
                Ok(generation) => {
                    st.held = false;
                    st.generation = generation;
                    st.last_verdict = format!("released ({reason}, generation {generation})");
                    self.logger.info(&format!(
                        "routing gates released ({reason}, generation {generation})"
                    ));
                    true
                }
                Err(e) => {
                    st.last_verdict = format!("release refused ({e})");
                    self.logger.warn(&format!("release refused: {e}"));
                    false
                }
            },
            Err(e) => {
                st.last_verdict = format!("verification failed ({e})");
                self.logger.warn(&format!(
                    "release denied ({reason}): {e} — the gates stay closed"
                ));
                false
            }
        }
    }

    /// The strict branch verification: every branch present AND
    /// streaming. An empty branch set is trivially ready (the single-
    /// output session); readiness of the frame DELIVERY is monitored
    /// through the same snapshot (a Streaming branch that never
    /// delivers while audio plays is a failure signal for the
    /// recovery policy, not a release blocker — silence may be the
    /// actual content).
    fn verify_branches(&self) -> Result<(), String> {
        let mut backend = (self.make_backend)();
        let snapshot: RoutingGateSnapshot = backend
            .routing_gate_state()
            .map_err(|e| format!("gate state unavailable: {e}"))?;
        for branch in &snapshot.branches {
            if !branch.present {
                return Err(format!(
                    "branch {} -> {} is not present in the graph",
                    branch.id, branch.target
                ));
            }
            if !branch.streaming {
                return Err(format!(
                    "branch {} -> {} is not streaming",
                    branch.id, branch.target
                ));
            }
        }
        Ok(())
    }

    /// Note a backend without branch gates (the legacy degradation):
    /// logged once, never swallowed, never fatal.
    pub fn note_unavailable(&self, why: &str) {
        let mut st = self.state.lock_recover();
        if !st.refusal_logged {
            st.refusal_logged = true;
            self.logger.warn(&format!(
                "branch state unavailable on this backend ({why}); the sink-side gate remains the only forwarding gate"
            ));
        }
    }

    /// The routing graph restarted (ServerRestarted): every epoch and
    /// gate state is stale — the gates died with the connection (the
    /// reconstruction path re-materializes and re-arms them).
    pub fn on_routing_restarted(&self) {
        let mut st = self.state.lock_recover();
        st.epoch += 1;
        st.held = false;
        st.generation = 0;
        st.last_verdict = "invalidated (audio server restarted)".into();
    }

    /// The raw snapshot passthrough (diagnostics/GUI).
    pub fn snapshot(&self) -> Result<RoutingGateSnapshot, String> {
        let mut backend = (self.make_backend)();
        backend.routing_gate_state()
    }
}

/// How long the engine waits for the branch verification polling
/// (bounded; the strict release is denied after it).
const BRANCH_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// The tri-state branch wait verdict: `Unavailable` is a backend
/// WITHOUT branch gates (the legacy pactl degradation), `NotReady` is
/// the strict refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchWait {
    /// Every branch is present + streaming.
    Ready,
    /// The backend cannot report branch state at all (no branch
    /// gates — the legacy path).
    Unavailable(String),
    /// Bounded wait expired with branches not uniformly ready.
    NotReady(String),
}

/// Wait (bounded) for every branch to be present + streaming. Used
/// by the engine's release phase through the barrier.
pub fn wait_branches_ready(barrier: &CombinedOutputBarrier, timeout: Duration) -> BranchWait {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match barrier.snapshot() {
            Ok(snapshot) => {
                let all_ready = snapshot.branches.iter().all(|b| b.present && b.streaming);
                if all_ready {
                    return BranchWait::Ready;
                }
                if std::time::Instant::now() >= deadline {
                    return BranchWait::NotReady(format!(
                        "branches not ready within {timeout:?}: {:?}",
                        snapshot
                            .branches
                            .iter()
                            .map(|b| (b.target.clone(), b.present, b.streaming))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            Err(e) => return BranchWait::Unavailable(format!("gate state unavailable: {e}")),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The default engine integration helper: hold the routing gates at
/// Phase H. Returns whether the routing side is enforceable.
pub fn engine_hold(barrier: &Option<Arc<CombinedOutputBarrier>>, reason: &str) -> bool {
    match barrier {
        Some(barrier) => barrier.hold_all(reason),
        None => false,
    }
}

/// The default engine integration helper: strict verification then
/// release at Phase R. A failed verification keeps the gates closed
/// and reports false (the caller logs and does not release the
/// sink-side gate either — the strict barrier stays shut). A backend
/// WITHOUT branch gates (the legacy path) degrades exactly like the
/// Phase H hold refusal: logged once, the sink-side gate remains the
/// only forwarding gate — the release proceeds.
pub fn engine_release(barrier: &Option<Arc<CombinedOutputBarrier>>, reason: &str) -> bool {
    match barrier {
        Some(barrier) => {
            if barrier.mode() == BarrierMode::Off {
                // No branch gating at all (the documented off mode).
                return true;
            }
            match wait_branches_ready(barrier, BRANCH_VERIFY_TIMEOUT) {
                BranchWait::Ready => barrier.verify_and_release(reason),
                BranchWait::Unavailable(e) => {
                    barrier.note_unavailable(&e);
                    true
                }
                BranchWait::NotReady(e) => {
                    barrier.hold_all(&format!("{reason} blocked: {e}"));
                    false
                }
            }
        }
        None => true,
    }
}
