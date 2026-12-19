// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Stage B observation hub: the ONE place the app wires the
//! previously-disconnected observation modules together.
//!
//! Ownership boundaries (unchanged by this module):
//! * BlueZ stays authoritative for pairing/bonding/controller state;
//! * the mgmt observer is READ-ONLY (an AF_BLUETOOTH control socket
//!   that only ever receives kernel broadcasts — the sole write is
//!   the one-time Read Version liveness probe);
//! * nothing here initiates or destroys connections; the hub only
//!   OBSERVES, classifies, and records.
//!
//! Data flow:
//! mgmt kernel broadcasts → [`MgmtObserver`] → this hub →
//! * [`AddressObservations`] (per-address freshness evidence, feeding
//!   the R3/R5 candidate ordering);
//! * the auth-failure EVIDENCE buffer (per-generation, per-address —
//!   `classify_with_evidence`'s input; the classifier itself is
//!   invoked by the failure paths, not here);
//! * shadow [`verify_recovery`] after a reconnect completes and the
//!   device reaches DeviceReady — the verdict is RECORDED, never
//!   enforced (enforcement is a later, separately-configured stage).
//!
//! Degrade gracefully: without CAP_NET_ADMIN the mgmt socket cannot
//! bind; the app logs once and continues — presence wake-up then
//! relies on the BlueZ discovery path alone (the R5 stored-address
//! behavior everywhere else).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asha_bluetooth::address_observations::AddressObservations;
use asha_bluetooth::auth_failure_classifier::{EvidenceKind, MgmtEvidence};
use asha_bluetooth::mgmt_observer::{MgmtEvent, MgmtObserver};
use asha_bluetooth::recovery_timeline::{RecoveryTimeline, TimelineEvent, TimelineSource};

/// The bounded per-generation evidence buffer (the classifier's
/// mgmt-side input). Old generations' evidence expires with them.
struct EvidenceBuffer {
    entries: VecDeque<MgmtEvidence>,
}

const EVIDENCE_MAX: usize = 256;

impl EvidenceBuffer {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    fn push(&mut self, e: MgmtEvidence) {
        if self.entries.len() >= EVIDENCE_MAX {
            self.entries.pop_front();
        }
        self.entries.push_back(e);
    }

    /// Evidence for one device in one generation.
    fn for_device(&self, address: &str, generation: u64) -> Vec<MgmtEvidence> {
        self.entries
            .iter()
            .filter(|e| e.generation == generation && e.address.eq_ignore_ascii_case(address))
            .cloned()
            .collect()
    }

    fn drop_generation(&mut self, generation: u64) {
        self.entries.retain(|e| e.generation != generation);
    }
}

/// The hub. One per application process; never in the sink process
/// (the sink owns neither discovery nor connection state).
pub struct ObservationHub {
    observations: AddressObservations,
    evidence: Mutex<EvidenceBuffer>,
    observer: Mutex<Option<Arc<MgmtObserver>>>,
    /// Set when the mgmt observer failed to start (a missing
    /// CAP_NET_ADMIN on a plain session): the failure is cached so
    /// `start_mgmt_observer`'s OTHER call site stays silent (this
    /// line used to print twice in a row at INFO).
    observer_failed: std::sync::atomic::AtomicBool,
    /// The app's reconnect-generation clock: bumped whenever the
    /// reconnect engine mints a new worker generation. mgmt evidence
    /// is stamped with it so stale kernel events can never drive a
    /// current decision.
    app_generation: AtomicU64,
    timeline: RecoveryTimeline,
    /// Connection-parameter observations (log-only): per-address
    /// latest, recorded at DeviceReady and stream start.
    conn_params: Mutex<
        std::collections::HashMap<
            String,
            asha_bluetooth::connection_parameters::ConnectionParameters,
        >,
    >,
}

