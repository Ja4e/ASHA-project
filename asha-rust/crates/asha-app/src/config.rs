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

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use asha_config::loader::{ConfigLoader, LoaderError};
use asha_config::registry::REGISTRY;
use asha_config::resolver::ConfigResolver;
use asha_config::validator::{file_diagnostics, validate};
use asha_hardware::profiles::{
    resolve_hardware_profile, HardwareProfileSettings, ProfileResolution,
};
use serde_json::{json, Map, Value};

/// The canonical default configuration path (also the registry default
/// of `APP.CONFIG_PATH`).
pub const DEFAULT_CONFIG_PATH: &str = "~/.config/asha_manager/config.json";

pub struct ConfigError(pub String);

pub struct BootstrapConfig {
    pub resolver: ConfigResolver,
    /// The expanded config file path (diagnostics + persistence).
    pub config_path: String,
    /// Whether this run created the minimal default file at the default
    /// path (false for an existing file, an explicit `--config`, or a
    /// failed creation attempt).
    pub config_generated: bool,
    /// Whether a config file existed at the checked path when bootstrap
    /// started (or appeared concurrently while creating the default).
    pub config_existed: bool,
    /// The creation failure, when a missing default file could not be
    /// written (startup continues with defaults/CLI only; the existing
    /// file is never overwritten).
    pub config_generation_error: Option<String>,
    /// Configured device match strings (canonical nested keys resolved
    /// with CLI/ENV precedence), copied for first-run diagnostics and
    /// live setup state.
    pub configured_primary: Vec<String>,
    pub configured_secondary: Vec<String>,
    /// The parsed CLI map retained for in-app read-only diagnostics.
    pub cli: std::collections::HashMap<String, Value>,
    pub hardware_profile: Option<ProfileResolution>,
}

/// The minimal valid first-run configuration document. It uses the
/// canonical nested device keys, leaves the device lists empty, and
/// enables no optional/unsafe/experimental setting.
pub fn minimal_default_config_document() -> Value {
    json!({
        "APP": {
            "SESSION": {
                "DEVICES": {
                    "PRIMARY_DEVICES": [],
                    "SECONDARY_DEVICES": []
                }
            }
        }
    })
}

