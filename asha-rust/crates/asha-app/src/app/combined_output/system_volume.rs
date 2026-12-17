// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! System-mode volume observation, mirroring and route-probe diagnostics.

use super::*;

/// The DEFAULT-SINK lookup's distinct outcomes — failure is never
/// conflated with a genuine absence (the audit's finding 3: a backend
/// error must not masquerade as "no default sink").
#[derive(Debug, Clone, PartialEq)]
pub enum DefaultSinkOutcome {
    /// The default sink was discovered (its name).
    Discovered(String),
    /// The backend answered: there IS no default sink.
    Absent,
    /// The backend lookup itself failed (the error, preserved).
    Failed(String),
}

/// The default sink OBSERVATION's distinct outcomes.
#[derive(Debug, Clone, PartialEq)]
pub enum ObservationOutcome {
    /// Observed (the full observation).
    Observed(asha_audio::routing::SinkObservation),
    /// The backend answered: the sink carries no observable volume
    /// surface (a legitimate no-observation).
    Unavailable,
    /// The observation itself failed (the error, preserved).
    Failed(String),
    /// No observation was attempted (no default sink was resolved).
    NotAttempted,
}

/// One system-authority observation: what the default sink carries and
/// how the mirroring to the additional shared outputs went.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemVolumeSnapshot {
    /// The observed default sink's name.
    pub default_sink: Option<String>,
    /// The default-sink LOOKUP outcome (discovered / genuinely absent
    /// / failed) — failure is distinguishable from absence.
    pub default_sink_outcome: DefaultSinkOutcome,
    /// The observation itself (linear + mute + hardware flag).
    pub observation: Option<asha_audio::routing::SinkObservation>,
    /// The OBSERVATION outcome (observed / unavailable / failed / not
    /// attempted) — the full six-state contract of one pass.
    pub observation_outcome: ObservationOutcome,
    /// The effective percent on the PULSE CUBIC display scale (what
    /// the desktop's own slider would show for this linear).
    pub cubic_percent: Option<u32>,
    /// Per-additional-target mirror outcome (Ok = the linear + mute
    /// were applied and verified; Err = the target is reported
    /// unsupported — never a silent software fallback).
    pub mirrors: Vec<(String, Result<(), String>)>,
}

/// The system-mode volume authority: OBSERVES the default sink (never
/// writes it), mirrors its effective linear volume and mute state to
/// every additional shared physical output, and keeps the
/// application's own software gain at unity. Event-driven by the
/// caller (the pulse event loop pokes `observe_and_mirror` on sink
/// change/server-change events; epoch-guarded so a stale observation
/// cannot overwrite a newer one after a target change).
pub struct SystemVolumeAuthority {
    make_backend: Factory,
    logger: Logger,
    state: Mutex<SystemAuthorityState>,
}

#[derive(Debug)]
struct SystemAuthorityState {
    /// Bumped by every target-set change; an observation taken under
    /// an older epoch is discarded.
    epoch: u64,
    targets: Vec<String>,
    last: Option<SystemVolumeSnapshot>,
    /// Whether the branch unity gain was (re-)enforced for the
    /// current epoch.
    unity_epoch: u64,
    /// The route probe's user-visible degradation notice (None =
    /// healthy): set when a probe genuinely FAILED, cleared by the
    /// next successful probe, never set for an absent default sink.
    /// See [`SystemVolumeAuthority::note_probe_outcome`].
    route_probe_diagnostic: Option<RouteProbeDiagnostic>,
}

/// The route probe's user-facing diagnostic state: the notice text
/// (stable wording — ordinary users see this, never a Rust debug
/// dump), the epoch it was recorded under (a stale async completion
/// of an older epoch can neither overwrite nor resurrect it) and
/// whether it was already PUBLISHED (an identical persistent failure
/// is logged again for troubleshooting but not re-notified — the
/// anti-spam guard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteProbeDiagnostic {
    /// The user-visible notice (no internal debug representations).
    pub message: String,
    /// The observation epoch the notice was recorded under.
    pub epoch: u64,
    /// Whether the notice was already surfaced to the user (the
    /// anti-spam guard: an identical repeat stays visible but is not
    /// re-published).
    pub published: bool,
}

impl SystemVolumeAuthority {
    pub fn new(make_backend: Factory, logger: Logger) -> Arc<Self> {
        Arc::new(SystemVolumeAuthority {
            make_backend,
            logger,
            state: Mutex::new(SystemAuthorityState {
                epoch: 0,
                targets: Vec::new(),
                last: None,
                unity_epoch: u64::MAX,
                route_probe_diagnostic: None,
            }),
        })
    }

