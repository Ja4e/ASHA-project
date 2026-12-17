// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stage C: the known-aids READERS — resolving an unknown MAC whose
//! advertisement matches a known hearing aid, and preserving identity
//! across address rotation.
//!
//! The store's write path (R1) has existed since the first phase;
//! `find` / `find_by_advert` / `mac_is_known` were never read. This
//! module is the reader bridge between the store and the reconnect
//! engine:
//!
//! * [`resolve_advert`] — an advertisement (the R2 service-data
//!   payload: HiSyncId prefix + side + binaural flag) resolves to a
//!   known aid. A match is PROBABLE identity, never verified: only
//!   the GATT ReadOnlyProperties read verifies (the store's own
//!   contract). AMBIGUOUS matches are rejected: two known aids with
//!   the same (prefix, side) cannot be distinguished by the
//!   advertisement, and guessing one would misattribute a device.
//!
//! * [`KnownAidResolver::candidate_for`] — the reconnect path's
//!   lookup: a tracked MAC that rotated maps to the known aid's
//!   identity (and its last-seen MAC is the better connect
//!   candidate).
//!
//! * [`KnownAidResolver::claim`] — identity-claim bookkeeping: at
//!   most ONE live MAC may claim a known aid at a time (two devices
//!   are never mapped to the same known aid); claims are
//!   generation-stamped, so a stale generation's claim cannot evict
//!   the current generation's (a superseded recovery never steals
//!   the identity mid-flight).
//!
//! What matching does NOT do: the store's contract is preserved —
//! an advertisement match alone never proves identity (the caller
//! labels it `probable`; verification stays at DeviceReady).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::app::device_lifecycle::Side;
use crate::app::known_aids::{KnownAid, KnownAidsStore};

/// An advertisement identity resolution outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvertResolution {
    /// The advertisement matches exactly one known aid (probable
    /// identity; GATT verification still required).
    Matched { aid: KnownAid },
    /// The prefix+side matches two or more known aids: REJECTED —
    /// which one it is cannot be decided from the advertisement.
    Ambiguous { candidates: usize },
    /// No known aid matches.
    Unknown,
    /// The store is not available (tests / open failure).
    NoStore,
}

/// The reader bridge (one per application).
pub struct KnownAidResolver {
    store: Option<Arc<KnownAidsStore>>,
    /// A known-aid key — (hi_sync_id, side), the SAME composite the
    /// store keys records by (both aids of a binaural pair share the
    /// HiSyncId; the side bit is what tells the two ears apart) →
    /// the MAC currently claiming it, and the claim's generation.
    /// A `hi_sync_id`-only key would let the LEFT aid's claim refuse
    /// the RIGHT aid's (the pair-mate collision the rotation suites
    /// catch).
    claims: Mutex<HashMap<(u64, Side), (String, u64)>>,
    /// The newest GATT-verified generation per identity: an advert
    /// claim older than the verified generation is stale and refused.
    verified_generation: Mutex<HashMap<(u64, Side), u64>>,
}

impl KnownAidResolver {
    pub fn new(store: Option<Arc<KnownAidsStore>>) -> Self {
        Self {
            store,
            claims: Mutex::new(HashMap::new()),
            verified_generation: Mutex::new(HashMap::new()),
        }
    }

    /// Resolve an ASHA advertisement (the 4-byte HiSyncId prefix and
    /// the side, as the R2 parser extracted them from the service
    /// data) against the known-aids store. Ambiguity is REJECTED.
    pub fn resolve_advert(&self, prefix_le: [u8; 4], side: Side) -> AdvertResolution {
        let Some(store) = self.store.as_ref() else {
            return AdvertResolution::NoStore;
        };
        let prefix = u32::from_le_bytes(prefix_le) as u64;
        let matches: Vec<KnownAid> = store
            .all()
            .into_iter()
            .filter(|k| k.side == side && (k.hi_sync_id & 0xFFFF_FFFF) == prefix)
            .collect();
        match matches.len() {
            0 => AdvertResolution::Unknown,
            1 => AdvertResolution::Matched {
                aid: matches[0].clone(),
            },
            n => AdvertResolution::Ambiguous { candidates: n },
        }
    }

