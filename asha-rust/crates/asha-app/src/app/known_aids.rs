// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The known-aids store (R1 of the BlueCaster reconnection
//! investigation): the hearing aids this application has VERIFIED as
//! ASHA devices, persisted across restarts keyed by their stable ASHA
//! identity — `(hi_sync_id, side)` — not by their Bluetooth address
//! (which rotates for aids that use resolvable private addresses).
//!
//! What BlueCaster does with `hearing_aids.txt` (core/src/asha.rs):
//! only aids actually CONNECTED to are remembered, the record carries
//! the last-seen address plus what the aid advertised there (its side
//! and HiSyncId), and a bounded list keeps the file small. The record
//! here is the same idea adapted to our architecture:
//!
//! * the KEY is `(hi_sync_id, side)` — both aids of a binaural pair
//!   share a HiSyncId and are told apart by the side bit, so left and
//!   right are independent records (the ASHA advertisement carries
//!   only the first four HiSyncId bytes plus the side, and that pair
//!   is what an RPA-rotated aid can still be recognized by before
//!   connecting);
//! * the RECORD carries the last-seen MAC (a hint, never an identity:
//!   an RPA may have rotated the moment the record was written) and
//!   when it was seen;
//! * an entry is written ONLY after the GATT `ReadOnlyProperties`
//!   read succeeded at `DeviceReady` — an unverified advertisement is
//!   never a fully identified device (the discovery-side advert
//!   recognition of R2 is deliberately weaker than this);
//! * NO Bluetooth security material is stored: BlueZ remains the sole
//!   owner of bond/IRK/LTK storage. This file records identity, not
//!   keys.
//!
//! Writes go through the same atomic discipline as
//! [`crate::persistence`]: temp file + fsync + rename, with an
//! advisory lock beside the file. A malformed or partial file never
//! breaks startup: unreadable lines are skipped (the file is OUR
//! format, but a torn write or a manual edit must degrade to "we know
//! fewer aids", never to "the app refuses to start").

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::app::device_lifecycle::{AshaIdentity, Side};

/// How many aids the store keeps (BlueCaster's `KNOWN_MAX`: 16 — two
/// pairs of ears plus headroom, bounded so the file stays small).
pub const KNOWN_AIDS_MAX: usize = 16;

/// The default file name inside the config directory
/// (`hearing_aids.txt` in BlueCaster; ours is JSON, the name stays
/// recognizable).
pub const KNOWN_AIDS_FILE: &str = "known_hearing_aids.json";

/// One known hearing aid: a verified identity plus the last-seen
/// address hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownAid {
    /// The full 8-byte HiSyncId (GATT-verified; the advertisement
    /// exposes only the first four).
    pub hi_sync_id: u64,
    /// Which ear this aid is (part of the key).
    pub side: Side,
    /// Both aids of a binaural pair share the HiSyncId.
    pub binaural: bool,
    /// The codecs byte from ReadOnlyProperties.
    pub codecs: u8,
    /// The MAC address the aid was last seen with. A HINT for
    /// ordering connect candidates — never an identity (an RPA may
    /// have rotated since).
    pub last_mac: String,
}

/// One historical transport address of a verified aid. The known-aid
/// key remains the GATT-verified `(hi_sync_id, side)` identity; the
/// address history exists ONLY so a saved canonical config entry that
/// still names the aid's previous (rotated) MAC remains recognisable
/// across restarts. It is a compatibility hint, never an identity
/// proof: the identity key is still the GATT-verified pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownAidMacHistory {
    pub mac: String,
    pub hi_sync_id: u64,
    pub side: Side,
}

/// How many old addresses are retained per verified identity.
const MAC_HISTORY_PER_AID: usize = 8;

/// The serialized file: a versioned object so a future format change
/// can migrate rather than discard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct KnownAidsFile {
    version: u32,
    aids: Vec<KnownAid>,
    /// Additive, optional transport-address history (serde default
    /// keeps older files readable; omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mac_history: Vec<KnownAidMacHistory>,
}

impl Default for KnownAidsFile {
    fn default() -> Self {
        Self {
            version: 1,
            aids: Vec::new(),
            mac_history: Vec::new(),
        }
    }
}

