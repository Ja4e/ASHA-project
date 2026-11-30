// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sharing-topology and channel-selection RUNTIME state — the
//! truthful bridge between the GUI, the configuration and the
//! routing backend.
//!
//! * [`SharingTopologyState`] separates the CONFIGURED sharing count
//!   (`AUDIO.SHARING_COUNT`, what the user asked for) from the ACTIVE
//!   count (the loopback branches the backend actually materialized).
//!   A change to the configured count is recorded immediately and
//!   marked pending; the topology itself only re-materializes at the
//!   next combiner start through the established recovery lifecycle
//!   (the coordinator's transitions — a server restart, a device
//!   reconnect — never a spinner callback). The active count is
//!   OBSERVED from the combiner's established branches after every
//!   start, monitor pass and stop; it is never derived from the
//!   configuration or the GUI spinner.
//! * [`ChannelSelectionState`] carries the LIVE channel modes (what
//!   the branches play — backend-confirmed) and the SAVED modes (what
//!   a restart loads). [`apply_channel_selection`] applies a mode
//!   live through the routing backend first and persists
//!   `AUDIO.CHAN1`/`AUDIO.CHAN2` only after the backend accepted it;
//!   a refused apply leaves both untouched, a failed save keeps the
//!   runtime change and records the error (retryable via
//!   [`retry_channel_save`] without reapplying the mode).
//!
//! None of this runs on the GTK thread and none of it is called from
//! a real-time audio callback: the GUI closures hand the work to the
//! short-lived workers (see `app/gui.rs`).

use std::sync::Mutex;

use asha_audio::routing::RoutingBackend;
use asha_core::channel::ChannelMode;

use crate::logging::Logger;
use crate::persistence::ChannelPersistenceSettings;

/// The dual-output architecture's supported sharing counts.
pub const MAX_SHARING_COUNT: u32 = 2;

/// The configured / active sharing count plus the pending and error
/// state. Shared behind a `Mutex` between the app's threads (the GUI
/// feed reads it; the combiner lifecycle observes into it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharingTopologyState {
    configured: u32,
    active: u32,
    error: Option<String>,
}

impl SharingTopologyState {
    /// Fresh state from the resolved configuration. Nothing is
    /// materialized yet, so the active count starts at 0 — the
    /// pending indicator shows until the first topology activation.
    pub fn from_configured(configured: u32) -> Self {
        SharingTopologyState {
            configured: configured.clamp(1, MAX_SHARING_COUNT),
            active: 0,
            error: None,
        }
    }

    pub fn configured(&self) -> u32 {
        self.configured
    }

    /// The topology the backend actually materialized.
    pub fn active(&self) -> u32 {
        self.active
    }

    /// A topology change is owed: the configured and active counts
    /// differ. True until the recovery lifecycle materializes the
    /// configured topology.
    pub fn pending(&self) -> bool {
        self.active != self.configured
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Record a new CONFIGURED count (the spinner's value). Only
    /// `1..=2` is accepted — a larger request is rejected explicitly
    /// (never silently truncated) and leaves the state unchanged.
    /// Recording the value never touches the running topology.
    pub fn set_configured(&mut self, count: u32) -> Result<(), String> {
        if !(1..=MAX_SHARING_COUNT).contains(&count) {
            return Err(format!(
                "sharing count {count} exceeds the architecture's two shared outputs; \
                 rejected (not truncated)"
            ));
        }
        self.configured = count;
        // A new intent supersedes the previous activation error; a
        // fresh one is reported by the next activation attempt.
        self.error = None;
        Ok(())
    }

    /// Record an activation/monitor failure without changing either
    /// count (the previous active topology stands where rollback
    /// supports it; the counts stay truthful).
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    /// The backend's observation: how many branches are established
    /// right now. Called after every combiner start, monitor pass and
    /// stop — the single source of the ACTIVE count. A successful
    /// convergence onto the configured count clears any stale
    /// activation error.
    pub fn observe_active(&mut self, active: u32) {
        self.active = active;
        if self.active == self.configured {
            self.error = None;
        }
    }
}

/// The LIVE and SAVED channel selections (`AUDIO.CHAN1`/`CHAN2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSelectionState {
    chan1: ChannelMode,
    chan2: ChannelMode,
    /// The pair as it stands in the configuration file (what a
    /// restart loads). Equal to the live pair while saves succeed.
    saved: (ChannelMode, ChannelMode),
    /// `Some(reason)` when the runtime change applied but the save
    /// failed (or was refused by an invalid file): the live mode is
    /// kept, the file is out of date, and a retry is owed.
    save_error: Option<String>,
}

impl ChannelSelectionState {
    pub fn new(chan1: ChannelMode, chan2: ChannelMode) -> Self {
        ChannelSelectionState {
            chan1,
            chan2,
            saved: (chan1, chan2),
            save_error: None,
        }
    }

