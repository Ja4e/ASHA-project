// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R11: connection-parameter observation — distinguishing what was
//! REQUESTED, what the controller REPORTED, and what is UNKNOWN.
//!
//! The failure mode this prevents: the RawHci arming path REQUESTS
//! interval 16 (20 ms) through LE Connection Update, and the logs
//! then read as if the request were fact. A request is not an
//! observation: the controller may reject it, the aid may refuse it,
//! or the update may land later. The ASHA spec (and this codebase's
//! own field history — the 13:50 run at bluez's 30 ms default starved
//! credits) cares what the link ACTUALLY settled at.
//!
//! Three tiers, never conflated:
//! * [`ParameterTier::Requested`] — what the app asked the controller
//!   to do (the RawHci LE Connection Update arguments, and/or the
//!   main.conf system defaults).
//! * [`ParameterTier::Observed`] — what an event interface actually
//!   reported: the mgmt `New Connection Parameter` event (R8's
//!   observer), and/or the BT_PHY socket read for the PHY.
//! * [`ParameterTier::Unknown`] — no evidence. Logged as unknown,
//!   never as the requested value.
//!
//! The unit conventions: intervals and supervision timeout arrive in
//! the BT spec's units (interval × 1.25 ms, timeout × 10 ms) — the
//! model keeps the raw units and converts only for display. The
//! ASHA-required interval 16 = 20 ms comes from the spec's table; the
//! existing `SystemConfig::interval_is_asha_ok` encodes the same
//! fact.
//!
//! This module OBSERVES; it never requests anything itself (the
//! RawHci arming path keeps its configuration behavior) and never
//! blocks streaming on a parameter being merely unknown — the R7
//! gate's contract (mandatory transport readiness only) is
//! preserved: parameter observations are diagnostics, not
//! preconditions.

use crate::mgmt_observer::MgmtEvent;

/// The BT spec's interval unit: 1.25 ms (Vol 6, Part B, 4.5.1).
pub const INTERVAL_UNIT_MS: f64 = 1.25;
/// The BT spec's supervision-timeout unit: 10 ms.
pub const SUPERVISION_UNIT_MS: f64 = 10.0;
/// The ASHA-required connection interval, in spec units (16 × 1.25
/// ms = 20 ms).
pub const ASHA_INTERVAL_UNITS: u16 = 16;

/// Where a parameter value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterTier {
    /// The app asked for this value (no evidence it holds).
    Requested,
    /// An event interface reported this value.
    Observed,
    /// No evidence at all.
    Unknown,
}

/// One connection-parameter snapshot for one device, in spec units.
/// Every field carries its tier so a consumer can never mistake a
/// request for an observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionParameters {
    /// The device address the parameters belong to (mgmt events are
    /// identity-resolved by the kernel).
    pub address: String,
    /// Interval range min, spec units (× 1.25 ms).
    pub min_interval: Option<(u16, ParameterTier)>,
    /// Interval range max, spec units.
    pub max_interval: Option<(u16, ParameterTier)>,
    /// Connection latency (events), spec units.
    pub latency: Option<(u16, ParameterTier)>,
    /// Supervision timeout, spec units (× 10 ms).
    pub supervision_timeout: Option<(u16, ParameterTier)>,
}

impl ConnectionParameters {
    /// The parameters as REQUESTED (the RawHci arming arguments).
    /// `link` is the same `LinkParams` the side's connect path used.
    #[cfg(feature = "side")]
    pub fn requested(link: &crate::asha_side::LinkParams, address: &str) -> Self {
        Self {
            address: address.to_owned(),
            min_interval: Some((link.interval, ParameterTier::Requested)),
            max_interval: Some((link.interval, ParameterTier::Requested)),
            latency: Some((link.latency, ParameterTier::Requested)),
            supervision_timeout: Some((link.timeout, ParameterTier::Requested)),
        }
    }

    /// The parameters as OBSERVED from an mgmt `New Connection
    /// Parameter` event (R8). None for other events.
    pub fn from_mgmt_event(event: &MgmtEvent) -> Option<Self> {
        match event {
            MgmtEvent::NewConnectionParameter {
                address,
                min_interval_units,
                max_interval_units,
                latency,
                supervision_timeout_units,
                ..
            } => Some(Self {
                address: address.clone(),
                min_interval: Some((*min_interval_units, ParameterTier::Observed)),
                max_interval: Some((*max_interval_units, ParameterTier::Observed)),
                latency: Some((*latency, ParameterTier::Observed)),
                supervision_timeout: Some((*supervision_timeout_units, ParameterTier::Observed)),
            }),
            _ => None,
        }
    }

