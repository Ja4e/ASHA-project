// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Configuration bootstrap — the port of `Bootstrap._load_config`
//! (`app/wiring.py` stage 1).
//!
//! Sequence (every failure prints `Config error: …` to stderr and
//! exits with `APP.EXIT_CODE_CONFIG_ERROR`):
//!
//! 1. CLI/ENV-only resolver for `APP.CONFIG_PATH` (expanduser);
//! 2. read the JSON file when the path was set explicitly or exists;
//! 3. file diagnostics (warnings), spelling-conflict warnings;
//! 4. hardware-profile resolution (the `asha-hardware` engine, native)
//!    as the tier between the user's JSON and the defaults;
//! 5. full validation;
//! 6. the no-device startup check (`NoDeviceStartupSettings`: no
//!    configured device names and GTK disabled exits before any
//!    Bluetooth startup).

use std::path::PathBuf;

use asha_config::loader::{ConfigLoader, LoaderError};
use asha_config::registry::REGISTRY;
use asha_config::resolver::ConfigResolver;
use asha_config::validator::{file_diagnostics, validate};
use asha_hardware::profiles::{
    resolve_hardware_profile, HardwareProfileSettings, ProfileResolution,
};
use serde_json::{Map, Value};

pub struct ConfigError(pub String);

pub struct BootstrapConfig {
    pub resolver: ConfigResolver,
    /// The expanded config file path (diagnostics + persistence).
    #[allow(dead_code)]
    pub config_path: String,
    pub hardware_profile: Option<ProfileResolution>,
}

/// APP.EXIT_CODE_CONFIG_ERROR resolvable from CLI/ENV before the file
/// tier exists (config_error_exit_code's `config=None` branch).
pub fn config_exit_code(cli: &std::collections::HashMap<String, Value>) -> i32 {
    let default = REGISTRY
        .default_of("APP.EXIT_CODE_CONFIG_ERROR")
        .and_then(Value::as_i64)
        .unwrap_or(3);
    if let Some(v) = cli.get("exit_code_config_error") {
        if let Some(n) = v.as_i64() {
            if (1..=255).contains(&n) {
                return n as i32;
            }
        }
    }
    if let Ok(v) = std::env::var("ASHA_APP_EXIT_CODE_CONFIG_ERROR") {
        if let Ok(n) = v.parse::<i64>() {
            if (1..=255).contains(&n) {
                return n as i32;
            }
        }
    }
    default as i32
}

fn config_error_exit_code(resolver: Option<&ConfigResolver>) -> i32 {
    // APP.EXIT_CODE_CONFIG_ERROR, 1..=255, default 3 (the registered
    // default); resolvable from CLI/ENV before the file tier exists.
    let default = REGISTRY
        .default_of("APP.EXIT_CODE_CONFIG_ERROR")
        .and_then(Value::as_i64)
        .unwrap_or(3);
    if let Some(r) = resolver {
        let v = r.get(
            "APP.EXIT_CODE_CONFIG_ERROR",
            asha_config::TypeHint::Int,
            None,
            None,
            None,
        );
        if let Some(n) = v.as_i64() {
            if (1..=255).contains(&n) {
                return n as i32;
            }
        }
    }
    default as i32
}

/// `os.path.expanduser` for the leading `~/` (APP.CONFIG_PATH default
/// `~/.config/asha_manager/config.json`).
pub fn expanduser(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{}/{}", home.trim_end_matches('/'), rest);
        }
    }
    path.to_string()
}