    /// The wiring refreshes the shared-output targets; every change
    /// bumps the epoch (stale in-flight observations are dropped).
    pub fn set_targets(&self, targets: Vec<String>) {
        let mut st = self.state.lock_recover();
        st.epoch += 1;
        st.targets = targets;
    }

    /// The epoch (the caller guards async results with it).
    pub fn epoch(&self) -> u64 {
        self.state.lock_recover().epoch
    }

    /// The last observation (the GUI's read model).
    pub fn snapshot(&self) -> Option<SystemVolumeSnapshot> {
        self.state.lock_recover().last.clone()
    }

    /// One observation-and-mirror pass. Runs OFF the GUI and OFF the
    /// real-time audio threads (the caller's worker). Reads the
    /// default sink's effective state, mirrors the LINEAR value (no
    /// percentage conversion — the same number the node carries) and
    /// the mute flag to every additional shared output, and enforces
    /// the branch software gain at unity once per epoch.
    pub fn observe_and_mirror(&self) -> Option<SystemVolumeSnapshot> {
        let (epoch, targets) = {
            let st = self.state.lock_recover();
            (st.epoch, st.targets.clone())
        };
        let snapshot = self.observe_inner(epoch, &targets)?;
        let mut st = self.state.lock_recover();
        // A target-set change raced us: the observation is stale.
        if st.epoch != epoch {
            self.logger
                .debug("[system-VOLUME] stale observation dropped (targets changed)");
            return None;
        }
        st.last = Some(snapshot.clone());
        self.note_probe_outcome_locked(&mut st, &snapshot);
        Some(snapshot)
    }

    /// Record the route probe's diagnostic outcome from one
    /// committed snapshot. A genuine failure (the default-sink lookup
    /// errored, or the observation of a resolved sink errored) sets
    /// the user-visible notice; a healthy pass — including a genuine
    /// ABSENT default sink, which is an expected condition, not a
    /// failure — clears it. The notice is deduplicated: an identical
    /// persistent failure keeps the visible state but is not marked
    /// for re-publication (the anti-spam guard); a CHANGED failure
    /// or a fresh failure after a healthy pass is published again.
    fn note_probe_outcome_locked(
        &self,
        st: &mut SystemAuthorityState,
        snapshot: &SystemVolumeSnapshot,
    ) {
        let failure = probe_failure_text(snapshot);
        match failure {
            None => {
                if st.route_probe_diagnostic.is_some() {
                    self.logger
                        .info("[system-VOLUME] route probe healthy again; clearing the notice");
                }
                st.route_probe_diagnostic = None;
            }
            Some(message) => {
                let unchanged = st
                    .route_probe_diagnostic
                    .as_ref()
                    .is_some_and(|d| d.message == message);
                if unchanged {
                    // Still visible (the field stays), NOT re-notified.
                    // The log keeps the troubleshooting trail.
                    self.logger.warn(&format!(
                        "[system-VOLUME] route probe still failing: {message}"
                    ));
                } else {
                    self.logger.warn(&format!(
                        "[system-VOLUME] route probe failed: {message} — surfacing the notice"
                    ));
                    st.route_probe_diagnostic = Some(RouteProbeDiagnostic {
                        message,
                        epoch: st.epoch,
                        published: false,
                    });
                }
            }
        }
    }

    /// The current route-probe diagnostic (the GUI's read model):
    /// `None` when the probe is healthy (or nothing was probed yet).
    pub fn probe_diagnostic(&self) -> Option<RouteProbeDiagnostic> {
        self.state.lock_recover().route_probe_diagnostic.clone()
    }

    /// Mark the current diagnostic as published (the anti-spam
    /// guard's consumption side): the caller publishes the notice
    /// once per distinct failure; a repeat of the SAME failure is not
    /// re-published. A no-op when the diagnostic was already
    /// published or was cleared in the meantime.
    pub fn mark_probe_diagnostic_published(&self) {
        let mut st = self.state.lock_recover();
        if let Some(d) = st.route_probe_diagnostic.as_mut() {
            d.published = true;
        }
    }

