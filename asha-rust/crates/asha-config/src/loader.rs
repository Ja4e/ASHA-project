// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tiered configuration loader.
//!
//! Port of `loader.ConfigLoader`: `ENV > CLI > installed JSON > hardware
//! profile` (or `CLI > ENV ...` with `ENV.CLI_OVER_ENV`), canonical-name
//! precedence within a tier, the fixed `ASHA_ENV_PREFIX` bootstrap anchor,
//! and the absolute device-list environment names.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::keymap::{canonical_name, registered_id, spellings};
use crate::registry::{nested_get, REGISTRY};
use crate::resolver::coerce;
use crate::TypeHint;

/// Environment lookup (real process environment, or a test fixture).
pub trait EnvLookup: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
}

/// The real process environment.
pub struct ProcessEnv;

impl EnvLookup for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

impl EnvLookup for HashMap<String, String> {
    fn get(&self, name: &str) -> Option<String> {
        self.get(name).cloned()
    }
}

/// The hardware-profile tier recorded during bootstrap.
#[derive(Debug, Clone)]
pub struct ProfileResolution {
    pub name: String,
    /// The profile's `settings` document.
    pub settings: Map<String, Value>,
}

/// Errors of loader construction (invalid `ENV.PREFIX` /
/// device-list environment names — Python raises `ValueError`).
#[derive(Debug, thiserror::Error)]
pub enum LoaderError {
    #[error("{0}")]
    Invalid(String),
}

/// The loader over explicit source documents.
pub struct ConfigLoader {
    cli: HashMap<String, Value>,
    file_data: Map<String, Value>,
    profile_data: Map<String, Value>,
    env: Box<dyn EnvLookup>,
    namespace: Namespace,
    prefix_resolved: bool,
    cli_over_env: bool,
    device_list_env: DeviceListEnv,
    /// `false` during construction (Python: `_device_list_environment is
    /// None`), so the captured-name shortcuts do not fire while the names
    /// themselves are being resolved from the tiers.
    device_list_captured: bool,
    /// The hardware-profile resolution recorded by bootstrap.
    pub hardware_profile: Option<ProfileResolution>,
}

#[derive(Debug, Clone)]
struct Namespace {
    prefix: String,
}

impl Namespace {
    /// `EnvironmentNamespaceSettings.BOOTSTRAP_KEY`: a FIXED class
    /// constant built from the registry default prefix — the current
    /// prefix never renames its own bootstrap anchor.
    fn bootstrap_key() -> String {
        REGISTRY
            .default_of("ENV.PREFIX")
            .and_then(Value::as_str)
            .map_or_else(
                || "ASHA_ENV_PREFIX".to_string(),
                |p| format!("{p}ENV_PREFIX"),
            )
    }

    /// `EnvironmentNamespaceSettings.canonical_name`: the bootstrap key is
    /// fixed (`ASHA_ENV_PREFIX`); every other setting becomes
    /// `{prefix}{KEY with . -> _}`.
    fn canonical_name(&self, key: &str) -> String {
        if registered_id(key) == "ENV.PREFIX" {
            Self::bootstrap_key()
        } else {
            format!("{}{}", self.prefix, key.replace('.', "_"))
        }
    }

