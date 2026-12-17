// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! First-run setup: event-driven ASHA candidate discovery, role
//! selection, explicit confirmation, shared manual pairing, canonical
//! config persistence, and the transition into normal management.
//!
//! The candidate store is a pure observer of the ONE Bluetooth
//! manager's event stream (never a second discovery worker). It accepts
//! only ASHA candidates — an ASHA Service Data advertisement or a
//! GATT-verified ASHA device (the five required characteristics /
//! DeviceReady) — and ignores arbitrary BLE devices and configured-name
//! matches that are not ASHA. Selection/role logic is pure and
//! unit-tested; the GUI/CLI actions only forward intent and run backend
//! I/O on named workers.

use std::collections::BTreeMap;

use asha_bluetooth::asha_advert::AshaAdvert;
use asha_bluetooth::manager::{BluetoothManager, ManagerEvent};
use asha_core::poison::PoisonPolicy;

use super::device_lifecycle::{
    parse_asha_props, AshaIdentity, Side, ASHA_READ_ONLY_PROPERTIES_UUID,
};
use super::manual_pairing::{AppManualPairProxy, ManualPairOutcome};
use super::*;

use asha_gui::original::{SetupCandidateModel, SetupModel, SetupRole};

/// The configured device identity lists (canonical config semantics:
/// names or saved MAC addresses).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfiguredDevices {
    pub primary: Vec<String>,
    pub secondary: Vec<String>,
}

impl ConfiguredDevices {
    pub fn from_lists(primary: Vec<String>, secondary: Vec<String>) -> Self {
        Self { primary, secondary }
    }

    pub fn has_any(&self) -> bool {
        !self.primary.is_empty() || !self.secondary.is_empty()
    }

    pub fn all_filters(&self) -> Vec<String> {
        self.primary
            .iter()
            .chain(self.secondary.iter())
            .cloned()
            .collect()
    }

    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for entry in &self.primary {
            lines.push(format!("Left / primary: {entry}"));
        }
        for entry in &self.secondary {
            lines.push(format!("Right / secondary: {entry}"));
        }
        lines
    }
}

/// The GATT-verified ASHA identity key: the FULL 8-byte HiSyncId plus
/// the ear side. Never derived from an advertisement's 4-byte prefix
/// alone (the prefix is a probable-candidate hint only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SetupIdentity {
    pub hi_sync_id: u64,
    pub side: Side,
}

impl From<&AshaIdentity> for SetupIdentity {
    fn from(identity: &AshaIdentity) -> Self {
        Self {
            hi_sync_id: identity.hi_sync_id,
            side: identity.side,
        }
    }
}

/// One device's explicit setup transaction outcome (pairing +
/// GATT identity verification + config save). The model is per-device:
/// a partial failure never collapses into a global "all succeeded" or
/// "all failed" claim, and a verified-successful device stays
/// recoverable (and is never paired twice on retry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupDeviceOutcome {
    Pending,
    Pairing,
    /// Paired/connected AND the full GATT ReadOnlyProperties identity
    /// was read and validated. Not yet committed to the config file
    /// (kept recoverable across a partial failure or config-write
    /// failure; a retry skips pairing/verification for this MAC).
    Verified {
        identity: SetupIdentity,
    },
    /// The config commit succeeded and includes this device.
    Saved {
        identity: SetupIdentity,
    },
    Failed {
        reason: String,
    },
    /// An unresolved pairing reply: sticky fail-closed globally.
    Unknown {
        reason: String,
    },
    Cancelled,
}

impl SetupDeviceOutcome {
    pub fn is_verified_success(&self) -> bool {
        matches!(self, Self::Verified { .. } | Self::Saved { .. })
    }

    pub fn identity(&self) -> Option<SetupIdentity> {
        match self {
            Self::Verified { identity } | Self::Saved { identity } => Some(*identity),
            _ => None,
        }
    }

    pub fn is_saved(&self) -> bool {
        matches!(self, Self::Saved { .. })
    }
}

/// One selected device's result row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupDeviceResult {
    pub mac: String,
    pub display_name: String,
    pub role: SetupRole,
    pub outcome: SetupDeviceOutcome,
}

/// One ASHA candidate observed through the manager event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCandidate {
    pub mac: String,
    pub alias: String,
    pub rssi: Option<i16>,
    pub battery: Option<u8>,
    pub advert: Option<AshaAdvert>,
    /// GATT-verified ASHA identity / five required characteristics.
    pub verified: bool,
    /// The full GATT-verified identity (None until ReadOnlyProperties
    /// was actually read; the advertisement prefix alone never fills
    /// this).
    pub identity: Option<SetupIdentity>,
    /// A probable full identity from the GATT-verified known-aids store
    /// matching this advert uniquely (still NOT verification of the
    /// current sighting: GATT must confirm the full identity).
    pub expected_identity: Option<SetupIdentity>,
    pub connected: bool,
    pub ready: bool,
}