    /// A fully-unknown snapshot (the honest pre-event state).
    pub fn unknown(address: &str) -> Self {
        Self {
            address: address.to_owned(),
            min_interval: None,
            max_interval: None,
            latency: None,
            supervision_timeout: None,
        }
    }

    /// Overlay `newer` observations over `self`: every OBSERVED value
    /// in `newer` replaces the corresponding value (whatever its
    /// previous tier); Requested/absent fields leave `self` alone.
    /// This is how requested-then-observed tracking composes.
    pub fn observe(&mut self, newer: &ConnectionParameters) {
        if !newer.address.is_empty() && !self.address.eq_ignore_ascii_case(&newer.address) {
            return; // not this device: never overwrite with another's
        }
        for (slot, val) in [
            (&mut self.min_interval, &newer.min_interval),
            (&mut self.max_interval, &newer.max_interval),
            (&mut self.latency, &newer.latency),
            (&mut self.supervision_timeout, &newer.supervision_timeout),
        ] {
            if let Some((v, ParameterTier::Observed)) = *val {
                *slot = Some((v, ParameterTier::Observed));
            }
        }
    }

    /// The observed interval rendered for logs (`"20.0 ms (observed)"
    /// / `"20.0 ms (requested)"` / `"unknown"`). The single value:
    /// the max of the range (the binding constraint of an interval
    /// range).
    pub fn interval_display(&self) -> String {
        match (self.max_interval, self.min_interval) {
            (Some((v, tier)), _) | (_, Some((v, tier))) => {
                let ms = v as f64 * INTERVAL_UNIT_MS;
                let tier = match tier {
                    ParameterTier::Observed => "observed",
                    ParameterTier::Requested => "requested",
                    ParameterTier::Unknown => "unknown",
                };
                format!("{ms:.1} ms ({tier})")
            }
            (None, None) => "unknown".to_owned(),
        }
    }

    /// Whether the OBSERVED max interval satisfies the ASHA
    /// requirement (≤ 16 units = 20 ms). `None` when no observation
    /// exists — unknown is NOT a violation (fail-open here is
    /// deliberate: parameters are diagnostics, never a stream
    /// precondition; the RawHci/main.conf warnings own that channel).
    pub fn observed_interval_is_asha_ok(&self) -> Option<bool> {
        match (self.max_interval, self.min_interval) {
            (Some((v, ParameterTier::Observed)), _) | (_, Some((v, ParameterTier::Observed))) => {
                Some(v <= ASHA_INTERVAL_UNITS)
            }
            _ => None,
        }
    }
}

/// One PHY report for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhyReport {
    pub address: String,
    /// The PHY rates (e.g. "2M TX+RX"); `None` = unknown/unreadable.
    pub phy: Option<String>,
    pub tier: ParameterTier,
}

impl PhyReport {
    pub fn observed(address: &str, phy: String) -> Self {
        Self {
            address: address.to_owned(),
            phy: Some(phy),
            tier: ParameterTier::Observed,
        }
    }
    pub fn unknown(address: &str) -> Self {
        Self {
            address: address.to_owned(),
            phy: None,
            tier: ParameterTier::Unknown,
        }
    }
    pub fn display(&self) -> String {
        match (&self.phy, self.tier) {
            (Some(p), ParameterTier::Observed) => format!("{p} (observed)"),
            (Some(p), _) => format!("{p} (requested)"),
            (None, _) => "unknown".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "side")]
    use crate::asha_side::LinkParams;
    use crate::mgmt_observer::MgmtAddressType;

    const DEV: &str = "5C:09:B0:21:F6:95";

    fn observed_event(min: u16, max: u16, lat: u16, sup: u16) -> MgmtEvent {
        MgmtEvent::NewConnectionParameter {
            controller: 0,
            address: DEV.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            min_interval_units: min,
            max_interval_units: max,
            latency: lat,
            supervision_timeout_units: sup,
        }
    }

