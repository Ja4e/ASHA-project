// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R10: fresh-address observation from the MGMT `Device Found`
//! broadcast — a supplementary RPA-rediscovery signal, not a
//! competing resolver.
//!
//! The investigation (kernel net/bluetooth/hci_event.c,
//! `process_adv_report`) settled the ownership question:
//!
//! * the KERNEL resolves RPAs to identity before emitting any mgmt
//!   `Device Found` event (`irk = hci_get_irk(...); bdaddr =
//!   &irk->bdaddr`) — and it also drops a cached RPA the moment a
//!   peer advertises on its identity. BlueZ consumes those same
//!   resolved events, so BlueZ's device map (and our R2/R3 layers
//!   over it) already see identity-resolved addresses whenever the
//!   IRK is known. A parallel RPA resolver in this app would
//!   duplicate the kernel — NOT implemented, by design.
//! * What the app can still USE: the observation that a given
//!   address was seen advertising RIGHT NOW, with a timestamp. R3's
//!   candidate freshness currently keys on when the RESOLVER last
//!   walked BlueZ's object map; an mgmt `Device Found` for the same
//!   device is a direct, kernel-timestamped confirmation that the
//!   address is live — a strictly better freshness signal when the
//!   MGMT socket is available (CAP_NET_ADMIN), and absent otherwise.
//!
//! This module is a small observation cache: [`AddressObservations`]
//! records `Device Found` addresses (identity-resolved by the kernel
//! already) with their observation time, keyed by the address the
//! event carried; consumers ask "when did I last see THIS address
//! advertising?" and treat a recent observation as freshness
//! evidence. It never initiates anything: no scans, no connections,
//! no device-record creation (BlueZ owns discovery; R1's store owns
//! identity).
//!
//! Generation safety: each observation records the app's reconnect
//! generation at the time of the event, and [`AddressObservations::
//! age_of`] accepts the caller's CURRENT generation — an observation
//! from a superseded generation is reported as `None` (unknown), so
//! stale observations can never masquerade as fresh evidence, exactly
//! like the R9 evidence discipline.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use crate::mgmt_observer::MgmtEvent;

/// One observed address: when, and in which generation.
#[derive(Debug, Clone, Copy)]
struct Observation {
    at: Instant,
    generation: u64,
}

/// The bounded observation cache (per process; wrapped in a Mutex by
/// the owner). Bounded: at most [`AddressObservations::MAX_ENTRIES`]
/// addresses are remembered (a scanning environment sees hundreds of
/// random devices; only the app's own aids matter, and the LRU-ish
/// eviction on overflow keeps the map flat).
pub struct AddressObservations {
    inner: Mutex<HashMap<String, Observation>>,
}