impl SetupCandidate {
    pub fn display_name(&self) -> String {
        if self.alias.trim().is_empty() {
            self.mac.clone()
        } else {
            self.alias.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupPhase {
    #[default]
    Idle,
    Confirming,
    Pairing,
}

/// A validated selection ready for confirmation/save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupPlan {
    pub selections: Vec<(String, SetupRole, String)>,
    pub primary: Vec<String>,
    pub secondary: Vec<String>,
    pub confirm_lines: Vec<String>,
}

/// First-run/setup runtime state.
pub struct SetupState {
    pub candidates: BTreeMap<String, SetupCandidate>,
    pub roles: BTreeMap<String, SetupRole>,
    /// Explicit per-device transaction results (keyed by transport MAC
    /// for the current selection).
    pub device_results: BTreeMap<String, SetupDeviceResult>,
    /// Selection retention across a verified address rotation: a role
    /// chosen for a GATT-verified candidate is remembered under its
    /// stable identity, and restored when the same full identity is
    /// observed at a new transport address. Prefix-only matches NEVER
    /// populate this map.
    pub retained_roles: BTreeMap<SetupIdentity, SetupRole>,
    /// Verified-successful results retained across a temporary removal
    /// of a verified candidate (recoverable without duplicate Pair).
    pub retained_results: BTreeMap<SetupIdentity, SetupDeviceResult>,
    /// Old transport addresses superseded by a verified rotation: a
    /// stale advert-only event for one of these must not recreate the
    /// old candidate or steal the selection back.
    pub superseded_macs: BTreeMap<String, SetupIdentity>,
    /// Whether the setup/candidate panel is open (first-run starts open).
    pub open: bool,
    pub phase: SetupPhase,
    pub status_message: Option<String>,
    pub diagnostics: Option<String>,
    pub adapter_available: bool,
    pub adapter_error: Option<String>,
    pub discovery_requested: bool,
    /// Monotonic discovery-action generation: only the newest queued
    /// Start/Stop/Retry may update discovery status/intent; stale
    /// completions are rejected.
    pub discovery_generation: u64,
}

impl Default for SetupState {
    fn default() -> Self {
        Self {
            candidates: BTreeMap::new(),
            roles: BTreeMap::new(),
            device_results: BTreeMap::new(),
            retained_roles: BTreeMap::new(),
            retained_results: BTreeMap::new(),
            superseded_macs: BTreeMap::new(),
            open: true,
            phase: SetupPhase::Idle,
            status_message: None,
            diagnostics: None,
            adapter_available: true,
            adapter_error: None,
            discovery_requested: false,
            discovery_generation: 0,
        }
    }
}

impl SetupState {
    fn new_candidate(mac: &str) -> SetupCandidate {
        SetupCandidate {
            mac: mac.to_owned(),
            alias: String::new(),
            rssi: None,
            battery: None,
            advert: None,
            verified: false,
            identity: None,
            expected_identity: None,
            connected: false,
            ready: false,
        }
    }

    fn normalized_mac(mac: &str) -> String {
        mac.trim().to_ascii_lowercase()
    }

    fn identity_is_superseded(&self, mac: &str, known: Option<SetupIdentity>) -> bool {
        let Some(previous) = self
            .superseded_macs
            .get(&Self::normalized_mac(mac))
            .copied()
        else {
            return false;
        };
        // A stale advert-only event (or the same probable identity) for
        // a superseded address is ignored. A different verified full
        // identity proves a genuinely different device at that address.
        known.is_none() || known == Some(previous)
    }

    /// Assign a role while keeping the Left/Right/Monaural exclusivity
    /// invariants (used when migrating/restoring a retained role).
    fn assign_role_enforcing(&mut self, mac: &str, role: SetupRole) {
        match role {
            SetupRole::Unselected => {
                self.roles.remove(mac);
            }
            SetupRole::Monaural => {
                self.roles.clear();
                self.roles.insert(mac.to_owned(), role);
            }
            SetupRole::Left => {
                self.roles.retain(|other, assigned| {
                    other == mac || !matches!(assigned, SetupRole::Left | SetupRole::Monaural)
                });
                self.roles.insert(mac.to_owned(), role);
            }
            SetupRole::Right => {
                self.roles.retain(|other, assigned| {
                    other == mac || !matches!(assigned, SetupRole::Right | SetupRole::Monaural)
                });
                self.roles.insert(mac.to_owned(), role);
            }
        }
    }

    fn restore_identity_assets(&mut self, mac: &str, identity: SetupIdentity) -> bool {
        let mut changed = false;
        if !self.roles.contains_key(mac) {
            if let Some(role) = self.retained_roles.remove(&identity) {
                self.assign_role_enforcing(mac, role);
                changed = true;
            }
        } else {
            self.retained_roles.remove(&identity);
        }
        if !self.device_results.contains_key(mac) {
            if let Some(mut result) = self.retained_results.remove(&identity) {
                result.mac = mac.to_owned();
                if let Some(candidate) = self.candidates.get(mac) {
                    result.display_name = candidate.display_name();
                }
                if let Some(role) = self.roles.get(mac).copied() {
                    result.role = role;
                }
                self.device_results.insert(mac.to_owned(), result);
                changed = true;
            }
        } else {
            self.retained_results.remove(&identity);
        }
        changed
    }

    /// Remove any other candidate holding the SAME full verified
    /// identity after a rotation, migrating its selection and result to
    /// `new_mac` and marking the old address superseded. Different
    /// identities (even with similar names or the same advert prefix)
    /// are never collapsed.
    fn merge_verified_identity(&mut self, new_mac: &str, identity: SetupIdentity) -> bool {
        let old_mac = self
            .candidates
            .iter()
            .find(|(mac, c)| mac.as_str() != new_mac && c.identity == Some(identity))
            .map(|(mac, _)| mac.clone());
        let Some(old_mac) = old_mac else {
            return false;
        };
        let old_role = self.roles.remove(&old_mac);
        let old_result = self.device_results.remove(&old_mac);
        self.candidates.remove(&old_mac);
        self.superseded_macs
            .insert(Self::normalized_mac(&old_mac), identity);
        if let Some(role) = old_role {
            if !self.roles.contains_key(new_mac) {
                self.assign_role_enforcing(new_mac, role);
            }
        }
        if let Some(mut result) = old_result {
            result.mac = new_mac.to_owned();
            if let Some(candidate) = self.candidates.get(new_mac) {
                result.display_name = candidate.display_name();
            }
            if let Some(role) = self.roles.get(new_mac).copied() {
                result.role = role;
            }
            self.device_results.insert(new_mac.to_owned(), result);
        }
        true
    }

    /// Whether a device matches the ASHA candidate definition. An
    /// advertisement alone is accepted as a probable candidate (never
    /// treated as verified); a configured-name match without either an
    /// advertisement or GATT verification is ignored.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn observe_added(
        &mut self,
        mac: &str,
        alias: &str,
        connected: bool,
        rssi: i16,
        battery: Option<u8>,
        advert: Option<AshaAdvert>,
        asha_verified: bool,
    ) -> bool {
        self.observe_added_with_identity(
            mac,
            alias,
            connected,
            rssi,
            battery,
            advert,
            asha_verified,
            None,
            None,
        )
    }

    /// Identity-aware candidate update. `verified_identity` is present
    /// ONLY when the full GATT ReadOnlyProperties identity was read;
    /// `known_identity` is a probable full identity from the unique
    /// known-aid advert match (never sets `verified`).
    #[allow(clippy::too_many_arguments)]
    pub fn observe_added_with_identity(
        &mut self,
        mac: &str,
        alias: &str,
        connected: bool,
        rssi: i16,
        battery: Option<u8>,
        advert: Option<AshaAdvert>,
        asha_verified: bool,
        verified_identity: Option<AshaIdentity>,
        known_identity: Option<SetupIdentity>,
    ) -> bool {
        let verified_flag = asha_verified || verified_identity.is_some();
        if advert.is_none() && !verified_flag && verified_identity.is_none() {
            // A verified candidate is never erased by a non-ASHA
            // property update; an unverified entry is dropped.
            if self
                .candidates
                .get(mac)
                .is_some_and(|c| c.verified || c.identity.is_some())
            {
                return false;
            }
            let mut changed = self.candidates.remove(mac).is_some();
            changed |= self.roles.remove(mac).is_some();
            changed |= self.device_results.remove(mac).is_some();
            return changed;
        }
        if verified_identity.is_none() && self.identity_is_superseded(mac, known_identity) {
            return false;
        }
        if let Some(identity) = verified_identity {
            let id = SetupIdentity::from(&identity);
            return self
                .observe_verified_added_fields(mac, alias, connected, rssi, battery, advert, id);
        }
        let existing = self.candidates.get(mac).cloned();
        let mut old = existing.clone().unwrap_or_else(|| Self::new_candidate(mac));
        let alias_value = if alias.trim().is_empty() {
            old.alias.clone()
        } else {
            alias.to_owned()
        };
        let expected_identity = if old.verified {
            old.expected_identity
        } else if old.expected_identity.is_some() && old.advert == advert {
            known_identity.or(old.expected_identity)
        } else {
            known_identity
        };
        if old
            .expected_identity
            .is_some_and(|e| known_identity.is_some_and(|k| e != k))
            && !old.verified
        {
            // A different probable known identity for the same MAC
            // means this is a different sighting; its earlier retained
            // result (if any) no longer applies.
            self.device_results.remove(mac);
        }
        let candidate = SetupCandidate {
            mac: mac.to_owned(),
            alias: alias_value,
            rssi: (rssi != 0).then_some(rssi),
            battery,
            advert: advert.or(old.advert.take()),
            verified: verified_flag || old.verified,
            identity: old.identity,
            expected_identity,
            connected,
            ready: old.ready && connected,
        };
        let changed = existing.as_ref() != Some(&candidate);
        self.candidates.insert(mac.to_owned(), candidate);
        let mut restored = false;
        if existing.is_none() {
            if let Some(id) = known_identity {
                // An advertisement matching a known identity may
                // recover the user's ROLE selection, but never a
                // verified/saved result: GATT must re-verify this
                // sighting before it can be treated as verified.
                if !self.roles.contains_key(mac) {
                    if let Some(role) = self.retained_roles.remove(&id) {
                        self.assign_role_enforcing(mac, role);
                        restored = true;
                    }
                }
            }
        }
        changed || restored
    }

    /// A DeviceReady event (GATT-verified ASHA identity). Kept for the
    /// original unit-test surface: identity is unknown here, so the
    /// candidate is marked verified/ready (legacy behavior).
    #[allow(dead_code)]
    pub fn observe_ready(
        &mut self,
        mac: &str,
        alias: Option<&str>,
        rssi: Option<i16>,
        battery: Option<u8>,
    ) -> bool {
        let existing = self.candidates.get(mac).cloned();
        let mut old = existing.clone().unwrap_or_else(|| Self::new_candidate(mac));
        let alias_value = alias
            .filter(|a| !a.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or(old.alias);
        let candidate = SetupCandidate {
            mac: mac.to_owned(),
            alias: alias_value,
            rssi: rssi.or(old.rssi),
            battery: battery.or(old.battery),
            advert: old.advert.take(),
            verified: true,
            identity: old.identity,
            expected_identity: old.expected_identity,
            connected: true,
            ready: true,
        };
        let changed = existing.as_ref() != Some(&candidate);
        self.candidates.insert(mac.to_owned(), candidate);
        changed
    }

    /// A DeviceReady event WITH the full GATT-verified identity. This is
    /// the only event that establishes `verified` in the live app path.
    pub fn observe_verified(
        &mut self,
        mac: &str,
        alias: Option<&str>,
        rssi: Option<i16>,
        battery: Option<u8>,
        identity: AshaIdentity,
    ) -> bool {
        self.observe_verified_added_fields(
            mac,
            alias.unwrap_or(""),
            true,
            rssi.unwrap_or(0),
            battery,
            None,
            SetupIdentity::from(&identity),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_verified_added_fields(
        &mut self,
        mac: &str,
        alias: &str,
        connected: bool,
        rssi: i16,
        battery: Option<u8>,
        advert: Option<AshaAdvert>,
        identity: SetupIdentity,
    ) -> bool {
        // A genuinely different verified identity at a superseded
        // address clears the tombstone; the same one stays ignored if
        // a newer current candidate already holds it.
        if let Some(previous) = self
            .superseded_macs
            .get(&Self::normalized_mac(mac))
            .copied()
        {
            if previous == identity
                && self
                    .candidates
                    .values()
                    .any(|c| c.mac != mac && c.identity == Some(identity))
            {
                return false;
            }
            self.superseded_macs.remove(&Self::normalized_mac(mac));
        }
        let existing = self.candidates.get(mac).cloned();
        let mut old = existing.clone().unwrap_or_else(|| Self::new_candidate(mac));
        let alias_value = if alias.trim().is_empty() {
            old.alias.clone()
        } else {
            alias.to_owned()
        };
        let old_identity = old.identity;
        let candidate = SetupCandidate {
            mac: mac.to_owned(),
            alias: alias_value,
            rssi: (rssi != 0).then_some(rssi).or(old.rssi),
            battery: battery.or(old.battery),
            advert: advert.or(old.advert.take()),
            verified: true,
            identity: Some(identity),
            expected_identity: old.expected_identity,
            connected: connected || old.connected,
            ready: connected || old.ready,
        };
        let changed_fields = existing.as_ref() != Some(&candidate);
        if old_identity.is_some_and(|prev| prev != identity) {
            self.device_results.remove(mac);
        }
        self.candidates.insert(mac.to_owned(), candidate);
        let mut changed = changed_fields;
        if old_identity != Some(identity) {
            changed |= self.merge_verified_identity(mac, identity);
            changed |= self.restore_identity_assets(mac, identity);
        }
        changed
    }

    pub fn observe_disconnected(&mut self, mac: &str) -> bool {
        let Some(candidate) = self.candidates.get_mut(mac) else {
            return false;
        };
        let changed = candidate.connected || candidate.ready;
        candidate.connected = false;
        candidate.ready = false;
        changed
    }

    pub fn observe_removed(&mut self, mac: &str) -> bool {
        let removed = self.candidates.remove(mac);
        let mut changed = removed.is_some();
        let role = self.roles.remove(mac);
        changed |= role.is_some();
        let result = self.device_results.remove(mac);
        changed |= result.is_some();
        if let Some(candidate) = removed {
            if let Some(identity) = candidate.identity {
                if let Some(role) = role {
                    if role != SetupRole::Unselected {
                        // Selection retention is keyed by the FULL
                        // GATT-verified identity only.
                        self.retained_roles.insert(identity, role);
                    }
                }
                if let Some(result) = result {
                    if result.outcome.is_verified_success() {
                        self.retained_results.insert(identity, result);
                    }
                }
            }
        }
        if changed && self.phase == SetupPhase::Confirming {
            self.phase = SetupPhase::Idle;
            self.status_message = Some(
                "A selected hearing aid disappeared; review the selection and try again."
                    .to_owned(),
            );
        }
        changed
    }

    pub fn observe_bluez_restarted(&mut self, current: Vec<SetupCandidate>) -> bool {
        let old_candidates = self.candidates.clone();
        let old_roles = self.roles.clone();
        let old_results = self.device_results.clone();
        let mut new_map = BTreeMap::new();
        for candidate in current {
            if candidate.verified || candidate.advert.is_some() {
                new_map.insert(candidate.mac.clone(), candidate);
            }
        }
        // Preserve roles/results by same MAC, then by the SAME full
        // verified identity (never by advert prefix or name).
        self.roles.clear();
        self.device_results.clear();
        for (mac, candidate) in &new_map {
            if let Some(role) = old_roles.get(mac).copied() {
                self.assign_role_enforcing(mac, role);
            } else if let Some(identity) = candidate.identity {
                if let Some(role) = self.retained_roles.remove(&identity) {
                    self.assign_role_enforcing(mac, role);
                } else if let Some((old_mac, _)) = old_candidates
                    .iter()
                    .find(|(old_mac, old)| *old_mac != mac && old.identity == Some(identity))
                {
                    if let Some(role) = old_roles.get(old_mac).copied() {
                        self.assign_role_enforcing(mac, role);
                    }
                }
            }
            if let Some(result) = old_results.get(mac).cloned() {
                self.device_results.insert(mac.clone(), result);
            } else if let Some(identity) = candidate.identity {
                if let Some(mut result) = self.retained_results.remove(&identity) {
                    result.mac = mac.clone();
                    result.display_name = candidate.display_name();
                    if let Some(role) = self.roles.get(mac).copied() {
                        result.role = role;
                    }
                    self.device_results.insert(mac.clone(), result);
                }
            }
        }
        // Retain roles for verified identities that vanished.
        for (old_mac, role) in old_roles {
            if !new_map.contains_key(&old_mac) {
                if let Some(old) = old_candidates.get(&old_mac) {
                    if let Some(identity) = old.identity {
                        if role != SetupRole::Unselected {
                            self.retained_roles.insert(identity, role);
                        }
                    }
                }
            }
        }
        let old = std::mem::replace(&mut self.candidates, new_map);
        let changed = old != self.candidates;
        if self.phase == SetupPhase::Confirming && self.selected_plan().is_err() {
            self.phase = SetupPhase::Idle;
            self.status_message =
                Some("A selected hearing aid disappeared; review the selection again.".to_owned());
        }
        changed
    }

    pub fn observe_adapter(&mut self, available: bool, error: Option<String>) -> bool {
        let changed = self.adapter_available != available || self.adapter_error != error;
        self.adapter_available = available;
        self.adapter_error = error;
        if !available {
            if !self.candidates.is_empty() || !self.roles.is_empty() {
                self.candidates.clear();
                self.roles.clear();
                self.device_results.clear();
                self.retained_roles.clear();
                self.retained_results.clear();
                self.superseded_macs.clear();
            }
            if self.phase == SetupPhase::Confirming {
                self.phase = SetupPhase::Idle;
                self.status_message =
                    Some("Bluetooth adapter unavailable; selection was cleared.".to_owned());
            }
        }
        changed
    }

    /// Assign one candidate's role. Enforces at most one Left, one
    /// Right, and Monaural exclusive with any other selection.
    pub fn set_role(&mut self, mac: &str, role: SetupRole) -> bool {
        if !self.candidates.contains_key(mac) {
            return false;
        }
        let previous = self
            .roles
            .get(mac)
            .copied()
            .unwrap_or(SetupRole::Unselected);
        if previous == role {
            return false;
        }
        self.assign_role_enforcing(mac, role);
        // A role change invalidates a previous pair/save result for
        // this device (the user is reconfiguring it).
        self.device_results.remove(mac);
        if let Some(identity) = self.candidates.get(mac).and_then(|c| c.identity) {
            self.retained_roles.remove(&identity);
        }
        if self.phase == SetupPhase::Confirming {
            self.phase = SetupPhase::Idle;
        }
        true
    }

    /// Validate the current selection and build the canonical device
    /// lists plus confirmation summary.
    pub fn selected_plan(&self) -> Result<SetupPlan, String> {
        let mut selections: Vec<(String, SetupRole, String)> = Vec::new();
        for (mac, role) in &self.roles {
            if *role == SetupRole::Unselected {
                continue;
            }
            let Some(candidate) = self.candidates.get(mac) else {
                return Err(format!(
                    "Selected hearing aid {mac} is no longer available; review the candidate list."
                ));
            };
            if candidate.advert.is_none() && !candidate.verified {
                return Err(format!(
                    "{} ({mac}) is not a compatible ASHA hearing aid.",
                    candidate.display_name()
                ));
            }
            selections.push((mac.clone(), *role, candidate.display_name()));
        }
        if selections.is_empty() {
            return Err(
                "Select at least one hearing aid and assign Left, Right, or Monaural.".to_owned(),
            );
        }
        // Deterministic order: Left, Right, Monaural, then MAC.
        let role_rank = |r: SetupRole| match r {
            SetupRole::Left => 0,
            SetupRole::Right => 1,
            SetupRole::Monaural => 2,
            SetupRole::Unselected => 3,
        };
        selections.sort_by(|a, b| (role_rank(a.1), &a.0).cmp(&(role_rank(b.1), &b.0)));
        if selections.iter().any(|(_, r, _)| *r == SetupRole::Monaural) && selections.len() > 1 {
            return Err(
                "Monaural selects a single hearing aid; deselect the others or use Left/Right."
                    .to_owned(),
            );
        }
        if selections
            .iter()
            .filter(|(_, r, _)| *r == SetupRole::Left)
            .count()
            > 1
            || selections
                .iter()
                .filter(|(_, r, _)| *r == SetupRole::Right)
                .count()
                > 1
        {
            return Err("Assign at most one Left and one Right hearing aid.".to_owned());
        }
        let primary: Vec<String> = selections
            .iter()
            .filter(|(_, r, _)| matches!(r, SetupRole::Left | SetupRole::Monaural))
            .map(|(mac, _, _)| mac.clone())
            .collect();
        let secondary: Vec<String> = selections
            .iter()
            .filter(|(_, r, _)| *r == SetupRole::Right)
            .map(|(mac, _, _)| mac.clone())
            .collect();
        if primary.is_empty() {
            return Err(
                "Assign the selected aid as Left (primary) or Monaural; a Right (secondary) aid \
                 needs a primary aid."
                    .to_owned(),
            );
        }
        let confirm_lines = selections
            .iter()
            .map(|(mac, role, name)| format!("{name} ({mac}) — {}", role.label()))
            .collect();
        Ok(SetupPlan {
            selections,
            primary,
            secondary,
            confirm_lines,
        })
    }

    /// Build the GUI setup model snapshot.
    pub fn model(&self, configured: &ConfiguredDevices, discovery_owned: bool) -> SetupModel {
        let configured_any = configured.has_any();
        let candidates: Vec<SetupCandidateModel> = self
            .candidates
            .values()
            .map(|c| {
                let role = self
                    .roles
                    .get(&c.mac)
                    .copied()
                    .unwrap_or(SetupRole::Unselected);
                SetupCandidateModel {
                    mac: c.mac.clone(),
                    display_name: c.display_name(),
                    alias: c.alias.clone(),
                    rssi: c.rssi,
                    battery: c.battery,
                    advert_prefix: c.advert.map(|a| a.prefix_le()),
                    advert_right: c.advert.map(|a| a.right),
                    advert_binaural: c.advert.map(|a| a.binaural),
                    verified: c.verified,
                    connected: c.connected,
                    ready: c.ready,
                    role,
                }
            })
            .collect();
        let searching = self.discovery_requested || discovery_owned;
        let discovery_status = if !self.adapter_available {
            "Bluetooth adapter unavailable. Check Bluetooth and adapter power, then Retry discovery."
                .to_owned()
        } else if searching {
            "Searching for nearby ASHA hearing aids…".to_owned()
        } else {
            "Discovery stopped. Start discovery to search for nearby ASHA hearing aids.".to_owned()
        };
        let empty_hint = if !self.adapter_available {
            Some(
                "The Bluetooth adapter could not be used. Run Diagnostics for adapter/service \
                 details, then Retry discovery after fixing it."
                    .to_owned(),
            )
        } else if candidates.is_empty() && searching {
            Some(
                "No compatible ASHA hearing aids found yet. Make sure your hearing aids are \
                 powered on, in pairing mode, and close to this computer; use Retry discovery \
                 after waking them."
                    .to_owned(),
            )
        } else if candidates.is_empty() {
            Some(
                "No candidates yet. Start discovery and put your hearing aids in pairing mode. If \
                 they still do not appear, check that Bluetooth is enabled and the adapter is \
                 powered, then run Diagnostics."
                    .to_owned(),
            )
        } else {
            None
        };
        let instructions = vec![
            if configured_any {
                "Reconfigure hearing aids: select the devices to manage and assign their roles."
                    .to_owned()
            } else {
                "No hearing aids are configured yet. Start discovery and select the hearing aids \
                 you want to use."
                    .to_owned()
            },
            "ASHA Manager lists only Bluetooth LE hearing aids that advertise the ASHA service \
             (UUID FDF0) or expose the five ASHA GATT characteristics. Other Bluetooth devices \
             are ignored."
                .to_owned(),
            "Put your hearing aids in pairing mode and keep them near this computer. Pairing is \
             never automatic: review your selection and confirm before anything is paired or \
             saved."
                .to_owned(),
            "If a hearing aid does not appear: check adapter power, move closer, wake it in \
             pairing mode, and use Retry discovery. Diagnostics reports adapter and service \
             details."
                .to_owned(),
        ];
        let (confirm_prompt, confirm_lines) = if self.phase == SetupPhase::Confirming {
            match self.selected_plan() {
                Ok(plan) => (
                    Some(format!(
                        "Confirm pairing and saving {} hearing aid(s) to the configuration:",
                        plan.selections.len()
                    )),
                    plan.confirm_lines,
                ),
                Err(reason) => (Some(reason), Vec::new()),
            }
        } else {
            (None, Vec::new())
        };
        SetupModel {
            visible: !configured_any || self.open,
            open: self.open,
            configured: configured_any,
            configured_lines: configured.summary_lines(),
            discovery_requested: self.discovery_requested,
            discovery_owned,
            discovery_status,
            adapter_available: self.adapter_available,
            adapter_error: self.adapter_error.clone(),
            instructions,
            candidates,
            empty_hint,
            confirm_prompt,
            confirm_lines,
            status_message: self.status_message.clone(),
            diagnostics_text: self.diagnostics.clone(),
            busy: self.phase == SetupPhase::Pairing,
        }
    }
}

/// The single serialized setup-discovery action worker. One FIFO
/// queue guarantees Start/Stop/Retry execute in the user's order (a
/// stale action can never complete out of order and overwrite a newer
/// action's state); the generation guard rejects stale completions.
pub(super) struct SetupDiscoveryWorker {
    tx: std::sync::mpsc::Sender<DiscoveryCommand>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscoveryMode {
    Start,
    Stop,
    Retry,
}

struct DiscoveryCommand {
    mode: DiscoveryMode,
    generation: u64,
}

enum SetupVerifyOutcome {
    Verified(AshaIdentity),
    Failed(String),
    Cancelled,
}

#[derive(Clone)]
struct SetupExpected {
    identity: Option<SetupIdentity>,
    advert: Option<AshaAdvert>,
}

fn verify_setup_identity(
    manager: &BluetoothManager,
    mac: &str,
    expected: &SetupExpected,
    cancelled: &dyn Fn() -> bool,
    timeout_s: f64,
    slice_s: f64,
) -> SetupVerifyOutcome {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_s.max(0.001));
    let slice = Duration::from_secs_f64(slice_s.clamp(0.01, 0.5));
    loop {
        if cancelled() {
            return SetupVerifyOutcome::Cancelled;
        }
        let failure_message =
            match manager.read_characteristic(mac, ASHA_READ_ONLY_PROPERTIES_UUID, Some(1.0)) {
                Ok(blob) => match parse_asha_props(mac, &blob) {
                    Some(identity) => {
                        if let Some(expected_identity) = expected.identity {
                            let got = SetupIdentity::from(&identity);
                            if got != expected_identity {
                                return SetupVerifyOutcome::Failed(format!(
                                    "GATT identity {:x}/{} does not match the expected identity \
                                 {:x}/{} (no stale MAC/prefix may override a verified identity)",
                                    identity.hi_sync_id,
                                    identity.side.name(),
                                    expected_identity.hi_sync_id,
                                    expected_identity.side.name()
                                ));
                            }
                        }
                        if let Some(advert) = expected.advert {
                            let advert_side = if advert.right {
                                Side::Right
                            } else {
                                Side::Left
                            };
                            if identity.side != advert_side
                                || advert.prefix_le() != (identity.hi_sync_id as u32)
                            {
                                return SetupVerifyOutcome::Failed(format!(
                                    "GATT identity {:x}/{} does not match the advertised ASHA \
                                 side/prefix",
                                    identity.hi_sync_id,
                                    identity.side.name()
                                ));
                            }
                        }
                        return SetupVerifyOutcome::Verified(identity);
                    }
                    None => {
                        return SetupVerifyOutcome::Failed(format!(
                            "GATT ReadOnlyProperties for {mac} returned {} byte(s), not a valid \
                         17-byte ASHA identity; refusing to save an unverified device",
                            blob.len()
                        ))
                    }
                },
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("no characteristic") || msg.contains("UnknownObject") {
                        format!("ASHA GATT identity characteristic unavailable for {mac}: {msg}")
                    } else if msg.contains("UnknownMethod") {
                        format!("ASHA GATT identity read unsupported for {mac}: {msg}")
                    } else {
                        format!("GATT identity read failed for {mac}: {msg}")
                    }
                }
            };
        if cancelled() {
            return SetupVerifyOutcome::Cancelled;
        }
        let now = Instant::now();
        if now >= deadline {
            return SetupVerifyOutcome::Failed(format!(
                "{failure_message} (timed out after {:.1}s waiting for ServicesResolved/GATT)",
                timeout_s.max(0.001)
            ));
        }
        // Event-driven wake on Device1 property changes, with the
        // configured missed-signal safety slice.
        let remaining = deadline.saturating_duration_since(now);
        manager
            .gatt_handle()
            .device_watch()
            .wait(slice.min(remaining));
    }
}

fn result_line(result: &SetupDeviceResult) -> String {
    let detail = match &result.outcome {
        SetupDeviceOutcome::Pending => "not attempted".to_owned(),
        SetupDeviceOutcome::Pairing => "pairing in progress".to_owned(),
        SetupDeviceOutcome::Verified { identity } => format!(
            "paired and GATT-verified (ASHA identity {:x}/{}) — not yet saved",
            identity.hi_sync_id,
            identity.side.name()
        ),
        SetupDeviceOutcome::Saved { identity } => format!(
            "saved to configuration (GATT-verified ASHA identity {:x}/{})",
            identity.hi_sync_id,
            identity.side.name()
        ),
        SetupDeviceOutcome::Failed { reason } => format!("failed: {reason}"),
        SetupDeviceOutcome::Unknown { reason } => {
            format!(
                "pairing outcome unknown ({reason}) — further pairing attempts are disabled \
                 (fail-closed)"
            )
        }
        SetupDeviceOutcome::Cancelled => "cancelled".to_owned(),
    };
    format!(
        "{} ({}) [{}]: {detail}",
        result.display_name,
        result.mac,
        result.role.label()
    )
}

fn render_results_summary(headline: &str, results: &[SetupDeviceResult]) -> String {
    let mut text = headline.to_owned();
    for result in results {
        text.push('\n');
        text.push_str("- ");
        text.push_str(&result_line(result));
    }
    text
}

impl Application {
    /// Current configured device identity lists (live state).
    pub fn configured_devices(&self) -> ConfiguredDevices {
        self.configured_devices.lock_recover().clone()
    }

    /// Explicit per-device setup transaction results (current state).
    pub fn setup_device_results(&self) -> Vec<SetupDeviceResult> {
        self.setup
            .lock_recover()
            .device_results
            .values()
            .cloned()
            .collect()
    }

    /// Human-readable (mac, outcome line) pairs for the setup
    /// transaction (diagnostics/tests without exposing internal enums).
    pub fn setup_device_outcome_lines(&self) -> Vec<(String, String)> {
        self.setup
            .lock_recover()
            .device_results
            .values()
            .map(|result| (result.mac.clone(), result_line(result)))
            .collect()
    }

    pub(super) fn setup_visible(&self) -> bool {
        !self.configured_devices.lock_recover().has_any() || self.setup.lock_recover().open
    }

    /// Build the setup/empty-state model snapshot for the GUI feed.
    pub fn setup_model(&self) -> SetupModel {
        let configured = self.configured_devices.lock_recover().clone();
        let discovery_owned = self.manager().is_some_and(|m| m.discovery_owned());
        self.setup
            .lock_recover()
            .model(&configured, discovery_owned)
    }

    pub(super) fn setup_publish_refresh(&self) {
        self.event_bus
            .publish(&asha_core::events::Event::DeviceTelemetry { mac: String::new() });
    }

    /// Update the candidate store from the ONE manager event stream.
    /// Returns true when setup state changed (the caller publishes a
    /// GUI refresh). Reads the GATT identity itself for DeviceReady so
    /// callers that do not pre-read remain correct.
    #[allow(dead_code)]
    pub(super) fn setup_on_manager_event(self: &Arc<Self>, event: &ManagerEvent) -> bool {
        let identity = match event {
            ManagerEvent::DeviceReady { mac, .. } => self
                .manager()
                .and_then(|m| crate::app::device_lifecycle::read_asha_identity(&m, mac)),
            _ => None,
        };
        self.setup_on_manager_event_with_identity(event, identity.as_ref())
    }

    /// Identity-aware event handler: the caller may pass the already
    /// read DeviceReady identity (one GATT read, shared with the
    /// lifecycle/known-aids recording).
    pub(super) fn setup_on_manager_event_with_identity(
        self: &Arc<Self>,
        event: &ManagerEvent,
        verified_identity: Option<&AshaIdentity>,
    ) -> bool {
        let manager = self.manager();
        let changed = match event {
            ManagerEvent::DeviceAdded {
                mac,
                alias,
                connected,
                rssi,
                battery,
                advert,
            } => {
                let tracked_identity = self.device_lifecycle.lock_recover().identity(mac).cloned();
                let known_identity = advert.and_then(|advert| {
                    let side = if advert.right {
                        Side::Right
                    } else {
                        Side::Left
                    };
                    match self
                        .known_aids_resolver
                        .resolve_advert(advert.hi_sync_prefix, side)
                    {
                        crate::app::known_aids_resolver::AdvertResolution::Matched { aid } => {
                            Some(SetupIdentity {
                                hi_sync_id: aid.hi_sync_id,
                                side: aid.side,
                            })
                        }
                        _ => None,
                    }
                });
                let tracked = manager.as_ref().and_then(|m| m.device(mac));
                let asha_verified =
                    tracked.as_ref().is_some_and(|d| d.is_asha()) || tracked_identity.is_some();
                self.setup.lock_recover().observe_added_with_identity(
                    mac,
                    alias,
                    *connected,
                    *rssi,
                    *battery,
                    *advert,
                    asha_verified,
                    tracked_identity,
                    known_identity,
                )
            }
            ManagerEvent::DeviceReady { mac, .. } => {
                let tracked = manager.as_ref().and_then(|m| m.device(mac));
                let alias = tracked.as_ref().map(|d| d.alias.clone());
                let rssi = tracked.as_ref().map(|d| d.rssi).filter(|r| *r != 0);
                let battery = tracked.as_ref().and_then(|d| d.battery);
                let mut state = self.setup.lock_recover();
                if let Some(identity) = verified_identity {
                    state.observe_verified(mac, alias.as_deref(), rssi, battery, identity.clone())
                } else {
                    // DeviceReady without a readable full ASHA identity
                    // is NOT verification: refresh only telemetry and
                    // never mark the candidate verified.
                    if let Some(candidate) = state.candidates.get_mut(mac) {
                        let mut changed = false;
                        if let Some(a) = alias.filter(|a| !a.trim().is_empty()) {
                            if candidate.alias != a {
                                candidate.alias = a;
                                changed = true;
                            }
                        }
                        if let Some(r) = rssi {
                            if candidate.rssi != Some(r) {
                                candidate.rssi = Some(r);
                                changed = true;
                            }
                        }
                        if let Some(b) = battery {
                            if candidate.battery != Some(b) {
                                candidate.battery = Some(b);
                                changed = true;
                            }
                        }
                        changed
                    } else {
                        false
                    }
                }
            }
            ManagerEvent::DeviceDisconnected { mac } => {
                self.setup.lock_recover().observe_disconnected(mac)
            }
            ManagerEvent::DeviceRemoved { mac } => self.setup.lock_recover().observe_removed(mac),
            ManagerEvent::AdapterRemoved { path } => self.setup.lock_recover().observe_adapter(
                false,
                Some(format!("Bluetooth adapter unavailable ({path})")),
            ),
            ManagerEvent::AdapterAdded { .. } => {
                self.setup.lock_recover().observe_adapter(true, None)
            }
            ManagerEvent::BluezRestarted { .. } => {
                let mut fresh = Vec::new();
                if let Some(m) = manager.as_ref() {
                    let identities: Vec<(String, Option<AshaIdentity>)> = {
                        let lifecycle = self.device_lifecycle.lock_recover();
                        m.devices()
                            .into_iter()
                            .map(|d| (d.mac.clone(), lifecycle.identity(&d.mac).cloned()))
                            .collect()
                    };
                    for device in m.devices() {
                        let identity = identities
                            .iter()
                            .find(|(mac, _)| mac == &device.mac)
                            .and_then(|(_, id)| id.clone());
                        let is_asha = identity.is_some();
                        if !is_asha && device.asha_advert.is_none() {
                            continue;
                        }
                        fresh.push(SetupCandidate {
                            mac: device.mac.clone(),
                            alias: device.alias.clone(),
                            rssi: (device.rssi != 0).then_some(device.rssi),
                            battery: device.battery,
                            advert: device.asha_advert,
                            verified: is_asha,
                            identity: identity.as_ref().map(SetupIdentity::from),
                            expected_identity: None,
                            connected: device.connected,
                            ready: device.connected && device.services_resolved && is_asha,
                        });
                    }
                    let available = m.adapter_present();
                    let error = (!available)
                        .then(|| "Bluetooth adapter unavailable after BlueZ restart".to_owned());
                    self.setup.lock_recover().observe_adapter(available, error);
                }
                self.setup.lock_recover().observe_bluez_restarted(fresh)
            }
            ManagerEvent::Reconnected { mac } => {
                let mut state = self.setup.lock_recover();
                let changed = state.candidates.get_mut(mac).is_some_and(|c| {
                    let was = c.connected;
                    c.connected = true;
                    !was
                });
                changed
            }
            _ => false,
        };
        changed
    }

    pub fn setup_open(&self) {
        {
            let mut state = self.setup.lock_recover();
            state.open = true;
        }
        self.setup_publish_refresh();
    }

    pub fn setup_close(&self) {
        if !self.configured_devices.lock_recover().has_any() {
            return;
        }
        {
            let mut state = self.setup.lock_recover();
            if state.phase == SetupPhase::Pairing {
                return;
            }
            state.open = false;
            state.phase = SetupPhase::Idle;
        }
        self.setup_publish_refresh();
    }

    pub fn setup_set_role(&self, mac: &str, role: SetupRole) {
        let changed = {
            let mut state = self.setup.lock_recover();
            if state.phase == SetupPhase::Pairing {
                return;
            }
            state.set_role(mac, role)
        };
        if changed {
            self.setup_publish_refresh();
        }
    }

    pub fn setup_review_save(&self) {
        let mut state = self.setup.lock_recover();
        if state.phase == SetupPhase::Pairing {
            return;
        }
        let candidate_keys: Vec<String> = state.candidates.keys().cloned().collect();
        state
            .roles
            .retain(|mac, _| candidate_keys.iter().any(|k| k == mac));
        match state.selected_plan() {
            Ok(_) => {
                state.phase = SetupPhase::Confirming;
                state.status_message = None;
            }
            Err(reason) => {
                state.phase = SetupPhase::Idle;
                state.status_message = Some(reason);
            }
        }
        drop(state);
        self.setup_publish_refresh();
    }

    pub fn setup_cancel_confirm(&self) {
        {
            let mut state = self.setup.lock_recover();
            if state.phase == SetupPhase::Pairing {
                return;
            }
            state.phase = SetupPhase::Idle;
        }
        self.setup_publish_refresh();
    }

    /// Spawn an owned setup worker and keep its JoinHandle so shutdown
    /// terminates and joins every worker the setup flow started (no
    /// detached setup threads survive process teardown).
    fn spawn_setup_worker(
        self: &Arc<Self>,
        name: &'static str,
        work: impl FnOnce(Arc<Self>) + Send + 'static,
    ) -> Result<(), String> {
        let weak = Arc::downgrade(self);
        match std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                if let Some(app) = weak.upgrade() {
                    work(app);
                }
            }) {
            Ok(handle) => {
                let mut handles = self.setup_workers.lock_recover();
                let mut index = 0;
                while index < handles.len() {
                    if handles[index].is_finished() {
                        if let Some(done) = handles.remove(index).into() {
                            let _ = done.join();
                        }
                    } else {
                        index += 1;
                    }
                }
                handles.push(handle);
                Ok(())
            }
            Err(e) => {
                tracing::error!("[WORKER-SPAWN-FAIL] {name}: {e}");
                Err(format!("could not start worker: {e}"))
            }
        }
    }

    /// Stop and join every setup worker + the discovery queue worker.
    /// Called from the orderly shutdown path after the GUI is torn
    /// down (no new actions) and BEFORE the Bluetooth manager teardown.
    /// Workers observe the shutdown event for cancellation; joins are
    /// bounded by the workers' own bounded wire waits.
    pub(super) fn stop_setup_workers(&self) {
        let discovery = self.setup_discovery_worker.lock_recover().take();
        if let Some(mut worker) = discovery {
            // Dropping the sender closes the queue: the worker exits
            // after its current in-flight operation (whose bounded
            // wire waits guarantee termination).
            let handle = worker.handle.take();
            drop(worker.tx);
            if let Some(handle) = handle {
                if handle.join().is_err() {
                    tracing::warn!("[SETUP] discovery worker panicked during shutdown");
                }
            }
        }
        let handles: Vec<_> = std::mem::take(&mut *self.setup_workers.lock_recover());
        for handle in handles {
            if handle.join().is_err() {
                tracing::warn!("[SETUP] a setup worker panicked during shutdown");
            }
        }
    }

    fn ensure_discovery_worker(
        self: &Arc<Self>,
    ) -> Result<std::sync::mpsc::Sender<DiscoveryCommand>, String> {
        let mut slot = self.setup_discovery_worker.lock_recover();
        if let Some(worker) = slot.as_ref() {
            if worker
                .handle
                .as_ref()
                .is_some_and(|handle| !handle.is_finished())
            {
                return Ok(worker.tx.clone());
            }
        }
        let _ = slot.take();
        let (tx, rx) = std::sync::mpsc::channel::<DiscoveryCommand>();
        let weak = Arc::downgrade(self);
        let handle = std::thread::Builder::new()
            .name("asha-setup-discovery".to_owned())
            .spawn(move || setup_discovery_loop(weak, rx))
            .map_err(|e| {
                tracing::error!("[WORKER-SPAWN-FAIL] asha-setup-discovery: {e}");
                format!("could not start discovery worker: {e}")
            })?;
        *slot = Some(SetupDiscoveryWorker {
            tx: tx.clone(),
            handle: Some(handle),
        });
        Ok(tx)
    }

    fn setup_discovery_op(self: &Arc<Self>, mode: DiscoveryMode) {
        // Generation assignment and enqueue are one critical section:
        // concurrent callers enqueue in the same order as their
        // generations, so the newer intent always executes last.
        let _order = self.setup_discovery_action_lock.lock_recover();
        let generation = {
            let mut state = self.setup.lock_recover();
            state.discovery_generation = state.discovery_generation.wrapping_add(1);
            let generation = state.discovery_generation;
            match mode {
                DiscoveryMode::Start | DiscoveryMode::Retry => {
                    state.discovery_requested = true;
                }
                DiscoveryMode::Stop => {
                    state.discovery_requested = false;
                }
            }
            state.status_message = None;
            generation
        };
        self.setup_publish_refresh();
        let result = match self.ensure_discovery_worker() {
            Ok(tx) => tx
                .send(DiscoveryCommand { mode, generation })
                .map_err(|_| "could not queue discovery action: worker stopped".to_owned()),
            Err(e) => Err(e),
        };
        if let Err(reason) = result {
            let mut state = self.setup.lock_recover();
            if state.discovery_generation == generation {
                state.discovery_requested = false;
                state.status_message = Some(reason.clone());
            }
            drop(state);
            tracing::warn!("[SETUP] {reason}");
            self.setup_publish_refresh();
        }
    }

    pub fn setup_start_discovery(self: &Arc<Self>) {
        self.setup_discovery_op(DiscoveryMode::Start);
    }

    pub fn setup_stop_discovery(self: &Arc<Self>) {
        self.setup_discovery_op(DiscoveryMode::Stop);
    }

    pub fn setup_retry_discovery(self: &Arc<Self>) {
        self.setup_discovery_op(DiscoveryMode::Retry);
    }

    pub fn setup_diagnostics(self: &Arc<Self>) {
        {
            let mut state = self.setup.lock_recover();
            state.status_message = Some("Collecting read-only diagnostics…".to_owned());
        }
        self.setup_publish_refresh();
        let spawned = self.spawn_setup_worker("asha-setup-diagnostics", |app| {
            if SIG_SHUTDOWN.load(Ordering::SeqCst) || app.runtime.shutdown_event.is_set() {
                return;
            }
            let report = crate::diagnose::Diagnostics::collect_with_cli(&app.config.cli);
            let rendered = report.render();
            if SIG_SHUTDOWN.load(Ordering::SeqCst) || app.runtime.shutdown_event.is_set() {
                return;
            }
            let mut state = app.setup.lock_recover();
            state.diagnostics = Some(rendered);
            state.status_message = Some("Diagnostics collected (read-only).".to_owned());
            drop(state);
            app.setup_publish_refresh();
        });
        if let Err(reason) = spawned {
            let mut state = self.setup.lock_recover();
            state.status_message = Some(format!("Diagnostics failed to start: {reason}"));
            drop(state);
            self.setup_publish_refresh();
        }
    }

    /// Apply a confirmed setup selection. Per selected device:
    /// shared manual pairing -> authoritative Connected probe -> full
    /// GATT ReadOnlyProperties identity verification (never advert
    /// prefix alone) -> explicit per-device outcome. Successfully
    /// verified devices are committed atomically to the canonical
    /// config; a partial failure commits ONLY the verified-successful
    /// selection (when valid) and reports the failures accurately. A
    /// retry skips pairing/GATT for already-verified devices and
    /// retries only what is missing; an UNKNOWN pairing outcome stays
    /// sticky fail-closed.
    pub fn setup_confirm_save(self: &Arc<Self>) {
        let (plan, expected, _prior_ok) = {
            let mut state = self.setup.lock_recover();
            if state.phase == SetupPhase::Pairing {
                return;
            }
            if state.phase != SetupPhase::Confirming
                && !(state.phase == SetupPhase::Idle
                    && !state.device_results.is_empty()
                    && state.selected_plan().is_ok())
            {
                return;
            }
            let candidate_keys: Vec<String> = state.candidates.keys().cloned().collect();
            state
                .roles
                .retain(|mac, _| candidate_keys.iter().any(|k| k == mac));
            match state.selected_plan() {
                Ok(plan) => {
                    // Snapshot what GATT verification must confirm, and
                    // which devices already have a matching verified
                    // success (retry without duplicate Pair).
                    let mut expected = BTreeMap::new();
                    let mut prior_ok = BTreeMap::new();
                    for (mac, _role, _display) in &plan.selections {
                        let Some(candidate) = state.candidates.get(mac) else {
                            continue;
                        };
                        expected.insert(
                            mac.clone(),
                            SetupExpected {
                                identity: candidate.identity.or(candidate.expected_identity),
                                advert: candidate.advert,
                            },
                        );
                        let matches = candidate
                            .identity
                            .zip(
                                state
                                    .device_results
                                    .get(mac)
                                    .and_then(|r| r.outcome.identity()),
                            )
                            .is_some_and(|(a, b)| a == b);
                        if matches
                            && state
                                .device_results
                                .get(mac)
                                .is_some_and(|r| r.outcome.is_verified_success())
                        {
                            prior_ok.insert(mac.clone(), true);
                        }
                    }
                    let any_work = plan.selections.len() > prior_ok.len();
                    state.phase = SetupPhase::Pairing;
                    state.status_message = Some(if any_work {
                        "Pairing selected hearing aids…".to_owned()
                    } else {
                        "Saving verified hearing aids…".to_owned()
                    });
                    for (mac, role, display) in &plan.selections {
                        if prior_ok.contains_key(mac) {
                            continue;
                        }
                        state.device_results.insert(
                            mac.clone(),
                            SetupDeviceResult {
                                mac: mac.clone(),
                                display_name: display.clone(),
                                role: *role,
                                outcome: SetupDeviceOutcome::Pending,
                            },
                        );
                    }
                    (plan, expected, prior_ok)
                }
                Err(reason) => {
                    state.phase = SetupPhase::Idle;
                    state.status_message = Some(reason);
                    drop(state);
                    self.setup_publish_refresh();
                    return;
                }
            }
        };
        let selection_snapshot: Vec<(String, SetupRole, String)> = plan.selections.clone();
        self.setup_publish_refresh();
        let workflow = Arc::clone(&self.manual_pairing);
        let proxy = AppManualPairProxy {
            manager: Arc::clone(&self.manager_slot),
            pair_trust: self.pair_trust.clone(),
        };
        let settings =
            crate::persistence::DevicePersistenceSettings::from_resolver(&self.config.resolver);
        let logger = self.logger;
        let runtime = Arc::clone(&self.runtime);
        let timeout_s = self
            .config
            .resolver
            .get(
                "BTP.SERVICES_RESOLVED_TIMEOUT",
                asha_config::TypeHint::Float,
                None,
                None,
                None,
            )
            .as_f64()
            .unwrap_or(15.0);
        let slice_s = self
            .config
            .resolver
            .get(
                "BTP.SERVICES_RESOLVED_POLL_INTERVAL",
                asha_config::TypeHint::Float,
                None,
                None,
                None,
            )
            .as_f64()
            .unwrap_or(0.2);
        let spawned = self.spawn_setup_worker("asha-setup-pair-save", move |app| {
            let cancelled =
                || SIG_SHUTDOWN.load(Ordering::SeqCst) || runtime.shutdown_event.is_set();
            let manager = app.manager();
            let mut blocked_unknown: Option<String> = None;
            let mut cancelled_run = false;
            for (mac, role, display) in &selection_snapshot {
                // Already verified + matching identity (retry path):
                // never pair or GATT-verify again.
                {
                    let state = app.setup.lock_recover();
                    let candidate_identity = state.candidates.get(mac).and_then(|c| c.identity);
                    let result_ok = state
                        .device_results
                        .get(mac)
                        .is_some_and(|r| r.outcome.is_verified_success());
                    if result_ok && candidate_identity.is_some() {
                        continue;
                    }
                }
                if blocked_unknown.is_some() {
                    let mut state = app.setup.lock_recover();
                    state.device_results.insert(
                        mac.clone(),
                        SetupDeviceResult {
                            mac: mac.clone(),
                            display_name: display.clone(),
                            role: *role,
                            outcome: SetupDeviceOutcome::Failed {
                                reason: "not attempted: an earlier pairing outcome is unknown \
                                          (fail-closed)"
                                    .to_owned(),
                            },
                        },
                    );
                    continue;
                }
                if cancelled() {
                    cancelled_run = true;
                    let mut state = app.setup.lock_recover();
                    state.device_results.insert(
                        mac.clone(),
                        SetupDeviceResult {
                            mac: mac.clone(),
                            display_name: display.clone(),
                            role: *role,
                            outcome: SetupDeviceOutcome::Cancelled,
                        },
                    );
                    continue;
                }
                // Device must still be a current candidate.
                let still_present = app.setup.lock_recover().candidates.contains_key(mac);
                if !still_present {
                    let mut state = app.setup.lock_recover();
                    state.device_results.insert(
                        mac.clone(),
                        SetupDeviceResult {
                            mac: mac.clone(),
                            display_name: display.clone(),
                            role: *role,
                            outcome: SetupDeviceOutcome::Failed {
                                reason: "the device disappeared before pairing".to_owned(),
                            },
                        },
                    );
                    app.setup_publish_refresh();
                    continue;
                }
                {
                    let mut state = app.setup.lock_recover();
                    state.device_results.insert(
                        mac.clone(),
                        SetupDeviceResult {
                            mac: mac.clone(),
                            display_name: display.clone(),
                            role: *role,
                            outcome: SetupDeviceOutcome::Pairing,
                        },
                    );
                }
                app.setup_publish_refresh();
                if !workflow.setup_succeeded(mac) && !workflow.wait_initial_delay(&cancelled) {
                    cancelled_run = true;
                    let mut state = app.setup.lock_recover();
                    state.device_results.insert(
                        mac.clone(),
                        SetupDeviceResult {
                            mac: mac.clone(),
                            display_name: display.clone(),
                            role: *role,
                            outcome: SetupDeviceOutcome::Cancelled,
                        },
                    );
                    app.setup_publish_refresh();
                    continue;
                }
                let outcome = workflow.run_setup(mac, &proxy, &cancelled);
                match outcome {
                    ManualPairOutcome::Success | ManualPairOutcome::AlreadySucceeded => {
                        let Some(active_manager) = manager.as_ref() else {
                            let mut state = app.setup.lock_recover();
                            state.device_results.insert(
                                mac.clone(),
                                SetupDeviceResult {
                                    mac: mac.clone(),
                                    display_name: display.clone(),
                                    role: *role,
                                    outcome: SetupDeviceOutcome::Failed {
                                        reason: "Bluetooth manager is not running".to_owned(),
                                    },
                                },
                            );
                            app.setup_publish_refresh();
                            continue;
                        };
                        let expected = expected.get(mac).cloned().unwrap_or(SetupExpected {
                            identity: None,
                            advert: None,
                        });
                        match verify_setup_identity(
                            active_manager,
                            mac,
                            &expected,
                            &cancelled,
                            timeout_s,
                            slice_s,
                        ) {
                            SetupVerifyOutcome::Verified(identity) => {
                                app.record_verified_identity(&identity);
                                let id = SetupIdentity::from(&identity);
                                {
                                    let mut state = app.setup.lock_recover();
                                    state.observe_verified(mac, None, None, None, identity);
                                    state.device_results.insert(
                                        mac.clone(),
                                        SetupDeviceResult {
                                            mac: mac.clone(),
                                            display_name: display.clone(),
                                            role: *role,
                                            outcome: SetupDeviceOutcome::Verified { identity: id },
                                        },
                                    );
                                }
                                app.setup_publish_refresh();
                            }
                            SetupVerifyOutcome::Failed(reason) => {
                                app.logger.warn(&format!(
                                    "[SETUP] GATT identity verification failed for {display} ({mac}): {reason}"
                                ));
                                let mut state = app.setup.lock_recover();
                                state.device_results.insert(
                                    mac.clone(),
                                    SetupDeviceResult {
                                        mac: mac.clone(),
                                        display_name: display.clone(),
                                        role: *role,
                                        outcome: SetupDeviceOutcome::Failed { reason },
                                    },
                                );
                                app.setup_publish_refresh();
                            }
                            SetupVerifyOutcome::Cancelled => {
                                cancelled_run = true;
                                let mut state = app.setup.lock_recover();
                                state.device_results.insert(
                                    mac.clone(),
                                    SetupDeviceResult {
                                        mac: mac.clone(),
                                        display_name: display.clone(),
                                        role: *role,
                                        outcome: SetupDeviceOutcome::Cancelled,
                                    },
                                );
                                app.setup_publish_refresh();
                            }
                        }
                    }
                    ManualPairOutcome::Refused => {
                        let mut state = app.setup.lock_recover();
                        state.device_results.insert(
                            mac.clone(),
                            SetupDeviceResult {
                                mac: mac.clone(),
                                display_name: display.clone(),
                                role: *role,
                                outcome: SetupDeviceOutcome::Failed {
                                    reason: "pairing was refused by the controller or device"
                                        .to_owned(),
                                },
                            },
                        );
                        app.setup_publish_refresh();
                    }
                    ManualPairOutcome::NotConnected => {
                        let mut state = app.setup.lock_recover();
                        state.device_results.insert(
                            mac.clone(),
                            SetupDeviceResult {
                                mac: mac.clone(),
                                display_name: display.clone(),
                                role: *role,
                                outcome: SetupDeviceOutcome::Failed {
                                    reason: "pairing was acknowledged but the device is not \
                                              connected"
                                        .to_owned(),
                                },
                            },
                        );
                        app.setup_publish_refresh();
                    }
                    ManualPairOutcome::Unknown(reason) => {
                        app.logger.warn(&format!(
                            "[SETUP] pairing outcome unknown for {display} ({mac}): {reason}"
                        ));
                        blocked_unknown = Some(reason.clone());
                        let mut state = app.setup.lock_recover();
                        state.device_results.insert(
                            mac.clone(),
                            SetupDeviceResult {
                                mac: mac.clone(),
                                display_name: display.clone(),
                                role: *role,
                                outcome: SetupDeviceOutcome::Unknown {
                                    reason: "unresolved pairing reply; later pairing attempts are \
                                              disabled for safety (fail-closed). Check \
                                              Diagnostics and restart the application to retry."
                                        .to_owned(),
                                },
                            },
                        );
                        app.setup_publish_refresh();
                    }
                    ManualPairOutcome::Cancelled => {
                        cancelled_run = true;
                        let mut state = app.setup.lock_recover();
                        state.device_results.insert(
                            mac.clone(),
                            SetupDeviceResult {
                                mac: mac.clone(),
                                display_name: display.clone(),
                                role: *role,
                                outcome: SetupDeviceOutcome::Cancelled,
                            },
                        );
                        app.setup_publish_refresh();
                    }
                }
            }

            // Collect the explicit per-device outcomes in plan order.
            let results: Vec<SetupDeviceResult> = {
                let state = app.setup.lock_recover();
                selection_snapshot
                    .iter()
                    .filter_map(|(mac, _, _)| state.device_results.get(mac).cloned())
                    .collect()
            };
            if cancelled_run || cancelled() {
                let reason = "Pairing was cancelled; configuration was not changed.";
                let summary = render_results_summary(reason, &results);
                app.logger.warn(&format!("[SETUP] {reason}"));
                let mut state = app.setup.lock_recover();
                state.phase = SetupPhase::Idle;
                state.status_message = Some(summary);
                drop(state);
                app.setup_publish_refresh();
                return;
            }

            // Build the verified-successful selection (preserving the
            // user's left/right roles).
            let mut primary: Vec<String> = Vec::new();
            let mut secondary: Vec<String> = Vec::new();
            let mut success_macs: Vec<String> = Vec::new();
            for (mac, role, _display) in &selection_snapshot {
                let state = app.setup.lock_recover();
                let Some(result) = state.device_results.get(mac) else {
                    continue;
                };
                if !result.outcome.is_verified_success() {
                    continue;
                }
                let Some(identity) = result.outcome.identity() else {
                    continue;
                };
                let candidate_ok = state
                    .candidates
                    .get(mac)
                    .and_then(|c| c.identity)
                    .is_some_and(|c| c == identity);
                if !candidate_ok {
                    continue;
                }
                match role {
                    SetupRole::Left | SetupRole::Monaural => primary.push(mac.clone()),
                    SetupRole::Right => secondary.push(mac.clone()),
                    SetupRole::Unselected => continue,
                }
                success_macs.push(mac.clone());
            }
            let failure_any = results
                .iter()
                .any(|r| !r.outcome.is_verified_success());
            if success_macs.is_empty() {
                let summary = render_results_summary(
                    "No hearing aid was paired and GATT-verified; configuration was not changed.",
                    &results,
                );
                app.logger.warn(&format!("[SETUP] {summary}"));
                let mut state = app.setup.lock_recover();
                state.phase = SetupPhase::Idle;
                state.open = true;
                state.status_message = Some(summary);
                drop(state);
                app.setup_publish_refresh();
                return;
            }
            if primary.is_empty() {
                // A verified Right (secondary) is kept recoverable, but a
                // secondary-only selection is not a valid configuration.
                let summary = render_results_summary(
                    "The verified hearing aid was kept, but configuration was NOT saved: a \
                     primary (Left or Monaural) hearing aid is still required. Review and \
                     continue to retry.",
                    &results,
                );
                app.logger.warn(&format!("[SETUP] {summary}"));
                let mut state = app.setup.lock_recover();
                state.phase = SetupPhase::Idle;
                state.open = true;
                state.status_message = Some(summary);
                drop(state);
                app.setup_publish_refresh();
                return;
            }

            match crate::persistence::save_devices_to_config(
                &settings, &logger, &primary, &secondary,
            ) {
                Ok(true) => {
                    let saved_count = success_macs.len();
                    let total = selection_snapshot.len();
                    app.apply_committed_device_lists(primary.clone(), secondary.clone());
                    let summary = if failure_any {
                        let headline = format!(
                            "Saved {saved_count} of {total} selected hearing aid(s). The \
                             remaining device(s) were not saved; review and continue to retry \
                             (already-saved devices will not be paired again)."
                        );
                        render_results_summary(&headline, &results)
                    } else {
                        String::new()
                    };
                    {
                        let mut state = app.setup.lock_recover();
                        for (mac, role, display) in &selection_snapshot {
                            if let Some(saved_id) = state
                                .device_results
                                .get(mac)
                                .and_then(|r| r.outcome.identity())
                            {
                                state.device_results.insert(
                                    mac.clone(),
                                    SetupDeviceResult {
                                        mac: mac.clone(),
                                        display_name: display.clone(),
                                        role: *role,
                                        outcome: SetupDeviceOutcome::Saved { identity: saved_id },
                                    },
                                );
                            }
                        }
                        state.phase = SetupPhase::Idle;
                        if failure_any {
                            state.open = true;
                            state.status_message = Some(summary);
                        } else {
                            state.open = false;
                            state.status_message = None;
                        }
                    }
                    app.logger.info(&format!(
                        "[SETUP] saved configured hearing aids ({saved_count}/{total} selected): \
                         primary={primary:?}, secondary={secondary:?}"
                    ));
                    app.setup_publish_refresh();
                    if let Some(manager) = app.manager() {
                        manager.replay_devices();
                    }
                }
                Ok(false) => {
                    let reason = "Could not save configuration: the config file is invalid, has \
                                  an unexpected shape, or contains conflicting duplicate \
                                  device identities; it was left unchanged. Pairing/verification \
                                  results were kept — retry to save without pairing again.";
                    app.logger.warn(&format!("[SETUP] {reason}"));
                    let summary = render_results_summary(
                        &format!("Configuration was NOT saved. {reason}"),
                        &results,
                    );
                    let mut state = app.setup.lock_recover();
                    state.phase = SetupPhase::Idle;
                    state.open = true;
                    state.status_message = Some(summary);
                    drop(state);
                    app.setup_publish_refresh();
                }
                Err(e) => {
                    let reason = format!(
                        "Configuration was NOT saved: {e}. Pairing/verification results were \
                         kept — retry to save without pairing again."
                    );
                    app.logger.warn(&format!("[SETUP] {reason}"));
                    let summary = render_results_summary(&reason, &results);
                    let mut state = app.setup.lock_recover();
                    state.phase = SetupPhase::Idle;
                    state.open = true;
                    state.status_message = Some(summary);
                    drop(state);
                    app.setup_publish_refresh();
                }
            }
        });
        if let Err(reason) = spawned {
            let mut state = self.setup.lock_recover();
            state.phase = SetupPhase::Idle;
            state.status_message = Some(format!("Could not start pairing: {reason}"));
            drop(state);
            self.setup_publish_refresh();
        }
    }

    /// Apply the current configured device filters to a freshly
    /// started manager and seed the setup adapter availability state.
    pub(super) fn sync_manager_device_filters(&self, manager: &BluetoothManager) {
        let filters = self.configured_devices.lock_recover().all_filters();
        manager.set_device_name_filters(filters);
        let (available, error) = match (manager.adapter_present(), manager.last_enumeration_error())
        {
            (_, Some(e)) => (
                false,
                Some(format!("Bluetooth adapter enumeration failed: {e}")),
            ),
            (true, None) => (true, None),
            (false, None) => (
                false,
                Some("Bluetooth adapter not detected (no adapter powered/available)".to_owned()),
            ),
        };
        self.setup.lock_recover().observe_adapter(available, error);
    }

    /// Update live configured device lists after a successful save.
    pub(super) fn apply_committed_device_lists(
        &self,
        primary: Vec<String>,
        secondary: Vec<String>,
    ) {
        let configured = ConfiguredDevices::from_lists(primary.clone(), secondary.clone());
        let filters = configured.all_filters();
        *self.configured_devices.lock_recover() = configured;
        self.coordinator.set_configured_devices(primary, secondary);
        if let Some(manager) = self.manager() {
            manager.set_device_name_filters(filters);
        }
    }

    /// Explicit GUI Quit action: orderly full application shutdown
    /// (same path as SIGTERM/SIGINT: GUI teardown, discovery stop,
    /// BlueZ/D-Bus unregistration, sink teardown, lock release).
    pub fn request_quit(&self) {
        self.logger
            .info("[GUI] Quit requested: starting orderly application shutdown");
        self.runtime.shutdown_event.set();
    }
}

fn setup_discovery_loop(
    weak: std::sync::Weak<Application>,
    rx: std::sync::mpsc::Receiver<DiscoveryCommand>,
) {
    for command in rx {
        let Some(app) = weak.upgrade() else {
            break;
        };
        if SIG_SHUTDOWN.load(Ordering::SeqCst) || app.runtime.shutdown_event.is_set() {
            // Shutdown owns the final discovery release (manager
            // shutdown); no further user action may start it again.
            break;
        }
        let manager = app.manager_slot.lock_recover().clone();
        let result: Result<(), String> = match manager {
            None => Err("Bluetooth manager is not running".to_owned()),
            Some(manager) => match command.mode {
                DiscoveryMode::Stop => {
                    manager.stop_discovery();
                    Ok(())
                }
                DiscoveryMode::Start => {
                    if manager.request_discovery() {
                        Ok(())
                    } else {
                        Err("Discovery request was refused by the manager".to_owned())
                    }
                }
                DiscoveryMode::Retry => {
                    manager.stop_discovery();
                    if manager.request_discovery() {
                        Ok(())
                    } else {
                        Err("Discovery request was refused by the manager".to_owned())
                    }
                }
            },
        };
        let current = {
            let mut state = app.setup.lock_recover();
            if state.discovery_generation == command.generation {
                match &result {
                    Err(reason) => {
                        app.logger.warn(&format!("[SETUP] {reason}"));
                        state.status_message = Some(reason.clone());
                        if command.mode != DiscoveryMode::Stop {
                            state.discovery_requested = false;
                        }
                    }
                    Ok(()) => {
                        if state.status_message.as_deref().is_some_and(|message| {
                            message.contains("Discovery") || message.contains("Bluetooth manager")
                        }) {
                            state.status_message = None;
                        }
                    }
                }
                true
            } else {
                false
            }
        };
        // A superseded command must not overwrite the newer action's
        // status/intent; the manager state itself is final after FIFO
        // execution. Only the current command publishes a refresh.
        if current {
            app.setup_publish_refresh();
        }
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;

    fn advert(right: bool, binaural: bool, prefix: [u8; 4]) -> AshaAdvert {
        AshaAdvert {
            version: 1,
            right,
            binaural,
            hi_sync_prefix: prefix,
        }
    }

    #[test]
    fn candidate_store_accepts_only_asha_and_handles_unnamed_duplicates_and_removal() {
        let mut s = SetupState::default();
        // Non-ASHA BLE / name-match only: ignored.
        assert!(!s.observe_added(
            "11:22:33:44:55:66",
            "Tracker",
            false,
            -60,
            None,
            None,
            false
        ));
        assert!(s.candidates.is_empty());
        // Advertisement-only ASHA candidate (probable, not verified).
        assert!(s.observe_added(
            "AA:00:00:00:00:01",
            "",
            false,
            -55,
            Some(80),
            Some(advert(false, true, [1, 2, 3, 4])),
            false
        ));
        let c = &s.candidates["AA:00:00:00:00:01"];
        assert_eq!(
            c.display_name(),
            "AA:00:00:00:00:01",
            "unnamed falls back to address"
        );
        assert!(!c.verified, "an advert alone is never verified");
        // Duplicate event updates in place, no duplicate entry.
        assert!(s.observe_added(
            "AA:00:00:00:00:01",
            "LeftAid",
            true,
            -50,
            Some(79),
            Some(advert(false, true, [1, 2, 3, 4])),
            false
        ));
        assert_eq!(s.candidates.len(), 1);
        assert_eq!(s.candidates["AA:00:00:00:00:01"].display_name(), "LeftAid");
        assert_eq!(s.candidates["AA:00:00:00:00:01"].rssi, Some(-50));
        // Identical event does not report a change.
        assert!(!s.observe_added(
            "AA:00:00:00:00:01",
            "LeftAid",
            true,
            -50,
            Some(79),
            Some(advert(false, true, [1, 2, 3, 4])),
            false
        ));
        // DeviceReady upgrades to verified.
        assert!(s.observe_ready("AA:00:00:00:00:01", Some("LeftAid"), None, None));
        assert!(s.candidates["AA:00:00:00:00:01"].verified);
        assert!(s.candidates["AA:00:00:00:00:01"].ready);
        // Disappearance removes candidate and any role.
        s.set_role("AA:00:00:00:00:01", SetupRole::Left);
        assert!(s.observe_removed("AA:00:00:00:00:01"));
        assert!(s.candidates.is_empty());
        assert!(s.roles.is_empty());
    }

    #[test]
    fn address_rotation_and_bluez_restart_replace_stale_candidates() {
        let mut s = SetupState::default();
        s.observe_added(
            "AA:00:00:00:00:01",
            "Aid",
            false,
            -60,
            None,
            Some(advert(false, true, [1, 2, 3, 4])),
            false,
        );
        s.set_role("AA:00:00:00:00:01", SetupRole::Left);
        // Old address removed, new address carries the same advert prefix.
        s.observe_removed("AA:00:00:00:00:01");
        s.observe_added(
            "BB:00:00:00:00:02",
            "Aid",
            false,
            -58,
            None,
            Some(advert(false, true, [1, 2, 3, 4])),
            false,
        );
        assert_eq!(s.candidates.len(), 1);
        assert!(s.candidates.contains_key("BB:00:00:00:00:02"));
        // BlueZ restart sync drops devices no longer present.
        assert!(s.observe_bluez_restarted(vec![SetupCandidate {
            mac: "CC:00:00:00:00:03".to_owned(),
            alias: "Other".to_owned(),
            rssi: None,
            battery: None,
            advert: Some(advert(true, false, [9, 9, 9, 9])),
            verified: false,
            identity: None,
            expected_identity: None,
            connected: false,
            ready: false,
        }]));
        assert_eq!(s.candidates.len(), 1);
        assert!(s.candidates.contains_key("CC:00:00:00:00:03"));
    }

    #[test]
    fn adapter_absence_clears_and_reports_error() {
        let mut s = SetupState::default();
        s.observe_added(
            "AA:00:00:00:00:01",
            "Aid",
            false,
            -60,
            None,
            Some(advert(false, false, [1, 2, 3, 4])),
            false,
        );
        assert!(s.observe_adapter(false, Some("adapter gone".into())));
        assert!(s.candidates.is_empty());
        let model = s.model(&ConfiguredDevices::default(), false);
        assert!(!model.adapter_available);
        assert!(model.discovery_status.contains("adapter unavailable"));
        assert!(model.empty_hint.unwrap().contains("Diagnostics"));
        assert!(s.observe_adapter(true, None));
        let model = s.model(&ConfiguredDevices::default(), false);
        assert!(model.adapter_available);
        assert!(model.discovery_status.contains("Discovery stopped"));
    }

    #[test]
    fn roles_are_exclusive_and_monaural_saves_primary_only() {
        let mut s = SetupState::default();
        for (mac, name) in [
            ("AA:00:00:00:00:01", "LeftAid"),
            ("BB:00:00:00:00:02", "RightAid"),
        ] {
            s.observe_added(
                mac,
                name,
                false,
                -60,
                None,
                Some(advert(false, true, [1, 2, 3, 4])),
                false,
            );
        }
        // Right alone is refused for saving.
        s.set_role("BB:00:00:00:00:02", SetupRole::Right);
        assert!(s.selected_plan().unwrap_err().contains("needs a primary"));
        // Left + Right plan.
        s.set_role("AA:00:00:00:00:01", SetupRole::Left);
        let plan = s.selected_plan().unwrap();
        assert_eq!(plan.primary, vec!["AA:00:00:00:00:01"]);
        assert_eq!(plan.secondary, vec!["BB:00:00:00:00:02"]);
        assert_eq!(plan.confirm_lines.len(), 2);
        // Monaural is exclusive and saves as primary only.
        s.set_role("BB:00:00:00:00:02", SetupRole::Monaural);
        let plan = s.selected_plan().unwrap();
        assert_eq!(plan.primary, vec!["BB:00:00:00:00:02"]);
        assert!(plan.secondary.is_empty());
        // Selecting Left removes the monaural assignment on another aid.
        s.set_role("AA:00:00:00:00:01", SetupRole::Left);
        let plan = s.selected_plan().unwrap();
        assert_eq!(plan.primary, vec!["AA:00:00:00:00:01"]);
        assert!(plan.secondary.is_empty());
        assert!(!s.roles.contains_key("BB:00:00:00:00:02"));
        // Unselected clears.
        assert!(s.set_role("AA:00:00:00:00:01", SetupRole::Unselected));
        assert!(s.selected_plan().is_err());
    }

    #[test]
    fn confirmation_requires_explicit_phase_and_snapshot_carries_instructions() {
        let mut s = SetupState {
            discovery_requested: true,
            ..SetupState::default()
        };
        s.observe_added(
            "AA:00:00:00:00:01",
            "Aid",
            false,
            -60,
            None,
            Some(advert(false, true, [1, 2, 3, 4])),
            false,
        );
        let model = s.model(&ConfiguredDevices::default(), false);
        assert!(model.visible);
        assert!(model.discovery_status.contains("Searching"));
        assert!(model.instructions.iter().any(|l| l.contains("ASHA")));
        assert!(model.confirm_prompt.is_none());
        s.set_role("AA:00:00:00:00:01", SetupRole::Monaural);
        s.phase = SetupPhase::Confirming;
        let model = s.model(&ConfiguredDevices::default(), false);
        assert!(model.confirm_prompt.unwrap().contains("Confirm"));
        assert_eq!(model.confirm_lines.len(), 1);
        s.open = false;
        let configured = ConfiguredDevices::from_lists(vec!["AA:00:00:00:00:01".into()], vec![]);
        let managed = s.model(&configured, false);
        assert!(!managed.visible, "committed config returns to management");
        assert!(managed.configured);
    }

    #[test]
    fn verified_rotation_retains_selection_and_never_collapses_distinct_identities() {
        let hi = 0x1122_3344_5566_7788u64;
        let id_a = AshaIdentity {
            mac: "AA:00:00:00:00:01".to_owned(),
            side: Side::Left,
            hi_sync_id: hi,
            binaural: true,
            codecs: 0x2,
        };
        let id_b = AshaIdentity {
            mac: "BB:00:00:00:00:02".to_owned(),
            side: Side::Left,
            hi_sync_id: hi,
            binaural: true,
            codecs: 0x2,
        };
        let mut s = SetupState::default();
        s.observe_added(
            &id_a.mac,
            "LeftAid",
            false,
            -50,
            None,
            Some(advert(false, true, [0x88, 0x77, 0x66, 0x55])),
            false,
        );
        s.observe_verified(&id_a.mac, Some("LeftAid"), None, None, id_a.clone());
        assert!(s.set_role(&id_a.mac, SetupRole::Left));
        // The same full identity appears at a new transport address:
        // the role migrates and the old address is superseded.
        assert!(s.observe_verified(&id_b.mac, Some("LeftAid"), None, None, id_b.clone()));
        assert_eq!(s.candidates.len(), 1);
        assert!(s.candidates.contains_key(&id_b.mac));
        assert_eq!(s.roles.get(&id_b.mac), Some(&SetupRole::Left));
        assert!(!s.roles.contains_key(&id_a.mac));
        // A stale advert-only event for the superseded old address
        // cannot resurrect it.
        assert!(!s.observe_added(
            &id_a.mac,
            "LeftAid",
            false,
            -50,
            None,
            Some(advert(false, true, [0x88, 0x77, 0x66, 0x55])),
            false,
        ));
        assert_eq!(s.candidates.len(), 1);
        // A DIFFERENT full identity sharing the same advert prefix and
        // side (a distinct aid) is never collapsed into the first one.
        let other = AshaIdentity {
            mac: "CC:00:00:00:00:03".to_owned(),
            side: Side::Left,
            hi_sync_id: 0x9999_3344_5566_7788u64,
            binaural: true,
            codecs: 0x2,
        };
        assert!(s.observe_verified(&other.mac, Some("OtherAid"), None, None, other.clone()));
        assert_eq!(s.candidates.len(), 2);
        assert_eq!(s.roles.get(&id_b.mac), Some(&SetupRole::Left));
        assert!(!s.roles.contains_key("CC:00:00:00:00:03"));
        // Two advert-only candidates with the same prefix/side also
        // remain distinct (no partial-prefix identity proof).
        let mut adv = SetupState::default();
        adv.observe_added(
            "AA:00:00:00:00:11",
            "A",
            false,
            -40,
            None,
            Some(advert(false, true, [1, 2, 3, 4])),
            false,
        );
        adv.observe_added(
            "BB:00:00:00:00:22",
            "B",
            false,
            -40,
            None,
            Some(advert(false, true, [1, 2, 3, 4])),
            false,
        );
        assert_eq!(adv.candidates.len(), 2);
        assert!(!adv.candidates["AA:00:00:00:00:11"].verified);
        assert!(!adv.candidates["BB:00:00:00:00:22"].verified);
    }

    #[test]
    fn verified_removal_retains_role_for_probable_known_identity_but_not_verification() {
        let hi = 0x0000_0000_2A2B_2C2Du64;
        let a = AshaIdentity {
            mac: "AA:00:00:00:00:01".to_owned(),
            side: Side::Left,
            hi_sync_id: hi,
            binaural: true,
            codecs: 0x2,
        };
        let mut s = SetupState::default();
        s.observe_added(
            &a.mac,
            "LeftAid",
            false,
            -50,
            None,
            Some(advert(false, true, [0x2D, 0x2C, 0x2B, 0x2A])),
            false,
        );
        s.observe_verified(&a.mac, Some("LeftAid"), None, None, a.clone());
        s.set_role(&a.mac, SetupRole::Left);
        s.device_results.insert(
            a.mac.clone(),
            SetupDeviceResult {
                mac: a.mac.clone(),
                display_name: "LeftAid".to_owned(),
                role: SetupRole::Left,
                outcome: SetupDeviceOutcome::Verified {
                    identity: SetupIdentity::from(&a),
                },
            },
        );
        assert!(s.observe_removed(&a.mac));
        assert!(s.candidates.is_empty());
        assert!(s.roles.is_empty());
        // A new address advertises the unique known identity: role is
        // retained as a probable selection, but NOT marked verified
        // until GATT proves the full identity.
        assert!(s.observe_added_with_identity(
            "BB:00:00:00:00:02",
            "LeftAid",
            false,
            -48,
            None,
            Some(advert(false, true, [0x2D, 0x2C, 0x2B, 0x2A])),
            false,
            None,
            Some(SetupIdentity::from(&a)),
        ));
        assert_eq!(s.roles.get("BB:00:00:00:00:02"), Some(&SetupRole::Left));
        assert!(!s.candidates["BB:00:00:00:00:02"].verified);
        assert!(!s.device_results.contains_key("BB:00:00:00:00:02"));
        let b = AshaIdentity {
            mac: "BB:00:00:00:00:02".to_owned(),
            ..a
        };
        assert!(s.observe_verified(&b.mac, None, None, None, b.clone()));
        assert!(s.candidates["BB:00:00:00:00:02"].verified);
        assert_eq!(
            s.candidates["BB:00:00:00:00:02"].identity,
            Some(SetupIdentity::from(&b))
        );
    }
}