    fn validate(prefix: &str) -> Result<(), LoaderError> {
        if prefix.contains('\0')
            || prefix.contains('=')
            || prefix.starts_with("random:")
            || prefix.starts_with("static:")
        {
            return Err(LoaderError::Invalid(
                "ENV.PREFIX must be a literal string without NUL or =; empty string is allowed"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct DeviceListEnv {
    primary_name: String,
    secondary_name: String,
}

impl DeviceListEnv {
    fn validate(&self) -> Result<(), LoaderError> {
        for (key, value) in [
            ("ENV.PRI_O_KEY", &self.primary_name),
            ("ENV.SEC_O_KEY", &self.secondary_name),
        ] {
            if value.is_empty()
                || value.trim() != value.as_str()
                || value.contains('\0')
                || value.contains('=')
            {
                return Err(LoaderError::Invalid(format!(
                    "{key} requires a nonempty environment name without NUL, = or surrounding whitespace"
                )));
            }
        }
        Ok(())
    }
}

fn default_of(key: &str) -> Value {
    REGISTRY.default_of(key).cloned().unwrap_or(Value::Null)
}

impl ConfigLoader {
    /// Loader over the real process environment.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cli_args: Option<HashMap<String, Value>>,
        env_prefix: Option<String>,
        file_data: Option<Map<String, Value>>,
        profile_data: Option<Map<String, Value>>,
    ) -> Result<Self, LoaderError> {
        Self::with_env(
            Box::new(ProcessEnv),
            cli_args,
            env_prefix,
            file_data,
            profile_data,
        )
    }

    /// Loader over an explicit environment (tests).
    pub fn with_env(
        env: Box<dyn EnvLookup>,
        cli_args: Option<HashMap<String, Value>>,
        env_prefix: Option<String>,
        file_data: Option<Map<String, Value>>,
        profile_data: Option<Map<String, Value>>,
    ) -> Result<Self, LoaderError> {
        let mut loader = Self {
            cli: cli_args.unwrap_or_default(),
            file_data: file_data.unwrap_or_default(),
            profile_data: profile_data.unwrap_or_default(),
            env,
            namespace: Namespace {
                prefix: match &env_prefix {
                    Some(p) => p.clone(),
                    None => default_of("ENV.PREFIX")
                        .as_str()
                        .unwrap_or("ASHA_")
                        .to_string(),
                },
            },
            prefix_resolved: false,
            cli_over_env: false,
            device_list_env: DeviceListEnv {
                primary_name: default_of("ENV.PRI_O_KEY")
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                secondary_name: default_of("ENV.SEC_O_KEY")
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            },
            // Mirrors Python's `_device_list_environment = None` during
            // construction: the captured-name shortcuts must not fire
            // while the names are still being resolved from the tiers.
            device_list_captured: false,
            hardware_profile: None,
        };
        // ENV.PREFIX resolves with the fixed ENV > CLI order (it cannot
        // rename itself); CUSTOM_ENV_PREFIX cannot recursively rename it.
        // The namespace starts at the explicit prefix or the registry
        // default (already set above), then any resolved value overrides.
        if let Some(raw) = loader.get_raw("ENV.PREFIX", None, None) {
            let prefix = raw.as_str().unwrap_or_default().to_string();
            Namespace::validate(&prefix)?;
            loader.namespace = Namespace { prefix };
        } else {
            Namespace::validate(&loader.namespace.prefix)?;
        }
        loader.prefix_resolved = true;
        loader.cli_over_env = loader.resolve_cli_over_env();
        loader.device_list_env = DeviceListEnv {
            primary_name: loader
                .get_raw("ENV.PRI_O_KEY", None, None)
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| {
                    default_of("ENV.PRI_O_KEY")
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                }),
            secondary_name: loader
                .get_raw("ENV.SEC_O_KEY", None, None)
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| {
                    default_of("ENV.SEC_O_KEY")
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                }),
        };
        loader.device_list_captured = true;
        loader.device_list_env.validate()?;
        Ok(loader)
    }

    /// The installed-JSON document this loader was constructed with.
    pub fn file_data(&self) -> &Map<String, Value> {
        &self.file_data
    }

    /// Record the hardware-profile tier selected during bootstrap.
    pub fn set_profile(&mut self, resolution: ProfileResolution) {
        self.profile_data = resolution.settings.clone();
        self.hardware_profile = Some(resolution);
    }

    /// `ENV.CLI_OVER_ENV`, captured once with the fixed ENV > CLI order: a
    /// setting cannot select its own precedence. An invalid value keeps
    /// the default order; the validator reports it like any other boolean.
    fn resolve_cli_over_env(&self) -> bool {
        match self.get_raw("ENV.CLI_OVER_ENV", None, None) {
            None => default_of("ENV.CLI_OVER_ENV").as_bool().unwrap_or(false),
            Some(raw) => coerce(&raw, TypeHint::Bool) == Some(Value::Bool(true)),
        }
    }

    pub fn cli_over_env(&self) -> bool {
        self.cli_over_env
    }

    pub fn env_prefix(&self) -> &str {
        &self.namespace.prefix
    }

    /// The resolved raw value of `key` (either spelling) across the tiers,
    /// or `None` when nothing supplies it. See the module docs for the
    /// precedence contract.
    pub fn get_raw(
        &self,
        key: &str,
        cli_key: Option<&str>,
        env_key: Option<&str>,
    ) -> Option<Value> {
        let key = registered_id(key).to_string();
        if key == "ENV.PREFIX" && self.prefix_resolved {
            return Some(Value::from(self.namespace.prefix.clone()));
        }
        if self.device_list_captured {
            if key == "ENV.PRI_O_KEY" {
                return Some(Value::from(self.device_list_env.primary_name.clone()));
            }
            if key == "ENV.SEC_O_KEY" {
                return Some(Value::from(self.device_list_env.secondary_name.clone()));
            }
        }
        let source_keys = spellings(&key);
        // DELAY.CONNECTION_SECONDS: the configured absolute ENV name
        // replaces every derived name; the default one additionally accepts
        // the canonical hierarchical ENV spelling.
        let mut env_key = env_key.map(str::to_string);
        let mut extra_env: Vec<String> = Vec::new();
        if key == "DELAY.CONNECTION_SECONDS" && env_key.is_none() {
            let configured = self
                .get_raw("ENV.DELAY_SECONDS_KEY", None, None)
                .and_then(|v| v.as_str().map(str::to_string))
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| {
                    default_of("ENV.DELAY_SECONDS_KEY")
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                });
            let default_name = default_of("ENV.DELAY_SECONDS_KEY")
                .as_str()
                .unwrap_or_default()
                .to_string();
            env_key = Some(configured.clone());
            if configured == default_name {
                extra_env.push(self.namespace.canonical_name(&source_keys[0]));
            }
        }
        // The one CLI-vs-ENV decision; the switch itself keeps ENV > CLI.
        let env_value = self.env_raw(&key, &source_keys, env_key.as_deref(), &extra_env);
        let cli_value = self.cli_raw(&key, &source_keys, cli_key);
        let (first, second) = if self.cli_over_env && key != "ENV.CLI_OVER_ENV" {
            (cli_value, env_value)
        } else {
            (env_value, cli_value)
        };
        if first.is_some() {
            return first;
        }
        if second.is_some() {
            return second;
        }
        let found = lookup_tier(&self.file_data, &source_keys);
        if found.is_some() || self.profile_data.is_empty() || REGISTRY.profile_excluded(&key) {
            return found;
        }
        lookup_tier(&self.profile_data, &source_keys)
    }

    fn env_raw(
        &self,
        key: &str,
        source_keys: &[String],
        env_key: Option<&str>,
        extra_names: &[String],
    ) -> Option<Value> {
        // Canonical ENV name first (only for the default absolute key).
        for name in extra_names {
            if let Some(v) = self.env.get(name) {
                return Some(Value::from(v));
            }
        }
        for source in source_keys {
            let env_k = match env_key {
                Some(k) => k.to_string(),
                None => self.namespace.canonical_name(source),
            };
            if let Some(v) = self.env.get(&env_k) {
                return Some(Value::from(v));
            }
        }
        // Absolute device-list names win over the selected compatibility
        // name, including an explicit empty list.
        if env_key.is_none() {
            let selected = match key {
                "APP.PRIMARY_DEVICES" => Some(&self.device_list_env.primary_name),
                "APP.SECONDARY_DEVICES" => Some(&self.device_list_env.secondary_name),
                _ => None,
            };
            if let Some(name) = selected {
                if let Some(v) = self.env.get(name) {
                    return Some(Value::from(v));
                }
            }
        }
        None
    }

    fn cli_raw(&self, key: &str, source_keys: &[String], cli_key: Option<&str>) -> Option<Value> {
        for source in source_keys {
            let fallback = source.to_ascii_lowercase().replace('.', "_");
            let ck = if source == key {
                cli_key.map(str::to_string)
            } else {
                None
            }
            .or_else(|| REGISTRY.cli_aliases.get(source).cloned())
            .unwrap_or(fallback.clone());
            for dest in [&ck, &fallback] {
                if let Some(v) = self.cli.get(dest) {
                    if !v.is_null() {
                        return Some(v.clone());
                    }
                }
            }
        }
        None
    }

    /// Explicit compatibility-name environment lookup (settings capture).
    pub fn get_environment(&self, name: &str) -> Option<String> {
        self.env.get(name)
    }

    /// The ENV.PREFIX-namespaced canonical name of `key`.
    pub fn canonical_env_name(&self, key: &str) -> String {
        self.namespace.canonical_name(canonical_name(key))
    }

    /// Warnings for settings supplied under two spellings with DIFFERENT
    /// values in the ENV or CLI tier (resolution is unchanged by this
    /// check: the canonical name wins within the tier).
    pub fn spelling_conflicts(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        for option in &REGISTRY.options {
            if option.key == "ENV.PREFIX" {
                continue;
            }
            let names = spellings(&option.key);
            if names.len() < 2 {
                continue;
            }
            let env_values: Vec<(String, String)> = names
                .iter()
                .filter_map(|s| {
                    let name = self.namespace.canonical_name(s);
                    self.env.get(&name).map(|v| (name, v))
                })
                .collect();
            let mut cli_values: Vec<(String, Value)> = Vec::new();
            for s in &names {
                let fallback = s.to_ascii_lowercase().replace('.', "_");
                let dest = REGISTRY
                    .cli_aliases
                    .get(s)
                    .cloned()
                    .unwrap_or(fallback.clone());
                for d in [&dest, &fallback] {
                    if let Some(v) = self.cli.get(d) {
                        if !v.is_null() && !cli_values.iter().any(|(name, _)| name == d) {
                            cli_values.push((d.clone(), v.clone()));
                        }
                    }
                }
            }
            for (tier, found) in [
                (
                    "ENV",
                    env_values
                        .iter()
                        .map(|(n, v)| (n.clone(), Value::from(v.clone())))
                        .collect(),
                ),
                ("CLI", cli_values.clone()),
            ] {
                let distinct: std::collections::HashSet<String> =
                    found.iter().map(|(_, v)| v.to_string()).collect();
                if distinct.len() > 1 {
                    let (win_name, win_value) = &found[0];
                    let losers: Vec<String> = found[1..]
                        .iter()
                        .filter(|(_, v)| *v != *win_value)
                        .map(|(n, v)| format!("{n}={v}"))
                        .collect();
                    warnings.push(format!(
                        "{tier} {win_name}={} conflicts with {}; canonical {} wins within the {tier} tier",
                        value_repr(win_value),
                        losers.join(", "),
                        option.canonical_key
                    ));
                }
            }
        }
        warnings
    }
}

/// `ConfigLoader._lookup_tier`: every spelling, each at its file-alias
/// location first, then its own path.
fn lookup_tier(data: &Map<String, Value>, source_keys: &[String]) -> Option<Value> {
    for source in source_keys {
        let file_keys = [
            REGISTRY.file_aliases.get(source).cloned(),
            Some(source.clone()),
        ];
        for file_key in file_keys.into_iter().flatten() {
            if let Some(v) = nested_get(&Value::Object(data.clone()), &file_key) {
                if !v.is_null() {
                    return Some(v.clone());
                }
            }
        }
    }
    None
}

/// Python `repr(value)` for the JSON-representable config values (used
/// verbatim in validator messages, which tests and docs match on).
pub fn value_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::String(s) => format!("'{s}'"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                // Python float repr keeps a trailing .0 on integral floats.
                if f == f.trunc() && f.abs() < 1e16 {
                    format!("{f:.1}")
                } else {
                    f.to_string()
                }
            }
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(value_repr).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("'{k}': {}", value_repr(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::ConfigResolver;
    use crate::TypeHint;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> Box<dyn EnvLookup> {
        let mut map = HashMap::new();
        for (k, v) in pairs {
            map.insert(k.to_string(), v.to_string());
        }
        Box::new(map)
    }

    #[test]
    fn env_over_file_over_defaults() {
        let mut file = Map::new();
        file.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            audio.insert("LAT1".to_string(), Value::from(100));
            Value::Object(audio)
        });
        file.insert("APP".to_string(), {
            let mut app = Map::new();
            app.insert("PRIMARY_DEVICES".to_string(), Value::from("file"));
            Value::Object(app)
        });
        let loader = ConfigLoader::with_env(
            env(&[("ASHA_AUDIO_LAT1", "200")]),
            None,
            None,
            Some(file),
            None,
        )
        .unwrap();
        let r = ConfigResolver::new(loader);
        assert_eq!(
            r.get("AUDIO.LAT1", TypeHint::Int, None, None, None),
            Value::from(200)
        );
        // File tier below ENV.
        assert_eq!(
            r.get("APP.PRIMARY_DEVICES", TypeHint::List, None, None, None),
            Value::Array(vec![Value::from("file")])
        );
    }