    /// The LIVE mode of one side (side 1 = left, side 2 = right).
    pub fn live(&self, side1: bool) -> ChannelMode {
        if side1 {
            self.chan1
        } else {
            self.chan2
        }
    }

    /// The pair the configuration file carries.
    pub fn saved(&self) -> (ChannelMode, ChannelMode) {
        self.saved
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// A save is owed: a runtime-applied pair that the file does not
    /// carry yet (a failed save, or a save that never ran).
    pub fn save_owed(&self) -> bool {
        self.save_error.is_some() || self.saved != (self.chan1, self.chan2)
    }
}

/// What one channel-selection change came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelApplyOutcome {
    /// The backend accepted the mode and the pair was persisted.
    AppliedAndSaved,
    /// The backend accepted the mode; the save failed (the runtime
    /// change stands, the file is stale, a retry is owed).
    AppliedSaveFailed(String),
    /// The backend refused the live change: nothing changed, nothing
    /// was persisted.
    BackendRejected(String),
}

/// Apply one channel selection: LIVE through the routing backend
/// first, then — only on acceptance — persist BOTH keys in ONE atomic
/// write (a torn CHAN1/CHAN2 pair can never appear). Runs on a worker
/// thread (never the GTK thread, never a real-time callback).
///
/// `side1` selects the side (`true` = side 1 / `AUDIO.CHAN1`);
/// `source` is the branch's null-sink name (the branch the backend
/// resolves the mode through, e.g. `asha_null`).
pub fn apply_channel_selection(
    live: &Mutex<ChannelSelectionState>,
    make_backend: &dyn Fn() -> Box<dyn RoutingBackend>,
    settings: &ChannelPersistenceSettings,
    logger: &Logger,
    side1: bool,
    source: &str,
    mode: ChannelMode,
) -> ChannelApplyOutcome {
    // 1. The LIVE application (the existing pathway): the branch
    //    applies the mode at the next buffer — no restart, no ASHA
    //    interruption. A refusal changes nothing.
    let mut backend = make_backend();
    if let Err(e) = backend.set_branch_channel(source, mode) {
        logger.warn(&format!(
            "[COMBINER] channel selection for {source} not applied live ({e}); \
             it takes effect at the next routing start"
        ));
        return ChannelApplyOutcome::BackendRejected(e);
    }
    logger.info(&format!(
        "[COMBINER] {source} channel selection: {}",
        mode.as_str()
    ));

    // 2. The live state takes the confirmed mode BEFORE the save: the
    //    GUI refresh reflects the actual backend state even when the
    //    save fails.
    let pair = {
        let mut state = live.lock().unwrap();
        if side1 {
            state.chan1 = mode;
        } else {
            state.chan2 = mode;
        }
        (state.chan1, state.chan2)
    };

    // 3. Persist the confirmed pair. A failure keeps the runtime
    //    change (step 2) and records the retryable error.
    match crate::persistence::save_channels_to_config(
        settings,
        logger,
        pair.0.as_str(),
        pair.1.as_str(),
    ) {
        Ok(true) => {
            live.lock().unwrap().saved = pair;
            live.lock().unwrap().save_error = None;
            ChannelApplyOutcome::AppliedAndSaved
        }
        Ok(false) => {
            let reason = "the configuration was left unchanged (invalid or unexpected file layout)"
                .to_owned();
            live.lock().unwrap().save_error = Some(reason.clone());
            ChannelApplyOutcome::AppliedSaveFailed(reason)
        }
        Err(e) => {
            live.lock().unwrap().save_error = Some(e.clone());
            ChannelApplyOutcome::AppliedSaveFailed(e)
        }
    }
}

/// Retry a owed channel save WITHOUT reapplying the channel mode: the
/// live pair already stands on the backend; only the file catches up.
/// `Ok(true)` — saved this time; `Ok(false)` — nothing was owed (no
/// unnecessary work); `Err(reason)` — still failing.
pub fn retry_channel_save(
    live: &Mutex<ChannelSelectionState>,
    settings: &ChannelPersistenceSettings,
    logger: &Logger,
) -> Result<bool, String> {
    let (pair, owed) = {
        let state = live.lock().unwrap();
        ((state.chan1, state.chan2), state.save_owed())
    };
    if !owed {
        return Ok(false);
    }
    match crate::persistence::save_channels_to_config(
        settings,
        logger,
        pair.0.as_str(),
        pair.1.as_str(),
    ) {
        Ok(true) => {
            let mut state = live.lock().unwrap();
            state.saved = pair;
            state.save_error = None;
            Ok(true)
        }
        Ok(false) => {
            let reason = "the configuration was left unchanged (invalid or unexpected file layout)";
            live.lock().unwrap().save_error = Some(reason.to_owned());
            Err(reason.to_owned())
        }
        Err(e) => {
            live.lock().unwrap().save_error = Some(e.clone());
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::Logger;
    use asha_audio::routing::{
        CombineSpec, ForeignModule, LoopbackSpec, NullSpec, RoutingGateSnapshot, SinkInfo,
        SinkObservation, VolumeProbeReport,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A scripting backend for the channel flow: `set_branch_channel`
    /// records every call and fails on demand. The rest of the trait
    /// is inert (the flow under test never calls it).
    struct StubBackend {
        calls: Arc<Mutex<Vec<(String, ChannelMode)>>>,
        refuse: Arc<AtomicBool>,
    }

    impl RoutingBackend for StubBackend {
        fn id(&self) -> &'static str {
            "stub"
        }
        fn describe(&self) -> String {
            "stub".to_owned()
        }
        fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
            Ok(Vec::new())
        }
        fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
            Ok(Vec::new())
        }
        fn default_sink(&mut self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
            Ok(Vec::new())
        }
        fn create_null(&mut self, _spec: &NullSpec) -> Result<String, String> {
            Ok("1".to_owned())
        }
        fn create_loopback(&mut self, _spec: &LoopbackSpec) -> Result<String, String> {
            Ok("2".to_owned())
        }
        fn create_combined(&mut self, _spec: &CombineSpec) -> Result<String, String> {
            Ok("3".to_owned())
        }
        fn set_default_sink(&mut self, _sink: &str) -> Result<(), String> {
            Ok(())
        }
        fn sink_volume_percent(&mut self, _sink: &str) -> Result<Option<u32>, String> {
            Ok(None)
        }
        fn set_sink_volume_percent(&mut self, _sink: &str, _percent: u32) -> Result<(), String> {
            Ok(())
        }
        fn unload(&mut self, _id: &str) -> Result<(), String> {
            Ok(())
        }
        fn routing_gate_hold(&mut self) -> Result<u64, String> {
            Ok(1)
        }
        fn routing_gate_release(&mut self) -> Result<u64, String> {
            Ok(1)
        }
        fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
            Ok(RoutingGateSnapshot {
                generation: 1,
                branches: Vec::new(),
            })
        }
        fn set_branch_channel(&mut self, source: &str, mode: ChannelMode) -> Result<(), String> {
            self.calls.lock().unwrap().push((source.to_owned(), mode));
            if self.refuse.load(Ordering::SeqCst) {
                Err("branch channel selection is not supported by this backend".into())
            } else {
                Ok(())
            }
        }
        fn probe_output_volume(
            &mut self,
            _targets: &[String],
        ) -> Result<VolumeProbeReport, String> {
            Ok(VolumeProbeReport {
                targets: Vec::new(),
            })
        }
        fn observe_sink(&mut self, _name: &str) -> Result<Option<SinkObservation>, String> {
            Ok(None)
        }
    }

