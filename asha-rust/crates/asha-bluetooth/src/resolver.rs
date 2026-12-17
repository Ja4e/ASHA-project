// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Address → object-path resolution and the caches around it
//! (`resolve_device_path` / `_match_device_path` /
//! `_forget_device_path` / `_drop_resolved_path_if_missing` +
//! `ConnectionGattCache`'s epochs).
//!
//! Contract preserved exactly:
//! * the address is the identity; paths are never reconstructed from
//!   it, they come from `GetManagedObjects`;
//! * positive resolutions are cached for the client lifetime; misses
//!   re-resolve on every call (a re-pair is picked up immediately);
//! * a missing-object error drops the cached path for that MAC;
//! * device removal, `ServicesResolved` changes and a BlueZ restart
//!   (name owner change) bump the epoch and invalidate EVERY cached
//!   path and characteristic;
//! * characteristic resolutions are cached per (epoch, device path) —
//!   the `ConnectionGattCache` generation model.

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use crate::bluez::{ManagedObjects, OM_PATH_CANDIDATES};
use crate::settings::DbusSettings;

/// Resolution failure details (logged at most once per address per
/// interval in the Python; the rate limit only paces LOGGING, never the
/// retry semantics — preserved here by logging through tracing's own
/// dedup at the debug level).
pub struct Resolver {
    conn: Connection,
    /// The same bus connection for async callers (the monitor's signal
    /// loop must never make blocking calls from inside its runtime).
    async_conn: zbus::Connection,
    settings: DbusSettings,
    inner: Mutex<ResolverInner>,
    epoch: AtomicU64,
    /// The compiled `DBUS.SHORT_UUID_PATTERN` (invalid or missing
    /// pattern → None: short spellings are not recognized, exactly
    /// like the Python's compiled-regex-or-None).
    short_uuid_re: Option<regex::Regex>,
}

#[derive(Default)]
struct ResolverInner {
    /// The currently tracked adapter object path. When set, device
    /// resolution only accepts Device1 objects under this adapter so a
    /// stale device path from a previously tracked adapter cannot be
    /// selected after a preferred-adapter switch/fallback.
    preferred_adapter: Option<String>,
    /// mac (lowercase) → device object path (positive cache only).
    device_paths: HashMap<String, String>,
    /// mac (lowercase) → when the device path in
    /// [`ResolverInner::device_paths`] was OBSERVED (a fresh
    /// GetManagedObjects pass), for R3's candidate freshness: an
    /// object-path RPA older than the freshness window must not
    /// outrank the identity fallbacks.
    device_path_seen: HashMap<String, std::time::Instant>,
    /// (epoch, device path) → uuid (lowercase) → characteristic path.
    characteristic_paths: HashMap<(u64, String), HashMap<String, String>>,
    /// GetManagedObjects call counter (cache-behavior tests).
    enumerate_count: u64,
    /// The ObjectManager path that answered (`/` on stock bluetoothd,
    /// `/org/bluez` on the mock and some setups). Probed once, reused
    /// for every later call; cleared by `invalidate_all` so a BlueZ
    /// restart (possibly a different daemon layout) re-probes.
    om_path: Option<&'static str>,
    /// The last time each address logged a path MISS
    /// (`DBUS.PATH_MISS_LOG_INTERVAL` rate limit; paces logging only).
    path_miss_log: HashMap<String, Instant>,
    /// The last time each address logged a GetManagedObjects failure
    /// (the Python's `_fail_log`; same interval).
    fail_log: HashMap<String, Instant>,
}

