// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `OutputVolumeController` configuration, state transitions and apply paths.

use super::*;

impl OutputVolumeController {
    pub fn from_resolver(
        resolver: &asha_config::ConfigResolver,
        make_backend: Factory,
        logger: Logger,
    ) -> Arc<Self> {
        let mode = resolver
            .get("AUDIO.OUTPUT_VOLUME_MODE", TypeHint::Str, None, None, None)
            .as_str()
            .and_then(VolumeMode::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.OUTPUT_VOLUME_MODE has an invalid value; using 'auto' (choices: auto, hardware, software)",
                );
                VolumeMode::Auto
            });
        let percent = resolver
            .get(
                "AUDIO.OUTPUT_VOLUME_DEFAULT",
                TypeHint::Int,
                None,
                None,
                None,
            )
            .as_i64()
            .unwrap_or(100)
            .clamp(0, 150) as u32;
        Arc::new(OutputVolumeController {
            mode: AtomicU8::new(mode as u8),
            make_backend,
            targets: Mutex::new(Vec::new()),
            state: Mutex::new(VolumeState {
                percent,
                mechanism: VolumeMechanism::SoftwareBoth,
                probe: None,
                system: None,
            }),
            logger,
            legacy_noted: Mutex::new(false),
            strategy: Mutex::new(asha_audio::output_strategy::OutputStrategyEngine::new()),
            capabilities: Mutex::new(std::collections::BTreeMap::new()),
            generations: Mutex::new(std::collections::BTreeMap::new()),
            hardware_dispatcher: Mutex::new(None),
            completion_sink: Mutex::new(None),
        })
    }

    /// Test-only constructor (a scripted backend factory + a mode;
    /// no resolver).
    pub fn for_tests(mode: VolumeMode, make_backend: Factory, logger: Logger) -> Arc<Self> {
        Arc::new(OutputVolumeController {
            mode: AtomicU8::new(mode as u8),
            make_backend,
            targets: Mutex::new(Vec::new()),
            state: Mutex::new(VolumeState {
                percent: 100,
                mechanism: VolumeMechanism::SoftwareBoth,
                probe: None,
                system: None,
            }),
            logger,
            legacy_noted: Mutex::new(false),
            strategy: Mutex::new(asha_audio::output_strategy::OutputStrategyEngine::new()),
            capabilities: Mutex::new(std::collections::BTreeMap::new()),
            generations: Mutex::new(std::collections::BTreeMap::new()),
            hardware_dispatcher: Mutex::new(None),
            completion_sink: Mutex::new(None),
        })
    }

    /// Report one output's capability (the application's lifecycle
    /// hook: DeviceReady / capability refresh / disconnect). The
    /// per-output strategy follows on the NEXT apply — capabilities
    /// are input, never applied mid-round. A sink not (yet) in the
    /// targets still gets its note (it may join later).
    pub fn note_output(&self, sink: &str, note: OutputCapabilityNote) {
        let mut caps = self.capabilities.lock_recover();
        let first = !caps.contains_key(sink);
        caps.insert(sink.to_owned(), note.clone());
        if first {
            self.logger.info(&format!(
                "[OUTPUT-VOLUME] output {sink} capability: {:?} / {:?}",
                note.category, note.usability
            ));
        }
        // Register with the strategy engine (idempotent; a refresh
        // preserves the volume state).
        self.strategy.lock_recover().register(
            asha_audio::output_strategy::OutputId {
                sink: sink.to_owned(),
                category: note.category,
            },
            note.usability,
        );
    }

    /// P3 — note that one output's hardware writes route through the
    /// PIPEWIRE-MEDIATED node-volume surface (the wiring verified a
    /// HARDWARE-flagged route volume with a volumeStep on the
    /// output's node): sets the pw-node protocol override AND the
    /// ControlSupported availability on the engine.
    pub fn note_pw_mediated(&self, sink: &str) {
        self.strategy.lock_recover().note_pw_mediated(sink);
    }

    /// P3 — the PipeWire-mediated surface went away (node lost its
    /// hardware route / PipeWire restart): clear the override and
    /// apply the caller's ownership verdict.
    pub fn clear_pw_mediated(
        &self,
        sink: &str,
        availability: asha_audio::output_strategy::ControlAvailability,
    ) {
        self.strategy
            .lock_recover()
            .clear_pw_mediated(sink, availability);
    }

    /// Note one output's ACTUAL control availability (the P1.4
    /// capability feed: the ownership-aware refinement — the strategy
    /// engine re-derives its mechanism from ACTUAL control
    /// availability, not property presence). A CHANGING availability
    /// under an outstanding write invalidates it (the engine's
    /// pending-op gate).
    pub fn note_control_availability(
        &self,
        sink: &str,
        availability: asha_audio::output_strategy::ControlAvailability,
    ) {
        self.strategy
            .lock_recover()
            .note_control_availability(sink, availability);
    }

    /// An output left the topology (its branch is gone): drop its
    /// capability note and its strategy state. The survivors are
    /// untouched.
    pub fn forget_output(&self, sink: &str) {
        self.capabilities.lock_recover().remove(sink);
        self.generations.lock_recover().remove(sink);
        self.strategy.lock_recover().unregister(sink);
    }

    /// Record one output's CURRENT connection generation (the
    /// device lifecycle's per-device counter, keyed by the sink the
    /// device's audio routes into). Every dispatched hardware
    /// operation freezes the generation at dispatch time; a
    /// completion from a different generation (a disconnect/reconnect
    /// in between) is rejected by the strict identity match (P0.2).
    ///
    /// A generation CHANGE under an outstanding operation INVALIDATES
    /// it (the device disconnected and reconnected between dispatch
    /// and completion — the operation belongs to the dead
    /// connection): the pending op is cleared, so the late completion
    /// finds nothing to match and is rejected with zero side effects.
    pub fn note_output_generation(&self, sink: &str, generation: u64) {
        let changed = {
            let mut generations = self.generations.lock_recover();
            let changed = generations.get(sink).copied() != Some(generation);
            generations.insert(sink.to_owned(), generation);
            changed
        };
        if changed {
            let pending = self.strategy.lock_recover().pending_operation(sink);
            if pending.is_some() {
                self.strategy.lock_recover().invalidate_output(sink);
                self.logger.info(&format!(
                    "[OUTPUT-VOLUME] {sink} connection generation moved to {generation}: the \
                     outstanding hardware operation (gen {}) is invalidated — its late \
                     completion will be rejected",
                    pending
                        .map(|op| op.connection_generation)
                        .unwrap_or(generation)
                ));
            }
        }
    }

    /// Drop one output's generation note (the device left: its
    /// generation mapping goes with it, exactly like the capability
    /// note in [`Self::forget_output`]).
    pub fn forget_output_generation(&self, sink: &str) {
        self.generations.lock_recover().remove(sink);
    }

    /// Install the HARDWARE DISPATCHER (P0.1): the wiring's seam for
    /// turning per-output hardware actions into real protocol writes
    /// (ASHA GATT / AVRCP / VCS). `completion` is the reporting
    /// channel back into this controller — the dispatcher calls it
    /// with `(sink, confirmed)`; the controller completes the
    /// CURRENT pending operation for that sink through the strict
    /// identity match.
    pub fn install_hardware_dispatcher(
        &self,
        dispatcher: Arc<dyn HardwareDispatcher>,
        completion: DispatcherCompletion,
    ) {
        *self.completion_sink.lock_recover() = Some(completion);
        *self.hardware_dispatcher.lock_recover() = Some(dispatcher);
    }

    /// The per-output strategy report (the GUI/diagnostic view: every
    /// output's mechanism, status, requested/confirmed values).
    pub fn output_report(&self) -> Vec<asha_audio::output_strategy::OutputVolumeState> {
        self.strategy
            .lock_recover()
            .outputs()
            .into_iter()
            .cloned()
            .collect()
    }

    /// The current targets (the wiring sets them after every
    /// resolution refresh).
    pub fn set_targets(&self, targets: Vec<String>) {
        *self.targets.lock_recover() = targets;
    }

    /// The last status (the GUI view).
    pub fn status(&self) -> OutputVolumeStatus {
        let st = self.state.lock_recover();
        let mode = self.mode();
        OutputVolumeStatus {
            percent: st.percent,
            mechanism: st.mechanism.clone(),
            read_only: mode == VolumeMode::System,
            observed_muted: st
                .system
                .as_ref()
                .and_then(|g| g.observation.as_ref().map(|o| o.muted)),
        }
    }

    /// Apply one logical percent (0..=100; >100 = amplification, the
    /// pactl level). Off the GUI thread (the caller's worker).
    pub fn apply(&self, percent: u32) -> OutputVolumeStatus {
        if self.mode() == VolumeMode::System {
            // the desktop owns the physical volume in this mode: the
            // application never writes it (the GUI's slider is
            // read-only; an automation path that still calls apply is
            // refused loudly rather than silently competing).
            let st = self.state.lock_recover();
            return OutputVolumeStatus {
                percent: st.percent,
                mechanism: VolumeMechanism::Failed(
                    "the desktop owns the output volume (AUDIO.OUTPUT_VOLUME_MODE=system); the application does not write it"
                        .into(),
                ),
                read_only: true,
                observed_muted: st
                    .system
                    .as_ref()
                    .and_then(|g| g.observation.as_ref().map(|o| o.muted)),
            };
        }
        let percent = percent.min(150);
        let targets = self.targets.lock_recover().clone();
        let mechanism = self.apply_inner(percent, &targets);
        let mut st = self.state.lock_recover();
        st.percent = percent;
        st.mechanism = mechanism.clone();
        OutputVolumeStatus {
            percent,
            mechanism,
            read_only: false,
            observed_muted: None,
        }
    }

    /// Record a system observation into the status view (the authority
    /// calls this after every `observe_and_mirror`): the observed
    /// cubic percent becomes the status percent — the GUI shows what
    /// system actually set, never a stale requested value.
    pub fn note_system_observation(&self, snapshot: &SystemVolumeSnapshot) {
        let mut st = self.state.lock_recover();
        st.system = Some(snapshot.clone());
        if let Some(percent) = snapshot.cubic_percent {
            st.percent = percent;
        }
    }

    /// Transition the volume-control mode at RUNTIME, transactionally:
    /// validate every participating device first (hardware requires
    /// the verified probe on ALL targets), prepare the inactive
    /// stage, apply, and only commit the new mode when the whole
    /// transition reached a consistent state — otherwise the previous
    /// mode and volume are restored and the failure is returned.
    pub fn set_mode(&self, new_mode: VolumeMode) -> Result<OutputVolumeStatus, String> {
        if new_mode == self.mode() {
            return Ok(self.status());
        }
        let targets = self.targets.lock_recover().clone();
        if targets.is_empty() {
            return Err("no physical output targets resolved".into());
        }
        let mut backend = (self.make_backend)();
        if new_mode == VolumeMode::Hardware {
            // Validation BEFORE any change: every target must carry a
            // verified hardware surface. One unsupported device fails
            // the whole transition (mixed modes are never created).
            let probe = backend
                .probe_output_volume(&targets)
                .map_err(|e| format!("the volume probe failed: {e}"))?;
            let unsupported: Vec<String> = probe
                .targets
                .iter()
                .filter(|t| !(t.node_verified && t.hardware))
                .map(|t| t.target.clone())
                .collect();
            if !unsupported.is_empty() {
                return Err(format!(
                    "hardware volume is not verified on {} (all shared devices must \
                     support it; the mode is not applied)",
                    unsupported.join(", ")
                ));
            }
        }
        let previous_percent = self.state.lock_recover().percent;
        // P1.1 — THE SYSTEM TRANSITION: entering System mode must
        // issue NO hardware writes, NO branch-volume writes and NO
        // competing application volume mutation. The transition is
        // therefore NOT an apply: the desktop's own control already
        // governs the outputs (nothing to move), the strategy
        // engine's pending hardware operations are invalidated (the
        // mode change superseded them — a late completion is
        // rejected), and the mode commits directly. Leaving System
        // (to Software/Hardware/Auto) is a normal apply under the
        // new mode (the transition below).
        if new_mode == VolumeMode::System {
            {
                let caps = self.capabilities.lock_recover().clone();
                let generations = self.generations.lock_recover().clone();
                let mut backend = (self.make_backend)();
                let mut engine = self.strategy.lock_recover();
                // The engine's System round: zero writes, pending ops
                // invalidated, the diagnostic states refreshed.
                let _ = engine.apply(
                    backend.as_mut(),
                    asha_audio::output_strategy::StrategyMode::System,
                    asha_audio::routing::percent_to_linear(previous_percent),
                    |sink| caps.get(sink).and_then(|c| c.scale),
                    |sink| generations.get(sink).copied().unwrap_or(0),
                );
            }
            self.mode.store(new_mode as u8, Ordering::Relaxed);
            self.logger.info(
                "volume-control mode transitioned to System: the desktop owns the output \
                 volume; the application writes nothing (pending hardware operations \
                 invalidated)",
            );
            let st = self.state.lock_recover();
            return Ok(OutputVolumeStatus {
                percent: st.percent,
                mechanism: st.mechanism.clone(),
                read_only: true,
                observed_muted: st
                    .system
                    .as_ref()
                    .and_then(|g| g.observation.as_ref().map(|o| o.muted)),
            });
        }
        // The transition applies the LAST volume under the NEW mode;
        // only a fully consistent result commits the mode — a failure
        // rolls back to the previous mode's volume state.
        let mechanism = self.apply_with(new_mode, previous_percent, &targets);
        if matches!(mechanism, VolumeMechanism::Failed(_)) {
            let rollback = self.apply_with(self.mode(), previous_percent, &targets);
            self.logger.warn(&format!(
                "mode transition to {new_mode:?} failed ({mechanism:?}); \
                 rolled back to {:?} ({rollback:?})",
                self.mode()
            ));
            return Err(format!(
                "the transition failed and was rolled back: {mechanism:?}"
            ));
        }
        // Commit: the state now describes the NEW mode's consistent
        // state; the probe cache belongs to the old mode and is
        // dropped.
        {
            let mut st = self.state.lock_recover();
            st.mechanism = mechanism.clone();
            st.percent = previous_percent;
            st.probe = None;
        }
        self.mode.store(new_mode as u8, Ordering::Relaxed);
        self.logger
            .info(&format!("volume-control mode transitioned to {new_mode:?}"));
        Ok(OutputVolumeStatus {
            percent: previous_percent,
            mechanism,
            read_only: new_mode == VolumeMode::System,
            observed_muted: None,
        })
    }

    /// The controller's mode (read-only view).
    pub fn mode(&self) -> VolumeMode {
        VolumeMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    fn apply_inner(&self, percent: u32, targets: &[String]) -> VolumeMechanism {
        self.apply_with(self.mode(), percent, targets)
    }

    /// The application step, parameterised by the mode (the
    /// transactional transition applies under the CANDIDATE mode
    /// before committing it).
    fn apply_with(&self, mode: VolumeMode, percent: u32, targets: &[String]) -> VolumeMechanism {
        if targets.is_empty() {
            return VolumeMechanism::Failed("no physical output targets resolved".into());
        }
        let mut backend = (self.make_backend)();
        let linear = asha_audio::routing::percent_to_linear(percent);
        // THE PER-OUTPUT STRATEGY PATH: when the capability feed knows
        // about the outputs (the heterogeneous topology — any mix of
        // ASHA, Classic and LE Audio), each output gets its OWN
        // policy through the strategy engine instead of the identical
        // both-targets policy below. Outputs WITHOUT a note keep the
        // legacy path (no behavioral change for the pure-ASHA default
        // and the legacy backend, which has no per-target branch
        // gain anyway).
        let caps = self.capabilities.lock_recover().clone();
        let known: Vec<&String> = targets.iter().filter(|t| caps.contains_key(*t)).collect();
        if !caps.is_empty() && known.len() == targets.len() {
            return self.apply_mixed(mode, &mut *backend, linear, percent, &caps);
        }
        match mode {
            VolumeMode::Hardware => self.apply_hardware(&mut *backend, targets, linear, percent),
            VolumeMode::Software => self.apply_software(&mut *backend, targets, linear),
            VolumeMode::Auto => {
                let hardware_ok = self.probe_says_hardware(&mut *backend, targets);
                if hardware_ok {
                    self.apply_hardware(&mut *backend, targets, linear, percent)
                } else {
                    self.apply_software(&mut *backend, targets, linear)
                }
            }
            VolumeMode::System => VolumeMechanism::Failed(
                "the desktop owns the output volume; the application does not write it".into(),
            ),
        }
    }

    /// The probe decision: hardware mode ONLY when EVERY target's
    /// probe reports node_verified AND hardware. The probe is cached
    /// until invalidated (restart / re-materialization).
    fn probe_says_hardware(&self, backend: &mut dyn RoutingBackend, targets: &[String]) -> bool {
        let cached = self.state.lock_recover().probe.clone();
        let probe = match cached {
            Some(probe) if probe.targets.len() == targets.len() => probe,
            _ => match backend.probe_output_volume(targets) {
                Ok(probe) => {
                    self.state.lock_recover().probe = Some(probe.clone());
                    probe
                }
                Err(_) => return false,
            },
        };
        probe.targets.iter().all(|t| t.node_verified && t.hardware)
    }

    /// The PER-OUTPUT apply path (the heterogeneous topology). The
    /// strategy engine computes each output's policy; the branch
    /// gains land synchronously and verifiably; the hardware writes
    /// are dispatched through the installed
    /// [`HardwareDispatcher`] (P0.1) — a REAL protocol operation per
    /// action, never a log line. Without a dispatcher the hardware
    /// actions resolve FAILED immediately (honest reporting, never a
    /// silent no-op). The mechanism reports the per-output split
    /// honestly — partial failure is never global success.
    fn apply_mixed(
        &self,
        mode: VolumeMode,
        backend: &mut dyn asha_audio::routing::RoutingBackend,
        linear: f32,
        percent: u32,
        caps: &std::collections::BTreeMap<String, OutputCapabilityNote>,
    ) -> VolumeMechanism {
        use asha_audio::output_strategy::StrategyMode;
        // P1.1 — THE SYSTEM CONTRACT at the controller level: System
        // mode never reaches this point (apply() refuses it and
        // set_mode(System) never calls apply_with); if a future
        // caller routes it here anyway, the engine's System early
        // return guarantees ZERO writes. The mapping below therefore
        // has exactly two arms.
        let strategy_mode = match mode {
            VolumeMode::Software => StrategyMode::Software,
            VolumeMode::Hardware | VolumeMode::Auto => StrategyMode::Hardware,
            VolumeMode::System => StrategyMode::System,
        };
        let generations = self.generations.lock_recover().clone();
        let (actions, report) = {
            let mut engine = self.strategy.lock_recover();
            engine.apply(
                backend,
                strategy_mode,
                linear,
                |sink| caps.get(sink).and_then(|c| c.scale),
                |sink| generations.get(sink).copied().unwrap_or(0),
            )
        };
        // THE DISPATCH (P0.1): every hardware action goes to the
        // installed dispatcher — the application's protocol seam
        // that resolves the sink to its physical device and executes
        // the write (ASHA GATT / AVRCP / VCS). A dispatch that
        // cannot even be handed off (no dispatcher, a resolution
        // error) resolves as a FAILED completion NOW: the pending
        // operation is never left dangling and the mechanism never
        // reports an un-dispatched action as success.
        if !actions.is_empty() {
            let dispatcher = self.hardware_dispatcher.lock_recover().clone();
            match dispatcher {
                Some(dispatcher) => {
                    for action in &actions {
                        if let Some(op) = &action.op {
                            match dispatcher.dispatch(action) {
                                Ok(()) => {
                                    self.logger.info(&format!(
                                        "[OUTPUT-VOLUME] {} dispatched: hardware raw {} via \
                                         {} (op #{}, generation {}) — branch gain held at unity",
                                        op.sink,
                                        op.requested_raw,
                                        op.protocol,
                                        op.op_seq,
                                        op.connection_generation
                                    ));
                                }
                                Err(e) => {
                                    // Resolve the dispatch as FAILED:
                                    // the write never happened; the
                                    // output's state must say so.
                                    self.logger.warn(&format!(
                                        "[OUTPUT-VOLUME] {} hardware dispatch FAILED ({}): \
                                         the write never happened; the branch stays at unity \
                                         and the device's own level governs",
                                        op.sink, e
                                    ));
                                    self.complete_op(
                                        op,
                                        &asha_audio::output_strategy::HardwareWriteResult::DispatchFailed(e),
                                    );
                                }
                            }
                        }
                    }
                }
                None => {
                    // No dispatcher installed (the legacy
                    // configuration): the actions resolve FAILED —
                    // logged-but-not-dispatched is a defect the
                    // mechanism reports honestly, never a silent
                    // success (requirement P0.1).
                    let sinks: Vec<String> = actions
                        .iter()
                        .filter_map(|a| a.op.as_ref().map(|op| op.sink.clone()))
                        .collect();
                    self.logger.warn(&format!(
                        "[OUTPUT-VOLUME] no hardware dispatcher installed: {} hardware \
                         action(s) cannot reach their devices ({}) — resolving them failed",
                        sinks.len(),
                        sinks.join(", ")
                    ));
                    for action in &actions {
                        if let Some(op) = &action.op {
                            self.complete_op(
                                op,
                                &asha_audio::output_strategy::HardwareWriteResult::DispatchFailed(
                                    "no hardware dispatcher installed".into(),
                                ),
                            );
                        }
                    }
                }
            }
        }
        let hardware: Vec<String> = report
            .outputs
            .iter()
            .filter(|o| o.mechanism == asha_audio::output_strategy::OutputMechanism::HardwareUnity)
            .map(|o| o.output.sink.clone())
            .collect();
        let software: Vec<String> = report
            .outputs
            .iter()
            .filter(|o| o.mechanism == asha_audio::output_strategy::OutputMechanism::SoftwareGain)
            .map(|o| o.output.sink.clone())
            .collect();
        let failed = report.failed_outputs();
        if !failed.is_empty() {
            let names: Vec<String> = failed.iter().map(|o| o.output.sink.clone()).collect();
            self.logger.warn(&format!(
                "[OUTPUT-VOLUME] per-output volume failed on {} (the other outputs keep their \
                 levels; no global fallback)",
                names.join(", ")
            ));
        }
        self.logger.info(&format!(
            "{percent}% applied as per-output strategies: {} hardware ({}), {} software ({})",
            hardware.len(),
            hardware.join(","),
            software.len(),
            software.join(",")
        ));
        VolumeMechanism::Mixed { hardware, software }
    }

    /// Complete one dispatched hardware operation through the strict
    /// identity match (the dispatcher's reporting channel and the
    /// failed-dispatch resolution both land here). The completion
    /// carries the EXACT ORIGINAL operation identity (P0.1) — the
    /// engine's gate rejects a superseded, generation-mismatched,
    /// wrong-protocol or removed operation with zero side effects.
    fn complete_op(
        &self,
        op: &asha_audio::output_strategy::HardwareOpId,
        result: &asha_audio::output_strategy::HardwareWriteResult,
    ) {
        let verdict = result.clone();
        if let Some(state) = self.strategy.lock_recover().confirm_hardware(op, result) {
            if result.is_confirmed() {
                self.logger.info(&format!(
                    "[OUTPUT-VOLUME] {} hardware volume confirmed at raw {} (op #{})",
                    op.sink, op.requested_raw, op.op_seq
                ));
            } else {
                self.logger.warn(&format!(
                    "[OUTPUT-VOLUME] {} hardware volume write NOT confirmed (raw {}, op #{}): \
                     {} — the branch gain stays at unity and the device's own level governs; \
                     the next request retries",
                    op.sink,
                    op.requested_raw,
                    op.op_seq,
                    verdict.label()
                ));
            }
            let _ = state;
        } else {
            // A stale completion (superseded, generation-mismatched,
            // wrong protocol, or no pending operation): rejected
            // with zero side effects — logged so the operator can
            // see the late write happened at the protocol level.
            self.logger.debug(&format!(
                "[OUTPUT-VOLUME] {} stale hardware completion dropped (op #{}, generation {}) — \
                 it matches no outstanding operation",
                op.sink, op.op_seq, op.connection_generation
            ));
        }
    }

    /// A dispatched per-output hardware write completed (the
    /// dispatcher's reporting channel calls this with the ORIGINAL
    /// operation identity and the protocol verdict — the P0.1
    /// completion contract). The controller NEVER looks up the
    /// current pending operation: the old
    /// `confirm_output_hardware(sink, confirmed)` reconstruction let
    /// an old completion confirm a newer request; that path is gone.
    pub fn on_hardware_completion(
        &self,
        op: &asha_audio::output_strategy::HardwareOpId,
        result: &asha_audio::output_strategy::HardwareWriteResult,
    ) {
        self.complete_op(op, result);
    }

    /// The dispatcher's lane-progress report (P0.2 serialization
    /// diagnostics): the engine's per-output queue state, for the
    /// GUI's Output Volume frame.
    pub fn on_lane_progress(&self, sink: &str, queued: usize, busy: bool) {
        self.strategy
            .lock_recover()
            .note_lane_progress(sink, queued, busy);
    }

    /// Hardware mode: identical VERIFIED node volume on both targets.
    /// A failure on EITHER output transitions BOTH to software (the
    /// safe ordering: the software gain lands first, then the node
    /// volumes drop — no branch can get louder mid-transition).
    fn apply_hardware(
        &self,
        backend: &mut dyn RoutingBackend,
        targets: &[String],
        linear: f32,
        percent: u32,
    ) -> VolumeMechanism {
        // The INACTIVE stage first: the branch software gain goes to
        // UNITY (1.0, 0 dB) so hardware mode never stacks a software
        // attenuation on top of the mixer level. A branch-gain-capable
        // backend that fails here is reported (the native path's
        // in-process gain cannot fail silently).
        if let Err(e) = backend.set_branch_volume(1.0) {
            // The legacy backend has no branch gain — its sink-volume
            // path IS the surface; nothing to neutralise.
            self.logger.debug(&format!(
                "branch unity not enforceable on this backend ({e})"
            ));
        }
        let mut failures = Vec::new();
        for target in targets {
            if let Err(e) = backend.set_sink_volume_percent(target, percent) {
                failures.push(format!("{target}: {e}"));
            }
        }
        if failures.is_empty() {
            self.logger.info(&format!(
                "{percent}% applied as verified hardware volume on both outputs (linear {linear:.3})"
            ));
            return VolumeMechanism::HardwareBoth;
        }
        // The safe fallback transition: software FIRST, then the
        // hardware attempts are simply not repeated (their partial
        // state is left alone — the software gain now governs the
        // audible level on both branches; dropping the node volume
        // would only attenuate further, never amplify).
        self.logger.warn(&format!(
            "hardware volume failed ({}) — transitioning BOTH outputs to software",
            failures.join("; ")
        ));
        self.apply_software(backend, targets, linear)
    }

    /// Software mode: the identical branch gain on every branch. On
    /// the native backend this is in-process and verifiable; the
    /// legacy backend has no branch gain (its sink-volume path IS
    /// its only surface — documented as the legacy mechanism).
    fn apply_software(
        &self,
        backend: &mut dyn RoutingBackend,
        targets: &[String],
        linear: f32,
    ) -> VolumeMechanism {
        match backend.set_branch_volume(linear) {
            Ok(()) => {
                // The INACTIVE stage: the physical targets' node volume
                // goes to its MAXIMUM (100%), so software mode never
                // double-attenuates through a leftover hardware level.
                // GAIN FIRST, then the node maximum: raising a node
                // volume before the new gain lands could only make the
                // output louder than either the old or the new level.
                // The write happens ONLY when the observed level is not
                // already the maximum — an unconditional pactl write on
                // every slider move makes the combine module rebalance
                // its slave routes (an audible artifact); a no-op write
                // is never issued.
                let mut max_failures = Vec::new();
                for target in targets {
                    // Skip ONLY on a CONFIRMED maximum: an unknown or
                    // failed read still writes (the enforcement never
                    // assumes the level).
                    let already_max = matches!(backend.sink_volume_percent(target), Ok(Some(100)));
                    if already_max {
                        continue;
                    }
                    if let Err(e) = backend.set_sink_volume_percent(target, 100) {
                        max_failures.push(format!("{target}: {e}"));
                    }
                }
                if !max_failures.is_empty() {
                    self.logger.warn(&format!(
                        "hardware-stage maximum enforcement failed ({}) — the software gain governs, but a leftover hardware level may double-attenuate",
                        max_failures.join("; ")
                    ));
                }
                self.logger.info(&format!(
                    "software gain {linear:.3} applied identically to both branches"
                ));
                VolumeMechanism::SoftwareBoth
            }
            Err(e) => {
                // The legacy path: pactl sink volume on both targets.
                {
                    let mut noted = self.legacy_noted.lock_recover();
                    if !*noted {
                        *noted = true;
                        self.logger.info(&format!(
                            "branch gain unavailable ({e}); using the pactl sink-volume path on both targets"
                        ));
                    }
                }
                let mut failures = Vec::new();
                for target in targets {
                    // The pactl path is percent-level.
                    let percent = asha_audio::routing::linear_to_percent(linear);
                    if let Err(e) = backend.set_sink_volume_percent(target, percent) {
                        failures.push(format!("{target}: {e}"));
                    }
                }
                if failures.is_empty() {
                    VolumeMechanism::LegacySinkVolume
                } else {
                    VolumeMechanism::Failed(failures.join("; "))
                }
            }
        }
    }

    /// The audio server restarted: the probe cache and any node
    /// volume state are stale (the reconstruction path re-applies).
    pub fn on_routing_restarted(&self) {
        self.state.lock_recover().probe = None;
    }
}
