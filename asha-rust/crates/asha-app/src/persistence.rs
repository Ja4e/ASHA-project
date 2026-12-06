// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Latency persistence — the port of `config/config_save.py`.
//!
//! `save_latencies_to_config`: write `AUDIO.LATENCY.LAT1/LAT2` (the
//! Canonical hierarchical path) through a temp file + atomic replace,
//! Preserving the file mode, taking an exclusive `.lock` beside the
//! Real file (through a symlink — the temp/lock files sit beside the
//! RESOLVED path), fsyncing file and directory, and removing the
//! Legacy `AUDIO.LAT1/LAT2` locations in the same write. A file that
//! Is not a JSON object with an object AUDIO section is left
//! Untouched with an error.
//!
//! `load_latencies_from_config`: the canonical path first, then the
//! Legacy location; integers 0..=500 only.
//!
//! Volume persistence : `save_volume_to_config` writes the
//! Last applied volume to `ASHA.VOLUME.SINK.SINK_VOLUME` (the
//! Canonical path of `ASHA.SINK_VOLUME`) through the same atomic
//! Machinery, so the configured startup volume tracks what the GUI
//! Last applied instead of resetting to the registry default. Gated
//! By `PERSIST.VOLUMES_ENABLED` (the setting the lock state file's
//! Volumes map was gated by; the Rust port had no restore side —
//! This is it).

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use crate::logging::Logger;

pub const LATENCY_MIN: i64 = 0;
pub const LATENCY_MAX: i64 = 500;

#[derive(Debug, Clone)]
pub struct LatencyPersistenceSettings {
    pub enabled: bool,
    pub config_path: String,
    pub config_lock: bool,
    pub cooldown: f64,
}

impl LatencyPersistenceSettings {
    /// PERSIST.LATENCIES_ENABLED / APP.CONFIG_PATH / PERSIST.CONFIG_LOCK
    /// / PERSIST.SAVE_COOLDOWN resolved from the config resolver.
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get = |key: &str, hint| resolver.get(key, hint, None, None, None);
        Self {
            enabled: get("PERSIST.LATENCIES_ENABLED", asha_config::TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
            config_path: crate::config::expanduser(
                get("APP.CONFIG_PATH", asha_config::TypeHint::Str)
                    .as_str()
                    .unwrap_or("~/.config/asha_manager/config.json"),
            ),
            config_lock: get("PERSIST.CONFIG_LOCK", asha_config::TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
            cooldown: get("PERSIST.SAVE_COOLDOWN", asha_config::TypeHint::Float)
                .as_f64()
                .unwrap_or(2.0),
        }
    }
}

/// The channel-selection persistence settings: where the file lives
/// and whether the advisory lock beside it is taken
/// (`APP.CONFIG_PATH` / `PERSIST.CONFIG_LOCK`).
#[derive(Clone)]
pub struct ChannelPersistenceSettings {
    pub config_path: String,
    pub config_lock: bool,
}

impl ChannelPersistenceSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get = |key: &str, hint| resolver.get(key, hint, None, None, None);
        ChannelPersistenceSettings {
            config_path: crate::config::expanduser(
                get("APP.CONFIG_PATH", asha_config::TypeHint::Str)
                    .as_str()
                    .unwrap_or("~/.config/asha_manager/config.json"),
            ),
            config_lock: get("PERSIST.CONFIG_LOCK", asha_config::TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
        }
    }
}

/// Persist `AUDIO.CHAN1`/`AUDIO.CHAN2` (the `both`/`left`/`right`
/// spellings) in ONE atomic write, so a torn pair can never appear.
/// Follows `save_latencies_to_config` byte for byte: the exclusive
/// advisory lock beside the real file, the fresh-or-untouched file
/// contract, the canonical write, the same-directory temp file with
/// the original's permissions, fsync, the atomic rename and the
/// directory fsync. Returns `Ok(true)` when written.
/// The target-persistence twin of [`ChannelPersistenceSettings`]: the
/// config file location + the advisory lock beside it.
pub struct TargetPersistenceSettings {
    pub config_path: String,
    pub config_lock: bool,
}

impl TargetPersistenceSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get = |key: &str, hint| resolver.get(key, hint, None, None, None);
        TargetPersistenceSettings {
            config_path: crate::config::expanduser(
                get("APP.CONFIG_PATH", asha_config::TypeHint::Str)
                    .as_str()
                    .unwrap_or("~/.config/asha_manager/config.json"),
            ),
            config_lock: get("PERSIST.CONFIG_LOCK", asha_config::TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
        }
    }
}