impl AddressObservations {
    /// The bound on remembered addresses.
    pub const MAX_ENTRIES: usize = 64;

    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Record a `Device Found` event (the kernel already
    /// identity-resolved the address; we just timestamp it). Events
    /// carrying no address (Index Added, ...) are ignored. Duplicate
    /// reports for the same address simply refresh the timestamp —
    /// the newest observation wins, which is the whole point.
    pub fn observe(&self, event: &MgmtEvent, generation: u64) {
        let address = match event {
            MgmtEvent::DeviceFound { address, .. } => address.clone(),
            MgmtEvent::DeviceConnected { address, .. } => address.clone(),
            _ => return,
        };
        if address.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.len() >= Self::MAX_ENTRIES && !inner.contains_key(&address) {
            // Evict the OLDEST observation (a full scan with overflow
            // forgets the least recently seen device, never an
            // actively advertising one).
            if let Some(oldest) = inner
                .iter()
                .min_by_key(|(_, o)| o.at)
                .map(|(k, _)| k.clone())
            {
                inner.remove(&oldest);
            }
        }
        inner.insert(
            address.to_ascii_lowercase(),
            Observation {
                at: Instant::now(),
                generation,
            },
        );
    }

    /// How long ago the address was last observed advertising (or
    /// connected), IF the observation belongs to the caller's current
    /// generation. `None` = never observed, or observed in an older
    /// generation (stale by definition).
    pub fn age_of(&self, address: &str, current_generation: u64) -> Option<std::time::Duration> {
        let key = address.trim().to_ascii_lowercase();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let obs = inner.get(&key)?;
        if obs.generation != current_generation {
            return None;
        }
        Some(Instant::now().saturating_duration_since(obs.at))
    }

    /// Whether the address was observed within `window` in the given
    /// generation — the R3 freshness question, answered with kernel
    /// evidence when it exists.
    pub fn is_fresh(
        &self,
        address: &str,
        current_generation: u64,
        window: std::time::Duration,
    ) -> bool {
        self.age_of(address, current_generation)
            .is_some_and(|age| age <= window)
    }

    /// The number of remembered addresses (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Whether nothing is remembered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for AddressObservations {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mgmt_observer::MgmtAddressType;

    const DEV: &str = "5C:09:B0:21:F6:95";

    fn found(address: &str) -> MgmtEvent {
        MgmtEvent::DeviceFound {
            controller: 0,
            address: address.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            rssi: -55,
            eir: vec![],
        }
    }

    fn connected(address: &str) -> MgmtEvent {
        MgmtEvent::DeviceConnected {
            controller: 0,
            address: address.to_owned(),
            address_type: MgmtAddressType::LeRandom,
            initiated_by_us: true,
        }
    }

    #[test]
    fn a_device_found_observation_is_fresh_within_the_window() {
        let obs = AddressObservations::new();
        obs.observe(&found(DEV), 5);
        assert_eq!(obs.len(), 1);
        assert!(obs.is_fresh(DEV, 5, std::time::Duration::from_secs(300)));
        // Case-insensitive lookup (BlueZ spells vary).
        assert!(obs.is_fresh("5c:09:b0:21:f6:95", 5, std::time::Duration::from_secs(300)));
    }

    #[test]
    fn an_observation_from_an_older_generation_is_stale() {
        let obs = AddressObservations::new();
        obs.observe(&found(DEV), 2);
        // The reconnect worker was superseded: generation 3 must not
        // see generation 2's observation as freshness evidence.
        assert!(obs.age_of(DEV, 3).is_none());
        assert!(!obs.is_fresh(DEV, 3, std::time::Duration::from_secs(300)));
        // The same generation still sees it.
        assert!(obs.age_of(DEV, 2).is_some());
    }

    #[test]
    fn a_rotated_rpa_is_a_new_observations_key_not_an_identity() {
        let obs = AddressObservations::new();
        // The aid advertises at RPA 1, then rotates: both are
        // OBSERVED, neither is treated as the other.
        obs.observe(&found("6D:1A:C2:33:E7:A4"), 1);
        obs.observe(&found("77:88:99:AA:BB:CC"), 1);
        assert_eq!(obs.len(), 2);
        assert!(obs.is_fresh("6D:1A:C2:33:E7:A4", 1, std::time::Duration::from_secs(60)));
        assert!(obs.is_fresh("77:88:99:AA:BB:CC", 1, std::time::Duration::from_secs(60)));
    }

    #[test]
    fn duplicate_reports_refresh_the_timestamp() {
        let obs = AddressObservations::new();
        obs.observe(&found(DEV), 1);
        std::thread::sleep(std::time::Duration::from_millis(25));
        obs.observe(&found(DEV), 1);
        assert_eq!(obs.len(), 1, "no duplicate keys");
        let age = obs.age_of(DEV, 1).expect("observed");
        assert!(
            age < std::time::Duration::from_millis(25),
            "the timestamp refreshed"
        );
    }

    #[test]
    fn connected_events_count_as_observations() {
        let obs = AddressObservations::new();
        obs.observe(&connected(DEV), 4);
        assert!(obs.is_fresh(DEV, 4, std::time::Duration::from_secs(1)));
    }

    #[test]
    fn unrelated_events_are_ignored() {
        let obs = AddressObservations::new();
        obs.observe(&MgmtEvent::IndexAdded { controller: 0 }, 1);
        obs.observe(
            &MgmtEvent::DeviceDisconnected {
                controller: 0,
                address: DEV.to_owned(),
                address_type: MgmtAddressType::LeRandom,
                reason: crate::mgmt_observer::DisconnectReason::ConnectionTimeout,
            },
            1,
        );
        assert!(
            obs.is_empty(),
            "only Found/Connected events are observations"
        );
    }

    #[test]
    fn the_cache_is_bounded_by_evicting_the_oldest() {
        let obs = AddressObservations::new();
        // Fill past the bound; the FIRST address (observed earliest)
        // must be the one evicted.
        for i in 0..=AddressObservations::MAX_ENTRIES {
            let mac = format!("AA:00:00:00:{:02X}:{:02X}", i / 256, i % 256);
            obs.observe(&found(&mac), 1);
        }
        assert!(obs.len() <= AddressObservations::MAX_ENTRIES);
        assert!(
            obs.age_of("AA:00:00:00:00:00", 1).is_none(),
            "the oldest was evicted"
        );
        // The most recent is still there.
        let last = format!(
            "AA:00:00:00:{:02X}:{:02X}",
            AddressObservations::MAX_ENTRIES / 256,
            AddressObservations::MAX_ENTRIES % 256
        );
        assert!(obs.age_of(&last, 1).is_some());
    }

    #[test]
    fn never_observed_is_stale_by_definition() {
        let obs = AddressObservations::new();
        assert!(obs.age_of(DEV, 1).is_none());
        assert!(!obs.is_fresh(DEV, 1, std::time::Duration::from_secs(300)));
        assert!(obs.is_empty());
    }
}