/// Create `parent` and any missing ancestors, applying mode 0700 to
/// every directory this call creates (existing directories are left
/// untouched). Returns the parent path derived from `config_path`.
fn ensure_private_parent_dirs(config_path: &Path) -> std::io::Result<()> {
    let Some(parent) = config_path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = Some(parent);
    while let Some(dir) = cursor {
        if dir.as_os_str().is_empty() || dir.exists() {
            break;
        }
        missing.push(dir.to_path_buf());
        cursor = dir.parent();
    }
    std::fs::create_dir_all(parent)?;
    for dir in missing.iter().rev() {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn fsync_directory(dir: &Path) {
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

fn create_private_temp_file(parent: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".asha_config.{pid}.{seq}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Atomically create the minimal default config at `path` without ever
/// overwriting an existing file. Returns `Ok(true)` when this call
/// created the file, `Ok(false)` when the path already exists. Parent
/// directories created by this call receive mode 0700; the config file
/// receives mode 0600. The document is written to a same-directory temp
/// file, fsynced, then linked into place (hard-link creation fails if
/// the target exists, so a racing creator is never overwritten), and the
/// directory is fsynced. Filesystems without hard links fall back to an
/// atomic `create_new` open of the target.
pub fn create_default_config_file(path: &Path) -> Result<bool, String> {
    if path.exists() {
        return Ok(false);
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    ensure_private_parent_dirs(path).map_err(|e| e.to_string())?;
    let body = format!(
        "{}\n",
        serde_json::to_string_pretty(&minimal_default_config_document())
            .map_err(|e| e.to_string())?
    );
    let (tmp_path, mut file) = create_private_temp_file(&parent).map_err(|e| e.to_string())?;
    let write_result = (|| -> std::io::Result<()> {
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    match std::fs::hard_link(&tmp_path, path) {
        Ok(()) => {
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            fsync_directory(&parent);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&tmp_path);
            Ok(false)
        }
        Err(link_error) => {
            // Filesystems without hard links: fall back to O_EXCL
            // creation of the target. This still never overwrites an
            // existing config.
            let _ = std::fs::remove_file(&tmp_path);
            let mut target = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
                Err(e) => return Err(format!("{link_error}; fallback create failed: {e}")),
            };
            let result = (|| -> std::io::Result<()> {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                target.write_all(body.as_bytes())?;
                target.sync_all()?;
                Ok(())
            })();
            drop(target);
            match result {
                Ok(()) => {
                    fsync_directory(&parent);
                    Ok(true)
                }
                Err(e) => {
                    let _ = std::fs::remove_file(path);
                    Err(e.to_string())
                }
            }
        }
    }
}

/// The language the app runs in (the i18n catalog to load):
/// `APP.LANGUAGE` when set (a language code like `de` or `pt-BR` —
/// only the primary subtag is honored, see `asha_i18n::language_subtag`),
/// else the desktop locale environment (`LANGUAGE`/`LC_ALL`/
/// `LC_MESSAGES`/`LANG` through `asha_i18n::resolve_language`).
/// `None` = English (no catalog).
pub fn resolve_app_language(resolver: &asha_config::ConfigResolver) -> Option<String> {
    let explicit = resolver
        .get("APP.LANGUAGE", asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(asha_i18n::language_subtag);
    explicit.or_else(asha_i18n::resolve_language)
}

/// Startup diagnostic lines for first-run/empty configurations: the
/// checked config path, whether a default was generated, the next
/// action, and how to launch GTK setup. None once a non-empty device
/// configuration exists and no default was generated in this run.
pub fn first_run_diagnostics(config: &BootstrapConfig) -> Option<Vec<String>> {
    let no_devices = config.configured_primary.is_empty() && config.configured_secondary.is_empty();
    if !config.config_generated && !no_devices && config.config_generation_error.is_none() {
        return None;
    }
    let state = if config.config_generated {
        "default generated: yes (minimal valid config)".to_owned()
    } else if let Some(err) = &config.config_generation_error {
        format!("default generated: no (creation failed: {err})")
    } else if config.config_existed {
        "default generated: no (existing file loaded)".to_owned()
    } else {
        "default generated: no".to_owned()
    };
    let next_action = if no_devices {
        "run 'asha-manager --gtk-ui' to discover, select and pair ASHA hearing aids, or configure \
         APP.SESSION.DEVICES.PRIMARY_DEVICES / SECONDARY_DEVICES (CLI: --primary-device NAME / \
         --secondary-device NAME)."
    } else {
        "configured devices are ready; normal management starts (use 'asha-manager --gtk-ui' to \
         reconfigure hearing aids in the GUI)."
    };
    Some(vec![
        format!("Config checked: {} ({state}).", config.config_path),
        format!("Next action: {next_action}"),
        "Launch GTK setup: asha-manager --gtk-ui".to_owned(),
    ])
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

    // 2. the file tier: existing configs are read as-is (malformed files
    // are errors and are NEVER replaced). A missing DEFAULT config (no
    // explicit --config / APP.CONFIG_PATH) triggers atomic first-run
    // generation of a minimal valid config; a missing explicit config
    // keeps the long-standing config-error behavior.
    let config_file_path = Path::new(&config_path);
    let config_existed = !config_path.is_empty() && config_file_path.exists();
    if config_existed && !config_file_path.is_file() {
        return Err(ConfigError(format!(
            "Config error: {config_path} is not a regular file"
        )));
    }
    let mut config_generated = false;
    let mut config_generation_error = None;
    if !config_path.is_empty() && !config_existed && !explicit {
        match create_default_config_file(config_file_path) {
            Ok(true) => config_generated = true,
            Ok(false) => {}
            Err(e) => {
                config_generation_error = Some(e);
            }
        }
    }
    let config_existed = config_existed || config_file_path.is_file();
    let mut file_data = Map::new();
    if !config_path.is_empty() && (explicit || config_file_path.is_file()) {
        match std::fs::read_to_string(&config_path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
        {
            Ok(Value::Object(map)) => file_data = map,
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

    // 6. Recoverable first-run/empty device configuration is NOT an
    // exit path anymore: the application starts normally (GUI setup or
    // headless manager) and startup diagnostics explain the next action.
    let list_of = |key: &str| -> Vec<String> {
        resolver
            .get(key, asha_config::TypeHint::List, None, None, None)
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let configured_primary = list_of("APP.PRIMARY_DEVICES");
    let configured_secondary = list_of("APP.SECONDARY_DEVICES");
    let _ = config_error_exit_code(None); // CLI/ENV branch lives in config_exit_code
    Ok(BootstrapConfig {
        resolver,
        config_path,
        config_generated,
        config_existed,
        config_generation_error,
        configured_primary,
        configured_secondary,
        cli: cli.clone(),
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

#[cfg(test)]
mod first_run_file_tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn generated_default_is_minimal_canonical_private_and_valid() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("home/.config/asha_manager/config.json");
        assert!(create_default_config_file(&nested).unwrap());
        let raw = std::fs::read_to_string(&nested).unwrap();
        let doc: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(doc, minimal_default_config_document());
        assert_eq!(
            doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
            json!([])
        );
        assert_eq!(
            doc["APP"]["SESSION"]["DEVICES"]["SECONDARY_DEVICES"],
            json!([])
        );
        let mode = std::fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "config file must be private");
        let parent = nested.parent().unwrap();
        let dir_mode = std::fs::metadata(parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "created parent directory must be private");
        // The generated document validates cleanly through the real loader.
        let map = doc.as_object().unwrap().clone();
        let loader = ConfigLoader::new(None, None, Some(map), None).unwrap();
        let resolver = ConfigResolver::new(loader);
        assert!(validate(&resolver).is_empty());
    }

    #[test]
    fn existing_config_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{\"APP\": {\"DEBUG\": true}}\n").unwrap();
        assert!(!create_default_config_file(&path).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"APP\": {\"DEBUG\": true}}\n"
        );
    }

    #[test]
    fn malformed_existing_config_is_not_replaced_by_the_creator() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(!create_default_config_file(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    }

    #[test]
    fn first_run_diagnostics_state_path_generation_next_action_and_gtk_hint() {
        let cfg = BootstrapConfig {
            resolver: ConfigResolver::new(ConfigLoader::new(None, None, None, None).unwrap()),
            config_path: "/tmp/example/config.json".to_owned(),
            config_generated: true,
            config_existed: true,
            config_generation_error: None,
            configured_primary: vec![],
            configured_secondary: vec![],
            cli: HashMap::new(),
            hardware_profile: None,
        };
        let lines = first_run_diagnostics(&cfg).expect("first-run diagnostics");
        let joined = lines.join("\n");
        assert!(joined.contains("/tmp/example/config.json"));
        assert!(joined.contains("default generated: yes"));
        assert!(joined.contains("Next action:"));
        assert!(joined.contains("asha-manager --gtk-ui"));
    }
}