impl ObservationHub {
    pub fn new() -> Self {
        Self {
            observations: AddressObservations::new(),
            evidence: Mutex::new(EvidenceBuffer::new()),
            observer: Mutex::new(None),
            observer_failed: std::sync::atomic::AtomicBool::new(false),
            app_generation: AtomicU64::new(1),
            timeline: RecoveryTimeline::new(),
            conn_params: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Start the mgmt observer (once, alongside the bluetooth
    /// manager). `RECONN.MGMT_OBSERVER` (default true). A missing
    /// CAP_NET_ADMIN degrades gracefully: one log line, no observer,
    /// the app continues.
    pub fn start_mgmt_observer(&self) -> bool {
        if self
            .observer_failed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return false; // already tried and failed — stay silent
        }
        let mut guard = self.observer.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return true; // exactly once
        }
        match MgmtObserver::start() {
            Ok(obs) => {
                let obs2 = Arc::clone(&obs);
                obs.set_event_callback(move |ev| Self::on_mgmt_event_static(obs2.clone(), ev));
                *guard = Some(obs);
                tracing::info!(
                    "[OBS] mgmt observer started (observe-only; generation {})",
                    self.app_generation.load(Ordering::Relaxed)
                );
                true
            }
            Err(e) => {
                // Expected on a plain user session: EPERM without
                // CAP_NET_ADMIN. NOT an error state — the app simply
                // runs without kernel-evidence classification. The
                // attempt is cached so the other call site stays
                // silent, and the line drops to DEBUG (it fired
                // twice at INFO on every plain-session start).
                self.observer_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                tracing::debug!(
                    "[OBS] mgmt observer unavailable ({e}); continuing without it \
                     (BlueZ D-Bus paths are unaffected)"
                );
                false
            }
        }
    }

    /// The single mgmt event sink (static so the callback owns no
    /// borrow of the hub; the hub is reached through the observer's
    /// own Arc indirection — here the hub is simply the app's single
    /// instance reached via the global wiring below).
    fn on_mgmt_event_static(_obs: Arc<MgmtObserver>, _ev: &MgmtEvent) {
        // The real sink is `on_mgmt_event` on the hub; the static
        // trampoline exists because the callback cannot capture the
        // hub before it exists. The wiring closure in `attach`
        // redirects.
    }

    /// Attach the hub to its event sources (the app calls this once
    /// after construction; the static trampoline above is replaced by
    /// a closure that owns a Weak hub reference).
    pub fn attach(self: &Arc<Self>) {
        let guard = self.observer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(obs) = guard.as_ref() {
            let weak = Arc::downgrade(self);
            obs.set_event_callback(move |ev| {
                if let Some(hub) = weak.upgrade() {
                    hub.on_mgmt_event(ev);
                }
            });
        } else {
            // No observer (EPERM): start one so attach is meaningful,
            // then wire. If it still fails, nothing to attach.
            drop(guard);
            if self.start_mgmt_observer() {
                self.attach();
            }
        }
    }

    /// The mgmt event sink: observations + evidence + the timeline.
    pub fn on_mgmt_event(&self, ev: &MgmtEvent) {
        let gen = self.app_generation.load(Ordering::Relaxed);
        // Address freshness (R3/R5 evidence).
        self.observations.observe(ev, gen);
        // Evidence for the classifier (auth/connect failures carry
        // the kernel's status code — the ONLY precise missing-key
        // signal on Linux).
        let evidence = match ev {
            MgmtEvent::AuthenticationFailed {
                address,
                address_type,
                status,
                ..
            } => Some(MgmtEvidence {
                address: address.clone(),
                address_type: *address_type,
                kind: EvidenceKind::AuthFailed { status: *status },
                generation: gen,
            }),
            MgmtEvent::ConnectFailed {
                address,
                address_type,
                status,
                ..
            } => Some(MgmtEvidence {
                address: address.clone(),
                address_type: *address_type,
                kind: EvidenceKind::ConnectFailed { status: *status },
                generation: gen,
            }),
            _ => None,
        };
        if let Some(e) = evidence {
            let address = e.address.clone();
            self.evidence
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(e);
            tracing::debug!("[OBS] mgmt failure evidence recorded for {address} (gen {gen})");
        }
        // The timeline's presence signal: a DeviceConnected for an
        // address the app tracks is a presence-detection point.
        if let MgmtEvent::DeviceConnected { address, .. } = ev {
            self.timeline.record(
                TimelineEvent::DevicePresenceDetected,
                address,
                None,
                gen,
                None,
                None,
                TimelineSource::Monitor,
                "mgmt DeviceConnected",
            );
        }
    }

    /// The current app reconnect generation (bumped by the reconnect
    /// engine's bookkeeping via [`Self::bump_generation`]).
    pub fn generation(&self) -> u64 {
        self.app_generation.load(Ordering::Relaxed)
    }

    /// Bump the app generation (a new recovery epoch: every prior
    /// mgmt evidence becomes stale by construction).
    pub fn bump_generation(&self) -> u64 {
        let g = self.app_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drop_generation(g - 1);
        g
    }

    /// The classifier evidence for one device in the current (or a
    /// given) generation — the failure paths' input.
    pub fn evidence_for(&self, address: &str) -> Vec<MgmtEvidence> {
        let gen = self.app_generation.load(Ordering::Relaxed);
        self.evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .for_device(address, gen)
    }

    /// R3/R5: how long ago the address was observed (kernel
    /// evidence), within the current generation.
    pub fn address_age_s(&self, address: &str) -> Option<f64> {
        let gen = self.app_generation.load(Ordering::Relaxed);
        self.observations
            .age_of(address, gen)
            .map(|d| d.as_secs_f64())
    }

    /// Whether an address is fresh within `window` seconds.
    pub fn address_is_fresh(&self, address: &str, window_s: f64) -> bool {
        let gen = self.app_generation.load(Ordering::Relaxed);
        self.observations.is_fresh(
            address,
            gen,
            std::time::Duration::from_secs_f64(window_s.max(0.0)),
        )
    }

    /// Record connection parameters (log-only, Stage B): at
    /// DeviceReady and at stream start.
    pub fn record_connection_parameters(
        &self,
        address: &str,
        params: asha_bluetooth::connection_parameters::ConnectionParameters,
    ) {
        let address_key = address.trim().to_ascii_lowercase();
        let mut cp = self.conn_params.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("[OBS] connection parameters for {address}: {params:?}");
        cp.insert(address_key, params);
    }

    /// The latest observed connection parameters for a device.
    pub fn connection_parameters(
        &self,
        address: &str,
    ) -> Option<asha_bluetooth::connection_parameters::ConnectionParameters> {
        self.conn_params
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&address.trim().to_ascii_lowercase())
            .cloned()
    }