impl Resolver {
    pub fn new(
        conn: Connection,
        async_conn: zbus::Connection,
        settings: DbusSettings,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            async_conn,
            short_uuid_re: regex::Regex::new(&settings.short_uuid_pattern).ok(),
            settings,
            inner: Mutex::new(ResolverInner::default()),
            epoch: AtomicU64::new(1),
        })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    pub fn enumerate_count(&self) -> u64 {
        self.inner.lock_recover().enumerate_count
    }

    /// `GetManagedObjects` (counted; the failure is the
    /// "D-Bus outage vs device absent" discriminator).
    ///
    /// Stock bluetoothd serves the ObjectManager at the bus ROOT ("/"),
    /// NOT at `/org/bluez` — a call to the wrong path answers
    /// `UnknownMethod` and the manager sees NO devices at all (the
    /// production failure this probe order fixes; the Python manager's
    /// busctl invocation always used "/"). Both spellings are tried,
    /// root first; the winner is cached until the next BlueZ restart.
    /// The manager's blocking bus connection (the consumers that
    /// execute property/method calls on the SAME connection — e.g.
    /// the media-transport watcher's Volume reads/writes). None
    /// never happens in practice (the connection outlives the
    /// resolver); the Option keeps the accessor honest.
    pub fn blocking_connection(&self) -> Option<zbus::blocking::Connection> {
        Some(self.conn.clone())
    }

    pub fn managed_objects(&self) -> zbus::Result<ManagedObjects> {
        let cached = self.inner.lock_recover().om_path;
        let mut first_err = None;
        for path in cached.into_iter().chain(
            OM_PATH_CANDIDATES
                .into_iter()
                .filter(|p| Some(*p) != cached),
        ) {
            let proxy = zbus::blocking::Proxy::new(
                &self.conn,
                self.settings.service_name.as_str(),
                path,
                self.settings.object_manager_iface.as_str(),
            )?;
            match proxy.call_method("GetManagedObjects", &()) {
                Ok(reply) => {
                    let typed: HashMap<
                        OwnedObjectPath,
                        HashMap<String, HashMap<String, OwnedValue>>,
                    > = reply.body().deserialize()?;
                    self.remember_om_path(path);
                    self.inner.lock_recover().enumerate_count += 1;
                    return Ok(ManagedObjects::from_typed(typed));
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        Err(first_err.unwrap_or_else(|| {
            zbus::Error::Failure("ObjectManager not available on any known path".into())
        }))
    }

    /// The async flavor of [`Self::managed_objects`] (for callers
    /// already driving a runtime).
    pub async fn managed_objects_async(&self) -> zbus::Result<ManagedObjects> {
        let cached = self.inner.lock_recover().om_path;
        let mut first_err = None;
        for path in cached.into_iter().chain(
            OM_PATH_CANDIDATES
                .into_iter()
                .filter(|p| Some(*p) != cached),
        ) {
            let proxy = zbus::Proxy::new(
                &self.async_conn,
                self.settings.service_name.as_str(),
                path,
                self.settings.object_manager_iface.as_str(),
            )
            .await?;
            match proxy.call_method("GetManagedObjects", &()).await {
                Ok(reply) => {
                    let typed: HashMap<
                        OwnedObjectPath,
                        HashMap<String, HashMap<String, OwnedValue>>,
                    > = reply.body().deserialize()?;
                    self.remember_om_path(path);
                    self.inner.lock_recover().enumerate_count += 1;
                    return Ok(ManagedObjects::from_typed(typed));
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        Err(first_err.unwrap_or_else(|| {
            zbus::Error::Failure("ObjectManager not available on any known path".into())
        }))
    }

    /// Cache a working ObjectManager path, logging the (re)discovery of
    /// a non-default layout once.
    fn remember_om_path(&self, path: &'static str) {
        let mut inner = self.inner.lock_recover();
        if inner.om_path != Some(path) {
            tracing::debug!("ObjectManager answering at {path}");
            inner.om_path = Some(path);
        }
    }

    /// The ObjectManager path that last answered, if any (tests).
    pub fn object_manager_path(&self) -> Option<&'static str> {
        self.inner.lock_recover().om_path
    }

    /// Restrict device-path resolution to the tracked adapter object.
    /// Changing the tracked adapter drops cached positive device paths
    /// so a stale path from the previous adapter cannot be reused.
    pub fn set_preferred_adapter(&self, adapter_path: Option<String>) {
        let mut inner = self.inner.lock_recover();
        if inner.preferred_adapter != adapter_path {
            inner.preferred_adapter = adapter_path;
            inner.device_paths.clear();
            inner.device_path_seen.clear();
        }
    }

    /// Return the real `org.bluez.Device1` object path for `mac`, or
    /// `None`. Positive resolutions are cached; misses re-resolve on
    /// every call. When a tracked adapter is known, only Device1
    /// objects under that adapter are eligible (multiple adapters can
    /// export the same address).
    pub fn resolve_device_path(&self, mac: &str) -> Option<String> {
        let key = mac.trim().to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        let preferred = {
            let inner = self.inner.lock_recover();
            if let Some(cached) = inner.device_paths.get(&key) {
                return Some(cached.clone());
            }
            inner.preferred_adapter.clone()
        };
        let objects = match self.managed_objects() {
            Ok(o) => o,
            Err(e) => {
                // Rate-limited like the Python's `_fail_log`
                // (PATH_MISS_LOG_INTERVAL paces this WARNING per
                // address; expired entries pruned on the log path).
                self.log_resolution_failure(mac, e);
                return None;
            }
        };
        let resolved = if let Some(adapter_path) = preferred.as_deref() {
            let prefix = format!("{adapter_path}/");
            let target = mac.trim();
            objects.0.iter().find_map(|(path, obj)| {
                if !path.starts_with(&prefix) {
                    return None;
                }
                let props = obj.interfaces.get(&self.settings.device_iface)?;
                let addr = props.get("Address")?.as_str()?;
                addr.eq_ignore_ascii_case(target).then(|| path.clone())
            })
        } else {
            objects.match_device_path(mac, &self.settings.device_iface)
        };
        let resolved = match resolved {
            Some(p) => p,
            None => {
                self.log_path_miss(mac);
                return None;
            }
        };
        tracing::debug!("Resolved Device1 {mac} -> {resolved}");
        {
            let mut inner = self.inner.lock_recover();
            // DBUS.CACHE_MAX_SIZE (64): the clear-on-overflow guard.
            if inner.device_paths.len() > self.settings.cache_max_size {
                inner.device_paths.clear();
                inner.device_path_seen.clear();
            }
            inner.device_paths.insert(key.clone(), resolved.clone());
            inner.device_path_seen.insert(key, Instant::now());
        }
        Some(resolved)
    }

    /// When the device's currently cached object path was observed
    /// (R3's freshness signal): `None` when the path is not cached.
    /// The age is measured from the GetManagedObjects pass that
    /// filled the cache entry, not from anything the caller did.
    pub fn device_path_age(&self, mac: &str) -> Option<std::time::Duration> {
        let key = mac.trim().to_ascii_lowercase();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .device_path_seen
            .get(&key)
            .map(|seen| Instant::now().saturating_duration_since(*seen))
    }

    /// The rate-limited GetManagedObjects-failure warning (the
    /// Python's `_fail_log`): one WARNING per address per
    /// `DBUS.PATH_MISS_LOG_INTERVAL`.
    fn log_resolution_failure(&self, mac: &str, err: zbus::Error) {
        let now = Instant::now();
        let key = mac.trim().to_ascii_lowercase();
        let interval = Duration::from_secs_f64(self.settings.path_miss_log_interval_s.max(0.0));
        {
            let mut inner = self.inner.lock_recover();
            let fresh = inner
                .fail_log
                .get(&key)
                .is_some_and(|t| now.duration_since(*t) < interval);
            if fresh {
                return;
            }
            inner
                .fail_log
                .retain(|_, t| now.duration_since(*t) >= interval);
            inner.fail_log.insert(key, now);
        }
        tracing::warn!(
            "GetManagedObjects failed while resolving {mac}; the D-Bus object \
             manager is unreachable and device operations will treat the \
             device as not available: {err}"
        );
    }

    /// The rate-limited path-miss log (`_log_path_miss`): one DEBUG
    /// line per address per `DBUS.PATH_MISS_LOG_INTERVAL`; expired
    /// entries are pruned exactly on the log path (the map stays
    /// bounded by the distinct addresses that missed within one
    /// window). Paces LOGGING only — never the retry semantics.
    fn log_path_miss(&self, mac: &str) {
        let now = Instant::now();
        let key = mac.trim().to_ascii_lowercase();
        let interval = Duration::from_secs_f64(self.settings.path_miss_log_interval_s.max(0.0));
        let mut inner = self.inner.lock_recover();
        let fresh = inner
            .path_miss_log
            .get(&key)
            .is_some_and(|t| now.duration_since(*t) < interval);
        if fresh {
            return;
        }
        inner
            .path_miss_log
            .retain(|_, t| now.duration_since(*t) >= interval);
        inner.path_miss_log.insert(key, now);
        drop(inner);
        tracing::debug!("No org.bluez.Device1 with Address {mac} in GetManagedObjects");
    }

    /// Drop the cached resolution (device removed / re-paired).
    pub fn forget_device_path(&self, mac: &str) {
        self.inner
            .lock_recover()
            .device_paths
            .remove(&mac.trim().to_ascii_lowercase());
    }

    /// Forget a cached resolution when BlueZ reports the object gone,
    /// so the next operation re-resolves fresh. True when dropped.
    pub fn drop_resolved_path_if_missing(
        &self,
        mac: &str,
        path: &str,
        error_name: &str,
        message: &str,
    ) -> bool {
        if !self.settings.is_missing_object(error_name, message) {
            return false;
        }
        let key = mac.trim().to_ascii_lowercase();
        let mut inner = self.inner.lock_recover();
        if inner.device_paths.get(&key).map(String::as_str) == Some(path) {
            inner.device_paths.remove(&key);
            inner.device_path_seen.remove(&key);
            true
        } else {
            false
        }
    }

    /// Resolve a characteristic path by UUID under `mac`'s device tree,
    /// cached per epoch. `None` on a resolve/miss (misses re-resolve).
    pub fn resolve_characteristic_path(&self, mac: &str, uuid: &str) -> Option<String> {
        let epoch = self.epoch();
        let device_path = self.resolve_device_path(mac)?;
        let cache_key = (epoch, device_path.clone());
        let uuid_key = uuid.trim().to_ascii_lowercase();
        if let Some(cached) = self
            .inner
            .lock_recover()
            .characteristic_paths
            .get(&cache_key)
            .and_then(|m| m.get(&uuid_key))
        {
            return Some(cached.clone());
        }
        let objects = self.managed_objects().ok()?;
        let chars = objects.characteristics_of(&device_path, &self.settings.gatt_char_iface);
        // DBUS.SHORT_UUID_PATTERN + DBUS.UUID_BASE_FMT (dbus.py's
        // `_uuid_variants`): a 4-hex-digit spelling resolves through
        // the base format, so "fdf0" and
        // "0000fdf0-0000-1000-8000-00805f9b34fb" address the SAME
        // characteristic.
        let variants = self.uuid_variants(&uuid_key);
        let found = chars
            .iter()
            .find(|c| {
                let cuuid = c.uuid.trim().to_ascii_lowercase();
                variants.contains(&cuuid)
            })?
            .path
            .clone();
        let mut inner = self.inner.lock_recover();
        inner
            .characteristic_paths
            .entry(cache_key)
            .or_default()
            .extend([(uuid_key, found.clone())]);
        Some(found)
    }

    /// The UUID spelling variants one lookup accepts: the literal
    /// (lowercased) spelling plus — when it matches the configured
    /// short pattern — its 128-bit expansion through the configured
    /// base format.
    fn uuid_variants(&self, uuid: &str) -> Vec<String> {
        let mut out = vec![uuid.to_owned()];
        if let Some(re) = &self.short_uuid_re {
            if let Some(m) = re.find(uuid) {
                if m.as_str() == uuid {
                    if let Some(pos) = self.settings.uuid_base_fmt.find("%s") {
                        out.push(format!(
                            "{}{}{}",
                            &self.settings.uuid_base_fmt[..pos],
                            uuid,
                            &self.settings.uuid_base_fmt[pos + 2..]
                        ));
                    }
                }
            }
        }
        out
    }

    /// The connection-scoped cache reset (`reset()`): an epoch bump so
    /// stale completions and cached handles from the previous
    /// connection/bluez lifetime can never be applied. Called on
    /// disconnect, services-changed and BlueZ restart.
    pub fn invalidate_all(&self) -> u64 {
        let mut inner = self.inner.lock_recover();
        inner.device_paths.clear();
        inner.device_path_seen.clear();
        inner.characteristic_paths.clear();
        // A new BlueZ owner may serve the ObjectManager at a different
        // path than the last one: re-probe.
        inner.om_path = None;
        drop(inner);
        let next = self.epoch.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::debug!(
            "BlueZ cache epoch advanced to {next}: all cached device and characteristic \
             handles invalidated"
        );
        next
    }

    /// Invalidate just one device's characteristic cache (its
    /// ServicesResolved toggled: the GATT tree may be different now).
    pub fn invalidate_device(&self, mac: &str) {
        let epoch = self.epoch();
        let key = mac.trim().to_ascii_lowercase();
        let Some(path) = self.inner.lock_recover().device_paths.get(&key).cloned() else {
            return;
        };
        self.inner
            .lock_recover()
            .characteristic_paths
            .remove(&(epoch, path));
    }
}