    /// The reconnect identity question: is this tracked MAC a known
    /// aid (possibly under a DIFFERENT, rotated address)?
    /// `Some(aid)` = the MAC is the aid's last-seen address OR the
    /// aid holds a live claim on this MAC. The aid's `last_mac` is
    /// the connect candidate (it may differ from `mac` — rotation).
    pub fn candidate_for(&self, mac: &str) -> Option<KnownAid> {
        let store = self.store.as_ref()?;
        let key = mac.trim().to_ascii_lowercase();
        // Direct: the aid's current last-seen address.
        if let Some(aid) = store
            .all()
            .into_iter()
            .find(|k| k.last_mac.to_ascii_lowercase() == key)
        {
            return Some(aid);
        }
        // A historical transport address of a verified aid (rotation
        // compatibility for a saved canonical MAC selection): still
        // resolves to the same GATT-verified identity key.
        if let Some(aid) = store.all().into_iter().find(|k| {
            store
                .macs_for_identity(k.hi_sync_id, k.side)
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&key))
        }) {
            return Some(aid);
        }
        // A live claim (a rotated address during active recovery):
        // the claim maps the aid's identity KEY — (hi_sync_id, side),
        // the same composite the store keys by — to the MAC currently
        // claiming it; the aid is looked up by that key, not by the
        // claim's MAC (which is exactly the address the store has NOT
        // verified yet).
        let claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(aid) = claims
            .iter()
            .find(|(_, (m, _))| m.eq_ignore_ascii_case(&key))
            .and_then(|((hi, side), _)| {
                store
                    .all()
                    .into_iter()
                    .find(|k| k.hi_sync_id == *hi && k.side == *side)
            })
        {
            return Some(aid);
        }
        None
    }

    /// Whether the MAC is known at all (store/history or live claim).
    pub fn mac_is_known(&self, mac: &str) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        let key = mac.trim().to_ascii_lowercase();
        if store.mac_is_known(&key) {
            return true;
        }
        let claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.values().any(|(m, _)| m.eq_ignore_ascii_case(&key))
    }

    /// All transport addresses associated with a verified identity
    /// (current + historical + a live claim): used by coordinator
    /// classification to match a persisted canonical MAC selection
    /// across address rotation WITHOUT treating a name fragment or a
    /// partial advertisement prefix as identity.
    pub fn macs_for_identity(&self, hi_sync_id: u64, side: Side) -> Vec<String> {
        let mut out = self
            .store
            .as_ref()
            .map(|s| s.macs_for_identity(hi_sync_id, side))
            .unwrap_or_default();
        let claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((holder, _)) = claims.get(&(hi_sync_id, side)) {
            let lower = holder.to_ascii_lowercase();
            if !out.iter().any(|m| m.eq_ignore_ascii_case(&lower)) {
                out.push(lower);
            }
        }
        out
    }

    /// Whether `mac` is a historical (rotated-away) address of the
    /// verified identity. A stale advert from an old BlueZ object at
    /// such an address must never claim/override the current verified
    /// last-seen address.
    pub fn is_historical_address(&self, hi_sync_id: u64, side: Side, mac: &str) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        store
            .mac_history_for(hi_sync_id, side)
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mac.trim()))
    }

    /// Record a GATT-verified identity read (DeviceReady / setup) for
    /// `mac`. The store has ALREADY remembered the identity (its
    /// last_mac is the verified address; the previous address moved to
    /// the store's transport-address history). This clears any live
    /// advert claim for the identity — a probable advertisement claim
    /// must never override a freshly verified full identity — and
    /// raises the minimum accepted claim generation, so a stale older
    /// event cannot steal the identity back.
    pub fn commit_verified(&self, hi_sync_id: u64, side: Side, _mac: &str, generation: u64) {
        let key = (hi_sync_id, side);
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.remove(&key);
        let mut floors = self
            .verified_generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let floor = floors.entry(key).or_insert(0);
        if generation > *floor {
            *floor = generation;
        }
    }

    /// Claim a known aid (its FULL identity key — hi_sync_id AND
    /// side) for a MAC in a generation. Returns whether the claim
    /// was granted:
    /// * a free identity: granted;
    /// * the same MAC already claims it: granted (refresh);
    /// * another MAC claims it: granted ONLY when the claimant's
    ///   generation is older than the caller's (the newer generation
    ///   owns the recovery — the old claim is stale by definition).
    ///   A claim from an OLDER generation than the current holder's
    ///   is REFUSED (a superseded recovery cannot steal identity).
    pub fn claim(&self, hi_sync_id: u64, side: Side, mac: &str, generation: u64) -> bool {
        let key = (hi_sync_id, side);
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        let floor = self
            .verified_generation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied()
            .unwrap_or(0);
        if generation < floor {
            tracing::warn!(
                "[KNOWN-AIDS] identity {hi_sync_id:x}/{} claim by {mac} (gen {generation}) \
                 refused: older than the verified generation {floor}",
                side.name()
            );
            return false;
        }
        if floor > 0 && generation == floor {
            // Same generation as the GATT verification: only the
            // verified identity's current address may refresh; a
            // different (possibly stale) address needs a strictly
            // newer observation generation.
            let verified_mac = self
                .store
                .as_ref()
                .and_then(|store| store.find(hi_sync_id, side))
                .map(|aid| aid.last_mac);
            if verified_mac
                .as_deref()
                .is_some_and(|verified| !verified.eq_ignore_ascii_case(mac.trim()))
            {
                tracing::warn!(
                    "[KNOWN-AIDS] identity {hi_sync_id:x}/{} claim by {mac} (gen {generation}) \
                     refused: same generation as verification at {verified_mac:?}",
                    side.name()
                );
                return false;
            }
        }
        match claims.get(&key) {
            None => {
                claims.insert(key, (mac.to_ascii_lowercase(), generation));
                true
            }
            Some((holder, holder_gen)) => {
                if holder.eq_ignore_ascii_case(mac) {
                    claims.insert(key, (mac.to_ascii_lowercase(), generation));
                    return true;
                }
                if *holder_gen < generation {
                    claims.insert(key, (mac.to_ascii_lowercase(), generation));
                    true
                } else {
                    tracing::warn!(
                        "[KNOWN-AIDS] identity {hi_sync_id:x}/{} claim by {mac} (gen {generation}) \
                         refused: held by {holder} (gen {holder_gen})",
                        side.name()
                    );
                    false
                }
            }
        }
    }

    /// Release a claim (device removal / shutdown).
    pub fn release(&self, hi_sync_id: u64, side: Side, mac: &str) {
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        if claims
            .get(&(hi_sync_id, side))
            .is_some_and(|(m, _)| m.eq_ignore_ascii_case(mac))
        {
            claims.remove(&(hi_sync_id, side));
        }
    }

    /// The known-aid fallback for `find_current_address` (Stage C 6):
    /// given the MAC a reconnect worker tracks, return the address to
    /// actually connect — the aid's last-seen MAC when the tracked
    /// MAC differs (rotation), and whether the aid was OBSERVED (the
    /// store's last-seen is a hint, not an observation: `observed`
    /// stays false unless the tracked MAC IS the last-seen one).
    ///
    /// The ROTATION direction (the review's defect): a worker
    /// tracking the aid's OLD address `A` while a rediscovery
    /// advertises the same identity at `C` (a live claim) must
    /// connect `C`, not `A` — `A` is exactly the stale address the
    /// rotation invalidated. The claim table is checked FIRST: its
    /// holder is the most recent observation of the identity (an
    /// advertisement seen moments ago beats a last-connect address
    /// that may be minutes old).
    pub fn find_current_address(&self, mac: &str) -> (String, bool) {
        let Some(aid) = self.candidate_for(mac) else {
            return (mac.to_owned(), false);
        };
        // A live claim is an observation:
        // * held by a DIFFERENT MAC -> that rediscovered address is
        //   the current target (not the stale tracked one);
        // * held by THIS MAC -> this MAC is the current target (never
        //   the older stored/re-verified address).
        {
            let claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((holder, _)) = claims.get(&(aid.hi_sync_id, aid.side)) {
                if !holder.eq_ignore_ascii_case(mac) {
                    tracing::info!(
                        "[KNOWN-AIDS] {mac} rotated: connecting the rediscovered \
                         address {holder} (identity {:x}/{})",
                        aid.hi_sync_id,
                        aid.side.name()
                    );
                    return (holder.clone(), true); // an advert IS an observation
                }
                return (holder.clone(), true);
            }
        }
        // No live advert claim: the store's GATT-verified last-seen
        // address is the current address. A tracked historical address
        // maps to it (observed=false: a hint, not a sighting).
        let same = aid.last_mac.eq_ignore_ascii_case(mac);
        if !same {
            tracing::info!(
                "[KNOWN-AIDS] {mac} rotates: connecting the known aid's \
                 current address {} instead",
                aid.last_mac
            );
        }
        (aid.last_mac.clone(), same)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::device_lifecycle::AshaIdentity;

    const LEFT_MAC: &str = "AA:AA:AA:AA:AA:01";
    const LEFT_ROTATED: &str = "AA:AA:AA:AA:AA:99";

    fn identity(mac: &str, hi: u64, side: Side) -> AshaIdentity {
        AshaIdentity {
            mac: mac.to_owned(),
            hi_sync_id: hi,
            side,
            binaural: true,
            codecs: 0x0F,
        }
    }

    fn resolver_with_aid() -> KnownAidResolver {
        let store = Arc::new(KnownAidsStore::in_memory());
        store.remember(&identity(LEFT_MAC, 0x1122334455667788, Side::Left));
        KnownAidResolver::new(Some(store))
    }

    #[test]
    fn known_mac_lookup_finds_the_aid() {
        let r = resolver_with_aid();
        assert!(r.mac_is_known(LEFT_MAC));
        assert!(!r.mac_is_known("CC:CC:CC:CC:CC:03"));
        assert!(r.candidate_for(LEFT_MAC).is_some());
    }

    #[test]
    fn advertisement_lookup_resolves_the_known_aid() {
        let r = resolver_with_aid();
        // The advertisement carries the HiSyncId's first four bytes,
        // little-endian: 0x55667788 of 0x1122334455667788.
        let prefix = (0x55667788u32).to_le_bytes();
        match r.resolve_advert(prefix, Side::Left) {
            AdvertResolution::Matched { aid } => {
                assert_eq!(aid.hi_sync_id, 0x1122334455667788);
                assert_eq!(aid.side, Side::Left);
            }
            other => panic!("expected a match, got {other:?}"),
        }
    }

    #[test]
    fn wrong_side_or_prefix_is_unknown() {
        let r = resolver_with_aid();
        let prefix = (0x55667788u32).to_le_bytes();
        assert_eq!(
            r.resolve_advert(prefix, Side::Right),
            AdvertResolution::Unknown
        );
        let wrong = (0xDEADBEEFu32).to_le_bytes();
        assert_eq!(
            r.resolve_advert(wrong, Side::Left),
            AdvertResolution::Unknown
        );
    }

    #[test]
    fn ambiguous_advert_matches_are_rejected() {
        let store = Arc::new(KnownAidsStore::in_memory());
        // Two aids share the same 4-byte prefix and side: the
        // advertisement cannot distinguish them.
        store.remember(&identity(
            "AA:AA:AA:AA:AA:01",
            0xAAAA000055667788,
            Side::Left,
        ));
        store.remember(&identity(
            "BB:BB:BB:BB:BB:02",
            0xBBBB000055667788,
            Side::Left,
        ));
        let r = KnownAidResolver::new(Some(store));
        let prefix = (0x55667788u32).to_le_bytes();
        match r.resolve_advert(prefix, Side::Left) {
            AdvertResolution::Ambiguous { candidates } => assert_eq!(candidates, 2),
            other => panic!("expected ambiguity, got {other:?}"),
        }
    }

    #[test]
    fn rotated_mac_recognition_via_claims() {
        let r = resolver_with_aid();
        // The aid rotated: its tracked MAC no longer matches the
        // store's last-seen, but a claim maps the new MAC to it.
        assert!(r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 1));
        assert!(r.mac_is_known(LEFT_ROTATED));
        assert!(r.candidate_for(LEFT_ROTATED).is_some());
    }

    #[test]
    fn find_current_address_follows_rotation() {
        let r = resolver_with_aid();
        // Not rotated: the same address (the store normalizes to
        // lowercase), "observed" hint true.
        assert_eq!(
            r.find_current_address(LEFT_MAC),
            (LEFT_MAC.to_ascii_lowercase(), true)
        );
        // Claimed rotation: the OLD tracked address follows the live
        // claimed address (an advert IS an observation).
        r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 1);
        assert_eq!(
            r.find_current_address(LEFT_MAC),
            (LEFT_ROTATED.to_ascii_lowercase(), true)
        );
        // Asking for the claim holder itself targets THAT address,
        // never the older stored address.
        assert_eq!(
            r.find_current_address(LEFT_ROTATED),
            (LEFT_ROTATED.to_ascii_lowercase(), true)
        );
        // An unknown MAC: unchanged, not observed.
        assert_eq!(
            r.find_current_address("CC:CC:CC:CC:CC:03"),
            ("CC:CC:CC:CC:CC:03".to_owned(), false)
        );
    }

    #[test]
    fn duplicate_identity_prevention() {
        let r = resolver_with_aid();
        // Another MAC tries to claim the SAME aid in the SAME (or
        // newer-but-losing) generation: refused while the holder's
        // generation is not older.
        assert!(r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 5));
        assert!(
            !r.claim(0x1122334455667788, Side::Left, "DD:DD:DD:DD:DD:04", 5),
            "two devices must never map to the same known aid"
        );
        assert!(!r.mac_is_known("DD:DD:DD:DD:DD:04"));
    }

    #[test]
    fn stale_generation_cannot_steal_identity() {
        let r = resolver_with_aid();
        // Generation 7 holds the claim; a STALE worker (generation 3)
        // tries to claim for its own MAC: refused.
        assert!(r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 7));
        assert!(!r.claim(0x1122334455667788, Side::Left, "EE:EE:EE:EE:EE:05", 3));
        // A NEWER generation (the current recovery) may take over.
        assert!(r.claim(0x1122334455667788, Side::Left, "EE:EE:EE:EE:EE:05", 9));
    }

    #[test]
    fn release_drops_the_claim() {
        let r = resolver_with_aid();
        r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 1);
        r.release(0x1122334455667788, Side::Left, LEFT_ROTATED);
        assert!(!r.mac_is_known(LEFT_ROTATED));
        // Releasing someone else's claim is a no-op.
        r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 1);
        r.release(0x1122334455667788, Side::Left, "FF:FF:FF:FF:FF:06");
        assert!(r.mac_is_known(LEFT_ROTATED));
    }

    #[test]
    fn no_store_degrades_cleanly() {
        let r = KnownAidResolver::new(None);
        assert_eq!(
            r.resolve_advert([0; 4], Side::Left),
            AdvertResolution::NoStore
        );
        assert!(!r.mac_is_known(LEFT_MAC));
        assert_eq!(
            r.find_current_address(LEFT_MAC),
            (LEFT_MAC.to_owned(), false)
        );
    }

    #[test]
    fn verified_identity_supersedes_a_probable_claim_and_history_maps_old_mac() {
        let store = Arc::new(KnownAidsStore::in_memory());
        let old = identity(LEFT_MAC, 0x1122334455667788, Side::Left);
        store.remember(&old);
        let r = KnownAidResolver::new(Some(Arc::clone(&store)));
        // An advert claims a probable rotated address C.
        assert!(r.claim(0x1122334455667788, Side::Left, LEFT_ROTATED, 2));
        assert_eq!(
            r.find_current_address(LEFT_MAC),
            (LEFT_ROTATED.to_ascii_lowercase(), true)
        );
        // GATT verification then proves the identity at a DIFFERENT
        // address D: remember updates last_mac + keeps old address in
        // history, and commit_verified clears the probable claim.
        let verified = identity("DD:DD:DD:DD:DD:04", 0x1122334455667788, Side::Left);
        store.remember(&verified);
        r.commit_verified(0x1122334455667788, Side::Left, &verified.mac, 3);
        assert_eq!(
            r.find_current_address(LEFT_MAC),
            (verified.mac.to_ascii_lowercase(), false),
            "the old configured/tracked MAC maps to the verified address"
        );
        assert_eq!(
            r.find_current_address(&verified.mac),
            (verified.mac.to_ascii_lowercase(), true)
        );
        assert!(
            !r.find_current_address(LEFT_MAC)
                .0
                .eq_ignore_ascii_case(LEFT_ROTATED),
            "a stale probable claim never overrides the verified identity"
        );
        // A stale generation claim cannot steal the identity back.
        assert!(!r.claim(0x1122334455667788, Side::Left, "EE:EE:EE:EE:EE:05", 1));
        assert_eq!(
            r.find_current_address(LEFT_MAC),
            (verified.mac.to_ascii_lowercase(), false)
        );
    }

    #[test]
    fn identity_mac_history_is_available_for_configured_selection_matching() {
        let store = Arc::new(KnownAidsStore::in_memory());
        store.remember(&identity(LEFT_MAC, 0x1122334455667788, Side::Left));
        let r = KnownAidResolver::new(Some(Arc::clone(&store)));
        store.remember(&identity(LEFT_ROTATED, 0x1122334455667788, Side::Left));
        r.commit_verified(0x1122334455667788, Side::Left, LEFT_ROTATED, 2);
        let macs = r.macs_for_identity(0x1122334455667788, Side::Left);
        assert!(macs.iter().any(|m| m.eq_ignore_ascii_case(LEFT_MAC)));
        assert!(macs.iter().any(|m| m.eq_ignore_ascii_case(LEFT_ROTATED)));
        // The claim lookup for the historical MAC still finds the aid.
        assert_eq!(
            r.candidate_for(LEFT_MAC).unwrap().hi_sync_id,
            0x1122334455667788
        );
    }

    #[test]
    fn same_generation_stale_claim_at_an_old_address_is_refused_after_verification() {
        let store = Arc::new(KnownAidsStore::in_memory());
        store.remember(&identity(LEFT_MAC, 0x1122334455667788, Side::Left));
        let r = KnownAidResolver::new(Some(Arc::clone(&store)));
        let verified = identity(LEFT_ROTATED, 0x1122334455667788, Side::Left);
        store.remember(&verified);
        r.commit_verified(0x1122334455667788, Side::Left, &verified.mac, 1);
        assert!(r.is_historical_address(0x1122334455667788, Side::Left, LEFT_MAC));
        // Same generation as verification, different (historical)
        // address: refused.
        assert!(!r.claim(0x1122334455667788, Side::Left, LEFT_MAC, 1));
        // A strictly newer observation generation can claim the next
        // legitimate rotated address.
        assert!(r.claim(0x1122334455667788, Side::Left, "EE:EE:EE:EE:EE:05", 2));
    }
}