/// The error type of a store operation (rendered into logs; never
/// fatal).
#[derive(Debug)]
pub enum KnownAidsError {
    Io(std::io::Error),
    Serde(serde_json::Error),
}

impl std::fmt::Display for KnownAidsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "known-aids I/O error: {e}"),
            Self::Serde(e) => write!(f, "known-aids parse error: {e}"),
        }
    }
}

/// The persistent store: load-once, mutate through [`Self::remember`],
/// every mutation rewritten atomically. Interior mutability through a
/// `Mutex` so the `DeviceReady` worker thread can call `remember`
/// without the caller holding state across threads.
pub struct KnownAidsStore {
    path: PathBuf,
    inner: Mutex<StoreData>,
}

#[derive(Debug, Clone, Default)]
struct StoreData {
    aids: Vec<KnownAid>,
    mac_history: Vec<KnownAidMacHistory>,
}

impl KnownAidsStore {
    /// Open (or initialize) the store at `path`. A missing file is an
    /// empty store; a MALFORMED file is logged and treated as empty
    /// (never fatal, never overwritten until the next successful
    /// `remember` — which rewrites a clean file).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, KnownAidsError> {
        let path = path.as_ref().to_path_buf();
        let data = Self::read_file(&path)?;
        tracing::debug!(
            "known-aids: {} hearing aid(s) loaded from {}",
            data.aids.len(),
            path.display()
        );
        Ok(Self {
            path,
            inner: Mutex::new(data),
        })
    }

    /// An in-memory store for tests (never touches the disk).
    pub fn in_memory() -> Self {
        Self {
            path: PathBuf::from("/nonexistent/known_hearing_aids.json"),
            inner: Mutex::new(StoreData::default()),
        }
    }

    /// Read and validate the file: a missing file is empty; a
    /// malformed file is empty (the caller logs the reason). Duplicate
    /// keys are collapsed (first wins), over-long lists truncated.
    fn read_file(path: &Path) -> Result<StoreData, KnownAidsError> {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StoreData::default()),
            Err(e) => return Err(KnownAidsError::Io(e)),
        };
        if raw.trim().is_empty() {
            return Ok(StoreData::default());
        }
        let parsed: KnownAidsFile = match serde_json::from_str(&raw) {
            Ok(p) => p,
            Err(e) => {
                // A malformed file (a torn write, a manual edit) never
                // breaks startup: the store degrades to "we know no
                // aids" and logs why. The file is NOT rewritten here —
                // the next successful `remember` writes a clean one.
                tracing::warn!(
                    "known-aids: {} is malformed ({e}); continuing with no known aids",
                    path.display()
                );
                return Ok(StoreData::default());
            }
        };
        let mut out: Vec<KnownAid> = Vec::new();
        for aid in parsed.aids {
            // Duplicates by the (hi_sync_id, side) key: first wins.
            if out
                .iter()
                .any(|k| k.hi_sync_id == aid.hi_sync_id && k.side == aid.side)
            {
                continue;
            }
            out.push(aid);
            if out.len() >= KNOWN_AIDS_MAX {
                break;
            }
        }
        let mut history: Vec<KnownAidMacHistory> = Vec::new();
        for entry in parsed.mac_history {
            let mac = entry.mac.trim().to_ascii_lowercase();
            if mac.is_empty()
                || !out
                    .iter()
                    .any(|a| a.hi_sync_id == entry.hi_sync_id && a.side == entry.side)
                || history.iter().any(|h| {
                    h.mac == mac && h.hi_sync_id == entry.hi_sync_id && h.side == entry.side
                })
            {
                continue;
            }
            history.push(KnownAidMacHistory {
                mac,
                hi_sync_id: entry.hi_sync_id,
                side: entry.side,
            });
        }
        // Bound per-identity history exactly like the write path.
        let mut per_key: std::collections::HashMap<(u64, Side), Vec<usize>> =
            std::collections::HashMap::new();
        for (idx, h) in history.iter().enumerate() {
            per_key.entry((h.hi_sync_id, h.side)).or_default().push(idx);
        }
        let mut drop_indices = std::collections::HashSet::new();
        for indices in per_key.values() {
            if indices.len() > MAC_HISTORY_PER_AID {
                let excess = indices.len() - MAC_HISTORY_PER_AID;
                for idx in &indices[..excess] {
                    drop_indices.insert(*idx);
                }
            }
        }
        let history: Vec<KnownAidMacHistory> = history
            .into_iter()
            .enumerate()
            .filter_map(|(idx, h)| (!drop_indices.contains(&idx)).then_some(h))
            .collect();
        Ok(StoreData {
            aids: out,
            mac_history: history,
        })
    }

    /// The store's file path (diagnostics).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// All known aids, ordered oldest first (insertion order).
    pub fn all(&self) -> Vec<KnownAid> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aids
            .clone()
    }

    /// Look up a known aid by the GATT-verified identity.
    pub fn find(&self, hi_sync_id: u64, side: Side) -> Option<KnownAid> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .aids
            .iter()
            .find(|k| k.hi_sync_id == hi_sync_id && k.side == side)
            .cloned()
    }

    /// Previous (rotated-away) transport addresses recorded for a
    /// verified identity. A hint for matching persisted canonical MAC
    /// selections across restarts; never an identity proof.
    pub fn mac_history_for(&self, hi_sync_id: u64, side: Side) -> Vec<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .mac_history
            .iter()
            .filter(|h| h.hi_sync_id == hi_sync_id && h.side == side)
            .map(|h| h.mac.clone())
            .collect()
    }

    /// All known transport addresses for one identity (current
    /// last-seen address plus historical rotated-away addresses).
    pub fn macs_for_identity(&self, hi_sync_id: u64, side: Side) -> Vec<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<String> = inner
            .aids
            .iter()
            .find(|k| k.hi_sync_id == hi_sync_id && k.side == side)
            .map(|a| vec![a.last_mac.clone()])
            .unwrap_or_default();
        for h in &inner.mac_history {
            if h.hi_sync_id == hi_sync_id && h.side == side && !out.contains(&h.mac) {
                out.push(h.mac.clone());
            }
        }
        out
    }

    /// Look up a known aid by the 4-byte advertisement identifier and
    /// side (the R2 discovery-side query: the advertisement exposes
    /// only the first four bytes of the HiSyncId). An advertisement
    /// identifier NEVER matches a full-GATT identity on its own — the
    /// side disambiguates, and the caller must treat the result as
    /// "probably this known aid", not as a verified identity.
    pub fn find_by_advert(&self, advert_id: [u8; 4], side: Side) -> Option<KnownAid> {
        let prefix = u32::from_le_bytes(advert_id) as u64;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .aids
            .iter()
            .find(|k| k.side == side && (k.hi_sync_id & 0xFFFF_FFFF) == prefix)
            .cloned()
    }

    /// Whether `mac` is the last-seen address of any known aid (the
    /// connect-candidate ordering hint of R3).
    pub fn mac_is_known(&self, mac: &str) -> bool {
        let key = mac.trim().to_ascii_lowercase();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .aids
            .iter()
            .any(|k| k.last_mac.to_ascii_lowercase() == key)
            || inner
                .mac_history
                .iter()
                .any(|h| h.mac.eq_ignore_ascii_case(&key))
    }

    /// Remember a verified aid: called ONLY with a GATT-verified
    /// [`AshaIdentity`] (the `DeviceReady` ReadOnlyProperties read).
    /// Duplicate records cannot exist: the key is
    /// `(hi_sync_id, side)`, an existing record is updated in place
    /// (its `last_mac` refreshes); the oldest entry is evicted only
    /// when a NEW key would exceed [`KNOWN_AIDS_MAX`].
    ///
    /// Returns whether the file was rewritten (false: the in-memory
    /// state changed but the store is the in-memory test form, or the
    /// write failed — the failure is logged, never propagated as
    /// fatal).
    pub fn remember(&self, identity: &AshaIdentity) -> bool {
        // Hold the store lock across the file rewrite so concurrent
        // verified-identity writers serialize: the file always reflects
        // the latest in-memory record (no reordered writes).
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = inner;
        let new_mac = identity.mac.trim().to_ascii_lowercase();
        let existing = data
            .aids
            .iter()
            .position(|k| k.hi_sync_id == identity.hi_sync_id && k.side == identity.side);
        let record = KnownAid {
            hi_sync_id: identity.hi_sync_id,
            side: identity.side,
            binaural: identity.binaural,
            codecs: identity.codecs,
            last_mac: new_mac.clone(),
        };
        match existing {
            Some(i) => {
                let old_mac = data.aids[i].last_mac.clone();
                if !old_mac.is_empty() && !old_mac.eq_ignore_ascii_case(&new_mac) {
                    if !data.mac_history.iter().any(|h| {
                        h.mac.eq_ignore_ascii_case(&old_mac)
                            && h.hi_sync_id == identity.hi_sync_id
                            && h.side == identity.side
                    }) {
                        data.mac_history.push(KnownAidMacHistory {
                            mac: old_mac.to_ascii_lowercase(),
                            hi_sync_id: identity.hi_sync_id,
                            side: identity.side,
                        });
                    }
                    // Bound per-identity history (oldest evicted).
                    let mut keep = Vec::with_capacity(data.mac_history.len());
                    let mut per_key: std::collections::HashMap<(u64, Side), Vec<usize>> =
                        std::collections::HashMap::new();
                    for (idx, h) in data.mac_history.iter().enumerate() {
                        per_key.entry((h.hi_sync_id, h.side)).or_default().push(idx);
                    }
                    let mut drop = std::collections::HashSet::new();
                    for indices in per_key.values() {
                        if indices.len() > MAC_HISTORY_PER_AID {
                            let excess = indices.len() - MAC_HISTORY_PER_AID;
                            for idx in &indices[..excess] {
                                drop.insert(*idx);
                            }
                        }
                    }
                    for (idx, h) in data.mac_history.iter().enumerate() {
                        if !drop.contains(&idx) {
                            keep.push(h.clone());
                        }
                    }
                    data.mac_history = keep;
                }
                data.aids[i] = record;
            }
            None => {
                if data.aids.len() >= KNOWN_AIDS_MAX {
                    let evicted = data.aids.remove(0);
                    data.mac_history.retain(|h| {
                        !(h.hi_sync_id == evicted.hi_sync_id && h.side == evicted.side)
                    });
                }
                data.aids.push(record);
            }
        }
        let aids = data.aids.clone();
        let history = data.mac_history.clone();
        drop(data);
        self.write_file(&aids, &history)
    }

    /// The atomic rewrite: temp file beside the target, fsync, rename
    /// over the target, fsync the directory (the same discipline as
    /// [`crate::persistence`]; simplified — no advisory lock, because
    /// the only writer is the single `DeviceReady` worker thread and
    /// the store is process-local by construction).
    fn write_file(&self, aids: &[KnownAid], mac_history: &[KnownAidMacHistory]) -> bool {
        let file = KnownAidsFile {
            version: 1,
            aids: aids.to_vec(),
            mac_history: mac_history.to_vec(),
        };
        match serde_json::to_string_pretty(&file) {
            Ok(text) => {
                if let Some(dir) = self.path.parent() {
                    let _ = fs::create_dir_all(dir);
                }
                let tmp = self.path.with_extension("json.tmp");
                let write = fs::File::create(&tmp).and_then(|mut f| {
                    f.write_all(text.as_bytes())?;
                    f.sync_all()
                });
                match write.and_then(|()| fs::rename(&tmp, &self.path)) {
                    Ok(()) => {
                        // Best-effort directory fsync: the rename is
                        // durable once the directory entry is.
                        if let Some(dir) = self.path.parent() {
                            let _ = crate::persistence::fs_compat::fsync_dir(dir);
                        }
                        true
                    }
                    Err(e) => {
                        tracing::warn!("known-aids: could not save {}: {e}", self.path.display());
                        false
                    }
                }
            }
            Err(e) => {
                tracing::warn!("known-aids: could not serialize the store: {e}");
                false
            }
        }
    }
}