    #[cfg(feature = "side")]
    #[test]
    fn requested_parameters_carry_the_requested_tier() {
        let link = LinkParams {
            interval: 16,
            latency: 10,
            timeout: 100,
            ..Default::default()
        };
        let p = ConnectionParameters::requested(&link, DEV);
        assert_eq!(p.min_interval, Some((16, ParameterTier::Requested)));
        assert_eq!(p.supervision_timeout, Some((100, ParameterTier::Requested)));
        // A request is not an observation: no ASHA verdict.
        assert_eq!(p.observed_interval_is_asha_ok(), None);
        assert_eq!(p.interval_display(), "20.0 ms (requested)");
    }

    #[test]
    fn mgmt_events_provide_observed_parameters() {
        let ev = observed_event(16, 16, 10, 100);
        let p = ConnectionParameters::from_mgmt_event(&ev).expect("params");
        assert_eq!(p.max_interval, Some((16, ParameterTier::Observed)));
        assert_eq!(p.observed_interval_is_asha_ok(), Some(true));
        assert_eq!(p.interval_display(), "20.0 ms (observed)");
        // The 30 ms default (24 units) that starved credits in the
        // field run: observed and NOT ok.
        let p = ConnectionParameters::from_mgmt_event(&observed_event(24, 24, 10, 100)).unwrap();
        assert_eq!(p.observed_interval_is_asha_ok(), Some(false));
    }

    #[cfg(feature = "side")]
    #[test]
    fn an_observation_overlays_a_request() {
        let link = LinkParams::default(); // interval 16 requested
        let mut p = ConnectionParameters::requested(&link, DEV);
        let obs = ConnectionParameters::from_mgmt_event(&observed_event(24, 24, 10, 100)).unwrap();
        p.observe(&obs);
        // The observed 24 replaced the requested 16; latency observed.
        assert_eq!(p.max_interval, Some((24, ParameterTier::Observed)));
        assert_eq!(p.latency, Some((10, ParameterTier::Observed)));
        assert_eq!(p.observed_interval_is_asha_ok(), Some(false));
        assert_eq!(p.interval_display(), "30.0 ms (observed)");
    }

    #[cfg(feature = "side")]
    #[test]
    fn a_request_never_overwrites_an_observation() {
        let mut p =
            ConnectionParameters::from_mgmt_event(&observed_event(24, 24, 10, 100)).unwrap();
        let req = ConnectionParameters::requested(&LinkParams::default(), DEV);
        p.observe(&req); // requests do not overlay observations
        assert_eq!(
            p.max_interval,
            Some((24, ParameterTier::Observed)),
            "the observation held"
        );
    }

    #[test]
    fn another_devices_parameters_never_overlay() {
        let mut p =
            ConnectionParameters::from_mgmt_event(&observed_event(16, 16, 10, 100)).unwrap();
        let mut other = ConnectionParameters::unknown("AA:BB:CC:DD:EE:11");
        other.min_interval = Some((40, ParameterTier::Observed));
        p.observe(&other);
        assert_eq!(
            p.min_interval,
            Some((16, ParameterTier::Observed)),
            "not this device"
        );
    }

    #[test]
    fn partial_observations_only_fill_what_they_carry() {
        let mut p = ConnectionParameters::unknown(DEV);
        let mut partial = ConnectionParameters::unknown(DEV);
        partial.max_interval = Some((16, ParameterTier::Observed));
        p.observe(&partial);
        assert_eq!(p.max_interval, Some((16, ParameterTier::Observed)));
        assert_eq!(p.latency, None, "unobserved stays unknown");
        assert_eq!(p.interval_display(), "20.0 ms (observed)");
    }

    #[test]
    fn unknown_renders_honestly() {
        let p = ConnectionParameters::unknown(DEV);
        assert_eq!(p.interval_display(), "unknown");
        assert_eq!(p.observed_interval_is_asha_ok(), None);
        let r = PhyReport::unknown(DEV);
        assert_eq!(r.display(), "unknown");
        assert_eq!(
            PhyReport::observed(DEV, "2M TX+RX".into()).display(),
            "2M TX+RX (observed)"
        );
    }

    #[test]
    fn the_supervision_and_latency_tiers_survive_the_round_trip() {
        let p = ConnectionParameters::from_mgmt_event(&observed_event(16, 16, 42, 320)).unwrap();
        assert_eq!(p.latency, Some((42, ParameterTier::Observed)));
        assert_eq!(p.supervision_timeout, Some((320, ParameterTier::Observed)));
        // 320 × 10 ms = 3.2 s supervision.
        assert_eq!(320.0 * SUPERVISION_UNIT_MS, 3200.0);
    }
}