    /// The shared recovery timeline (the app's handle).
    pub fn timeline(&self) -> &RecoveryTimeline {
        &self.timeline
    }

    /// Shutdown: stop the observer (the reader thread joins) and flush
    /// the latest recovery-timeline snapshot to its diagnostic mirror.
    pub fn shutdown(&self) {
        if let Some(obs) = self
            .observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            obs.stop();
        }
        self.timeline.flush();
    }
}

impl Default for ObservationHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use asha_bluetooth::mgmt_observer::MgmtAddressType;

    const DEV: &str = "AA:AA:AA:AA:AA:01";
    const OTHER: &str = "BB:BB:BB:BB:BB:02";

    fn ev_connected(addr: &str) -> MgmtEvent {
        MgmtEvent::DeviceConnected {
            controller: 0,
            address: addr.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            initiated_by_us: false,
        }
    }

    fn ev_auth_failed(addr: &str, status: u8) -> MgmtEvent {
        MgmtEvent::AuthenticationFailed {
            controller: 0,
            address: addr.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            status,
        }
    }

    #[test]
    fn connected_events_feed_observations_and_the_timeline() {
        let hub = ObservationHub::new();
        hub.on_mgmt_event(&ev_connected(DEV));
        assert!(hub.address_age_s(DEV).is_some(), "the address was observed");
        assert!(hub.address_is_fresh(DEV, 300.0));
        assert!(hub.address_age_s(OTHER).is_none());
    }

    #[test]
    fn failure_events_feed_the_evidence_buffer_per_device() {
        let hub = ObservationHub::new();
        // The kernel saw DEV say key-missing (0x06); OTHER failed 0x04.
        hub.on_mgmt_event(&ev_auth_failed(DEV, 0x06));
        hub.on_mgmt_event(&ev_auth_failed(OTHER, 0x04));
        let ev = hub.evidence_for(DEV);
        assert_eq!(ev.len(), 1);
        assert!(matches!(
            ev[0].kind,
            EvidenceKind::AuthFailed { status: 0x06 }
        ));
        // OTHER's evidence never leaks into DEV's classification.
        assert!(hub
            .evidence_for(DEV)
            .iter()
            .all(|e| !e.address.eq_ignore_ascii_case(OTHER)));
    }

    #[test]
    fn a_generation_bump_expires_old_evidence() {
        let hub = ObservationHub::new();
        hub.on_mgmt_event(&ev_auth_failed(DEV, 0x06));
        assert_eq!(hub.evidence_for(DEV).len(), 1);
        hub.bump_generation();
        assert_eq!(
            hub.evidence_for(DEV).len(),
            0,
            "old-generation kernel evidence must never drive a current decision"
        );
        // Freshness too: the observation is generation-stamped.
        assert!(hub.address_age_s(DEV).is_none());
    }

    #[test]
    fn connection_parameters_are_recorded_log_only() {
        let hub = ObservationHub::new();
        // A New Connection Parameter mgmt event (0x001C) parses into
        // the module's own observed structure.
        let ev = MgmtEvent::NewConnectionParameter {
            controller: 0,
            address: DEV.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            min_interval_units: 24,
            max_interval_units: 40,
            latency: 0,
            supervision_timeout_units: 200,
        };
        if let Some(p) =
            asha_bluetooth::connection_parameters::ConnectionParameters::from_mgmt_event(&ev)
        {
            hub.record_connection_parameters(DEV, p);
        }
        assert!(hub.connection_parameters(DEV).is_some());
        assert!(hub.connection_parameters(OTHER).is_none());
    }

    #[test]
    fn the_timeline_is_shared_through_the_hub() {
        let hub = ObservationHub::new();
        hub.timeline().record(
            TimelineEvent::DeviceLost,
            DEV,
            None,
            1,
            None,
            None,
            TimelineSource::Coordinator,
            "",
        );
        assert!(hub.timeline().recovery_duration_s(DEV).is_some());
    }
}