/// The stage-1 bootstrap. `cli` is the parsed argument map; `sys_exit`
/// receives the exit code on failure (the caller maps it to
/// `std::process::exit` or a test assertion).
pub fn load_config(
    cli: &std::collections::HashMap<String, Value>,
) -> Result<BootstrapConfig, ConfigError> {
    // 1. path resolver over CLI/ENV only.
    let path_loader = map_loader_err(ConfigLoader::new(Some(cli.clone()), None, None, None))?;
    let path_resolver = ConfigResolver::new(path_loader);
    let config_path = expanduser(
        path_resolver
            .get(
                "APP.CONFIG_PATH",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("~/.config/asha_manager/config.json"),
    );
    let explicit = path_resolver
        .loader()
        .get_raw("APP.CONFIG_PATH", None, None)
        .is_some();

    // 2. the file tier.
    let mut file_data = Map::new();
    if !config_path.is_empty() && (explicit || std::path::Path::new(&config_path).is_file()) {
        match std::fs::read_to_string(&config_path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
        {
            Ok(v @ Value::Object(_)) => file_data = v.as_object().unwrap().clone(),
            Ok(_) => {
                return Err(ConfigError(format!(
                    "Config error: {config_path} is not a JSON object"
                )))
            }
            Err(e) => return Err(ConfigError(format!("Config error: {e}"))),
        }
    }

    // 3. file diagnostics + spelling conflicts (warnings only).
    let (file_errors, warnings) = file_diagnostics(&file_data);
    let _ = file_errors; // the full validation below re-runs them
    for w in &warnings {
        eprintln!("Config warning: {w}");
    }
    let loader = map_loader_err(ConfigLoader::new(
        Some(cli.clone()),
        None,
        Some(file_data.clone()),
        None,
    ))?;
    for w in loader.spelling_conflicts() {
        eprintln!("Config warning: {w}");
    }

    // 4. hardware profiles (asha-hardware, native).
    let hardware_settings = hardware_settings_from(&path_resolver);
    let mut resolution = None;
    if hardware_settings.enabled {
        match resolve_hardware_profile(&hardware_settings, &config_path, None, None) {
            Ok(r) => resolution = Some(r),
            Err(e) => {
                // A ProfileError lists every actionable line, each its
                // own Config error line (the Python contract).
                let mut out = String::new();
                for line in &e.errors {
                    out.push_str(&format!("Config error: {line}\n"));
                }
                return Err(ConfigError(out.trim_end().to_string()));
            }
        }
    }
    if let Some(r) = &resolution {
        for (level, text) in &r.messages {
            if level == "warning" {
                eprintln!("Config warning: {text}");
            }
        }
    }

    // 5. the full loader (with the profile tier) + validation.
    let profile_data = resolution
        .as_ref()
        .map(|r| r.settings.clone())
        .unwrap_or_default();
    let loader = map_loader_err(ConfigLoader::new(
        Some(cli.clone()),
        None,
        Some(file_data),
        Some(profile_data),
    ))?;
    let resolver = ConfigResolver::new(loader);
    let errors = validate(&resolver);
    if !errors.is_empty() {
        let mut out = String::new();
        for e in errors {
            out.push_str(&format!("Config error: {e}\n"));
        }
        return Err(ConfigError(out.trim_end().to_string()));
    }

    // 6. the no-device startup check.
    let primary = resolver
        .get(
            "APP.PRIMARY_DEVICES",
            asha_config::TypeHint::List,
            None,
            None,
            None,
        )
        .as_array()
        .map(|a| a.is_empty())
        .unwrap_or(true);
    let secondary = resolver
        .get(
            "APP.SECONDARY_DEVICES",
            asha_config::TypeHint::List,
            None,
            None,
            None,
        )
        .as_array()
        .map(|a| a.is_empty())
        .unwrap_or(true);
    let gtk_enabled = resolver
        .get("GTK.ENABLED", asha_config::TypeHint::Bool, None, None, None)
        .as_bool()
        .unwrap_or(false);
    if primary && secondary && !gtk_enabled {
        // NoDeviceStartupSettings.exit_code: APP.EXIT_CODE_NO_DEVICES
        // (registered default 3), 1..=255.
        let code = resolver
            .get(
                "APP.EXIT_CODE_NO_DEVICES",
                asha_config::TypeHint::Int,
                None,
                None,
                None,
            )
            .as_i64()
            .filter(|n| (1..=255).contains(n))
            .unwrap_or(3);
        return Err(ConfigError(format!(
            "__exit__:{code}:No configured primary or secondary device names and GTK is disabled; exiting before Bluetooth startup."
        )));
    }

    let _ = config_error_exit_code(None); // CLI/ENV branch lives in config_exit_code
    Ok(BootstrapConfig {
        resolver,
        config_path,
        hardware_profile: resolution,
    })
}

fn map_loader_err(r: Result<ConfigLoader, LoaderError>) -> Result<ConfigLoader, ConfigError> {
    r.map_err(|e| ConfigError(format!("Config error: {e}")))
}

/// HARDWARE_PROFILES.* resolved from the CLI/ENV resolver (the
/// bootstrap tier that decides where profiles are read from).
fn hardware_settings_from(resolver: &ConfigResolver) -> HardwareProfileSettings {
    let get = |key: &str, hint| resolver.get(key, hint, None, None, None);
    HardwareProfileSettings {
        enabled: get("HARDWARE_PROFILES.ENABLED", asha_config::TypeHint::Bool)
            .as_bool()
            .unwrap_or(true),
        config_path: get("HARDWARE_PROFILES.CONFIG_PATH", asha_config::TypeHint::Str)
            .as_str()
            .unwrap_or_default()
            .to_string(),
        cache_enabled: get(
            "HARDWARE_PROFILES.CACHE_ENABLED",
            asha_config::TypeHint::Bool,
        )
        .as_bool()
        .unwrap_or(true),
        cache_path: get("HARDWARE_PROFILES.CACHE_PATH", asha_config::TypeHint::Str)
            .as_str()
            .unwrap_or_default()
            .to_string(),
    }
}

/// The user the process lock belongs to: the one who invoked a
/// sudo/pkexec run, else the process's own uid (`LockIdentity`).
fn lock_owner_uid() -> u32 {
    asha_core::lock::LockIdentity::current().owner_uid
}

/// LOCK.DIR, resolved once for the whole process: `~` expanded for the
/// user running, then `{uid}` replaced by the uid the lock belongs to
/// (the registered default is `/run/user/{uid}/asha_manager`).
///
/// The `{uid}` token was never expanded before (the Python
/// `LockLocationSettings` does it), so every user — root included —
/// resolved to one and the same literal directory `/run/user/{uid}`.
/// Whoever created it first (usually a sudo run, as root) locked every
/// other user out of it. The token names the *invoking* user rather
/// than the effective uid: a sudo run and the user's own run then share
/// one lock location, so each still excludes the other.
pub(crate) fn lock_dir(resolver: &ConfigResolver) -> PathBuf {
    let dir = resolver.get("LOCK.DIR", asha_config::TypeHint::Str, None, None, None);
    let uid = lock_owner_uid().to_string();
    PathBuf::from(expanduser(dir.as_str().unwrap_or("/tmp/asha_manager")).replace("{uid}", &uid))
}

/// LOCK.DIR_PERMS: the DIRECTORY mode, an int (the registered default is
/// 448 = 0o700). It must grant the owner read/write/search; anything
/// else falls back to 0o700 (`LockLocationSettings`).
pub(crate) fn lock_dir_perms(resolver: &ConfigResolver) -> u32 {
    resolver
        .get(
            "LOCK.DIR_PERMS",
            asha_config::TypeHint::Int,
            None,
            None,
            None,
        )
        .as_i64()
        .filter(|m| (*m & 0o700) == 0o700 && *m <= 0o777)
        .unwrap_or(0o700) as u32
}

/// The resolved lock location (LOCK.DIR / LOCK.FILE / LOCK.STATE_FILE
/// with the registered defaults), expanded. Both files are derived from
/// [`lock_dir`], the same directory [`prepare_lock_dir`] creates: the
/// lock is prepared, acquired and released on one resource.
pub fn lock_paths(resolver: &ConfigResolver) -> (PathBuf, PathBuf) {
    let dir = lock_dir(resolver);
    let file = resolver
        .get("LOCK.FILE", asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .unwrap_or("asha_manager.lock")
        .to_string();
    let state = resolver
        .get(
            "LOCK.STATE_FILE",
            asha_config::TypeHint::Str,
            None,
            None,
            None,
        )
        .as_str()
        .unwrap_or("asha_manager_state.json")
        .to_string();
    (dir.join(file), dir.join(state))
}

/// The wiring step Python performs before constructing the lock
/// manager: create LOCK.DIR and apply **LOCK.DIR_PERMS** (the
/// DIRECTORY mode, an int, default 448 = 0o700 — read/write/search).
///
/// lock fix: this previously applied LOCK.PERMS (the FILE
/// mode, "0o600") to the directory. A 0o600 directory has no execute
/// (search) bit, so nothing — the lock manager included — can create
/// or open files inside it; every `acquire()` then failed on the lock
/// file's `open()` and the application exited 2 with the contention
/// message. LOCK.PERMS belongs to the lock/state FILES (the manager's
/// own `LockConfig.perms`); the directory gets DIR_PERMS. Python:
/// `LockLocationSettings.dir_perms` (`LOCK.DIR_PERMS`, int) with the
/// read/write/search validation, and `prepare_lock_directory`
/// (makedirs + chmod on every start, chmod errors ignored).
///
/// A privileged run started through sudo/pkexec hands the directory to
/// the user who invoked it (`LockIdentity`): her own run resolves to the
/// same `{uid}` location and must be able to use it afterwards.
pub fn prepare_lock_dir(resolver: &ConfigResolver) {
    let dir = lock_dir(resolver);
    if let Err(e) = asha_core::lock::prepare_lock_directory(&dir, lock_dir_perms(resolver)) {
        eprintln!(
            "Config warning: cannot prepare lock directory {}: {e}",
            dir.display()
        );
    }
}

#[cfg(test)]
mod lock_probe_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn lock_dir_resolves_from_cli_dest() {
        let mut cli = HashMap::new();
        cli.insert("lock_dir".to_string(), serde_json::json!("/tmp/p11_locks"));
        let cfg = load_config(&cli);
        // A config error (no devices) is fine — we only need the path
        // resolution; probe it directly instead.
        let loader = asha_config::loader::ConfigLoader::new(Some(cli), None, None, None).unwrap();
        let r = ConfigResolver::new(loader);
        assert_eq!(
            r.get("LOCK.DIR", asha_config::TypeHint::Str, None, None, None),
            serde_json::json!("/tmp/p11_locks"),
            "LOCK.DIR must resolve from the lock_dir CLI dest"
        );
        let _ = cfg;
    }
}