    fn observe_inner(&self, epoch: u64, targets: &[String]) -> Option<SystemVolumeSnapshot> {
        let mut backend = (self.make_backend)();
        // The software gain stays at unity — enforced once per epoch
        // (the branches are re-materialized per routing start).
        {
            let mut st = self.state.lock_recover();
            if st.unity_epoch != epoch {
                st.unity_epoch = epoch;
                drop(st);
                if let Err(e) = backend.set_branch_volume(1.0) {
                    // The legacy backend has no branch gain: its only
                    // surface IS the sink volume, which the mirror
                    // writes cover. Not a software fallback.
                    self.logger.debug(&format!(
                        "[system-VOLUME] branch unity not enforceable on this backend ({e})"
                    ));
                }
            }
        }
        // The audit's finding 3: a backend FAILURE is never conflated
        // with a genuine ABSENCE. Both lookups keep their three
        // outcomes distinct; failures are logged (once per pass — the
        // caller pokes on events, not on a timer) and carried into
        // the snapshot for the consumers to see.
        let default_sink_outcome = match backend.default_sink() {
            Ok(Some(name)) => DefaultSinkOutcome::Discovered(name),
            Ok(None) => DefaultSinkOutcome::Absent,
            Err(e) => {
                self.logger.warn(&format!(
                    "[system-VOLUME] default-sink lookup failed: {e} — reported as a failure, not as an absence"
                ));
                DefaultSinkOutcome::Failed(e)
            }
        };
        let default_sink = match &default_sink_outcome {
            DefaultSinkOutcome::Discovered(name) => Some(name.clone()),
            _ => None,
        };
        let observation_outcome = match &default_sink {
            Some(name) => match backend.observe_sink(name) {
                Ok(Some(obs)) => ObservationOutcome::Observed(obs),
                Ok(None) => ObservationOutcome::Unavailable,
                Err(e) => {
                    self.logger.warn(&format!(
                        "[system-VOLUME] observation of {name} failed: {e} — reported as a failure, not as an absence"
                    ));
                    ObservationOutcome::Failed(e)
                }
            },
            // No default sink resolved (absent or failed): nothing to
            // observe. The two remain distinguishable through
            // `default_sink_outcome`.
            None => ObservationOutcome::NotAttempted,
        };
        let observation = match &observation_outcome {
            ObservationOutcome::Observed(obs) => Some(*obs),
            _ => None,
        };
        let mut mirrors = Vec::new();
        if let Some(obs) = observation.as_ref() {
            // Mirror to every ADDITIONAL shared output (the default
            // sink itself is the authority — never written).
            for target in targets {
                if Some(target) == default_sink.as_ref() {
                    continue;
                }
                let volume = backend.set_sink_volume_linear(target, obs.linear);
                let mute = backend.set_sink_mute(target, obs.muted);
                let combined = match (volume, mute) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                };
                if let Err(e) = &combined {
                    // Reported explicitly; NOT a software-attenuation
                    // fallback.
                    self.logger.warn(&format!(
                        "[system-VOLUME] mirror to {target} failed: {e} — the output is reported unsupported for hardware volume mirroring"
                    ));
                }
                mirrors.push((target.clone(), combined));
            }
        }
        let cubic_percent = observation
            .as_ref()
            .map(|o| asha_audio::routing::linear_to_cubic_percent(o.linear));
        Some(SystemVolumeSnapshot {
            default_sink,
            default_sink_outcome,
            observation,
            observation_outcome,
            cubic_percent,
            mirrors,
        })
    }
}

/// The route probe's USER-FACING failure text for one committed
/// snapshot: `None` when the probe is healthy — including a genuinely
/// ABSENT default sink (an expected condition, never a failure) and a
/// resolved sink that carries no volume surface (a legitimate
/// no-observation). A genuine failure produces one stable,
/// user-readable sentence: the underlying backend text is quoted as
/// the detail (it already reads as a plain message — "connection
/// refused", "no such sink" — never a Rust debug dump), and the
/// sentence tells the user what actually stopped working.
pub fn probe_failure_text(snapshot: &SystemVolumeSnapshot) -> Option<String> {
    match &snapshot.default_sink_outcome {
        DefaultSinkOutcome::Failed(detail) => Some(format!(
            "The default audio output could not be looked up ({detail}); \
             the output volume is not being tracked. Switching outputs or \
             restarting the audio server should clear this."
        )),
        // An absent default sink is EXPECTED (a fresh audio server, a
        // headless session): not a failure, no notice.
        DefaultSinkOutcome::Absent => None,
        DefaultSinkOutcome::Discovered(name) => match &snapshot.observation_outcome {
            ObservationOutcome::Failed(detail) => Some(format!(
                "The default audio output '{name}' could not be read ({detail}); \
                 its volume state is unknown until the next audio event."
            )),
            // A listed sink with no volume surface and a successful
            // observation are both healthy.
            ObservationOutcome::Observed(_) | ObservationOutcome::Unavailable => None,
            // Not attempted only happens when no default sink resolved —
            // the Discovered arm cannot reach it, but stay honest: no
            // notice without a failure.
            ObservationOutcome::NotAttempted => None,
        },
    }
}