    #[test]
    fn canonical_name_wins_within_file_tier() {
        let mut file = Map::new();
        // Canonical hierarchical spelling...
        file.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            let mut latency = Map::new();
            latency.insert("LAT1".to_string(), Value::from(7));
            audio.insert("LATENCY".to_string(), Value::Object(latency));
            audio.insert("LAT1".to_string(), Value::from(999)); // legacy
            Value::Object(audio)
        });
        let loader = ConfigLoader::with_env(env(&[]), None, None, Some(file), None).unwrap();
        let r = ConfigResolver::new(loader);
        assert_eq!(
            r.get("AUDIO.LAT1", TypeHint::Int, None, None, None),
            Value::from(7)
        );
    }

    #[test]
    fn cli_tier_and_cli_over_env() {
        let mut cli = HashMap::new();
        cli.insert("audio_lat1".to_string(), Value::from(50));
        // ENV wins by default.
        let loader = ConfigLoader::with_env(
            env(&[("ASHA_AUDIO_LAT1", "60")]),
            Some(cli.clone()),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            loader.get_raw("AUDIO.LAT1", None, None),
            Some(Value::from("60"))
        );
        // ...unless ENV.CLI_OVER_ENV is set (and not self-selecting).
        let loader = ConfigLoader::with_env(
            env(&[("ASHA_AUDIO_LAT1", "60"), ("ASHA_ENV_CLI_OVER_ENV", "true")]),
            Some(cli),
            None,
            None,
            None,
        )
        .unwrap();
        assert!(loader.cli_over_env());
        assert_eq!(
            loader.get_raw("AUDIO.LAT1", None, None),
            Some(Value::from(50))
        );
        // The switch itself keeps ENV > CLI.
        assert_eq!(
            loader.get_raw("ENV.CLI_OVER_ENV", None, None),
            Some(Value::from("true"))
        );
    }

    #[test]
    fn env_prefix_bootstrap_is_fixed() {
        // A custom prefix renames every derived ENV name; ENV tier values
        // are strings (Python returns os.environ values verbatim).
        let loader = ConfigLoader::with_env(
            env(&[("MY_AUDIO_LAT1", "11"), ("ASHA_AUDIO_LAT1", "22")]),
            None,
            Some("MY_".to_string()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            loader.get_raw("AUDIO.LAT1", None, None),
            Some(Value::from("11"))
        );
        // ...but the bootstrap anchor stays ASHA_ENV_PREFIX
        // (EnvironmentNamespaceSettings.BOOTSTRAP_KEY is a FIXED constant;
        // the current prefix never renames its own anchor).
        let loader = ConfigLoader::with_env(
            env(&[("MY_ENV_PREFIX", "XXX_"), ("ASHA_ENV_PREFIX", "ZZZ_")]),
            None,
            Some("MY_".to_string()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(loader.env_prefix(), "ZZZ_");
        // ENV.PREFIX itself is looked up with ENV > CLI > JSON.
        assert_eq!(
            loader.get_raw("ENV.PREFIX", None, None),
            Some(Value::from("ZZZ_"))
        );
    }

    #[test]
    fn empty_prefix_selects_unprefixed_names() {
        let loader = ConfigLoader::with_env(
            env(&[("AUDIO_LAT1", "13")]),
            None,
            Some(String::new()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            loader.get_raw("AUDIO.LAT1", None, None),
            Some(Value::from("13"))
        );
    }

    #[test]
    fn invalid_prefix_is_rejected() {
        let err = ConfigLoader::with_env(
            env(&[("ASHA_ENV_PREFIX", "bad=random:")]),
            None,
            None,
            None,
            None,
        );
        assert!(err.is_err());
    }

    #[test]
    fn device_list_absolute_environment_names() {
        // The absolute device-list names default to PRI_O / SEC_O (no
        // prefix) and are consulted ONLY after no spelling-derived ENV
        // name matched (Python `_env_raw` order: extra names, then every
        // spelling, then the device-key fallback). A spelling-derived
        // name therefore wins over the absolute name.
        let loader = ConfigLoader::with_env(
            env(&[
                ("PRI_O", "left,right"),
                ("ASHA_APP_PRIMARY_DEVICES", "ignored"),
            ]),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            loader.get_raw("APP.PRIMARY_DEVICES", None, None),
            Some(Value::from("ignored"))
        );

        // With no derived name set, the default absolute name (PRI_O, from
        // ENV.PRI_O_KEY's registry default) supplies the list.
        let loader =
            ConfigLoader::with_env(env(&[("PRI_O", "left,right")]), None, None, None, None)
                .unwrap();
        assert_eq!(
            loader.get_raw("APP.PRIMARY_DEVICES", None, None),
            Some(Value::from("left,right"))
        );

        // A custom absolute name (ENV.PRI_O_KEY itself resolved from the
        // ENV tier, captured during construction exactly like Python's
        // DeviceListEnvironmentSettings.from_loader) replaces the default.
        let mut env_map: HashMap<String, String> = HashMap::new();
        env_map.insert("MY_LEFT_EAR".to_string(), "left".to_string());
        env_map.insert(
            "ASHA_ENV_PRI_O_KEY".to_string(), // canonical of ENV.PRI_O_KEY
            "MY_LEFT_EAR".to_string(),
        );
        env_map.insert("PRI_O".to_string(), "ignored".to_string());
        let loader = ConfigLoader::with_env(Box::new(env_map), None, None, None, None).unwrap();
        assert_eq!(
            loader.get_raw("APP.PRIMARY_DEVICES", None, None),
            Some(Value::from("left"))
        );
    }

    #[test]
    fn hardware_profile_tier_sits_between_file_and_defaults() {
        let mut profile = Map::new();
        profile.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            audio.insert("LAT1".to_string(), Value::from(42));
            Value::Object(audio)
        });
        let mut loader = ConfigLoader::with_env(env(&[]), None, None, None, Some(profile)).unwrap();
        loader.set_profile(ProfileResolution {
            name: "test-hardware".to_string(),
            settings: loader_profile_settings(),
        });
        let r = ConfigResolver::new(loader);
        assert_eq!(
            r.get("AUDIO.LAT1", TypeHint::Int, None, None, None),
            Value::from(42)
        );
        // User JSON beats the profile; profile beats defaults.
        let mut file = Map::new();
        file.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            audio.insert("LAT1".to_string(), Value::from(9));
            Value::Object(audio)
        });
        let loader = ConfigLoader::with_env(
            env(&[]),
            None,
            None,
            Some(file),
            Some(loader_profile_settings()),
        )
        .unwrap();
        let r = ConfigResolver::new(loader);
        assert_eq!(
            r.get("AUDIO.LAT1", TypeHint::Int, None, None, None),
            Value::from(9)
        );
        // Profile-excluded keys never come from the profile.
        let mut profile2 = loader_profile_settings();
        profile2.insert("APP".to_string(), {
            let mut app = Map::new();
            app.insert("CONFIG_PATH".to_string(), Value::from("/evil"));
            Value::Object(app)
        });
        let loader = ConfigLoader::with_env(env(&[]), None, None, None, Some(profile2)).unwrap();
        assert_eq!(loader.get_raw("APP.CONFIG_PATH", None, None), None);
    }

    fn loader_profile_settings() -> Map<String, Value> {
        let mut profile = Map::new();
        profile.insert("AUDIO".to_string(), {
            let mut audio = Map::new();
            audio.insert("LAT1".to_string(), Value::from(42));
            Value::Object(audio)
        });
        profile
    }

    #[test]
    fn spelling_conflicts_reported() {
        let mut cli = HashMap::new();
        cli.insert("audio_lat1".to_string(), Value::from(1));
        cli.insert(
            "app_session_devices_primary_devices".to_string(),
            Value::from("canonical"),
        );
        cli.insert("app_primary_devices".to_string(), Value::from("legacy"));
        let loader = ConfigLoader::with_env(
            env(&[
                ("ASHA_AUDIO_LAT1", "1"),
                ("ASHA_APP_PRIMARY_DEVICES", "also"),
            ]),
            Some(cli),
            None,
            None,
            None,
        )
        .unwrap();
        let conflicts = loader.spelling_conflicts();
        assert!(
            conflicts
                .iter()
                .any(|w| w.contains("APP.SESSION.DEVICES.PRIMARY_DEVICES")),
            "conflicts: {conflicts:?}"
        );
    }
}