    fn temp_dir() -> PathBuf {
        // A function-local static is shared by all parallel tests. Creating a
        // fresh AtomicUsize on every call always returned zero and caused
        // tests to delete or overwrite one another's temporary directories.
        static NEXT_TEMP_DIR_ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "asha-sharing-topology-{}-{}",
            std::process::id(),
            NEXT_TEMP_DIR_ID.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn logger() -> Logger {
        Logger::new("COMBINER")
    }

    fn config_settings(dir: &std::path::Path, name: &str) -> ChannelPersistenceSettings {
        ChannelPersistenceSettings {
            config_path: dir.join(name).to_string_lossy().into_owned(),
            config_lock: true,
        }
    }

    // ---- SharingTopologyState ------------------------------------

    #[test]
    fn configured_changes_from_1_to_2_and_pending_is_derived() {
        let mut state = SharingTopologyState::from_configured(1);
        assert_eq!(state.configured(), 1);
        // Nothing materialized: pending even before any change.
        assert!(state.pending());
        // The backend materialized the single-output topology.
        state.observe_active(1);
        assert_eq!(state.active(), 1);
        assert!(!state.pending());
        // The user raises the configured count: pending appears, the
        // active count stays on the OLD topology until activation.
        state.set_configured(2).unwrap();
        assert_eq!(state.configured(), 2);
        assert_eq!(state.active(), 1, "active stays 1 until activation");
        assert!(state.pending());
        // The recovery lifecycle materializes the dual topology.
        state.observe_active(2);
        assert_eq!(state.active(), 2);
        assert!(!state.pending(), "pending cleared after activation");
    }

    #[test]
    fn failed_activation_keeps_the_active_count_and_reports() {
        let mut state = SharingTopologyState::from_configured(2);
        state.observe_active(2);
        state.set_configured(1).unwrap();
        // The activation attempt fails: the old topology stands, the
        // error is recorded, pending stays.
        state.set_error("audio combiner start outcome: TargetMissing");
        assert_eq!(state.active(), 2, "no false active update");
        assert!(state.pending());
        assert_eq!(
            state.error(),
            Some("audio combiner start outcome: TargetMissing")
        );
        // A later successful activation clears the error.
        state.observe_active(1);
        assert!(!state.pending());
        assert_eq!(state.error(), None);
    }

    #[test]
    fn invalid_sharing_counts_are_rejected_unchanged() {
        let mut state = SharingTopologyState::from_configured(2);
        state.observe_active(2);
        for bad in [0, 3, 9] {
            let err = state.set_configured(bad).unwrap_err();
            assert!(err.contains("rejected"), "{bad}: {err}");
        }
        assert_eq!(state.configured(), 2, "unchanged after the rejections");
        assert!(!state.pending());
        assert_eq!(state.error(), None);
    }

    #[test]
    fn a_failed_activation_never_releases_the_forwarding_gates() {
        // The sharing-count path NEVER touches the barrier: a failed
        // topology activation (the error recorded, the counts kept
        // truthful) leaves the forwarding gates exactly where the
        // established HOLD/RELEASE protocol put them — here: HELD.
        let loader = asha_config::loader::ConfigLoader::new(None, None, None, None).unwrap();
        let resolver = asha_config::ConfigResolver::new(loader);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let refuse = Arc::new(AtomicBool::new(false));
        let factory = {
            let calls = Arc::clone(&calls);
            let refuse = Arc::clone(&refuse);
            Arc::new(move || {
                Box::new(StubBackend {
                    calls: Arc::clone(&calls),
                    refuse: Arc::clone(&refuse),
                }) as Box<dyn RoutingBackend>
            })
        };
        let barrier = crate::app::combined_output::CombinedOutputBarrier::from_resolver(
            &resolver,
            factory,
            Logger::new("DUAL-BARRIER"),
        );
        crate::app::combined_output::engine_hold(&Some(Arc::clone(&barrier)), "test-held");
        assert!(barrier.status().held);
        // The failed activation observation: the error goes in, the
        // active count stays truthful — and the gates stay held.
        let mut state = SharingTopologyState::from_configured(2);
        state.observe_active(1);
        state.set_error("audio combiner start outcome: TargetMissing");
        assert!(state.pending());
        assert!(state.error().is_some());
        assert!(
            barrier.status().held,
            "the failed activation released nothing"
        );
        // The same for a configured-count rejection: no gate movement.
        state.set_configured(3).unwrap_err();
        assert!(barrier.status().held);
    }
    // ---- ChannelSelectionState + the apply flow -------------------

    #[test]
    fn backend_rejection_changes_nothing_and_does_not_persist() {
        let dir = temp_dir();
        let settings = config_settings(&dir, "rej.json");
        let live = Mutex::new(ChannelSelectionState::new(
            ChannelMode::Both,
            ChannelMode::Both,
        ));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let refuse = Arc::new(AtomicBool::new(true));
        let factory = || -> Box<dyn RoutingBackend> {
            Box::new(StubBackend {
                calls: Arc::clone(&calls),
                refuse: Arc::clone(&refuse),
            })
        };
        let outcome = apply_channel_selection(
            &live,
            &factory,
            &settings,
            &logger(),
            true,
            "asha_null",
            ChannelMode::LeftOnly,
        );
        assert_eq!(
            outcome,
            ChannelApplyOutcome::BackendRejected(
                "branch channel selection is not supported by this backend".into()
            )
        );
        // The live selection is unchanged and NOTHING was written.
        assert_eq!(live.lock().unwrap().live(true), ChannelMode::Both);
        assert!(!live.lock().unwrap().save_owed());
        assert!(!std::path::Path::new(&settings.config_path).exists());
        drop(outcome);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn successful_apply_persists_and_a_backend_refusal_afterwards_keeps_the_file() {
        let dir = temp_dir();
        let settings = config_settings(&dir, "ok.json");
        let live = Mutex::new(ChannelSelectionState::new(
            ChannelMode::Both,
            ChannelMode::Both,
        ));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let refuse = Arc::new(AtomicBool::new(false));
        let factory = || -> Box<dyn RoutingBackend> {
            Box::new(StubBackend {
                calls: Arc::clone(&calls),
                refuse: Arc::clone(&refuse),
            })
        };
        // Both sides persist INDEPENDENTLY — one write each.
        let log = logger();
        let out1 = apply_channel_selection(
            &live,
            &factory,
            &settings,
            &log,
            true,
            "asha_null",
            ChannelMode::LeftOnly,
        );
        assert_eq!(out1, ChannelApplyOutcome::AppliedAndSaved);
        let out2 = apply_channel_selection(
            &live,
            &factory,
            &settings,
            &log,
            false,
            "bt_null",
            ChannelMode::RightOnly,
        );
        assert_eq!(out2, ChannelApplyOutcome::AppliedAndSaved);
        assert_eq!(
            live.lock().unwrap().saved(),
            (ChannelMode::LeftOnly, ChannelMode::RightOnly)
        );
        // The file carries the pair (both keys, unrelated keys kept).
        let body = std::fs::read_to_string(&settings.config_path).unwrap();
        assert!(body.contains("\"CHAN1\": \"left\""), "{body}");
        assert!(body.contains("\"CHAN2\": \"right\""), "{body}");
        // A later backend refusal leaves the file as it stands.
        refuse.store(true, Ordering::SeqCst);
        let out3 = apply_channel_selection(
            &live,
            &factory,
            &settings,
            &log,
            true,
            "asha_null",
            ChannelMode::Both,
        );
        assert!(matches!(out3, ChannelApplyOutcome::BackendRejected(_)));
        let body = std::fs::read_to_string(&settings.config_path).unwrap();
        assert!(body.contains("\"CHAN1\": \"left\""), "{body}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_failure_reports_and_retry_does_not_reapply() {
        let dir = temp_dir();
        // A DIRECTORY at the config path: every write fails while it
        // stands, then the retry succeeds once it is removed.
        let settings = config_settings(&dir, "retry.json");
        let blocker = dir.join("retry.json");
        std::fs::create_dir(&blocker).unwrap();
        let live = Mutex::new(ChannelSelectionState::new(
            ChannelMode::Both,
            ChannelMode::Both,
        ));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let refuse = Arc::new(AtomicBool::new(false));
        let factory = || -> Box<dyn RoutingBackend> {
            Box::new(StubBackend {
                calls: Arc::clone(&calls),
                refuse: Arc::clone(&refuse),
            })
        };
        let log = logger();
        let out = apply_channel_selection(
            &live,
            &factory,
            &settings,
            &log,
            true,
            "asha_null",
            ChannelMode::LeftOnly,
        );
        assert!(
            matches!(out, ChannelApplyOutcome::AppliedSaveFailed(_)),
            "{out:?}"
        );
        // The RUNTIME change stands; the failure is reported.
        assert_eq!(live.lock().unwrap().live(true), ChannelMode::LeftOnly);
        assert!(live.lock().unwrap().save_error().is_some());
        assert!(live.lock().unwrap().save_owed());
        let backend_calls = calls.lock().unwrap().len();
        // Clear the blocker and retry: ONLY the save reruns.
        std::fs::remove_dir(&blocker).unwrap();
        assert_eq!(retry_channel_save(&live, &settings, &log), Ok(true));
        assert_eq!(
            calls.lock().unwrap().len(),
            backend_calls,
            "the retry did not reapply the channel mode"
        );
        assert_eq!(
            live.lock().unwrap().saved(),
            (ChannelMode::LeftOnly, ChannelMode::Both)
        );
        assert_eq!(live.lock().unwrap().save_error(), None);
        // Nothing owed anymore: the retry is a no-op.
        assert_eq!(retry_channel_save(&live, &settings, &log), Ok(false));
        std::fs::remove_dir_all(&dir).ok();
    }
}