/// The resolved store path from the config resolver: the config
/// directory (`APP.CONFIG_PATH`'s parent) + [`KNOWN_AIDS_FILE`]. Falls
/// back to the same default directory the config itself uses.
pub fn store_path_from_config(resolver: &asha_config::ConfigResolver) -> PathBuf {
    let config_path = PathBuf::from(crate::config::expanduser(
        resolver
            .get(
                "APP.CONFIG_PATH",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("~/.config/asha_manager/config.json"),
    ));
    config_path
        .parent()
        .map(|p| p.join(KNOWN_AIDS_FILE))
        .unwrap_or_else(|| PathBuf::from(KNOWN_AIDS_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::device_lifecycle::AshaIdentity;

    fn identity(mac: &str, hi: u64, side: Side, binaural: bool) -> AshaIdentity {
        AshaIdentity {
            mac: mac.to_owned(),
            side,
            hi_sync_id: hi,
            binaural,
            codecs: 0x2,
        }
    }

    fn tmpdir(tag: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("asha_known_aids_{tag}_"))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn a_verified_identity_is_remembered_across_reopen() {
        let dir = tmpdir("persist");
        let path = dir.path().join(KNOWN_AIDS_FILE);
        {
            let store = KnownAidsStore::open(&path).unwrap();
            assert!(store.remember(&identity(
                "AA:BB:CC:DD:EE:01",
                0x1122334455667788,
                Side::Left,
                true
            )));
        }
        // A "restart": a fresh store over the same file.
        let store = KnownAidsStore::open(&path).unwrap();
        let known = store
            .find(0x1122334455667788, Side::Left)
            .expect("known after reopen");
        assert_eq!(known.last_mac, "aa:bb:cc:dd:ee:01");
        assert!(known.binaural);
    }

    #[test]
    fn left_and_right_of_one_pair_are_independent_records() {
        let store = KnownAidsStore::in_memory();
        let hi = 0xAABBCCDD_00000001u64;
        store.remember(&identity("AA:BB:CC:DD:EE:01", hi, Side::Left, true));
        store.remember(&identity("AA:BB:CC:DD:EE:02", hi, Side::Right, true));
        assert_eq!(store.all().len(), 2);
        assert_eq!(
            store.find(hi, Side::Left).unwrap().last_mac,
            "aa:bb:cc:dd:ee:01"
        );
        assert_eq!(
            store.find(hi, Side::Right).unwrap().last_mac,
            "aa:bb:cc:dd:ee:02"
        );
    }

    #[test]
    fn re_remembering_updates_in_place_without_duplicates() {
        let store = KnownAidsStore::in_memory();
        let hi = 0x1u64;
        store.remember(&identity("AA:00:00:00:00:01", hi, Side::Left, false));
        // The aid's address rotated (an RPA): same identity, new MAC.
        store.remember(&identity("BB:00:00:00:00:99", hi, Side::Left, false));
        let all = store.all();
        assert_eq!(all.len(), 1, "no duplicate record for the same (id, side)");
        assert_eq!(
            all[0].last_mac, "bb:00:00:00:00:99",
            "the last-seen MAC refreshed"
        );
    }

    #[test]
    fn the_advertisement_identifier_lookup_needs_the_side() {
        let store = KnownAidsStore::in_memory();
        // HiSyncId 0x000000002A2B2C2D: the first four LE bytes are
        // 2D 2C 2B 2A → the advertisement identifier [0x2D, 0x2C, 0x2B, 0x2A].
        store.remember(&identity("AA:00:00:00:00:01", 0x2A2B2C2D, Side::Left, true));
        assert!(store
            .find_by_advert([0x2D, 0x2C, 0x2B, 0x2A], Side::Left)
            .is_some());
        // The same identifier on the other side is a DIFFERENT aid
        // (and not known here).
        assert!(store
            .find_by_advert([0x2D, 0x2C, 0x2B, 0x2A], Side::Right)
            .is_none());
    }

    #[test]
    fn a_malformed_file_degrades_to_empty_not_fatal() {
        let dir = tmpdir("malformed");
        let path = dir.path().join(KNOWN_AIDS_FILE);
        fs::write(&path, "{\"version\": 1, \"aids\": [not json").unwrap();
        let store = KnownAidsStore::open(&path);
        assert!(store.is_ok(), "a malformed file never fails open()");
        assert!(store.unwrap().all().is_empty());

        // A JSON file of the wrong shape is equally tolerated.
        fs::write(&path, "[1, 2, 3]").unwrap();
        assert!(KnownAidsStore::open(&path).is_ok());

        // A missing file is an empty store, not an error.
        let missing = dir.path().join("does_not_exist.json");
        assert!(KnownAidsStore::open(&missing).unwrap().all().is_empty());
    }

    #[test]
    fn duplicate_keys_in_a_hand_edited_file_collapse_on_load() {
        let dir = tmpdir("duplicates");
        let path = dir.path().join(KNOWN_AIDS_FILE);
        let text = r#"{
            "version": 1,
            "aids": [
                {"hi_sync_id": 7, "side": "Left", "binaural": true, "codecs": 2, "last_mac": "aa:00:00:00:00:01"},
                {"hi_sync_id": 7, "side": "Left", "binaural": true, "codecs": 2, "last_mac": "bb:00:00:00:00:02"}
            ]
        }"#;
        fs::write(&path, text).unwrap();
        let store = KnownAidsStore::open(&path).unwrap();
        let all = store.all();
        assert_eq!(all.len(), 1, "the first record wins");
        assert_eq!(all[0].last_mac, "aa:00:00:00:00:01");
    }

    #[test]
    fn the_store_is_bounded() {
        let store = KnownAidsStore::in_memory();
        for i in 0..(KNOWN_AIDS_MAX as u64 + 3) {
            store.remember(&identity(
                &format!("AA:00:00:00:00:{i:02X}"),
                i + 1,
                Side::Left,
                false,
            ));
        }
        assert_eq!(store.all().len(), KNOWN_AIDS_MAX);
        // The OLDEST were evicted: the highest ids survive.
        assert!(store.find(1, Side::Left).is_none());
        assert!(store.find(KNOWN_AIDS_MAX as u64 + 3, Side::Left).is_some());
    }

    #[test]
    fn mac_is_known_is_case_insensitive() {
        let store = KnownAidsStore::in_memory();
        store.remember(&identity("AA:BB:CC:DD:EE:01", 42, Side::Left, false));
        assert!(store.mac_is_known("aa:bb:cc:dd:ee:01"));
        assert!(store.mac_is_known("AA:BB:CC:DD:EE:01"));
        assert!(!store.mac_is_known("AA:BB:CC:DD:EE:02"));
        assert!(!store.mac_is_known("  "));
    }

    #[test]
    fn the_written_file_is_valid_json_with_the_version() {
        let dir = tmpdir("format");
        let path = dir.path().join(KNOWN_AIDS_FILE);
        let store = KnownAidsStore::open(&path).unwrap();
        store.remember(&identity("AA:BB:CC:DD:EE:01", 9, Side::Right, true));
        let raw = fs::read_to_string(&path).unwrap();
        let parsed: KnownAidsFile = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.aids.len(), 1);
        assert_eq!(parsed.aids[0].hi_sync_id, 9);
        assert_eq!(parsed.aids[0].side, Side::Right);
        // No security material in the file — only identity fields.
        assert!(
            !raw.contains("ltk") && !raw.contains("irk") && !raw.to_lowercase().contains("key")
        );
    }

    #[test]
    fn rotation_history_survives_reopen_and_matches_old_addresses() {
        let dir = tmpdir("history");
        let path = dir.path().join(KNOWN_AIDS_FILE);
        let hi = 0x1122334455667788u64;
        {
            let store = KnownAidsStore::open(&path).unwrap();
            store.remember(&identity("AA:00:00:00:00:01", hi, Side::Left, true));
            store.remember(&identity("BB:00:00:00:00:02", hi, Side::Left, true));
        }
        let store = KnownAidsStore::open(&path).unwrap();
        let aid = store.find(hi, Side::Left).unwrap();
        assert_eq!(aid.last_mac, "bb:00:00:00:00:02");
        assert_eq!(
            store.mac_history_for(hi, Side::Left),
            vec!["aa:00:00:00:00:01".to_owned()]
        );
        assert!(store.mac_is_known("AA:00:00:00:00:01"));
        assert_eq!(
            store.macs_for_identity(hi, Side::Left),
            vec![
                "bb:00:00:00:00:02".to_owned(),
                "aa:00:00:00:00:01".to_owned()
            ]
        );
        // A different identity's history is independent.
        assert!(!store.mac_is_known("cc:00:00:00:00:03"));
    }
}