/// Save the GUI's per-side DEVICE PICKS to the configuration file.
/// UNCONDITIONAL by design: an explicit Save button press writes
/// `AUDIO.TARGET1` / `AUDIO.TARGET2` (as exact-name selectors,
/// `*_MODE=name`) whatever the latency/channel persistence settings
/// say — the user asked for the file, not for a policy.
pub fn save_targets_to_config(
    settings: &TargetPersistenceSettings,
    logger: &Logger,
    target1: &str,
    target2: &str,
) -> Result<bool, String> {
    let config_path = real_path(&settings.config_path);
    let tmp_path = config_path.with_extension("json.tmp");
    let lock_path = config_path.with_extension("json.lock");
    if let Some(dir) = config_path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut lock_file = if settings.config_lock {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .ok()
    } else {
        None
    };
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_lock(f);
    }
    let result = (|| -> Result<bool, String> {
        let raw = match fs::read_to_string(&config_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Failed to save config: {e}")),
        };
        let mut cfg: Value = if raw.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    logger.error(&format!(
                        "Config {} is not valid JSON ({}); targets not saved, file left unchanged",
                        config_path.display(),
                        e
                    ));
                    return Ok(false);
                }
            }
        };
        let Some(obj) = cfg.as_object_mut() else {
            logger.error(&format!(
                "Config {} is not an object / AUDIO is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        };
        if obj.get("AUDIO").map(|a| !a.is_object()).unwrap_or(false) {
            logger.error(&format!(
                "Config {} is not an object / AUDIO is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        obj.entry("AUDIO".to_string())
            .or_insert_with(|| Value::Object(Map::new()));

        // The canonical hierarchical path (AUDIO.ROUTING.TARGET*) wins;
        // the legacy flat AUDIO.TARGET* spellings are removed in the
        // same atomic write so neither can shadow the saved value.
        write_canonical_str(obj, "AUDIO.ROUTING.TARGET1", target1);
        write_canonical_str(obj, "AUDIO.ROUTING.TARGET2", target2);
        write_canonical_str(obj, "AUDIO.ROUTING.TARGET1_MODE", "name");
        write_canonical_str(obj, "AUDIO.ROUTING.TARGET2_MODE", "name");
        if let Some(audio) = obj.get_mut("AUDIO").and_then(Value::as_object_mut) {
            audio.remove("TARGET1");
            audio.remove("TARGET2");
            audio.remove("TARGET1_MODE");
            audio.remove("TARGET2_MODE");
        }

        // Preserve the existing file mode; write + fsync + replace.
        let mode = fs::metadata(&config_path).map(|m| m.permissions()).ok();
        let body = serde_json::to_string_pretty(&cfg).unwrap_or_default();
        {
            let mut f =
                fs::File::create(&tmp_path).map_err(|e| format!("Failed to save config: {e}"))?;
            if let Some(p) = &mode {
                let _ = crate::persistence::fs_compat::set_permissions(&f, p);
            }
            f.write_all(body.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|e| format!("Failed to save config: {e}"))?;
        }
        fs::rename(&tmp_path, &config_path).map_err(|e| format!("Failed to save config: {e}"))?;
        if let Some(dir) = config_path.parent() {
            let _ = crate::persistence::fs_compat::fsync_dir(dir);
        }
        logger.info(&format!(
            "Config saved: target1={target1}, target2={target2} (exact-name selectors)"
        ));
        Ok(true)
    })();
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_unlock(f);
    }
    result
}

pub fn save_channels_to_config(
    settings: &ChannelPersistenceSettings,
    logger: &Logger,
    chan1: &str,
    chan2: &str,
) -> Result<bool, String> {
    let config_path = real_path(&settings.config_path);
    let tmp_path = config_path.with_extension("json.tmp");
    let lock_path = config_path.with_extension("json.lock");
    if let Some(dir) = config_path.parent() {
        let _ = fs::create_dir_all(dir);
    }

    // The exclusive lock beside the real file (best effort: a
    // missing advisory-lock partner never blocks the save).
    let mut lock_file = if settings.config_lock {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .ok()
    } else {
        None
    };
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_lock(f);
    }

    let result = (|| -> Result<bool, String> {
        // Only a missing or empty file starts fresh; invalid JSON or a
        // non-object AUDIO section leaves the file untouched.
        let raw = match fs::read_to_string(&config_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Failed to save config: {e}")),
        };
        let mut cfg: Value = if raw.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    logger.error(&format!(
                        "Config {} is not valid JSON ({}); channels not saved, file left unchanged",
                        config_path.display(),
                        e
                    ));
                    return Ok(false);
                }
            }
        };
        let Some(obj) = cfg.as_object_mut() else {
            logger.error(&format!(
                "Config {} is not an object / AUDIO is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        };
        if obj.get("AUDIO").map(|a| !a.is_object()).unwrap_or(false) {
            logger.error(&format!(
                "Config {} is not an object / AUDIO is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        obj.entry("AUDIO".to_string())
            .or_insert_with(|| Value::Object(Map::new()));

        // The canonical hierarchical path (AUDIO.ROUTING.CHAN1/CHAN2)
        // wins; the legacy flat AUDIO.CHAN1/CHAN2 spelling and the
        // legacy AUDIO.CHANNEL.CHAN1/CHAN2 location are removed in the
        // same atomic write so neither can ever shadow the saved
        // value.
        write_canonical_str(obj, "AUDIO.ROUTING.CHAN1", chan1);
        write_canonical_str(obj, "AUDIO.ROUTING.CHAN2", chan2);
        if let Some(audio) = obj.get_mut("AUDIO").and_then(Value::as_object_mut) {
            audio.remove("CHAN1");
            audio.remove("CHAN2");
            // The legacy hierarchical location is removed outright (an
            // empty or malformed CHANNEL section included).
            audio.remove("CHANNEL");
        }

        // Preserve the existing file mode; write + fsync + replace.
        let mode = fs::metadata(&config_path).map(|m| m.permissions()).ok();
        let body = serde_json::to_string_pretty(&cfg).unwrap_or_default();
        {
            let mut f =
                fs::File::create(&tmp_path).map_err(|e| format!("Failed to save config: {e}"))?;
            if let Some(p) = &mode {
                let _ = crate::persistence::fs_compat::set_permissions(&f, p);
            }
            f.write_all(body.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|e| format!("Failed to save config: {e}"))?;
        }
        fs::rename(&tmp_path, &config_path).map_err(|e| format!("Failed to save config: {e}"))?;
        if let Some(dir) = config_path.parent() {
            let _ = crate::persistence::fs_compat::fsync_dir(dir);
        }
        logger.info(&format!("Config saved: chan1={chan1}, chan2={chan2}"));
        Ok(true)
    })();

    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_unlock(f);
    }
    // The lock file itself STAYS: an flock anchor must be a stable
    // path (removing it after unlocking lets a later opener lock a
    // fresh inode while a waiter still holds the deleted one — no
    // mutual exclusion at all). It is not a write artifact; the temp
    // file is the one that must never linger.
    result
}

/// The string-valued twin of [`write_canonical`]: the canonical
/// hierarchical document path (`AUDIO.CHAN1` stays flat — one
/// `AUDIO` object with a `CHAN1` key, exactly the loader's canonical
/// spelling).
fn write_canonical_str(cfg: &mut Map<String, Value>, key: &str, value: &str) {
    let parts: Vec<&str> = key.split('.').collect();
    let mut node = cfg;
    for part in &parts[..parts.len() - 1] {
        let entry = node
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        node = entry.as_object_mut().unwrap();
    }
    node.insert(parts[parts.len() - 1].to_string(), json!(value));
}

pub fn valid_latency(v: &Value) -> bool {
    v.as_i64()
        .is_some_and(|n| (LATENCY_MIN..=LATENCY_MAX).contains(&n))
}

/// Write through a symlinked config: temp and lock beside the REAL
/// File so the replace stays atomic (os.path.realpath).
fn real_path(path: &str) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(p) => p,
        Err(_) => PathBuf::from(path),
    }
}

fn write_canonical(cfg: &mut Map<String, Value>, key: &str, value: i64) {
    // Key like "AUDIO.LATENCY.LAT1": the canonical hierarchical
    // Document path (config/keymap.py write_canonical).
    let parts: Vec<&str> = key.split('.').collect();
    let mut node = cfg;
    for part in &parts[..parts.len() - 1] {
        let entry = node
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        node = entry.as_object_mut().unwrap();
    }
    node.insert(parts[parts.len() - 1].to_string(), json!(value));
}

/// The full save (see module docs). Returns `Ok(true)` when written.
pub fn save_latencies_to_config(
    settings: &LatencyPersistenceSettings,
    logger: &Logger,
    lat1: i64,
    lat2: i64,
) -> Result<bool, String> {
    if !settings.enabled {
        return Ok(false);
    }
    let config_path = real_path(&settings.config_path);
    let tmp_path = config_path.with_extension("json.tmp");
    let lock_path = config_path.with_extension("json.lock");
    if let Some(dir) = config_path.parent() {
        let _ = fs::create_dir_all(dir);
    }

    // The exclusive lock beside the real file (best effort: a
    // Missing advisory-lock partner never blocks the save).
    let mut lock_file = if settings.config_lock {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .ok()
    } else {
        None
    };
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_lock(f);
    }

    let result = (|| -> Result<bool, String> {
        // Only a missing or empty file starts fresh; invalid JSON or a
        // Non-object AUDIO section leaves the file untouched.
        let raw = match fs::read_to_string(&config_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Failed to save config: {e}")),
        };
        let mut cfg: Value = if raw.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    logger.error(&format!(
                        "Config {} is not valid JSON ({}); latencies not saved, file left unchanged",
                        config_path.display(),
                        e
                    ));
                    return Ok(false);
                }
            }
        };
        let Some(obj) = cfg.as_object_mut() else {
            logger.error(&format!(
                "Config {} is not an object / AUDIO is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        };
        // Python's `cfg.get("AUDIO", {})`: a missing section starts
        // Fresh; a PRESENT non-object section is the untouched-file
        // Error.
        if obj.get("AUDIO").map(|a| !a.is_object()).unwrap_or(false) {
            logger.error(&format!(
                "Config {} is not an object / AUDIO is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        obj.entry("AUDIO".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if obj["AUDIO"]
            .get("LATENCY")
            .map(|l| !l.is_object())
            .unwrap_or(false)
        {
            logger.error(&format!(
                "Config {}: AUDIO.LATENCY is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        if !obj["AUDIO"].get("LATENCY").is_some() {
            if let Some(audio) = obj.get_mut("AUDIO").and_then(Value::as_object_mut) {
                audio.insert("LATENCY".to_string(), Value::Object(Map::new()));
            }
        }

        // The canonical hierarchical path wins; the legacy
        // AUDIO.LAT1/LAT2 location is removed in the same atomic
        // Write so it can never shadow the saved value.
        write_canonical(obj, "AUDIO.LATENCY.LAT1", lat1);
        write_canonical(obj, "AUDIO.LATENCY.LAT2", lat2);
        if let Some(audio) = obj.get_mut("AUDIO").and_then(Value::as_object_mut) {
            audio.remove("LAT1");
            audio.remove("LAT2");
        }

        // Preserve the existing file mode; write + fsync + replace.
        let mode = fs::metadata(&config_path).map(|m| m.permissions()).ok();
        let body = serde_json::to_string_pretty(&cfg).unwrap_or_default();
        {
            let mut f =
                fs::File::create(&tmp_path).map_err(|e| format!("Failed to save config: {e}"))?;
            if let Some(p) = &mode {
                let _ = crate::persistence::fs_compat::set_permissions(&f, p);
            }
            f.write_all(body.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|e| format!("Failed to save config: {e}"))?;
        }
        fs::rename(&tmp_path, &config_path).map_err(|e| format!("Failed to save config: {e}"))?;
        if let Some(dir) = config_path.parent() {
            let _ = crate::persistence::fs_compat::fsync_dir(dir);
        }
        logger.info(&format!("Config saved: lat1={lat1}, lat2={lat2}"));
        Ok(true)
    })();

    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_unlock(f);
    }
    let _ = fs::remove_file(&lock_path);
    result
}

/// The volume persistence settings: `PERSIST.VOLUMES_ENABLED` gates
/// The writes; the config path/lock are shared with the latency
/// Persistence (`APP.CONFIG_PATH` / `PERSIST.CONFIG_LOCK`).
#[derive(Debug, Clone)]
pub struct VolumePersistenceSettings {
    pub enabled: bool,
    pub config_path: String,
    pub config_lock: bool,
}

impl VolumePersistenceSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get = |key: &str, hint| resolver.get(key, hint, None, None, None);
        Self {
            enabled: get("PERSIST.VOLUMES_ENABLED", asha_config::TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
            config_path: crate::config::expanduser(
                get("APP.CONFIG_PATH", asha_config::TypeHint::Str)
                    .as_str()
                    .unwrap_or("~/.config/asha_manager/config.json"),
            ),
            config_lock: get("PERSIST.CONFIG_LOCK", asha_config::TypeHint::Bool)
                .as_bool()
                .unwrap_or(true),
        }
    }
}

/// The GUI's reconnect-RSSI slider save: writes `BT.RSSI_PAIRED`
/// (the window's single scale) to the live config file. The monitor
/// reads the threshold from the ManagerSettings at startup, so the
/// saved value takes effect on the next manager start — the save
/// itself is what makes the previously dead control configurable.
pub fn save_reconnect_rssi_to_config(
    settings: &VolumePersistenceSettings,
    logger: &Logger,
    rssi: i64,
) -> Result<bool, String> {
    if !settings.enabled {
        return Ok(false);
    }
    let config_path = real_path(&settings.config_path);
    let tmp_path = config_path.with_extension("json.tmp");
    let lock_path = config_path.with_extension("json.lock");
    if let Some(dir) = config_path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut lock_file = if settings.config_lock {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .ok()
    } else {
        None
    };
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_lock(f);
    }
    let result = (|| -> Result<bool, String> {
        let raw = match fs::read_to_string(&config_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Failed to save config: {e}")),
        };
        let mut cfg: Value = if raw.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    logger.error(&format!(
                        "Config {} is not valid JSON ({}); reconnect RSSI not saved, file left unchanged",
                        config_path.display(),
                        e
                    ));
                    return Ok(false);
                }
            }
        };
        let Some(obj) = cfg.as_object_mut() else {
            logger.error(&format!(
                "Config {} is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        };
        if obj.get("BT").map(|b| !b.is_object()).unwrap_or(false) {
            logger.error(&format!(
                "Config {}: BT is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        obj.entry("BT".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        write_canonical(obj, "BT.RSSI_PAIRED", rssi);
        let mode = fs::metadata(&config_path).map(|m| m.permissions()).ok();
        let body = serde_json::to_string_pretty(&cfg).unwrap_or_default();
        {
            let mut f =
                fs::File::create(&tmp_path).map_err(|e| format!("Failed to save config: {e}"))?;
            if let Some(p) = &mode {
                let _ = crate::persistence::fs_compat::set_permissions(&f, p);
            }
            f.write_all(body.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|e| format!("Failed to save config: {e}"))?;
        }
        fs::rename(&tmp_path, &config_path).map_err(|e| format!("Failed to save config: {e}"))?;
        if let Some(dir) = config_path.parent() {
            let _ = crate::persistence::fs_compat::fsync_dir(dir);
        }
        logger.info(&format!("Config saved: reconnect RSSI threshold {rssi}"));
        Ok(true)
    })();
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_unlock(f);
    }
    let _ = fs::remove_file(&lock_path);
    result
}

/// Persist the last applied volume as `ASHA.SINK_VOLUME` (written to
/// Its canonical hierarchical path `ASHA.VOLUME.SINK.SINK_VOLUME`),
/// So the next manager start seeds the sink launch and the
/// Post-connect GATT write with what the GUI last applied instead of
/// The registry default. Same atomic machinery as the latency save:
/// Temp + replace, mode preserved, exclusive lock beside the resolved
/// File, legacy flat `ASHA.SINK_VOLUME` removed in the same write so
/// It can never shadow the canonical value. A file that is not a
/// JSON object, or whose ASHA/VOLUME/SINK chain holds a non-object,
/// Is left untouched with an error.
pub fn save_volume_to_config(
    settings: &VolumePersistenceSettings,
    logger: &Logger,
    volume: i64,
) -> Result<bool, String> {
    if !settings.enabled {
        return Ok(false);
    }
    let config_path = real_path(&settings.config_path);
    let tmp_path = config_path.with_extension("json.tmp");
    let lock_path = config_path.with_extension("json.lock");
    if let Some(dir) = config_path.parent() {
        let _ = fs::create_dir_all(dir);
    }

    let mut lock_file = if settings.config_lock {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .ok()
    } else {
        None
    };
    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_lock(f);
    }

    let result = (|| -> Result<bool, String> {
        let raw = match fs::read_to_string(&config_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Failed to save config: {e}")),
        };
        let mut cfg: Value = if raw.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    logger.error(&format!(
                        "Config {} is not valid JSON ({}); volume not saved, file left unchanged",
                        config_path.display(),
                        e
                    ));
                    return Ok(false);
                }
            }
        };
        let Some(obj) = cfg.as_object_mut() else {
            logger.error(&format!(
                "Config {} is not an object / ASHA is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        };
        // Walk the canonical section chain (ASHA.VOLUME.SINK) one
        // Level at a time: a missing section starts fresh; a PRESENT
        // Non-object section is the untouched-file error (the latency
        // Save's contract).
        if obj.get("ASHA").map(|a| !a.is_object()).unwrap_or(false) {
            logger.error(&format!(
                "Config {} is not an object / ASHA is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        obj.entry("ASHA".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let asha = obj.get_mut("ASHA").unwrap().as_object_mut().unwrap();
        if asha.get("VOLUME").map(|v| !v.is_object()).unwrap_or(false) {
            logger.error(&format!(
                "Config {}: ASHA.VOLUME is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        asha.entry("VOLUME".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let volume_sec = asha.get_mut("VOLUME").unwrap().as_object_mut().unwrap();
        if volume_sec
            .get("SINK")
            .map(|s| !s.is_object())
            .unwrap_or(false)
        {
            logger.error(&format!(
                "Config {}: ASHA.VOLUME.SINK is not an object; file left unchanged",
                config_path.display()
            ));
            return Ok(false);
        }
        volume_sec
            .entry("SINK".to_string())
            .or_insert_with(|| Value::Object(Map::new()));

        // The canonical path wins; the legacy flat ASHA.SINK_VOLUME
        // Location is removed in the same atomic write so it can
        // Never shadow the saved value.
        write_canonical(obj, "ASHA.VOLUME.SINK.SINK_VOLUME", volume);
        if let Some(asha) = obj.get_mut("ASHA").and_then(Value::as_object_mut) {
            asha.remove("SINK_VOLUME");
        }

        // Preserve the existing file mode; write + fsync + replace.
        let mode = fs::metadata(&config_path).map(|m| m.permissions()).ok();
        let body = serde_json::to_string_pretty(&cfg).unwrap_or_default();
        {
            let mut f =
                fs::File::create(&tmp_path).map_err(|e| format!("Failed to save config: {e}"))?;
            if let Some(p) = &mode {
                let _ = crate::persistence::fs_compat::set_permissions(&f, p);
            }
            f.write_all(body.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|e| format!("Failed to save config: {e}"))?;
        }
        fs::rename(&tmp_path, &config_path).map_err(|e| format!("Failed to save config: {e}"))?;
        if let Some(dir) = config_path.parent() {
            let _ = crate::persistence::fs_compat::fsync_dir(dir);
        }
        logger.info(&format!("Config saved: volume={volume}"));
        Ok(true)
    })();

    if let Some(f) = lock_file.as_mut() {
        let _ = fs2_unlock(f);
    }
    let _ = fs::remove_file(&lock_path);
    result
}

/// The canonical path first, then the legacy AUDIO.LATn location;
/// `(None, None)` when nothing valid is stored.
pub fn load_latencies_from_config(
    settings: &LatencyPersistenceSettings,
    logger: &Logger,
) -> (Option<i64>, Option<i64>) {
    if !settings.enabled {
        return (None, None);
    }
    let read = || -> std::io::Result<Value> {
        fs::read_to_string(&settings.config_path)
            .and_then(|s| serde_json::from_str(&s).map_err(|e| e.into()))
    };
    let cfg = match read() {
        Ok(v) => v,
        Err(e) => {
            logger.debug(&format!("Could not load config: {e}"));
            return (None, None);
        }
    };
    let stored = |setting: &str| -> Option<Value> {
        // Canonical hierarchical path (it wins), then the legacy
        // AUDIO.LATn location
        let mut node = &cfg;
        for part in ["AUDIO", "LATENCY", setting.split('.').nth(1)?] {
            node = node.get(part)?;
        }
        if !node.is_null() {
            return Some(node.clone());
        }
        cfg.get("AUDIO")?
            .get(setting.split('.').nth(1)?)?
            .clone()
            .into()
    };
    let lat1 = stored("AUDIO.LAT1");
    let lat2 = stored("AUDIO.LAT2");
    if valid_latency(lat1.as_ref().unwrap_or(&Value::Null))
        && valid_latency(lat2.as_ref().unwrap_or(&Value::Null))
    {
        (lat1.and_then(|v| v.as_i64()), lat2.and_then(|v| v.as_i64()))
    } else {
        (None, None)
    }
}

/// The session-local throttle for recurring automatic saves (the
/// LatencyConfigSaver contract): a failed or disabled save never
/// Consumes cooldown; `force` (Apply/Reset and the final shutdown
/// Save) bypasses it.
pub struct LatencyConfigSaver {
    settings: LatencyPersistenceSettings,
    last_saved: Option<std::time::Instant>,
}

impl LatencyConfigSaver {
    pub fn new(settings: LatencyPersistenceSettings) -> Self {
        Self {
            settings,
            last_saved: None,
        }
    }

    #[allow(dead_code)] // the explicit user save (GTK Apply/Reset) lives with the GUI
    pub fn flush(&mut self, logger: &Logger, lat1: i64, lat2: i64) -> bool {
        self.save(logger, lat1, lat2, true)
    }

    pub fn save(&mut self, logger: &Logger, lat1: i64, lat2: i64, force: bool) -> bool {
        if !force {
            if let Some(t) = self.last_saved {
                if t.elapsed().as_secs_f64() < self.settings.cooldown {
                    return false;
                }
            }
        }
        match save_latencies_to_config(&self.settings, logger, lat1, lat2) {
            Ok(true) => {
                self.last_saved = Some(std::time::Instant::now());
                true
            }
            _ => false,
        }
    }
}

// ---- fs plumbing (libc; no extra dependency) ----

fn fs2_lock(f: &mut fs::File) -> std::io::Result<()> {
    let ret = unsafe { libc::flock(f.as_raw_fd_fd(), libc::LOCK_EX) };
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn fs2_unlock(f: &mut fs::File) -> std::io::Result<()> {
    let ret = unsafe { libc::flock(f.as_raw_fd_fd(), libc::LOCK_UN) };
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

trait RawFdExt {
    fn as_raw_fd_fd(&self) -> i32;
}
impl RawFdExt for fs::File {
    fn as_raw_fd_fd(&self) -> i32 {
        use std::os::unix::io::AsRawFd;
        self.as_raw_fd()
    }
}

pub mod fs_compat {
    use std::fs::File;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    pub fn set_permissions(f: &File, perms: &std::fs::Permissions) -> std::io::Result<()> {
        use std::os::unix::io::AsRawFd;
        let ret = unsafe { libc::fchmod(f.as_raw_fd(), perms.mode()) };
        if ret == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub fn fsync_dir(dir: &Path) -> std::io::Result<()> {
        use std::os::unix::io::AsRawFd;
        let f = File::open(dir)?;
        let ret = unsafe { libc::fsync(f.as_raw_fd()) };
        if ret == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(path: &str) -> LatencyPersistenceSettings {
        LatencyPersistenceSettings {
            enabled: true,
            config_path: path.to_string(),
            config_lock: true,
            cooldown: 0.0,
        }
    }

    fn volume_settings(path: &str, enabled: bool) -> VolumePersistenceSettings {
        VolumePersistenceSettings {
            enabled,
            config_path: path.to_string(),
            config_lock: true,
        }
    }

    fn channel_settings(path: &str) -> ChannelPersistenceSettings {
        ChannelPersistenceSettings {
            config_path: path.to_string(),
            config_lock: true,
        }
    }

    #[test]
    fn channel_save_writes_both_keys_and_keeps_unrelated_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        // A user file with unrelated sections and keys.
        std::fs::write(
            &path,
            r#"{
  "AUDIO": {
    "LAT1": 34,
    "SINK1": "asha_null"
  },
  "BLUETOOTH": {
    "DEVICES": "LeftAid RightAid"
  }
}"#,
        )
        .unwrap();
        let p = path.to_str().unwrap();
        assert_eq!(
            save_channels_to_config(&channel_settings(p), &logger, "left", "right"),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], json!("left"));
        assert_eq!(body["AUDIO"]["ROUTING"]["CHAN2"], json!("right"));
        // The legacy flat spelling never survives to shadow it.
        assert!(body["AUDIO"].get("CHAN1").is_none());
        // The unrelated values survive.
        assert_eq!(body["AUDIO"]["LAT1"], json!(34));
        assert_eq!(body["AUDIO"]["SINK1"], json!("asha_null"));
        assert_eq!(body["BLUETOOTH"]["DEVICES"], json!("LeftAid RightAid"));
        // No TEMP artifacts are left behind; the lock file is the
        // persistent flock anchor (a stable path, by design).
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "config.json" && n != "config.json.lock")
            .collect();
        assert!(leftovers.is_empty(), "leftover files: {leftovers:?}");
        assert!(
            std::path::Path::new(&format!("{}/config.json.lock", dir.path().display())).exists()
        );
    }

    #[test]
    fn channel_save_removes_a_legacy_hierarchical_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        std::fs::write(&path, r#"{"AUDIO": {"CHANNEL": {"CHAN1": "left"}}}"#).unwrap();
        let p = path.to_str().unwrap();
        assert_eq!(
            save_channels_to_config(&channel_settings(p), &logger, "both", "both"),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        // Both legacy locations are gone (they could never shadow the
        // saved canonical spelling); the canonical pair stands.
        assert!(body["AUDIO"].get("CHANNEL").is_none());
        assert!(body["AUDIO"].get("CHAN1").is_none());
        assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], json!("both"));
    }

    #[test]
    fn channel_save_preserves_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        std::fs::write(&path, "{}").unwrap();
        let mode = 0o600;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let p = path.to_str().unwrap();
        assert_eq!(
            save_channels_to_config(&channel_settings(p), &logger, "left", "both"),
            Ok(true)
        );
        let got = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(got, mode, "the original permissions survive the replace");
    }

    #[test]
    fn channel_save_creates_a_fresh_file_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        let p = path.to_str().unwrap();
        assert_eq!(
            save_channels_to_config(&channel_settings(p), &logger, "left", "right"),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["AUDIO"]["ROUTING"]["CHAN1"], json!("left"));
    }

    #[test]
    fn channel_save_leaves_an_invalid_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        std::fs::write(&path, "not json at all").unwrap();
        let p = path.to_str().unwrap();
        assert_eq!(
            save_channels_to_config(&channel_settings(p), &logger, "left", "right"),
            Ok(false)
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "not json at all",
            "the invalid file is never rewritten"
        );
    }

    #[test]
    fn concurrent_channel_saves_cannot_corrupt_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"AUDIO": {}}"#).unwrap();
        // Both sides flip concurrently (the advisory lock + the atomic
        // rename keep the file a valid JSON object carrying the final
        // pair — never a torn or interleaved document).
        let left = std::thread::spawn({
            let path = path.clone();
            move || {
                for mode in ["both", "left", "both", "left"] {
                    assert_eq!(
                        save_channels_to_config(
                            &channel_settings(path.to_str().unwrap()),
                            &Logger::new("TEST"),
                            mode,
                            "right"
                        ),
                        Ok(true)
                    );
                }
            }
        });
        for mode in ["both", "right", "both", "right"] {
            assert_eq!(
                save_channels_to_config(
                    &channel_settings(path.to_str().unwrap()),
                    &Logger::new("TEST"),
                    "left",
                    mode
                ),
                Ok(true)
            );
        }
        left.join().unwrap();
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .expect("the file stays valid JSON under concurrent saves");
        assert!(body["AUDIO"]["ROUTING"]["CHAN1"].is_string());
        assert!(body["AUDIO"]["ROUTING"]["CHAN2"].is_string());
    }
    #[test]
    fn volume_round_trip_and_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        let p = path.to_str().unwrap();
        assert_eq!(
            save_volume_to_config(&volume_settings(p, true), &logger, -24),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], json!(-24));
        // A later applied volume updates the same canonical cell.
        assert_eq!(
            save_volume_to_config(&volume_settings(p, true), &logger, -40),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], json!(-40));
    }

    #[test]
    fn volume_legacy_flat_location_is_migrated_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            serde_json::json!({"ASHA": {"SINK_VOLUME": -10}}).to_string(),
        )
        .unwrap();
        let logger = Logger::new("TEST");
        assert_eq!(
            save_volume_to_config(&volume_settings(path.to_str().unwrap(), true), &logger, -33),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], json!(-33));
        assert!(body["ASHA"].get("SINK_VOLUME").is_none());
    }

    #[test]
    fn volume_disabled_persistence_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        assert_eq!(
            save_volume_to_config(
                &volume_settings(path.to_str().unwrap(), false),
                &logger,
                -24
            ),
            Ok(false)
        );
        assert!(!path.exists(), "PERSIST.VOLUMES_ENABLED=false never writes");
    }

    #[test]
    fn volume_non_object_section_is_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let before = serde_json::json!({"ASHA": "not-an-object"}).to_string();
        std::fs::write(&path, &before).unwrap();
        let logger = Logger::new("TEST");
        assert_eq!(
            save_volume_to_config(&volume_settings(path.to_str().unwrap(), true), &logger, -24),
            Ok(false)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn save_then_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let logger = Logger::new("TEST");
        assert_eq!(
            save_latencies_to_config(&settings(path.to_str().unwrap()), &logger, 120, 40),
            Ok(true)
        );
        let (lat1, lat2) = load_latencies_from_config(&settings(path.to_str().unwrap()), &logger);
        assert_eq!((lat1, lat2), (Some(120), Some(40)));
    }

    #[test]
    fn legacy_location_is_migrated_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            serde_json::json!({"AUDIO": {"LAT1": 10, "LAT2": 20, "LATENCY": {}}}).to_string(),
        )
        .unwrap();
        let logger = Logger::new("TEST");
        assert_eq!(
            save_latencies_to_config(&settings(path.to_str().unwrap()), &logger, 100, 200),
            Ok(true)
        );
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["AUDIO"]["LATENCY"]["LAT1"], json!(100));
        assert_eq!(body["AUDIO"]["LATENCY"]["LAT2"], json!(200));
        assert!(body["AUDIO"].get("LAT1").is_none());
        assert!(body["AUDIO"].get("LAT2").is_none());
    }

    #[test]
    fn invalid_file_is_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        let logger = Logger::new("TEST");
        assert_eq!(
            save_latencies_to_config(&settings(path.to_str().unwrap()), &logger, 1, 2),
            Ok(false)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    }

    #[test]
    fn disabled_persistence_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut s = settings(path.to_str().unwrap());
        s.enabled = false;
        let logger = Logger::new("TEST");
        assert_eq!(save_latencies_to_config(&s, &logger, 1, 2), Ok(false));
        assert!(!path.exists());
    }

    #[test]
    fn saver_cooldown_and_force() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = settings(dir.path().join("config.json").to_str().unwrap());
        s.cooldown = 60.0; // a real cooldown window
        let mut saver = LatencyConfigSaver::new(s);
        let logger = Logger::new("TEST");
        assert!(saver.save(&logger, 5, 6, false));
        assert!(!saver.save(&logger, 7, 8, false), "cooldown suppresses");
        assert!(saver.flush(&logger, 7, 8), "force bypasses cooldown");
    }
}
